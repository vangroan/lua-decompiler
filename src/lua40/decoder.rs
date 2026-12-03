//! Lua 4.0 chunk decoder and bytecode IR.
//!
//! # Opcodes
//!
//! ```text
//!       26     6
//!  __________ ____
//! |    U     | Op |
//! |    S   |s| Op |
//! |  A  | B  | Op |
//! ```

#![allow(dead_code)]
use std::fmt::{self, Formatter};
use std::io::{Cursor, Read};

use crate::errors::{Error, Result};
use crate::reader::{Endian, NumberType};

const LUA_VERSION: u8 = 0x40;
const ID_CHUNK: u8 = 27;
const SIGNATURE: &str = "Lua";
const TEST_NUMBER: f64 = 3.14159265358979323846E8;

const U16_BYTES: usize = 2;
const U32_BYTES: usize = 4;
const U64_BYTES: usize = 8;
const MAX_PROTO_DEPTH: usize = 256;

/// As per `lopcode.h`
#[derive(Debug, Clone, Copy)]
pub enum Opcode {
    End = 0,
    Return,

    Call,
    TailCall,

    PushNil,
    Pop,

    PushInt,
    PushString,
    PushNum,
    PushNegNum,

    PushValue,

    GetLocal,
    GetGlobal,

    GetTable,
    GetDotted,
    GetIndexed,
    PushSelf,

    CreateTable,

    SetLocal,
    SetGlobal,
    SetTable,

    SetList,
    SetMap,

    Add = 23,
    AddI,
    Sub,
    Mult,
    Div,
    Pow,
    Concat,
    Minus,
    Not,

    JumpNe,
    JumpEq,
    JumpLt,
    JumpLe,
    JumpGt,
    JumpGe,

    JumpTrue,
    JumpFalse,
    JumpOnTrue,
    JumpOnFalse,
    Jump,

    PushNilJump,

    ForPrep,
    ForLoop,

    LForPrep,
    LForLoop,

    Closure = 48,
}

#[derive(Debug, Clone)]
pub(super) enum Op {
    End,
    /// Return from the current activation frame.
    ///
    /// Argument `U` is the numbeber of result values left on the stack.
    Return {
        results: u32,
    },

    /// Call Lua or C function.
    ///
    /// Argument `A` is the stack offset relative to the callee's stack base.
    ///
    /// Argument `B` is the number of result values left on the stack. When it's 255 (unsigned)
    /// in bytecode it means the function has multiple returns.
    Call {
        stack_offset: u32,
        results: u32,
    },

    Pop {
        n: u32,
    },

    /// Push an integer constant onto the stack.
    ///
    /// Argument `S` is the inlined signed integer value.
    PushInt {
        value: i32,
    },

    /// Push a string constant onto the stack.
    ///
    /// Argument `U` is the index of the string in the function's string constant table.
    PushString {
        string_id: u32,
    },

    /// Copy the local variable from stack index `U` to the top of the stack.
    GetLocal {
        stack_offset: u32,
    },
    /// Copy a global variable to the top of the stack.
    ///
    /// Argument `U` is the index of the string constant that acts as the key.
    GetGlobal {
        string_id: u32,
    },

    SetLocal {
        stack_offset: u32,
    },

    Add,

    JumpLe {
        ip: i32,
    },
}

/// Chunk header.
///
/// Describes the Lua instance and architecture that created the chunk,
/// which is important for interpreting the chunk contents.
#[derive(Debug, Clone, Copy)]
struct Header {
    version: u8,
    endianess: Endian,
    size_int: u8,
    size_t: u8,
    size_instr: u8,
    size_instr_arg: u8,
    size_op: u8,
    size_b: u8,
    number_type: NumberType,
}

/// Function prototype.
#[derive(Debug)]
pub struct Proto {
    pub(super) code: Box<[u8]>,
    pub(super) ops: Box<[Op]>,
    source: String,
    line_defined: i32,
    num_params: u32,
    is_vararg: bool,
    max_stack: u32,
    locals: Box<[Local]>,
    pub(super) constants: Constants,
    lines: Box<[i32]>,
}

/// Debug information for local variable.
#[derive(Debug)]
struct Local {
    varname: String,
    /// Point where variable is live.
    startpc: u32,
    /// Point where variable is dead.
    endpc: u32,
}

#[derive(Debug)]
pub(super) struct Constants {
    pub(super) strings: Box<[String]>,
    numbers: Box<[f64]>,
    protos: Box<[Proto]>,
}

/// Lua 4.0 bytecode chunk decoder.
pub struct Decoder<'a> {
    code: &'a [u8],
    cursor: Cursor<&'a [u8]>,
    header: Header,
}

// ============================================================================

