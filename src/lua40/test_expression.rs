//! End-to-end tests for expressions, table operations and simple statements.
//!
//! Covers constants, operators, names, strings in any encoding, table reads,
//! writes and constructors, method calls, and the errors for bytecode that
//! uses the operand stack in a way that no expression does.

use super::decoder::Opcode;
use super::test_support::{
    ab, decompile, make_chunk, make_chunk_with_tables, make_table_chunk, op, s, u, FunctionFixture,
    Layout,
};
use crate::reader::Endian;

#[test]
fn parses_and_formats_arithmetic_assignments_and_returns() {
    let chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"expressions"),
        &[b"answer"],
        &[],
        &[],
        &[
            s(Opcode::PushInt, 5),
            s(Opcode::PushInt, 7),
            op(Opcode::Add),
            u(Opcode::SetGlobal, 0),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 3),
            op(Opcode::Add),
            u(Opcode::Return, 0),
            0,
        ],
    );

    assert_eq!(
        decompile(&chunk).expect("supported expression sequence"),
        "answer = (5 + 7)\nreturn (2 + 3)\n"
    );
}

#[test]
fn parses_local_declarations_global_calls_and_nil() {
    let local_chunk = make_chunk(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"statements"),
        &[],
        &[
            s(Opcode::PushInt, 9),
            u(Opcode::SetLocal, 0),
            u(Opcode::GetLocal, 0),
            u(Opcode::Return, 1),
            0,
        ],
    );
    let call_and_nil_chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"calls"),
        &[b"print", b"empty"],
        &[],
        &[],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::Call, 0, 0),
            u(Opcode::PushNil, 1),
            u(Opcode::SetGlobal, 1),
            0,
        ],
    );

    assert_eq!(
        decompile(&local_chunk).expect("supported local sequence"),
        "local a = 9\nreturn a\n"
    );
    assert_eq!(
        decompile(&call_and_nil_chunk).expect("supported call sequence"),
        "print(1)\nempty = nil\n"
    );
}

#[test]
fn parses_numeric_string_unary_and_all_binary_operator_expressions() {
    let strings = [
        b"sub".as_slice(),
        b"mult".as_slice(),
        b"div".as_slice(),
        b"pow".as_slice(),
        b"addi".as_slice(),
        b"minus".as_slice(),
        b"not_value".as_slice(),
        b"number".as_slice(),
        b"negative_number".as_slice(),
        b"concat".as_slice(),
        b"text".as_slice(),
        b"left".as_slice(),
        b"right".as_slice(),
        b"quoted\"\\\n".as_slice(),
    ];
    let mut instructions = Vec::new();
    for (opcode, global_id) in [
        (Opcode::Sub, 0),
        (Opcode::Mult, 1),
        (Opcode::Div, 2),
        (Opcode::Pow, 3),
    ] {
        instructions.extend([
            s(Opcode::PushInt, 8),
            s(Opcode::PushInt, 2),
            op(opcode),
            u(Opcode::SetGlobal, global_id),
        ]);
    }
    instructions.extend([
        s(Opcode::PushInt, 8),
        s(Opcode::AddI, 2),
        u(Opcode::SetGlobal, 4),
        s(Opcode::PushInt, 4),
        op(Opcode::Minus),
        u(Opcode::SetGlobal, 5),
        u(Opcode::PushNil, 1),
        op(Opcode::Not),
        u(Opcode::SetGlobal, 6),
        u(Opcode::PushNum, 0),
        u(Opcode::SetGlobal, 7),
        u(Opcode::PushNegNum, 1),
        u(Opcode::SetGlobal, 8),
        u(Opcode::PushString, 11),
        u(Opcode::PushString, 12),
        u(Opcode::Concat, 2),
        u(Opcode::SetGlobal, 9),
        u(Opcode::PushString, 13),
        u(Opcode::SetGlobal, 10),
        0,
    ]);
    let chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"operators"),
        &strings,
        &[2.5, 3.5],
        &[],
        &instructions,
    );

    assert_eq!(
        decompile(&chunk).expect("supported literal and operator sequence"),
        concat!(
            "sub = (8 - 2)\n",
            "mult = (8 * 2)\n",
            "div = (8 / 2)\n",
            "pow = (8 ^ 2)\n",
            "addi = (8 + 2)\n",
            "minus = (-4)\n",
            "not_value = (not nil)\n",
            "number = 2.5\n",
            "negative_number = -3.5\n",
            "concat = (\"left\" .. \"right\")\n",
            "text = \"quoted\\\"\\\\\\n\"\n",
        )
    );
}

