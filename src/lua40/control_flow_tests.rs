//! End-to-end tests for control-flow reconstruction.
//!
//! Each valid fixture is the main function that the reference Lua 4.0
//! compiler (`luac -s`) produces for the Lua source quoted in its test, and
//! each test checks that decompiling it gives that source back. Recompiling
//! the expected output reproduces the fixture's bytecode. The invalid
//! fixtures are hand-written variations that no compiler produces.

use super::decoder::tests::{decompile, make_frame_chunk};
use super::decoder::Opcode;

/// Excess applied to signed `S` arguments (`MAXARG_S` for 32-bit
/// instructions with a 6-bit opcode).
const MAX_ARG_S: i64 = (1 << 25) - 1;

/// Instruction with no argument.
pub(super) fn op(opcode: Opcode) -> u64 {
    opcode as u64
}

/// Instruction with an unsigned `U` argument.
pub(super) fn u(opcode: Opcode, value: u32) -> u64 {
    opcode as u64 | (u64::from(value) << 6)
}

/// Instruction with a signed `S` argument, such as a jump offset relative to
/// the next instruction.
pub(super) fn s(opcode: Opcode, value: i32) -> u64 {
    let biased = u64::try_from(i64::from(value) + MAX_ARG_S).expect("argument in range");
    opcode as u64 | (biased << 6)
}

/// Instruction with `A` and `B` arguments.
pub(super) fn ab(opcode: Opcode, a: u32, b: u32) -> u64 {
    opcode as u64 | (u64::from(b) << 6) | (u64::from(a) << 15)
}

fn decompile_frame(max_stack: u32, strings: &[&[u8]], instructions: &[u64]) -> String {
    decompile(&make_frame_chunk(0, max_stack, strings, instructions))
        .unwrap_or_else(|error| panic!("fixture should decompile: {error}"))
}

fn decompile_error(max_stack: u32, strings: &[&[u8]], instructions: &[u64]) -> String {
    match decompile(&make_frame_chunk(0, max_stack, strings, instructions)) {
        Ok(source) => panic!("fixture should be rejected, got:\n{source}"),
        Err(error) => error,
    }
}

#[test]
fn reconstructs_if_elseif_else_chains() {
    // if a then x = 1 elseif b then x = 2 else x = 3 end
    //
    // Each branch but the last ends with a jump past the whole statement;
    // the false exit of each test is the start of the next clause.
    let source = decompile_frame(
        2,
        &[b"a", b"x", b"b"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 3),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 1),
            s(Opcode::Jump, 7),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, 3),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 1),
            s(Opcode::Jump, 2),
            s(Opcode::PushInt, 3),
            u(Opcode::SetGlobal, 1),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if a then\n",
            "    x = 1\n",
            "elseif b then\n",
            "    x = 2\n",
            "else\n",
            "    x = 3\n",
            "end\n",
        )
    );
}