/// Creates a mask with `n` 1 bits at position `p`.
macro_rules! mask1 {
    ($n:expr, $p:expr) => {
        (!(!0 << $n) << $p)
    };
}

// ============================================================================

impl TryFrom<u64> for Opcode {
    type Error = Error;

    fn try_from(value: u64) -> Result<Self> {
        use Opcode::*;

        Ok(match value {
            0 => End,
            1 => Return,
            2 => Call,
            3 => TailCall,
            4 => PushNil,
            5 => Pop,
            6 => PushInt,
            7 => PushString,
            8 => PushNum,
            9 => PushNegNum,
            10 => PushValue,
            11 => GetLocal,
            12 => GetGlobal,
            13 => GetTable,
            14 => GetDotted,
            15 => GetIndexed,
            16 => PushSelf,
            17 => CreateTable,
            18 => SetLocal,
            19 => SetGlobal,
            20 => SetTable,
            21 => SetList,
            22 => SetMap,
            23 => Add,
            24 => AddI,
            25 => Sub,
            26 => Mult,
            27 => Div,
            28 => Pow,
            29 => Concat,
            30 => Minus,
            31 => Not,
            32 => JumpNe,
            33 => JumpEq,
            34 => JumpLt,
            35 => JumpLe,
            36 => JumpGt,
            37 => JumpGe,
            38 => JumpTrue,
            39 => JumpFalse,
            40 => JumpOnTrue,
            41 => JumpOnFalse,
            42 => Jump,
            43 => PushNilJump,
            44 => ForPrep,
            45 => ForLoop,
            46 => LForPrep,
            47 => LForLoop,
            48 => Closure,
            _ => return Error::new_decoder(format!("unknown opcode: 0x{value:02x}")).into(),
        })
    }
}

impl Header {
    /// Validate widths that the current decoder and IR can represent.
    fn validate(&self) -> Result<()> {
        if !matches!(self.size_int, 1 | 2 | 4 | 8) {
            return Error::new_decoder(format!("unsupported int size: {}", self.size_int)).into();
        }
        if !matches!(self.size_t, 1 | 2 | 4 | 8) {
            return Error::new_decoder(format!("unsupported size_t: {}", self.size_t)).into();
        }
        if !matches!(self.size_instr, 2 | 4 | 8) {
            return Error::new_decoder(format!(
                "unsupported instruction size: {} bytes",
                self.size_instr
            ))
            .into();
        }
        if u16::from(self.size_instr_arg) != u16::from(self.size_instr) * 8 {
            return Error::new_decoder(format!(
                "instruction argument width {} does not match instruction size {}",
                self.size_instr_arg,
                u16::from(self.size_instr) * 8
            ))
            .into();
        }
        if self.size_instr_arg > 32 {
            return Error::new_decoder(format!(
                "unsupported instruction argument width: {} bits",
                self.size_instr_arg
            ))
            .into();
        }
        if self.size_op < 6 || self.size_op >= self.size_instr_arg {
            return Error::new_decoder(format!("invalid opcode width: {} bits", self.size_op))
                .into();
        }
        if self.size_b == 0
            || u16::from(self.size_op) + u16::from(self.size_b) >= u16::from(self.size_instr_arg)
        {
            return Error::new_decoder(format!(
                "invalid instruction B width: {} bits",
                self.size_b
            ))
            .into();
        }

        Ok(())
    }

    /// Size of instruction argument `U` (unsigned int).
    fn size_u(&self) -> u32 {
        self.size_instr_arg as u32 - self.size_op as u32
    }

    /// Max value of instruction argument `U` (unsigned int).
    fn max_arg_u(&self) -> u32 {
        (1 << self.size_u()) - 1
    }

    /// Max value of instruction argument `S` (signed int).
    fn max_arg_s(&self) -> i32 {
        // 1 bit taken up by sign.
        self.max_arg_u() as i32 >> 1
    }

    /// Position of instruction argument `A`.
    fn pos_arg_a(&self) -> u32 {
        self.size_op as u32 + self.size_b as u32
    }

    /// Position of instruction argument `B`.
    fn pos_arg_b(&self) -> u32 {
        self.size_op as u32
    }

    /// Size of instruction argument `A`,
    fn size_a(&self) -> u32 {
        self.size_instr_arg as u32 - (self.size_op as u32 + self.size_b as u32)
    }

    /// Max value of instruction argument `A`,
    fn max_arg_a(&self) -> u32 {
        (1 << self.size_a()) - 1
    }

    /// Max value of instruction argument `B`,
    fn max_arg_b(&self) -> u64 {
        (1 << self.size_b) - 1
    }
}

