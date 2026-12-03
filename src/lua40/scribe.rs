//! Code generator for Lua syntax.
use std::fmt::Write as FmtWrite;

use super::ast::{
    Assign, BinExpr, BinOp, Block, Call, Expr, Field, GenericFor, Ident, IfBlock, Index, Lit,
    LocalVar, Node, NumericFor, RepeatLoop, Stmt, Syntax, TableCons, UnaryExpr, UnaryOp, Var,
    WhileLoop,
};
use crate::errors::{Error, Result};

/// Reserved words of Lua 4.0, which cannot be used as names.
///
/// Taken from `token2string` in the reference `llex.c`. Lua 4.0 has no `in`,
/// `true` or `false` keywords.
const RESERVED_WORDS: [&str; 18] = [
    "and", "break", "do", "else", "elseif", "end", "for", "function", "if", "local", "nil", "not",
    "or", "repeat", "return", "then", "until", "while",
];

/// Check whether a string can be written as a bare Lua 4.0 name.
///
/// Such strings can use the `t.name` and `{name = v}` sugar instead of
/// `t["name"]` and `{["name"] = v}`. The reference lexer accepts
/// locale-dependent letters; only ASCII is accepted here so the output does
/// not depend on the locale it is compiled under.
fn is_lua_name(text: &str) -> bool {
    let mut chars = text.chars();
    let starts_name = chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic());
    starts_name
        && chars.all(|rest| rest == '_' || rest.is_ascii_alphanumeric())
        && !RESERVED_WORDS.contains(&text)
}

/// Return the key as a name when it can be written with name sugar.
fn key_as_name(key: &Expr) -> Option<&str> {
    match key {
        Expr::Literal(Lit::Str(text)) if is_lua_name(text) => Some(text),
        _ => None,
    }
}

pub struct Scribe {
    level: u32,
}

impl Default for Scribe {
    fn default() -> Self {
        Self::new()
    }
}

impl Scribe {
    pub fn new() -> Self {
        Self { level: 0 }
    }

    pub fn fmt_syntax(&mut self, f: &mut impl FmtWrite, syntax: &Syntax) -> Result<()> {
        self.fmt_block(f, &syntax.root)
    }

    fn with_indent<F>(&mut self, func: F) -> Result<()>
    where
        F: FnOnce(&mut Self) -> Result<()>,
    {
        self.level += 1;
        let result = func(self);
        self.level -= 1;
        result
    }

    fn fmt_indent(&mut self, f: &mut impl FmtWrite) -> Result<()> {
        for _ in 0..self.level {
            write!(f, "    ")?;
        }
        Ok(())
    }

    fn fmt_block(&mut self, f: &mut impl FmtWrite, block: &Block) -> Result<()> {
        for node in &block.nodes {
            self.fmt_indent(f)?;
            self.fmt_node(f, node)?;
        }

        Ok(())
    }

    fn fmt_node(&mut self, f: &mut impl FmtWrite, node: &Node) -> Result<()> {
        match node {
            Node::Stmt(stmt) => self.fmt_stmt(f, stmt),
            // FIXME: Some expressions are valid statements, like Call. Can we detect this and wrap them in stmt?
            Node::Expr(expr) => self.fmt_expr(f, expr),
        }
    }

    fn fmt_stmt(&mut self, f: &mut impl FmtWrite, stmt: &Stmt) -> Result<()> {
        match stmt {
            Stmt::LocalVar(local_var) => self.fmt_local_var(f, local_var),
            Stmt::Call(call) => {
                self.fmt_call(f, call)?;
                writeln!(f)?;
                Ok(())
            }
            Stmt::Assign(assign) => self.fmt_assign(f, assign),
            Stmt::Return(values) => self.fmt_return(f, values),
            Stmt::Block(block) => self.fmt_block_stmt(f, block),
            Stmt::If(if_block) => self.fmt_if_block(f, if_block),
            Stmt::While(while_loop) => self.fmt_while(f, while_loop),
            Stmt::Repeat(repeat_loop) => self.fmt_repeat(f, repeat_loop),
            Stmt::NumericFor(numeric_for) => self.fmt_numeric_for(f, numeric_for),
            Stmt::GenericFor(generic_for) => self.fmt_generic_for(f, generic_for),
            Stmt::Break => {
                writeln!(f, "break")?;
                Ok(())
            }
        }
    }