#[test]
fn resolves_nested_if_exits_threaded_through_else_jumps() {
    // if a then if b then x = 1 end else x = 2 end
    //
    // The inner `if` ends on the outer escape jump at ip6, so the compiler
    // threads its false exit (ip3) to the end of the whole statement, ip9.
    let source = decompile_frame(
        2,
        &[b"a", b"b", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 5),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 5),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 2),
            s(Opcode::Jump, 2),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 2),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if a then\n",
            "    if b then\n",
            "        x = 1\n",
            "    end\n",
            "else\n",
            "    x = 2\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_short_circuit_and_negated_conditions() {
    // if a and b or c then x = 1 end
    // if not a then x = 2 end
    //
    // `a` jumps to `c` when false, `b` jumps to the body when true, and `c`
    // jumps past the body when false. `not a` is a jump on true.
    let source = decompile_frame(
        2,
        &[b"a", b"b", b"c", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 2),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpTrue, 2),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, 2),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 3),
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpTrue, 2),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 3),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if (a and b) or c then\n",
            "    x = 1\n",
            "end\n",
            "if (not a) then\n",
            "    x = 2\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_short_circuit_and_comparison_values() {
    // x = a and b
    // y = a or b
    // z = a < b
    // w = not a or not b
    //
    // `and`/`or` keep their tested value with JMPONF/JMPONT. A comparison
    // becomes a value through `PUSHNILJMP; PUSHINT 1`. `not a` jumps to the
    // `1` without a value, so the trailing `not b` is followed by a jump
    // over a dead `POP 1` and that pair.
    let source = decompile_frame(
        2,
        &[b"x", b"a", b"b", b"y", b"z", b"w"],
        &[
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpOnFalse, 1),
            u(Opcode::GetGlobal, 2),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpOnTrue, 1),
            u(Opcode::GetGlobal, 2),
            u(Opcode::SetGlobal, 3),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpLt, 1),
            op(Opcode::PushNilJump),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 4),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 5),
            u(Opcode::GetGlobal, 2),
            op(Opcode::Not),
            s(Opcode::Jump, 3),
            u(Opcode::Pop, 1),
            op(Opcode::PushNilJump),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 5),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "x = (a and b)\n",
            "y = (a or b)\n",
            "z = (a < b)\n",
            "w = ((not a) or (not b))\n",
        )
    );
}

#[test]
fn keeps_double_negations() {
    // x = not not a or b
    //
    // Only the inner `not` is an OP_NOT. The outer one is encoded in the
    // OP_JMPF at ip2, which produces `1` rather than the value of `a`.
    let source = decompile_frame(
        1,
        &[b"x", b"a", b"b"],
        &[
            u(Opcode::GetGlobal, 1),
            op(Opcode::Not),
            s(Opcode::JumpFalse, 4),
            u(Opcode::GetGlobal, 2),
            s(Opcode::Jump, 3),
            u(Opcode::Pop, 1),
            op(Opcode::PushNilJump),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(source, "x = ((not (not a)) or b)\n");

    // if not not a then b() end
    let source = decompile_frame(
        1,
        &[b"a", b"b"],
        &[
            u(Opcode::GetGlobal, 0),
            op(Opcode::Not),
            s(Opcode::JumpTrue, 2),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(source, "if (not (not a)) then\n    b()\nend\n");
}

#[test]
fn reconstructs_values_that_mix_and_with_or() {
    // x = a and b or c
    // y = a < b and c or d
    //
    // The `or` discards a false `a` or comparison, so those jump to the last
    // operand without keeping a value (JMPF, JMPGE), while the operand
    // before the `or` keeps its value with JMPONT.
    let source = decompile_frame(
        2,
        &[b"x", b"a", b"b", b"c", b"y", b"d"],
        &[
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 2),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpOnTrue, 1),
            u(Opcode::GetGlobal, 3),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpGe, 2),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpOnTrue, 1),
            u(Opcode::GetGlobal, 5),
            u(Opcode::SetGlobal, 4),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!("x = ((a and b) or c)\n", "y = (((a < b) and c) or d)\n")
    );
}

#[test]
fn reconstructs_while_loops_with_conditions_and_backward_exits() {
    // while a < 10 do a = a + 1 end
    // while a do if b then x = 1 end end
    //
    // The inner `if` ends on the loop's backward jump, so its false exit is
    // threaded back to the loop head: a backward conditional jump (ip9).
    let source = decompile_frame(
        2,
        &[b"a", b"b", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 10),
            s(Opcode::JumpGe, 4),
            u(Opcode::GetGlobal, 0),
            s(Opcode::AddI, 1),
            u(Opcode::SetGlobal, 0),
            s(Opcode::Jump, -7),
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 5),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, -4),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 2),
            s(Opcode::Jump, -7),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a < 10 do\n",
            "    a = (a + 1)\n",
            "end\n",
            "while a do\n",
            "    if b then\n",
            "        x = 1\n",
            "    end\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_infinite_loops_and_breaks() {
    // while 1 do if a then break end a = a + 1 end
    //
    // The compiler drops the test of the constant condition, leaving only
    // the backward jump. `break` jumps to the instruction after it.
    let source = decompile_frame(
        2,
        &[b"a"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 1),
            s(Opcode::Jump, 4),
            u(Opcode::GetGlobal, 0),
            s(Opcode::AddI, 1),
            u(Opcode::SetGlobal, 0),
            s(Opcode::Jump, -7),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while 1 do\n",
            "    if a then\n",
            "        break\n",
            "    end\n",
            "    a = (a + 1)\n",
            "end\n",
        )
    );
}

