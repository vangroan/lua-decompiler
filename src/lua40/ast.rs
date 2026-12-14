//! Abstract syntax tree.
use std::fmt::{self, Formatter};

/// Reserved words of Lua 4.0, which cannot be used as names.
///
/// Taken from `token2string` in the reference `llex.c`. Lua 4.0 has no `in`,
/// `true` or `false` keywords.
pub const RESERVED_WORDS: [&str; 18] = [
    "and", "break", "do", "else", "elseif", "end", "for", "function", "if", "local", "nil", "not",
    "or", "repeat", "return", "then", "until", "while",
];

/// Check whether a string can be written as a bare Lua 4.0 name.
///
/// Such strings can be variable names and can use the `t.name` and
/// `{name = v}` sugar instead of `t["name"]` and `{["name"] = v}`. The
/// reference lexer accepts locale-dependent letters; only ASCII is accepted
/// here so the output does not depend on the locale it is compiled under.
pub fn is_lua_name(text: &str) -> bool {
    let mut chars = text.chars();
    let starts_name = chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic());
    starts_name
        && chars.all(|rest| rest == '_' || rest.is_ascii_alphanumeric())
        && !RESERVED_WORDS.contains(&text)
}

/// Return the bytes of a Lua string as a bare Lua 4.0 name, if
/// [`is_lua_name`] accepts them.
pub fn as_lua_name(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| is_lua_name(text))
}

/// Abstract syntax tree of one decompiled function.
///
/// For the main chunk, `params` is empty and `is_vararg` is false.
#[derive(Debug)]
pub struct Syntax {
    pub root: Block,
    /// Names of the fixed parameters, in order.
    pub params: Vec<Ident>,
    /// Whether the function takes `...`; the extra arguments are then in
    /// the implicit local `arg`.
    pub is_vararg: bool,
    pub debug: (),
}

/// Block of statements.
#[derive(Debug, Default)]
pub struct Block {
    // FIXME: Should this be statements?
    pub nodes: Vec<Node>,
}

