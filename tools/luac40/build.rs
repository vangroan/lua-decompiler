//! Compile the reference Lua 4.0 compiler from `vendor/lua40`.
//!
//! The layout mirrors `vendor/lua40/src/luac/Makefile`: the Lua core is a
//! static library, and the `luac` objects are linked in directly. Linking
//! the objects directly matters because `luac/stubs.c` replaces some core
//! functions (`lua_open`, `lua_error`, ...) that `luac` does not need in
//! full. The linker then takes those definitions from the stubs and does not
//! pull them from the library, provided that it reads the objects first.
//!
//! `luac.c` defines `main`; it is renamed to `luac_main` so that the Rust
//! entry point in `src/main.rs` can call it.

use std::path::{Path, PathBuf};

/// Lua core sources, as listed in `vendor/lua40/src/Makefile`.
const CORE_SOURCES: [&str; 18] = [
    "lapi.c",
    "lcode.c",
    "ldebug.c",
    "ldo.c",
    "lfunc.c",
    "lgc.c",
    "llex.c",
    "lmem.c",
    "lobject.c",
    "lparser.c",
    "lstate.c",
    "lstring.c",
    "ltable.c",
    "ltests.c",
    "ltm.c",
    "lundump.c",
    "lvm.c",
    "lzio.c",
];

/// `luac` sources, as listed in `vendor/lua40/src/luac/Makefile`.
const LUAC_SOURCES: [&str; 5] = ["dump.c", "luac.c", "opt.c", "print.c", "stubs.c"];

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by Cargo"));
    let vendor = manifest.join("../../vendor/lua40");
    let src = vendor.join("src");
    let luac = src.join("luac");
    println!("cargo:rerun-if-changed={}", vendor.display());

    let base = |build: &mut cc::Build| {
        build
            .include(vendor.join("include"))
            .include(&src)
            .warnings(false)
            // Lua 4.0 predates the MSVC CRT's "secure" function variants.
            .define("_CRT_SECURE_NO_WARNINGS", None);
    };

    let mut core = cc::Build::new();
    base(&mut core);
    // `compile` would tell Cargo to link the library, which then comes before
    // the `luac` objects on Linux. It is linked after them below instead.
    core.cargo_metadata(false)
        .files(CORE_SOURCES.iter().map(|file| src.join(file)))
        .compile("lua40core");

    let mut tool = cc::Build::new();
    base(&mut tool);
    tool.include(&luac)
        .define("main", "luac_main")
        .files(LUAC_SOURCES.iter().map(|file| luac.join(file)));
    for object in tool.compile_intermediates() {
        link_file(&object);
    }
    // `cc` names the library as the target's linker expects it.
    let library = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        "lua40core.lib"
    } else {
        "liblua40core.a"
    };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by Cargo"));
    link_file(&out.join(library));
}

/// Pass an object file or library to the linker, after those passed before it.
fn link_file(file: &Path) {
    println!("cargo:rustc-link-arg-bins={}", file.display());
}
