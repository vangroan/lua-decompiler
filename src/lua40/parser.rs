//! Bytecode parser.
//!
//! Analyzes bytecode instructions to generate an abstract syntax tree.
use std::fmt::{self, Formatter};

use super::ast::{
    Assign, BinExpr, BinOp, Block, Call, CondExpr, CondOp, Expr, Field, Ident, IfHead, Index, Lit,
    LocalVar, Node, Stmt, TableCons, UnaryExpr, UnaryOp, Var,
};
use super::decoder::{Op, Proto};
use crate::errors::{Error, Result};
use crate::lua40::ast::{IfBlock, Partial, Syntax};

/// Number of positional constructor fields stored by one `OP_SETLIST`.
///
/// This is `LFIELDS_PER_FLUSH` from the reference `llimits.h`: 64, capped at
/// `MAXSTACK / 4` = 62 for the stock `MAXSTACK` of 250. `OP_SETLIST A B`
/// stores its values starting at index `A * LFIELDS_PER_FLUSH + 1`.
const LFIELDS_PER_FLUSH: u32 = 62;

const ASCII_CHARS: [u8; 26] = [
    'a' as u8, 'b' as u8, 'c' as u8, 'd' as u8, 'e' as u8, 'f' as u8, 'g' as u8, 'h' as u8,
    'i' as u8, 'j' as u8, 'k' as u8, 'l' as u8, 'm' as u8, 'n' as u8, 'o' as u8, 'p' as u8,
    'q' as u8, 'r' as u8, 's' as u8, 't' as u8, 'u' as u8, 'v' as u8, 'w' as u8, 'x' as u8,
    'y' as u8, 'z' as u8,
];

pub struct Parser<'a> {
    proto: &'a Proto,

    /// Stack that mimics the operand stack used in the virtual machine.
    stack: Vec<StackValue>,

    /// Space for the syntax tree nodes that are being built.
    nodes: Vec<Vec<Node>>,

    /// Stack of block spans.
    blocks: Vec<BlockSpan>,

    /// Stack offset where local variables end.
    local_end: u32,

    /// Discovered local variables.
    ///
    /// When the chunk's debug information is stripped,
    /// we have to build up our own metadata for local variables.
    locals: Vec<Local>,

    /// namer for local variables.
    local_namer: Namer,
}

/// Instruction pointer.
///
/// Acts as the identifier for an instruction within the current function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ip(u32);

#[derive(Debug)]
struct BlockSpan {
    /// Instruction where the block started.
    start: Ip,
    /// Instruction right after the last instruction in the block.
    end: Ip,
}

/// Value in one operand-stack slot above the active locals.
#[derive(Debug)]
struct StackValue {
    /// Instruction that pushed the value.
    origin: Ip,
    slot: Slot,
}

/// Contents of an operand-stack slot.
///
/// Most slots hold a finished expression. The others hold values that only
/// specific instructions may consume, so they cannot be turned into an
/// expression until that instruction has run.
#[derive(Debug)]
enum Slot {
    /// Finished expression.
    Expr(Expr),
    /// Table pushed by `OP_CREATETABLE` whose constructor fields are still
    /// being stored by `OP_SETLIST` and `OP_SETMAP`.
    Table(TableBuilder),
    /// Method function `object.name` pushed by `OP_PUSHSELF`.
    ///
    /// Always directly below a [`Slot::Receiver`]; the pair is consumed by
    /// the `OP_CALL` or `OP_TAILCALL` of a method call `object:name(...)`.
    Method { object: Expr, name: Ident },
    /// Copy of the method's receiver object, pushed by `OP_PUSHSELF` as the
    /// implicit first call argument. The expression lives in the
    /// [`Slot::Method`] below it so that it is written only once.
    Receiver,
}

/// Table constructor under construction on the operand stack.
#[derive(Debug)]
struct TableBuilder {
    cons: TableCons,
    /// Field count from the `OP_CREATETABLE` operand.
    ///
    /// The reference compiler patches this operand with the exact number of
    /// fields in the constructor, so a constructor is complete when this many
    /// fields have been stored.
    declared: u32,
    /// Number of fields stored so far, both positional and named.
    stored: u32,
    /// Number of positional fields stored so far.
    positional: u32,
    /// Whether the constructor has moved on to its second part.
    second_part: bool,
}

struct Local {
    name: String,
    stack_offset: u32,
}

struct Namer {
    /// Set of characters that can be used to generate names.
    chars: Box<[u8]>,
    count: usize,
}

// ============================================================================

