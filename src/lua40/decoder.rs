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

use std::fmt::{self, Formatter};
use std::io::{Cursor, Read};

use crate::errors::{Error, Result};

pub(super) const LUA_VERSION: u8 = 0x40;
pub(super) const ID_CHUNK: u8 = 27;
const SIGNATURE: &str = "Lua";
/// Check value written after the header, `TEST_NUMBER` in the reference
/// `lundump.h`: `3.14159265358979323846E8`, written with the digits that `f64`
/// can hold.
pub(super) const TEST_NUMBER: f64 = 3.141_592_653_589_793_4E8;

const U32_BYTES: usize = 4;
const U64_BYTES: usize = 8;

/// Default of [`Options::max_proto_depth`](super::Options::max_proto_depth),
/// which also applies to a [`Decoder`] that is used on its own.
pub(super) const DEFAULT_MAX_PROTO_DEPTH: usize = 256;

/// As per `lopcode.h`
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

    PushUpvalue,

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

const OPCODE_NAMES: [&str; 49] = [
    "END",
    "RETURN",
    "CALL",
    "TAILCALL",
    "PUSHNIL",
    "POP",
    "PUSHINT",
    "PUSHSTRING",
    "PUSHNUM",
    "PUSHNEGNUM",
    "PUSHUPVALUE",
    "GETLOCAL",
    "GETGLOBAL",
    "GETTABLE",
    "GETDOTTED",
    "GETINDEXED",
    "PUSHSELF",
    "CREATETABLE",
    "SETLOCAL",
    "SETGLOBAL",
    "SETTABLE",
    "SETLIST",
    "SETMAP",
    "ADD",
    "ADDI",
    "SUB",
    "MULT",
    "DIV",
    "POW",
    "CONCAT",
    "MINUS",
    "NOT",
    "JMPNE",
    "JMPEQ",
    "JMPLT",
    "JMPLE",
    "JMPGT",
    "JMPGE",
    "JMPT",
    "JMPF",
    "JMPONT",
    "JMPONF",
    "JMP",
    "PUSHNILJMP",
    "FORPREP",
    "FORLOOP",
    "LFORPREP",
    "LFORLOOP",
    "CLOSURE",
];

impl fmt::Display for Opcode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "OP_{}", OPCODE_NAMES[*self as usize])
    }
}

#[derive(Debug, Clone)]
pub(super) enum Op {
    End,
    Return {
        stack_offset: u32,
    },
    Call {
        stack_offset: u32,
        results: u32,
    },
    TailCall {
        stack_offset: u32,
        return_offset: u32,
    },
    PushNil {
        count: u32,
    },
    Pop {
        n: u32,
    },
    PushInt {
        value: i32,
    },
    PushString {
        string_id: u32,
    },
    PushNum {
        number_id: u32,
    },
    PushNegNum {
        number_id: u32,
    },
    PushUpvalue {
        upvalue: u32,
    },
    GetLocal {
        stack_offset: u32,
    },
    GetGlobal {
        string_id: u32,
    },
    GetTable,
    GetDotted {
        string_id: u32,
    },
    GetIndexed {
        stack_offset: u32,
    },
    PushSelf {
        string_id: u32,
    },
    CreateTable {
        array_size: u32,
    },
    SetLocal {
        stack_offset: u32,
    },
    SetGlobal {
        string_id: u32,
    },
    SetTable {
        table_offset: u32,
        pop_count: u32,
    },
    SetList {
        block_index: u32,
        count: u32,
    },
    SetMap {
        count: u32,
    },
    Add,
    AddI {
        value: i32,
    },
    Sub,
    Mult,
    Div,
    Pow,
    Concat {
        count: u32,
    },
    Minus,
    Not,
    JumpNe {
        offset: i32,
    },
    JumpEq {
        offset: i32,
    },
    JumpLt {
        offset: i32,
    },
    JumpLe {
        offset: i32,
    },
    JumpGt {
        offset: i32,
    },
    JumpGe {
        offset: i32,
    },
    JumpTrue {
        offset: i32,
    },
    JumpFalse {
        offset: i32,
    },
    JumpOnTrue {
        offset: i32,
    },
    JumpOnFalse {
        offset: i32,
    },
    Jump {
        offset: i32,
    },
    PushNilJump,
    ForPrep {
        offset: i32,
    },
    ForLoop {
        offset: i32,
    },
    LForPrep {
        offset: i32,
    },
    LForLoop {
        offset: i32,
    },
    Closure {
        prototype_id: u32,
        upvalue_count: u32,
    },
}

