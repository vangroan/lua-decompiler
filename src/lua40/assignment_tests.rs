//! End-to-end tests for multiple assignment and multiple-value local
//! declarations.
//!
//! Each valid fixture is the main function that the reference Lua 4.0
//! compiler (`luac -s`) produces for the Lua source quoted in its test.
//! Frame sizes are the `stacks` reported by `luac -l`. The invalid fixtures
//! are hand-written variations that no compiler produces.

use super::control_flow_tests::{ab, op, s, u};
use super::decoder::tests::{decompile, FunctionFixture};
use super::decoder::Opcode;

/// Stripped main function.
fn main_function<'a>(
    max_stack: u32,
    strings: &'a [&'a str],
    instructions: Vec<u64>,
) -> FunctionFixture<'a> {
    FunctionFixture {
        num_params: 0,
        is_vararg: false,
        max_stack,
        strings,
        locals: &[],
        protos: vec![],
        instructions,
    }
}

fn decompile_fixture(main: &FunctionFixture) -> String {
    decompile(&main.chunk()).unwrap_or_else(|error| panic!("fixture should decompile: {error}"))
}

#[test]
fn stores_all_values_before_assigning_them() {
    // a, b = b, a
    //
    // Both values are pushed before either store, and the stores run from
    // the last target to the first, so the swap works.
    let main = main_function(
        2,
        &["a", "b"],
        vec![
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 0),
            u(Opcode::SetGlobal, 1),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(decompile_fixture(&main), "a, b = b, a\n");
}

#[test]
fn keeps_locals_popped_at_the_end_of_a_block() {
    // do local x = 1 end
    // do local x = f() local y, z = f() end
    //
    // At function level nothing but the OP_POP shows that the block exists.
    // It also tells the local `x = f()` from the call statement `f()`,
    // which would keep no result.
    let main = main_function(
        3,
        &["f"],
        vec![
            s(Opcode::PushInt, 1),
            u(Opcode::Pop, 1),
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 0, 1),
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 1, 2),
            u(Opcode::Pop, 3),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "do\n",
            "    local a = 1\n",
            "end\n",
            "do\n",
            "    local b = f()\n",
            "    local c, d = f()\n",
            "end\n",
        )
    );
}

#[test]
fn separates_nested_blocks_that_share_a_nil_push() {
    // if a then local x do local y end end
    //
    // Both locals come from one merged `OP_PUSHNIL 2`. The first OP_POP ends
    // the inner block, and the second the `then` block, which needs no `do`.
    let main = main_function(
        2,
        &["a"],
        vec![
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 3),
            u(Opcode::PushNil, 2),
            u(Opcode::Pop, 1),
            u(Opcode::Pop, 1),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "if a then\n",
            "    local b = nil\n",
            "    do\n",
            "        local c = nil\n",
            "    end\n",
            "end\n",
        )
    );
}

#[test]
fn keeps_surplus_values_of_declarations() {
    // local x, y = 1, 2, f() + 3
    //
    // Compiles the same as a block that declares the third value, which is
    // how it is written. With debug information, `x` and `y` are active only
    // after the OP_POP, and the third value has no name.
    let instructions = vec![
        s(Opcode::PushInt, 1),
        s(Opcode::PushInt, 2),
        u(Opcode::GetGlobal, 0),
        ab(Opcode::Call, 2, 1),
        s(Opcode::AddI, 3),
        u(Opcode::Pop, 1),
        op(Opcode::End),
    ];
    let stripped = main_function(3, &["f"], instructions.clone());
    assert_eq!(
        decompile_fixture(&stripped),
        concat!(
            "local a = 1\n",
            "local b = 2\n",
            "do\n",
            "    local c = (f() + 3)\n",
            "end\n",
        )
    );

    let with_names = FunctionFixture {
        locals: &[("x", 6, 7), ("y", 6, 7)],
        ..main_function(3, &["f"], instructions)
    };
    assert_eq!(
        decompile_fixture(&with_names),
        concat!(
            "local x = 1\n",
            "local y = 2\n",
            "do\n",
            "    local a = (f() + 3)\n",
            "end\n",
        )
    );
}

#[test]
fn separates_a_block_from_the_break_after_it() {
    // while a do do local x = 1 end break end
    //
    // A `break` that pops locals restores them with a dead OP_PUSHNIL after
    // its jump. There is none here, so the OP_POP ends the `do` block.
    let main = main_function(
        1,
        &["a"],
        vec![
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 4),
            s(Opcode::PushInt, 1),
            u(Opcode::Pop, 1),
            s(Opcode::Jump, 1),
            s(Opcode::Jump, -6),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "while a do\n",
            "    do\n",
            "        local b = 1\n",
            "    end\n",
            "    break\n",
            "end\n",
        )
    );
}