impl Default for Header {
    fn default() -> Self {
        Self {
            version: LUA_VERSION,
            endianess: Endian::Little,
            size_int: 0,
            size_t: 0,
            size_instr: 0,
            size_instr_arg: 0,
            size_op: 0,
            size_b: 0,
            number_type: NumberType::F64,
        }
    }
}

impl fmt::Display for Header {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let Self {
            version,
            endianess,
            size_int,
            size_t,
            size_instr,
            size_instr_arg,
            size_op,
            size_b,
            number_type,
        } = self;
        write!(f, "version: {version:02x}, endianess: {endianess:?}; int: {size_int}B; size_t: {size_t}B; instruction: {size_instr}B; args: {size_instr_arg}bits; opcode: {size_op}bits; B: {size_b}bits; Number: {number_type:?}")
    }
}

impl<'a> Decoder<'a> {
    pub fn new(code: &'a [u8]) -> Self {
        Self {
            code,
            cursor: Cursor::new(code),
            header: Header::default(),
        }
    }

    pub fn decode(&mut self) -> Result<Proto> {
        self.read_bytemark()?;
        self.read_signature()?;
        self.header = self.read_header()?;

        self.check_number_format(self.header.number_type)?;

        let proto = self.read_function("main", 0)?;
        if self.cursor.position() != self.code.len() as u64 {
            return Error::new_decoder(format!(
                "{} trailing bytes after the main prototype",
                self.code.len() as u64 - self.cursor.position()
            ))
            .into();
        }

        Ok(proto)
    }
}

impl<'a> Decoder<'a> {
    fn read_bytemark(&mut self) -> Result<()> {
        let bytemark = self.read_u8("chunk marker")?;
        if bytemark == ID_CHUNK {
            Ok(())
        } else {
            Error::new_decoder(format!(
                "chunk bytemark must be 'Esc'(27), found: {bytemark}"
            ))
            .into()
        }
    }

    fn read_signature(&mut self) -> Result<()> {
        let signature = self.read_bytes(SIGNATURE.len(), "signature")?;
        if signature == SIGNATURE.as_bytes() {
            Ok(())
        } else {
            Error::new_decoder("bad signature").into()
        }
    }

    fn read_header(&mut self) -> Result<Header> {
        let header = Header {
            version: self.read_version()?,
            endianess: self.read_endianess()?,
            size_int: self.read_u8("int size")?,
            size_t: self.read_u8("size_t size")?,
            size_instr: self.read_u8("instruction size")?,
            size_instr_arg: self.read_u8("instruction argument width")?,
            size_op: self.read_u8("opcode width")?,
            size_b: self.read_u8("B argument width")?,
            number_type: {
                let size_number = self.read_u8("number size")?;
                match size_number {
                    4 => NumberType::F32,
                    8 => NumberType::F64,
                    _ => {
                        return Error::new_decoder(format!("unknown number size: {size_number}"))
                            .into()
                    }
                }
            },
        };
        header.validate()?;
        Ok(header)
    }

    /// Returns version.
    fn read_version(&mut self) -> Result<u8> {
        let version = self.read_u8("version")?;
        if version == LUA_VERSION {
            Ok(version)
        } else {
            Error::new_decoder(format!(
                "expected Lua version 4.0(0x40), found: {version:02x}"
            ))
            .into()
        }
    }

    fn read_endianess(&mut self) -> Result<Endian> {
        // Endianess is determined in C by casting a 32-bit
        // integer to a 8-bit character.
        //
        //  int x = 1;
        //  char endian = *(char *)&x;
        let mark = self.read_u8("endianness marker")?;
        match mark {
            0 => Ok(Endian::Big),
            1 => Ok(Endian::Little),
            _ => Error::new_decoder(format!("invalid endianness marker: {mark}")).into(),
        }
    }

    fn check_number_format(&mut self, number: NumberType) -> Result<()> {
        match number {
            NumberType::F32 => {
                let number = self.read_f32("number-format sentinel")?;
                if number == TEST_NUMBER as f32 {
                    Ok(())
                } else {
                    Error::new_decoder(format!("unknown f32 number format: {number}")).into()
                }
            }
            NumberType::F64 => {
                let number = self.read_f64("number-format sentinel")?;
                if number == TEST_NUMBER {
                    Ok(())
                } else {
                    Error::new_decoder(format!("unknown f64 number format: {number}")).into()
                }
            }
        }
    }

