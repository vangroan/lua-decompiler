use std::fs;
use std::process::ExitCode;
use std::thread;

use clap::Parser;

use lua_decompiler::lua40;

/// Call stack size of the thread that does the work, in bytes.
///
/// The decompiler calls itself for each level of nested code, up to a fixed
/// limit. The main thread's 1 MB on Windows is too small for that limit in a
/// debug build, so the work runs on a thread of the size that is usual for the
/// main thread on Linux.
const STACK_SIZE: usize = 8 * 1024 * 1024;

#[derive(Parser, Debug)]
struct Cli {
    file: String,

    #[arg(
        long,
        help = "Print the decoded instruction listing instead of decompiling"
    )]
    disassemble: bool,
}

fn main() -> ExitCode {
    let worker = thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(|| match run() {
            Ok(()) => ExitCode::SUCCESS,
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

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Cli::parse();

    let code = fs::read(&args.file).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("failed to read {}: {error}", args.file),
        )
    })?;
    let mut decoder = lua40::Decoder::new(&code);
    // TODO: Should decode return a chunk (with header info)?
    let main_proto = decoder.decode()?;
    if args.disassemble {
        print!("{main_proto}");
        return Ok(());
    }

    let mut parser = lua40::Parser::new(&main_proto);
    let syntax = parser.parse()?;
    let mut scribe = lua40::Scribe::new();
    let mut buf = String::new();
    scribe.fmt_syntax(&mut buf, &syntax)?;
    println!("{buf}");
    Ok(())
}
