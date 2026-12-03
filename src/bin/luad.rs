use std::fs;
use std::process::ExitCode;

use clap::Parser;

use lua_decompiler::lua40;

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
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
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
    println!("output:\n{buf}");
    Ok(())
}
