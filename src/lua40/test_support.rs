//! Helpers shared by the Lua 4.0 test modules.
//!
//! Tests describe a function by its tables and encoded instructions. This
//! module encodes the instructions ([`op`], [`u`], [`s`] and [`ab`]),
//! serializes the function into a binary chunk, and runs the chunk through
//! the whole pipeline ([`decompile`]).
//!
//! Most fixtures need only [`FunctionFixture`] or [`make_frame_chunk`], which
//! use the [`CORPUS`] layout. Tests that vary the header, the source name or
//! the number constants use [`make_chunk`] and [`make_chunk_with_tables`].

use super::decoder::{Decoder, Opcode, ID_CHUNK, LUA_VERSION, TEST_NUMBER};
use super::{Parser, Scribe};
use crate::reader::Endian;

// ----------------------------------------------------------------------------
// Instructions
// ----------------------------------------------------------------------------

/// Excess applied to signed `S` arguments (`MAXARG_S` for 32-bit
/// instructions with a 6-bit opcode).
const MAX_ARG_S: i64 = (1 << 25) - 1;

/// Instruction with no argument.
pub(super) fn op(opcode: Opcode) -> u64 {
    opcode as u64
}

/// Instruction with an unsigned `U`, `K` or `L` argument.
pub(super) fn u(opcode: Opcode, value: u32) -> u64 {
    opcode as u64 | (u64::from(value) << 6)
}

/// Instruction with a signed `S` argument, such as a jump offset relative to
/// the next instruction.
pub(super) fn s(opcode: Opcode, value: i32) -> u64 {
    let biased = u64::try_from(i64::from(value) + MAX_ARG_S).expect("argument in range");
    opcode as u64 | (biased << 6)
}

/// Instruction with `A` and `B` arguments.
pub(super) fn ab(opcode: Opcode, a: u32, b: u32) -> u64 {
    opcode as u64 | (u64::from(b) << 6) | (u64::from(a) << 15)
}

// ----------------------------------------------------------------------------
// Chunk layout
// ----------------------------------------------------------------------------

/// Header dimensions of a fixture chunk.
#[derive(Clone, Copy)]
pub(super) struct Layout {
    endianess: Endian,
    size_int: u8,
    size_t: u8,
    size_instr: u8,
    /// Bits used by the fields of an instruction. They fill the
    /// instruction unless [`Layout::with_instr_arg`] says otherwise.
    size_instr_arg: u8,
    size_number: u8,
}

/// Layout of the game scripts: little-endian, 4-byte `int`, `size_t` and
/// instructions, and 8-byte numbers.
const CORPUS: Layout = Layout::new(Endian::Little, 4, 4, 4, 8);

impl Layout {
    /// Layout with the given byte order and byte widths.
    pub(super) const fn new(
        endianess: Endian,
        size_int: u8,
        size_t: u8,
        size_instr: u8,
        size_number: u8,
    ) -> Self {
        Self {
            endianess,
            size_int,
            size_t,
            size_instr,
            size_instr_arg: size_instr * 8,
            size_number,
        }
    }

    /// Declare that the instruction fields use only `size_instr_arg` bits.
    pub(super) const fn with_instr_arg(self, size_instr_arg: u8) -> Self {
        Self {
            size_instr_arg,
            ..self
        }
    }

    fn append_integer(self, bytes: &mut Vec<u8>, value: u64, width: u8) {
        let width = usize::from(width);
        match self.endianess {
            Endian::Little => bytes.extend_from_slice(&value.to_le_bytes()[..width]),
            Endian::Big => bytes.extend_from_slice(&value.to_be_bytes()[8 - width..]),
        }
    }

    fn append_int(self, bytes: &mut Vec<u8>, value: u64) {
        self.append_integer(bytes, value, self.size_int);
    }

    /// Append a string as its `size_t` length, which counts the NUL, and its
    /// bytes. `None` is the null string, whose length is 0.
    fn append_string(self, bytes: &mut Vec<u8>, value: Option<&[u8]>) {
        match value {
            None => self.append_integer(bytes, 0, self.size_t),
            Some(value) => {
                self.append_integer(bytes, (value.len() + 1) as u64, self.size_t);
                bytes.extend_from_slice(value);
                bytes.push(0);
            }
        }
    }

    fn append_number(self, bytes: &mut Vec<u8>, number: f64) {
        match (self.endianess, self.size_number) {
            (Endian::Little, 4) => bytes.extend_from_slice(&(number as f32).to_le_bytes()),
            (Endian::Big, 4) => bytes.extend_from_slice(&(number as f32).to_be_bytes()),
            (Endian::Little, 8) => bytes.extend_from_slice(&number.to_le_bytes()),
            (Endian::Big, 8) => bytes.extend_from_slice(&number.to_be_bytes()),
            _ => panic!("test number width must be 4 or 8"),
        }
    }