#[test]
fn keeps_block_locals_across_break_stack_adjustments() {
    // while a do local t = b if t then break end end
    //
    // `break` pops the loop body's local (ip5) before jumping, and pushes a
    // dead `nil` (ip7) to restore the compiler's stack count. The local is
    // named `c` because `a` and `b` are globals of the chunk.
    let source = decompile_frame(
        2,
        &[b"a", b"b"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 8),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetLocal, 0),
            s(Opcode::JumpFalse, 3),
            u(Opcode::Pop, 1),
            s(Opcode::Jump, 3),
            u(Opcode::PushNil, 1),
            u(Opcode::Pop, 1),
            s(Opcode::Jump, -10),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    local c = b\n",
            "    if c then\n",
            "        break\n",
            "    end\n",
            "end\n",
        )
    );
}

#[test]
fn separates_break_pops_merged_into_table_stores() {
    // while a do local t = b if t then t.x = 1 break end t.x = 2 end
    //
    // The compiler merges the `OP_POP 1` of the `break` into the store at
    // ip8 (B=4), so only the jump and the dead `nil` after it show that the
    // local stays active. The store at ip14 takes the pop at the end of the
    // loop body, where the local does go out of scope.
    let source = decompile_frame(
        4,
        &[b"a", b"b", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 14),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetLocal, 0),
            s(Opcode::JumpFalse, 6),
            u(Opcode::GetLocal, 0),
            u(Opcode::PushString, 2),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetTable, 3, 4),
            s(Opcode::Jump, 6),
            u(Opcode::PushNil, 1),
            u(Opcode::GetLocal, 0),
            u(Opcode::PushString, 2),
            s(Opcode::PushInt, 2),
            ab(Opcode::SetTable, 3, 4),
            s(Opcode::Jump, -16),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    local c = b\n",
            "    if c then\n",
            "        c.x = 1\n",
            "        break\n",
            "    end\n",
            "    c.x = 2\n",
            "end\n",
        )
    );
}

#[test]
fn separates_block_and_break_pops_merged_into_one_store() {
    // for k, v in t do do local x = 1 t.x = x end break end
    //
    // The store at ip6 takes the pop of the block (1) and that of the
    // `break`, which leaves the three loop locals (3), so B=7. The dead
    // `OP_PUSHNIL 3` shows how many belong to the `break`.
    let source = decompile_frame(
        7,
        &[b"t", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::LForPrep, 8),
            s(Opcode::PushInt, 1),
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            u(Opcode::GetLocal, 3),
            ab(Opcode::SetTable, 3, 7),
            s(Opcode::Jump, 2),
            u(Opcode::PushNil, 3),
            s(Opcode::LForLoop, -8),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "for a, b in t do\n",
            "    do\n",
            "        local c = 1\n",
            "        t.x = c\n",
            "    end\n",
            "    break\n",
            "end\n",
        )
    );
}

#[test]
fn separates_break_pops_merged_into_multiple_assignments() {
    // while a do local t = b if t then t.x, a = 1, 2 break end end
    //
    // The store at ip10 already pops its value and the target's table and
    // key (B=3), and the `break` adds one more (B=4).
    let source = decompile_frame(
        5,
        &[b"a", b"b", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 13),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetLocal, 0),
            s(Opcode::JumpFalse, 8),
            u(Opcode::GetLocal, 0),
            u(Opcode::PushString, 2),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 0),
            ab(Opcode::SetTable, 3, 4),
            s(Opcode::Jump, 3),
            u(Opcode::PushNil, 1),
            u(Opcode::Pop, 1),
            s(Opcode::Jump, -15),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    local c = b\n",
            "    if c then\n",
            "        c.x, a = 1, 2\n",
            "        break\n",
            "    end\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_repeat_until_loops() {
    // repeat a = a + 1 until a > 10
    //
    // The condition jumps back to the loop head when it is false.
    let source = decompile_frame(
        2,
        &[b"a"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::AddI, 1),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 10),
            s(Opcode::JumpLe, -6),
            op(Opcode::End),
        ],
    );
    assert_eq!(source, "repeat\n    a = (a + 1)\nuntil a > 10\n");
}

