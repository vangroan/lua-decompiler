# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Purpose

This repository is a Rust library and command-line tool for decoding Lua 4.0
bytecode, converting it into a syntax tree, and emitting Lua source text.

Agents working in this repository must prioritize:

1. Correctness for binary formats and bytecode semantics.
2. Small, reviewable changes.
3. Readable code and generous documentation.
4. Preservation of public API behavior unless a change explicitly requests
   otherwise.

Do not treat this project as an ordinary text-processing application. Byte
width, signedness, endianness, instruction layout, VM stack behavior, and
control-flow offsets are part of the implementation contract.

## Commands

```powershell
cargo fmt --all                                 # apply formatting
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test                                      # everything that needs no C compiler
cargo test reconstructs_if_elseif_else_chains   # one test, by name substring
cargo test lua40::test_call                    # one test module
cargo test -p luad                              # the luad executable tests

cargo run --bin luad -- <chunk>                 # decompile
cargo run --bin luad -- --disassemble <chunk>   # decoded instruction listing
cargo run --bin luad -- --batch data/aquanox    # check that every chunk decompiles
```

Round trips check that decompiled source compiles back to the original
bytecode. They are ignored by default because they need the reference compiler,
which needs a C compiler (on Windows, the MSVC build tools that the Rust MSVC
toolchain already requires):

```powershell
cargo build -p luac40 --release
cargo test -- --ignored round_trip
```

`round_trip_fixtures` and `round_trip_lua_test_suite`, which checks the scripts
in `vendor/lua40/test`, need only the compiler. `round_trip_corpus` also needs
the game scripts in `data/aquanox`, which are not committed. The tests prefer a
release build of the compiler over a debug one; set `LUAC40` to use another
path. To compare a single file by hand:

```powershell
target/release/luac40 -s -o recompiled.out decompiled.lua
cargo run --bin luad -- --disassemble recompiled.out
```

To see which opcodes the game scripts use, and how often:

```powershell
cargo run -p opcodes -- data/aquanox
```

CI (`.github/workflows/ci.yml`) checks formatting and Clippy, and runs the tests
and the first two round trips on Linux and Windows. The reference compiler
writes 8-byte instructions on 64-bit Linux and 4-byte ones on Windows, so a
round trip that passes locally covers only one chunk layout.

## Repository map

- `src/errors.rs` - shared error result type and error categories.
- `src/reader.rs` - `Endian` and `NumberType`, used by the decoder. Its
  `CodeReader` is an unused stub.
- `src/lua40.rs` - Lua 4.0 module root: `decompile`, which runs the whole
  pipeline, its `Options`, and the public API re-exports.
- `src/lua40/decoder.rs` - chunk format, decoder, opcode IR, prototypes, and the
  disassembly listing.
- `src/lua40/cfg.rs` - jump targets, incoming edges, jump chains, and
  expression stack effects of one prototype.
- `src/lua40/branch.rs` - static reading of condition and short-circuit jump
  clusters, reduced to boolean trees.
- `src/lua40/structure.rs` - the rules that find where `if`, `else` and loop
  conditions begin and end, and which jumps are a `break`.
- `src/lua40/parser.rs` - bytecode-to-AST parser, VM-stack reconstruction,
  structured control flow, and nested functions.
- `src/lua40/stack.rs` - operand-stack slots, what each may be used for, and
  their conversion into expressions.
- `src/lua40/naming.rs` - generated local names, and the names that they must
  avoid.