    fn read_function(&mut self, path: &str, depth: usize) -> Result<Proto> {
        if depth > MAX_PROTO_DEPTH {
            return Error::new_decoder(format!(
                "{path} prototype nesting exceeds {MAX_PROTO_DEPTH}"
            ))
            .into();
        }
        let source = self.read_string(&format!("{path} source"))?;
        let line_defined = self.read_i32(&format!("{path} line-defined"))?;
        let num_params = self.read_nonnegative_u32(&format!("{path} parameter count"))?;
        let is_vararg = match self.read_u8(&format!("{path} vararg flag"))? {
            0 => false,
            1 => true,
            flag => {
                return Error::new_decoder(format!("{path} has invalid vararg flag: {flag}")).into()
            }
        };
        let max_stack = self.read_nonnegative_u32(&format!("{path} maximum stack"))?;

        let locals = self.read_locals(path)?;
        let lines = self.read_lines(path)?;
        let constants = self.read_constants(path, depth)?;
        let code = self.read_code(path)?;
        let ops = self.decode_ops(&code, path)?;

        Ok(Proto {
            code,
            ops,
            source,
            line_defined,
            num_params,
            is_vararg,
            max_stack,
            locals,
            constants,
            lines,
        })
    }

    fn read_string(&mut self, label: &str) -> Result<String> {
        let len = self.read_size_t(&format!("{label} length"))?;
        if len == 0 {
            return Ok(String::new());
        }

        let mut bytes = self.read_bytes(len, label)?;
        if bytes.pop() != Some(0) {
            return Error::new_decoder(format!("{label} is not NUL-terminated")).into();
        }
        String::from_utf8(bytes)
            .map_err(|error| Error::new_decoder(format!("{label} is not UTF-8: {error}")))
    }

    fn read_size_t(&mut self, label: &str) -> Result<usize> {
        let size = usize::from(self.header.size_t);
        let value = self.read_unsigned(size, label)?;
        usize::try_from(value)
            .map_err(|_| Error::new_decoder(format!("{label} does not fit this platform")))
    }

    fn read_locals(&mut self, path: &str) -> Result<Box<[Local]>> {
        let min_local_size =
            usize::from(self.header.size_t) + 2 * usize::from(self.header.size_int);
        let count = self.read_count(&format!("{path} locals"), min_local_size)?;
        let mut locals = Vec::new();
        locals.try_reserve_exact(count).map_err(|error| {
            Error::new_decoder(format!("{path} local table is too large: {error}"))
        })?;
        for index in 0..count {
            locals.push(Local {
                varname: self.read_string(&format!("{path} local {index} name"))?,
                startpc: self.read_nonnegative_u32(&format!("{path} local {index} start"))?,
                endpc: self.read_nonnegative_u32(&format!("{path} local {index} end"))?,
            });
        }
        Ok(locals.into_boxed_slice())
    }

    fn read_lines(&mut self, path: &str) -> Result<Box<[i32]>> {
        let width = usize::from(self.header.size_int);
        let count = self.read_count(&format!("{path} line table"), width)?;
        let mut lines = Vec::new();
        lines.try_reserve_exact(count).map_err(|error| {
            Error::new_decoder(format!("{path} line table is too large: {error}"))
        })?;
        for index in 0..count {
            lines.push(self.read_i32(&format!("{path} line {index}"))?);
        }
        Ok(lines.into_boxed_slice())
    }

    fn read_constants(&mut self, path: &str, depth: usize) -> Result<Constants> {
        let mut strings = Vec::new();
        let string_count = self.read_count(
            &format!("{path} string constants"),
            usize::from(self.header.size_t),
        )?;
        strings.try_reserve_exact(string_count).map_err(|error| {
            Error::new_decoder(format!("{path} string constants are too large: {error}"))
        })?;
        for index in 0..string_count {
            strings.push(self.read_string(&format!("{path} string constant {index}"))?);
        }

        let mut numbers = Vec::new();
        let number_width = match self.header.number_type {
            NumberType::F32 => U32_BYTES,
            NumberType::F64 => U64_BYTES,
        };
        let number_count = self.read_count(&format!("{path} number constants"), number_width)?;
        numbers.try_reserve_exact(number_count).map_err(|error| {
            Error::new_decoder(format!("{path} number constants are too large: {error}"))
        })?;
        for index in 0..number_count {
            numbers.push(match self.header.number_type {
                NumberType::F32 => {
                    f64::from(self.read_f32(&format!("{path} number constant {index}"))?)
                }
                NumberType::F64 => self.read_f64(&format!("{path} number constant {index}"))?,
            });
        }

        let proto_count = self.read_count(&format!("{path} nested prototypes"), 1)?;
        let mut protos = Vec::new();
        protos.try_reserve_exact(proto_count).map_err(|error| {
            Error::new_decoder(format!("{path} nested prototypes are too large: {error}"))
        })?;
        for index in 0..proto_count {
            protos.push(self.read_function(&format!("{path}.kproto[{index}]"), depth + 1)?);
        }

        Ok(Constants {
            strings: strings.into_boxed_slice(),
            numbers: numbers.into_boxed_slice(),
            protos: protos.into_boxed_slice(),
        })
    }