impl Op {
    fn opcode(&self) -> Opcode {
        match self {
            Self::End => Opcode::End,
            Self::Return { .. } => Opcode::Return,
            Self::Call { .. } => Opcode::Call,
            Self::TailCall { .. } => Opcode::TailCall,
            Self::PushNil { .. } => Opcode::PushNil,
            Self::Pop { .. } => Opcode::Pop,
            Self::PushInt { .. } => Opcode::PushInt,
            Self::PushString { .. } => Opcode::PushString,
            Self::PushNum { .. } => Opcode::PushNum,
            Self::PushNegNum { .. } => Opcode::PushNegNum,
            Self::PushUpvalue { .. } => Opcode::PushUpvalue,
            Self::GetLocal { .. } => Opcode::GetLocal,
            Self::GetGlobal { .. } => Opcode::GetGlobal,
            Self::GetTable => Opcode::GetTable,
            Self::GetDotted { .. } => Opcode::GetDotted,
            Self::GetIndexed { .. } => Opcode::GetIndexed,
            Self::PushSelf { .. } => Opcode::PushSelf,
            Self::CreateTable { .. } => Opcode::CreateTable,
            Self::SetLocal { .. } => Opcode::SetLocal,
            Self::SetGlobal { .. } => Opcode::SetGlobal,
            Self::SetTable { .. } => Opcode::SetTable,
            Self::SetList { .. } => Opcode::SetList,
            Self::SetMap { .. } => Opcode::SetMap,
            Self::Add => Opcode::Add,
            Self::AddI { .. } => Opcode::AddI,
            Self::Sub => Opcode::Sub,
            Self::Mult => Opcode::Mult,
            Self::Div => Opcode::Div,
            Self::Pow => Opcode::Pow,
            Self::Concat { .. } => Opcode::Concat,
            Self::Minus => Opcode::Minus,
            Self::Not => Opcode::Not,
            Self::JumpNe { .. } => Opcode::JumpNe,
            Self::JumpEq { .. } => Opcode::JumpEq,
            Self::JumpLt { .. } => Opcode::JumpLt,
            Self::JumpLe { .. } => Opcode::JumpLe,
            Self::JumpGt { .. } => Opcode::JumpGt,
            Self::JumpGe { .. } => Opcode::JumpGe,
            Self::JumpTrue { .. } => Opcode::JumpTrue,
            Self::JumpFalse { .. } => Opcode::JumpFalse,
            Self::JumpOnTrue { .. } => Opcode::JumpOnTrue,
            Self::JumpOnFalse { .. } => Opcode::JumpOnFalse,
            Self::Jump { .. } => Opcode::Jump,
            Self::PushNilJump => Opcode::PushNilJump,
            Self::ForPrep { .. } => Opcode::ForPrep,
            Self::ForLoop { .. } => Opcode::ForLoop,
            Self::LForPrep { .. } => Opcode::LForPrep,
            Self::LForLoop { .. } => Opcode::LForLoop,
            Self::Closure { .. } => Opcode::Closure,
        }
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.opcode())?;
        match self {
            Self::End
            | Self::GetTable
            | Self::Add
            | Self::Sub
            | Self::Mult
            | Self::Div
            | Self::Pow
            | Self::Minus
            | Self::Not
            | Self::PushNilJump => Ok(()),
            Self::Return { stack_offset } => write!(f, " U={stack_offset}"),
            Self::Call {
                stack_offset,
                results,
            } => write!(f, " A={stack_offset} B={results}"),
            Self::TailCall {
                stack_offset,
                return_offset,
            } => write!(f, " A={stack_offset} B={return_offset}"),
            Self::PushNil { count } => write!(f, " U={count}"),
            Self::Pop { n } => write!(f, " U={n}"),
            Self::PushInt { value } | Self::AddI { value } => write!(f, " S={value}"),
            Self::PushString { string_id }
            | Self::GetGlobal { string_id }
            | Self::GetDotted { string_id }
            | Self::PushSelf { string_id }
            | Self::SetGlobal { string_id } => write!(f, " K={string_id}"),
            Self::PushNum { number_id } | Self::PushNegNum { number_id } => {
                write!(f, " N={number_id}")
            }
            Self::PushUpvalue { upvalue } => write!(f, " U={upvalue}"),
            Self::GetLocal { stack_offset }
            | Self::GetIndexed { stack_offset }
            | Self::SetLocal { stack_offset } => write!(f, " L={stack_offset}"),
            Self::CreateTable { array_size } => write!(f, " U={array_size}"),
            Self::SetTable {
                table_offset,
                pop_count,
            } => write!(f, " A={table_offset} B={pop_count}"),
            Self::SetList { block_index, count } => write!(f, " A={block_index} B={count}"),
            Self::SetMap { count } | Self::Concat { count } => write!(f, " U={count}"),
            Self::JumpNe { offset }
            | Self::JumpEq { offset }
            | Self::JumpLt { offset }
            | Self::JumpLe { offset }
            | Self::JumpGt { offset }
            | Self::JumpGe { offset }
            | Self::JumpTrue { offset }
            | Self::JumpFalse { offset }
            | Self::JumpOnTrue { offset }
            | Self::JumpOnFalse { offset }
            | Self::Jump { offset }
            | Self::ForPrep { offset }
            | Self::ForLoop { offset }
            | Self::LForPrep { offset }
            | Self::LForLoop { offset } => write!(f, " J={offset}"),
            Self::Closure {
                prototype_id,
                upvalue_count,
            } => write!(f, " A={prototype_id} B={upvalue_count}"),
        }
    }
}

/// Byte order of the multi-byte values in a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Endian {
    Little,
    Big,
}

/// Floating-point type of the number constants in a chunk, which is `Number`
/// in the reference `llimits.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberType {
    /// 4-byte `float`.
    F32,
    /// 8-byte `double`.
    F64,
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

/// Function prototype. Its display format is a recursive instruction listing.
#[derive(Debug)]
pub struct Proto {
    pub(super) ops: Box<[Op]>,
    pub(super) source: String,
    /// Source line where the function starts, or 0 for the main function.
    ///
    /// Only tests read this so far. It is kept because it is part of the chunk
    /// format and could be shown in the disassembly listing.
    #[cfg_attr(not(test), allow(dead_code))]
    line_defined: i32,
    pub(super) num_params: u32,
    /// Whether the function takes `...`, which binds the extra arguments to
    /// a local `arg` table after the fixed parameters.
    pub(super) is_vararg: bool,
    pub(super) max_stack: u32,
    pub(super) locals: Box<[Local]>,
    pub(super) constants: Constants,
    /// Source lines of the instructions, in the encoding of `codelineinfo` in
    /// the reference `lcode.c`: an entry is the position of the first
    /// instruction of a line, and a negative entry before it counts the lines
    /// without instructions that were skipped. Empty in a stripped chunk.
    ///
    /// Only tests read this so far. It is kept for the same reason as
    /// `line_defined`.
    #[cfg_attr(not(test), allow(dead_code))]
    lines: Box<[i32]>,
}

