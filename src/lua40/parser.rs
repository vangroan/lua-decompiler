//! Bytecode parser.
//!
//! Analyzes bytecode instructions to generate an abstract syntax tree.
//!
//! The parser simulates the virtual machine's operand stack: instructions
//! that push values build expressions, and instructions that consume them
//! build statements. Control flow is reconstructed recursively over
//! instruction ranges. A block is parsed from its first instruction up to
//! its exclusive end; a conditional jump starts a cluster that
//! [`super::branch`] identifies as an `if`/`repeat` condition or as a value,
//! and a backward jump target starts a loop. Nested blocks are parsed with
//! the same operand stack and must leave it as they found it.
//!
//! Syntax nodes are buffered per instruction and collected into a [`Block`]
//! when the block that contains them is complete. This lets a local
//! declaration discovered late be placed at the instruction that pushed its
//! initial value.
//!
//! # Nested functions
//!
//! `OP_CLOSURE` creates a closure from a nested prototype, which is parsed
//! by its own parser, recursively, at the point where the closure is made.
//! Lua 4.0 closures do not share variables with the enclosing function:
//! an upvalue `%name` is a copy of the value that a local of the immediately
//! enclosing function, or a global, had when the closure was created. The
//! enclosing function pushes those values with `OP_GETLOCAL` and
//! `OP_GETGLOBAL` right before `OP_CLOSURE`, so their names are the names of
//! the nested function's upvalues.
//!
//! # Local names
//!
//! Locals are named from the chunk's debug information when it has it, and
//! are given generated names otherwise. Lua 4.0 resolves names in ways that
//! a careless choice breaks:
//!
//! - A local hides a global of the same name, so a generated name must not
//!   be the name of a global that the function reads or writes.
//! - A nested function may not read a global whose name is a local active
//!   in an enclosing function ("cannot access a variable in outer scope"),
//!   and `%name` is an error when the nested function itself has a visible
//!   local `name`.
//!
//! Generated names therefore avoid every global name and every debug name of
//! the chunk, and the names visible in the enclosing functions. Within one
//! function they are never reused, so each refers to one stack slot only.
//!
//! A value on the operand stack may turn out to be a local only after a
//! nested function in its scope has been parsed and named. That function
//! cannot refer to the local, so sharing a name would be valid, but hard to
//! read. The name of the local then avoids those generated in the nested
//! function instead.
//!
//! # Methods
//!
//! `function t:m()` and `function t.m(self)` compile to the same
//! instructions: `body` in `lparser.c` only adds a first local named `self`.
//! Without its debug name the parser writes the second form, with a generated
//! name. [`Parser::infer_self`] enables a guess instead, described at
//! [`Parser::is_inferred_method`].

use std::collections::HashSet;
use std::rc::Rc;

use super::ast::{
    as_lua_name, is_lua_name, Assign, BinExpr, BinOp, Block, Call, Expr, Field, FuncName, Function,
    FunctionStmt, GenericFor, Ident, IfBlock, IfClause, Index, Lit, LocalVar, Node, NumericFor,
    RepeatLoop, Stmt, Syntax, TableCons, UnaryExpr, UnaryOp, Var, WhileLoop,
};
use super::branch::{self, Atom, BoolNode, BoolTree, Shape, ValueTail};
use super::cfg::{Branch, Cfg, Ip, Test, MULT_RET};
use super::decoder::{Op, Proto};
use crate::errors::{Error, Result};

/// Number of positional constructor fields stored by one `OP_SETLIST`.
///
/// This is `LFIELDS_PER_FLUSH` from the reference `llimits.h`: 64, capped at
/// `MAXSTACK / 4` = 62 for the stock `MAXSTACK` of 250. `OP_SETLIST A B`
/// stores its values starting at index `A * LFIELDS_PER_FLUSH + 1`.
const LFIELDS_PER_FLUSH: u32 = 62;

/// Default of [`Options::max_nesting`](super::Options::max_nesting), the
/// deepest nesting of blocks, functions and conditions inside expressions that
/// is parsed.
///
/// The parser calls itself for each level, so without a limit a chunk could
/// overflow the call stack. Lua 4.0 has no such limit, but no readable
/// source comes close to this one, which Lua 5 also uses. Chains that are
/// long rather than nested, such as `elseif` clauses and `a + b + c`, do not
/// count.
pub(super) const DEFAULT_MAX_NESTING: usize = 200;

const ASCII_CHARS: [u8; 26] = *b"abcdefghijklmnopqrstuvwxyz";

pub(super) struct Parser<'a> {
    proto: &'a Proto,

    /// Location of the prototype in the chunk for error messages, such as
    /// `"source".kproto[2]`.
    path: String,

    /// Names of the upvalues, indexed by the operand of `OP_PUSHUPVALUE`.
    /// Empty for the main chunk, which cannot have upvalues.
    upvalues: Vec<String>,

    /// Names that generated names must avoid in the whole chunk.
    reserved: Rc<HashSet<String>>,

    /// Names that the chunk calls as methods, if `self` is to be inferred:
    /// see [`method_names`]. Empty otherwise.
    methods: Rc<HashSet<String>>,

    /// Whether the first parameter is inferred to be the implicit `self` of a
    /// method definition.
    first_param_is_self: bool,

    /// Jump targets and edges of the prototype's instructions.
    cfg: Cfg<'a>,

    /// Stack that mimics the operand stack used in the virtual machine.
    stack: Vec<StackValue>,

    /// Space for the syntax tree nodes that are being built.
    nodes: Vec<Vec<Node>>,

    /// Loops enclosing the code being parsed, innermost last.
    loops: Vec<LoopFrame>,

    /// Condition of the `repeat` loop being parsed, set when its `until`
    /// cluster is reached.
    until: Option<Expr>,

    /// Stack offset where local variables end.
    local_end: u32,

    /// Discovered local variables.
    ///
    /// When the chunk's debug information is stripped,
    /// we have to build up our own metadata for local variables.
    locals: Vec<Local>,

    /// namer for local variables.
    local_namer: Namer,

    /// Names generated in the nested functions parsed so far, in ascending
    /// order of the instructions that create them.
    closures: Vec<ClosureNames>,

    /// Nesting level of the code being parsed, counted from the main chunk.
    nesting: usize,

    /// Limit of `nesting`, shared with the parsers of nested functions.
    max_nesting: usize,
}

/// Loop enclosing the code being parsed.
#[derive(Debug, Clone, Copy)]
struct LoopFrame {
    /// First instruction after the loop, where `break` goes.
    exit: Ip,
}

/// Statement block being parsed.
#[derive(Debug, Clone, Copy)]
struct Scope {
    /// First instruction of the block.
    start: Ip,
    /// Instruction right after the last instruction of the block.
    end: Ip,
    /// Head of the `repeat` loop whose body is this block. A condition whose
    /// false exit returns there is the loop's `until` condition.
    until_head: Option<Ip>,
}

/// Context in which an instruction is parsed.
#[derive(Debug, Clone, Copy)]
enum Mode {
    /// Statement level of a block.
    Block(Scope),
    /// Inside an expression, such as the operands of a condition; only
    /// instructions that build values are valid.
    Expr,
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
    /// Call that keeps all of its results (`OP_CALL A MULT_RET`).
    ///
    /// The reference compiler leaves a call open only as the last
    /// expression of an argument or return list (`explist1` in
    /// `lparser.c`), and the instruction right after it consumes every
    /// value up to the stack top: the enclosing `OP_CALL`, or the
    /// `OP_TAILCALL` or `OP_RETURN` of a `return`. Its results, however many,
    /// are modelled as this one slot, which only such a list may consume.
    OpenCall(Box<Call>),
    /// First of the values of a call adjusted to `results` values, two or
    /// more (`OP_CALL A B` with `1 < B < MULT_RET`), followed by
    /// `results - 1` [`Slot::MoreResults`].
    ///
    /// `adjust_mult_assign` in `lparser.c` adjusts a call that ends the
    /// value list of a multiple assignment or `local` declaration to the
    /// number of variables left, so only those statements consume it.
    MultiCall { call: Box<Call>, results: u32 },
    /// Later value of a [`Slot::MultiCall`] below it.
    MoreResults,
    /// Call whose results are all discarded (`OP_CALL A 0`), ending the
    /// value list of an assignment with more values than targets, as in
    /// `a = f(), g()`.
    ///
    /// Unlike a call statement, it is evaluated before the assignment
    /// stores its values. It takes no stack slot in the virtual machine;
    /// the assignment right after it removes it before counting slots.
    Discarded(Box<Call>),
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
    /// Declaration statement of the local. `None` for locals that have no
    /// statement of their own: parameters and loop control variables.
    declared: Option<NodePosition>,
}

/// Names generated in a nested function.
struct ClosureNames {
    /// The `OP_CLOSURE` that creates the function.
    ip: Ip,
    /// Names generated for the locals of the function and of all functions
    /// nested in it.
    names: HashSet<String>,
}

/// Blocks of an `if` statement. Each range includes its start, but not its
/// end.
#[derive(Debug, Clone, Copy)]
struct IfRanges {
    then: (Ip, Ip),
    else_: Option<(Ip, Ip)>,
    /// Instruction after the statement.
    end: Ip,
}

/// An `if` statement that forms the whole `else` block of another one.
struct ElseIf {
    /// Conditional jump that ends the first atom of the condition.
    first: Ip,
    /// Operand-stack depth below the condition.
    base: u32,
    atoms: Vec<Atom>,
    tree: BoolTree,
    ranges: IfRanges,
}

/// Position of a syntax node in the parser's node buffer.
///
/// The locals of one declaration, as in `local a, b = f()`, share it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodePosition {
    /// Instruction that the node is buffered at.
    ip: Ip,
    /// Index among the nodes of that instruction.
    index: usize,
}

/// Generator of local names for a function whose chunk has no debug names.
struct Namer {
    /// Set of characters that can be used to generate names.
    chars: Box<[u8]>,
    count: usize,
    /// Names that generated names must avoid in the whole chunk: see
    /// [`reserved_names`].
    reserved: Rc<HashSet<String>>,
    /// Names of the locals visible in the enclosing functions where the
    /// function is created.
    outer: HashSet<String>,
    /// Names generated so far.
    generated: HashSet<String>,
}

// ============================================================================

fn err_stack_underflow() -> Error {
    Error::new_parser("operand stack underflow")
}

// ============================================================================

impl<'a> Parser<'a> {
    /// Create a parser for the main function of a chunk, or for any
    /// function that does not use upvalues.
    ///
    /// Nested functions are parsed along with the function that creates
    /// them.
    pub fn new(root: &'a Proto) -> Self {
        Self::nested(
            root,
            format!("{:?}", root.source),
            Vec::new(),
            Rc::new(reserved_names(root)),
            HashSet::new(),
        )
    }

    /// Choose whether to write functions of a stripped chunk as methods,
    /// `function t:m()`, when the chunk calls a method of the same name. This
    /// is off by default.
    ///
    /// The bytecode does not record which form the source used, so this is a
    /// guess: it misses methods that are only called from elsewhere, and
    /// also applies to an unrelated function that shares a method's name.
    /// Both forms compile to the same instructions.
    pub fn infer_self(mut self, enabled: bool) -> Self {
        self.methods = Rc::new(if enabled {
            method_names(self.proto)
        } else {
            HashSet::new()
        });
        self
    }

    /// Set the deepest nesting that is parsed: see
    /// [`Options::max_nesting`](super::Options::max_nesting).
    pub fn max_nesting(mut self, limit: usize) -> Self {
        self.max_nesting = limit;
        self
    }

