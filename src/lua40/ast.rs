//! Abstract syntax tree.
use std::fmt::{self, Formatter};

/// Abstract syntax tree.
#[derive(Debug)]
pub struct Syntax {
    pub root: Block,
    pub debug: (),
}

/// Block of statements.
#[derive(Debug)]
pub struct Block {
    // FIXME: Should this be statements?
    pub nodes: Vec<Node>,
}

/// Syntax Node.
#[derive(Debug)]
pub enum Node {
    Stmt(Stmt),
    Expr(Expr),
    Partial(Partial),
}

#[derive(Debug)]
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
    If(IfBlock),
}

/// Local variable declaration.
///
/// ```lua
/// local {name} = {rhs}
/// ```
#[derive(Debug)]
pub struct LocalVar {
    pub name: Ident,
    pub rhs: Expr,
}

/// Assignment of one value to an existing variable.
///
/// ```lua
/// {target} = {rhs}
/// ```
#[derive(Debug)]
pub struct Assign {
    pub target: Var,
    pub rhs: Expr,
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
#[derive(Debug)]
pub struct IfBlock {
    pub head: CondExpr,
    pub then: Block,
    pub else_: Option<Block>,
}

#[derive(Debug)]
pub enum CondExpr {
    Unary { op: (), rhs: Expr },
    Binary { op: CondOp, lhs: Expr, rhs: Expr },
}

/// Conditional operators.
#[derive(Debug, Clone, Copy)]
pub enum CondOp {
    Ne, // ~=
    Eq, // ==
    Lt, // <
    Le, // <=
    Gt, // >
    Ge, // >=
}

// ----------------------------------------------------------------------------
// Partials
// ----------------------------------------------------------------------------

/// A partially built statement.
#[derive(Debug)]
pub enum Partial {
    /// Header of an `if` statement whose body is still being parsed.
    If(Box<IfHead>),
    While,
    For,
}

/// Header for an `if` conditional statement.
#[derive(Debug)]
pub struct IfHead {
    pub expr: CondExpr,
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
    Str(String),
}

#[derive(Debug)]
pub struct BinExpr {
    pub op: BinOp,
    pub lhs: Expr,
    pub rhs: Expr,
}

#[derive(Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mult,
    Div,
    Pow,
    Concat,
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

    pub fn into_partial(self) -> Option<Partial> {
        match self {
            Node::Partial(partial) => Some(partial),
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

impl From<IfHead> for Node {
    fn from(if_head: IfHead) -> Self {
        Node::Partial(Partial::If(Box::new(if_head)))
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

impl Node {
    /// Checks whether the statement is partially built.
    #[inline(always)]
    pub fn is_partial(&self) -> bool {
        matches!(self, Node::Partial(_))
    }

    /// Checks whether the statement is completely built.
    #[inline(always)]
    pub fn is_complete(&self) -> bool {
        !self.is_partial()
    }
}

impl Field {
    /// Check whether the field belongs to the positional (list) part.
    #[inline(always)]
    pub fn is_positional(&self) -> bool {
        matches!(self, Field::Positional(_))
    }
}

impl CondOp {
    pub fn invert(self) -> Self {
        match self {
            CondOp::Ne => todo!(),
            CondOp::Eq => todo!(),
            CondOp::Lt => todo!(),
            CondOp::Le => CondOp::Gt,
            CondOp::Gt => todo!(),
            CondOp::Ge => todo!(),
        }
    }
}
