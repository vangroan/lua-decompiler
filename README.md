# Lua 4.0 Decompiler

Decompiler for Lua 4.0

## Installation

Download `luad` for Windows or Linux from the
[releases page](https://github.com/vangroan/lua-decompiler/releases), or build
it from source with `cargo build --release`.

## Usage

- `luad <chunk.sco>` decompiles a chunk.
- `luad --disassemble <chunk.sco>` prints its decoded instructions.
- `luad --batch <path>...` checks that chunks decompile. It accepts files and
  directories, which it searches for compiled Lua chunks of any file name. It
  prints one line for each chunk, with the error if there is one, and then the
  totals. It fails if any chunk does, or if it finds none.

## Releasing

1. In a pull request, change `version` in `Cargo.toml` and run `cargo check` to
   update `Cargo.lock`.
2. After merging it, tag that commit on `main` with the same version and push
   the tag, for example `git tag v0.2.0` and `git push origin v0.2.0`.
3. The release workflow runs the tests, builds the binaries and creates a draft
   release. Check its notes and files, then publish it.

If a run fails after creating the draft, delete the draft before running the
workflow again.

# Licence

This is free and unencumbered software released into the public domain.