fn err_stack_underflow() -> Error {
    Error::new_parser("operand stack underflow")
}

fn err_partial_expected() -> Error {
    Error::new_parser("expected partial statement")
}

fn err_node_none() -> Error {
    Error::new_parser("no syntax node for bytecode")
}

// ============================================================================

impl<'a> Parser<'a> {
    pub fn new(root: &'a Proto) -> Self {
        Self {
            proto: root,
            stack: vec![],
            nodes: (0..root.ops.len()).map(|_| Vec::new()).collect(),
            blocks: vec![],
            local_end: root.num_params,
            locals: vec![],
            local_namer: Namer::new(&ASCII_CHARS),
        }
    }

    pub fn parse(&mut self) -> Result<Syntax> {
        if self.proto.num_params > self.proto.max_stack {
            return Error::new_parser(format!(
                "parameter count {} exceeds maximum stack {}",
                self.proto.num_params, self.proto.max_stack
            ))
            .into();
        }

        for (index, op) in self.proto.ops.iter().enumerate() {
            let ip = Ip(u32::try_from(index)
                .map_err(|_| Error::new_parser("instruction index cannot be represented"))?);
            while self.blocks.last().is_some_and(|block| ip == block.end) {
                self.end_block().map_err(|error| {
                    error.with_context(format!("{:?}@ip{ip}", self.proto.source))
                })?;
            }

            if matches!(op, Op::End) {
                break;
            }

            let result = match op {
                Op::Return { stack_offset } => self.parse_return(ip, *stack_offset),
                Op::Call {
                    stack_offset,
                    results,
                } => self.parse_call(ip, *stack_offset, *results),
                Op::TailCall {
                    stack_offset,
                    return_offset,
                } => self.parse_tail_call(ip, *stack_offset, *return_offset),
                Op::PushNil { count } => self.parse_push_nil(ip, *count),
                Op::Pop { n } => self.parse_pop(ip, *n),
                Op::PushInt { value } => self.push_expr(ip, Expr::Literal(Lit::Int(*value))),
                Op::PushString { string_id } => self.parse_push_string(ip, *string_id),
                Op::PushNum { number_id } => self.parse_push_number(ip, *number_id, false),
                Op::PushNegNum { number_id } => self.parse_push_number(ip, *number_id, true),
                Op::GetLocal { stack_offset } => self.parse_get_local(ip, *stack_offset),
                Op::GetGlobal { string_id } => self.parse_get_global(ip, *string_id),
                Op::SetLocal { stack_offset } => self.parse_set_local(ip, *stack_offset),
                Op::SetGlobal { string_id } => self.parse_set_global(ip, *string_id),
                Op::GetTable => self.parse_get_table(ip),
                Op::GetDotted { string_id } => self.parse_get_dotted(ip, *string_id),
                Op::GetIndexed { stack_offset } => self.parse_get_indexed(ip, *stack_offset),
                Op::PushSelf { string_id } => self.parse_push_self(ip, *string_id),
                Op::CreateTable { array_size } => self.parse_create_table(ip, *array_size),
                Op::SetTable {
                    table_offset,
                    pop_count,
                } => self.parse_set_table(ip, *table_offset, *pop_count),
                Op::SetList { block_index, count } => self.parse_set_list(*block_index, *count),
                Op::SetMap { count } => self.parse_set_map(*count),
                Op::Add => self.parse_binary_op(ip, BinOp::Add),
                Op::AddI { value } => self.parse_add_immediate(ip, *value),
                Op::Sub => self.parse_binary_op(ip, BinOp::Sub),
                Op::Mult => self.parse_binary_op(ip, BinOp::Mult),
                Op::Div => self.parse_binary_op(ip, BinOp::Div),
                Op::Pow => self.parse_binary_op(ip, BinOp::Pow),
                Op::Concat { count } => self.parse_concat(ip, *count),
                Op::Minus => self.parse_unary_op(ip, UnaryOp::Minus),
                Op::Not => self.parse_unary_op(ip, UnaryOp::Not),
                Op::JumpLe { offset } => self.parse_jump_le(ip, *offset),
                unsupported => Err(Error::new_parser(format!(
                    "unsupported opcode during parsing: {unsupported:?}"
                ))),
            };
            result
                .map_err(|error| error.with_context(format!("{:?}@ip{ip}", self.proto.source)))?;
        }

        if let Some(block) = self.blocks.last() {
            return Error::new_parser(format!(
                "conditional block beginning at ip{} has no closing instruction",
                block.start
            ))
            .with_context(format!("{:?}", self.proto.source))
            .into();
        }

        let block = Block {
            nodes: self.nodes.iter_mut().flat_map(std::mem::take).collect(),
        };

        Ok(Syntax {
            root: block,
            debug: (),
        })
    }
}