    /// Create a parser for a function with the given upvalue names, created
    /// where the names in `outer` are visible locals.
    fn nested(
        proto: &'a Proto,
        path: String,
        upvalues: Vec<String>,
        reserved: Rc<HashSet<String>>,
        outer: HashSet<String>,
    ) -> Self {
        Self {
            proto,
            path,
            upvalues,
            reserved: Rc::clone(&reserved),
            methods: Rc::default(),
            first_param_is_self: false,
            cfg: Cfg::new(&proto.ops),
            stack: vec![],
            nodes: (0..proto.ops.len()).map(|_| Vec::new()).collect(),
            loops: vec![],
            until: None,
            local_end: 0,
            locals: vec![],
            local_namer: Namer::new(&ASCII_CHARS, reserved, outer),
            closures: vec![],
            nesting: 0,
            max_nesting: DEFAULT_MAX_NESTING,
        }
    }

    pub fn parse(&mut self) -> Result<Syntax> {
        let Function {
            params,
            is_vararg,
            body,
        } = self.parse_function()?;
        Ok(Syntax {
            root: body,
            params,
            is_vararg,
        })
    }

    /// Parse the whole function: its parameters and body.
    fn parse_function(&mut self) -> Result<Function> {
        let path = self.path.clone();
        self.cfg.validate().map_err(|error| error.at(&path))?;
        let params = self.bind_parameters().map_err(|error| error.at(&path))?;

        // The function body is every instruction before the final `OP_END`.
        let end = self.cfg.end();
        let scope = Scope {
            start: Ip(0),
            end,
            until_head: None,
        };
        self.parse_statements(Ip(0), scope, None)
            .map_err(|error| error.at(&path))?;
        // At the end of a function, the locals of its outermost block are
        // still on the stack: `close_func` emits no `OP_POP` for them. Any
        // value pending there is therefore a local whose declaration has not
        // been seen, such as `local x = 1` as the last statement.
        self.promote_pending_locals(end)
            .map_err(|error| error.at(self.location(end)))?;
        let body = self.collect_block(Ip(0), end);

        Ok(Function {
            params,
            is_vararg: self.proto.is_vararg,
            body,
        })
    }

    /// Bind the parameters, and the implicit `arg` local of a vararg
    /// function, to the bottom stack slots, and return the parameter names.
    ///
    /// `code_params` in `lparser.c` makes the fixed parameters the locals
    /// in slots `0..num_params`, followed by `arg` when the function takes
    /// `...`.
    fn bind_parameters(&mut self) -> Result<Vec<Ident>> {
        let num_params = self.proto.num_params;
        let frame = num_params
            .checked_add(u32::from(self.proto.is_vararg))
            .filter(|&frame| frame <= self.proto.max_stack)
            .ok_or_else(|| {
                Error::new_parser(format!(
                    "{num_params} parameters{} exceed maximum stack {}",
                    if self.proto.is_vararg { " and arg" } else { "" },
                    self.proto.max_stack
                ))
            })?;
        let mut params = Vec::new();
        for stack_offset in 0..num_params {
            let name = if stack_offset == 0 && self.first_param_is_self {
                "self".to_owned()
            } else {
                self.debug_local_name(stack_offset, Ip(0))
                    .unwrap_or_else(|| self.local_namer.next())
            };
            params.push(Ident::new(&name));
            self.locals.push(Local {
                name,
                stack_offset,
                declared: None,
            });
        }
        if self.proto.is_vararg {
            // The name is fixed by the language, so it is not taken from
            // debug information.
            self.locals.push(Local {
                name: "arg".to_owned(),
                stack_offset: num_params,
                declared: None,
            });
        }
        self.local_end = frame;
        Ok(params)
    }
}

/// Statements and dispatch.
impl<'a> Parser<'a> {
    /// Format the location of an instruction for error messages.
    fn location(&self, ip: Ip) -> String {
        format!("{}@ip{ip}", self.path)
    }

    /// Parse the statements of a block, from `start` to `scope.end`.
    ///
    /// A backward jump target at a statement boundary is a loop head. At
    /// `skip_loop_head`, the head of a loop whose body this is, only a loop
    /// nested directly at the start of a `repeat` body is one.
    fn parse_statements(
        &mut self,
        start: Ip,
        scope: Scope,
        skip_loop_head: Option<Ip>,
    ) -> Result<()> {
        self.with_nesting(start, |parser| {
            parser.parse_statement_list(start, scope, skip_loop_head)
        })
    }

    /// Run `parse` one nesting level deeper, or fail at `start` if that
    /// exceeds `max_nesting`.
    fn with_nesting(
        &mut self,
        start: Ip,
        parse: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        if self.nesting >= self.max_nesting {
            return Error::new_parser(format!(
                "code is nested more than {} levels deep",
                self.max_nesting
            ))
            .at(self.location(start))
            .into();
        }
        self.nesting += 1;
        let result = parse(self);
        self.nesting -= 1;
        result
    }

    fn parse_statement_list(
        &mut self,
        start: Ip,
        scope: Scope,
        skip_loop_head: Option<Ip>,
    ) -> Result<()> {
        let mut ip = start;
        while ip < scope.end {
            let looped = if skip_loop_head != Some(ip) {
                self.parse_loop(ip, scope.end)
            } else if scope.until_head == Some(ip) {
                self.parse_loop_starting_repeat_body(ip, scope.end)
            } else {
                Ok(None)
            }
            .map_err(|error| error.at(self.location(ip)))?;
            ip = match looped {
                Some(next) => next,
                None => self.parse_instruction(ip, Mode::Block(scope))?,
            };
        }
        if ip != scope.end {
            return Error::new_parser(format!(
                "statement runs past the end of its block at ip{}",
                scope.end
            ))
            .at(self.location(ip))
            .into();
        }
        Ok(())
    }

    /// Parse the instructions of an expression in `[start, end)`.
    fn parse_expression(&mut self, start: Ip, end: Ip) -> Result<()> {
        let mut ip = start;
        self.with_nesting(start, |parser| {
            while ip < end {
                ip = parser.parse_instruction(ip, Mode::Expr)?;
            }
            Ok(())
        })?;
        if ip != end {
            return Error::new_parser(format!("expression runs past its end at ip{end}"))
                .at(self.location(ip))
                .into();
        }
        Ok(())
    }

    /// Parse the instruction at `ip`, or the construct that it starts, and
    /// return the instruction to continue at.
    fn parse_instruction(&mut self, ip: Ip, mode: Mode) -> Result<Ip> {
        self.parse_instruction_at(ip, mode)
            .map_err(|error| error.at(self.location(ip)))
    }

    fn parse_instruction_at(&mut self, ip: Ip, mode: Mode) -> Result<Ip> {
        let op = self
            .cfg
            .op(ip)
            .ok_or_else(|| Error::new_parser("instruction is outside the function"))?;
        match self.cfg.branch(ip) {
            Some(Branch::Cond { test, .. }) => return self.parse_condition(ip, test, mode),
            Some(Branch::Jump { target }) => return self.parse_break(ip, target, mode, 0),
            Some(Branch::ForPrep { target }) => return self.parse_numeric_for(ip, target, mode),
            Some(Branch::LForPrep { target }) => return self.parse_generic_for(ip, target, mode),
            Some(Branch::ForLoop { .. } | Branch::LForLoop { .. } | Branch::PushNilJump { .. }) => {
                return Error::new_parser(format!(
                    "{} is outside the construct that it belongs to",
                    op_name(op)
                ))
                .into()
            }
            None => {}
        }

        // A store, or a `POP` of surplus values right before one, may start
        // a multiple assignment. A `POP` before a `break` belongs to the
        // `break` instead.
        if let (Mode::Block(scope), true) = (mode, is_store(op) || matches!(op, Op::Pop { .. })) {
            let break_follows = matches!(op, Op::Pop { .. })
                && matches!(self.cfg.branch(ip.offset(1)), Some(Branch::Jump { .. }));
            if !break_follows {
                if let Some(next) = self.parse_multiple_assignment(ip, scope)? {
                    return Ok(next);
                }
            }
        }

        match op {
            Op::End => Error::new_parser("OP_END before the end of the function").into(),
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
            Op::Pop { n } => {
                if let Some(next) = self.parse_break_after_pop(ip, *n, mode)? {
                    return Ok(next);
                }
                self.parse_pop(ip, *n, mode)
            }
            Op::PushInt { value } => self.push_expr(ip, Expr::Literal(Lit::Int(*value))),
            Op::PushString { string_id } => self.parse_push_string(ip, *string_id),
            Op::PushNum { number_id } => self.parse_push_number(ip, *number_id, false),
            Op::PushNegNum { number_id } => self.parse_push_number(ip, *number_id, true),
            Op::PushUpvalue { upvalue } => self.parse_push_upvalue(ip, *upvalue),
            Op::Closure {
                prototype_id,
                upvalue_count,
            } => self.parse_closure(ip, *prototype_id, *upvalue_count),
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
            } => return self.parse_set_table(ip, *table_offset, *pop_count, mode),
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
            unsupported => Err(Error::new_parser(format!(
                "unsupported opcode during parsing: {unsupported:?}"
            ))),
        }?;
        Ok(ip.offset(1))
    }
}

