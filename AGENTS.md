# AGENTS.md

## Purpose

This repository is a Rust library and command-line tool for decoding Lua 4.0
bytecode, converting it into an intermediate syntax tree, and emitting Lua
source text.

Agents working in this repository must prioritize:

1. Correctness for binary formats and bytecode semantics.
2. Small, reviewable changes.
3. Readable code and generous documentation.
4. Preservation of public API behavior unless a change explicitly requests
   otherwise.

Do not treat this project as an ordinary text-processing application. Byte
width, signedness, endianness, instruction layout, VM stack behavior, and
control-flow offsets are part of the implementation contract.

## Repository map

- `src/lib.rs` - crate module entry point.
- `src/errors.rs` - shared error result type and error categories.
- `src/reader.rs` - low-level reader types. It is currently a small stub.
- `src/lua40.rs` - Lua 4.0 module root and public API re-exports.
- `src/lua40/decoder.rs` - chunk format, decoder, opcode IR, and prototypes.
- `src/lua40/ast.rs` - decompiler syntax tree types and AST helper methods.
- `src/lua40/cfg.rs` - jump targets, incoming edges, jump threading, and
  expression stack effects of one prototype.
- `src/lua40/branch.rs` - static discovery of condition and short-circuit
  jump clusters, reduced to boolean trees.
- `src/lua40/parser.rs` - bytecode-to-AST parser, VM-stack reconstruction,
  structured control flow, nested functions, and local naming.
- `src/lua40/scribe.rs` - AST-to-Lua source formatter.
- `src/lua40/control_flow_tests.rs` - end-to-end control-flow fixtures.
- `src/lua40/assignment_tests.rs` - end-to-end fixtures for multiple
  assignment and multiple-value `local` declarations.
- `src/lua40/call_tests.rs` - end-to-end fixtures for calls that keep all
  their results (`MULT_RET`), tail calls, and return lists.
- `src/lua40/function_tests.rs` - end-to-end fixtures for nested functions,
  upvalues, parameters, varargs, and local names.
- `src/lua40/nesting_tests.rs` - end-to-end tests for long chains and deeply
  nested code.
- `src/lua40/round_trip_tests.rs` - ignored tests that recompile decompiled
  source with `luac40` and compare bytecode.
- `src/bin/luad.rs` - `luad` command-line entry point.
- `tests/cli.rs` - tests that run the `luad` executable.
- `tools/luac40/` - workspace member that builds the reference Lua 4.0 compiler
  (`luac`) from `vendor/lua40` with the `cc` crate. It needs a C compiler, so it
  is not a default member; the binary lands in `target/` and is never committed.
- `vendor/lua40/` - Lua 4.0 reference source and documentation. Consult it when
  implementing or verifying language semantics, but do not copy code into this
  repository unless its public-domain provenance and licensing are clear.

Keep the pipeline conceptually separated:

```text
binary chunk -> Decoder -> Proto/Op IR -> Parser -> Syntax AST -> Scribe -> Lua text
```

Do not mix binary decoding, AST construction, and source formatting in the same
type or method unless doing so materially simplifies the same responsibility.

## Before changing code

1. Identify the exact pipeline stage being changed.
2. Read the surrounding implementation and any relevant Lua 4.0 reference data.
3. Check whether the change affects public types, binary layout, or stack semantics.
4. Search for existing TODOs and FIXME comments related to the behavior.
5. Make a surgical change. Do not opportunistically replace unrelated unfinished
   implementation.
6. Add focused tests for the behavior introduced or corrected.

For parsing or bytecode changes, document the relevant instruction format and
stack effect in comments or tests. A change that "works for one sample" is not
complete until malformed input and boundary conditions are considered.

## Rust conventions

### Formatting

- Rust style is rustfmt/default style.
- Run `cargo fmt --all` before finishing.
- Do not manually fight rustfmt.
- Keep import groups conventional: standard library, external crates, local
  crate imports. rustfmt does not reorder imports, so organize them deliberately.

### Naming

- Use `snake_case` for functions, methods, variables, modules, and fields.
- Use `UpperCamelCase` for types and traits.
- Use `SCREAMING_SNAKE_CASE` for constants.
- Prefer names that describe language concepts, bytecode concepts, or ownership
  clearly.
- Name instruction pointers `Ip`, offsets `stack_offset`, and byte width values
  using units or explicit names such as `size_instr`.
- Prefer terminology from Lua and VM implementation when it is clearer than a
  generic term.

Good names reveal the invariant:

```rust
fn parse_get_local(&mut self, ip: Ip, stack_offset: u32) -> Result<()> {}
```

Avoid ambiguous names such as `data`, `process`, `handle`, or unexplained
single-letter variables in production code. Short names are acceptable in a
very local loop or when a one-letter name already has standard meaning.

### Types and ownership

- Prefer explicit Rust types when they make an invariant visible.
- Use newtypes, as `Ip(u32)` does, when raw numeric values could otherwise be
  confused.