#[test]
fn rejects_pops_that_do_not_end_a_block() {
    // local x, y = f(), with only `y` popped: one statement declares both.
    let split = main_function(
        2,
        &["f"],
        vec![
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 0, 2),
            u(Opcode::Pop, 1),
            op(Opcode::End),
        ],
    );
    let error = decompile(&split.chunk()).expect_err("split declaration must fail");
    assert!(
        error.contains("removes only some of the locals declared at ip1"),
        "{error}"
    );

    // local x = 1 if a then <pop x> <push 2> end: the branch removes a local
    // of the enclosing block, even though the depth matches at its end.
    let outer = main_function(
        2,
        &["a"],
        vec![
            s(Opcode::PushInt, 1),
            u(Opcode::GetGlobal, 0),
            s(Opcode::JumpFalse, 2),
            u(Opcode::Pop, 1),
            s(Opcode::PushInt, 2),
            op(Opcode::End),
        ],
    );
    let error = decompile(&outer.chunk()).expect_err("popping an outer local must fail");
    assert!(error.contains("@ip3"), "{error}");
    assert!(
        error.contains("not a local declared in the same block"),
        "{error}"
    );
}

#[test]
fn keeps_indexed_targets_below_the_values() {
    // t.x, a, u[k] = 1, 2, 3
    // a, t.x = 1, 2
    //
    // Each indexed target's table and key are pushed before the values. A
    // table store pops only its value, `OP_SETTABLE A 1`, with the table `A`
    // slots down. The first target is stored last: as a table store it
    // also pops all tables and keys (B=5); otherwise an OP_POP does (ip16).
    let main = main_function(
        7,
        &["t", "x", "a", "u", "k"],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            u(Opcode::GetGlobal, 3),
            u(Opcode::GetGlobal, 4),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            s(Opcode::PushInt, 3),
            ab(Opcode::SetTable, 5, 1),
            u(Opcode::SetGlobal, 2),
            ab(Opcode::SetTable, 5, 5),
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            ab(Opcode::SetTable, 4, 1),
            u(Opcode::SetGlobal, 2),
            u(Opcode::Pop, 2),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("t.x, a, u[k] = 1, 2, 3\n", "a, t.x = 1, 2\n")
    );
}

#[test]
fn keeps_surplus_and_missing_values() {
    // a = 1, 2
    // a, b, c = 1
    //
    // The surplus `2` is evaluated and popped before the store. The missing
    // values are pushed as nils, which compile the same as written ones.
    let main = main_function(
        3,
        &["a", "b", "c"],
        vec![
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            u(Opcode::Pop, 1),
            u(Opcode::SetGlobal, 0),
            s(Opcode::PushInt, 1),
            u(Opcode::PushNil, 2),
            u(Opcode::SetGlobal, 2),
            u(Opcode::SetGlobal, 1),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("a = 1, 2\n", "a, b, c = 1, nil, nil\n")
    );
}

#[test]
fn adjusts_a_last_call_to_the_remaining_targets() {
    // a, b = f()
    // local c, d = f()
    //
    // The call provides two values (B=2), so its targets and locals are
    // written together.
    let main = main_function(
        2,
        &["a", "b", "f"],
        vec![
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 2),
            u(Opcode::SetGlobal, 1),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 2),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("a, b = f()\n", "local c, d = f()\n")
    );
}

#[test]
fn keeps_a_discarded_last_call_in_the_assignment() {
    // a = f(), g()
    //
    // With no target left for it, `g()` is called for no results (B=0),
    // right before the store. It is evaluated after `f()` and before the
    // store, so it stays in the assignment rather than becoming a
    // statement.
    let main = main_function(
        2,
        &["a", "f", "g"],
        vec![
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 1),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 1, 0),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(decompile_fixture(&main), "a = f(), g()\n");
}

#[test]
fn declares_undeclared_local_targets_first() {
    // local p, q a, p, q = 1
    //
    // `p` and `q` are still pending when the assignment stores into them,
    // so they are declared first. They are named `b` and `c` because `a`
    // is a global.
    let main = main_function(
        5,
        &["a"],
        vec![
            u(Opcode::PushNil, 2),
            s(Opcode::PushInt, 1),
            u(Opcode::PushNil, 2),
            u(Opcode::SetLocal, 1),
            u(Opcode::SetLocal, 0),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "local b = nil\n",
            "local c = nil\n",
            "a, b, c = 1, nil, nil\n",
        )
    );
}

#[test]
fn rejects_a_multiple_result_call_used_as_one_value() {
    // A call adjusted to two results, but only one store: the other result
    // would be left on the stack, which no source statement does.
    let main = main_function(
        2,
        &["a", "f"],
        vec![
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 0, 2),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    let error = decompile(&main.chunk()).expect_err("fixture should be rejected");
    assert!(
        error.contains("extra result of the call at ip1 is used on its own"),
        "{error}"
    );
}
