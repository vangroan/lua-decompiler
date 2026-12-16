//! Tests for the `luad` command-line tool.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Compiled chunk of `x = 1`, little-endian with 4-byte `int`, `size_t` and
/// instructions, and 8-byte numbers.
fn valid_chunk() -> Vec<u8> {
    let mut chunk = b"\x1bLua\x40".to_vec();
    // Byte order, the sizes of int, size_t and instruction, the bits of an
    // instruction's arguments, opcode and B argument, and the number size.
    chunk.extend([1, 4, 4, 4, 32, 6, 9, 8]);
    chunk.extend(3.141_592_653_589_793_4e8_f64.to_le_bytes());
    let int = |value: u32| value.to_le_bytes();
    // No source name, line 0, no parameters and not vararg.
    chunk.extend([int(0), int(0), int(0)].concat());
    chunk.push(0);
    // A stack of one slot, no locals or lines, and one string, "x".
    chunk.extend([int(1), int(0), int(0), int(1), int(2)].concat());
    chunk.extend(b"x\0");
    // No numbers or nested functions, and 3 instructions:
    // PUSHINT 1 (with its excess of 2^25 - 1), SETGLOBAL 0, END.
    chunk.extend([int(0), int(0), int(3)].concat());
    chunk.extend([int((1 << 25) << 6 | 6), int(19), int(0)].concat());
    chunk
}

/// Create an empty directory for the files of one test.
fn scratch_directory(test: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("scratch directory should be created");
    directory
}

/// Write files, given by their path below `directory`.
fn write_files(directory: &Path, files: &[(&str, &[u8])]) {
    for (name, contents) in files {
        let path = directory.join(name);
        let parent = path.parent().expect("a file has a parent");
        fs::create_dir_all(parent).expect("directory should be created");
        fs::write(path, contents).expect("file should be written");
    }
}

/// Run `luad` in `directory`.
fn luad(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_luad"))
        .current_dir(directory)
        .args(args)
        .output()
        .expect("luad should run")
}

/// Standard output, with the same line ends and path separators everywhere.
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .replace('\\', "/")
}

#[test]
fn prints_its_version() {
    let directory = scratch_directory("version");

    let output = luad(&directory, &["--version"]);

    assert!(output.status.success());
    // The release workflow compares this line with the version it releases.
    assert_eq!(
        stdout(&output),
        format!("luad {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn prints_the_source_of_one_chunk() {
    let directory = scratch_directory("one_chunk");
    write_files(&directory, &[("a.sco", &valid_chunk())]);

    let output = luad(&directory, &["a.sco"]);
    assert!(output.status.success());
    assert_eq!(stdout(&output), "x = 1\n\n");

    let output = luad(&directory, &["--disassemble", "a.sco"]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("OP_PUSHINT S=1"));
}

#[test]
fn batch_reports_every_chunk_below_a_directory() {
    let directory = scratch_directory("batch");
    let chunk = valid_chunk();
    write_files(
        &directory,
        &[
            ("scripts/b.sco", &chunk),
            // Chunks are recognized by their signature, not their name.
            ("scripts/a.bin", &chunk),
            ("scripts/nested/cut.sco", &chunk[..chunk.len() - 1]),
            ("scripts/nested/z.sco", &chunk),
            // Not chunks: other data, and files shorter than the signature.
            ("scripts/notes.txt", b"not a chunk"),
            ("scripts/empty.sco", b""),
        ],
    );

    let output = luad(&directory, &["--batch", "scripts"]);
    assert!(!output.status.success(), "one chunk is truncated");
    let report = stdout(&output);
    let lines: Vec<&str> = report.lines().collect();
    let [a, b, cut, z, total] = lines.as_slice() else {
        panic!("the report should have 5 lines:\n{report}");
    };
    assert_eq!(*a, "ok      scripts/a.bin");
    assert_eq!(*b, "ok      scripts/b.sco");
    assert!(
        cut.starts_with("failed  scripts/nested/cut.sco: decoder error: "),
        "{cut}"
    );
    assert_eq!(*z, "ok      scripts/nested/z.sco");
    assert_eq!(*total, "3 ok, 1 failed");
}

#[test]
fn batch_checks_files_that_are_named_directly() {
    let directory = scratch_directory("batch_files");
    write_files(
        &directory,
        &[("a.sco", &valid_chunk()), ("notes.txt", b"not a chunk")],
    );

    let output = luad(&directory, &["--batch", "a.sco", "a.sco"]);
    assert!(output.status.success());
    assert!(stdout(&output).ends_with("2 ok, 0 failed\n"));

    // Unlike in a directory, a named file that is not a chunk, or does not
    // exist, is a failure.
    let output = luad(
        &directory,
        &["--batch", "notes.txt", "missing.sco", "a.sco"],
    );
    assert!(!output.status.success());
    let report = stdout(&output);
    assert!(report.contains("failed  notes.txt: "), "{report}");
    assert!(report.contains("failed  missing.sco: "), "{report}");
    assert!(report.ends_with("1 ok, 2 failed\n"), "{report}");
}

#[test]
fn rejects_batches_without_chunks_and_several_files_without_batch() {
    let directory = scratch_directory("no_chunks");
    write_files(&directory, &[("notes.txt", b"not a chunk")]);

    let output = luad(&directory, &["--batch", "."]);
    assert!(!output.status.success(), "an empty batch checks nothing");
    assert_eq!(stdout(&output), "0 ok, 0 failed\n");

    let output = luad(&directory, &["a.sco", "b.sco"]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("use --batch"), "{message}");
}