    /// Chunk header with this layout.
    fn header(self) -> Vec<u8> {
        let mut bytes = vec![
            ID_CHUNK,
            b'L',
            b'u',
            b'a',
            LUA_VERSION,
            match self.endianess {
                Endian::Big => 0,
                Endian::Little => 1,
            },
            self.size_int,
            self.size_t,
            self.size_instr,
            self.size_instr_arg,
            6,
            if self.size_instr_arg == 16 { 4 } else { 9 },
            self.size_number,
        ];
        self.append_number(&mut bytes, TEST_NUMBER);
        bytes
    }
}

// ----------------------------------------------------------------------------
// Functions and chunks
// ----------------------------------------------------------------------------

/// Every part of a function that a fixture can set, ready to be serialized.
///
/// The other builders of this module fill it in, so that the field order of a
/// function is written down only in [`RawFunction::append`].
struct RawFunction<'a> {
    source: Option<&'a [u8]>,
    num_params: u32,
    is_vararg: bool,
    max_stack: u32,
    /// Debug locals as `(name, startpc, endpc)`.
    locals: &'a [(&'a str, u32, u32)],
    strings: &'a [&'a [u8]],
    numbers: &'a [f64],
    /// Nested functions, already serialized with the same layout.
    prototypes: &'a [Vec<u8>],
    instructions: &'a [u64],
}

impl RawFunction<'_> {
    /// Append the function in the field order of `LoadFunction` in
    /// `lundump.c`. `lineDefined` is 0 and there is no line information.
    fn append(&self, bytes: &mut Vec<u8>, layout: Layout) {
        layout.append_string(bytes, self.source);
        layout.append_int(bytes, 0);
        layout.append_int(bytes, u64::from(self.num_params));
        bytes.push(u8::from(self.is_vararg));
        layout.append_int(bytes, u64::from(self.max_stack));
        layout.append_int(bytes, self.locals.len() as u64);
        for (name, startpc, endpc) in self.locals {
            layout.append_string(bytes, Some(name.as_bytes()));
            layout.append_int(bytes, u64::from(*startpc));
            layout.append_int(bytes, u64::from(*endpc));
        }
        layout.append_int(bytes, 0);
        layout.append_int(bytes, self.strings.len() as u64);
        for string in self.strings {
            layout.append_string(bytes, Some(string));
        }
        layout.append_int(bytes, self.numbers.len() as u64);
        for number in self.numbers {
            layout.append_number(bytes, *number);
        }
        layout.append_int(bytes, self.prototypes.len() as u64);
        for prototype in self.prototypes {
            bytes.extend_from_slice(prototype);
        }
        layout.append_int(bytes, self.instructions.len() as u64);
        for instruction in self.instructions {
            layout.append_integer(bytes, *instruction, layout.size_instr);
        }
    }

    /// Build a chunk whose main function is this one.
    fn chunk(&self, layout: Layout) -> Vec<u8> {
        let mut bytes = layout.header();
        self.append(&mut bytes, layout);
        bytes
    }
}

/// Build a chunk without string constants or nested functions. Its main
/// function has no parameters and a stack of two slots.
pub(super) fn make_chunk(
    layout: Layout,
    source: Option<&[u8]>,
    numbers: &[f64],
    instructions: &[u64],
) -> Vec<u8> {
    make_chunk_with_tables(layout, source, &[], numbers, &[], instructions)
}

/// Build a chunk whose main function has no parameters and a stack of two
/// slots. `prototypes` holds functions built by [`make_function`] with the
/// same layout.
pub(super) fn make_chunk_with_tables(
    layout: Layout,
    source: Option<&[u8]>,
    strings: &[&[u8]],
    numbers: &[f64],
    prototypes: &[Vec<u8>],
    instructions: &[u64],
) -> Vec<u8> {
    RawFunction {
        source,
        num_params: 0,
        is_vararg: false,
        max_stack: 2,
        locals: &[],
        strings,
        numbers,
        prototypes,
        instructions,
    }
    .chunk(layout)
}

/// Serialize a function without a source name or constants, to be nested in
/// the chunk of [`make_chunk_with_tables`].
pub(super) fn make_function(layout: Layout, instructions: &[u64]) -> Vec<u8> {
    let mut bytes = Vec::new();
    RawFunction {
        source: None,
        num_params: 0,
        is_vararg: false,
        max_stack: 2,
        locals: &[],
        strings: &[],
        numbers: &[],
        prototypes: &[],
        instructions,
    }
    .append(&mut bytes, layout);
    bytes
}

/// Build a [`CORPUS`] chunk with the given source name, whose main function
/// allows 80 stack slots, enough for large table constructors.
pub(super) fn make_table_chunk(source: &[u8], strings: &[&[u8]], instructions: &[u64]) -> Vec<u8> {
    RawFunction {
        source: Some(source),
        num_params: 0,
        is_vararg: false,
        max_stack: 80,
        locals: &[],
        strings,
        numbers: &[],
        prototypes: &[],
        instructions,
    }
    .chunk(CORPUS)
}