#[test]
fn writes_concat_chains_right_nested() {
    // s = a .. b .. c
    // s = (a .. b) .. c
    //
    // `luaK_code2` merges an OP_CONCAT into the OP_CONCAT just before it,
    // so the first is one OP_CONCAT 3, while the second pushes `c`
    // between two OP_CONCAT 2. Right-nesting the first recompiles it to
    // OP_CONCAT 3; left-nesting would not.
    let chunk = FunctionFixture {
        num_params: 0,
        is_vararg: false,
        max_stack: 3,
        strings: &["s", "a", "b", "c"],
        locals: &[],
        protos: vec![],
        instructions: vec![
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            u(Opcode::GetGlobal, 3),
            u(Opcode::Concat, 3),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            u(Opcode::Concat, 2),
            u(Opcode::GetGlobal, 3),
            u(Opcode::Concat, 2),
            u(Opcode::SetGlobal, 0),
            0,
        ],
    }
    .chunk();
    assert_eq!(
        decompile(&chunk).expect("concat chains should parse"),
        "s = (a .. (b .. c))\ns = ((a .. b) .. c)\n"
    );
}

#[test]
fn reports_operand_stack_underflow_and_overflow_with_instruction_context() {
    let underflow = make_chunk(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"underflow"),
        &[],
        &[op(Opcode::Add), 0],
    );
    let error = decompile(&underflow).expect_err("binary operator must underflow");
    assert!(error.contains("\"underflow\"@ip0"), "{error}");
    assert!(error.contains("operand stack underflow"), "{error}");

    let overflow = make_chunk(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"overflow"),
        &[],
        &[
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 3),
            0,
        ],
    );
    let error = decompile(&overflow).expect_err("third value exceeds maximum stack");
    assert!(error.contains("\"overflow\"@ip2"), "{error}");
    assert!(error.contains("operand stack limit exceeded"), "{error}");
}

#[test]
fn keeps_the_bytes_of_strings_in_any_encoding() {
    // In Latin-1: s = "caf\xe9" .. "1\xff2"
    // In UTF-8:   s = "caf\xc3\xa9" .. "\xc2\x852"
    // Then:       s = t["caf\xe9"] .. "\0001"
    //
    // Bytes that are not UTF-8 are escaped, and so are both bytes of
    // U+0085, a control character. The source name is not UTF-8 either.
    let chunk = make_table_chunk(
        b"\xff.lua",
        &[
            b"s",
            b"caf\xe9",
            b"1\xff2",
            b"caf\xc3\xa9",
            b"\xc2\x852",
            b"t",
            b"\x001",
        ],
        &[
            u(Opcode::PushString, 1),
            u(Opcode::PushString, 2),
            u(Opcode::Concat, 2),
            u(Opcode::SetGlobal, 0),
            u(Opcode::PushString, 3),
            u(Opcode::PushString, 4),
            u(Opcode::Concat, 2),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 5),
            u(Opcode::GetDotted, 1),
            u(Opcode::PushString, 6),
            u(Opcode::Concat, 2),
            u(Opcode::SetGlobal, 0),
            0,
        ],
    );
    assert_eq!(
        decompile(&chunk).expect("strings in any encoding should decompile"),
        concat!(
            "s = (\"caf\\233\" .. \"1\\2552\")\n",
            "s = (\"caf\u{e9}\" .. \"\\194\\1332\")\n",
            "s = (t[\"caf\\233\"] .. \"\\0001\")\n",
        )
    );
}