impl<'a> Parser<'a> {
    fn frame_size(&self) -> Result<usize> {
        usize::try_from(self.local_end)
            .map_err(|_| Error::new_parser("local stack size cannot be represented"))
    }

    fn reserve_stack(&mut self, count: usize) -> Result<()> {
        let current = self
            .frame_size()?
            .checked_add(self.stack.len())
            .ok_or_else(|| Error::new_parser("operand stack size overflows"))?;
        let required = current
            .checked_add(count)
            .ok_or_else(|| Error::new_parser("operand stack size overflows"))?;
        let maximum = usize::try_from(self.proto.max_stack)
            .map_err(|_| Error::new_parser("maximum stack size cannot be represented"))?;
        if required > maximum {
            return Error::new_parser(format!(
                "operand stack limit exceeded: need {required} slots, maximum is {maximum}"
            ))
            .into();
        }
        self.stack
            .try_reserve(count)
            .map_err(|error| Error::new_parser(format!("operand stack is too large: {error}")))?;
        Ok(())
    }

    fn push_expr(&mut self, ip: Ip, expr: Expr) -> Result<()> {
        self.push_slot(ip, Slot::Expr(expr))
    }

    fn push_slot(&mut self, ip: Ip, slot: Slot) -> Result<()> {
        self.reserve_stack(1)?;
        self.stack.push(StackValue { origin: ip, slot });
        Ok(())
    }

    /// Pop the top operand-stack slot as a finished expression.
    fn pop_expr(&mut self) -> Result<Expr> {
        self.stack
            .pop()
            .ok_or_else(err_stack_underflow)?
            .into_expr()
    }

    /// Pop the top `count` slots as finished expressions, bottom slot first.
    fn pop_exprs(&mut self, count: usize) -> Result<Vec<Expr>> {
        if count > self.stack.len() {
            return Err(err_stack_underflow());
        }
        self.stack
            .split_off(self.stack.len() - count)
            .into_iter()
            .map(StackValue::into_expr)
            .collect()
    }