impl Proto {
    /// Opcodes of this function's instructions, in order. Those of nested
    /// functions are not included; see [`Proto::nested`].
    pub fn opcodes(&self) -> impl Iterator<Item = Opcode> + '_ {
        self.ops.iter().map(Op::opcode)
    }

    /// Functions defined directly inside this one, in the order of the
    /// prototype table that `OP_CLOSURE` indexes.
    pub fn nested(&self) -> &[Proto] {
        &self.constants.protos
    }

    /// Look up the string constant at `string_id`, an index into this
    /// function's string table. `None` if the table has no such entry.
    pub(super) fn string_constant(&self, string_id: u32) -> Option<&[u8]> {
        let index = usize::try_from(string_id).ok()?;
        self.constants.strings.get(index).map(Vec::as_slice)
    }
}

/// Debug information for local variable.
#[derive(Debug)]
pub(super) struct Local {
    pub(super) varname: String,
    /// Point where variable is live.
    pub(super) startpc: u32,
    /// Point where variable is dead.
    pub(super) endpc: u32,
}

#[derive(Debug)]
pub(super) struct Constants {
    /// Raw bytes of each string, without the terminating NUL. Lua strings
    /// have no encoding, so they need not be UTF-8.
    pub(super) strings: Box<[Vec<u8>]>,
    pub(super) numbers: Box<[f64]>,
    /// Nested function prototypes, referenced by `OP_CLOSURE`.
    pub(super) protos: Box<[Proto]>,
}