- Prefer borrowed slices and `&str` for inspection, and `String` or boxed slices
  for owned data.
- Box or structure recursive AST values when direct recursive enum or struct
  fields would have infinite size.
- Do not introduce public APIs without a clear caller and use case.
- Keep internal implementation types private unless another crate or module
  genuinely needs them.
- Be deliberate about integer conversions. Never silently cast when the source
  can overflow or lose sign. Use `try_from`, checked arithmetic, or a documented
  invariant.

### Control flow

- Use `match` for a closed set of alternatives.
- Prefer `Result` and `?` for fallible operations.
- Use `expect` or `unwrap` only when an invariant has already been proven and
  the invariant is locally obvious. Never use them merely to suppress an error.
- Preserve context in errors. A parser error should say that parsing failed and
  why, not merely return `Ok` or panic.
- Do not use `todo!()` or `panic!()` in a public or CLI-facing path unless the
  work is intentionally incomplete and the limitation is clearly documented.
- `TODO` comments must describe the missing behavior, not merely mark a location.
- Remove debug `println!` calls once their diagnostic purpose is complete.
  Introduce a real logger or CLI option for intentionally observable diagnostics.

## Documentation

Readability is a feature. Document code generously, especially code that
implements formats or VM behavior.

### Module and public item documentation

- Public modules, structs, enums, functions, and public fields should have
  `///` or module-level documentation.
- Modules should explain their role in the pipeline.
- Add documentation before complex implementations when it is needed to explain
  semantics, invariants, assumptions, or format layout.
- Explain `why`, not just `what`. An implementation comment should add context
  that code alone does not expose.
- Keep comment spelling, terminology, and Lua opcode names consistent.

Useful documentation topics include:

- Which Lua VM stack slot an offset refers to.
- Whether an instruction position is inclusive or exclusive.
- Which width or byte order is being used.
- What a jump offset is relative to.
- Whether a value is a local, global, upvalue, constant-table index, or AST node.
- Which bytes or instructions represent an invariant.
- Which behavior is currently unsupported and why.

### Documentation style

- Start item summaries with the item purpose, for example:

  ```rust
  /// Copy a local variable from a stack slot to the top of the stack.
  ```

- Use complete sentences for nontrivial fields and function behavior.
- Use Lua code fences for examples of Lua syntax.
- Use Rust code fences for Rust examples.
- Link types with Rustdoc intra-doc links when appropriate.
- Do not document every trivial getter or assignment as if it were a public API.
- Remove stale comments whenever behavior changes.

## Error handling

Use `crate::errors::Result<T>` for fallible library operations.

- `Decoder` errors describe malformed or unsupported Lua bytecode and chunk
  metadata.
- `Parser` errors describe failure to reconstruct an AST or violated bytecode
  state.
- I/O and formatting errors should retain their underlying error through
  `ErrorKind`.
- Make error messages actionable and include a value or offset when useful.
- Avoid a generic "invalid bytecode" message when the specific requirement and
  observed state can be reported.
- Preserve error sources when wrapping library or OS errors.
- A CLI entry point may format and present an error, but should not silently
  ignore it.

The shared `Error` type should remain the public user-facing boundary. Low-level
functions should generally not expose `std::io::Error`, `std::fmt::Error`, or
backend-specific errors directly.

## Binary decoding

The decoder is format-sensitive.

- Preserve chunk fields as explicitly typed values; do not assume host
  architecture sizes.
- Validate bounds before slicing or indexing.
- Confirm that `size_instr`, `size_int`, `size_t`, `size_op`, `size_b`, and
  number width represent supported and internally consistent layouts.
- Use checked arithmetic for offsets and lengths.
- Do not index bytecode, constants, strings, locals, or nested prototypes without
  proving that the index is in bounds.
- Use `Little` and `Big` endianness conversion explicitly in every primitive
  read. Do not accidentally rely on the host machine.
- Read strings only through the `size_t` representation described by the chunk
  header.
- For instruction decoding, separate extraction of opcode fields from matching
  each opcode's semantics.
- When a Lua opcode layout has sign or bias behavior, state it near the
  calculation.
- Test both valid and truncated input. Any read that may fail must propagate a
  `Result`.

Malformed input must become a meaningful error, not a panic or slice-overrun.

## Opcode implementation

Implement opcode support in the smallest complete path:

1. Add or refine the decoded `Op` representation.
2. Add parser handling for the VM stack effect.
3. Add AST representation only for syntax that can be maintained end-to-end.
4. Add Scribe formatting for the AST node.
5. Add decoder, parser, and formatting tests where the behavior is independently
   observable.

Do not add an AST or formatting case that has no bytecode semantics, and do not
decode an opcode without defining its stack effect.

For unsupported opcodes:

- Prefer an explicit unsupported-opcode error over `todo!()` in library code.
- If temporary work-in-progress support is intentional, mark it with `TODO` and
  keep it isolated behind an internal implementation branch.

## AST conventions