    /// Look up an entry of the prototype's string constant table.
    fn string_constant(&self, string_id: u32) -> Result<&'a str> {
        let proto: &'a Proto = self.proto;
        let index = usize::try_from(string_id)
            .map_err(|_| Error::new_parser("string constant index cannot be represented"))?;
        proto
            .constants
            .strings
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| Error::new_parser(format!("string constant {string_id} is missing")))
    }

    fn emit_node(&mut self, ip: Ip, node: Node) -> Result<()> {
        let nodes = self
            .nodes
            .get_mut(ip.as_usize())
            .ok_or_else(|| Error::new_parser("instruction has no syntax node slot"))?;
        nodes.push(node);
        Ok(())
    }

    fn debug_local_name(&self, stack_offset: u32, ip: Ip) -> Option<String> {
        let index = usize::try_from(stack_offset).ok()?;
        self.proto
            .locals
            .iter()
            .filter(|local| local.startpc <= ip.0 && ip.0 < local.endpc)
            .nth(index)
            .map(|local| local.varname.clone())
    }

    fn local_name(&mut self, stack_offset: u32, ip: Ip) -> Result<String> {
        if let Some(local) = self
            .locals
            .iter()
            .find(|local| local.stack_offset == stack_offset)
        {
            return Ok(local.name.clone());
        }
        if stack_offset >= self.local_end {
            return Error::new_parser(format!("local stack offset {stack_offset} is not active"))
                .into();
        }
        if stack_offset < self.proto.num_params {
            return Ok(self
                .debug_local_name(stack_offset, ip)
                .unwrap_or_else(|| format!("arg{stack_offset}")));
        }

        let name = self
            .debug_local_name(stack_offset, ip)
            .unwrap_or_else(|| self.local_namer.next());
        self.locals.push(Local {
            name: name.clone(),
            stack_offset,
        });
        Ok(name)
    }

    fn declare_local(&mut self, stack_offset: u32, ip: Ip, rhs: Expr) -> Result<String> {
        if stack_offset != self.local_end {
            return Error::new_parser(format!(
                "new local stack offset {stack_offset} does not follow active locals ending at {}",
                self.local_end
            ))
            .into();
        }
        let name = self
            .debug_local_name(stack_offset, ip)
            .unwrap_or_else(|| self.local_namer.next());
        self.local_end = self
            .local_end
            .checked_add(1)
            .ok_or_else(|| Error::new_parser("local stack size overflows"))?;
        self.locals.push(Local {
            name: name.clone(),
            stack_offset,
        });
        self.emit_node(
            ip,
            Node::Stmt(Stmt::LocalVar(LocalVar {
                name: Ident::new(&name),
                rhs,
            })),
        )?;
        Ok(name)
    }

    fn promote_stack_locals(&mut self, stack_offset: u32, ip: Ip) -> Result<()> {
        while stack_offset >= self.local_end {
            let relative = usize::try_from(stack_offset - self.local_end)
                .map_err(|_| Error::new_parser("local stack offset cannot be represented"))?;
            if relative >= self.stack.len() {
                return Error::new_parser(format!(
                    "local stack offset {stack_offset} has no initialized stack value"
                ))
                .into();
            }
            let value = self.stack.remove(0);
            let local_offset = self.local_end;
            let name = self
                .debug_local_name(local_offset, ip)
                .unwrap_or_else(|| self.local_namer.next());
            self.local_end = self
                .local_end
                .checked_add(1)
                .ok_or_else(|| Error::new_parser("local stack size overflows"))?;
            self.locals.push(Local {
                name: name.clone(),
                stack_offset: local_offset,
            });
            self.emit_node(
                value.origin,
                Node::Stmt(Stmt::LocalVar(LocalVar {
                    name: Ident::new(name),
                    rhs: value.into_expr()?,
                })),
            )?;
        }
        Ok(())
    }

    fn parse_push_nil(&mut self, ip: Ip, count: u32) -> Result<()> {
        if count == 0 {
            return Error::new_parser("PUSHNIL must push at least one value").into();
        }
        let count = usize::try_from(count)
            .map_err(|_| Error::new_parser("PUSHNIL count cannot be represented"))?;
        self.reserve_stack(count)?;
        self.stack.extend((0..count).map(|_| StackValue {
            origin: ip,
            slot: Slot::Expr(Expr::Literal(Lit::Nil)),
        }));
        Ok(())
    }

    fn parse_push_string(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let string = self.string_constant(string_id)?;
        self.push_expr(ip, Expr::Literal(Lit::Str(string.to_owned())))
    }

    fn parse_push_number(&mut self, ip: Ip, number_id: u32, negate: bool) -> Result<()> {
        let number = *self
            .proto
            .constants
            .numbers
            .get(
                usize::try_from(number_id).map_err(|_| {
                    Error::new_parser("number constant index cannot be represented")
                })?,
            )
            .ok_or_else(|| Error::new_parser(format!("number constant {number_id} is missing")))?;
        let number = if negate { -number } else { number };
        self.push_expr(ip, Expr::Literal(Lit::Num(number)))
    }

    /// Build a read of the local in `stack_offset`.
    ///
    /// A read of a slot above the active locals shows that the slot holds an
    /// undeclared local, so the slots up to it are promoted to declarations
    /// first.
    fn local_access(&mut self, ip: Ip, stack_offset: u32) -> Result<Expr> {
        if stack_offset >= self.local_end {
            self.promote_stack_locals(stack_offset, ip)?;
        }
        let name = self.local_name(stack_offset, ip)?;
        Ok(Expr::Access(Ident::new(name)))
    }

    fn parse_get_local(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        let expr = self.local_access(ip, stack_offset)?;
        self.push_expr(ip, expr)
    }

    fn parse_get_global(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = self.string_constant(string_id)?;
        self.push_expr(ip, Expr::Access(Ident::new(name)))
    }

    /// `OP_SETLOCAL L`: `x -> -`, storing `LOC[l] = x`.
    fn parse_set_local(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        let rhs = self.pop_expr()?;
        // A slot above the active locals that is still on the operand stack
        // holds an undeclared local, such as the `nil` pushed by `local x`
        // before `x = f()`. Declare it with its initial value, then assign.
        let undeclared_on_stack = stack_offset
            .checked_sub(self.local_end)
            .and_then(|relative| usize::try_from(relative).ok())
            .is_some_and(|relative| relative < self.stack.len());
        if undeclared_on_stack {
            self.promote_stack_locals(stack_offset, ip)?;
        } else if stack_offset > self.local_end {
            return Error::new_parser(format!(
                "local stack offset {stack_offset} skips active locals ending at {}",
                self.local_end
            ))
            .into();
        }

        if stack_offset == self.local_end {
            self.declare_local(stack_offset, ip, rhs)?;
        } else {
            let name = self.local_name(stack_offset, ip)?;
            self.emit_node(
                ip,
                Node::Stmt(Stmt::Assign(Box::new(Assign {
                    target: Var::Name(Ident::new(name)),
                    rhs,
                }))),
            )?;
        }
        Ok(())
    }

    fn parse_set_global(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = self.string_constant(string_id)?;
        let rhs = self.pop_expr()?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Assign(Box::new(Assign {
                target: Var::Name(Ident::new(name)),
                rhs,
            }))),
        )
    }

    fn parse_pop(&mut self, ip: Ip, count: u32) -> Result<()> {
        let count = usize::try_from(count)
            .map_err(|_| Error::new_parser("POP count cannot be represented"))?;
        let frame_size = self.frame_size()?;
        let total = frame_size
            .checked_add(self.stack.len())
            .ok_or_else(|| Error::new_parser("operand stack size overflows"))?;
        if count > total {
            return Err(err_stack_underflow());
        }

        let popped_temporaries = count.min(self.stack.len());
        let popped = self
            .stack
            .split_off(self.stack.len().saturating_sub(popped_temporaries));
        let popped_locals = count - popped_temporaries;
        self.local_end -= u32::try_from(popped_locals)
            .map_err(|_| Error::new_parser("POP count cannot be represented"))?;
        self.locals
            .retain(|local| local.stack_offset < self.local_end);

        for value in popped {
            if let Expr::Call(call) = value.into_expr()? {
                self.emit_node(ip, Node::Stmt(Stmt::Call(call)))?;
            }
        }
        Ok(())
    }

    fn parse_binary_op(&mut self, ip: Ip, op: BinOp) -> Result<()> {
        if self.stack.len() < 2 {
            return Err(err_stack_underflow());
        }
        let rhs = self.pop_expr()?;
        let lhs = self.pop_expr()?;
        self.push_expr(ip, Expr::Binary(Box::new(BinExpr { op, lhs, rhs })))
    }

    fn parse_add_immediate(&mut self, ip: Ip, value: i32) -> Result<()> {
        let lhs = self.pop_expr()?;
        let rhs = Expr::Literal(Lit::Int(value));
        self.push_expr(
            ip,
            Expr::Binary(Box::new(BinExpr {
                op: BinOp::Add,
                lhs,
                rhs,
            })),
        )
    }

    fn parse_unary_op(&mut self, ip: Ip, op: UnaryOp) -> Result<()> {
        let rhs = self.pop_expr()?;
        self.push_expr(ip, Expr::Unary(Box::new(UnaryExpr { op, rhs })))
    }

    fn parse_concat(&mut self, ip: Ip, count: u32) -> Result<()> {
        let count = usize::try_from(count)
            .map_err(|_| Error::new_parser("CONCAT count cannot be represented"))?;
        if count == 0 {
            return Error::new_parser("CONCAT must consume at least one value").into();
        }
        let mut values = self.pop_exprs(count)?.into_iter();
        let mut expression = values.next().ok_or_else(err_stack_underflow)?;
        for value in values {
            expression = Expr::Binary(Box::new(BinExpr {
                op: BinOp::Concat,
                lhs: expression,
                rhs: value,
            }));
        }
        self.push_expr(ip, expression)
    }

    /// Take the function and arguments of a call whose function is at
    /// `stack_offset`, leaving the operand stack below it.
    ///
    /// A function pushed by `OP_PUSHSELF` becomes a method call whose
    /// receiver is the implicit first argument.
    fn take_call_operands(&mut self, ip: Ip, stack_offset: u32) -> Result<Call> {
        if stack_offset < self.local_end {
            let name = self.local_name(stack_offset, ip)?;
            let args = std::mem::take(&mut self.stack)
                .into_iter()
                .map(StackValue::into_expr)
                .collect::<Result<_>>()?;
            return Ok(Call {
                name: Expr::Access(Ident::new(name)),
                method: None,
                args,
            });
        }

        let relative = usize::try_from(stack_offset - self.local_end)
            .map_err(|_| Error::new_parser("call stack offset cannot be represented"))?;
        if relative >= self.stack.len() {
            return Error::new_parser(format!(
                "call stack offset {stack_offset} is outside the active operand stack"
            ))
            .into();
        }
        let mut values = self.stack.split_off(relative).into_iter();
        let function = values.next().ok_or_else(err_stack_underflow)?;
        let (name, method) = match function.slot {
            Slot::Method { object, name } => {
                match values.next() {
                    Some(StackValue {
                        slot: Slot::Receiver,
                        ..
                    }) => {}
                    _ => {
                        return Error::new_parser(
                            "method call is missing the receiver pushed by OP_PUSHSELF",
                        )
                        .into()
                    }
                }
                (object, Some(name))
            }
            slot => (StackValue { slot, ..function }.into_expr()?, None),
        };
        let args = values.map(StackValue::into_expr).collect::<Result<_>>()?;
        Ok(Call { name, method, args })
    }

    fn parse_call(&mut self, ip: Ip, stack_offset: u32, results: u32) -> Result<()> {
        if results > 1 {
            return Error::new_parser(format!(
                "calls returning {results} values are not supported in this expression context"
            ))
            .into();
        }
        let call = self.take_call_operands(ip, stack_offset)?;
        if results == 0 {
            self.emit_node(ip, Node::Stmt(Stmt::Call(Box::new(call))))
        } else {
            self.push_expr(ip, Expr::Call(Box::new(call)))
        }
    }

    fn parse_tail_call(&mut self, ip: Ip, stack_offset: u32, return_offset: u32) -> Result<()> {
        if stack_offset != return_offset {
            return Error::new_parser(format!(
                "tail-call stack offset {stack_offset} differs from return offset {return_offset}"
            ))
            .into();
        }
        let call = self.take_call_operands(ip, stack_offset)?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Return(vec![Expr::Call(Box::new(call))])),
        )
    }

    fn parse_return(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        let mut values = Vec::new();
        if stack_offset < self.local_end {
            for offset in stack_offset..self.local_end {
                let name = self.local_name(offset, ip)?;
                values.push(Expr::Access(Ident::new(name)));
            }
            for value in std::mem::take(&mut self.stack) {
                values.push(value.into_expr()?);
            }
        } else {
            let relative = usize::try_from(stack_offset - self.local_end)
                .map_err(|_| Error::new_parser("return stack offset cannot be represented"))?;
            if relative > self.stack.len() {
                return Error::new_parser(format!(
                    "return stack offset {stack_offset} is outside the active operand stack"
                ))
                .into();
            }
            for value in self.stack.split_off(relative) {
                values.push(value.into_expr()?);
            }
        }
        self.emit_node(ip, Node::Stmt(Stmt::Return(values)))
    }

    fn parse_jump_le(&mut self, ip: Ip, offset: i32) -> Result<()> {
        let next = i64::from(ip.0) + 1;
        let target = next
            .checked_add(i64::from(offset))
            .ok_or_else(|| Error::new_parser("jump address overflow"))?;
        let instruction_count = i64::try_from(self.proto.ops.len())
            .map_err(|_| Error::new_parser("instruction count cannot be represented"))?;
        if target < 0 || target >= instruction_count {
            return Error::new_parser("jump destination out of bounds").into();
        }
        if target <= i64::from(ip.0) {
            return Error::new_parser("backward conditional branches are not supported").into();
        }
        let target =
            u32::try_from(target).map_err(|_| Error::new_parser("jump address overflow"))?;
        self.start_block(ip, Ip(target));

        if self.stack.len() < 2 {
            return Err(err_stack_underflow());
        }
        let rhs = self.pop_expr()?;
        let lhs = self.pop_expr()?;
        self.emit_node(
            ip,
            IfHead {
                expr: CondExpr::Binary {
                    op: CondOp::Le.invert(),
                    lhs,
                    rhs,
                },
            }
            .into(),
        )
    }
}