/// Syntax Node.
#[derive(Debug)]
pub enum Node {
    Stmt(Stmt),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Ident {
    text: String,
}

// ----------------------------------------------------------------------------
// Statements
// ----------------------------------------------------------------------------

#[derive(Debug)]
pub enum Stmt {
    LocalVar(LocalVar),
    Assign(Box<Assign>),
    Call(Box<Call>),
    Return(Vec<Expr>),
    Block(Block),
    If(Box<IfBlock>),
    While(Box<WhileLoop>),
    Repeat(Box<RepeatLoop>),
    NumericFor(Box<NumericFor>),
    GenericFor(Box<GenericFor>),
    /// `break` out of the innermost loop.
    Break,
    /// Function definition statement, `function name(...) ... end`.
    Function(Box<FunctionStmt>),
}

/// Function definition statement.
///
/// It is sugar for assigning a function expression to a variable or field,
/// and compiles to the same instructions as that assignment (`funcstat` in
/// the reference `lparser.c`):
///
/// ```lua
/// function {name}({func.params}) {func.body} end
/// ```
#[derive(Debug)]
pub struct FunctionStmt {
    pub name: FuncName,
    /// The function. For a [`FuncName::Method`], `params` leaves out the
    /// implicit first parameter `self`.
    pub func: Function,
}

/// Name a function statement assigns to.
///
/// Lua 4.0 allows only a name, optionally followed by one field or method
/// name (`funcname` in the reference `lparser.c`).
#[derive(Debug)]
pub enum FuncName {
    /// Local or global variable, `function name()`.
    Name(Ident),
    /// Field of a variable, `function table.key()`.
    Field { table: Ident, key: Ident },
    /// Method of a variable, `function table:key()`, whose first parameter
    /// is the implicit `self`.
    Method { table: Ident, key: Ident },
}

/// Local variable declaration.
///
/// Holds one name per value, except that a call last in `values` may
/// provide the values of several names, as in `local a, b = f()`.
///
/// ```lua
/// local {names} = {values}
/// ```
#[derive(Debug)]
pub struct LocalVar {
    pub names: Vec<Ident>,
    pub values: Vec<Expr>,
}

/// Assignment to one or more existing variables.
///
/// Values are adjusted to the number of targets as Lua does: missing values
/// are `nil`, extra values are evaluated and discarded, and a call last in
/// `values` provides the values of all remaining targets.
///
/// ```lua
/// {targets} = {values}
/// ```
#[derive(Debug)]
pub struct Assign {
    pub targets: Vec<Var>,
    pub values: Vec<Expr>,
}

/// Assignable location: the left-hand side of an assignment.
#[derive(Debug)]
pub enum Var {
    /// Local or global variable named directly.
    Name(Ident),
    /// Table field, `table[key]` or `table.key`.
    Index(Box<Index>),
}

/// `if` conditional block statement.
///
/// There is at least one clause. The first is the `if`, and the others are
/// `elseif`s, which are kept in a list rather than nested so that a long chain
/// is not a deep tree.
///
/// ```lua
/// if {cond} then {then} elseif {cond} then {then} else {else_} end
/// ```
#[derive(Debug)]
pub struct IfBlock {
    pub clauses: Vec<IfClause>,
    pub else_: Option<Block>,
}

/// One condition of an [`IfBlock`], with the block that runs when it holds.
#[derive(Debug)]
pub struct IfClause {
    pub cond: Expr,
    pub then: Block,
}

/// `while` loop. `while 1 do ... end` loops have the literal `1` as their
/// condition.
///
/// ```lua
/// while {cond} do {body} end
/// ```
#[derive(Debug)]
pub struct WhileLoop {
    pub cond: Expr,
    pub body: Block,
}

/// `repeat` loop.
///
/// ```lua
/// repeat {body} until {cond}
/// ```
#[derive(Debug)]
pub struct RepeatLoop {
    pub body: Block,
    pub cond: Expr,
}

/// Numeric `for` loop. A missing `step` is the default step `1`.
///
/// ```lua
/// for {var} = {start}, {limit}, {step} do {body} end
/// ```
#[derive(Debug)]
pub struct NumericFor {
    pub var: Ident,
    pub start: Expr,
    pub limit: Expr,
    pub step: Option<Expr>,
    pub body: Block,
}

/// Table traversal `for` loop.
///
/// ```lua
/// for {key}, {value} in {table} do {body} end
/// ```
#[derive(Debug)]
pub struct GenericFor {
    pub key: Ident,
    pub value: Ident,
    pub table: Expr,
    pub body: Block,
}

// ----------------------------------------------------------------------------
// Expressions
// ----------------------------------------------------------------------------

#[derive(Debug)]
pub enum Expr {
    /// Variable access by name.
    Access(Ident),
    Literal(Lit),
    Unary(Box<UnaryExpr>),
    Binary(Box<BinExpr>),
    Call(Box<Call>),
    /// Table field read, `table[key]` or `table.key`.
    Index(Box<Index>),
    /// Table constructor, `{ ... }`.
    Table(Box<TableCons>),
    /// Function expression, `function(...) ... end`.
    Function(Box<Function>),
    /// Upvalue, `%name`: the value that the named local of the enclosing
    /// function, or the named global, had when the closure was created.
    Upvalue(Ident),
}

/// Function body with its parameter list.
///
/// ```lua
/// function({params}, ...) {body} end
/// ```
#[derive(Debug, Default)]
pub struct Function {
    /// Names of the fixed parameters, in order.
    pub params: Vec<Ident>,
    /// Whether the function takes `...`; the extra arguments are then in
    /// the implicit local `arg`.
    pub is_vararg: bool,
    pub body: Block,
}

#[derive(Debug)]
pub struct UnaryExpr {
    pub op: UnaryOp,
    pub rhs: Expr,
}

#[derive(Debug, Clone, Copy)]
pub enum UnaryOp {
    Minus,
    Not,
}

/// Literal value.
#[derive(Debug)]
pub enum Lit {
    Nil,
    Int(i32),
    Num(f64),
    /// String as raw bytes: Lua 4.0 strings have no encoding and may hold
    /// any byte, such as text in a Windows code page.
    Str(Vec<u8>),
}

#[derive(Debug)]
pub struct BinExpr {
    pub op: BinOp,
    pub lhs: Expr,
    pub rhs: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mult,
    Div,
    Pow,
    Concat,
    /// `~=`
    Ne,
    /// `==`
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    /// Short-circuit `and`.
    And,
    /// Short-circuit `or`.
    Or,
}

/// Function call.
///
/// When `method` is present the call is a method call: `name` is the
/// receiver object, which Lua passes as the implicit first argument.
///
/// ```lua
/// {name}({args})
/// {name}:{method}({args})
/// ```
#[derive(Debug)]
pub struct Call {
    pub name: Expr,
    pub method: Option<Ident>,
    pub args: Vec<Expr>,
}

/// Indexing of a table by a key.
///
/// The Scribe renders a string key that is a valid Lua name with dot syntax,
/// so `t["x"]` and `t.x` share one representation; they compile to the same
/// bytecode.
#[derive(Debug)]
pub struct Index {
    pub table: Expr,
    pub key: Expr,
}

/// Table constructor expression.
///
/// Fields are kept in source order. Lua 4.0 constructors have at most two
/// parts, one positional and one named, separated by `;`:
///
/// ```lua
/// {1, 2; x = 3, ["y z"] = 4}
/// ```
#[derive(Debug, Default)]
pub struct TableCons {
    pub fields: Vec<Field>,
}

/// One field of a [`TableCons`].
#[derive(Debug)]
pub enum Field {
    /// List item, stored at the next integer index starting from 1.
    Positional(Expr),
    /// Record item, `key = value` or `[key] = value`.
    Named { key: Expr, value: Expr },
}

// ============================================================================
// Functions
// ============================================================================

impl Node {
    /// Check whether the node is a local variable declaration statement.
    #[inline(always)]
    pub fn is_local_var(&self) -> bool {
        matches!(self, Node::Stmt(Stmt::LocalVar(_)))
    }

