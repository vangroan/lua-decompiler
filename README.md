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
- `luad --infer-self <chunk.sco>` guesses which functions are methods.

### Methods in stripped chunks

`function t:m(b)` and `function t.m(self, b)` compile to the same bytecode. Only
the debug name `self` tells them apart, and stripped chunks do not have it. By
default `luad` writes such functions with an explicit first parameter:
`function t.m(a, b)`.

With `--infer-self`, a function stored as `t.m` is written as `function t:m(...)`
if the same chunk calls a method of that name on any object, as in `x:m()`. This
is a guess:

- Methods that are only called from other chunks or from the host program are
  not found.
- An ordinary function that shares its name with a called method is also written
  as a method.
- Functions in table constructors, as in `t = {m = function(a) end}`, are never
  changed, because Lua has no method form for them.
- Nothing is inferred where the name `self` would clash: in a chunk that uses a
  global `self`, or for a method that captures the `self` of another one.

The output compiles to the same bytecode with and without the option.

## Library

`lua40::decompile` converts the bytes of a compiled chunk to Lua source:

```rust
use lua_decompiler::lua40::{decompile, Options};

let source = decompile(&chunk, &Options::default())?;
```

Deeply nested code needs more call stack. `Options` has limits for the nesting,
`max_proto_depth` and `max_nesting`; lower them to decompile untrusted chunks on
a thread with a small stack.

To inspect the instructions without decompiling them, use `lua40::Decoder`.

## Releasing

1. In a pull request, change `version` under `[workspace.package]` in the root
   `Cargo.toml`, which the library and `luad` share, and run `cargo check` to
   update `Cargo.lock`.
2. After merging it, tag that commit on `main` with the same version and push
   the tag, for example `git tag v0.2.0` and `git push origin v0.2.0`.
3. The release workflow runs the tests, builds the binaries and creates a draft
   release. Check its notes and files, then publish it.

If a run fails after creating the draft, delete the draft before running the
workflow again.

# Licence

This is free and unencumbered software released into the public domain.