    fn read_code(&mut self, path: &str) -> Result<Box<[u8]>> {
        let instruction_size = usize::from(self.header.size_instr);
        let count = self.read_count(&format!("{path} instructions"), instruction_size)?;
        if count == 0 {
            return Error::new_decoder(format!("{path} has no instructions")).into();
        }
        let size = count.checked_mul(instruction_size).ok_or_else(|| {
            Error::new_decoder(format!("{path} instruction byte length overflows"))
        })?;
        let code = self.read_bytes(size, &format!("{path} instructions"))?;

        Ok(code.into_boxed_slice())
    }

    /// Decode instructions from a function prototype.
    fn decode_ops(&self, code: &[u8], path: &str) -> Result<Box<[Op]>> {
        let instruction_size = usize::from(self.header.size_instr);
        if code.len() % instruction_size != 0 {
            return Error::new_decoder(format!(
                "{path} code length {} is not a multiple of instruction size {instruction_size}",
                code.len()
            ))
            .into();
        }

        let count = code.len() / instruction_size;
        let mut ops = Vec::new();
        ops.try_reserve_exact(count).map_err(|error| {
            Error::new_decoder(format!("{path} instruction list is too large: {error}"))
        })?;
        for (index, bytes) in code.chunks_exact(instruction_size).enumerate() {
            let instruction = self.instruction_value(bytes)?;
            let op = self.decode_op(instruction, path, index)?;
            ops.push(op);
        }

        if !matches!(ops.last(), Some(Op::End)) {
            return Error::new_decoder(format!("{path} does not end with OP_END")).into();
        }

        Ok(ops.into_boxed_slice())
    }

    fn decode_op(&self, op: u64, path: &str, index: usize) -> Result<Op> {
        use Opcode::*;

        let Header { size_op, .. } = self.header;
        let opcode_value = op & mask1!(size_op, 0);
        let opcode = Opcode::try_from(opcode_value).map_err(|_| {
            Error::new_decoder(format!(
                "unknown opcode 0x{opcode_value:02x} at {path}@ip{index}"
            ))
        })?;
        let arg_u = op >> size_op;
        let arg_s = arg_u as i32 - self.header.max_arg_s();
        let arg_a = op >> self.header.pos_arg_a();
        let arg_b = (op >> self.header.pos_arg_b()) & self.header.max_arg_b();

        let op = match opcode {
            End => Op::End,
            Return => Op::Return {
                results: arg_u as u32,
            },

            Call => Op::Call {
                stack_offset: arg_a as u32,
                results: arg_b as u32,
            },
            Pop => Op::Pop { n: arg_u as u32 },

            PushInt => Op::PushInt { value: arg_s },
            PushString => Op::PushString {
                string_id: arg_u as u32,
            },
            GetLocal => Op::GetLocal {
                stack_offset: arg_u as u32,
            },
            GetGlobal => Op::GetGlobal {
                string_id: arg_u as u32,
            },

            SetLocal => Op::SetLocal {
                stack_offset: arg_u as u32,
            },
            Add => Op::Add,
            JumpLe => Op::JumpLe { ip: arg_s },
            TailCall | PushNil | PushNum | PushNegNum | PushValue | GetTable | GetDotted
            | GetIndexed | PushSelf | CreateTable | SetGlobal | SetTable | SetList | SetMap
            | AddI | Sub | Mult | Div | Pow | Concat | Minus | Not | JumpNe | JumpEq | JumpLt
            | JumpGt | JumpGe | JumpTrue | JumpFalse | JumpOnTrue | JumpOnFalse | Jump
            | PushNilJump | ForPrep | ForLoop | LForPrep | LForLoop | Closure => {
                return Error::new_decoder(format!(
                    "unsupported opcode: {opcode:?} at {path}@ip{index}"
                ))
                .into()
            }
        };

        Ok(op)
    }
}

impl<'a> Decoder<'a> {
    fn read_u8(&mut self, label: &str) -> Result<u8> {
        Ok(self.read_bytes(1, label)?[0])
    }

