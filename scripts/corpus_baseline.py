"""Scan Aquanox Lua 4.0 chunks and report current decompiler coverage."""

from __future__ import annotations

import argparse
import csv
import math
import re
import struct
import subprocess
import sys
import tempfile
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import BinaryIO, Literal

OPCODES = (
    "End",
    "Return",
    "Call",
    "TailCall",
    "PushNil",
    "Pop",
    "PushInt",
    "PushString",
    "PushNum",
    "PushNegNum",
    "PushValue",
    "GetLocal",
    "GetGlobal",
    "GetTable",
    "GetDotted",
    "GetIndexed",
    "PushSelf",
    "CreateTable",
    "SetLocal",
    "SetGlobal",
    "SetTable",
    "SetList",
    "SetMap",
    "Add",
    "AddI",
    "Sub",
    "Mult",
    "Div",
    "Pow",
    "Concat",
    "Minus",
    "Not",
    "JumpNe",
    "JumpEq",
    "JumpLt",
    "JumpLe",
    "JumpGt",
    "JumpGe",
    "JumpTrue",
    "JumpFalse",
    "JumpOnTrue",
    "JumpOnFalse",
    "Jump",
    "PushNilJump",
    "ForPrep",
    "ForLoop",
    "LForPrep",
    "LForLoop",
    "Closure",
)

# Opcodes with a concrete Op representation in src/lua40.rs.
DECODER_IMPLEMENTED = frozenset({0, 1, 2, 5, 6, 7, 11, 12, 18, 23, 35})
TEST_NUMBER = 3.14159265358979323846e8
MAX_PROTO_DEPTH = 256
CLI_TAIL_BYTES = 256 * 1024


class ChunkError(ValueError):
    """Describe a malformed or unsupported Lua 4.0 chunk."""


@dataclass(frozen=True)
class Header:
    """Store the widths and byte order needed to read a Lua 4.0 chunk."""

    byteorder: Literal["little", "big"]
    size_int: int
    size_t: int
    size_instr: int
    size_instr_arg: int
    size_op: int
    size_b: int
    size_number: int


@dataclass(frozen=True)
class OpcodeLocation:
    """Identify an opcode inside a prototype."""

    prototype: str
    instruction: int
    opcode: int

    def describe(self) -> str:
        """Return a stable human-readable instruction location."""
        return (
            f"{self.prototype}@ip{self.instruction}: OP_{OPCODES[self.opcode].upper()}"
        )


@dataclass
class ScanReport:
    """Summarize opcode coverage found in one chunk."""

    opcodes: Counter[int] = field(default_factory=Counter)
    instruction_count: int = 0
    first_decoder_gap: OpcodeLocation | None = None