/// Build a [`CORPUS`] chunk whose main function has `num_params` parameters
/// and a stack of `max_stack` slots, for parser fixtures that need more than
/// the default frame of two slots.
pub(super) fn make_frame_chunk(
    num_params: u32,
    max_stack: u32,
    strings: &[&[u8]],
    instructions: &[u64],
) -> Vec<u8> {
    RawFunction {
        source: Some(b"fixture"),
        num_params,
        is_vararg: false,
        max_stack,
        locals: &[],
        strings,
        numbers: &[],
        prototypes: &[],
        instructions,
    }
    .chunk(CORPUS)
}

/// Function of a fixture chunk, with its nested functions and debug locals.
///
/// Chunks built from it use the [`CORPUS`] layout. Each function has the
/// source name `fixture` and no line information.
pub(super) struct FunctionFixture<'a> {
    pub(super) num_params: u32,
    pub(super) is_vararg: bool,
    pub(super) max_stack: u32,
    pub(super) strings: &'a [&'a str],
    /// Debug locals as `(name, startpc, endpc)`, empty when stripped.
    pub(super) locals: &'a [(&'a str, u32, u32)],
    /// Nested functions, indexed by `OP_CLOSURE`.
    pub(super) protos: Vec<FunctionFixture<'a>>,
    pub(super) instructions: Vec<u64>,
}

impl FunctionFixture<'_> {
    /// Build a chunk whose main function is this one.
    pub(super) fn chunk(&self) -> Vec<u8> {
        let mut bytes = CORPUS.header();
        self.append(&mut bytes);
        bytes
    }

    fn append(&self, bytes: &mut Vec<u8>) {
        let strings: Vec<&[u8]> = self.strings.iter().map(|text| text.as_bytes()).collect();
        let prototypes: Vec<Vec<u8>> = self
            .protos
            .iter()
            .map(|proto| {
                let mut bytes = Vec::new();
                proto.append(&mut bytes);
                bytes
            })
            .collect();
        RawFunction {
            source: Some(b"fixture"),
            num_params: self.num_params,
            is_vararg: self.is_vararg,
            max_stack: self.max_stack,
            locals: self.locals,
            strings: &strings,
            numbers: &[],
            prototypes: &prototypes,
            instructions: &self.instructions,
        }
        .append(bytes, CORPUS);
    }
}

// ----------------------------------------------------------------------------
// Decompilation
// ----------------------------------------------------------------------------

/// Decompile a chunk to Lua source, or return the message of the first error.
pub(super) fn decompile(chunk: &[u8]) -> Result<String, String> {
    decompile_with(chunk, false)
}

/// Decompile a chunk, choosing whether [`Parser::infer_self`] is enabled.
pub(super) fn decompile_with(chunk: &[u8], infer_self: bool) -> Result<String, String> {
    let proto = Decoder::new(chunk)
        .decode()
        .map_err(|error| error.to_string())?;
    let syntax = Parser::new(&proto)
        .infer_self(infer_self)
        .parse()
        .map_err(|error| error.to_string())?;
    let mut source = String::new();
    Scribe::new()
        .fmt_syntax(&mut source, &syntax)
        .map_err(|error| error.to_string())?;
    Ok(source)
}

/// Decompile a chunk that must be accepted, and return its source.
fn expect_source(chunk: &[u8]) -> String {
    decompile(chunk).unwrap_or_else(|error| panic!("fixture should decompile: {error}"))
}

/// Decompile a chunk that must be rejected, and return the error message.
fn expect_error(chunk: &[u8]) -> String {
    match decompile(chunk) {
        Ok(source) => panic!("fixture should be rejected, got:\n{source}"),
        Err(error) => error,
    }
}

/// Source of a valid main function.
pub(super) fn decompile_fixture(main: &FunctionFixture) -> String {
    expect_source(&main.chunk())
}

/// Error message for an invalid main function.
pub(super) fn decompile_error(main: &FunctionFixture) -> String {
    expect_error(&main.chunk())
}

/// Source of the valid main function that [`make_frame_chunk`] builds without
/// parameters.
pub(super) fn decompile_frame(max_stack: u32, strings: &[&[u8]], instructions: &[u64]) -> String {
    expect_source(&make_frame_chunk(0, max_stack, strings, instructions))
}

/// Error message for the invalid main function that [`make_frame_chunk`]
/// builds without parameters.
pub(super) fn decompile_frame_error(
    max_stack: u32,
    strings: &[&[u8]],
    instructions: &[u64],
) -> String {
    expect_error(&make_frame_chunk(0, max_stack, strings, instructions))
}