/// Table operations.
///
/// Stack effects follow `lopcodes.h`, with the stack top on the right.
impl<'a> Parser<'a> {
    /// `OP_GETTABLE`: `t i -> t[i]`.
    fn parse_get_table(&mut self, ip: Ip) -> Result<()> {
        if self.stack.len() < 2 {
            return Err(err_stack_underflow());
        }
        let key = self.pop_expr()?;
        let table = self.pop_expr()?;
        self.push_expr(ip, Expr::Index(Box::new(Index { table, key })))
    }

    /// `OP_GETDOTTED K`: `t -> t[KSTR[k]]`.
    ///
    /// The compiler fuses `OP_PUSHSTRING; OP_GETTABLE` into this, so it
    /// covers both `t.name` and `t["any string"]`.
    fn parse_get_dotted(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let key = Expr::Literal(Lit::Str(self.string_constant(string_id)?.to_owned()));
        let table = self.pop_expr()?;
        self.push_expr(ip, Expr::Index(Box::new(Index { table, key })))
    }

    /// `OP_GETINDEXED L`: `t -> t[LOC[l]]`.
    ///
    /// The compiler fuses `OP_GETLOCAL; OP_GETTABLE` into this.
    fn parse_get_indexed(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        // Resolve the local before popping the table: promoting undeclared
        // locals relies on the table still occupying its stack slot.
        let key = self.local_access(ip, stack_offset)?;
        let table = self.pop_expr()?;
        self.push_expr(ip, Expr::Index(Box::new(Index { table, key })))
    }