class ChunkScanner:
    """Read Lua 4.0 chunk structure and inspect all prototype instructions."""

    def __init__(self, data: bytes) -> None:
        """Create a scanner over one complete chunk."""
        self.data = memoryview(data)
        self.offset = 0
        self.header: Header | None = None
        self.report = ScanReport()

    @property
    def remaining(self) -> int:
        """Return the number of unread bytes."""
        return len(self.data) - self.offset

    def read_exact(self, size: int, label: str) -> bytes:
        """Read exactly `size` bytes or raise a contextual chunk error."""
        if size < 0 or size > self.remaining:
            raise ChunkError(
                f"truncated {label} at byte {self.offset}: "
                f"need {size} bytes, have {self.remaining}"
            )
        start = self.offset
        self.offset += size
        return self.data[start : self.offset].tobytes()

    def read_integer(self, size: int, label: str, *, signed: bool) -> int:
        """Read an integer using the chunk byte order."""
        header = self.require_header()
        return int.from_bytes(
            self.read_exact(size, label),
            byteorder=header.byteorder,
            signed=signed,
        )

    def require_header(self) -> Header:
        """Return the decoded header or reject reads made too early."""
        if self.header is None:
            raise ChunkError("chunk header has not been read")
        return self.header

    def read_count(self, label: str, minimum_item_size: int = 1) -> int:
        """Read a nonnegative count and reject counts impossible for the input."""
        header = self.require_header()
        count = self.read_integer(header.size_int, f"{label} count", signed=True)
        if count < 0:
            raise ChunkError(f"negative {label} count: {count}")
        if minimum_item_size < 1 or count > self.remaining // minimum_item_size:
            raise ChunkError(
                f"{label} count {count} exceeds remaining chunk data "
                f"at byte {self.offset}"
            )
        return count

    def read_string(self, label: str) -> None:
        """Consume a Lua size_t-prefixed, NUL-terminated string."""
        header = self.require_header()
        length = self.read_integer(header.size_t, f"{label} length", signed=False)
        if length == 0:
            return
        value = self.read_exact(length, label)
        if value[-1] != 0:
            raise ChunkError(f"{label} is not NUL-terminated at byte {self.offset}")

    def scan(self) -> ScanReport:
        """Validate one chunk and collect opcodes from its full prototype tree."""
        self.read_header()
        self.scan_function("main", 0)
        if self.remaining:
            raise ChunkError(f"{self.remaining} unexpected trailing bytes")
        return self.report

    def read_header(self) -> None:
        """Read and validate the Lua 4.0 header and number-format sentinel."""
        if self.read_exact(1, "chunk marker") != b"\x1b":
            raise ChunkError("invalid chunk marker; expected ESC")
        if self.read_exact(3, "signature") != b"Lua":
            raise ChunkError("invalid chunk signature; expected 'Lua'")
        if self.read_exact(1, "version") != b"\x40":
            raise ChunkError("unsupported Lua version; expected 4.0 (0x40)")

        endian_mark = self.read_exact(1, "endianness marker")[0]
        if endian_mark not in (0, 1):
            raise ChunkError(f"invalid endianness marker: {endian_mark}")
        byteorder = "little" if endian_mark == 1 else "big"
        size_int, size_t, size_instr, arg_bits, size_op, size_b, size_number = (
            self.read_exact(7, "header widths")
        )
        if size_int not in (1, 2, 4, 8):
            raise ChunkError(f"unsupported int width: {size_int}")
        if size_t not in (1, 2, 4, 8):
            raise ChunkError(f"unsupported size_t width: {size_t}")
        if size_instr not in (2, 4, 8):
            raise ChunkError(f"unsupported instruction width: {size_instr}")
        if size_number not in (4, 8):
            raise ChunkError(f"unsupported number width: {size_number}")
        if arg_bits > size_instr * 8:
            raise ChunkError(
                f"instruction arguments use {arg_bits} bits, "
                f"but instructions are only {size_instr * 8} bits"
            )
        if size_op == 0 or size_op + size_b >= arg_bits:
            raise ChunkError("inconsistent opcode and instruction argument widths")
        self.header = Header(
            byteorder=byteorder,
            size_int=size_int,
            size_t=size_t,
            size_instr=size_instr,
            size_instr_arg=arg_bits,
            size_op=size_op,
            size_b=size_b,
            size_number=size_number,
        )

        sentinel = self.read_exact(size_number, "number-format sentinel")
        number_formats = {
            (4, "little"): "<f",
            (4, "big"): ">f",
            (8, "little"): "<d",
            (8, "big"): ">d",
        }
        number_format = number_formats[(size_number, byteorder)]
        actual = struct.unpack(number_format, sentinel)[0]
        if not math.isclose(actual, TEST_NUMBER, rel_tol=1e-7, abs_tol=0.1):
            raise ChunkError(f"unexpected number-format sentinel: {actual!r}")

    def scan_function(self, path: str, depth: int) -> None:
        """Consume one prototype and recursively inspect nested prototypes."""
        if depth > MAX_PROTO_DEPTH:
            raise ChunkError(f"prototype nesting exceeds {MAX_PROTO_DEPTH}: {path}")
        header = self.require_header()
        self.read_string(f"{path} source")
        self.read_integer(header.size_int, f"{path} line-defined", signed=True)
        self.read_integer(header.size_int, f"{path} parameter count", signed=True)
        vararg = self.read_exact(1, f"{path} vararg flag")[0]
        if vararg not in (0, 1):
            raise ChunkError(f"invalid vararg flag in {path}: {vararg}")
        self.read_integer(header.size_int, f"{path} maximum stack", signed=True)

        local_count = self.read_count(
            f"{path} locals", header.size_t + 2 * header.size_int
        )
        for index in range(local_count):
            self.read_string(f"{path} local {index} name")
            self.read_integer(
                header.size_int, f"{path} local {index} start", signed=True
            )
            self.read_integer(header.size_int, f"{path} local {index} end", signed=True)

        line_count = self.read_count(f"{path} line entries", header.size_int)
        self.read_exact(line_count * header.size_int, f"{path} line entries")

        string_count = self.read_count(f"{path} string constants", header.size_t)
        for index in range(string_count):
            self.read_string(f"{path} string constant {index}")

        number_count = self.read_count(f"{path} number constants", header.size_number)
        self.read_exact(number_count * header.size_number, f"{path} number constants")

        prototype_count = self.read_count(f"{path} nested prototypes")
        for index in range(prototype_count):
            self.scan_function(f"{path}.kproto[{index}]", depth + 1)

        instruction_count = self.read_count(f"{path} instructions", header.size_instr)
        if instruction_count == 0:
            raise ChunkError(f"{path} has no instructions")
        instruction_bytes = self.read_exact(
            instruction_count * header.size_instr, f"{path} instructions"
        )
        opcode_mask = (1 << header.size_op) - 1
        for index in range(instruction_count):
            start = index * header.size_instr
            instruction = int.from_bytes(
                instruction_bytes[start : start + header.size_instr],
                byteorder=header.byteorder,
                signed=False,
            )
            opcode = instruction & opcode_mask
            if opcode >= len(OPCODES):
                raise ChunkError(f"unknown opcode 0x{opcode:x} at {path}@ip{index}")
            self.report.opcodes[opcode] += 1
            self.report.instruction_count += 1
            if (
                opcode not in DECODER_IMPLEMENTED
                and self.report.first_decoder_gap is None
            ):
                self.report.first_decoder_gap = OpcodeLocation(path, index, opcode)

        final_opcode = (
            int.from_bytes(
                instruction_bytes[-header.size_instr :],
                byteorder=header.byteorder,
                signed=False,
            )
            & opcode_mask
        )
        if final_opcode != 0:
            raise ChunkError(
                f"{path} does not end with OP_END "
                f"(found OP_{OPCODES[final_opcode].upper()})"
            )