#[test]
fn rejects_names_that_are_not_utf8() {
    // A global is written bare, so its name cannot be escaped.
    let chunk = make_table_chunk(
        b"names",
        &[b"caf\xe9"],
        &[u(Opcode::GetGlobal, 0), u(Opcode::SetGlobal, 0), 0],
    );
    let error = decompile(&chunk).expect_err("the global has no source form");
    assert!(error.contains(r#"name "caf\xe9" is not UTF-8"#), "{error}");
}

#[test]
fn parenthesizes_negative_numbers_next_to_tighter_operators() {
    // x = (-2) ^ 2
    // x = (-2.5) ^ -2
    // x = -(-2.5)
    // x = -2 * 3
    //
    // The compiler folds the minus into each constant. Without the
    // parentheses, the first two would negate the power, and the third
    // would start a comment.
    let chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"negative"),
        &[b"x"],
        &[2.5],
        &[],
        &[
            s(Opcode::PushInt, -2),
            s(Opcode::PushInt, 2),
            op(Opcode::Pow),
            u(Opcode::SetGlobal, 0),
            u(Opcode::PushNegNum, 0),
            s(Opcode::PushInt, -2),
            op(Opcode::Pow),
            u(Opcode::SetGlobal, 0),
            u(Opcode::PushNegNum, 0),
            op(Opcode::Minus),
            u(Opcode::SetGlobal, 0),
            s(Opcode::PushInt, -2),
            s(Opcode::PushInt, 3),
            op(Opcode::Mult),
            u(Opcode::SetGlobal, 0),
            0,
        ],
    );
    assert_eq!(
        decompile(&chunk).expect("negative operands should decompile"),
        "x = ((-2) ^ 2)\nx = ((-2.5) ^ -2)\nx = (-(-2.5))\nx = (-2 * 3)\n"
    );
}

#[test]
fn parses_dotted_indexed_and_computed_table_reads() {
    // local i = 1
    // a = t.name
    // b = t["not a name"]
    // c = t["end"]
    // d = t[2]
    // e = t[i]
    // f = t.x.y
    // g = fn().z
    let strings: [&[u8]; 14] = [
        b"t",
        b"name",
        b"not a name",
        b"end",
        b"x",
        b"y",
        b"fn",
        b"z",
        b"a",
        b"b",
        b"c",
        b"d",
        b"e",
        b"f",
    ];
    let strings_with_g = [&strings[..], &[b"g".as_slice()]].concat();
    let chunk = make_table_chunk(
        b"reads",
        &strings_with_g,
        &[
            s(Opcode::PushInt, 1),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetDotted, 1),
            u(Opcode::SetGlobal, 8),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetDotted, 2),
            u(Opcode::SetGlobal, 9),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetDotted, 3),
            u(Opcode::SetGlobal, 10),
            // OP_GETTABLE: `t 2 -> t[2]`.
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 2),
            op(Opcode::GetTable),
            u(Opcode::SetGlobal, 11),
            // OP_GETINDEXED reads its key from local slot 0.
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetIndexed, 0),
            u(Opcode::SetGlobal, 12),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetDotted, 4),
            u(Opcode::GetDotted, 5),
            u(Opcode::SetGlobal, 13),
            u(Opcode::GetGlobal, 6),
            ab(Opcode::Call, 1, 1),
            u(Opcode::GetDotted, 7),
            u(Opcode::SetGlobal, 14),
            0,
        ],
    );

    assert_eq!(
        decompile(&chunk).expect("table reads should parse"),
        // The local is not named `a`, which would hide the global `a`.
        concat!(
            "local h = 1\n",
            "a = t.name\n",
            "b = t[\"not a name\"]\n",
            "c = t[\"end\"]\n",
            "d = t[2]\n",
            "e = t[h]\n",
            "f = t.x.y\n",
            "g = fn().z\n",
        )
    );
}

#[test]
fn parses_table_writes_and_merged_pops() {
    // do
    //     local v = 7
    //     t.x = v          -- OP_SETTABLE 3 3
    //     t[v] = t.x       -- OP_SETTABLE 3 4: merges the POP of local `v`
    // end
    // return
    let chunk = make_table_chunk(
        b"writes",
        &[b"t", b"x"],
        &[
            s(Opcode::PushInt, 7),
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            u(Opcode::GetLocal, 0),
            ab(Opcode::SetTable, 3, 3),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetLocal, 0),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetDotted, 1),
            ab(Opcode::SetTable, 3, 4),
            u(Opcode::Return, 0),
            0,
        ],
    );

    // At function level, only a `do ... end` block pops its locals.
    assert_eq!(
        decompile(&chunk).expect("table writes should parse"),
        "do\n    local a = 7\n    t.x = a\n    t[a] = t.x\nend\nreturn\n"
    );
}

