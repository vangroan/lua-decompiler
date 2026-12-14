# Lua 4.0 Decompiler

Decompiler for Lua 4.0

## Usage

- `luad <chunk.sco>` decompiles a chunk.
- `luad --disassemble <chunk.sco>` prints its decoded instructions.
- `luad --batch <path>...` checks that chunks decompile. It accepts files and
  directories, which it searches for compiled Lua chunks of any file name. It
  prints one line for each chunk, with the error if there is one, and then the
  totals. It fails if any chunk does, or if it finds none.

# Licence

This is free and unencumbered software released into the public domain.