    fn read_bytes(&mut self, size: usize, label: &str) -> Result<Vec<u8>> {
        let start = usize::try_from(self.cursor.position()).map_err(|_| {
            Error::new_decoder(format!("{label} offset does not fit this platform"))
        })?;
        let end = start
            .checked_add(size)
            .ok_or_else(|| Error::new_decoder(format!("{label} length overflows")))?;
        if end > self.code.len() {
            return Error::new_decoder(format!(
                "truncated {label} at byte {start}: need {size} bytes, have {}",
                self.code.len().saturating_sub(start)
            ))
            .into();
        }

        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|error| Error::new_decoder(format!("{label} is too large: {error}")))?;
        bytes.resize(size, 0);
        self.cursor.read_exact(&mut bytes).map_err(|error| {
            Error::new_decoder(format!("failed to read {label} at byte {start}: {error}"))
        })?;
        Ok(bytes)
    }

    fn read_unsigned(&mut self, size: usize, label: &str) -> Result<u64> {
        if size == 0 || size > U64_BYTES {
            return Error::new_decoder(format!("unsupported {label} width: {size} bytes")).into();
        }

        let bytes = self.read_bytes(size, label)?;
        let mut value = [0; U64_BYTES];
        match self.header.endianess {
            Endian::Little => {
                value[..size].copy_from_slice(&bytes);
                Ok(u64::from_le_bytes(value))
            }
            Endian::Big => {
                value[U64_BYTES - size..].copy_from_slice(&bytes);
                Ok(u64::from_be_bytes(value))
            }
        }
    }

    fn read_signed(&mut self, size: usize, label: &str) -> Result<i64> {
        let unsigned = self.read_unsigned(size, label)?;
        let bits = size * 8;
        if bits == 64 {
            return Ok(unsigned as i64);
        }
        let sign_bit = 1u64 << (bits - 1);
        if unsigned & sign_bit == 0 {
            Ok(unsigned as i64)
        } else {
            Ok((unsigned | (!0u64 << bits)) as i64)
        }
    }

    fn read_count(&mut self, label: &str, minimum_item_size: usize) -> Result<usize> {
        let value = self.read_signed(usize::from(self.header.size_int), label)?;
        let count = usize::try_from(value)
            .map_err(|_| Error::new_decoder(format!("{label} count is negative or too large")))?;
        if minimum_item_size == 0 {
            return Error::new_decoder(format!("{label} has an invalid minimum item size")).into();
        }
        let minimum_size = count.checked_mul(minimum_item_size).ok_or_else(|| {
            Error::new_decoder(format!("{label} count overflows its minimum byte size"))
        })?;
        let position = usize::try_from(self.cursor.position()).map_err(|_| {
            Error::new_decoder(format!("{label} offset does not fit this platform"))
        })?;
        let remaining = self.code.len().saturating_sub(position);
        if minimum_size > remaining {
            return Error::new_decoder(format!(
                "{label} count {count} cannot fit in {remaining} remaining bytes"
            ))
            .into();
        }
        Ok(count)
    }

    fn read_nonnegative_u32(&mut self, label: &str) -> Result<u32> {
        let value = self.read_signed(usize::from(self.header.size_int), label)?;
        u32::try_from(value).map_err(|_| {
            Error::new_decoder(format!("{label} must be a nonnegative 32-bit integer"))
        })
    }

    fn read_i32(&mut self, label: &str) -> Result<i32> {
        let value = self.read_signed(usize::from(self.header.size_int), label)?;
        i32::try_from(value)
            .map_err(|_| Error::new_decoder(format!("{label} does not fit a 32-bit integer")))
    }

    fn instruction_value(&self, bytes: &[u8]) -> Result<u64> {
        let expected = usize::from(self.header.size_instr);
        if bytes.len() != expected || expected > U64_BYTES {
            return Error::new_decoder(format!(
                "invalid instruction width: expected {expected} bytes, found {}",
                bytes.len()
            ))
            .into();
        }
        let mut value = [0; U64_BYTES];
        match self.header.endianess {
            Endian::Little => {
                value[..expected].copy_from_slice(bytes);
                Ok(u64::from_le_bytes(value))
            }
            Endian::Big => {
                value[U64_BYTES - expected..].copy_from_slice(bytes);
                Ok(u64::from_be_bytes(value))
            }
        }
    }

    fn read_f32(&mut self, label: &str) -> Result<f32> {
        let bits = self.read_unsigned(U32_BYTES, label)? as u32;
        Ok(f32::from_bits(bits))
    }

    fn read_f64(&mut self, label: &str) -> Result<f64> {
        let bits = self.read_unsigned(U64_BYTES, label)?;
        Ok(f64::from_bits(bits))
    }
}

struct ProtoDump<'a> {
    proto: &'a Proto,
}

impl<'a> fmt::Display for ProtoDump<'a> {
    fn fmt(&self, _f: &mut Formatter) -> fmt::Result {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Decoder, Endian, NumberType, Op, ID_CHUNK, LUA_VERSION, MAX_PROTO_DEPTH, TEST_NUMBER,
    };

    fn append_integer(bytes: &mut Vec<u8>, value: u64, width: usize, endianess: Endian) {
        let value_bytes = match endianess {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        };
        match endianess {
            Endian::Little => bytes.extend_from_slice(&value_bytes[..width]),
            Endian::Big => bytes.extend_from_slice(&value_bytes[8 - width..]),
        }
    }

