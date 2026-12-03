//! `luac40`: the reference Lua 4.0 compiler, built from `vendor/lua40`.
//!
//! Accepts the same arguments as `luac` 4.0, for example:
//!
//! ```text
//! cargo run -p luac40 -- -s -o out.luac source.lua
//! cargo run -p luac40 -- -l source.lua
//! ```
//!
//! It exists to recompile decompiled source, so that the resulting bytecode
//! can be compared with the original chunk.

use std::ffi::{c_char, c_int, CString};
use std::process::ExitCode;

extern "C" {
    /// `main` of `vendor/lua40/src/luac/luac.c`, renamed by the build script.
    fn luac_main(argc: c_int, argv: *const *const c_char) -> c_int;
}

fn main() -> ExitCode {
    // luac opens files with the C runtime's `fopen`, which takes narrow
    // strings, so arguments must be representable without loss.
    let mut args = Vec::new();
    for arg in std::env::args_os() {
        let Some(text) = arg.to_str() else {
            eprintln!("luac40: argument {arg:?} is not valid UTF-8");
            return ExitCode::FAILURE;
        };
        match CString::new(text) {
            Ok(arg) => args.push(arg),
            Err(_) => {
                eprintln!("luac40: argument {text:?} contains a NUL byte");
                return ExitCode::FAILURE;
            }
        }
    }
    let Ok(argc) = c_int::try_from(args.len()) else {
        eprintln!("luac40: too many arguments");
        return ExitCode::FAILURE;
    };
    let mut argv: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
    argv.push(std::ptr::null());

    // SAFETY: `argv` holds `argc` pointers to NUL-terminated strings owned
    // by `args`, followed by a null pointer, as C's `main` expects. Both
    // vectors outlive the call. luac does not keep the pointers after it
    // returns; it may also exit the process itself.
    let status = unsafe { luac_main(argc, argv.as_ptr()) };
    u8::try_from(status).map_or(ExitCode::FAILURE, ExitCode::from)
}