#[test]
fn rejects_unsupported_and_malformed_table_writes() {
    // A malformed `t.x, y = 1, 2`. The compiler stores `t.x` last, with
    // OP_SETTABLE 3 3 removing the table and key too; OP_SETTABLE 4 1
    // would leave them on the stack.
    let multiple = make_table_chunk(
        b"multiple",
        &[b"t", b"x", b"y"],
        &[
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 2),
            ab(Opcode::SetTable, 4, 1),
            0,
        ],
    );
    let error = decompile(&multiple).expect_err("malformed assignment is rejected");
    assert!(error.contains("\"multiple\"@ip4"), "{error}");
    assert!(
        error.contains("SETTABLE A=4 B=1 at ip5 does not store target 1"),
        "{error}"
    );

    let short_pop = make_table_chunk(
        b"short-pop",
        &[b"t"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            ab(Opcode::SetTable, 3, 2),
            0,
        ],
    );
    let error = decompile(&short_pop).expect_err("SETTABLE must pop its operands");
    assert!(
        error.contains("must pop its table, key and value"),
        "{error}"
    );

    let underflow = make_table_chunk(
        b"underflow",
        &[b"t"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetTable, 3, 3),
            0,
        ],
    );
    let error = decompile(&underflow).expect_err("SETTABLE needs three operands");
    assert!(error.contains("\"underflow\"@ip2"), "{error}");
    assert!(error.contains("operand stack underflow"), "{error}");
}

#[test]
fn parses_list_map_and_mixed_constructors_in_field_order() {
    // empty = {}
    // list = {1, "two", nil}
    // map = {b = 1, ["not name"] = 2, [3] = 4, a = 5}
    // mixed = {1, 2; k = 3}
    // flipped = {k = 3; 1}
    // nested = {{1}; k = {j = 2}}
    let chunk = make_table_chunk(
        b"constructors",
        &[
            b"empty",
            b"list",
            b"two",
            b"map",
            b"b",
            b"not name",
            b"a",
            b"mixed",
            b"k",
            b"flipped",
            b"nested",
            b"j",
        ],
        &[
            u(Opcode::CreateTable, 0),
            u(Opcode::SetGlobal, 0),
            // OP_SETLIST 0 3: `t v1 v2 v3 -> t`.
            u(Opcode::CreateTable, 3),
            s(Opcode::PushInt, 1),
            u(Opcode::PushString, 2),
            u(Opcode::PushNil, 1),
            ab(Opcode::SetList, 0, 3),
            u(Opcode::SetGlobal, 1),
            // OP_SETMAP 4: `t k1 v1 .. k4 v4 -> t`.
            u(Opcode::CreateTable, 4),
            u(Opcode::PushString, 4),
            s(Opcode::PushInt, 1),
            u(Opcode::PushString, 5),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 3),
            s(Opcode::PushInt, 4),
            u(Opcode::PushString, 6),
            s(Opcode::PushInt, 5),
            u(Opcode::SetMap, 4),
            u(Opcode::SetGlobal, 3),
            u(Opcode::CreateTable, 3),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            ab(Opcode::SetList, 0, 2),
            u(Opcode::PushString, 8),
            s(Opcode::PushInt, 3),
            u(Opcode::SetMap, 1),
            u(Opcode::SetGlobal, 7),
            u(Opcode::CreateTable, 2),
            u(Opcode::PushString, 8),
            s(Opcode::PushInt, 3),
            u(Opcode::SetMap, 1),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetList, 0, 1),
            u(Opcode::SetGlobal, 9),
            u(Opcode::CreateTable, 2),
            u(Opcode::CreateTable, 1),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetList, 0, 1),
            ab(Opcode::SetList, 0, 1),
            u(Opcode::PushString, 8),
            u(Opcode::CreateTable, 1),
            u(Opcode::PushString, 11),
            s(Opcode::PushInt, 2),
            u(Opcode::SetMap, 1),
            u(Opcode::SetMap, 1),
            u(Opcode::SetGlobal, 10),
            0,
        ],
    );

    assert_eq!(
        decompile(&chunk).expect("constructors should parse"),
        concat!(
            "empty = {}\n",
            "list = {1, \"two\", nil}\n",
            "map = {b = 1, [\"not name\"] = 2, [3] = 4, a = 5}\n",
            "mixed = {1, 2; k = 3}\n",
            "flipped = {k = 3; 1}\n",
            "nested = {{1}; k = {j = 2}}\n",
        )
    );
}