#[test]
fn resolves_true_exits_threaded_through_the_body() {
    // if z then repeat f() until a or b else g() end
    //
    // When `a` is true, the loop exits to ip8. That is the OP_JMP over the
    // `else` block, so the jump at ip5 goes straight to its target, ip11.
    let source = decompile_frame(
        1,
        &[b"z", b"f", b"a", b"b", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 7),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpTrue, 5),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -6),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 4),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if z then\n",
            "    repeat\n",
            "        f()\n",
            "    until a or b\n",
            "else\n",
            "    g()\n",
            "end\n",
        )
    );

    // while 1 do f() if a or b then break end g() end
    //
    // The body of the `if` is the OP_JMP of the `break`, so the jump at ip3
    // leaves the loop directly.
    let source = decompile_frame(
        1,
        &[b"f", b"a", b"b", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpTrue, 6),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, 1),
            s(Opcode::Jump, 3),
            u(Opcode::GetGlobal, 3),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, -10),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while 1 do\n",
            "    f()\n",
            "    if a or b then\n",
            "        break\n",
            "    end\n",
            "    g()\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_breaks_out_of_repeat_loops() {
    // repeat if a then break end b = 1 until c
    //
    // The `break` at ip2 jumps to ip7, right after the `until` condition. It
    // must not be taken for a jump over an `else` block that ends there.
    let source = decompile_frame(
        1,
        &[b"a", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 1),
            s(Opcode::Jump, 4),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, -7),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    if a then\n",
            "        break\n",
            "    end\n",
            "    b = 1\n",
            "until c\n",
        )
    );
}

#[test]
fn finds_else_blocks_that_start_with_a_break() {
    // while z do if a then f() else do break end g() end end
    //
    // The `else` block starts with the `break` at ip7, so the false exit of
    // `a` is threaded to ip11, where `z` exits to as well. The jump at ip6
    // over the `else` block is threaded to the loop head. Together with the
    // `break` after it, it shows that `a` is not part of the `while`
    // condition.
    let source = decompile_frame(
        1,
        &[b"z", b"a", b"f", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 9),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 7),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, -7),
            s(Opcode::Jump, 3),
            u(Opcode::GetGlobal, 3),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, -11),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while z do\n",
            "    if a then\n",
            "        f()\n",
            "    else\n",
            "        do\n",
            "            break\n",
            "        end\n",
            "        g()\n",
            "    end\n",
            "end\n",
        )
    );

    // if a then f() else repeat do break end g() until b end h()
    //
    // The `break` at ip5 leaves the loop inside the `else` block, so the
    // false exit of `a` is threaded to the end of that block, ip10.
    let source = decompile_frame(
        1,
        &[b"a", b"f", b"g", b"b", b"h"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 8),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 5),
            s(Opcode::Jump, 4),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -5),
            u(Opcode::GetGlobal, 4),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if a then\n",
            "    f()\n",
            "else\n",
            "    repeat\n",
            "        do\n",
            "            break\n",
            "        end\n",
            "        g()\n",
            "    until b\n",
            "end\n",
            "h()\n",
        )
    );
}

