//! `opcodes`, which counts the opcodes used by a directory of Lua 4.0 chunks.
//!
//! The counts show which instructions real scripts depend on. The chunks are
//! only decoded; use `luad --batch` to check that they also decompile.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use clap::Parser;

use lua_decompiler::lua40::{Decoder, Opcode, Proto};

/// Call stack size of the thread that does the work, in bytes.
///
/// The decoder calls itself for each level of nested functions, up to a fixed
/// limit. The main thread's 1 MB on Windows is too small for that limit in a
/// debug build. `luad` uses the same size.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// Extension of the compiled game scripts.
const CHUNK_EXTENSION: &str = "sco";

/// Count the opcodes used by the Lua 4.0 chunks below a directory.
///
/// Prints a tab-separated line for each chunk, then the totals and how often
/// each opcode occurs. The exit status is a failure if any chunk cannot be
/// decoded, or if there are none.
#[derive(Parser, Debug)]
#[command(name = "opcodes", version)]
struct Cli {
    /// Directory to search recursively for .sco files
    #[arg(value_name = "DIRECTORY")]
    root: PathBuf,
}

/// Number of occurrences of each opcode, in the order of their values.
type OpcodeCounts = BTreeMap<Opcode, u64>;

/// Scan outcome of one file.
struct FileReport {
    /// Size of the file in bytes, or 0 if it could not be read.
    size: usize,
    /// The opcodes of every function in the chunk, or why it was not decoded.
    counts: Result<OpcodeCounts, String>,
}

fn main() -> ExitCode {
    let root = Cli::parse().root;
    let worker = thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(move || match run(&root) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        });
    match worker.map(thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        // The panic message has already been printed.
        Ok(Err(_)) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("failed to start a thread: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Scan the chunks below `root` and print the report.
fn run(root: &Path) -> io::Result<ExitCode> {
    let paths = find_chunks(root)?;
    let mut out = io::stdout().lock();
    let mut totals = OpcodeCounts::new();
    let mut total_size = 0;
    let mut failed = 0;

    writeln!(out, "file\tbytes\tinstructions\terror")?;
    for path in &paths {
        let FileReport { size, counts } = scan_file(path);
        total_size += size;
        let name = path.strip_prefix(root).unwrap_or(path).display();
        match counts {
            Ok(counts) => {
                writeln!(out, "{name}\t{size}\t{}\t", counts.values().sum::<u64>())?;
                for (opcode, count) in counts {
                    *totals.entry(opcode).or_default() += count;
                }
            }
            Err(error) => {
                failed += 1;
                writeln!(out, "{name}\t{size}\t\t{error}")?;
            }
        }
    }

    writeln!(
        out,
        "\nfiles={} failed={failed} bytes={total_size} instructions={}",
        paths.len(),
        totals.values().sum::<u64>()
    )?;
    writeln!(out, "opcode frequencies (unused opcodes are not listed):")?;
    for (opcode, count) in &totals {
        // `Opcode` does not support padding, so it is formatted first.
        let name = opcode.to_string();
        writeln!(out, "  {:02} {name:<15} {count}", *opcode as u8)?;
    }

    Ok(if failed == 0 && !paths.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Find the files with the [`CHUNK_EXTENSION`] below `root`, sorted by path.
///
/// Symbolic links are skipped, because they could lead back to a directory
/// above them. An unreadable directory is an error, since the counts would
/// silently be incomplete without it.
fn find_chunks(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut chunks = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        let locate = |error: io::Error| {
            let message = format!("failed to read {}: {error}", directory.display());
            io::Error::new(error.kind(), message)
        };
        for entry in fs::read_dir(&directory).map_err(locate)? {
            let entry = entry.map_err(locate)?;
            let file_type = entry.file_type().map_err(locate)?;
            let path = entry.path();
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(CHUNK_EXTENSION))
            {
                chunks.push(path);
            }
        }
    }
    chunks.sort();
    Ok(chunks)
}

/// Decode the chunk in the file at `path` and count its opcodes.
fn scan_file(path: &Path) -> FileReport {
    let code = match fs::read(path) {
        Ok(code) => code,
        Err(error) => {
            return FileReport {
                size: 0,
                counts: Err(error.to_string()),
            }
        }
    };
    let counts = Decoder::new(&code)
        .decode()
        .map(|main| count_opcodes(&main))
        .map_err(|error| error.to_string());
    FileReport {
        size: code.len(),
        counts,
    }
}

/// Count the opcodes of `main` and of all functions nested in it.
fn count_opcodes(main: &Proto) -> OpcodeCounts {
    let mut counts = OpcodeCounts::new();
    let mut pending = vec![main];
    while let Some(proto) = pending.pop() {
        for opcode in proto.opcodes() {
            *counts.entry(opcode).or_default() += 1;
        }
        pending.extend(proto.nested());
    }
    counts
}
