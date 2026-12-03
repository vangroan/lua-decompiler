"""Unit tests for the Lua 4.0 corpus baseline scanner."""

from __future__ import annotations

import struct
import unittest

from corpus_baseline import ChunkError, ChunkScanner


def encode_string(value: bytes) -> bytes:
    """Encode a Lua 4.0 string using a four-byte little-endian size_t."""
    if not value:
        return struct.pack("<I", 0)
    return struct.pack("<I", len(value) + 1) + value + b"\0"


def encode_function(
    instructions: list[int], nested: tuple[bytes, ...] = ()
) -> bytes:
    """Encode a minimal prototype with optional nested prototypes."""
    function = bytearray()
    function += encode_string(b"fixture")
    function += struct.pack("<IIBI", 0, 0, 0, 2)
    function += struct.pack("<I", 0)  # locals
    function += struct.pack("<I", 0)  # line information
    function += struct.pack("<I", 0)  # string constants
    function += struct.pack("<I", 0)  # number constants
    function += struct.pack("<I", len(nested))
    for child in nested:
        function += child
    function += struct.pack("<I", len(instructions))
    for instruction in instructions:
        function += struct.pack("<I", instruction)
    return bytes(function)


def encode_chunk(main: bytes) -> bytes:
    """Encode a little-endian Lua 4.0 chunk using the Aquanox header widths."""
    header = (
        b"\x1bLua\x40"
        + bytes((1, 4, 4, 4, 32, 6, 9, 8))
        + struct.pack("<d", 3.14159265358979323846e8)
    )
    return header + main


class ChunkScannerTests(unittest.TestCase):
    """Exercise valid scans and malformed input reporting."""

    def test_scans_main_and_nested_prototype_opcodes(self) -> None:
        """Count opcodes recursively without reporting implemented instructions as gaps."""
        child = encode_function([4, 0])
        main = encode_function([6, 0], nested=(child,))

        report = ChunkScanner(encode_chunk(main)).scan()

        self.assertEqual(report.instruction_count, 4)
        self.assertEqual(report.opcodes[0], 2)
        self.assertEqual(report.opcodes[4], 1)
        self.assertEqual(report.opcodes[6], 1)
        self.assertIsNone(report.first_decoder_gap)

    def test_all_lua_40_opcodes_are_implemented(self) -> None:
        """Recognize every defined Lua 4.0 opcode as decoder-covered."""
        instructions = list(range(1, 49)) + [0]
        report = ChunkScanner(
            encode_chunk(encode_function(instructions))
        ).scan()

        self.assertEqual(report.instruction_count, 49)
        self.assertIsNone(report.first_decoder_gap)

    def test_rejects_truncated_header(self) -> None:
        """Report a chunk-format error instead of indexing past the input."""
        with self.assertRaisesRegex(ChunkError, "truncated"):
            ChunkScanner(b"\x1bLua").scan()

    def test_rejects_unknown_opcode(self) -> None:
        """Reject opcode values outside the Lua 4.0 opcode range."""
        invalid_opcode = 63
        chunk = encode_chunk(encode_function([invalid_opcode]))

        with self.assertRaisesRegex(ChunkError, "unknown opcode 0x3f"):
            ChunkScanner(chunk).scan()

    def test_rejects_code_without_terminal_end(self) -> None:
        """Require the final instruction in each prototype to be OP_END."""
        chunk = encode_chunk(encode_function([6]))

        with self.assertRaisesRegex(ChunkError, "does not end with OP_END"):
            ChunkScanner(chunk).scan()


if __name__ == "__main__":
    unittest.main()