    fn append_string(bytes: &mut Vec<u8>, value: Option<&[u8]>, size_t: usize, endianess: Endian) {
        match value {
            None => append_integer(bytes, 0, size_t, endianess),
            Some(value) => {
                append_integer(bytes, (value.len() + 1) as u64, size_t, endianess);
                bytes.extend_from_slice(value);
                bytes.push(0);
            }
        }
    }

    fn make_chunk(
        endianess: Endian,
        size_int: u8,
        size_t: u8,
        size_instr: u8,
        size_number: u8,
        source: Option<&[u8]>,
        numbers: &[f64],
        instructions: &[u64],
    ) -> Vec<u8> {
        let mut bytes = vec![
            ID_CHUNK,
            b'L',
            b'u',
            b'a',
            LUA_VERSION,
            match endianess {
                Endian::Big => 0,
                Endian::Little => 1,
            },
            size_int,
            size_t,
            size_instr,
            size_instr * 8,
            6,
            if size_instr == 2 { 4 } else { 9 },
            size_number,
        ];
        match (endianess, size_number) {
            (Endian::Little, 4) => bytes.extend_from_slice(&(TEST_NUMBER as f32).to_le_bytes()),
            (Endian::Big, 4) => bytes.extend_from_slice(&(TEST_NUMBER as f32).to_be_bytes()),
            (Endian::Little, 8) => bytes.extend_from_slice(&TEST_NUMBER.to_le_bytes()),
            (Endian::Big, 8) => bytes.extend_from_slice(&TEST_NUMBER.to_be_bytes()),
            _ => panic!("test number width must be 4 or 8"),
        }

        append_string(&mut bytes, source, usize::from(size_t), endianess);
        append_integer(&mut bytes, 0, usize::from(size_int), endianess);
        append_integer(&mut bytes, 0, usize::from(size_int), endianess);
        bytes.push(0);
        append_integer(&mut bytes, 2, usize::from(size_int), endianess);
        append_integer(&mut bytes, 0, usize::from(size_int), endianess); // locals
        append_integer(&mut bytes, 0, usize::from(size_int), endianess); // lines
        append_integer(&mut bytes, 0, usize::from(size_int), endianess); // strings
        append_integer(
            &mut bytes,
            numbers.len() as u64,
            usize::from(size_int),
            endianess,
        );
        for number in numbers {
            match (endianess, size_number) {
                (Endian::Little, 4) => bytes.extend_from_slice(&(*number as f32).to_le_bytes()),
                (Endian::Big, 4) => bytes.extend_from_slice(&(*number as f32).to_be_bytes()),
                (Endian::Little, 8) => bytes.extend_from_slice(&number.to_le_bytes()),
                (Endian::Big, 8) => bytes.extend_from_slice(&number.to_be_bytes()),
                _ => panic!("test number width must be 4 or 8"),
            }
        }
        append_integer(&mut bytes, 0, usize::from(size_int), endianess); // prototypes
        append_integer(
            &mut bytes,
            instructions.len() as u64,
            usize::from(size_int),
            endianess,
        );
        for instruction in instructions {
            append_integer(&mut bytes, *instruction, usize::from(size_instr), endianess);
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> crate::errors::Result<super::Proto> {
        Decoder::new(bytes).decode()
    }

    #[test]
    fn decodes_little_and_big_endian_chunks() {
        for endianess in [Endian::Little, Endian::Big] {
            let chunk = make_chunk(endianess, 4, 4, 4, 8, Some(b"fixture"), &[], &[0]);
            let proto = decode(&chunk).expect("valid chunk should decode");
            assert_eq!(proto.source, "fixture");
            assert!(matches!(proto.ops.last(), Some(Op::End)));
        }
    }

    #[test]
    fn honors_declared_integer_size_t_instruction_and_number_widths() {
        let chunk = make_chunk(Endian::Little, 2, 2, 2, 4, Some(b"narrow"), &[12.5], &[0]);
        let proto = decode(&chunk).expect("valid narrow chunk should decode");

        assert_eq!(proto.source, "narrow");
        assert_eq!(proto.constants.numbers.as_ref(), &[12.5]);
    }

    #[test]
    fn reads_number_constants_with_each_endianness_and_width() {
        for endianess in [Endian::Little, Endian::Big] {
            for size_number in [4, 8] {
                let chunk = make_chunk(
                    endianess,
                    4,
                    4,
                    4,
                    size_number,
                    Some(b"number"),
                    &[12.5],
                    &[0],
                );
                let proto = decode(&chunk).expect("number constant should decode");
                assert_eq!(proto.constants.numbers.as_ref(), &[12.5]);
            }
        }
    }

    #[test]
    fn accepts_null_source_and_empty_strings() {
        let null_source = make_chunk(Endian::Little, 4, 4, 4, 8, None, &[], &[0]);
        let proto = decode(&null_source).expect("null source should decode");
        assert!(proto.source.is_empty());

        let empty_string = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b""), &[], &[0]);
        let proto = decode(&empty_string).expect("empty source should decode");
        assert!(proto.source.is_empty());
    }