#[test]
fn separates_breaks_at_the_start_of_then_and_else_blocks() {
    // repeat if a then if b then break end f() else break end until c
    //
    // Both `break`s jump to ip11, and so does the false exit of `a`, which is
    // threaded through the `break` at ip8. That exit must not be taken for a
    // jump to the `break` at ip4, as in `if not a or b then break end`.
    let source = decompile_frame(
        1,
        &[b"a", b"b", b"f", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 9),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 1),
            s(Opcode::Jump, 6),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 1),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -11),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    if a then\n",
            "        if b then\n",
            "            break\n",
            "        end\n",
            "        f()\n",
            "    else\n",
            "        break\n",
            "    end\n",
            "until c\n",
        )
    );
}

#[test]
fn ends_ifs_at_a_break_that_no_jump_crosses() {
    // repeat if a then f() end do break end if b then break end until c
    //
    // The false exit of `a` is threaded through the `break` at ip4. The
    // `break` at ip7 has the same target, but the first `if` cannot end
    // there: the jump of `b` from ip6 to ip8 would leave its block.
    let source = decompile_frame(
        1,
        &[b"a", b"f", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 8),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 5),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, 1),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -10),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    if a then\n",
            "        f()\n",
            "    end\n",
            "    do\n",
            "        break\n",
            "    end\n",
            "    if b then\n",
            "        break\n",
            "    end\n",
            "until c\n",
        )
    );
}

#[test]
fn does_not_thread_jumps_through_the_head_of_a_loop() {
    // while 1 do do break end if a then f() end break end
    //
    // The closing jump at ip6 goes to ip0, which is itself a `break` to ip7.
    // The compiler does not thread jumps that far, so the false exit of `a`
    // to ip7 comes from the `break` at ip5, and the `if` ends there.
    let source = decompile_frame(
        1,
        &[b"a", b"f"],
        &[
            s(Opcode::Jump, 6),
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 4),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 1),
            s(Opcode::Jump, -7),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while 1 do\n",
            "    do\n",
            "        break\n",
            "    end\n",
            "    if a then\n",
            "        f()\n",
            "    end\n",
            "    break\n",
            "end\n",
        )
    );
}

#[test]
fn gives_a_contested_else_block_to_the_if_that_needs_it() {
    // repeat
    //     if a then f() if b then f() end break else break end
    // until c
    //
    // The false exits of `a` and `b` both go to ip13. The `else` block at
    // ip10 would fit either `if`, but only `b` can end at the `break` at ip8
    // and leave an owner for the block.
    let source = decompile_frame(
        1,
        &[b"a", b"f", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 11),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, 7),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 4),
            s(Opcode::Jump, 1),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -13),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    if a then\n",
            "        f()\n",
            "        if b then\n",
            "            f()\n",
            "        end\n",
            "        break\n",
            "    else\n",
            "        break\n",
            "    end\n",
            "until c\n",
        )
    );
}

#[test]
fn keeps_breaks_at_the_start_of_nested_loops_out_of_ifs() {
    // repeat if a then repeat do break end break until b end until c
    //
    // The two `break`s at ip2 and ip3 look like a jump over an `else` block
    // that starts with a `break`, but the `until` condition at ip5 jumps back
    // across them.
    let source = decompile_frame(
        1,
        &[b"a", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 4),
            s(Opcode::Jump, 3),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, -4),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, -8),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    if a then\n",
            "        repeat\n",
            "            do\n",
            "                break\n",
            "            end\n",
            "            break\n",
            "        until b\n",
            "    end\n",
            "until c\n",
        )
    );

    // if a then f() end repeat repeat break until b until c
    //
    // The false exit of `a` is threaded through the `break` at ip4 to ip7,
    // inside the outer loop. The `if` ends at ip4, where both loops start.
    let source = decompile_frame(
        1,
        &[b"a", b"f", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 5),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, -3),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -5),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if a then\n",
            "    f()\n",
            "end\n",
            "repeat\n",
            "    repeat\n",
            "        break\n",
            "    until b\n",
            "until c\n",
        )
    );
}