- `src/lua40/ast.rs` - syntax tree types and AST helper methods.
- `src/lua40/scribe.rs` - AST-to-Lua source formatter.
- `src/lua40/test_*.rs` - end-to-end tests; see [Tests](#tests).
- `src/lua40/test_support.rs` - instruction encoders, chunk builders, and
  `decompile` helpers shared by the test modules.
- `tools/luad/` - workspace member with the `luad` command-line tool, with its
  tests in `tests/cli.rs`. It is a default member and shares its version with the
  library, through `workspace.package` in the root `Cargo.toml`. Dependencies
  that only a tool needs, such as `clap`, belong to the tool's package; the
  library has none.
- `tools/luac40/` - workspace member that builds the reference Lua 4.0 compiler
  (`luac`) from `vendor/lua40`. It is not a default member, so plain `cargo`
  commands do not need a C compiler.
- `tools/opcodes/` - workspace member that counts the opcodes used by a directory
  of chunks, with its tests in `tests/cli.rs`. It is a default member, so plain
  `cargo` commands build and test it.
- `vendor/lua40/` - Lua 4.0 reference source and documentation. Consult it when
  implementing or verifying language semantics, but do not copy code into this
  repository unless its public-domain provenance and licensing are clear.

## How the decompiler fits together

```text
binary chunk -> Decoder -> Proto/Op IR -> Parser -> Syntax AST -> Scribe -> Lua text
```

Keep these stages separate. Do not mix binary decoding, AST construction, and
source formatting in the same type or method.

- `Parser` simulates the VM operand stack over instruction *ranges*, from a
  start `Ip` to an exclusive end. Nested blocks are parsed recursively on the
  same stack and must leave it as they found it.
- Statements are buffered per instruction and collected when their block
  closes. A value can therefore turn out to be a `local` only later, and its
  declaration is still placed at the instruction that pushed it
  (`promote_stack_locals`).
- Conditions are found before any syntax is built. `structure::discover` selects
  a cluster of conditional jumps in the instruction stream, which `branch`
  reduces to a postfix `BoolTree`; the parser then parses each atom's operands
  and builds the expression from the tree.
- `luac` retargets a jump that lands on another jump ("jump threading"), so a
  jump's literal target often is not the end of its construct. Use
  `Cfg::chain_reaches` instead of comparing targets directly, and keep every rule
  that interprets such jumps in `structure.rs`. The parser asks it questions
  through `Parser::structure`.
- Each `OP_CLOSURE` gets its own nested `Parser`. Lua 4.0 upvalues (`%name`) are
  copies taken when the closure is created, not shared variables. Generated
  local names must avoid every global and debug name in the chunk and the names
  visible in enclosing functions.
- Recursion is allowed for nesting, up to `Options::max_proto_depth` and
  `Options::max_nesting`, but not for length: `elseif` chains, `a + b + c`, and
  long conditions are handled iteratively (`BoolTree`, the Scribe's `Piece`
  list). `test_nesting.rs` guards this.

The output must be Lua 4.0, which differs from Lua 5: there are no `true`,
`false` or `in` keywords, and only names, upvalues, calls and indexes can be
called or indexed, so `(expr).x` is not valid.

## Before changing code

1. Identify the exact pipeline stage being changed.
2. Read the surrounding implementation and any relevant Lua 4.0 reference data.
3. Check whether the change affects public types, binary layout, or stack
   semantics.
4. Search for existing TODO and FIXME comments related to the behavior.
5. Make a surgical change. Leave unrelated code as it is.
6. Add focused tests for the behavior introduced or corrected.

For parsing or bytecode changes, document the relevant instruction format and
stack effect in comments or tests. A change that "works for one sample" is not
complete until malformed input and boundary conditions are considered.

## Rust conventions

- rustfmt's default style is authoritative.
- Order import groups: standard library, external crates, local crate.
- Prefer names that describe language or bytecode concepts, with the terminology
  of the Lua reference implementation. Use `ip` for instruction pointers,
  `stack_offset` for stack slots, and names with explicit units for byte widths,
  such as `size_instr`. Avoid `data`, `process`, `handle`, and unexplained
  single letters.
- Use newtypes, as `Ip(u32)` does, when raw numeric values could be confused.
- Prefer borrowed slices and `&str` for inspection, and `String` or boxed slices
  for owned data.
- Keep implementation types private or `pub(super)`. Do not add public APIs
  without a clear caller.
- Never silently cast when the source can overflow or lose its sign. Use
  `try_from`, checked arithmetic, or a documented invariant.
- Use `match` for a closed set of alternatives.
- Use `expect` or `unwrap` only when an invariant is already proven and locally
  obvious. Library and CLI paths return errors instead of using `todo!()` or
  `panic!()`.
- `TODO` comments must describe the missing behavior, not merely mark a location.
- Remove debug `println!` calls once their purpose is complete.

## Documentation

Readability is a feature. Document code generously, especially code that
implements formats or VM behavior.

- Give each module `//!` documentation that explains its role in the pipeline.
  Give `///` documentation to public items, and to private ones whose semantics,
  invariants, or format layout are not obvious. Trivial getters need none.
- Start item summaries with the item's purpose, such as "Copy a local variable
  from a stack slot to the top of the stack."
- Explain why, not just what. Where behavior follows from the reference
  compiler, name the function or file it comes from, such as `cond` in
  `lparser.c`.
- State which stack slot an offset refers to, whether an instruction position is
  inclusive or exclusive, what a jump offset is relative to, which width or byte
  order applies, and whether a value is a local, global, upvalue, constant-table
  index, or AST node.
- Say which behavior is unsupported, and why.
- Use Lua code fences for Lua, Rust fences for Rust, and intra-doc links for
  types. Keep Lua opcode names consistent (`OP_GETLOCAL`).
- Remove stale comments whenever behavior changes.

## Error handling

Use `crate::errors::Result<T>` for fallible library operations. The shared
`Error` type is the public boundary; low-level functions should not expose
`std::io::Error` or `std::fmt::Error` directly.

- Decoder errors (`Error::new_decoder`) describe malformed or unsupported
  bytecode and chunk metadata.
- Parser errors (`Error::new_parser`) describe failure to reconstruct an AST or
  violated bytecode state. The Scribe also uses them for trees that have no Lua
  4.0 form.
- I/O and formatting errors keep their underlying error through `ErrorKind`.
- Say which requirement failed and what was observed, with a value or offset,
  rather than "invalid bytecode".
- Use `Error::at` to add a location. Only the innermost location is kept, so
  enclosing steps can call it as well.

## Binary decoding

Malformed input must become a meaningful error, not a panic or slice overrun.

- Preserve chunk fields as explicitly typed values; do not assume host
  architecture sizes or byte order.
- Validate that `size_instr`, `size_int`, `size_t`, `size_op`, `size_b`, and the
  number width are supported and consistent with each other.
- Use checked arithmetic for offsets and lengths, and prove that an index is in
  bounds before indexing bytecode, constants, strings, locals, or nested
  prototypes.
- Read strings only through the `size_t` representation described by the chunk
  header. Lua strings are bytes and need not be UTF-8.
- Keep the extraction of opcode fields separate from each opcode's semantics.
- When an opcode argument has a sign or bias, state it near the calculation.
- Test both valid and truncated input.

## Changing opcode support

The decoder and the parser handle every Lua 4.0 opcode. A change to one should
stay complete from end to end:

1. The decoded `Op` and its operand checks (`validate_op`).
2. The stack effect, in the parser and, if the opcode can appear inside an
   expression, in `cfg::expression_effect`.
3. The AST representation and its Scribe formatting. Do not add either without
   bytecode semantics behind it.
4. Tests wherever the behavior is independently observable.

Report unsupported input with an explicit error.

## AST conventions

The AST is the boundary between bytecode reconstruction and Lua source output.

- Keep AST nodes structural and language-oriented, not tied to VM instructions
  or to mutable parser state.
- Store source-relevant properties in the AST, not in parser-only state.
- The AST holds only complete nodes. Values that are still under construction
  belong to the parser's `Slot`.
- Prefer small enums and structs over maps or untyped properties.
- Every `match` should handle the complete set of variants deliberately.
- Box large or recursive enum values to keep enum sizes bounded.
- AST methods should be small, total where possible, and say whether they
  consume or borrow data.

## Parser conventions

- Treat `Ip` as the stable identity of an instruction, and of the statements
  buffered at it.
- The operand stack holds `StackValue`s: the instruction that pushed the value
  and a `Slot`. Most slots hold a finished expression. The others, such as an
  open call or a table under construction, may be consumed only by specific
  instructions; validate that before turning one into an expression.
- Check for stack underflow before popping or indexing, and check block
  boundaries before collecting statements into a block.
- Define inclusive and exclusive range ends explicitly.
- Move AST nodes out of the node buffer; do not clone them unless an analysis
  really needs it.
- Keep local-variable promotion rules in the parser, and document how an
  existing expression becomes a declaration.
- Document how each opcode changes stack depth or ownership; do not hide stack
  effects behind helper names.

## Scribe conventions

- The Scribe renders a valid AST. It must not change or infer semantics, or
  reparse emitted source.
- Keep formatting methods separate by AST layer: block, node, statement,
  expression, and condition.
- Change indentation through `with_indent`, or through `Piece::Indent` and
  `Piece::Dedent` inside an expression, so that it is restored when formatting
  fails.
- Keep newlines predictable for each block and statement form.
- Return an error for a tree that has no valid Lua 4.0 form.
- String output must be valid Lua syntax and keep every byte.
- Parentheses must preserve the structure of the expression.

## Tests

A successful decompile does not show that the output is right; a round trip to
identical bytecode does. For any parser or Scribe change:

1. Add a Lua snippet to `FIXTURES` in `test_round_trip.rs`. It is checked with
   and without debug information.
2. Add an end-to-end test to the matching file below. These tests build chunks
   with the helpers in `test_support.rs`, such as `FunctionFixture`,
   `make_frame_chunk`, and the instruction encoders `op`, `u`, `s` and `ab`.
   Quote the Lua source that `luac -s` compiles to those instructions.
3. Run the round trips, including `round_trip_corpus` when `data/aquanox`
   exists, because CI cannot run that one.

| File | Covers |
| --- | --- |
| `decoder.rs` (`tests` module) | headers, primitive reads, instructions, malformed and truncated chunks |
| `test_expression.rs` | constants, operators, strings, table operations, and method calls |
| `test_control_flow.rs` | conditions, loops, and `break` |
| `test_assignment.rs` | multiple assignment and multiple-value `local` declarations |
| `test_call.rs` | calls that keep all results (`MULT_RET`), tail calls, and return lists |
| `test_function.rs` | nested functions, upvalues, parameters, varargs, and local names |
| `test_nesting.rs` | long chains and deeply nested code |
| `test_round_trip.rs` | recompiling with `luac40` and comparing bytecode |
| `tests/library.rs` | the public library API, as an external caller uses it |
| `tools/luad/tests/cli.rs` | the `luad` executable |
| `tools/opcodes/tests/cli.rs` | the `opcodes` executable |

Test modules must not import from each other. Put a helper that more than one of
them needs in `test_support.rs`, which is compiled only for tests.

If a script in `vendor/lua40/test` cannot round trip yet, list it in
`SUITE_KNOWN_FAILURES` with part of its failure reason. The test fails once the
entry is out of date.

Do not add large opaque fixture blobs without provenance or a decoding
description, or tests that merely restate implementation constants.

## Review checklist

Before completing a change, verify:

- The change is in the correct pipeline stage, and module boundaries remain
  coherent.
- Conversions and offsets cannot overflow or underflow, and every index is
  bounds-checked or protected by a proven invariant.
- Every `Result` is propagated or deliberately handled.
- Unsupported behavior is explicit rather than silently misdecoded.
- Tests cover the changed behavior and a meaningful edge case.
- New public items and complex binary or VM behavior are documented.
- Formatting, Clippy, the tests, and the relevant round trips pass. If a command
  is unavailable or the baseline is already broken, report the exact failure
  instead of masking it or changing unrelated code.
- No temporary instrumentation, unrelated files, or generated output is
  included.