@dataclass
class FileResult:
    """Store one file's scan and decompilation outcome."""

    relative_path: str
    size: int
    report: ScanReport | None
    decode_status: str
    decompile_status: str
    first_failure: str


def last_logged_instruction(output: BinaryIO) -> str:
    """Read the CLI output tail and return its last parser instruction, if any."""
    output.flush()
    size = output.tell()
    output.seek(max(0, size - CLI_TAIL_BYTES))
    tail = output.read().decode("utf-8", errors="replace")
    matches = re.findall(r"^\[(\d+)\] op: (.+)$", tail, flags=re.MULTILINE)
    if not matches:
        return ""
    one_based_index, opcode = matches[-1]
    return f"ip{int(one_based_index) - 1}: {opcode}"


def classify_cli_failure(stderr: bytes, instruction: str) -> tuple[str, str, str]:
    """Classify a nonzero CLI exit and attach the best available location."""
    message = stderr.decode("utf-8", errors="replace")
    if "decoder error:" in message or "failed to decode" in message:
        decode_status, decompile_status = "decoder_error", "blocked_by_decoder"
    elif "parser error:" in message or "failed to parse" in message:
        decode_status, decompile_status = "ok", "parser_error"
    elif "scribe failed" in message:
        decode_status, decompile_status = "ok", "scribe_error"
    else:
        decode_status, decompile_status = "unknown_error", "failed"

    detail = next(
        (line.strip() for line in reversed(message.splitlines()) if line.strip()),
        "CLI exited unsuccessfully",
    )
    location = f"{instruction}: " if instruction else ""
    return decode_status, decompile_status, f"{location}{detail}"


def run_cli(binary: Path, chunk: Path) -> tuple[str, str, str]:
    """Run the decompiler while keeping its verbose debug output off the console."""
    with tempfile.TemporaryFile() as output:
        result = subprocess.run(
            [str(binary), str(chunk)],
            stdout=output,
            stderr=subprocess.PIPE,
            check=False,
        )
        if result.returncode == 0:
            return "ok", "ok", ""
        instruction = last_logged_instruction(output)
        return classify_cli_failure(result.stderr, instruction)