    /// `OP_PUSHSELF K`: `t -> t[KSTR[k]] t`.
    ///
    /// Emitted only for method calls `t:name(...)`; the two slots are
    /// resolved by the call that consumes them.
    fn parse_push_self(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = Ident::new(self.string_constant(string_id)?);
        let object = self.pop_expr()?;
        self.reserve_stack(2)?;
        self.push_slot(ip, Slot::Method { object, name })?;
        self.push_slot(ip, Slot::Receiver)
    }

    /// `OP_CREATETABLE U`: `- -> {}`, where `U` is the constructor's field
    /// count.
    fn parse_create_table(&mut self, ip: Ip, declared: u32) -> Result<()> {
        self.push_slot(
            ip,
            Slot::Table(TableBuilder {
                cons: TableCons::default(),
                declared,
                stored: 0,
                positional: 0,
                second_part: false,
            }),
        )
    }

    /// `OP_SETTABLE A B`: `t i a_(A-3)..a_1 v -> (pops B values)`, storing
    /// `t[i] = v` where `t` is at stack position `top - A`.
    ///
    /// An assignment statement `t[i] = v` emits `A = 3, B = 3`; the compiler
    /// merges a following `OP_POP n` into `B = 3 + n`. Values between the key
    /// and `v` (`A > 3`) only occur in multiple assignments such as
    /// `t.x, y = 1, 2`, which need statement-level analysis that is not
    /// implemented yet.
    fn parse_set_table(&mut self, ip: Ip, table_offset: u32, pop_count: u32) -> Result<()> {
        if table_offset != 3 {
            return Error::new_parser(format!(
                "SETTABLE with the table {table_offset} slots below the top \
                 (multiple assignment) is not supported"
            ))
            .into();
        }
        if pop_count < 3 {
            return Error::new_parser(format!(
                "SETTABLE pops {pop_count} values but must pop its table, key and value"
            ))
            .into();
        }
        let mut operands = self.pop_exprs(3)?.into_iter();
        let (Some(table), Some(key), Some(rhs)) =
            (operands.next(), operands.next(), operands.next())
        else {
            return Err(err_stack_underflow());
        };
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Assign(Box::new(Assign {
                target: Var::Index(Box::new(Index { table, key })),
                rhs,
            }))),
        )?;
        match pop_count - 3 {
            0 => Ok(()),
            extra => self.parse_pop(ip, extra),
        }
    }

    /// `OP_SETLIST A B`: `t v_1..v_B -> t`, storing `t[A * FPF + i] = v_i`
    /// for each `i` in `1..=B` into a constructor.
    fn parse_set_list(&mut self, block_index: u32, count: u32) -> Result<()> {
        if count == 0 {
            return Error::new_parser("SETLIST must store at least one value").into();
        }
        let count = usize::try_from(count)
            .map_err(|_| Error::new_parser("SETLIST count cannot be represented"))?;
        if self.stack.len() <= count {
            return Err(err_stack_underflow());
        }
        let values = self.pop_exprs(count)?;
        let builder = self.top_table_builder("SETLIST")?;

        let first_index = block_index
            .checked_mul(LFIELDS_PER_FLUSH)
            .ok_or_else(|| Error::new_parser("SETLIST block index overflows"))?;
        if first_index != builder.positional {
            return Error::new_parser(format!(
                "SETLIST block {block_index} stores from index {} but the constructor \
                 has {} positional fields",
                u64::from(first_index) + 1,
                builder.positional
            ))
            .into();
        }
        for value in values {
            builder.push_field(Field::Positional(value))?;
        }
        Ok(())
    }

    /// `OP_SETMAP U`: `t k_1 v_1..k_U v_U -> t`, storing `t[k_i] = v_i` into a
    /// constructor.
    fn parse_set_map(&mut self, count: u32) -> Result<()> {
        if count == 0 {
            return Error::new_parser("SETMAP must store at least one pair").into();
        }
        let value_count = usize::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(2))
            .ok_or_else(|| Error::new_parser("SETMAP count cannot be represented"))?;
        if self.stack.len() <= value_count {
            return Err(err_stack_underflow());
        }
        let mut values = self.pop_exprs(value_count)?.into_iter();
        let builder = self.top_table_builder("SETMAP")?;
        while let (Some(key), Some(value)) = (values.next(), values.next()) {
            builder.push_field(Field::Named { key, value })?;
        }
        Ok(())
    }

    /// Borrow the constructor on top of the operand stack.
    fn top_table_builder(&mut self, opcode: &str) -> Result<&mut TableBuilder> {
        match self.stack.last_mut() {
            Some(StackValue {
                slot: Slot::Table(builder),
                ..
            }) => Ok(builder),
            Some(_) => Error::new_parser(format!(
                "{opcode} target is not a table created by CREATETABLE"
            ))
            .into(),
            None => Err(err_stack_underflow()),
        }
    }
}

