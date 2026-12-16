//! Lua 4.0 bytecode decoding and decompilation.
//!
//! [`decompile`] turns a compiled chunk into source text. It runs three
//! stages, each in its own module:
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
//! 2. `Parser` rebuilds the syntax tree of one prototype. It steps through
//!    the instructions while simulating the virtual machine's operand stack,
//!    so values pushed onto the stack become expressions and the instructions
//!    that consume them become statements. Nested functions are parsed
//!    where their closures are created, which names their upvalues. Locals
//!    and parameters are named from debug information when the chunk has
//!    it, and given generated names otherwise that no global or enclosing
//!    local uses.
//!    Control flow is rebuilt from jump targets: `cfg` resolves and checks
//!    them, `branch` identifies the conditions, short-circuit expressions
//!    and their exits, and `structure` finds the blocks that they control,
//!    which the parser turns into `if`, `while`, `repeat` and `for`
//!    statements.
//! 3. `Scribe` formats the syntax tree as Lua 4.0 source text. It refuses
//!    to write a tree that has no valid Lua 4.0 form.
//!
//! Only the first stage is public on its own, to inspect the instructions of a
//! chunk. The syntax tree is an implementation detail.

mod ast;
mod branch;
mod cfg;
mod decoder;
mod naming;
mod parser;
mod scribe;
mod stack;
mod structure;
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

use decoder::DEFAULT_MAX_PROTO_DEPTH;
use parser::{Parser, DEFAULT_MAX_NESTING};
use scribe::Scribe;

use crate::errors::Result;

/// Settings of [`decompile`].
///
/// The default settings make no guesses about the original source.
///
/// # Recursion limits
///
/// The decompiler calls itself for each level of nested code, on the caller's
/// thread. [`max_proto_depth`](Self::max_proto_depth) and
/// [`max_nesting`](Self::max_nesting) bound that recursion, so that a chunk is
/// rejected with an error before it overflows the call stack, which would end
/// the process.
///
/// How deep is safe depends on the size of the caller's stack and on the
/// build: debug builds need more stack for each level. The
/// defaults are meant for a stack of 8 MiB, which `luad` uses. Lower them to
/// decompile untrusted chunks on a smaller stack, and raise them only together
/// with the stack size.
#[derive(Debug, Clone)]
pub struct Options {
    /// Whether to write functions of a stripped chunk as methods,
    /// `function t:m()`, when the chunk calls a method of the same name. Off
    /// by default.
    ///
    /// The bytecode does not record which form the source used, so this is a
    /// guess: it misses methods that are only called from elsewhere, and
    /// also applies to an unrelated function that shares a method's name.
    /// Both forms compile to the same instructions.
    pub infer_self: bool,

    /// Deepest nesting of functions that is decoded. The default is 256.
    ///
    /// The main function is at depth 0, so a limit of 0 accepts only chunks
    /// without nested functions. A deeper chunk is a
    /// [decoder error](crate::errors::ErrorKind::Decoder).
    pub max_proto_depth: usize,

    /// Deepest nesting of blocks, functions and conditions inside expressions
    /// that is parsed. The default is 200.
    ///
    /// The main function's block is the first level, so a limit of 0 rejects
    /// every chunk. The body of a nested function continues from the level of
    /// the code that creates it, so functions count towards this limit as well
    /// as towards [`max_proto_depth`](Self::max_proto_depth). Code that is
    /// long rather than nested, such as a chain of `elseif` clauses or
    /// `a + b + c`, does not count. Deeper code is a
    /// [parser error](crate::errors::ErrorKind::Parser).
    pub max_nesting: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            infer_self: false,
            max_proto_depth: DEFAULT_MAX_PROTO_DEPTH,
            max_nesting: DEFAULT_MAX_NESTING,
        }
    }
}

/// Decompile a binary Lua 4.0 chunk to Lua source text.
///
/// This runs on the caller's thread, and needs more stack the deeper the code
/// is nested: see [`Options`](Options#recursion-limits).
///
/// # Errors
///
/// [`Error::kind`](crate::errors::Error::kind) tells the failures apart:
///
/// - [`ErrorKind::Decoder`](crate::errors::ErrorKind::Decoder) if `chunk` is
///   not a valid Lua 4.0 chunk, has an unsupported layout, or exceeds
///   [`Options::max_proto_depth`].
/// - [`ErrorKind::Parser`](crate::errors::ErrorKind::Parser) if its
///   instructions cannot be turned into Lua source, or exceed
///   [`Options::max_nesting`].
///
/// # Examples
///
/// ```
/// use lua_decompiler::errors::ErrorKind;
/// use lua_decompiler::lua40::{decompile, Options};
///
/// let options = Options {
///     max_nesting: 50,
///     ..Options::default()
/// };
/// let error = decompile(b"x = 1", &options).unwrap_err();
/// assert!(matches!(error.kind(), ErrorKind::Decoder(_)));
/// ```
pub fn decompile(chunk: &[u8], options: &Options) -> Result<String> {
    let main_proto = Decoder::new(chunk)
        .max_proto_depth(options.max_proto_depth)
        .decode()?;
    let syntax = Parser::new(&main_proto)
        .infer_self(options.infer_self)
        .max_nesting(options.max_nesting)
        .parse()?;
    let mut source = String::new();
    Scribe::new().fmt_syntax(&mut source, &syntax)?;
    Ok(source)
}