#[test]
fn wraps_breaks_and_returns_before_other_statements_in_blocks() {
    // while a do do break end g() end
    // do return 1 end g()
    //
    // Nothing in the bytecode shows the blocks, but Lua 4.0 only allows
    // `break` and `return` at the end of one.
    let source = decompile_frame(
        1,
        &[b"a", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 4),
            s(Opcode::Jump, 3),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            s(Opcode::Jump, -6),
            s(Opcode::PushInt, 1),
            u(Opcode::Return, 0),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    do\n",
            "        break\n",
            "    end\n",
            "    g()\n",
            "end\n",
            "do\n",
            "    return 1\n",
            "end\n",
            "g()\n",
        )
    );
}

#[test]
fn separates_the_nil_of_a_break_from_a_following_declaration() {
    // while a do local t = 1 do break end local x end
    //
    // The dead nil of the `break` and the value of `x` share one
    // `OP_PUSHNIL 2`, so `t` stays active and is popped along with `x`.
    let source = decompile_frame(
        2,
        &[b"a"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 6),
            s(Opcode::PushInt, 1),
            u(Opcode::Pop, 1),
            s(Opcode::Jump, 3),
            u(Opcode::PushNil, 2),
            u(Opcode::Pop, 2),
            s(Opcode::Jump, -8),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    local b = 1\n",
            "    do\n",
            "        break\n",
            "    end\n",
            "    local c = nil\n",
            "end\n",
        )
    );
}

#[test]
fn reconstructs_loops_at_the_start_of_a_repeat_body() {
    // repeat while a do b = 1 end until c
    //
    // Both loops start at ip0. The `while` closes with the OP_JMP at ip4 and
    // the `repeat`, which closes later, with the conditional jump at ip6.
    let source = decompile_frame(
        1,
        &[b"a", b"b", b"c"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 3),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 1),
            s(Opcode::Jump, -5),
            u(Opcode::GetGlobal, 2),
            s(Opcode::JumpFalse, -7),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    while a do\n",
            "        b = 1\n",
            "    end\n",
            "until c\n",
        )
    );

    // repeat repeat a = 1 until b x = 1 until c and d
    //
    // All three conditional jumps return to ip0. The one at ip3 closes the
    // inner loop; the other two form the condition of the outer one.
    let source = decompile_frame(
        1,
        &[b"a", b"b", b"x", b"c", b"d"],
        &[
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, -4),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 2),
            u(Opcode::GetGlobal, 3),
            s(Opcode::JumpFalse, -8),
            u(Opcode::GetGlobal, 4),
            s(Opcode::JumpFalse, -10),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "repeat\n",
            "    repeat\n",
            "        a = 1\n",
            "    until b\n",
            "    x = 1\n",
            "until c and d\n",
        )
    );
}

#[test]
fn reconstructs_numeric_and_table_for_loops() {
    // for i = 1, 10 do f(i) end
    // for i = 10, 1, -1 do f(i) end
    // for k, v in t do f(k, v) end
    //
    // The default step `1` is pushed explicitly. Each prepare instruction
    // jumps past its loop instruction, which jumps back to the body.
    let source = decompile_frame(
        6,
        &[b"f", b"t"],
        &[
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 10),
            s(Opcode::PushInt, 1),
            s(Opcode::ForPrep, 4),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetLocal, 0),
            ab(Opcode::Call, 3, 0),
            s(Opcode::ForLoop, -4),
            s(Opcode::PushInt, 10),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, -1),
            s(Opcode::ForPrep, 4),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetLocal, 0),
            ab(Opcode::Call, 3, 0),
            s(Opcode::ForLoop, -4),
            u(Opcode::GetGlobal, 1),
            s(Opcode::LForPrep, 5),
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetLocal, 1),
            u(Opcode::GetLocal, 2),
            ab(Opcode::Call, 3, 0),
            s(Opcode::LForLoop, -5),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "for a = 1, 10 do\n",
            "    f(a)\n",
            "end\n",
            "for b = 10, 1, -1 do\n",
            "    f(b)\n",
            "end\n",
            "for c, d in t do\n",
            "    f(c, d)\n",
            "end\n",
        )
    );
}