The AST is the boundary between bytecode reconstruction and Lua source output.

- Keep AST nodes structural and language-oriented, not tied to physical VM
  instructions.
- Store source-relevant properties in the AST rather than in parser-only
  side-channel state.
- Distinguish complete nodes from partial nodes explicitly.
- Prefer small enums and structs over maps or untyped "node" properties.
- Avoid reparsing emitted Lua source inside the Scribe.
- Add AST variants with exhaustiveness in mind: every `match` should handle the
  complete set deliberately.
- Box large or recursive enum values to keep enum sizes bounded.
- Do not let the AST depend on mutable parser state.

AST methods should be small, total where possible, and explain whether they
consume or borrow data.

## Parser conventions

The parser models stack and control-flow state.

- Treat `Ip` as the stable identity of an instruction and node.
- Keep stack entries as instruction identities; use the node buffer to retrieve
  expressions.
- Check stack underflow before popping or indexing.
- Check block boundaries before wrapping nodes into a block.
- Define inclusive/exclusive start and end semantics explicitly.
- Use `take` when moving an AST node out of the node buffer; do not clone syntax
  nodes unless a real analysis phase requires it.
- Validate partial-node state before converting it to a complete statement.
- Keep local-variable promotion rules in the parser and document how an existing
  expression becomes a declaration.
- Do not hide VM stack effects in helper names. Document how each opcode changes
  stack depth or ownership.

Because parser state is stateful, test state transitions and not just final text.

## Scribe conventions

The Scribe emits Lua source from the AST.

- Keep formatting methods separate by AST layer: block, node, statement,
  expression, and condition.
- Keep indentation state well-balanced even when formatting fails.
- Prefer an RAII-style or guaranteed restore pattern if indentation logic
  becomes more complex.
- Emit exactly one newline policy consistently. Lua source may be formatted
  differently, but each block and statement format should be predictable.
- Keep condition and binary operator rendering in dedicated methods.
- Never silently format a partial or unknown AST node; return or panic based on
  the documented invariant.
- String formatting must produce valid Lua string syntax and handle escaping.
- Parenthesization should preserve AST expression precedence.

The Scribe should not mutate or infer AST semantics. It should consume a valid
AST and render it.

## Tests

This repository has no established test suite yet. Add tests as code matures,
using the standard Rust test framework.

Organize tests close to the behavior they verify:

- Unit tests for AST helpers and Namer behavior.
- Decoder tests for headers, primitive reads, instruction decoding, nested
  prototypes, and malformed/truncated chunks.
- Parser tests for stack operations, block boundaries, locals, calls, conditions,
  and partial-node conversion.
- Scribe tests for source formatting and escaping.
- An end-to-end test should decode a fixture, parse it, format it, and assert
  stable output.

For bytecode behavior, fixtures or byte arrays are useful, but tests must include
comments explaining the instruction sequence and Lua-level source when possible.
Do not add large opaque fixture blobs without provenance or a decoding description.

Do not add tests that merely restate implementation constants. Test observable
behavior, invariants, and edge cases.

## Validation

Run the smallest relevant checks while developing, then broaden when needed:

```powershell
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo check
```

Run `cargo fmt --all` to apply formatting before validation. A focused test can
use `cargo test <test_name>`.

If a command is unavailable or the baseline does not compile, report the exact
failure instead of masking it. Do not change unrelated code to make a broken
baseline green.

To check that decompiled source compiles back to the original bytecode, build
the reference compiler and run the ignored round-trip tests:

```powershell
cargo build -p luac40 --release
cargo test -- --ignored round_trip
```

`round_trip_fixtures` and `round_trip_lua_test_suite`, which checks the scripts
in `vendor/lua40/test`, need only the compiler. `round_trip_corpus` also needs
the local `data/aquanox` scripts. Set `LUAC40` to use a compiler from another
path. For a single file, compare listings by hand:

```powershell
target/release/luac40 -s -o recompiled.out decompiled.lua
cargo run --bin luad -- --disassemble recompiled.out
```

On Windows this uses the MSVC build tools that the Rust MSVC toolchain already
requires; elsewhere it uses the system C compiler.

For CLI validation:

```powershell
cargo run --bin luad -- <path-to-lua-40-chunk>
cargo run --bin luad -- --batch data/aquanox
```

## Review checklist

Before completing a change, verify:

- The change is in the correct pipeline stage.
- Public types and module boundaries remain coherent.
- Integer conversions and offsets cannot overflow or underflow.
- Every slice and constant-table index is bounds-checked or protected by a
  proven invariant.
- Every `Result` is propagated or deliberately handled.
- Unsupported behavior is explicit rather than silently misdecoded.
- Tests cover the changed behavior and a meaningful edge case.
- New public items are documented.
- Complex binary or VM behavior has an explanatory comment.
- Debug output and temporary instrumentation are removed unless intentional.
- `cargo fmt --all -- --check` passes.
- The relevant tests pass.
- No unrelated files or generated `target/` output are included.