impl StackValue {
    /// Convert the slot into a finished expression.
    ///
    /// Fails for slots that only a specific instruction may consume: a
    /// constructor that has not stored all of its declared fields, or the
    /// slots of a method call.
    fn into_expr(self) -> Result<Expr> {
        match self.slot {
            Slot::Expr(expr) => Ok(expr),
            Slot::Table(builder) => builder.finish(),
            Slot::Method { .. } | Slot::Receiver => Error::new_parser(format!(
                "method value pushed by PUSHSELF at ip{} is used outside a call",
                self.origin
            ))
            .into(),
        }
    }
}

impl TableBuilder {
    /// Append a field in source order.
    ///
    /// Lua 4.0 constructors have at most one positional and one named part
    /// (`{1, 2; x = 3}` or `{x = 3; 1, 2}`), so the field kind may change at
    /// most once.
    fn push_field(&mut self, field: Field) -> Result<()> {
        if self.stored >= self.declared {
            return Error::new_parser(format!(
                "table constructor stores more than its {} declared fields",
                self.declared
            ))
            .into();
        }
        let changes_kind = self
            .cons
            .fields
            .last()
            .is_some_and(|last| last.is_positional() != field.is_positional());
        if changes_kind {
            if self.second_part {
                return Error::new_parser(
                    "table constructor has more than one positional and one named part",
                )
                .into();
            }
            self.second_part = true;
        }
        if field.is_positional() {
            self.positional += 1;
        }
        self.stored += 1;
        self.cons.fields.push(field);
        Ok(())
    }

