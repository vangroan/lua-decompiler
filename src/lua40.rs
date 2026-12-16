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

#[cfg(test)]
mod assignment_tests;
mod ast;
mod branch;
#[cfg(test)]
mod call_tests;
mod cfg;
#[cfg(test)]
mod control_flow_tests;
mod decoder;
#[cfg(test)]
mod expression_tests;
#[cfg(test)]
mod function_tests;
#[cfg(test)]
mod nesting_tests;
mod parser;
#[cfg(test)]
mod round_trip_tests;
mod scribe;
#[cfg(test)]
mod test_support;

pub use decoder::{Decoder, Opcode, Proto};
pub use parser::Parser;
pub use scribe::Scribe;