def build_cli(project_root: Path) -> Path:
    """Build the existing CLI once and return its executable path."""
    result = subprocess.run(
        ["cargo", "build", "--quiet", "--bin", "luad"],
        cwd=project_root,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(f"cargo build failed with exit code {result.returncode}")
    windows_executable = project_root / "target" / "debug" / "luad.exe"
    executable = project_root / "target" / "debug" / "luad"
    if windows_executable.is_file():
        return windows_executable
    if executable.is_file():
        return executable
    raise RuntimeError("cargo build succeeded but the luad executable was not found")


def inspect_files(root: Path, verify_cli: bool = False) -> list[FileResult]:
    """Scan all chunks and optionally verify status with the actual CLI."""
    project_root = Path(__file__).resolve().parents[1]
    files = sorted(root.rglob("*.sco"))
    results: list[FileResult] = []
    pending_cli: list[tuple[FileResult, Path]] = []
    opcode_gaps_found = False

    for path in files:
        relative_path = path.relative_to(root).as_posix()
        try:
            size = path.stat().st_size
            report = ChunkScanner(path.read_bytes()).scan()
        except OSError as error:
            results.append(
                FileResult(
                    relative_path,
                    0,
                    None,
                    "io_error",
                    "not_run",
                    str(error),
                )
            )
            continue
        except ChunkError as error:
            results.append(
                FileResult(
                    relative_path,
                    size,
                    None,
                    "malformed_chunk",
                    "not_run",
                    str(error),
                )
            )
            continue

        result = FileResult(relative_path, size, report, "ok", "not_run", "")
        if report.first_decoder_gap is not None:
            opcode_gaps_found = True
            result.decode_status = "decoder_gap"
            result.decompile_status = "blocked_by_decoder"
            result.first_failure = report.first_decoder_gap.describe()
            if verify_cli:
                pending_cli.append((result, path))
        else:
            pending_cli.append((result, path))
        results.append(result)

    if pending_cli:
        binary = build_cli(project_root)
        for result, path in pending_cli:
            (
                result.decode_status,
                result.decompile_status,
                result.first_failure,
            ) = run_cli(binary, path)

    if opcode_gaps_found and not verify_cli:
        print(
            "Note: decoder-gap files are classified from the checked-in opcode "
            "implementation. Use --verify-cli to run them through the CLI.",
            file=sys.stderr,
        )
    return results


def print_report(results: list[FileResult]) -> None:
    """Print per-file TSV results and corpus-wide opcode frequencies."""
    writer = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    writer.writerow(
        (
            "file",
            "bytes",
            "instructions",
            "decode_status",
            "decompile_status",
            "first_failure",
        )
    )
    total_opcodes: Counter[int] = Counter()
    total_bytes = 0
    for result in results:
        total_bytes += result.size
        if result.report is not None:
            total_opcodes.update(result.report.opcodes)
        instruction_count = (
            result.report.instruction_count if result.report is not None else ""
        )
        writer.writerow(
            (
                result.relative_path,
                result.size,
                instruction_count,
                result.decode_status,
                result.decompile_status,
                result.first_failure,
            )
        )

    print(
        f"\nfiles={len(results)} bytes={total_bytes} "
        f"instructions={sum(total_opcodes.values())}"
    )
    print("decode_status:")
    for status, count in sorted(Counter(r.decode_status for r in results).items()):
        print(f"  {status}: {count}")
    print("decompile_status:")
    for status, count in sorted(Counter(r.decompile_status for r in results).items()):
        print(f"  {status}: {count}")
    print("opcode frequencies (the set of used opcodes is the listed set):")
    for opcode, count in sorted(total_opcodes.items()):
        print(f"  {opcode:02d} OP_{OPCODES[opcode].upper():<12} {count}")


def parse_args() -> argparse.Namespace:
    """Parse command-line options for corpus selection."""
    project_root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(
        description="Report Lua 4.0 opcode coverage and decompiler failures."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=project_root / "data" / "aquanox",
        help="directory to scan recursively (default: data/aquanox)",
    )
    parser.add_argument(
        "--verify-cli",
        action="store_true",
        help="run the CLI on every structurally valid chunk, including known decoder gaps",
    )
    return parser.parse_args()


def main() -> int:
    """Run the corpus scan and return a process status."""
    if sys.version_info < (3, 12):
        print("corpus_baseline.py requires Python 3.12 or newer", file=sys.stderr)
        return 2
    args = parse_args()
    if not args.root.is_dir():
        print(f"corpus directory does not exist: {args.root}", file=sys.stderr)
        return 2
    try:
        results = inspect_files(args.root, verify_cli=args.verify_cli)
    except RuntimeError as error:
        print(error, file=sys.stderr)
        return 2
    print_report(results)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