    pub fn into_expr(self) -> Option<Expr> {
        match self {
            Node::Expr(expr) => Some(expr),
            _ => None,
        }
    }
}

impl Ident {
    pub fn new(text: impl ToString) -> Self {
        Self {
            text: text.to_string(),
        }
    }

    pub fn as_str(&self) -> &str {
        self.text.as_str()
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.text.as_str(), f)
    }
}

impl From<Ident> for Node {
    fn from(ident: Ident) -> Self {
        Node::Expr(Expr::Access(ident))
    }
}

impl From<Lit> for Node {
    fn from(lit: Lit) -> Self {
        Node::Expr(Expr::Literal(lit))
    }
}

impl From<BinExpr> for Node {
    fn from(bin_expr: BinExpr) -> Self {
        Node::Expr(Expr::Binary(Box::new(bin_expr)))
    }
}

impl From<UnaryExpr> for Node {
    fn from(unary_expr: UnaryExpr) -> Self {
        Node::Expr(Expr::Unary(Box::new(unary_expr)))
    }
}

impl From<Call> for Node {
    fn from(call: Call) -> Self {
        Node::Expr(Expr::Call(Box::new(call)))
    }
}

impl Field {
    /// Check whether the field belongs to the positional (list) part.
    #[inline(always)]
    pub fn is_positional(&self) -> bool {
        matches!(self, Field::Positional(_))
    }
}

impl BinOp {
    /// The comparison that holds exactly when this one does not.
    ///
    /// The reference compiler inverts comparison jumps the same way
    /// (`invertjump` in `lcode.c`), so either form compiles to the same
    /// bytecode. Returns `None` for operators that are not comparisons.
    pub fn negated_comparison(self) -> Option<BinOp> {
        Some(match self {
            BinOp::Ne => BinOp::Eq,
            BinOp::Eq => BinOp::Ne,
            BinOp::Lt => BinOp::Ge,
            BinOp::Le => BinOp::Gt,
            BinOp::Gt => BinOp::Le,
            BinOp::Ge => BinOp::Lt,
            _ => return None,
        })
    }
}

impl Expr {
    /// Build the logical negation of the expression, consuming it.
    ///
    /// Comparisons are inverted. A `not` is doubled rather than removed,
    /// because `not not x` is `1` or `nil` while `x` can be any value: they
    /// differ in `y = not not x or z`.
    pub fn negate(mut self) -> Expr {
        if let Expr::Binary(binary) = &mut self {
            if let Some(op) = binary.op.negated_comparison() {
                binary.op = op;
                return self;
            }
        }
        Expr::Unary(Box::new(UnaryExpr {
            op: UnaryOp::Not,
            rhs: self,
        }))
    }
}

// ----------------------------------------------------------------------------
// Dropping
// ----------------------------------------------------------------------------

/// Take the operands that are directly inside `expr` and append them to
/// `pending`, leaving `nil` in their place.
///
/// Expressions without operands, and functions, are left alone. Functions
/// nest only as deeply as the decoder allows.
fn take_operands(expr: &mut Expr, pending: &mut Vec<Expr>) {
    let mut take = |operand: &mut Expr| {
        if !matches!(
            operand,
            Expr::Access(_) | Expr::Literal(_) | Expr::Upvalue(_)
        ) {
            pending.push(std::mem::replace(operand, Expr::Literal(Lit::Nil)));
        }
    };
    match expr {
        Expr::Unary(unary) => take(&mut unary.rhs),
        Expr::Binary(binary) => {
            take(&mut binary.lhs);
            take(&mut binary.rhs);
        }
        Expr::Call(call) => {
            take(&mut call.name);
            call.args.iter_mut().for_each(take);
        }
        Expr::Index(index) => {
            take(&mut index.table);
            take(&mut index.key);
        }
        Expr::Table(table) => {
            for field in &mut table.fields {
                match field {
                    Field::Positional(value) => take(value),
                    Field::Named { key, value } => {
                        take(key);
                        take(value);
                    }
                }
            }
        }
        Expr::Access(_) | Expr::Literal(_) | Expr::Upvalue(_) | Expr::Function(_) => {}
    }
}

/// Drops the operands in a loop.
///
/// A chain such as `a + b + c` is as deep as it is long. The drop that the
/// compiler generates calls itself for each operand, so a long enough chain
/// would overflow the call stack. Here, each expression has lost its operands
/// by the time it is dropped.
impl Drop for Expr {
    fn drop(&mut self) {
        let mut pending = Vec::new();
        take_operands(self, &mut pending);
        while let Some(mut expr) = pending.pop() {
            take_operands(&mut expr, &mut pending);
        }
    }
}