/// Lua 4.0 bytecode chunk decoder.
pub struct Decoder<'a> {
    code: &'a [u8],
    cursor: Cursor<&'a [u8]>,
    header: Header,
    /// Deepest nesting of prototypes that is read; the main one is at depth 0.
    max_proto_depth: usize,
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
            10 => PushUpvalue,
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
        // `SIZE_INSTRUCTION` in `llimits.h` is the number of bits the fields
        // of an instruction use: 32, or 16 for small installations. The
        // `Instruction` type that stores them may be wider: it is an
        // `unsigned long`, which has 8 bytes on 64-bit Linux and macOS.
        if !matches!(self.size_instr_arg, 16 | 32) {
            return Error::new_decoder(format!(
                "unsupported instruction argument width: {} bits",
                self.size_instr_arg
            ))
            .into();
        }
        if u16::from(self.size_instr_arg) > u16::from(self.size_instr) * 8 {
            return Error::new_decoder(format!(
                "instruction argument width {} does not fit instruction size {}",
                self.size_instr_arg,
                u16::from(self.size_instr) * 8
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
            max_proto_depth: DEFAULT_MAX_PROTO_DEPTH,
        }
    }

    /// Set the deepest nesting of prototypes that is read: see
    /// [`Options::max_proto_depth`](super::Options::max_proto_depth).
    pub(super) fn max_proto_depth(mut self, limit: usize) -> Self {
        self.max_proto_depth = limit;
        self
    }

    pub fn decode(&mut self) -> Result<Proto> {
        self.read_bytemark()?;
        self.read_signature()?;
        self.header = self.read_header()?;

        self.check_number_format(self.header.number_type)?;

        let proto = self.read_function("main", 0)?;
        Self::validate_main(&proto)?;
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
    /// Check that the main function of the chunk takes no parameters.
    ///
    /// `open_func` in `lparser.c` sets `numparams` and `is_vararg` to 0 for
    /// the main function. Lua source cannot declare parameters for a chunk, so
    /// decompiling one that has them would turn each use into a global.
    fn validate_main(main: &Proto) -> Result<()> {
        if main.num_params != 0 || main.is_vararg {
            return Error::new_decoder(format!(
                "main function must not take parameters, found {} fixed parameters{}",
                main.num_params,
                if main.is_vararg { " and varargs" } else { "" }
            ))
            .into();
        }
        Ok(())
    }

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
        if depth > self.max_proto_depth {
            return Error::new_decoder(format!(
                "{path} prototype nesting exceeds {}",
                self.max_proto_depth
            ))
            .into();
        }
        let source = self.read_debug_string(&format!("{path} source"))?;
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
        let ops = self.decode_ops(&code, path, &constants, max_stack)?;

        Ok(Proto {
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

    /// Read a string of debug information, such as a source or local name.
    ///
    /// Bytes that are not UTF-8 are replaced: this text only appears in
    /// messages and as names, and [`is_lua_name`] accepts no replaced name.
    ///
    /// [`is_lua_name`]: super::ast::is_lua_name
    fn read_debug_string(&mut self, label: &str) -> Result<String> {
        let bytes = self.read_string(label)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Read a string: a `size_t` length that counts the terminating NUL,
    /// then the bytes. The length of a null string is 0.
    fn read_string(&mut self, label: &str) -> Result<Vec<u8>> {
        let len = self.read_size_t(&format!("{label} length"))?;
        if len == 0 {
            return Ok(Vec::new());
        }

        let mut bytes = self.read_bytes(len, label)?;
        if bytes.pop() != Some(0) {
            return Error::new_decoder(format!("{label} is not NUL-terminated")).into();
        }
        Ok(bytes)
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
                varname: self.read_debug_string(&format!("{path} local {index} name"))?,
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
    fn decode_ops(
        &self,
        code: &[u8],
        path: &str,
        constants: &Constants,
        max_stack: u32,
    ) -> Result<Box<[Op]>> {
        let instruction_size = usize::from(self.header.size_instr);
        if !code.len().is_multiple_of(instruction_size) {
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
            self.validate_op(&op, constants, max_stack, count, path, index)?;
            ops.push(op);
        }

        if !matches!(ops.last(), Some(Op::End)) {
            return Error::new_decoder(format!("{path} does not end with OP_END")).into();
        }

        Ok(ops.into_boxed_slice())
    }

    fn validate_op(
        &self,
        op: &Op,
        constants: &Constants,
        max_stack: u32,
        instruction_count: usize,
        path: &str,
        index: usize,
    ) -> Result<()> {
        let invalid_index = |kind: &str, value: u32, length: usize| {
            Error::new_decoder(format!(
                "invalid {kind} index {value} at {path}@ip{index}: only {length} entries are available"
            ))
        };
        let check_string = |string_id: u32| {
            if usize::try_from(string_id).map_or(true, |index| index >= constants.strings.len()) {
                Err(invalid_index(
                    "string constant",
                    string_id,
                    constants.strings.len(),
                ))
            } else {
                Ok(())
            }
        };
        let check_number = |number_id: u32| {
            if usize::try_from(number_id).map_or(true, |index| index >= constants.numbers.len()) {
                Err(invalid_index(
                    "number constant",
                    number_id,
                    constants.numbers.len(),
                ))
            } else {
                Ok(())
            }
        };
        let check_local = |stack_offset: u32| {
            if stack_offset >= max_stack {
                Err(Error::new_decoder(format!(
                    "local stack offset {stack_offset} exceeds maximum stack {max_stack} at {path}@ip{index}"
                )))
            } else {
                Ok(())
            }
        };
        // `offset` is relative to the next instruction.
        let check_jump = |offset: i32| -> Result<()> {
            let next = i64::try_from(index)
                .map_err(|_| {
                    Error::new_decoder(format!(
                        "instruction index at {path}@ip{index} cannot be represented"
                    ))
                })?
                .checked_add(1)
                .ok_or_else(|| {
                    Error::new_decoder(format!("instruction index overflows at {path}@ip{index}"))
                })?;
            let target = next.checked_add(i64::from(offset)).ok_or_else(|| {
                Error::new_decoder(format!("jump target overflows at {path}@ip{index}"))
            })?;
            let instruction_count = i64::try_from(instruction_count).map_err(|_| {
                Error::new_decoder(format!("{path} instruction count cannot be represented"))
            })?;
            if target < 0 || target >= instruction_count {
                return Error::new_decoder(format!(
                    "jump offset {offset} at {path}@ip{index} targets outside the instruction stream"
                ))
                .into();
            }
            Ok(())
        };

        match op {
            Op::PushString { string_id }
            | Op::GetGlobal { string_id }
            | Op::GetDotted { string_id }
            | Op::PushSelf { string_id }
            | Op::SetGlobal { string_id } => check_string(*string_id)?,
            Op::PushNum { number_id } | Op::PushNegNum { number_id } => check_number(*number_id)?,
            Op::GetLocal { stack_offset }
            | Op::GetIndexed { stack_offset }
            | Op::SetLocal { stack_offset } => check_local(*stack_offset)?,
            Op::Closure { prototype_id, .. } => {
                if usize::try_from(*prototype_id)
                    .map_or(true, |index| index >= constants.protos.len())
                {
                    return Err(invalid_index(
                        "prototype",
                        *prototype_id,
                        constants.protos.len(),
                    ));
                }
            }
            Op::Return { stack_offset } => {
                if *stack_offset > max_stack {
                    return Error::new_decoder(format!(
                        "return stack offset {stack_offset} exceeds maximum stack {max_stack} at {path}@ip{index}"
                    ))
                    .into();
                }
            }
            Op::Call { stack_offset, .. } => check_local(*stack_offset)?,
            Op::TailCall {
                stack_offset,
                return_offset,
            } => {
                check_local(*stack_offset)?;
                if *return_offset > max_stack {
                    return Error::new_decoder(format!(
                        "tail-call return offset {return_offset} exceeds maximum stack {max_stack} at {path}@ip{index}"
                    ))
                    .into();
                }
            }
            Op::JumpNe { offset }
            | Op::JumpEq { offset }
            | Op::JumpLt { offset }
            | Op::JumpLe { offset }
            | Op::JumpGt { offset }
            | Op::JumpGe { offset }
            | Op::JumpTrue { offset }
            | Op::JumpFalse { offset }
            | Op::JumpOnTrue { offset }
            | Op::JumpOnFalse { offset }
            | Op::Jump { offset }
            | Op::ForPrep { offset }
            | Op::ForLoop { offset }
            | Op::LForPrep { offset }
            | Op::LForLoop { offset } => check_jump(*offset)?,
            // The instruction pushes `nil` and skips the next one, as a jump
            // with offset 1 does: see `OP_PUSHNILJMP` in `lvm.c`.
            Op::PushNilJump => check_jump(1)?,
            _ => {}
        }

        Ok(())
    }

    /// Decode the fields of the instruction word `op`.
    ///
    /// The fields fill the low `size_instr_arg` bits. A wider word, such as
    /// the 8-byte `Instruction` of LP64 platforms, has only zeros above
    /// them; set bits there mean that the declared layout is wrong.
    fn decode_op(&self, op: u64, path: &str, index: usize) -> Result<Op> {
        use Opcode::*;

        if op >> self.header.size_instr_arg != 0 {
            return Error::new_decoder(format!(
                "instruction 0x{op:x} at {path}@ip{index} does not fit the declared argument \
                 width of {} bits",
                self.header.size_instr_arg
            ))
            .into();
        }
        let Header { size_op, .. } = self.header;
        let opcode_value = op & mask1!(size_op, 0);
        let opcode = Opcode::try_from(opcode_value).map_err(|_| {
            Error::new_decoder(format!(
                "unknown opcode 0x{opcode_value:02x} at {path}@ip{index}"
            ))
        })?;
        let arg_u = op >> size_op;
        let arg_s = arg_u as i32 - self.header.max_arg_s();
        let arg_a = (op >> self.header.pos_arg_a()) & u64::from(self.header.max_arg_a());
        let arg_b = (op >> self.header.pos_arg_b()) & self.header.max_arg_b();

        let op = match opcode {
            End => Op::End,
            Return => Op::Return {
                stack_offset: arg_u as u32,
            },
            Call => Op::Call {
                stack_offset: arg_a as u32,
                results: arg_b as u32,
            },
            TailCall => Op::TailCall {
                stack_offset: arg_a as u32,
                return_offset: arg_b as u32,
            },
            PushNil => Op::PushNil {
                count: arg_u as u32,
            },
            Pop => Op::Pop { n: arg_u as u32 },
            PushInt => Op::PushInt { value: arg_s },
            PushString => Op::PushString {
                string_id: arg_u as u32,
            },
            PushNum => Op::PushNum {
                number_id: arg_u as u32,
            },
            PushNegNum => Op::PushNegNum {
                number_id: arg_u as u32,
            },
            PushUpvalue => Op::PushUpvalue {
                upvalue: arg_u as u32,
            },
            GetLocal => Op::GetLocal {
                stack_offset: arg_u as u32,
            },
            GetGlobal => Op::GetGlobal {
                string_id: arg_u as u32,
            },
            GetTable => Op::GetTable,
            GetDotted => Op::GetDotted {
                string_id: arg_u as u32,
            },
            GetIndexed => Op::GetIndexed {
                stack_offset: arg_u as u32,
            },
            PushSelf => Op::PushSelf {
                string_id: arg_u as u32,
            },
            CreateTable => Op::CreateTable {
                array_size: arg_u as u32,
            },
            SetLocal => Op::SetLocal {
                stack_offset: arg_u as u32,
            },
            SetGlobal => Op::SetGlobal {
                string_id: arg_u as u32,
            },
            SetTable => Op::SetTable {
                table_offset: arg_a as u32,
                pop_count: arg_b as u32,
            },
            SetList => Op::SetList {
                block_index: arg_a as u32,
                count: arg_b as u32,
            },
            SetMap => Op::SetMap {
                count: arg_u as u32,
            },
            Add => Op::Add,
            AddI => Op::AddI { value: arg_s },
            Sub => Op::Sub,
            Mult => Op::Mult,
            Div => Op::Div,
            Pow => Op::Pow,
            Concat => Op::Concat {
                count: arg_u as u32,
            },
            Minus => Op::Minus,
            Not => Op::Not,
            JumpNe => Op::JumpNe { offset: arg_s },
            JumpEq => Op::JumpEq { offset: arg_s },
            JumpLt => Op::JumpLt { offset: arg_s },
            JumpLe => Op::JumpLe { offset: arg_s },
            JumpGt => Op::JumpGt { offset: arg_s },
            JumpGe => Op::JumpGe { offset: arg_s },
            JumpTrue => Op::JumpTrue { offset: arg_s },
            JumpFalse => Op::JumpFalse { offset: arg_s },
            JumpOnTrue => Op::JumpOnTrue { offset: arg_s },
            JumpOnFalse => Op::JumpOnFalse { offset: arg_s },
            Jump => Op::Jump { offset: arg_s },
            PushNilJump => Op::PushNilJump,
            ForPrep => Op::ForPrep { offset: arg_s },
            ForLoop => Op::ForLoop { offset: arg_s },
            LForPrep => Op::LForPrep { offset: arg_s },
            LForLoop => Op::LForLoop { offset: arg_s },
            Closure => Op::Closure {
                prototype_id: arg_a as u32,
                upvalue_count: arg_b as u32,
            },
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
    name: &'a str,
}

impl<'a> fmt::Display for ProtoDump<'a> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} ({:?})", self.name, self.proto.source)?;
        for (index, op) in self.proto.ops.iter().enumerate() {
            writeln!(f, "  {index:04} {op}")?;
        }
        for (index, proto) in self.proto.constants.protos.iter().enumerate() {
            let name = format!("{}.kproto[{index}]", self.name);
            ProtoDump { proto, name: &name }.fmt(f)?;
        }
        Ok(())
    }
}

impl fmt::Display for Proto {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        ProtoDump {
            proto: self,
            name: "main",
        }
        .fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::{Decoder, Endian, NumberType, Op, Opcode, Proto, DEFAULT_MAX_PROTO_DEPTH};
    use crate::lua40::test_support::{
        ab, make_chunk, make_chunk_with_tables, make_function, op, s, u, FunctionFixture, Layout,
    };

    fn decode(bytes: &[u8]) -> crate::errors::Result<Proto> {
        Decoder::new(bytes).decode()
    }

    #[test]
    fn decodes_little_and_big_endian_chunks() {
        for endianess in [Endian::Little, Endian::Big] {
            let chunk = make_chunk(
                Layout::new(endianess, 4, 4, 4, 8),
                Some(b"fixture"),
                &[],
                &[0],
            );
            let proto = decode(&chunk).expect("valid chunk should decode");
            assert_eq!(proto.source, "fixture");
            assert!(matches!(proto.ops.last(), Some(Op::End)));
        }
    }

    #[test]
    fn honors_declared_integer_size_t_instruction_and_number_widths() {
        let chunk = make_chunk(
            Layout::new(Endian::Little, 2, 2, 2, 4),
            Some(b"narrow"),
            &[12.5],
            &[0],
        );
        let proto = decode(&chunk).expect("valid narrow chunk should decode");

        assert_eq!(proto.source, "narrow");
        assert_eq!(proto.constants.numbers.as_ref(), &[12.5]);
    }

    #[test]
    fn decodes_instructions_wider_than_their_argument_fields() {
        // The layout of a chunk written by `luac` on 64-bit Linux or macOS:
        // `size_t` and `Instruction` have 8 bytes, but the instruction
        // fields still use 32 bits.
        for endianess in [Endian::Little, Endian::Big] {
            let layout = Layout::new(endianess, 4, 8, 8, 8).with_instr_arg(32);
            let chunk = make_chunk(
                layout,
                Some(b"lp64"),
                &[],
                &[
                    s(Opcode::PushInt, -7),
                    u(Opcode::PushNil, 1),
                    ab(Opcode::Call, 0, 255),
                    s(Opcode::Jump, -4),
                    op(Opcode::End),
                ],
            );
            let proto = decode(&chunk).expect("LP64 chunk should decode");
            assert!(matches!(
                proto.ops.as_ref(),
                [
                    Op::PushInt { value: -7 },
                    Op::PushNil { count: 1 },
                    Op::Call {
                        stack_offset: 0,
                        results: 255
                    },
                    Op::Jump { offset: -4 },
                    Op::End,
                ]
            ));
        }
    }

    #[test]
    fn rejects_instructions_that_overflow_their_argument_fields() {
        let layout = Layout::new(Endian::Little, 4, 8, 8, 8);

        // Bit 32 is set, which no 32-bit field covers.
        let overflowing = make_chunk(
            layout.with_instr_arg(32),
            Some(b"x"),
            &[],
            &[u(Opcode::PushNil, 1) | 1 << 32, 0],
        );
        let error = decode(&overflowing).expect_err("bits above the fields must fail");
        assert!(error.to_string().contains("main@ip0"), "{error}");
        assert!(
            error.to_string().contains("argument width of 32 bits"),
            "{error}"
        );

        // Fields of 64 bits do not fit the IR's operands.
        let error = decode(&make_chunk(layout, Some(b"x"), &[], &[0]))
            .expect_err("64-bit fields must fail");
        assert!(
            error
                .to_string()
                .contains("unsupported instruction argument width: 64"),
            "{error}"
        );

        // Fields cannot be wider than the instruction.
        let narrow = Layout::new(Endian::Little, 4, 4, 2, 8).with_instr_arg(32);
        let error = decode(&make_chunk(narrow, Some(b"x"), &[], &[0]))
            .expect_err("fields wider than the instruction must fail");
        assert!(
            error
                .to_string()
                .contains("instruction argument width 32 does not fit instruction size 16"),
            "{error}"
        );
    }

    #[test]
    fn reads_number_constants_with_each_endianness_and_width() {
        for endianess in [Endian::Little, Endian::Big] {
            for size_number in [4, 8] {
                let chunk = make_chunk(
                    Layout::new(endianess, 4, 4, 4, size_number),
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
        let null_source = make_chunk(Layout::new(Endian::Little, 4, 4, 4, 8), None, &[], &[0]);
        let proto = decode(&null_source).expect("null source should decode");
        assert!(proto.source.is_empty());

        let empty_string = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b""),
            &[],
            &[0],
        );
        let proto = decode(&empty_string).expect("empty source should decode");
        assert!(proto.source.is_empty());
    }

    #[test]
    fn preserves_negative_line_defined_metadata() {
        let mut chunk = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        let line_defined = 21 + 4 + 2;
        chunk[line_defined..line_defined + 4].copy_from_slice(&(-1i32).to_le_bytes());

        let proto = decode(&chunk).expect("negative line-defined metadata is valid");

        assert_eq!(proto.line_defined, -1);
    }

    #[test]
    fn preserves_signed_line_information() {
        let mut chunk = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        let line_count = 21 + 4 + 2 + 4 + 4 + 1 + 4 + 4;
        chunk[line_count..line_count + 4].copy_from_slice(&1u32.to_le_bytes());
        chunk.splice(line_count + 4..line_count + 4, (-1i32).to_le_bytes());

        let proto = decode(&chunk).expect("signed line information is valid");

        assert_eq!(proto.lines.as_ref(), &[-1]);
    }

    #[test]
    fn reports_truncated_input_and_impossible_counts() {
        let mut truncated = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        truncated.pop();
        let error = decode(&truncated).expect_err("truncated code must fail");
        assert!(error.to_string().contains("main instructions"));

        let mut negative_local_count = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        let local_count = 21 + 4 + 2 + 4 + 4 + 1 + 4;
        negative_local_count[local_count..local_count + 4].copy_from_slice(&(-1i32).to_le_bytes());
        let error = decode(&negative_local_count).expect_err("negative count must fail");
        assert!(error.to_string().contains("main locals count"));

        let mut oversized_local_count = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        oversized_local_count[local_count..local_count + 4]
            .copy_from_slice(&i32::MAX.to_le_bytes());
        let error = decode(&oversized_local_count).expect_err("impossible count must fail");
        assert!(error.to_string().contains("cannot fit"));
    }

    #[test]
    fn rejects_invalid_headers_and_trailing_bytes() {
        let mut invalid_width = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        invalid_width[9] = 31;
        let error = decode(&invalid_width).expect_err("inconsistent widths must fail");
        assert!(error.to_string().contains("instruction argument width"));

        let mut invalid_endian = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        invalid_endian[5] = 2;
        let error = decode(&invalid_endian).expect_err("invalid endian marker must fail");
        assert!(error.to_string().contains("endianness marker"));

        let mut trailing = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[0],
        );
        trailing.push(0);
        let error = decode(&trailing).expect_err("trailing bytes must fail");
        assert!(error.to_string().contains("trailing bytes"));
    }

    #[test]
    fn reports_unknown_opcodes_without_panicking() {
        let unknown = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[63, 0],
        );
        let error = decode(&unknown).expect_err("unknown opcode must return an error");
        assert!(error.to_string().contains("main@ip0"));
        assert!(error.to_string().contains("unknown opcode 0x3f"));
    }

    #[test]
    fn decodes_every_opcode_and_formats_instruction_listings() {
        let child = make_function(Layout::new(Endian::Little, 4, 4, 4, 8), &[0]);
        let instructions: Vec<u64> = (1..=48)
            .map(|code| {
                let opcode = Opcode::try_from(code).expect("known opcode");
                match opcode {
                    Opcode::Call => ab(opcode, 0, 1),
                    Opcode::TailCall => ab(opcode, 0, 0),
                    Opcode::SetTable => ab(opcode, 0x1234, 0x15),
                    Opcode::SetList => ab(opcode, 2, 1),
                    Opcode::Closure => ab(opcode, 0, 0),
                    Opcode::PushInt => s(opcode, -123),
                    Opcode::AddI => s(opcode, 17),
                    Opcode::JumpNe
                    | Opcode::JumpEq
                    | Opcode::JumpLt
                    | Opcode::JumpLe
                    | Opcode::JumpGt
                    | Opcode::JumpGe
                    | Opcode::JumpTrue
                    | Opcode::JumpFalse
                    | Opcode::JumpOnTrue
                    | Opcode::JumpOnFalse
                    | Opcode::Jump
                    | Opcode::ForPrep
                    | Opcode::ForLoop
                    | Opcode::LForPrep
                    | Opcode::LForLoop => s(opcode, 0),
                    Opcode::Return
                    | Opcode::PushNil
                    | Opcode::Pop
                    | Opcode::PushString
                    | Opcode::PushNum
                    | Opcode::PushNegNum
                    | Opcode::PushUpvalue
                    | Opcode::GetLocal
                    | Opcode::GetGlobal
                    | Opcode::GetDotted
                    | Opcode::GetIndexed
                    | Opcode::PushSelf
                    | Opcode::CreateTable
                    | Opcode::SetLocal
                    | Opcode::SetGlobal
                    | Opcode::SetMap
                    | Opcode::Concat => u(opcode, 0),
                    _ => code,
                }
            })
            .chain(std::iter::once(0))
            .collect();
        let chunk = make_chunk_with_tables(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"all-opcodes"),
            &[b"string"],
            &[12.5],
            &[child],
            &instructions,
        );

        let proto = decode(&chunk).expect("all Lua 4.0 opcodes should decode");

        assert_eq!(proto.ops.len(), 49);
        for (index, opcode) in proto.opcodes().take(48).enumerate() {
            assert_eq!(opcode as u64, index as u64 + 1);
        }
        let [child] = proto.nested() else {
            panic!("the chunk has one nested function");
        };
        assert!(child.opcodes().eq([Opcode::End]));
        assert!(matches!(
            proto.ops[1],
            Op::Call {
                stack_offset: 0,
                results: 1
            }
        ));
        assert!(matches!(
            proto.ops[19],
            Op::SetTable {
                table_offset: 0x1234,
                pop_count: 0x15
            }
        ));
        assert!(matches!(proto.ops[5], Op::PushInt { value: -123 }));
        assert!(matches!(proto.ops[34], Op::JumpLe { offset: 0 }));
        let listing = proto.to_string();
        assert!(listing.contains("0005 OP_PUSHINT S=-123"));
        assert!(listing.contains("0019 OP_SETTABLE A=4660 B=21"));
        assert!(listing.contains("main.kproto[0]"));
    }

    #[test]
    fn decodes_excess_signed_arguments_and_relative_branch_offsets() {
        for endianess in [Endian::Little, Endian::Big] {
            let chunk = make_chunk(
                Layout::new(endianess, 4, 4, 4, 8),
                Some(b"operands"),
                &[],
                &[
                    s(Opcode::PushInt, -123),
                    s(Opcode::AddI, 321),
                    s(Opcode::JumpLe, -2),
                    0,
                ],
            );

            let proto = decode(&chunk).expect("signed operands and branch target should decode");

            assert!(matches!(proto.ops[0], Op::PushInt { value: -123 }));
            assert!(matches!(proto.ops[1], Op::AddI { value: 321 }));
            assert!(matches!(proto.ops[2], Op::JumpLe { offset: -2 }));
            assert!(proto.to_string().contains("0002 OP_JMPLE J=-2"));
        }
    }

    #[test]
    fn decodes_narrow_ab_and_excess_signed_operands() {
        let set_table = 20u64 | (9u64 << 6) | (17u64 << 10);
        let push_int = 6u64 | (((-5i32 + 511) as u64) << 6);
        let chunk = make_chunk(
            Layout::new(Endian::Little, 2, 2, 2, 4),
            Some(b"narrow-operands"),
            &[],
            &[set_table, push_int, 0],
        );

        let proto = decode(&chunk).expect("16-bit instruction fields should decode");

        assert!(matches!(
            proto.ops[0],
            Op::SetTable {
                table_offset: 17,
                pop_count: 9
            }
        ));
        assert!(matches!(proto.ops[1], Op::PushInt { value: -5 }));
    }

    #[test]
    fn rejects_invalid_operand_references_with_instruction_context() {
        let invalid_chunks = [
            make_chunk(
                Layout::new(Endian::Little, 4, 4, 4, 8),
                Some(b"x"),
                &[],
                &[7, 0],
            ),
            make_chunk(
                Layout::new(Endian::Little, 4, 4, 4, 8),
                Some(b"x"),
                &[],
                &[8, 0],
            ),
            make_chunk(
                Layout::new(Endian::Little, 4, 4, 4, 8),
                Some(b"x"),
                &[],
                &[11 | (2 << 6), 0],
            ),
            make_chunk(
                Layout::new(Endian::Little, 4, 4, 4, 8),
                Some(b"x"),
                &[],
                &[48, 0],
            ),
            make_chunk(
                Layout::new(Endian::Little, 4, 4, 4, 8),
                Some(b"x"),
                &[],
                &[s(Opcode::Jump, 1), 0],
            ),
        ];

        for chunk in &invalid_chunks {
            let error = decode(chunk).expect_err("invalid operand reference must fail");
            assert!(
                error.to_string().contains("main@ip0"),
                "error must identify the instruction: {error}"
            );
        }

        let string_error = decode(&invalid_chunks[0])
            .expect_err("missing string constant must fail")
            .to_string();
        assert!(string_error.contains("string constant index 0"));
        let number_error = decode(&invalid_chunks[1])
            .expect_err("missing number constant must fail")
            .to_string();
        assert!(number_error.contains("number constant index 0"));
        let local_error = decode(&invalid_chunks[2])
            .expect_err("local stack offset outside max stack must fail")
            .to_string();
        assert!(local_error.contains("local stack offset 2"));
        let proto_error = decode(&invalid_chunks[3])
            .expect_err("missing prototype must fail")
            .to_string();
        assert!(proto_error.contains("prototype index 0"));
        let jump_error = decode(&invalid_chunks[4])
            .expect_err("out-of-range branch must fail")
            .to_string();
        assert!(jump_error.contains("targets outside the instruction stream"));
    }

    #[test]
    fn rejects_push_nil_jump_that_skips_the_final_end() {
        let layout = Layout::new(Endian::Little, 4, 4, 4, 8);
        let outside = [op(Opcode::PushNilJump), op(Opcode::End)];

        let error = decode(&make_chunk(layout, Some(b"x"), &[], &outside))
            .expect_err("skipping the final OP_END must fail")
            .to_string();
        assert!(error.contains("main@ip0"), "{error}");
        assert!(
            error.contains("targets outside the instruction stream"),
            "{error}"
        );

        let child = make_function(layout, &outside);
        let chunk = make_chunk_with_tables(layout, Some(b"x"), &[], &[], &[child], &[0]);
        let error = decode(&chunk)
            .expect_err("nested functions are checked as well")
            .to_string();
        assert!(error.contains("main.kproto[0]@ip0"), "{error}");

        // Landing on the final `OP_END` is the last valid target.
        let inside = [
            op(Opcode::PushNilJump),
            s(Opcode::PushInt, 1),
            op(Opcode::End),
        ];
        decode(&make_chunk(layout, Some(b"x"), &[], &inside))
            .expect("a skip inside the function should decode");
    }

    #[test]
    fn rejects_main_function_with_parameters() {
        let function = |num_params, is_vararg, protos| FunctionFixture {
            num_params,
            is_vararg,
            max_stack: 3,
            strings: &[],
            locals: &[],
            protos,
            instructions: vec![op(Opcode::End)],
        };

        for (num_params, is_vararg, found) in [
            (1, false, "found 1 fixed parameters"),
            (0, true, "found 0 fixed parameters and varargs"),
            (2, true, "found 2 fixed parameters and varargs"),
        ] {
            let error = decode(&function(num_params, is_vararg, vec![]).chunk())
                .expect_err("a main function with parameters must fail")
                .to_string();
            assert!(error.contains("main function"), "{error}");
            assert!(error.contains(found), "{error}");
        }

        // Only the main function is restricted.
        let nested = function(0, false, vec![function(2, true, vec![])]);
        let proto = decode(&nested.chunk()).expect("nested parameters should decode");
        assert_eq!(proto.nested()[0].num_params, 2);
        assert!(proto.nested()[0].is_vararg);
    }

    #[test]
    fn rejects_non_end_terminator() {
        let missing_end = make_chunk(
            Layout::new(Endian::Little, 4, 4, 4, 8),
            Some(b"x"),
            &[],
            &[6],
        );
        let error = decode(&missing_end).expect_err("OP_END must terminate code");
        assert!(error.to_string().contains("does not end with OP_END"));
    }

    #[test]
    fn reports_number_type_from_header() {
        let chunk = make_chunk(
            Layout::new(Endian::Little, 2, 2, 2, 4),
            Some(b"x"),
            &[1.25],
            &[0],
        );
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
            .read_function("main", DEFAULT_MAX_PROTO_DEPTH + 1)
            .expect_err("excessive nesting must fail");

        assert!(error.to_string().contains("prototype nesting exceeds"));
    }
}