    #[test]
    fn preserves_negative_line_defined_metadata() {
        let mut chunk = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        let line_defined = 21 + 4 + 2;
        chunk[line_defined..line_defined + 4].copy_from_slice(&(-1i32).to_le_bytes());

        let proto = decode(&chunk).expect("negative line-defined metadata is valid");

        assert_eq!(proto.line_defined, -1);
    }

    #[test]
    fn preserves_signed_line_information() {
        let mut chunk = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        let line_count = 21 + 4 + 2 + 4 + 4 + 1 + 4 + 4;
        chunk[line_count..line_count + 4].copy_from_slice(&1u32.to_le_bytes());
        chunk.splice(line_count + 4..line_count + 4, (-1i32).to_le_bytes());

        let proto = decode(&chunk).expect("signed line information is valid");

        assert_eq!(proto.lines.as_ref(), &[-1]);
    }

    #[test]
    fn reports_truncated_input_and_impossible_counts() {
        let mut truncated = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        truncated.pop();
        let error = decode(&truncated).expect_err("truncated code must fail");
        assert!(error.to_string().contains("main instructions"));

        let mut negative_local_count =
            make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        let local_count = 21 + 4 + 2 + 4 + 4 + 1 + 4;
        negative_local_count[local_count..local_count + 4].copy_from_slice(&(-1i32).to_le_bytes());
        let error = decode(&negative_local_count).expect_err("negative count must fail");
        assert!(error.to_string().contains("main locals count"));

        let mut oversized_local_count =
            make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        oversized_local_count[local_count..local_count + 4]
            .copy_from_slice(&i32::MAX.to_le_bytes());
        let error = decode(&oversized_local_count).expect_err("impossible count must fail");
        assert!(error.to_string().contains("cannot fit"));
    }

    #[test]
    fn rejects_invalid_headers_and_trailing_bytes() {
        let mut invalid_width = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        invalid_width[9] = 31;
        let error = decode(&invalid_width).expect_err("inconsistent widths must fail");
        assert!(error.to_string().contains("instruction argument width"));

        let mut invalid_endian = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        invalid_endian[5] = 2;
        let error = decode(&invalid_endian).expect_err("invalid endian marker must fail");
        assert!(error.to_string().contains("endianness marker"));

        let mut trailing = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        trailing.push(0);
        let error = decode(&trailing).expect_err("trailing bytes must fail");
        assert!(error.to_string().contains("trailing bytes"));
    }

    #[test]
    fn reports_unsupported_and_unknown_opcodes_without_panicking() {
        let unsupported = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[4, 0]);
        let error = decode(&unsupported).expect_err("unsupported opcode must return an error");
        assert!(error.to_string().contains("main@ip0"));
        assert!(error.to_string().contains("unsupported opcode: PushNil"));

        let unknown = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[63, 0]);
        let error = decode(&unknown).expect_err("unknown opcode must return an error");
        assert!(error.to_string().contains("main@ip0"));
        assert!(error.to_string().contains("unknown opcode 0x3f"));
    }

    #[test]
    fn rejects_non_end_terminator_and_non_utf8_strings() {
        let missing_end = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[6]);
        let error = decode(&missing_end).expect_err("OP_END must terminate code");
        assert!(error.to_string().contains("does not end with OP_END"));

        let mut invalid_string = make_chunk(Endian::Little, 4, 4, 4, 8, Some(b"x"), &[], &[0]);
        invalid_string[21 + 4] = 0xff;
        let error = decode(&invalid_string).expect_err("invalid UTF-8 string must fail");
        assert!(error.to_string().contains("source is not UTF-8"));
    }

    #[test]
    fn reports_number_type_from_header() {
        let chunk = make_chunk(Endian::Little, 2, 2, 2, 4, Some(b"x"), &[1.25], &[0]);
        let mut decoder = Decoder::new(&chunk);
        decoder.read_bytemark().expect("marker");
        decoder.read_signature().expect("signature");
        let header = decoder.read_header().expect("header");
        assert_eq!(header.number_type, NumberType::F32);
    }

    #[test]
    fn rejects_excessive_prototype_nesting() {
        let mut decoder = Decoder::new(&[]);
        let error = decoder
            .read_function("main", MAX_PROTO_DEPTH + 1)
            .expect_err("excessive nesting must fail");

        assert!(error.to_string().contains("prototype nesting exceeds"));
    }
}