    fn fmt_local_var(&mut self, f: &mut impl FmtWrite, local_var: &LocalVar) -> Result<()> {
        let LocalVar { name, rhs } = local_var;
        write!(f, "local {name} = ")?;
        self.fmt_expr(f, rhs)?;
        writeln!(f)?;
        Ok(())
    }

    fn fmt_expr(&mut self, f: &mut impl FmtWrite, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Access(ident) => self.fmt_access(f, ident),
            Expr::Literal(lit) => self.fmt_lit(f, lit),
            Expr::Unary(unary_expr) => self.fmt_unary_expr(f, unary_expr),
            Expr::Binary(bin_expr) => self.fmt_binary_expr(f, bin_expr),
            Expr::Call(call) => self.fmt_call(f, call),
            Expr::Index(index) => self.fmt_index(f, index),
            Expr::Table(table) => self.fmt_table(f, table),
        }
    }

    /// Format the expression that a call or index operation applies to.
    ///
    /// Lua 4.0 only allows calls and indexing after a name, an upvalue, or
    /// another call or index (`var_or_func` in the reference `lparser.c`).
    /// Unlike Lua 5, a parenthesized expression cannot be indexed, so other
    /// expressions have no valid source form here.
    fn fmt_prefix_expr(&mut self, f: &mut impl FmtWrite, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Access(_) | Expr::Call(_) | Expr::Index(_) => self.fmt_expr(f, expr),
            Expr::Literal(_) | Expr::Unary(_) | Expr::Binary(_) | Expr::Table(_) => {
                Error::new_parser(
                    "Lua 4.0 can only call or index a name, a field, or a call result",
                )
                .into()
            }
        }
    }

    fn fmt_index(&mut self, f: &mut impl FmtWrite, index: &Index) -> Result<()> {
        self.fmt_prefix_expr(f, &index.table)?;
        match key_as_name(&index.key) {
            Some(name) => write!(f, ".{name}")?,
            None => {
                write!(f, "[")?;
                self.fmt_expr(f, &index.key)?;
                write!(f, "]")?;
            }
        }
        Ok(())
    }

    /// Format a table constructor on one line.
    ///
    /// Fields are separated by `, `; the switch between the positional and
    /// the named part is written as `; `, as Lua 4.0 requires.
    fn fmt_table(&mut self, f: &mut impl FmtWrite, table: &TableCons) -> Result<()> {
        write!(f, "{{")?;
        let mut previous: Option<&Field> = None;
        for field in &table.fields {
            if let Some(previous) = previous {
                if previous.is_positional() == field.is_positional() {
                    write!(f, ", ")?;
                } else {
                    write!(f, "; ")?;
                }
            }
            match field {
                Field::Positional(value) => self.fmt_expr(f, value)?,
                Field::Named { key, value } => {
                    match key_as_name(key) {
                        Some(name) => write!(f, "{name}")?,
                        None => {
                            write!(f, "[")?;
                            self.fmt_expr(f, key)?;
                            write!(f, "]")?;
                        }
                    }
                    write!(f, " = ")?;
                    self.fmt_expr(f, value)?;
                }
            }
            previous = Some(field);
        }
        write!(f, "}}")?;
        Ok(())
    }

    fn fmt_access(&mut self, f: &mut impl FmtWrite, ident: &Ident) -> Result<()> {
        write!(f, "{}", ident)?;
        Ok(())
    }

    fn fmt_lit(&self, f: &mut impl FmtWrite, lit: &Lit) -> Result<()> {
        match lit {
            Lit::Nil => write!(f, "nil")?,
            Lit::Int(value) => write!(f, "{}", value)?,
            Lit::Num(value) => {
                if !value.is_finite() {
                    return Err(Error::new_parser(
                        "cannot format a non-finite numeric literal",
                    ));
                }
                write!(f, "{value:?}")?;
            }
            Lit::Str(value) => {
                write!(f, "\"")?;
                for character in value.chars() {
                    match character {
                        '"' => write!(f, "\\\"")?,
                        '\\' => write!(f, "\\\\")?,
                        '\u{0007}' => write!(f, "\\a")?,
                        '\u{0008}' => write!(f, "\\b")?,
                        '\u{000c}' => write!(f, "\\f")?,
                        '\n' => write!(f, "\\n")?,
                        '\r' => write!(f, "\\r")?,
                        '\t' => write!(f, "\\t")?,
                        '\u{000b}' => write!(f, "\\v")?,
                        character if character.is_control() => {
                            write!(f, "\\{:03}", u32::from(character))?
                        }
                        character => write!(f, "{character}")?,
                    }
                }
                write!(f, "\"")?;
            }
        }
        Ok(())
    }

    fn fmt_unary_expr(&mut self, f: &mut impl FmtWrite, unary_expr: &UnaryExpr) -> Result<()> {
        write!(f, "(")?;
        match unary_expr.op {
            UnaryOp::Minus => write!(f, "-")?,
            UnaryOp::Not => write!(f, "not ")?,
        }
        self.fmt_expr(f, &unary_expr.rhs)?;
        write!(f, ")")?;
        Ok(())
    }

    fn fmt_binary_expr(&mut self, f: &mut impl FmtWrite, bin_expr: &BinExpr) -> Result<()> {
        write!(f, "(")?;
        self.fmt_binary_operands(f, bin_expr)?;
        write!(f, ")")?;
        Ok(())
    }

    /// Format a binary expression without its enclosing parentheses.
    fn fmt_binary_operands(&mut self, f: &mut impl FmtWrite, bin_expr: &BinExpr) -> Result<()> {
        self.fmt_expr(f, &bin_expr.lhs)?;
        let op = match bin_expr.op {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mult => "*",
            BinOp::Div => "/",
            BinOp::Pow => "^",
            BinOp::Concat => "..",
            BinOp::Ne => "~=",
            BinOp::Eq => "==",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
        };
        write!(f, " {op} ")?;
        self.fmt_expr(f, &bin_expr.rhs)?;
        Ok(())
    }

    /// Format the condition of a control statement.
    ///
    /// The condition is delimited by keywords, so its outermost binary
    /// expression needs no parentheses.
    fn fmt_condition(&mut self, f: &mut impl FmtWrite, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Binary(bin_expr) => self.fmt_binary_operands(f, bin_expr),
            expr => self.fmt_expr(f, expr),
        }
    }

    fn fmt_return(&mut self, f: &mut impl FmtWrite, values: &[Expr]) -> Result<()> {
        write!(f, "return")?;
        if !values.is_empty() {
            write!(f, " ")?;
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    write!(f, ", ")?;
                }
                self.fmt_expr(f, value)?;
            }
        }
        writeln!(f)?;
        Ok(())
    }

    fn fmt_call(&mut self, f: &mut impl FmtWrite, call: &Call) -> Result<()> {
        self.fmt_prefix_expr(f, &call.name)?;
        if let Some(method) = &call.method {
            if !is_lua_name(method.as_str()) {
                return Error::new_parser(format!(
                    "method name {:?} is not a valid Lua name",
                    method.as_str()
                ))
                .into();
            }
            write!(f, ":{method}")?;
        }
        write!(f, "(")?;
        for (i, arg) in call.args.iter().enumerate() {
            if i != 0 {
                write!(f, ", ")?;
            }
            self.fmt_expr(f, arg)?;
        }
        write!(f, ")")?;
        Ok(())
    }

    fn fmt_assign(&mut self, f: &mut impl FmtWrite, assign: &Assign) -> Result<()> {
        let Assign { target, rhs } = assign;
        match target {
            Var::Name(name) => write!(f, "{name}")?,
            Var::Index(index) => self.fmt_index(f, index)?,
        }
        write!(f, " = ")?;
        self.fmt_expr(f, rhs)?;
        writeln!(f)?;
        Ok(())
    }

    fn fmt_block_stmt(&mut self, f: &mut impl FmtWrite, block: &Block) -> Result<()> {
        writeln!(f, "do")?;
        self.with_indent(|scribe| scribe.fmt_block(f, block))?;
        self.fmt_end(f)
    }

    /// Format an `if` statement, writing an `else` block that holds only
    /// another `if` as an `elseif` clause.
    fn fmt_if_block(&mut self, f: &mut impl FmtWrite, if_block: &IfBlock) -> Result<()> {
        write!(f, "if ")?;
        let mut clause = if_block;
        loop {
            self.fmt_condition(f, &clause.cond)?;
            writeln!(f, " then")?;
            self.with_indent(|scribe| scribe.fmt_block(f, &clause.then))?;
            let Some(else_) = &clause.else_ else {
                break;
            };
            self.fmt_indent(f)?;
            if let [Node::Stmt(Stmt::If(elseif))] = else_.nodes.as_slice() {
                write!(f, "elseif ")?;
                clause = elseif;
                continue;
            }
            writeln!(f, "else")?;
            self.with_indent(|scribe| scribe.fmt_block(f, else_))?;
            break;
        }
        self.fmt_end(f)
    }

    fn fmt_while(&mut self, f: &mut impl FmtWrite, while_loop: &WhileLoop) -> Result<()> {
        write!(f, "while ")?;
        self.fmt_condition(f, &while_loop.cond)?;
        writeln!(f, " do")?;
        self.with_indent(|scribe| scribe.fmt_block(f, &while_loop.body))?;
        self.fmt_end(f)
    }

    fn fmt_repeat(&mut self, f: &mut impl FmtWrite, repeat_loop: &RepeatLoop) -> Result<()> {
        writeln!(f, "repeat")?;
        self.with_indent(|scribe| scribe.fmt_block(f, &repeat_loop.body))?;
        self.fmt_indent(f)?;
        write!(f, "until ")?;
        self.fmt_condition(f, &repeat_loop.cond)?;
        writeln!(f)?;
        Ok(())
    }

    fn fmt_numeric_for(&mut self, f: &mut impl FmtWrite, numeric_for: &NumericFor) -> Result<()> {
        write!(f, "for {} = ", numeric_for.var)?;
        self.fmt_expr(f, &numeric_for.start)?;
        write!(f, ", ")?;
        self.fmt_expr(f, &numeric_for.limit)?;
        if let Some(step) = &numeric_for.step {
            write!(f, ", ")?;
            self.fmt_expr(f, step)?;
        }
        writeln!(f, " do")?;
        self.with_indent(|scribe| scribe.fmt_block(f, &numeric_for.body))?;
        self.fmt_end(f)
    }

    fn fmt_generic_for(&mut self, f: &mut impl FmtWrite, generic_for: &GenericFor) -> Result<()> {
        write!(f, "for {}, {} in ", generic_for.key, generic_for.value)?;
        self.fmt_expr(f, &generic_for.table)?;
        writeln!(f, " do")?;
        self.with_indent(|scribe| scribe.fmt_block(f, &generic_for.body))?;
        self.fmt_end(f)
    }

    /// Write the `end` that closes a block statement at the current level.
    fn fmt_end(&mut self, f: &mut impl FmtWrite) -> Result<()> {
        self.fmt_indent(f)?;
        writeln!(f, "end")?;
        Ok(())
    }
}