#[test]
fn parses_constructors_as_assigned_values_call_arguments_and_locals() {
    // t.config = {speed = 2}
    // register({1})
    // local l = {}
    // l.n = 1
    let chunk = make_table_chunk(
        b"constructor-uses",
        &[b"t", b"config", b"speed", b"register", b"n"],
        &[
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            u(Opcode::CreateTable, 1),
            u(Opcode::PushString, 2),
            s(Opcode::PushInt, 2),
            u(Opcode::SetMap, 1),
            ab(Opcode::SetTable, 3, 3),
            u(Opcode::GetGlobal, 3),
            u(Opcode::CreateTable, 1),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetList, 0, 1),
            ab(Opcode::Call, 0, 0),
            u(Opcode::CreateTable, 0),
            u(Opcode::GetLocal, 0),
            u(Opcode::PushString, 4),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetTable, 3, 3),
            0,
        ],
    );

    assert_eq!(
        decompile(&chunk).expect("constructor uses should parse"),
        concat!(
            "t.config = {speed = 2}\n",
            "register({1})\n",
            "local a = {}\n",
            "a.n = 1\n",
        )
    );
}

#[test]
fn parses_constructors_split_across_flushes() {
    // list = {1, 2, ..., 63}: OP_SETLIST 0 62 stores 1..62, then
    // OP_SETLIST 1 1 stores index 63 (LFIELDS_PER_FLUSH is 62).
    let mut instructions = vec![u(Opcode::CreateTable, 63)];
    for value in 1..=62 {
        instructions.push(s(Opcode::PushInt, value));
    }
    instructions.push(ab(Opcode::SetList, 0, 62));
    instructions.push(s(Opcode::PushInt, 63));
    instructions.push(ab(Opcode::SetList, 1, 1));
    instructions.push(u(Opcode::SetGlobal, 0));
    // map = {[1] = 1, ..., [32] = 32}: OP_SETMAP 31, then OP_SETMAP 1.
    instructions.push(u(Opcode::CreateTable, 32));
    for value in 1..=31 {
        instructions.push(s(Opcode::PushInt, value));
        instructions.push(s(Opcode::PushInt, value));
    }
    instructions.push(u(Opcode::SetMap, 31));
    instructions.push(s(Opcode::PushInt, 32));
    instructions.push(s(Opcode::PushInt, 32));
    instructions.push(u(Opcode::SetMap, 1));
    instructions.push(u(Opcode::SetGlobal, 1));
    instructions.push(0);
    let chunk = make_table_chunk(b"flushes", &[b"list", b"map"], &instructions);

    let list = (1..=63)
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let map = (1..=32)
        .map(|value| format!("[{value}] = {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        decompile(&chunk).expect("flushed constructors should parse"),
        format!("list = {{{list}}}\nmap = {{{map}}}\n")
    );
}

#[test]
fn rejects_inconsistent_constructors() {
    let cases: [(&[u8], &[u64], &str); 6] = [
        (
            b"too-few",
            &[
                u(Opcode::CreateTable, 2),
                s(Opcode::PushInt, 1),
                ab(Opcode::SetList, 0, 1),
                u(Opcode::SetGlobal, 0),
                0,
            ],
            "declares 2 fields but stores 1",
        ),
        (
            b"too-many",
            &[
                u(Opcode::CreateTable, 1),
                s(Opcode::PushInt, 1),
                s(Opcode::PushInt, 2),
                ab(Opcode::SetList, 0, 2),
                0,
            ],
            "more than its 1 declared fields",
        ),
        (
            b"not-a-table",
            &[
                u(Opcode::GetGlobal, 0),
                s(Opcode::PushInt, 1),
                ab(Opcode::SetList, 0, 1),
                0,
            ],
            "SETLIST target is not a table",
        ),
        (
            b"block-index",
            &[
                u(Opcode::CreateTable, 1),
                s(Opcode::PushInt, 1),
                ab(Opcode::SetList, 1, 1),
                0,
            ],
            "stores from index 63 but the constructor has 0 positional fields",
        ),
        (
            b"three-parts",
            &[
                u(Opcode::CreateTable, 3),
                u(Opcode::PushString, 0),
                s(Opcode::PushInt, 1),
                u(Opcode::SetMap, 1),
                s(Opcode::PushInt, 2),
                ab(Opcode::SetList, 0, 1),
                u(Opcode::PushString, 0),
                s(Opcode::PushInt, 3),
                u(Opcode::SetMap, 1),
                0,
            ],
            "more than one positional and one named part",
        ),
        (
            b"map-underflow",
            &[
                u(Opcode::CreateTable, 1),
                u(Opcode::PushString, 0),
                u(Opcode::SetMap, 1),
                0,
            ],
            "operand stack underflow",
        ),
    ];

    for (source, instructions, expected) in cases {
        let chunk = make_table_chunk(source, &[b"g"], instructions);
        let error = decompile(&chunk).expect_err("inconsistent constructor must fail");
        assert!(error.contains(expected), "{error}");
        assert!(
            error.contains(&format!("{:?}@ip", String::from_utf8_lossy(source))),
            "error must identify the instruction: {error}"
        );
    }
}

#[test]
fn parses_method_calls_from_push_self() {
    // obj:move(1)
    // result = a.b:get()
    // return obj:done()
    let chunk = make_table_chunk(
        b"methods",
        &[b"obj", b"move", b"result", b"a", b"b", b"get", b"done"],
        &[
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushSelf, 1),
            s(Opcode::PushInt, 1),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 3),
            u(Opcode::GetDotted, 4),
            u(Opcode::PushSelf, 5),
            ab(Opcode::Call, 0, 1),
            u(Opcode::SetGlobal, 2),
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushSelf, 6),
            ab(Opcode::TailCall, 0, 0),
            0,
        ],
    );
    assert_eq!(
        decompile(&chunk).expect("method calls should parse"),
        "obj:move(1)\nresult = a.b:get()\nreturn obj:done()\n"
    );

    // x = obj.m   -- not valid bytecode: OP_PUSHSELF value used as data.
    let misuse = make_table_chunk(
        b"self-misuse",
        &[b"obj", b"m", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushSelf, 1),
            u(Opcode::SetGlobal, 2),
            0,
        ],
    );
    let error = decompile(&misuse).expect_err("PUSHSELF slots belong to a call");
    assert!(error.contains("used outside a call"), "{error}");
}