#[test]
fn resolves_for_exits_threaded_through_following_jumps() {
    // while a do for k, v in t do f() end end
    //
    // The `for` exit is the OP_JMP at ip7 that closes the `while`, so the
    // prepare jump at ip3 goes straight to the loop head, ip0.
    let source = decompile_frame(
        4,
        &[b"a", b"t", b"f"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 6),
            u(Opcode::GetGlobal, 1),
            s(Opcode::LForPrep, -4),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 3, 0),
            s(Opcode::LForLoop, -3),
            s(Opcode::Jump, -8),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "while a do\n",
            "    for b, c in t do\n",
            "        f()\n",
            "    end\n",
            "end\n",
        )
    );

    // if a then for i = 1, 2 do f() end else g() end
    //
    // The `for` exit is the OP_JMP at ip9 over the `else` block.
    let source = decompile_frame(
        4,
        &[b"a", b"f", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 8),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 1),
            s(Opcode::ForPrep, 6),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 3, 0),
            s(Opcode::ForLoop, -3),
            s(Opcode::Jump, 2),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        source,
        concat!(
            "if a then\n",
            "    for b = 1, 2 do\n",
            "        f()\n",
            "    end\n",
            "else\n",
            "    g()\n",
            "end\n",
        )
    );
}

#[test]
fn declares_pending_locals_before_a_branch() {
    // local x = f()
    // if x then g() end
    let source = decompile_frame(
        2,
        &[b"f", b"g"],
        &[
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 0, 1),
            u(Opcode::GetLocal, 0),
            s(Opcode::JumpFalse, 2),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 1, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(source, "local a = f()\nif a then\n    g()\nend\n");
}

#[test]
fn rejects_branches_that_leave_values_on_the_stack() {
    // if a then <push 1> end: the branch leaves a value that nothing
    // consumes, so the stack at the join differs between the two paths.
    let error = decompile_error(
        2,
        &[b"a"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 1),
            s(Opcode::PushInt, 1),
            op(Opcode::End),
        ],
    );
    assert!(error.contains("block ending at ip3 leaves"), "{error}");
}

#[test]
fn rejects_jumps_outside_structured_statements() {
    // A jump at statement level outside any loop is not a `break`.
    let error = decompile_error(2, &[], &[s(Opcode::Jump, 0), op(Opcode::End)]);
    assert!(error.contains("@ip0"), "{error}");
    assert!(
        error.contains("does not belong to a structured statement"),
        "{error}"
    );

    // The inner test exits to ip7, past the outer `if` body that ends at
    // ip6 with no jump that could have been threaded there.
    let error = decompile_error(
        2,
        &[b"a", b"b", b"x"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 4),
            u(Opcode::GetGlobal, 1),
            s(Opcode::JumpFalse, 3),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, 2),
            s(Opcode::PushInt, 2),
            u(Opcode::SetGlobal, 2),
            op(Opcode::End),
        ],
    );
    assert!(error.contains("@ip3"), "{error}");
    assert!(
        error.contains("conditional branch to ip7 leaves the enclosing block ending at ip6"),
        "{error}"
    );
}

#[test]
fn rejects_for_loops_without_a_matching_loop_instruction() {
    // FORPREP jumps to ip5, but ip4 is not a FORLOOP back to ip4.
    let error = decompile_error(
        4,
        &[],
        &[
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 1),
            s(Opcode::ForPrep, 1),
            u(Opcode::Pop, 3),
            op(Opcode::End),
        ],
    );
    assert!(error.contains("@ip3"), "{error}");
    assert!(
        error.contains("does not follow a matching loop instruction"),
        "{error}"
    );
}

#[test]
fn rejects_value_conditions_used_as_statements() {
    // JMPONF keeps its value only in an expression, but the code between
    // the jump and its target is a statement rather than the value's
    // second operand.
    let error = decompile_error(
        2,
        &[b"a", b"b"],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpOnFalse, 1),
            u(Opcode::SetGlobal, 1),
            op(Opcode::End),
        ],
    );
    assert!(error.contains("@ip1"), "{error}");
    assert!(
        error.contains("do not form a structured condition"),
        "{error}"
    );
}
