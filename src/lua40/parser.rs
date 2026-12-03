//! Bytecode parser.
//!
//! Analyzes bytecode instructions to generate an abstract syntax tree.
use std::fmt::{self, Formatter};

use super::ast::{
    Assign, BinExpr, BinOp, Block, Call, CondExpr, CondOp, Expr, Ident, IfHead, Lit, LocalVar,
    Node, Stmt, UnaryExpr, UnaryOp,
};
use super::decoder::{Op, Proto};
use crate::errors::{Error, Result};
use crate::lua40::ast::{IfBlock, Partial, Syntax};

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

#[derive(Debug)]
struct StackValue {
    origin: Ip,
    expr: Expr,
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
        self.reserve_stack(1)?;
        self.stack.push(StackValue { origin: ip, expr });
        Ok(())
    }

    fn pop_expr(&mut self) -> Result<Expr> {
        self.stack
            .pop()
            .map(|value| value.expr)
            .ok_or_else(err_stack_underflow)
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
                    rhs: value.expr,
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
            expr: Expr::Literal(Lit::Nil),
        }));
        Ok(())
    }

    fn parse_push_string(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let string = self
            .proto
            .constants
            .strings
            .get(
                usize::try_from(string_id).map_err(|_| {
                    Error::new_parser("string constant index cannot be represented")
                })?,
            )
            .ok_or_else(|| Error::new_parser(format!("string constant {string_id} is missing")))?;
        self.push_expr(ip, Expr::Literal(Lit::Str(string.clone())))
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

    fn parse_get_local(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        if stack_offset >= self.local_end {
            self.promote_stack_locals(stack_offset, ip)?;
        }
        let name = self.local_name(stack_offset, ip)?;
        self.push_expr(ip, Expr::Access(Ident::new(name)))
    }

    fn parse_get_global(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = self
            .proto
            .constants
            .strings
            .get(
                usize::try_from(string_id).map_err(|_| {
                    Error::new_parser("string constant index cannot be represented")
                })?,
            )
            .ok_or_else(|| Error::new_parser(format!("string constant {string_id} is missing")))?;
        self.push_expr(ip, Expr::Access(Ident::new(name)))
    }

    fn parse_set_local(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        if stack_offset > self.local_end {
            return Error::new_parser(format!(
                "local stack offset {stack_offset} skips active locals ending at {}",
                self.local_end
            ))
            .into();
        }
        let rhs = self.pop_expr()?;
        if stack_offset == self.local_end {
            self.declare_local(stack_offset, ip, rhs)?;
        } else {
            let name = self.local_name(stack_offset, ip)?;
            self.emit_node(
                ip,
                Node::Stmt(Stmt::Assign(Box::new(Assign {
                    name: Ident::new(name),
                    rhs,
                }))),
            )?;
        }
        Ok(())
    }

    fn parse_set_global(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = self
            .proto
            .constants
            .strings
            .get(
                usize::try_from(string_id).map_err(|_| {
                    Error::new_parser("string constant index cannot be represented")
                })?,
            )
            .ok_or_else(|| Error::new_parser(format!("string constant {string_id} is missing")))?;
        let rhs = self.pop_expr()?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Assign(Box::new(Assign {
                name: Ident::new(name),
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
            if let Expr::Call(call) = value.expr {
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
        if count > self.stack.len() {
            return Err(err_stack_underflow());
        }
        let values = self.stack.split_off(self.stack.len() - count);
        let mut values = values.into_iter().map(|value| value.expr);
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

    fn take_call_operands(&mut self, ip: Ip, stack_offset: u32) -> Result<(Expr, Vec<Expr>)> {
        if stack_offset < self.local_end {
            let name = self.local_name(stack_offset, ip)?;
            let args = std::mem::take(&mut self.stack)
                .into_iter()
                .map(|value| value.expr)
                .collect();
            return Ok((Expr::Access(Ident::new(name)), args));
        }

        let relative = usize::try_from(stack_offset - self.local_end)
            .map_err(|_| Error::new_parser("call stack offset cannot be represented"))?;
        if relative >= self.stack.len() {
            return Error::new_parser(format!(
                "call stack offset {stack_offset} is outside the active operand stack"
            ))
            .into();
        }
        let values = self.stack.split_off(relative);
        let mut values = values.into_iter().map(|value| value.expr);
        let name = values.next().ok_or_else(err_stack_underflow)?;
        Ok((name, values.collect()))
    }

    fn parse_call(&mut self, ip: Ip, stack_offset: u32, results: u32) -> Result<()> {
        if results > 1 {
            return Error::new_parser(format!(
                "calls returning {results} values are not supported in this expression context"
            ))
            .into();
        }
        let (name, args) = self.take_call_operands(ip, stack_offset)?;
        let call = Call { name, args };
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
        let (name, args) = self.take_call_operands(ip, stack_offset)?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Return(vec![Expr::Call(Box::new(Call {
                name,
                args,
            }))])),
        )
    }

    fn parse_return(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        let mut values = Vec::new();
        if stack_offset < self.local_end {
            for offset in stack_offset..self.local_end {
                let name = self.local_name(offset, ip)?;
                values.push(Expr::Access(Ident::new(name)));
            }
            values.extend(
                std::mem::take(&mut self.stack)
                    .into_iter()
                    .map(|value| value.expr),
            );
        } else {
            let relative = usize::try_from(stack_offset - self.local_end)
                .map_err(|_| Error::new_parser("return stack offset cannot be represented"))?;
            if relative > self.stack.len() {
                return Error::new_parser(format!(
                    "return stack offset {stack_offset} is outside the active operand stack"
                ))
                .into();
            }
            values.extend(
                self.stack
                    .split_off(relative)
                    .into_iter()
                    .map(|value| value.expr),
            );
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
