//! `luad`, the command-line decompiler.

use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::panic;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};

use lua_decompiler::lua40;

/// Call stack size of the thread that does the work, in bytes.
///
/// The decompiler calls itself for each level of nested code, up to a fixed
/// limit. The main thread's 1 MB on Windows is too small for that limit in a
/// debug build, so the work runs on a thread of the size that is usual for the
/// main thread on Linux.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// First bytes of every compiled Lua chunk, of any version.
const CHUNK_SIGNATURE: [u8; 4] = *b"\x1bLua";

/// Decompile compiled Lua 4.0 chunks.
#[derive(Parser, Debug)]
#[command(name = "luad", version)]
struct Cli {
    /// Compiled chunk to decompile; with --batch, any number of chunks and
    /// directories
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<PathBuf>,

    /// Print the decoded instruction listing instead of decompiling
    #[arg(long)]
    disassemble: bool,

    /// Check that every chunk decompiles, and report each result instead of
    /// printing the source
    ///
    /// Directories are searched recursively for files that start with the
    /// signature of a compiled Lua chunk. The exit status is a failure if any
    /// chunk fails, or if there are none.
    #[arg(long, conflicts_with = "disassemble")]
    batch: bool,

    /// Guess which functions of a stripped chunk are methods
    ///
    /// Writes `function t.m(a, b)` as `function t:m(b)`, with the first
    /// parameter named `self`, if the same chunk calls a method of that name,
    /// as in `x:m()`. The bytecode does not record which form the source used,
    /// so the guess can be wrong, but both forms compile to the same bytecode.
    #[arg(long, conflicts_with = "disassemble")]
    infer_self: bool,
}

fn main() -> ExitCode {
    let worker = thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(|| match run() {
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

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let args = Cli::parse();
    if args.batch {
        return Ok(run_batch(&args.paths, args.infer_self));
    }

    let [path] = args.paths.as_slice() else {
        Cli::command()
            .error(
                ErrorKind::TooManyValues,
                "only one chunk can be decompiled at a time; use --batch to check several",
            )
            .exit()
    };
    if args.disassemble {
        // TODO: Should decode return a chunk (with header info)?
        print!("{}", lua40::Decoder::new(&read_chunk(path)?).decode()?);
    } else {
        println!("{}", decompile(path, args.infer_self)?);
    }
    Ok(ExitCode::SUCCESS)
}

fn read_chunk(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("failed to read {}: {error}", path.display()),
        )
    })
}

/// Decompile the chunk in the file at `path` to source text.
///
/// `infer_self` is the `--infer-self` option.
fn decompile(path: &Path, infer_self: bool) -> Result<String, Box<dyn Error>> {
    let code = read_chunk(path)?;
    let main_proto = lua40::Decoder::new(&code).decode()?;
    let syntax = lua40::Parser::new(&main_proto)
        .infer_self(infer_self)
        .parse()?;
    let mut source = String::new();
    lua40::Scribe::new().fmt_syntax(&mut source, &syntax)?;
    Ok(source)
}

/// Decompile every chunk in `paths`, printing one line for each and then the
/// totals.
///
/// One bad file does not stop the others from being checked.
fn run_batch(paths: &[PathBuf], infer_self: bool) -> ExitCode {
    let mut succeeded = 0;
    let mut failed = 0;
    let mut report = |path: &Path, result: Result<(), String>| match result {
        Ok(()) => {
            succeeded += 1;
            println!("ok      {}", path.display());
        }
        Err(error) => {
            failed += 1;
            println!("failed  {}: {error}", path.display());
        }
    };

    for path in paths {
        visit_chunks(path, &mut |path, found| {
            let result = match found {
                Ok(()) => check_chunk(path, infer_self),
                Err(error) => Err(error.to_string()),
            };
            report(path, result);
        });
    }

    println!("{succeeded} ok, {failed} failed");
    if failed == 0 && succeeded > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Check that the chunk in the file at `path` decompiles.
///
/// A panic is a bug in the decompiler. It is reported as a failure of this
/// chunk, so that a batch still checks the chunks after it.
fn check_chunk(path: &Path, infer_self: bool) -> Result<(), String> {
    match panic::catch_unwind(|| decompile(path, infer_self).map_err(|error| error.to_string())) {
        Ok(result) => result.map(|_source| ()),
        Err(_) => Err("internal error: the decompiler panicked".to_owned()),
    }
}

/// Call `visit` for each chunk at or below `path`, in a stable order, or with
/// the error for a path that cannot be read.
///
/// A file given as `path` itself is always visited. Below a directory, only
/// files with the [`CHUNK_SIGNATURE`] are, and symbolic links are skipped,
/// because they could lead back to a directory above them.
fn visit_chunks(path: &Path, visit: &mut impl FnMut(&Path, io::Result<()>)) {
    if !path.is_dir() {
        return visit(path, Ok(()));
    }
    let mut pending = vec![path.to_owned()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory).and_then(|entries| {
            entries
                .map(|entry| {
                    let entry = entry?;
                    Ok((entry.path(), entry.file_type()?))
                })
                .collect::<io::Result<Vec<_>>>()
        });
        let mut entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                visit(&directory, Err(error));
                continue;
            }
        };
        entries.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut subdirectories = Vec::new();
        for (path, file_type) in entries {
            if file_type.is_dir() {
                subdirectories.push(path);
            } else if file_type.is_file() {
                match has_chunk_signature(&path) {
                    Ok(true) => visit(&path, Ok(())),
                    Ok(false) => {}
                    Err(error) => visit(&path, Err(error)),
                }
            }
        }
        // The last directory is searched next.
        pending.extend(subdirectories.into_iter().rev());
    }
}

/// Check whether the file at `path` starts with [`CHUNK_SIGNATURE`].
fn has_chunk_signature(path: &Path) -> io::Result<bool> {
    let mut start = Vec::new();
    File::open(path)?
        .take(CHUNK_SIGNATURE.len() as u64)
        .read_to_end(&mut start)?;
    Ok(start == CHUNK_SIGNATURE)
}
