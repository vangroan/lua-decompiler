//! Code generator for Lua syntax.
use std::fmt::Write as FmtWrite;

use super::ast::{
    as_lua_name, is_lua_name, Assign, BinExpr, BinOp, Block, Call, Expr, Field, FuncName, Function,
    FunctionStmt, GenericFor, Ident, IfBlock, Index, Lit, LocalVar, Node, NumericFor, RepeatLoop,
    Stmt, Syntax, TableCons, UnaryExpr, UnaryOp, Var, WhileLoop,
};
use crate::errors::{Error, Result};

/// Return the key as a name when it can be written with name sugar.
fn key_as_name(key: &Expr) -> Option<&str> {
    match key {
        Expr::Literal(Lit::Str(text)) => as_lua_name(text),
        _ => None,
    }
}

/// Check whether an expression is written as a number with a minus sign.
///
/// The compiler folds the minus of `-2` into its constant, so such a literal
/// has no [`UnaryExpr`], but it is still read back as a unary minus.
fn is_negative_number(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(Lit::Int(value)) => *value < 0,
        // The sign bit also covers `-0.0`, which is written with its minus.
        Expr::Literal(Lit::Num(value)) => value.is_sign_negative(),
        _ => false,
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
            Stmt::Function(function_stmt) => self.fmt_function_stmt(f, function_stmt),
        }
    }

    /// Format a function definition statement, `function name(...) ... end`.
    fn fmt_function_stmt(
        &mut self,
        f: &mut impl FmtWrite,
        function_stmt: &FunctionStmt,
    ) -> Result<()> {
        write!(f, "function ")?;
        let (base, separator, key) = match &function_stmt.name {
            FuncName::Name(name) => (name, "", None),
            FuncName::Field { table, key } => (table, ".", Some(key)),
            FuncName::Method { table, key } => (table, ":", Some(key)),
        };
        for name in std::iter::once(base).chain(key) {
            if !is_lua_name(name.as_str()) {
                return Error::new_parser(format!(
                    "function name {:?} is not a valid Lua name",
                    name.as_str()
                ))
                .into();
            }
        }
        write!(f, "{base}")?;
        if let Some(key) = key {
            write!(f, "{separator}{key}")?;
        }
        self.fmt_function_body(f, &function_stmt.func)?;
        writeln!(f)?;
        Ok(())
    }

    /// Format a function expression, `function(...) ... end`.
    ///
    /// The body is indented one level deeper than the line the expression
    /// starts on, and the closing `end` lines up with that line; no newline
    /// follows it.
    fn fmt_function_expr(&mut self, f: &mut impl FmtWrite, function: &Function) -> Result<()> {
        write!(f, "function")?;
        self.fmt_function_body(f, function)
    }

    /// Format a parameter list, body and closing `end` of a function.
    fn fmt_function_body(&mut self, f: &mut impl FmtWrite, function: &Function) -> Result<()> {
        write!(f, "(")?;
        for (index, param) in function.params.iter().enumerate() {
            if index != 0 {
                write!(f, ", ")?;
            }
            write!(f, "{param}")?;
        }
        if function.is_vararg {
            if !function.params.is_empty() {
                write!(f, ", ")?;
            }
            write!(f, "...")?;
        }
        writeln!(f, ")")?;
        self.with_indent(|scribe| scribe.fmt_block(f, &function.body))?;
        self.fmt_indent(f)?;
        write!(f, "end")?;
        Ok(())
    }

    fn fmt_local_var(&mut self, f: &mut impl FmtWrite, local_var: &LocalVar) -> Result<()> {
        let LocalVar { names, values } = local_var;
        if names.is_empty() || values.is_empty() {
            return Error::new_parser("local declaration needs a name and a value").into();
        }
        write!(f, "local ")?;
        for (index, name) in names.iter().enumerate() {
            if index != 0 {
                write!(f, ", ")?;
            }
            write!(f, "{name}")?;
        }
        write!(f, " = ")?;
        self.fmt_expr_list(f, values)?;
        writeln!(f)?;
        Ok(())
    }

    /// Format a comma-separated list of expressions.
    fn fmt_expr_list(&mut self, f: &mut impl FmtWrite, exprs: &[Expr]) -> Result<()> {
        for (index, expr) in exprs.iter().enumerate() {
            if index != 0 {
                write!(f, ", ")?;
            }
            self.fmt_expr(f, expr)?;
        }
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
            Expr::Function(function) => self.fmt_function_expr(f, function),
            Expr::Upvalue(name) => {
                write!(f, "%{name}")?;
                Ok(())
            }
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
            Expr::Access(_) | Expr::Upvalue(_) | Expr::Call(_) | Expr::Index(_) => {
                self.fmt_expr(f, expr)
            }
            Expr::Literal(_)
            | Expr::Unary(_)
            | Expr::Binary(_)
            | Expr::Table(_)
            | Expr::Function(_) => Error::new_parser(
                "Lua 4.0 can only call or index a name, a field, or a call result",
            )
            .into(),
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

    /// Format a table constructor.
    ///
    /// Fields are separated by `,`; the switch between the positional and
    /// the named part is written as `;`, as Lua 4.0 requires. A constructor
    /// with a function value writes each field on its own line, so that the
    /// functions' bodies are indented under their fields; others are written
    /// on one line.
    fn fmt_table(&mut self, f: &mut impl FmtWrite, table: &TableCons) -> Result<()> {
        let multiline = table.fields.iter().any(|field| {
            let value = match field {
                Field::Positional(value) | Field::Named { value, .. } => value,
            };
            matches!(value, Expr::Function(_))
        });
        if !multiline {
            write!(f, "{{")?;
            self.fmt_table_fields(f, table, false)?;
            write!(f, "}}")?;
            return Ok(());
        }
        writeln!(f, "{{")?;
        self.with_indent(|scribe| {
            scribe.fmt_indent(f)?;
            scribe.fmt_table_fields(f, table, true)?;
            writeln!(f)?;
            Ok(())
        })?;
        self.fmt_indent(f)?;
        write!(f, "}}")?;
        Ok(())
    }

    /// Format the fields of a table constructor, separated by a space or,
    /// when `multiline`, by a line break and an indent.
    fn fmt_table_fields(
        &mut self,
        f: &mut impl FmtWrite,
        table: &TableCons,
        multiline: bool,
    ) -> Result<()> {
        let mut previous: Option<&Field> = None;
        for field in &table.fields {
            if let Some(previous) = previous {
                let separator = if previous.is_positional() == field.is_positional() {
                    ','
                } else {
                    ';'
                };
                write!(f, "{separator}")?;
                if multiline {
                    writeln!(f)?;
                    self.fmt_indent(f)?;
                } else {
                    write!(f, " ")?;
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
                self.fmt_string_bytes(f, value)?;
                write!(f, "\"")?;
            }
        }
        Ok(())
    }

    /// Format the bytes between the quotes of a string literal.
    ///
    /// Source text is UTF-8, but a Lua string may hold any bytes. Printable
    /// UTF-8 text is written as it is. Control characters and bytes that are
    /// not UTF-8 are written as escapes, so that the literal always compiles
    /// back to the same bytes.
    fn fmt_string_bytes(&self, f: &mut impl FmtWrite, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.utf8_chunks() {
            for character in chunk.valid().chars() {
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
                    // U+0080 to U+009F are control characters of two bytes.
                    character if character.is_control() => {
                        self.fmt_byte_escapes(f, character.encode_utf8(&mut [0; 4]).as_bytes())?
                    }
                    character => write!(f, "{character}")?,
                }
            }
            self.fmt_byte_escapes(f, chunk.invalid())?;
        }
        Ok(())
    }

    /// Format each byte as a decimal escape, `\ddd`.
    ///
    /// An escape stands for one byte, not for a character. It always has
    /// three digits, the most that Lua reads, so a digit after it stays
    /// separate.
    fn fmt_byte_escapes(&self, f: &mut impl FmtWrite, bytes: &[u8]) -> Result<()> {
        for byte in bytes {
            write!(f, "\\{byte:03}")?;
        }
        Ok(())
    }

    /// Format an operand that binds to the operator next to it more tightly
    /// than a unary minus does.
    ///
    /// A negative number needs parentheses there. The base of a power does,
    /// because `-2 ^ 2` is `-(2 ^ 2)` in Lua, and so does the operand of a
    /// minus, because `--2` starts a comment. Other operators keep the minus
    /// with the number, and all other compound operands already have
    /// parentheses.
    fn fmt_tight_operand(&mut self, f: &mut impl FmtWrite, operand: &Expr) -> Result<()> {
        if !is_negative_number(operand) {
            return self.fmt_expr(f, operand);
        }
        write!(f, "(")?;
        self.fmt_expr(f, operand)?;
        write!(f, ")")?;
        Ok(())
    }

    fn fmt_unary_expr(&mut self, f: &mut impl FmtWrite, unary_expr: &UnaryExpr) -> Result<()> {
        write!(f, "(")?;
        match unary_expr.op {
            UnaryOp::Minus => {
                write!(f, "-")?;
                self.fmt_tight_operand(f, &unary_expr.rhs)?;
            }
            UnaryOp::Not => {
                write!(f, "not ")?;
                self.fmt_expr(f, &unary_expr.rhs)?;
            }
        }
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
        match bin_expr.op {
            BinOp::Pow => self.fmt_tight_operand(f, &bin_expr.lhs)?,
            _ => self.fmt_expr(f, &bin_expr.lhs)?,
        }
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
            self.fmt_expr_list(f, values)?;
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
        self.fmt_expr_list(f, &call.args)?;
        write!(f, ")")?;
        Ok(())
    }

    fn fmt_assign(&mut self, f: &mut impl FmtWrite, assign: &Assign) -> Result<()> {
        let Assign { targets, values } = assign;
        if targets.is_empty() || values.is_empty() {
            return Error::new_parser("assignment needs a target and a value").into();
        }
        for (index, target) in targets.iter().enumerate() {
            if index != 0 {
                write!(f, ", ")?;
            }
            match target {
                Var::Name(name) => write!(f, "{name}")?,
                Var::Index(index) => self.fmt_index(f, index)?,
            }
        }
        write!(f, " = ")?;
        self.fmt_expr_list(f, values)?;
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
