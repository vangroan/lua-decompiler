//! Slots of the operand stack that [`super::parser`] simulates.
//!
//! Most slots hold a finished expression. The others, such as an open call or
//! a table under construction, may be consumed only by specific instructions.
//! This module defines what each [`Slot`] may be used for, and turns slots
//! into expressions:
//!
//! - [`StackValue::into_expr`] for a single value;
//! - [`value_list`] for the values of an assignment or declaration;
//! - [`expression_list`] for the values of an argument or return list.
//!
//! The stack itself belongs to the parser, along with the instructions that
//! consume the special slots, such as the `OP_CALL` of a method call.

use super::ast::{Call, Expr, Field, Ident, TableCons};
use super::cfg::Ip;
use crate::errors::{Error, Result};

/// Value in one operand-stack slot above the active locals.
#[derive(Debug)]
pub(super) struct StackValue {
    /// Instruction that pushed the value.
    pub(super) origin: Ip,
    pub(super) slot: Slot,
}

/// Contents of an operand-stack slot.
///
/// Most slots hold a finished expression. The others hold values that only
/// specific instructions may consume, so they cannot be turned into an
/// expression until that instruction has run.
#[derive(Debug)]
pub(super) enum Slot {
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
pub(super) struct TableBuilder {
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

impl StackValue {
    /// Convert the slot into a finished expression.
    ///
    /// Fails for slots that only a specific instruction may consume: a
    /// constructor that has not stored all of its declared fields, or the
    /// slots of a method call.
    pub(super) fn into_expr(self) -> Result<Expr> {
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
pub(super) fn value_list(values: Vec<StackValue>) -> Result<Vec<Expr>> {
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
pub(super) fn expression_list(values: impl IntoIterator<Item = StackValue>) -> Result<Vec<Expr>> {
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
    /// Start an empty constructor that must store `declared` fields.
    pub(super) fn new(declared: u32) -> Self {
        Self {
            cons: TableCons::default(),
            declared,
            stored: 0,
            positional: 0,
            second_part: false,
        }
    }

    /// Number of positional fields stored so far.
    pub(super) fn positional(&self) -> u32 {
        self.positional
    }

    /// Append a field in source order.
    ///
    /// Lua 4.0 constructors have at most one positional and one named part
    /// (`{1, 2; x = 3}` or `{x = 3; 1, 2}`), so the field kind may change at
    /// most once.
    pub(super) fn push_field(&mut self, field: Field) -> Result<()> {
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
