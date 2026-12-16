//! Tests for the public library API, as a caller outside the crate uses it.

use lua_decompiler::errors::ErrorKind;
use lua_decompiler::lua40::{decompile, Options};

/// `PUSHINT 1`: the opcode is 6, and the signed argument above the 6 opcode
/// bits has an excess of 2^25 - 1.
const PUSHINT_1: u32 = (1 << 25) << 6 | 6;
/// `SETGLOBAL 0`, which pops a value into the global named by string 0.
const SETGLOBAL_0: u32 = 19;
const END: u32 = 0;

/// Stripped chunk with the given instructions, one stack slot and the string
/// "x", little-endian with 4-byte `int`, `size_t` and instructions, and 8-byte
/// numbers.
fn chunk(instructions: &[u32]) -> Vec<u8> {
    let int = |value: u32| value.to_le_bytes();
    let mut chunk = b"\x1bLua\x40".to_vec();
    // Byte order, the sizes of int, size_t and instruction, the bits of an
    // instruction's arguments, opcode and B argument, and the number size.
    chunk.extend([1, 4, 4, 4, 32, 6, 9, 8]);
    chunk.extend(3.141_592_653_589_793_4e8_f64.to_le_bytes());
    // No source name, line 0, no parameters and not vararg.
    chunk.extend([int(0), int(0), int(0)].concat());
    chunk.push(0);
    // A stack of one slot, no locals or lines, and one string.
    chunk.extend([int(1), int(0), int(0), int(1), int(2)].concat());
    chunk.extend(b"x\0");
    // No numbers or nested functions.
    chunk.extend([int(0), int(0)].concat());
    let count = u32::try_from(instructions.len()).expect("fixture should be short");
    chunk.extend(int(count));
    chunk.extend(
        instructions
            .iter()
            .flat_map(|&instruction| int(instruction)),
    );
    chunk
}

#[test]
fn decompiles_a_chunk_in_one_call() {
    // x = 1
    let source = decompile(&chunk(&[PUSHINT_1, SETGLOBAL_0, END]), &Options::default())
        .expect("chunk should decompile");

    assert_eq!(source, "x = 1\n");
}

#[test]
fn tells_decoder_errors_from_parser_errors() {
    let mut truncated = chunk(&[PUSHINT_1, SETGLOBAL_0, END]);
    truncated.pop();
    let error = decompile(&truncated, &Options::default()).expect_err("chunk is truncated");
    assert!(matches!(error.kind(), ErrorKind::Decoder(_)), "{error}");

    // SETGLOBAL has no value to pop.
    let underflow = chunk(&[SETGLOBAL_0, END]);
    let error = decompile(&underflow, &Options::default()).expect_err("the stack is empty");
    assert!(matches!(error.kind(), ErrorKind::Parser(_)), "{error}");
}