#[test]
fn assigns_to_undeclared_stack_locals_before_table_writes() {
    // local x          -- OP_PUSHNIL 1 leaves `x` on the stack, undeclared
    // x = f()          -- OP_SETLOCAL 0 stores into that slot
    // x.n = 1
    let chunk = make_table_chunk(
        b"declared-later",
        &[b"f", b"n"],
        &[
            u(Opcode::PushNil, 1),
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 1, 1),
            u(Opcode::SetLocal, 0),
            u(Opcode::GetLocal, 0),
            u(Opcode::PushString, 1),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetTable, 3, 3),
            0,
        ],
    );
    assert_eq!(
        decompile(&chunk).expect("assignment to an undeclared local should parse"),
        "local a = nil
a = f()
a.n = 1
"
    );

    let skipped = make_table_chunk(
        b"skipped",
        &[],
        &[s(Opcode::PushInt, 1), u(Opcode::SetLocal, 3), 0],
    );
    let error = decompile(&skipped).expect_err("slot 3 is neither active nor on the stack");
    assert!(error.contains("skips active locals ending at 0"), "{error}");
}

#[test]
fn rejects_indexing_expressions_without_lua_40_syntax() {
    // ("text").len has no Lua 4.0 source form: only names, fields and
    // call results can be indexed.
    let chunk = make_table_chunk(
        b"literal-index",
        &[b"text", b"len", b"x"],
        &[
            u(Opcode::PushString, 0),
            u(Opcode::GetDotted, 1),
            u(Opcode::SetGlobal, 2),
            0,
        ],
    );
    let error = decompile(&chunk).expect_err("literal cannot be indexed");
    assert!(error.contains("can only call or index"), "{error}");
}
