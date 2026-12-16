//! Lua 4.0 bytecode decoding and decompilation.
//!
//! Decompilation runs in three stages, each in its own module:
//!
//! ```text
//! binary chunk -> Decoder -> Proto/Op IR -> Parser -> Syntax AST -> Scribe -> Lua source
//! ```
//!
//! 1. [`Decoder`] reads a compiled chunk. It validates the header (byte
//!    order, type widths and instruction layout), then reads the main
//!    function and its nested functions into a tree of [`Proto`]s. Each
//!    prototype holds its constants, debug information, and instructions
//!    decoded into typed operations with checked operands.
//! 2. [`Parser`] rebuilds the syntax tree of one prototype. It steps through
//!    the instructions while simulating the virtual machine's operand stack,
//!    so values pushed onto the stack become expressions and the instructions
//!    that consume them become statements. Nested functions are parsed
//!    where their closures are created, which names their upvalues. Locals
//!    and parameters are named from debug information when the chunk has
//!    it, and given generated names otherwise that no global or enclosing
//!    local uses.
//!    Control flow is rebuilt from jump targets: `cfg` resolves and checks
//!    them, and `branch` identifies the conditions, short-circuit
//!    expressions and their exits, which the parser turns into `if`,
//!    `while`, `repeat` and `for` statements.
//! 3. [`Scribe`] formats the syntax tree as Lua 4.0 source text. It refuses
//!    to write a tree that has no valid Lua 4.0 form.

mod ast;
mod branch;
mod cfg;
mod decoder;
mod parser;
mod scribe;
#[cfg(test)]
mod test_assignment;
#[cfg(test)]
mod test_call;
#[cfg(test)]
mod test_control_flow;
#[cfg(test)]
mod test_expression;
#[cfg(test)]
mod test_function;
#[cfg(test)]
mod test_nesting;
#[cfg(test)]
mod test_round_trip;
#[cfg(test)]
mod test_support;

pub use decoder::{Decoder, Opcode, Proto};
pub use parser::Parser;
pub use scribe::Scribe;