    /// Finish the constructor, checking that every declared field was stored.
    fn finish(self) -> Result<Expr> {
        if self.stored != self.declared {
            return Error::new_parser(format!(
                "table constructor declares {} fields but stores {}",
                self.declared, self.stored
            ))
            .into();
        }
        Ok(Expr::Table(Box::new(self.cons)))
    }
}

impl<'a> Parser<'a> {
    /// Start a new block.
    fn start_block(&mut self, start: Ip, end: Ip) {
        self.blocks.push(BlockSpan { start, end })
    }

    fn end_block(&mut self) -> Result<()> {
        if let Some(BlockSpan { start, end }) = self.blocks.pop() {
            if end.0 <= start.0 {
                return Error::new_parser("conditional block has an invalid span").into();
            }
            let body_nodes = self.nodes[start.as_usize() + 1..end.as_usize()]
                .iter_mut()
                .flat_map(std::mem::take)
                .collect();
            let body = Block { nodes: body_nodes };

            match self.take_partial(start)? {
                Partial::IfHead(if_head) => {
                    let IfHead { expr } = *if_head;
                    self.nodes[start.as_usize()].push(Node::Stmt(Stmt::If(IfBlock {
                        head: expr,
                        then: body,
                        else_: None,
                    })));
                }
                Partial::WhileHead | Partial::ForHead => {
                    return Error::new_parser("unsupported conditional block header").into()
                }
            }
        }

        Ok(())
    }

    fn take_partial(&mut self, ip: Ip) -> Result<Partial> {
        self.nodes[ip.as_usize()]
            .pop()
            .ok_or_else(err_node_none)?
            .into_partial()
            .ok_or_else(err_partial_expected)
    }
}

impl Ip {
    fn as_usize(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for Ip {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl Namer {
    fn new(char_set: &[u8]) -> Self {
        Self {
            chars: char_set
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            count: 0,
        }
    }

    fn next(&mut self) -> String {
        // Determine the length of the name to generate,
        // depending on whether we've wrapped the available character set.
        let len = self.count / self.chars.len();
        let mut buf = String::new();

        for i in 0..len + 1 {
            let c = self.chars[(self.count + i) % self.chars.len()];
            buf.push(c as char);
        }

        self.count += 1;

        buf
    }
}