/// Name of an instruction's opcode for error messages.
fn op_name(op: &Op) -> String {
    op.to_string()
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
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
    fn string_constant(&self, string_id: u32) -> Result<&'a [u8]> {
        let proto: &'a Proto = self.proto;
        let index = usize::try_from(string_id)
            .map_err(|_| Error::new_parser("string constant index cannot be represented"))?;
        proto
            .constants
            .strings
            .get(index)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::new_parser(format!("string constant {string_id} is missing")))
    }

    /// Look up a string constant that names a global or a method.
    ///
    /// Such a name is written bare, where the source has no escapes, so it
    /// must be text. Constants used as values or keys have no such limit.
    fn name_constant(&self, string_id: u32) -> Result<&'a str> {
        let bytes = self.string_constant(string_id)?;
        std::str::from_utf8(bytes).map_err(|_| {
            Error::new_parser(format!("name \"{}\" is not UTF-8", bytes.escape_ascii()))
        })
    }

    fn emit_node(&mut self, ip: Ip, node: Node) -> Result<()> {
        let nodes = self
            .nodes
            .get_mut(ip.as_usize())
            .ok_or_else(|| Error::new_parser("instruction has no syntax node slot"))?;
        nodes.push(node);
        Ok(())
    }

    /// Position of the next node that [`Self::emit_node`] adds at `ip`.
    fn next_node_position(&self, ip: Ip) -> Result<NodePosition> {
        let nodes = self
            .nodes
            .get(ip.as_usize())
            .ok_or_else(|| Error::new_parser("instruction has no syntax node slot"))?;
        Ok(NodePosition {
            ip,
            index: nodes.len(),
        })
    }

    /// Take the nodes from position `start` up to and including those of
    /// the instruction at `last`.
    fn take_nodes(&mut self, start: NodePosition, last: Ip) -> Result<Vec<Node>> {
        let mut slots = self
            .nodes
            .get_mut(start.ip.as_usize()..=last.as_usize())
            .unwrap_or_default()
            .iter_mut();
        let first = slots
            .next()
            .filter(|nodes| start.index <= nodes.len())
            .ok_or_else(|| Error::new_parser("declaration is not among the syntax nodes"))?;
        let mut nodes = first.split_off(start.index);
        nodes.extend(slots.flat_map(std::mem::take));
        Ok(nodes)
    }

    /// Name of the local in `stack_offset` at `ip` from the chunk's debug
    /// information, if it has any.
    ///
    /// The debug locals active at `ip` are in stack order, because the
    /// compiler registers each local as it allocates its slot. A debug name
    /// that is not a valid Lua name, such as the hidden `(limit)` of a `for`
    /// loop, is not returned: it cannot be written in source.
    fn debug_local_name(&self, stack_offset: u32, ip: Ip) -> Option<String> {
        let index = usize::try_from(stack_offset).ok()?;
        self.proto
            .locals
            .iter()
            .filter(|local| local.startpc <= ip.0 && ip.0 < local.endpc)
            .nth(index)
            .map(|local| local.varname.clone())
            .filter(|name| is_lua_name(name))
    }

    /// Number of locals active at `ip` according to the chunk's debug
    /// information.
    fn debug_local_count(&self, ip: Ip) -> usize {
        self.proto
            .locals
            .iter()
            .filter(|local| local.startpc <= ip.0 && ip.0 < local.endpc)
            .count()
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

        let name = self
            .debug_local_name(stack_offset, ip)
            .unwrap_or_else(|| self.local_namer.next());
        self.locals.push(Local {
            name: name.clone(),
            stack_offset,
            declared: None,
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
        let declared = self.next_node_position(ip)?;
        let name = self.bind_next_local(ip, declared)?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::LocalVar(LocalVar {
                names: vec![Ident::new(&name)],
                values: vec![rhs],
            })),
        )?;
        Ok(name)
    }

    /// Make the slot at the end of the active locals a new local, named at
    /// `ip` and declared by the statement at `declared`, and return its name.
    ///
    /// The closures created after `declared` are in the scope of the local.
    /// A generated name avoids the names generated in them, which were chosen
    /// before the local was known. A closure at `declared` itself is the
    /// local's own initializer, where the local is not visible yet.
    fn bind_next_local(&mut self, ip: Ip, declared: NodePosition) -> Result<String> {
        let stack_offset = self.local_end;
        let name = self.debug_local_name(stack_offset, ip).unwrap_or_else(|| {
            self.local_namer.next_avoiding(|name| {
                self.closures
                    .iter()
                    .rev()
                    .take_while(|closure| closure.ip > declared.ip)
                    .any(|closure| closure.names.contains(name))
            })
        });
        self.local_end = self
            .local_end
            .checked_add(1)
            .ok_or_else(|| Error::new_parser("local stack size overflows"))?;
        self.locals.push(Local {
            name: name.clone(),
            stack_offset,
            declared: Some(declared),
        });
        Ok(name)
    }

    /// Declare the pending values up to and including stack offset
    /// `stack_offset` as locals, each with its value as initializer.
    ///
    /// The values of a call adjusted to several results are declared
    /// together, `local a, b = f()`, even past `stack_offset`: written
    /// separately, the call would provide only one value.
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
            let origin = value.origin;
            let (values, slots) = match value.slot {
                Slot::MultiCall { call, results } => (vec![Expr::Call(call)], results),
                slot => (vec![StackValue { slot, origin }.into_expr()?], 1),
            };
            let declared = self.next_node_position(origin)?;
            let mut names = vec![Ident::new(self.bind_next_local(ip, declared)?)];
            for _ in 1..slots {
                match self.stack.first() {
                    Some(StackValue {
                        slot: Slot::MoreResults,
                        ..
                    }) => {
                        self.stack.remove(0);
                    }
                    _ => {
                        return Error::new_parser(format!(
                            "call at ip{origin} is missing one of its {slots} results"
                        ))
                        .into()
                    }
                }
                names.push(Ident::new(self.bind_next_local(ip, declared)?));
            }
            self.emit_node(
                origin,
                Node::Stmt(Stmt::LocalVar(LocalVar { names, values })),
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
        let name = self.name_constant(string_id)?;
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
            self.emit_node(ip, Node::Stmt(assignment(Var::Name(Ident::new(name)), rhs)))?;
        }
        Ok(())
    }

    fn parse_set_global(&mut self, ip: Ip, string_id: u32) -> Result<()> {
        let name = self.name_constant(string_id)?;
        let rhs = self.pop_expr()?;
        self.emit_node(ip, Node::Stmt(assignment(Var::Name(Ident::new(name)), rhs)))
    }

    /// `OP_PUSHUPVALUE U`: `- -> Upvalue[u]`, written `%name`.
    fn parse_push_upvalue(&mut self, ip: Ip, upvalue: u32) -> Result<()> {
        let name = usize::try_from(upvalue)
            .ok()
            .and_then(|index| self.upvalues.get(index))
            .ok_or_else(|| {
                Error::new_parser(if self.upvalues.is_empty() {
                    format!("upvalue {upvalue} is read by a function without upvalues")
                } else {
                    format!(
                        "upvalue {upvalue} is out of range: the closure captures {}",
                        self.upvalues.len()
                    )
                })
            })?;
        let expr = Expr::Upvalue(Ident::new(name));
        self.push_expr(ip, expr)
    }

    /// `OP_CLOSURE A B`: `v_1..v_B -> closure(KPROTO[a], v_1..v_B)`.
    ///
    /// The `B` values become the nested function's upvalues. `pushclosure`
    /// in `lparser.c` pushes each with `OP_GETLOCAL` or `OP_GETGLOBAL`, so
    /// each must be a variable read; its name is the upvalue's name. The
    /// nested function is parsed here, where the names of its enclosing
    /// locals are known. Values still pending on the operand stack may become
    /// locals later, so the names generated in the function are kept for
    /// [`Self::bind_next_local`] to avoid.
    fn parse_closure(&mut self, ip: Ip, prototype_id: u32, upvalue_count: u32) -> Result<()> {
        let proto: &'a Proto = self.proto;
        let nested = usize::try_from(prototype_id)
            .ok()
            .and_then(|index| proto.constants.protos.get(index))
            .ok_or_else(|| Error::new_parser(format!("prototype {prototype_id} is missing")))?;
        let count = usize::try_from(upvalue_count)
            .map_err(|_| Error::new_parser("closure upvalue count cannot be represented"))?;
        if count > self.stack.len() {
            return Err(err_stack_underflow());
        }

        let captured = self.stack.split_off(self.stack.len() - count);
        let mut upvalues = Vec::with_capacity(count);
        for (index, value) in captured.into_iter().enumerate() {
            let read_by = self.cfg.op(value.origin);
            match &value.slot {
                Slot::Expr(Expr::Access(name))
                    if matches!(read_by, Some(Op::GetLocal { .. } | Op::GetGlobal { .. })) =>
                {
                    upvalues.push(name.as_str().to_owned());
                }
                _ => {
                    return Error::new_parser(format!(
                        "upvalue {index} of the closure, pushed at ip{}, is not a local or \
                         global variable",
                        value.origin
                    ))
                    .into()
                }
            }
        }

        let first_param_is_self = self.is_inferred_method(ip, nested, &upvalues);
        let mut outer = self.local_namer.outer.clone();
        outer.extend(self.locals.iter().map(|local| local.name.clone()));
        let mut parser = Parser::nested(
            nested,
            format!("{}.kproto[{prototype_id}]", self.path),
            upvalues,
            Rc::clone(&self.reserved),
            outer,
        );
        parser.nesting = self.nesting;
        parser.max_nesting = self.max_nesting;
        parser.methods = Rc::clone(&self.methods);
        parser.first_param_is_self = first_param_is_self;
        let function = parser.parse_function()?;
        let mut names = parser.local_namer.generated;
        names.extend(parser.closures.into_iter().flat_map(|inner| inner.names));
        self.closures.push(ClosureNames { ip, names });
        self.push_expr(ip, Expr::Function(Box::new(function)))
    }

    /// Check whether the function created by the `OP_CLOSURE` at `ip` is
    /// inferred to be a method, whose first parameter is named `self`.
    ///
    /// Must be called when the closure's upvalues have been popped and the
    /// closure has not been pushed yet. The function is a method if:
    ///
    /// - The next instruction is `OP_SETTABLE 3 3`, which stores the closure
    ///   in the table and key now on top of the stack, and these are a
    ///   variable and a name, as in `function t.m`.
    /// - The chunk calls a method of that name.
    /// - It has a parameter, and no debug names that say otherwise.
    /// - It has no upvalue `self`, as a method created in another method can
    ///   have. `pushupvalue` in `lparser.c` looks for `%self` in the function
    ///   itself first, and rejects it when it finds a local there.
    fn is_inferred_method(&self, ip: Ip, function: &Proto, upvalues: &[String]) -> bool {
        let stored_in_field = matches!(
            self.cfg.op(ip.offset(1)),
            Some(Op::SetTable {
                table_offset: 3,
                pop_count: 3
            })
        );
        let [.., table, key] = self.stack.as_slice() else {
            return false;
        };
        let (Slot::Expr(Expr::Access(_)), Slot::Expr(Expr::Literal(Lit::Str(key)))) =
            (&table.slot, &key.slot)
        else {
            return false;
        };
        stored_in_field
            && as_lua_name(key).is_some_and(|name| self.methods.contains(name))
            && function.num_params > 0
            && function.locals.is_empty()
            && !upvalues.iter().any(|name| name == "self")
    }

    /// `OP_POP U`: `a_u..a_1 -> -`, at the end of a block with `U` locals.
    ///
    /// `block` in `lparser.c` removes the locals of a block with one
    /// `OP_POP`. Values still pending on the operand stack are locals whose
    /// declarations have not been seen, as at any statement boundary. The
    /// statements from the first removed local's declaration on become a
    /// `do ... end` block; [`Self::parse_nested_block`] drops the `do` when
    /// the block is the end of an enclosing statement's own block.
    ///
    /// A declaration with more values than names also pops, and compiles
    /// the same as a declaration followed by a block:
    ///
    /// ```lua
    /// local a = 1, 2
    /// local a = 1 do local b = 2 end
    /// ```
    ///
    /// The second form is written for both, so surplus values are kept.
    ///
    /// The pops of an assignment and of a `break` do not end a block; they
    /// are handled by [`Self::parse_multiple_assignment`] and
    /// [`Self::parse_break_after_pop`].
    fn parse_pop(&mut self, ip: Ip, count: u32, mode: Mode) -> Result<()> {
        let Mode::Block(scope) = mode else {
            return Error::new_parser("POP inside an expression").into();
        };
        if count == 0 {
            return Error::new_parser("POP must remove at least one value").into();
        }
        let depth = self.depth()?;
        let base = depth.checked_sub(count).ok_or_else(err_stack_underflow)?;

        // Debug locals are active up to the pop that ends their block, but
        // only after the pop of a declaration's surplus values.
        let ends_block = u32::try_from(self.debug_local_count(ip)) == Ok(depth);
        self.promote_pending_locals(if ends_block { ip } else { ip.offset(1) })?;

        let declared = |stack_offset: u32| {
            self.locals
                .iter()
                .find(|local| local.stack_offset == stack_offset)
                .and_then(|local| local.declared)
        };
        let Some(first) = declared(base).filter(|first| first.ip >= scope.start) else {
            return Error::new_parser(format!(
                "POP of {count} values removes stack slot {base}, which is not a local \
                 declared in the same block"
            ))
            .into();
        };
        if base.checked_sub(1).and_then(declared) == Some(first) {
            return Error::new_parser(format!(
                "POP of {count} values removes only some of the locals declared at ip{}",
                first.ip
            ))
            .into();
        }

        let nodes = self.take_nodes(first, ip)?;
        self.unbind_locals(count);
        self.emit_node(first.ip, Node::Stmt(Stmt::Block(block_of(nodes))))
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

    /// `OP_CONCAT U`: `v_1..v_u -> v_1 .. v_2 .. ... .. v_u`.
    ///
    /// The chain is built right-nested, `v_1 .. (v_2 .. v_3)`, as `..` is
    /// right-associative. Compiling it emits the inner `OP_CONCAT 2` right
    /// before the outer one, and `luaK_code2` in `lcode.c` merges each
    /// `OP_CONCAT` into an `OP_CONCAT` just before it, which restores
    /// `OP_CONCAT U`. A left-nested chain would push `v_3` between the two
    /// and compile to separate instructions.
    fn parse_concat(&mut self, ip: Ip, count: u32) -> Result<()> {
        let count = usize::try_from(count)
            .map_err(|_| Error::new_parser("CONCAT count cannot be represented"))?;
        if count == 0 {
            return Error::new_parser("CONCAT must consume at least one value").into();
        }
        let mut values = self.pop_exprs(count)?.into_iter().rev();
        let mut expression = values.next().ok_or_else(err_stack_underflow)?;
        for value in values {
            expression = Expr::Binary(Box::new(BinExpr {
                op: BinOp::Concat,
                lhs: value,
                rhs: expression,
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
            let args = expression_list(std::mem::take(&mut self.stack))?;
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
        let args = expression_list(values)?;
        Ok(Call { name, method, args })
    }

    /// `OP_CALL A B`: `f(at a) v_1..v_n -> r_1..r_b`.
    ///
    /// `B = 0` is a call statement and `B = 1` a call expression.
    /// `B = MULT_RET` keeps all results; the compiler emits it only for the
    /// last expression of an argument or return list, and the instruction
    /// right after consumes it (see [`Slot::OpenCall`]). Other counts end
    /// the value list of a multiple assignment or declaration (see
    /// [`Slot::MultiCall`]).
    ///
    /// A call without results right before a store is not a statement but
    /// the discarded last value of an assignment, as in `a = f(), g()`: a
    /// statement always pushes a value before it stores one.
    fn parse_call(&mut self, ip: Ip, stack_offset: u32, results: u32) -> Result<()> {
        let call = Box::new(self.take_call_operands(ip, stack_offset)?);
        match results {
            0 if self.cfg.op(ip.offset(1)).is_some_and(is_store) => {
                self.push_slot(ip, Slot::Discarded(call))
            }
            0 => self.emit_node(ip, Node::Stmt(Stmt::Call(call))),
            1 => self.push_expr(ip, Expr::Call(call)),
            MULT_RET => self.push_slot(ip, Slot::OpenCall(call)),
            _ => {
                let count = usize::try_from(results)
                    .map_err(|_| Error::new_parser("call result count cannot be represented"))?;
                self.reserve_stack(count)?;
                self.push_slot(ip, Slot::MultiCall { call, results })?;
                for _ in 1..count {
                    self.push_slot(ip, Slot::MoreResults)?;
                }
                Ok(())
            }
        }
    }

    /// `OP_TAILCALL A B`: `return v_b..v_(a-1), f(at a)(v_1..v_n)`.
    ///
    /// The compiler fuses an open `OP_CALL A MULT_RET` with the `OP_RETURN B`
    /// that follows it. `B` is the return base, the number of active locals,
    /// so the values between it and the call are the leading return values,
    /// as in `return x, f()`.
    fn parse_tail_call(&mut self, ip: Ip, stack_offset: u32, return_offset: u32) -> Result<()> {
        if return_offset > stack_offset {
            return Error::new_parser(format!(
                "tail-call return offset {return_offset} is above its function at {stack_offset}"
            ))
            .into();
        }
        self.promote_locals_below(return_offset, ip)?;
        let call = self.take_call_operands(ip, stack_offset)?;
        let mut values = self.take_return_values(ip, return_offset)?;
        values.push(Expr::Call(Box::new(call)));
        self.emit_node(ip, Node::Stmt(Stmt::Return(values)))
    }

    /// `OP_RETURN U`: returns the values from stack offset `U` to the top.
    fn parse_return(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {
        self.promote_locals_below(stack_offset, ip)?;
        let values = self.take_return_values(ip, stack_offset)?;
        self.emit_node(ip, Node::Stmt(Stmt::Return(values)))
    }

    /// Declare the pending values below stack offset `stack_offset` as
    /// locals.
    ///
    /// `retstat` returns from the number of active locals, so every value
    /// below the return base is a local, even if its declaration has not
    /// been seen yet, such as `local x = 1` before `return 2`.
    fn promote_locals_below(&mut self, stack_offset: u32, ip: Ip) -> Result<()> {
        match stack_offset.checked_sub(1) {
            Some(top) if top >= self.local_end => self.promote_stack_locals(top, ip),
            _ => Ok(()),
        }
    }

    /// Take the values from stack offset `stack_offset` to the top as a
    /// return list.
    fn take_return_values(&mut self, ip: Ip, stack_offset: u32) -> Result<Vec<Expr>> {
        let mut values = Vec::new();
        if stack_offset < self.local_end {
            for offset in stack_offset..self.local_end {
                let name = self.local_name(offset, ip)?;
                values.push(Expr::Access(Ident::new(name)));
            }
            values.extend(expression_list(std::mem::take(&mut self.stack))?);
        } else {
            let relative = usize::try_from(stack_offset - self.local_end)
                .map_err(|_| Error::new_parser("return stack offset cannot be represented"))?;
            if relative > self.stack.len() {
                return Error::new_parser(format!(
                    "return stack offset {stack_offset} is outside the active operand stack"
                ))
                .into();
            }
            values.extend(expression_list(self.stack.split_off(relative))?);
        }
        Ok(values)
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
        let name = Ident::new(self.name_constant(string_id)?);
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
    /// merges a following `OP_POP n` into `B = 3 + n` (see
    /// [`Self::parse_merged_pop`]). Values between the key and `v` (`A > 3`)
    /// only occur in multiple assignments such as `t.x, y = 1, 2`, which
    /// [`Self::parse_multiple_assignment`] parses.
    fn parse_set_table(
        &mut self,
        ip: Ip,
        table_offset: u32,
        pop_count: u32,
        mode: Mode,
    ) -> Result<Ip> {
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
            Node::Stmt(assignment(Var::Index(Box::new(Index { table, key })), rhs)),
        )?;
        self.parse_merged_pop(ip, pop_count - 3, mode)
    }

    /// Parse the `OP_POP` of `count` values that the compiler merged into
    /// the `OP_SETTABLE` at `store`, if `count` is not zero, and return the
    /// instruction to continue at.
    ///
    /// `luaK_code2` in `lcode.c` merges any `OP_POP` right after an
    /// `OP_SETTABLE` into its `B` operand. Like a separate `OP_POP`, it
    /// removes the locals of a block that ends, or belongs to a `break`.
    ///
    /// Several pops may be merged into one store. The pops of nested blocks
    /// that end together are treated as one block, which compiles the same.
    /// In `do local x = 1 t.x = x end break`, the pop of the block comes
    /// first, and the dead `OP_PUSHNIL n` of the `break` tells its share.
    fn parse_merged_pop(&mut self, store: Ip, count: u32, mode: Mode) -> Result<Ip> {
        if count > 0 {
            let break_pops = self
                .break_pops_after(store, mode)
                .map(|(break_pops, _)| break_pops.min(count));
            if let Some(break_pops) = break_pops {
                if break_pops < count {
                    self.parse_pop(store, count - break_pops, mode)?;
                }
                if let Some(next) = self.parse_break_after_pop(store, break_pops, mode)? {
                    return Ok(next);
                }
            }
            self.parse_pop(store, count, mode)?;
        }
        Ok(store.offset(1))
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

    /// Parse the multiple assignment starting at `ip`, if one does, and
    /// return the instruction after it.
    ///
    /// `assignment` in `lparser.c` compiles `v_1, ..., v_n = e_1, ..., e_m`
    /// as:
    ///
    /// ```text
    /// t_i k_i (each indexed v_i, in order)    e_1 .. e_m    [POP m - n]
    /// store v_n  ..  store v_1    [POP 2k]
    /// ```
    ///
    /// Values are adjusted to `n` first: missing ones are pushed as `nil`
    /// (merged into the pushes of the values), surplus ones are popped, and
    /// a last call is adjusted to the missing count (see
    /// [`Slot::MultiCall`]) or, with no values missing, to none (see
    /// [`Slot::Discarded`]). Then the stores run from the last target to the
    /// first. A table store `OP_SETTABLE A 1` pops only its value, leaving
    /// the table and key of each of the `k` indexed targets below as
    /// garbage, so its `A` is `2 * (indexed targets after it) + j + 2` for
    /// target `v_j`. The `OP_POP 2k` that removes the garbage is merged
    /// into the last store when that is a table store, and so is an
    /// `OP_POP` after the statement (see [`Self::parse_merged_pop`]).
    ///
    /// Statements push before they store, so consecutive stores are always
    /// one statement. A single store without surplus values is left to the
    /// single-assignment parsers.
    fn parse_multiple_assignment(&mut self, ip: Ip, scope: Scope) -> Result<Option<Ip>> {
        let (surplus, first) = match self.cfg.op(ip) {
            Some(Op::Pop { n }) => (*n, ip.offset(1)),
            _ => (0, ip),
        };
        let mut stores: Vec<(Ip, Op)> = Vec::new();
        let mut at = first;
        while at < scope.end {
            let Some(op) = self.cfg.op(at).filter(|op| is_store(op)) else {
                break;
            };
            stores.push((at, op.clone()));
            at = at.offset(1);
            if matches!(op, Op::SetTable { pop_count, .. } if *pop_count != 1) {
                break;
            }
        }
        let discarded = matches!(
            self.stack.last(),
            Some(StackValue {
                slot: Slot::Discarded(_),
                ..
            })
        );
        if stores.is_empty() || (stores.len() == 1 && surplus == 0 && !discarded) {
            return Ok(None);
        }

        let target_count = u32::try_from(stores.len())
            .map_err(|_| Error::new_parser("assignment target count cannot be represented"))?;
        let indexed = stores
            .iter()
            .filter(|(_, op)| matches!(op, Op::SetTable { .. }))
            .count();
        let garbage = u32::try_from(indexed * 2)
            .map_err(|_| Error::new_parser("assignment target count cannot be represented"))?;

        // Check the table stores' operands, and find the garbage `OP_POP`.
        let mut garbage_seen = 0;
        let mut merged_pop = None;
        for (index, (store_ip, op)) in stores.iter().enumerate() {
            let Op::SetTable {
                table_offset,
                pop_count,
            } = op
            else {
                continue;
            };
            let position = target_count - u32::try_from(index).unwrap_or(u32::MAX);
            let expected_offset = garbage_seen + position + 2;
            let is_last = index + 1 == stores.len();
            let expected_pops = if is_last { 1 + garbage } else { 1 };
            let extra_pops = pop_count.checked_sub(expected_pops);
            if is_last {
                merged_pop = extra_pops.map(|count| (*store_ip, count));
            }
            if *table_offset != expected_offset
                || !extra_pops.is_some_and(|extra| extra == 0 || is_last)
            {
                return Error::new_parser(format!(
                    "SETTABLE A={table_offset} B={pop_count} at ip{store_ip} does not store \
                     target {position} of a {target_count}-target assignment \
                     (expected A={expected_offset} B={expected_pops})"
                ))
                .into();
            }
            garbage_seen += 2;
        }
        let ends_with_table_store = matches!(stores.last(), Some((_, Op::SetTable { .. })));
        let mut next = at;
        if garbage > 0 && !ends_with_table_store {
            match self.cfg.op(at) {
                Some(Op::Pop { n }) if *n == garbage && at < scope.end => next = at.offset(1),
                _ => {
                    return Error::new_parser(format!(
                        "assignment leaves the {garbage} table and key values of its \
                         indexed targets on the stack"
                    ))
                    .into()
                }
            }
        }

        // The statement's own slots: target tables and keys, values, and
        // surplus values. A discarded call takes no slot.
        let discarded = if discarded { self.stack.pop() } else { None };
        let total = usize::try_from(garbage + target_count + surplus)
            .map_err(|_| Error::new_parser("assignment size cannot be represented"))?;
        if total > self.stack.len() {
            return Err(err_stack_underflow());
        }
        let statement_base = self
            .depth()?
            .checked_sub(u32::try_from(total).unwrap_or(u32::MAX))
            .ok_or_else(err_stack_underflow)?;

        // Local targets below the statement may still be undeclared.
        for (store_ip, op) in &stores {
            if let Op::SetLocal { stack_offset } = op {
                if *stack_offset >= statement_base {
                    return Error::new_parser(format!(
                        "SETLOCAL at ip{store_ip} stores into a value of its own assignment"
                    ))
                    .into();
                }
                if *stack_offset >= self.local_end {
                    self.promote_stack_locals(*stack_offset, ip)?;
                }
            }
        }

        let mut slots = self.stack.split_off(self.stack.len() - total).into_iter();
        let mut prefixes = Vec::with_capacity(indexed * 2);
        for _ in 0..indexed * 2 {
            prefixes.push(slots.next().ok_or_else(err_stack_underflow)?.into_expr()?);
        }
        let mut prefixes = prefixes.into_iter();
        let mut values: Vec<StackValue> = slots.collect();
        values.extend(discarded);
        let values = value_list(values)?;

        // Targets in source order are the stores in reverse.
        let mut targets = Vec::with_capacity(stores.len());
        for (_, op) in stores.iter().rev() {
            targets.push(match op {
                Op::SetLocal { stack_offset } => {
                    Var::Name(Ident::new(self.local_name(*stack_offset, ip)?))
                }
                Op::SetGlobal { string_id } => {
                    Var::Name(Ident::new(self.name_constant(*string_id)?))
                }
                _ => {
                    let (Some(table), Some(key)) = (prefixes.next(), prefixes.next()) else {
                        return Err(err_stack_underflow());
                    };
                    Var::Index(Box::new(Index { table, key }))
                }
            });
        }
        self.emit_node(
            ip,
            Node::Stmt(Stmt::Assign(Box::new(Assign { targets, values }))),
        )?;
        match merged_pop {
            Some((store, count)) => self
                .parse_merged_pop(store, count, Mode::Block(scope))
                .map(Some),
            None => Ok(Some(next)),
        }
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
            Slot::OpenCall(_) => Error::new_parser(format!(
                "call at ip{} keeps all of its results, but its value is used \
                 where only the last value of an argument or return list may be",
                self.origin
            ))
            .into(),
            Slot::MultiCall { results, .. } => Error::new_parser(format!(
                "call at ip{} is adjusted to {results} results, but only one of them is used",
                self.origin
            ))
            .into(),
            Slot::MoreResults => Error::new_parser(format!(
                "extra result of the call at ip{} is used on its own",
                self.origin
            ))
            .into(),
            Slot::Discarded(_) => Error::new_parser(format!(
                "call at ip{} returns no value, but its value is used",
                self.origin
            ))
            .into(),
        }
    }
}

/// Convert the value list of an assignment or declaration, bottom value
/// first, into expressions.
///
/// A call adjusted to several results ([`Slot::MultiCall`] and its
/// [`Slot::MoreResults`]) becomes one expression, and must end the list,
/// as `adjust_mult_assign` in `lparser.c` only adjusts the last value. A
/// discarded call ([`Slot::Discarded`]) must end it too.
fn value_list(values: Vec<StackValue>) -> Result<Vec<Expr>> {
    let count = values.len();
    let mut values = values.into_iter().enumerate();
    let mut exprs = Vec::new();
    while let Some((index, value)) = values.next() {
        match value.slot {
            Slot::MultiCall { call, results } => {
                let results = usize::try_from(results)
                    .map_err(|_| Error::new_parser("call result count cannot be represented"))?;
                if index + results != count {
                    return Error::new_parser(format!(
                        "call at ip{} provides {results} values but does not end its value list",
                        value.origin
                    ))
                    .into();
                }
                for (_, more) in values.by_ref() {
                    if !matches!(more.slot, Slot::MoreResults) {
                        return Error::new_parser(format!(
                            "value pushed at ip{} sits among the results of the call at ip{}",
                            more.origin, value.origin
                        ))
                        .into();
                    }
                }
                exprs.push(Expr::Call(call));
            }
            Slot::Discarded(call) if index + 1 == count => exprs.push(Expr::Call(call)),
            slot => exprs.push(
                StackValue {
                    slot,
                    origin: value.origin,
                }
                .into_expr()?,
            ),
        }
    }
    Ok(exprs)
}

/// Convert the values of an argument or return list, bottom value first,
/// into expressions.
///
/// Only the last value may be an open call ([`Slot::OpenCall`]), which
/// passes on all of its results. A call written last in such a list always
/// compiles to an open call, so a call truncated to one result
/// (`OP_CALL A 1`) cannot be last: Lua 4.0 has no syntax for it, because
/// parentheses do not truncate results as they do in Lua 5.
fn expression_list(values: impl IntoIterator<Item = StackValue>) -> Result<Vec<Expr>> {
    let mut values = values.into_iter().peekable();
    let mut exprs = Vec::new();
    while let Some(value) = values.next() {
        let last = values.peek().is_none();
        match value.slot {
            Slot::OpenCall(call) if last => exprs.push(Expr::Call(call)),
            Slot::Expr(Expr::Call(_)) if last => {
                return Error::new_parser(format!(
                    "call at ip{} returns one value but ends an argument or return list, \
                     which has no Lua 4.0 source form",
                    value.origin
                ))
                .into()
            }
            _ => exprs.push(value.into_expr()?),
        }
    }
    Ok(exprs)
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

/// Control flow.
///
/// Every construct is reconstructed from the shapes that `lparser.c` and
/// `lcode.c` emit. Instruction ranges are half-open: `[start, end)`.
impl<'a> Parser<'a> {
    /// Absolute operand-stack depth: active locals plus pending values.
    fn depth(&self) -> Result<u32> {
        u32::try_from(self.stack.len())
            .ok()
            .and_then(|pending| self.local_end.checked_add(pending))
            .ok_or_else(|| Error::new_parser("operand stack size overflows"))
    }

    /// Check that the operand stack has the depth the bytecode implies at
    /// `ip`.
    fn check_depth(&self, expected: u32, ip: Ip) -> Result<()> {
        let depth = self.depth()?;
        if depth != expected {
            return Error::new_parser(format!(
                "operand stack holds {depth} slots at ip{ip}, but the condition expects {expected}"
            ))
            .into();
        }
        Ok(())
    }

    /// Declare every value pending on the operand stack as a local.
    ///
    /// At a statement boundary the reference compiler keeps exactly the
    /// active locals on the stack (`fs->stacklevel == fs->nactloc`), so
    /// pending values there are locals whose declarations are still unseen.
    /// Declaring them before a nested block keeps the block from changing
    /// the stack below it.
    fn promote_pending_locals(&mut self, ip: Ip) -> Result<()> {
        if self.stack.is_empty() {
            return Ok(());
        }
        let top = self.depth()? - 1;
        self.promote_stack_locals(top, ip)
    }

    /// Collect the statements emitted in `[start, end)` into a block (see
    /// [`block_of`]).
    fn collect_block(&mut self, start: Ip, end: Ip) -> Block {
        let nodes = self
            .nodes
            .get_mut(start.as_usize()..end.as_usize())
            .map(|slots| slots.iter_mut().flat_map(std::mem::take).collect())
            .unwrap_or_default();
        block_of(nodes)
    }

    /// Parse a nested block in `[start, end)` and check that it leaves the
    /// operand stack and locals as it found them, as every branch of a
    /// structured statement must.
    fn parse_nested_block(
        &mut self,
        start: Ip,
        scope: Scope,
        skip_loop_head: Option<Ip>,
    ) -> Result<Block> {
        let before = (self.local_end, self.stack.len());
        self.parse_statements(start, scope, skip_loop_head)?;
        let after = (self.local_end, self.stack.len());
        if after != before {
            return Error::new_parser(format!(
                "block ending at ip{} leaves {} locals and {} pending values, \
                 but it began with {} locals and {} pending values",
                scope.end, after.0, after.1, before.0, before.1
            ))
            .into();
        }
        let mut block = self.collect_block(start, scope.end);
        // The `OP_POP` that ends this block has made a `do ... end` block of
        // the statements since its first local. That is this block itself,
        // not a nested one: at most one level is dropped, because a nested
        // block has an `OP_POP` of its own.
        if let Some(Node::Stmt(Stmt::Block(_))) = block.nodes.last() {
            if let Some(Node::Stmt(Stmt::Block(own))) = block.nodes.pop() {
                block.nodes.extend(own.nodes);
            }
        }
        Ok(block)
    }

    /// Parse a block that is one branch of a statement.
    fn parse_branch(&mut self, start: Ip, end: Ip) -> Result<Block> {
        let scope = Scope {
            start,
            end,
            until_head: None,
        };
        self.parse_nested_block(start, scope, None)
    }

    /// Check whether a jump to `target` leaves the innermost loop.
    fn is_break(&self, target: Ip) -> bool {
        self.loops
            .last()
            .is_some_and(|frame| self.cfg.chain_reaches(frame.exit, target))
    }

    /// `OP_JMP J` at statement level: `break`.
    ///
    /// Other unconditional jumps are consumed by the constructs they belong
    /// to. `breakstat` pops the locals of the blocks being left with an
    /// `OP_POP n` before the jump, possibly merged into an `OP_SETTABLE`
    /// (parsed by [`Self::parse_break_after_pop`]), and pushes `n` dead `nil`s after it to keep the compiler's stack
    /// count; neither changes the stack of the code that follows. `popped`
    /// is `n`, or zero for a `break` that leaves no locals.
    fn parse_break(&mut self, ip: Ip, target: Ip, mode: Mode, popped: u32) -> Result<Ip> {
        if !matches!(mode, Mode::Block(_)) {
            return Error::new_parser(format!("jump to ip{target} inside an expression")).into();
        }
        if !self.is_break(target) {
            return Error::new_parser(format!(
                "jump to ip{target} does not belong to a structured statement"
            ))
            .into();
        }
        self.emit_node(ip, Node::Stmt(Stmt::Break))?;
        let next = ip.offset(1);
        Ok(if popped > 0 { next.offset(1) } else { next })
    }

    /// Find the number of locals popped by the `break` right after `ip`, if
    /// there is one that pops locals, and its jump target.
    ///
    /// The instruction at `ip` does the popping: an `OP_POP n`, or an
    /// `OP_SETTABLE` that the `OP_POP n` was merged into. The dead
    /// `OP_PUSHNIL n` after the jump gives the number. Without it, the pop
    /// ended a block of its own, as in `do local x = 1 end break`.
    ///
    /// A jump at the end of the block is not a `break` either: it closes or
    /// skips part of the enclosing statement, and the pop before it removes
    /// the block's own locals.
    fn break_pops_after(&self, ip: Ip, mode: Mode) -> Option<(u32, Ip)> {
        let Mode::Block(scope) = mode else {
            return None;
        };
        let (jump, restore) = (ip.offset(1), ip.offset(2));
        match (self.cfg.branch(jump), self.cfg.op(restore)) {
            (Some(Branch::Jump { target }), Some(Op::PushNil { count }))
                if restore < scope.end && self.is_break(target) =>
            {
                Some((*count, target))
            }
            _ => None,
        }
    }

    /// Parse the `break` right after the `OP_POP popped` at `ip`, if the pop
    /// belongs to one (see [`Self::break_pops_after`]).
    ///
    /// The compiler merges an `OP_PUSHNIL` into one just before it. The dead
    /// `OP_PUSHNIL` of the `break` can therefore push more than `popped`
    /// values: `do break end local x` adds one. The rest are the values of
    /// the next statement.
    fn parse_break_after_pop(&mut self, ip: Ip, popped: u32, mode: Mode) -> Result<Option<Ip>> {
        match self.break_pops_after(ip, mode) {
            Some((count, target)) if count >= popped => {
                let jump = ip.offset(1);
                let next = self
                    .parse_break(jump, target, mode, popped)
                    .map_err(|error| error.at(self.location(jump)))?;
                if count > popped {
                    self.parse_push_nil(jump.offset(1), count - popped)?;
                }
                Ok(Some(next))
            }
            _ => Ok(None),
        }
    }

    /// A conditional jump: start of a condition cluster.
    fn parse_condition(&mut self, ip: Ip, test: Test, mode: Mode) -> Result<Ip> {
        let operands = test.operands();
        let base = self
            .depth()?
            .checked_sub(operands)
            .filter(|&base| base >= self.local_end)
            .ok_or_else(err_stack_underflow)?;
        // The `until` condition of the enclosing loop is recognized by its
        // exits, before the same jumps can be read as an `if`.
        let until = match mode {
            Mode::Block(Scope {
                end,
                until_head: Some(head),
                ..
            }) => self.discover_until(ip, base, head, end),
            _ => None,
        };
        let shape = match until {
            Some(shape) => shape,
            None => {
                let end = match mode {
                    Mode::Block(scope) => scope.end,
                    _ => self.cfg.end(),
                };
                self.discover_cluster(ip, base, end)?
            }
        };
        match shape {
            Shape::Value {
                atoms,
                tree,
                tail,
                end,
            } => self.parse_value_cluster(atoms, tree, tail, end, base),
            Shape::Statement {
                atoms,
                tree,
                body,
                exit,
            } => {
                let Mode::Block(scope) = mode else {
                    return Error::new_parser("statement condition inside an expression").into();
                };
                let exprs = self.parse_atoms(&atoms, base, true)?;
                let cond = build_tree(&tree, exprs, None)?;
                if body <= scope.end && scope.until_head == Some(exit) {
                    return self.parse_until(cond, body, scope);
                }
                let ranges = self.if_ranges(body, exit, scope)?;
                self.parse_if(ip, cond, ranges)
            }
        }
    }

    /// Parse the operands of a cluster's atoms, given that the first atom's
    /// operands are already on the operand stack, and return one expression
    /// per atom.
    ///
    /// For a statement condition, values pending below the first atom are
    /// declared as locals once its operands are taken.
    fn parse_atoms(&mut self, atoms: &[Atom], base: u32, statement: bool) -> Result<Vec<Expr>> {
        let mut exprs = Vec::with_capacity(atoms.len());
        for (index, atom) in atoms.iter().enumerate() {
            if let Some(previous) = index.checked_sub(1).map(|previous| &atoms[previous]) {
                self.parse_expression(previous.fallthrough(), atom.jump)?;
            }
            self.check_depth(base + atom.test.operands(), atom.jump)?;
            exprs.push(self.pop_atom(atom)?);
            if index == 0 && statement {
                self.promote_pending_locals(atom.jump)?;
            }
        }
        Ok(exprs)
    }

    /// Pop the operands of one atom as the expression it tests.
    fn pop_atom(&mut self, atom: &Atom) -> Result<Expr> {
        Ok(match atom.test {
            Test::Compare(op) => {
                let rhs = self.pop_expr()?;
                let lhs = self.pop_expr()?;
                Expr::Binary(Box::new(BinExpr { op, lhs, rhs }))
            }
            // `x ~= nil` compiles to `OP_JMPT`; in a value it yields `1`.
            Test::True if atom.boolean_exit => Expr::Binary(Box::new(BinExpr {
                op: BinOp::Ne,
                lhs: self.pop_expr()?,
                rhs: Expr::Literal(Lit::Nil),
            })),
            Test::True | Test::False | Test::OnTrue | Test::OnFalse => self.pop_expr()?,
        })
    }

    /// Parse a value cluster and push its expression; return its end.
    ///
    /// The trailing value of `a and b and c` is the cluster `b and c`, and so
    /// on. Clusters that end a trailing value are parsed in a loop, so that
    /// the length of such a chain is not limited by `max_nesting`.
    fn parse_value_cluster(
        &mut self,
        mut atoms: Vec<Atom>,
        mut tree: BoolTree,
        mut tail: ValueTail,
        end: Ip,
        base: u32,
    ) -> Result<Ip> {
        let origin = atoms
            .first()
            .map(|atom| atom.jump)
            .ok_or_else(|| Error::new_parser("value cluster has no atoms"))?;
        // Clusters whose trailing value is being parsed, outermost first.
        let mut enclosing = Vec::new();
        let mut value = loop {
            let exprs = self.parse_atoms(&atoms, base, false)?;
            let (start, value_end) = match tail {
                ValueTail::Boolean { .. } => break build_tree(&tree, exprs, None)?,
                ValueTail::Value { start, end } => (start, end),
                ValueTail::ValueThenBoolean { start, jump } => (start, jump),
            };
            match self.parse_trailing_value(start, value_end, base)? {
                Some(nested) => {
                    enclosing.push((tree, exprs));
                    (atoms, tree, tail) = nested;
                }
                None => {
                    self.check_depth(base + 1, value_end)?;
                    let value = self.pop_expr()?;
                    break build_tree(&tree, exprs, Some(value))?;
                }
            }
        };
        while let Some((tree, exprs)) = enclosing.pop() {
            value = build_tree(&tree, exprs, Some(value))?;
        }
        self.push_expr(origin, value)?;
        Ok(end)
    }

    /// Parse the trailing value of a cluster, in `[start, end)` above depth
    /// `base`.
    ///
    /// When the value is itself a cluster, stop at its first jump, with the
    /// operands of that jump on the operand stack, and return the cluster.
    fn parse_trailing_value(
        &mut self,
        start: Ip,
        end: Ip,
        base: u32,
    ) -> Result<Option<(Vec<Atom>, BoolTree, ValueTail)>> {
        let mut ip = start;
        while ip < end {
            if let Some(Branch::Cond { test, .. }) = self.cfg.branch(ip) {
                if self.depth()?.checked_sub(test.operands()) == Some(base) {
                    // Any error is found again, and reported, below.
                    if let Ok(Shape::Value {
                        atoms,
                        tree,
                        tail,
                        end: cluster_end,
                    }) = self.discover_cluster(ip, base, self.cfg.end())
                    {
                        if cluster_end == end {
                            return Ok(Some((atoms, tree, tail)));
                        }
                    }
                }
            }
            self.with_nesting(ip, |parser| {
                ip = parser.parse_instruction(ip, Mode::Expr)?;
                Ok(())
            })?;
        }
        if ip != end {
            return Error::new_parser(format!("expression runs past its end at ip{end}"))
                .at(self.location(ip))
                .into();
        }
        Ok(None)
    }

    /// Check whether an `else` block that starts with a `break` belongs to the
    /// test of one of `atoms` (see [`Cfg::threaded_else`]).
    ///
    /// The atoms are read as a condition that holds at `body` and fails at
    /// `exit`. When the body starts with a `break`, a jump to the `break`'s
    /// own target can be one to the body, as that of `a` in
    /// `if not a or b then break end`. It can also be the false exit of an
    /// `if` whose `else` block starts with another `break`:
    ///
    /// ```text
    /// if a then if b then break end A else do break end B end
    ///     a (false to loop exit); b (false to A); JMP loop exit; A; JMP end;
    ///     JMP loop exit; B; end:
    /// ```
    fn any_owns_else(
        &self,
        atoms: &[Atom],
        end: Ip,
        (body, exit): (Ip, Ip),
        loop_exit: Option<Ip>,
    ) -> bool {
        atoms.iter().any(|atom| {
            let target = atom.target;
            let threaded_to_body = target != body && self.cfg.chain_reaches(body, target);
            (target == exit || threaded_to_body)
                && self
                    .cfg
                    .threaded_else(atom.fallthrough(), end, target, loop_exit)
                    .is_some()
        })
    }

    /// Keep the `until` condition of a `repeat` loop, a condition in the loop
    /// body that fails back to the loop head and holds at `body`.
    fn parse_until(&mut self, cond: Expr, body: Ip, scope: Scope) -> Result<Ip> {
        if body != scope.end {
            return Error::new_parser(format!(
                "repeat condition ends at ip{body}, before the end of the loop at ip{}",
                scope.end
            ))
            .into();
        }
        self.until = Some(cond);
        Ok(body)
    }

    /// Find the blocks of the `if` statement whose condition holds when
    /// control reaches `body` and fails when it reaches `exit`:
    ///
    /// ```text
    /// if c then A end           c; A; exit:
    /// if c then A else B end    c; A; JMP end; exit: B; end:
    /// ```
    ///
    /// Jumps to an `OP_JMP` are threaded to that jump's target, so `exit` or
    /// `end` may lie past the enclosing block, or before it in a loop; they
    /// are then resolved through the jump that closes the enclosing block.
    fn if_ranges(&self, body: Ip, exit: Ip, scope: Scope) -> Result<IfRanges> {
        if body > scope.end {
            return Error::new_parser(format!(
                "condition runs past the end of its block at ip{}",
                scope.end
            ))
            .into();
        }

        // A `repeat` body is followed by the `until` condition, which ends at
        // `scope.end`. No statement of the body can end there, so a jump to
        // that point leaves the loop: it belongs to a `break`.
        let end = match scope.until_head {
            Some(_) => Ip(scope.end.0.saturating_sub(1)),
            None => scope.end,
        };
        let loop_exit = self.loops.last().map(|frame| frame.exit);
        let exit = self
            .cfg
            .threaded_else(body, end, exit, loop_exit)
            .or_else(|| self.cfg.contested_else(body, end, exit, loop_exit))
            .unwrap_or(exit);
        let Some(exit) = self.cfg.threaded_if_end(body, end, exit, loop_exit) else {
            return if exit < body {
                Error::new_parser(format!(
                    "backward conditional branch to ip{exit} does not close an enclosing loop"
                ))
            } else {
                Error::new_parser(format!(
                    "conditional branch to ip{exit} leaves the enclosing block ending at ip{end}"
                ))
            }
            .into();
        };
        // The instruction before the false exit may be the jump that skips
        // the `else` block.
        let escape = exit
            .0
            .checked_sub(1)
            .map(Ip)
            .filter(|&jump| jump >= body)
            .and_then(|jump| match self.cfg.branch(jump) {
                Some(Branch::Jump { target }) => Some((jump, target)),
                _ => None,
            });
        let (then_end, else_range, end) = match escape {
            Some((jump, target)) if exit <= target && target <= end => {
                let else_end = self
                    .cfg
                    .threaded_if_end(exit, end, target, loop_exit)
                    .unwrap_or(target);
                (jump, Some((exit, else_end)), else_end)
            }
            Some((jump, target)) if !self.is_break(target) => {
                match self.cfg.threaded_end(exit, end, target) {
                    Some(else_end) => (jump, Some((exit, else_end)), else_end),
                    None => (exit, None, exit),
                }
            }
            _ => (exit, None, exit),
        };
        Ok(IfRanges {
            then: (body, then_end),
            else_: else_range,
            end,
        })
    }

    /// Parse the blocks of an `if` statement whose condition `cond` has been
    /// parsed, and emit the statement at `at`.
    ///
    /// `elseif` is an `if` that forms the whole `else` block. Its clauses are
    /// parsed in a loop, so that the length of the chain is not limited by
    /// `max_nesting`.
    fn parse_if(&mut self, at: Ip, cond: Expr, ranges: IfRanges) -> Result<Ip> {
        let if_end = ranges.end;
        let mut clauses = Vec::new();
        let (mut cond, mut ranges) = (cond, ranges);
        let else_ = loop {
            let (body, then_end) = ranges.then;
            let then = self.parse_branch(body, then_end)?;
            clauses.push(IfClause { cond, then });
            let Some((start, else_end)) = ranges.else_ else {
                break None;
            };
            let Some(elseif) = self.find_elseif(start, else_end)? else {
                break Some(self.parse_branch(start, else_end)?);
            };
            self.parse_expression(start, elseif.first)?;
            let exprs = self.parse_atoms(&elseif.atoms, elseif.base, true)?;
            cond = build_tree(&elseif.tree, exprs, None)?;
            ranges = elseif.ranges;
        };
        self.emit_node(
            at,
            Node::Stmt(Stmt::If(Box::new(IfBlock { clauses, else_ }))),
        )?;
        Ok(if_end)
    }

    /// Find the `if` statement that forms the whole `else` block in
    /// `[start, end)`, if there is one.
    ///
    /// This only looks at the instructions. When the block is anything else,
    /// or is malformed, the caller parses it as an ordinary block.
    fn find_elseif(&self, start: Ip, end: Ip) -> Result<Option<ElseIf>> {
        // A loop that starts here may begin with a condition too.
        let starts_loop = self.cfg.while_back_jump(start, end).is_some()
            || self.cfg.repeat_back_jumps(start, end).next().is_some();
        let base = self.depth()?;
        let Some(first) =
            branch::first_atom(&self.cfg, start, base).filter(|&first| !starts_loop && first < end)
        else {
            return Ok(None);
        };
        let Ok(Shape::Statement {
            atoms,
            tree,
            body,
            exit,
        }) = self.discover_cluster(first, base, end)
        else {
            return Ok(None);
        };
        let scope = Scope {
            start,
            end,
            until_head: None,
        };
        Ok(self
            .if_ranges(body, exit, scope)
            .ok()
            .filter(|ranges| ranges.end == end)
            .map(|ranges| ElseIf {
                first,
                base,
                atoms,
                tree,
                ranges,
            }))
    }

    /// Discover the cluster whose first jump is `first`, in a block that ends
    /// at `end`.
    fn discover_cluster(&self, first: Ip, base: u32, end: Ip) -> Result<Shape> {
        let loop_exit = self.loops.last().map(|frame| frame.exit);
        // The tests of nested `if`s may read as one condition. An `else`
        // block that belongs to a test before the last one shows that another
        // `if` starts after that test.
        branch::discover(&self.cfg, first, base, |atoms, body, exit| {
            let earlier = atoms.split_last().map_or(atoms, |(_, earlier)| earlier);
            !self.any_owns_else(earlier, end, (body, exit), loop_exit)
        })
    }

    /// Parse the loop starting at `head`, if `head` is the target of a
    /// backward jump from the block ending at `end`.
    ///
    /// Loops nested directly at the start of one another share their head.
    /// The outermost one closes last, so the last backward jump tells which
    /// loop starts here. In a `while` loop it is always the closing
    /// `OP_JMP`: conditional jumps to the head before it are `if` exits
    /// threaded through that `OP_JMP`.
    fn parse_loop(&mut self, head: Ip, end: Ip) -> Result<Option<Ip>> {
        let while_back = self.cfg.while_back_jump(head, end);
        let repeat_back = self.cfg.repeat_back_jumps(head, end).max();
        self.parse_outermost_loop(head, while_back, repeat_back)
    }

    /// Parse the loop nested directly at the start of the body of the
    /// `repeat` loop in `[head, end)`, if there is one:
    ///
    /// ```text
    /// repeat while c do A end B until d
    ///     head: c; A; JMP head; B; d (false exit to head); end:
    /// ```
    ///
    /// The conditional jumps of the outer loop's own `until` condition go to
    /// the same head and must not be taken for an inner `repeat`, such as
    /// those of both `b` and `c` in `until (a or b) and c`. The condition is
    /// the longest one that exits to the head and the end of the loop.
    fn parse_loop_starting_repeat_body(&mut self, head: Ip, end: Ip) -> Result<Option<Ip>> {
        let while_back = self.cfg.while_back_jump(head, end);
        let mut repeat_back = None;
        // The last conditional jump to the head belongs to the outer loop.
        if self.cfg.repeat_back_jumps(head, end).count() > 1 {
            let base = self.depth()?;
            let until = (head.0..end.0)
                .map(Ip)
                .filter(|&ip| matches!(self.cfg.branch(ip), Some(Branch::Cond { .. })))
                .find_map(|first| self.discover_until(first, base, head, end));
            let until_start = match &until {
                Some(Shape::Statement { atoms, .. }) => atoms.first().map(|atom| atom.jump),
                _ => None,
            };
            repeat_back = self
                .cfg
                .repeat_back_jumps(head, end)
                .filter(|&back| until_start.is_some_and(|start| back < start))
                .max();
        }
        self.parse_outermost_loop(head, while_back, repeat_back)
    }

    /// Discover the `until` condition of the `repeat` loop in `[head, end)`,
    /// if the condition starting with the jump at `first` is one.
    fn discover_until(&self, first: Ip, base: u32, head: Ip, end: Ip) -> Option<Shape> {
        branch::discover_condition(&self.cfg, first, base, |_, body, exit| {
            body == end && exit == head
        })
    }

    /// Parse the loop at `head` that closes last, given the last backward
    /// jumps of a `while` and a `repeat` loop there.
    fn parse_outermost_loop(
        &mut self,
        head: Ip,
        while_back: Option<Ip>,
        repeat_back: Option<Ip>,
    ) -> Result<Option<Ip>> {
        match (while_back, repeat_back) {
            (Some(back), repeat) if repeat.is_none_or(|repeat| repeat < back) => {
                self.parse_while(head, back).map(Some)
            }
            (_, Some(back)) => self.parse_repeat(head, back).map(Some),
            (_, None) => Ok(None),
        }
    }

    /// `while` loop from `head` to the backward `OP_JMP` at `back`:
    ///
    /// ```text
    /// while c do A end    head: c; A; JMP head; exit:
    /// while 1 do A end    head: A; JMP head
    /// ```
    ///
    /// `lcode.c` removes the test of a constant true condition, so a loop
    /// without a condition that exits at `back + 1` is `while 1`.
    fn parse_while(&mut self, head: Ip, back: Ip) -> Result<Ip> {
        self.promote_pending_locals(head)?;
        let base = self.depth()?;
        let exit = back.offset(1);
        let condition = branch::first_atom(&self.cfg, head, base)
            .filter(|&jump| jump < back)
            .and_then(|jump| {
                branch::discover_condition(&self.cfg, jump, base, |atoms, body, false_exit| {
                    // A test that has an `else` block belongs to an `if` at
                    // the start of the body.
                    body <= back
                        && self.cfg.chain_reaches(exit, false_exit)
                        && !self.any_owns_else(atoms, back, (body, false_exit), Some(exit))
                })
            })
            .and_then(|shape| match shape {
                Shape::Statement {
                    atoms, tree, body, ..
                } => Some((atoms, tree, body)),
                Shape::Value { .. } => None,
            });
        let (cond, body_start, skip_loop_head) = match condition {
            Some((atoms, tree, body)) => {
                let first = atoms
                    .first()
                    .map(|atom| atom.jump)
                    .ok_or_else(|| Error::new_parser("loop condition has no atoms"))?;
                self.parse_expression(head, first)?;
                let exprs = self.parse_atoms(&atoms, base, true)?;
                (build_tree(&tree, exprs, None)?, body, None)
            }
            None => (Expr::Literal(Lit::Int(1)), head, Some(head)),
        };

        let scope = Scope {
            start: body_start,
            end: back,
            until_head: None,
        };
        self.loops.push(LoopFrame { exit });
        let body = self.parse_nested_block(body_start, scope, skip_loop_head);
        self.loops.pop();
        let body = body?;
        self.emit_node(
            head,
            Node::Stmt(Stmt::While(Box::new(WhileLoop { cond, body }))),
        )?;
        Ok(exit)
    }

    /// `repeat` loop from `head` to the backward conditional jump at `back`:
    ///
    /// ```text
    /// repeat A until c    head: A; c (false exit to head); exit:
    /// ```
    fn parse_repeat(&mut self, head: Ip, back: Ip) -> Result<Ip> {
        self.promote_pending_locals(head)?;
        let exit = back.offset(1);
        let scope = Scope {
            start: head,
            end: exit,
            until_head: Some(head),
        };
        self.loops.push(LoopFrame { exit });
        let body = self.parse_nested_block(head, scope, Some(head));
        self.loops.pop();
        let body = body?;
        let cond = self.until.take().ok_or_else(|| {
            Error::new_parser(format!(
                "loop with a backward branch at ip{back} has no until condition"
            ))
        })?;
        self.emit_node(
            head,
            Node::Stmt(Stmt::Repeat(Box::new(RepeatLoop { body, cond }))),
        )?;
        Ok(exit)
    }

    /// Check a `for` loop's shape and return the position of its loop
    /// instruction, the one that jumps back to the first body instruction.
    ///
    /// The prepare instruction at `prep` jumps to `target`, the exit right
    /// after the loop instruction. When the exit is an `OP_JMP`, such as the
    /// end of a `while` body or the jump over an `else` block, the compiler
    /// threads the prepare jump to that jump's own destination.
    fn check_for_shape(&self, prep: Ip, target: Ip, scope: Scope) -> Result<Ip> {
        let body = prep.offset(1);
        self.cfg
            .incoming(body)
            .iter()
            .copied()
            .find(|&back| {
                back > prep
                    && back < scope.end
                    && matches!(
                        (self.cfg.branch(prep), self.cfg.branch(back)),
                        (Some(Branch::ForPrep { .. }), Some(Branch::ForLoop { .. }))
                            | (Some(Branch::LForPrep { .. }), Some(Branch::LForLoop { .. }))
                    )
                    && self.cfg.chain_reaches(back.offset(1), target)
            })
            .ok_or_else(|| {
                Error::new_parser(format!(
                    "loop preparation jumps to ip{target}, which does not follow a matching \
                     loop instruction in the enclosing block"
                ))
            })
    }

    /// Bind the control locals of a `for` loop starting at `body`.
    ///
    /// `names` gives the fixed names of the hidden control slots; the others
    /// are named from debug information or generated.
    fn bind_loop_locals(&mut self, body: Ip, names: &[Option<&str>]) -> Result<Vec<String>> {
        let count = u32::try_from(names.len())
            .map_err(|_| Error::new_parser("loop local count cannot be represented"))?;
        let required = self
            .depth()?
            .checked_add(count)
            .ok_or_else(|| Error::new_parser("local stack size overflows"))?;
        if required > self.proto.max_stack {
            return Error::new_parser(format!(
                "loop locals need {required} stack slots, maximum is {}",
                self.proto.max_stack
            ))
            .into();
        }
        let mut bound = Vec::with_capacity(names.len());
        for fixed in names {
            let stack_offset = self.local_end;
            let name = match self.debug_local_name(stack_offset, body) {
                Some(name) => name,
                None => match fixed {
                    Some(fixed) => (*fixed).to_owned(),
                    None => self.local_namer.next(),
                },
            };
            self.locals.push(Local {
                name: name.clone(),
                stack_offset,
                declared: None,
            });
            self.local_end += 1;
            bound.push(name);
        }
        Ok(bound)
    }

    /// Remove the `count` innermost locals, which go out of scope.
    fn unbind_locals(&mut self, count: u32) {
        self.local_end = self.local_end.saturating_sub(count);
        self.locals
            .retain(|local| local.stack_offset < self.local_end);
    }

    /// `OP_FORPREP J`: `init limit step -> init limit step`, starting a
    /// numeric `for` loop whose three values become the loop variable and
    /// the hidden `(limit)` and `(step)` locals:
    ///
    /// ```text
    /// for v = a, b, s do A end    a; b; s; FORPREP exit; A; FORLOOP body; exit:
    /// ```
    ///
    /// `fornum` pushes the step `1` when the source has none.
    fn parse_numeric_for(&mut self, ip: Ip, target: Ip, mode: Mode) -> Result<Ip> {
        let Mode::Block(scope) = mode else {
            return Error::new_parser("for loop inside an expression").into();
        };
        let back = self.check_for_shape(ip, target, scope)?;
        let exit = back.offset(1);
        let mut values = self.pop_exprs(3)?.into_iter();
        let (Some(start), Some(limit), Some(step)) = (values.next(), values.next(), values.next())
        else {
            return Err(err_stack_underflow());
        };
        self.promote_pending_locals(ip)?;
        let body_start = ip.offset(1);
        let names = self.bind_loop_locals(body_start, &[None, Some("(limit)"), Some("(step)")])?;
        self.loops.push(LoopFrame { exit });
        let body = self.parse_branch(body_start, back);
        self.loops.pop();
        self.unbind_locals(3);
        let body = body?;
        let step = match step {
            Expr::Literal(Lit::Int(1)) => None,
            step => Some(step),
        };
        self.emit_node(
            ip,
            Node::Stmt(Stmt::NumericFor(Box::new(NumericFor {
                var: Ident::new(&names[0]),
                start,
                limit,
                step,
                body,
            }))),
        )?;
        Ok(exit)
    }

    /// `OP_LFORPREP J`: `t -> t k v`, starting a table traversal whose table
    /// becomes the hidden `(table)` local and whose key and value are the
    /// loop variables:
    ///
    /// ```text
    /// for k, v in t do A end    t; LFORPREP exit; A; LFORLOOP body; exit:
    /// ```
    fn parse_generic_for(&mut self, ip: Ip, target: Ip, mode: Mode) -> Result<Ip> {
        let Mode::Block(scope) = mode else {
            return Error::new_parser("for loop inside an expression").into();
        };
        let back = self.check_for_shape(ip, target, scope)?;
        let exit = back.offset(1);
        let table = self.pop_expr()?;
        self.promote_pending_locals(ip)?;
        let body_start = ip.offset(1);
        let names = self.bind_loop_locals(body_start, &[Some("(table)"), None, None])?;
        self.loops.push(LoopFrame { exit });
        let body = self.parse_branch(body_start, back);
        self.loops.pop();
        self.unbind_locals(3);
        let body = body?;
        self.emit_node(
            ip,
            Node::Stmt(Stmt::GenericFor(Box::new(GenericFor {
                key: Ident::new(&names[1]),
                value: Ident::new(&names[2]),
                table,
                body,
            }))),
        )?;
        Ok(exit)
    }
}

/// Build a block from its statements.
///
/// Lua 4.0 allows `break` and `return` only as the last statement of a block
/// (`chunk` in `lparser.c`). One that has statements after it must have been
/// the end of a nested block. Without locals, that block leaves no trace in
/// the bytecode, so the statement gets a `do ... end` of its own:
///
/// ```lua
/// while a do do f() break end g() end
/// while a do f() do break end g() end
/// ```
fn block_of(mut nodes: Vec<Node>) -> Block {
    if let Some((_, earlier)) = nodes.split_last_mut() {
        for node in earlier {
            if let Node::Stmt(stmt @ (Stmt::Break | Stmt::Return(_))) = node {
                let inner = std::mem::replace(stmt, Stmt::Break);
                *stmt = Stmt::Block(Block {
                    nodes: vec![Node::Stmt(inner)],
                });
            }
        }
    }
    Block { nodes }
}

/// Build the expression of a boolean tree from its atoms' expressions and
/// the trailing value of a value cluster.
fn build_tree(tree: &BoolTree, atoms: Vec<Expr>, mut tail: Option<Expr>) -> Result<Expr> {
    let mut atoms: Vec<Option<Expr>> = atoms.into_iter().map(Some).collect();
    let mut operands = Vec::new();
    let err_missing_operand = || Error::new_parser("condition operator has no operand");
    for node in tree.postfix() {
        let expr = match node {
            BoolNode::Atom(index) => atoms
                .get_mut(*index)
                .and_then(Option::take)
                .ok_or_else(|| Error::new_parser(format!("condition atom {index} is missing")))?,
            BoolNode::Tail => tail
                .take()
                .ok_or_else(|| Error::new_parser("value condition has no trailing value"))?,
            BoolNode::Not => operands
                .pop()
                .map(Expr::negate)
                .ok_or_else(err_missing_operand)?,
            BoolNode::And | BoolNode::Or => {
                let (Some(rhs), Some(lhs)) = (operands.pop(), operands.pop()) else {
                    return Err(err_missing_operand());
                };
                let op = if *node == BoolNode::And {
                    BinOp::And
                } else {
                    BinOp::Or
                };
                Expr::Binary(Box::new(BinExpr { op, lhs, rhs }))
            }
        };
        operands.push(expr);
    }
    operands.pop().ok_or_else(err_missing_operand)
}

/// Check whether an instruction stores a value into a variable or field.
fn is_store(op: &Op) -> bool {
    matches!(
        op,
        Op::SetLocal { .. } | Op::SetGlobal { .. } | Op::SetTable { .. }
    )
}

/// Build the statement that assigns `rhs` to `target`.
///
/// A function assigned to a name, or to a field `name.key` whose key is a
/// name, becomes a function statement; `funcstat` in `lparser.c` compiles
/// `function name()` exactly as `name = function() end`. When the first
/// parameter of a function stored in a field is named `self`, it becomes a
/// method definition `function name:key()`, which declares that parameter
/// implicitly. Generated names avoid `self`, so in a stripped chunk only
/// [`Parser::infer_self`] leads to a method definition.
fn assignment(target: Var, mut rhs: Expr) -> Stmt {
    let (Expr::Function(func), Some((base, key))) = (&mut rhs, function_target(&target)) else {
        return Stmt::Assign(Box::new(Assign {
            targets: vec![target],
            values: vec![rhs],
        }));
    };
    let mut func = std::mem::take(&mut **func);
    let name = match key {
        None => FuncName::Name(base),
        Some(key) => {
            let has_self = func
                .params
                .first()
                .is_some_and(|param| param.as_str() == "self");
            if has_self {
                func.params.remove(0);
                FuncName::Method { table: base, key }
            } else {
                FuncName::Field { table: base, key }
            }
        }
    };
    Stmt::Function(Box::new(FunctionStmt { name, func }))
}

/// Split an assignment target into the variable and field name of a function
/// statement's name, `name` or `name.key`. Other targets return `None`.
fn function_target(target: &Var) -> Option<(Ident, Option<Ident>)> {
    match target {
        Var::Name(name) => Some((name.clone(), None)),
        Var::Index(index) => match (&index.table, &index.key) {
            (Expr::Access(table), Expr::Literal(Lit::Str(key))) => {
                Some((table.clone(), Some(Ident::new(as_lua_name(key)?))))
            }
            _ => None,
        },
    }
}

/// Collect the names that generated local names must avoid in a chunk:
/// every global that a function of the chunk reads or writes, every debug
/// local name, and `arg` and `self`, which the language gives fixed
/// meanings in function headers.
fn reserved_names(root: &Proto) -> HashSet<String> {
    let mut names: HashSet<String> = ["arg", "self"].map(str::to_owned).into();
    let mut pending = vec![root];
    while let Some(proto) = pending.pop() {
        for op in &proto.ops {
            if let Op::GetGlobal { string_id } | Op::SetGlobal { string_id } = op {
                let global = usize::try_from(*string_id)
                    .ok()
                    .and_then(|index| proto.constants.strings.get(index))
                    .and_then(|name| std::str::from_utf8(name).ok());
                names.extend(global.map(str::to_owned));
            }
        }
        names.extend(proto.locals.iter().map(|local| local.varname.clone()));
        pending.extend(proto.constants.protos.iter());
    }
    names
}

/// Collect the names of the methods that the functions of a chunk call, as in
/// `object:name()`. `OP_PUSHSELF` is emitted for nothing else.
///
/// The result is empty if the chunk uses a global named `self`: a parameter
/// of that name would hide it, or make it an error for a nested function to
/// read it.
fn method_names(root: &Proto) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut pending = vec![root];
    while let Some(proto) = pending.pop() {
        let name_constant = |string_id: u32| {
            usize::try_from(string_id)
                .ok()
                .and_then(|index| proto.constants.strings.get(index))
                .and_then(|name| std::str::from_utf8(name).ok())
        };
        for op in &proto.ops {
            match op {
                Op::PushSelf { string_id } => {
                    names.extend(name_constant(*string_id).map(str::to_owned));
                }
                Op::GetGlobal { string_id } | Op::SetGlobal { string_id }
                    if name_constant(*string_id) == Some("self") =>
                {
                    return HashSet::new();
                }
                _ => {}
            }
        }
        pending.extend(proto.constants.protos.iter());
    }
    names
}

impl Namer {
    fn new(char_set: &[u8], reserved: Rc<HashSet<String>>, outer: HashSet<String>) -> Self {
        Self {
            chars: char_set.into(),
            count: 0,
            reserved,
            outer,
            generated: HashSet::new(),
        }
    }

    /// Generate the next name that is a valid Lua name and not reserved.
    fn next(&mut self) -> String {
        self.next_avoiding(|_| false)
    }

    /// Generate the next name as [`Self::next`] does, skipping the names for
    /// which `avoid` is true. Skipped names are not generated later either.
    fn next_avoiding(&mut self, avoid: impl Fn(&str) -> bool) -> String {
        loop {
            let name = self.next_candidate();
            if is_lua_name(&name)
                && !self.reserved.contains(&name)
                && !self.outer.contains(&name)
                && !avoid(&name)
            {
                self.generated.insert(name.clone());
                return name;
            }
        }
    }

    fn next_candidate(&mut self) -> String {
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
