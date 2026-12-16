//! Tests for the `opcodes` command-line tool.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Serialize a function without constants or debug information, as described
/// by `DumpFunction` in `ldump.c`, with 4-byte little-endian integers.
fn function(nested: &[Vec<u8>], instructions: &[u32]) -> Vec<u8> {
    let int = |value: usize| u32::try_from(value).expect("small value").to_le_bytes();
    // No source name, line 0, no parameters and not vararg.
    let mut bytes = [int(0), int(0), int(0)].concat();
    bytes.push(0);
    // A stack of one slot, and no locals, lines, strings or numbers.
    bytes.extend([int(1), int(0), int(0), int(0), int(0)].concat());
    bytes.extend(int(nested.len()));
    bytes.extend(nested.concat());
    bytes.extend(int(instructions.len()));
    bytes.extend(instructions.iter().flat_map(|word| word.to_le_bytes()));
    bytes
}

/// Add the chunk header before a main function.
fn chunk(main: &[u8]) -> Vec<u8> {
    let mut chunk = b"\x1bLua\x40".to_vec();
    // Byte order, the sizes of int, size_t and instruction, the bits of an
    // instruction's arguments, opcode and B argument, and the number size.
    chunk.extend([1, 4, 4, 4, 32, 6, 9, 8]);
    chunk.extend(3.141_592_653_589_793_4e8_f64.to_le_bytes());
    chunk.extend(main);
    chunk
}

/// Create an empty directory for the files of one test.
fn scratch_directory(test: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("scratch directory should be created");
    directory
}

fn opcodes(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_opcodes"))
        .arg(root)
        .output()
        .expect("opcodes should run")
}

/// Standard output, with the same path separators everywhere.
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace('\\', "/")
}

#[test]
fn counts_opcodes_of_nested_functions_and_several_files() {
    let directory = scratch_directory("opcodes_counts");
    // PUSHNIL 1, END, inside a function with CLOSURE 0 0, END, inside another.
    let inner = function(&[], &[1 << 6 | 4, 0]);
    let middle = function(&[inner], &[48, 0]);
    let outer = chunk(&function(&[middle], &[48, 0]));
    fs::create_dir(directory.join("nested")).expect("directory should be created");
    fs::write(directory.join("a.sco"), outer).expect("file should be written");
    fs::write(directory.join("nested/b.SCO"), chunk(&function(&[], &[0])))
        .expect("file should be written");
    fs::write(directory.join("notes.txt"), "not a chunk").expect("file should be written");

    let output = opcodes(&directory);

    assert!(output.status.success());
    assert_eq!(
        stdout(&output),
        "file\tbytes\tinstructions\terror\n\
         a.sco\t168\t6\t\n\
         nested/b.SCO\t66\t1\t\n\
         \n\
         files=2 failed=0 bytes=234 instructions=7\n\
         opcode frequencies (unused opcodes are not listed):\n\
         \x20 00 OP_END          4\n\
         \x20 04 OP_PUSHNIL      1\n\
         \x20 48 OP_CLOSURE      2\n"
    );
}

#[test]
fn reports_a_malformed_chunk_and_scans_the_rest() {
    let directory = scratch_directory("opcodes_malformed");
    fs::write(directory.join("a.sco"), b"\x1bLua").expect("file should be written");
    fs::write(directory.join("b.sco"), chunk(&function(&[], &[0])))
        .expect("file should be written");

    let output = opcodes(&directory);

    assert!(!output.status.success(), "one chunk is truncated");
    let report = stdout(&output);
    assert!(
        report.contains("\na.sco\t4\t\tdecoder error: truncated version"),
        "{report}"
    );
    assert!(report.contains("\nb.sco\t66\t1\t\n"), "{report}");
    assert!(report.contains("\nfiles=2 failed=1 "), "{report}");
}

#[test]
fn decodes_the_deepest_supported_nesting() {
    let directory = scratch_directory("opcodes_nesting");
    // 256 levels below the main function, the limit of the decoder.
    let mut main = function(&[], &[0]);
    for _ in 0..256 {
        main = function(&[main], &[0]);
    }
    fs::write(directory.join("deep.sco"), chunk(&main)).expect("file should be written");

    let output = opcodes(&directory);

    assert!(output.status.success());
    assert!(stdout(&output).contains(" instructions=257\n"));
}

#[test]
fn fails_without_chunks_or_without_a_directory() {
    let directory = scratch_directory("opcodes_empty");

    let output = opcodes(&directory);
    assert!(!output.status.success(), "an empty scan counts nothing");
    assert!(stdout(&output).contains("files=0 failed=0 "));

    let output = opcodes(&directory.join("missing"));
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("failed to read"), "{message}");
}
