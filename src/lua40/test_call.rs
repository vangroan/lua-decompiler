//! End-to-end tests for calls that keep all of their results (`MULT_RET`)
//! and for return lists.
//!
//! Each valid fixture is the chunk that the reference Lua 4.0 compiler
//! (`luac -s`) produces for the Lua source quoted in its test. Frame sizes
//! are the `stacks` reported by `luac -l`. The invalid fixtures are
//! hand-written variations that no compiler produces.

use super::decoder::Opcode;
use super::test_support::{
    ab, decompile, decompile_error, decompile_fixture, make_chunk_with_tables, op, s, u,
    FunctionFixture, Layout,
};
use crate::reader::Endian;

/// `MULT_RET` from `lopcodes.h`: the result count of an open call.
const MULT_RET: u32 = 255;

/// Stripped main function.
fn main_function<'a>(
    max_stack: u32,
    strings: &'a [&'a str],
    protos: Vec<FunctionFixture<'a>>,
    instructions: Vec<u64>,
) -> FunctionFixture<'a> {
    FunctionFixture {
        num_params: 0,
        is_vararg: false,
        max_stack,
        strings,
        locals: &[],
        protos,
        instructions,
    }
}

#[test]
fn passes_all_results_of_a_last_argument_call() {
    // f(a, g(b)) x = h(g()) o:m(g())
    //
    // A call that is the last argument keeps all its results (B=255), and
    // the enclosing call takes every value up to the stack top. That holds
    // for a call statement, a one-result call expression, and a method call.
    let main = main_function(
        4,
        &["f", "a", "g", "b", "x", "h", "o", "m"],
        vec![],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetGlobal, 2),
            u(Opcode::GetGlobal, 3),
            ab(Opcode::Call, 2, MULT_RET),
            ab(Opcode::Call, 0, 0),
            u(Opcode::GetGlobal, 5),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 1, MULT_RET),
            ab(Opcode::Call, 0, 1),
            u(Opcode::SetGlobal, 4),
            u(Opcode::GetGlobal, 6),
            u(Opcode::PushSelf, 7),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 2, MULT_RET),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("f(a, g(b))\n", "x = h(g())\n", "o:m(g())\n")
    );
}

#[test]
fn reconstructs_tail_calls_after_other_return_values() {
    // function r(x) return x, g(x) end
    //
    // The compiler fuses the open call and `OP_RETURN 1` into
    // `OP_TAILCALL A=2 B=1`: the call's function is at offset 2, and the
    // values from the return base 1 up to it come first.
    let main = main_function(
        1,
        &["r"],
        vec![FunctionFixture {
            num_params: 1,
            ..main_function(
                4,
                &["g"],
                vec![],
                vec![
                    u(Opcode::GetLocal, 0),
                    u(Opcode::GetGlobal, 0),
                    u(Opcode::GetLocal, 0),
                    ab(Opcode::TailCall, 2, 1),
                    op(Opcode::End),
                ],
            )
        }],
        vec![
            ab(Opcode::Closure, 0, 0),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("function r(a)\n", "    return a, g(a)\n", "end\n")
    );
}

#[test]
fn reconstructs_open_calls_inside_conditions() {
    // if f(g()) then h() end
    //
    // Condition discovery tracks stack depth through the open call, which
    // counts as one value until the enclosing call consumes it.
    let main = main_function(
        2,
        &["f", "g", "h"],
        vec![],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 1, MULT_RET),
            ab(Opcode::Call, 0, 1),
            s(Opcode::JumpFalse, 2),
            u(Opcode::GetGlobal, 2),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!("if f(g()) then\n", "    h()\n", "end\n")
    );
}

#[test]
fn declares_values_below_the_return_base_as_locals() {
    // local x = 1 return 2
    //
    // `OP_RETURN 1` returns from the number of active locals, so the value
    // below it is a local even though nothing reads it.
    let main = main_function(
        2,
        &[],
        vec![],
        vec![
            s(Opcode::PushInt, 1),
            s(Opcode::PushInt, 2),
            u(Opcode::Return, 1),
            op(Opcode::End),
        ],
    );
    assert_eq!(decompile_fixture(&main), "local a = 1\nreturn 2\n");
}

#[test]
fn rejects_open_calls_used_as_single_values() {
    // `x = g()` with g's call left open: `OP_SETGLOBAL` would store the last
    // of its results, which no source expression means.
    let main = main_function(
        1,
        &["g", "x"],
        vec![],
        vec![
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Call, 0, MULT_RET),
            u(Opcode::SetGlobal, 1),
            op(Opcode::End),
        ],
    );
    let error = decompile_error(&main);
    assert!(
        error.contains("call at ip1 keeps all of its results"),
        "{error}"
    );
}

#[test]
fn rejects_one_result_calls_that_end_an_argument_list() {
    // `f(g())` with g truncated to one result. Written as source, the last
    // argument would pass all of g's results instead, so it is rejected.
    let main = main_function(
        2,
        &["f", "g"],
        vec![],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Call, 1, 1),
            ab(Opcode::Call, 0, 0),
            op(Opcode::End),
        ],
    );
    let error = decompile_error(&main);
    assert!(
        error.contains("call at ip2 returns one value but ends an argument or return list"),
        "{error}"
    );
}

#[test]
fn parses_call_results_and_tail_calls_without_changing_return_base() {
    let result_chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"call-result"),
        &[b"fn", b"result"],
        &[],
        &[],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::Call, 0, 1),
            u(Opcode::SetGlobal, 1),
            0,
        ],
    );
    let tail_call_chunk = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"tail-call"),
        &[b"fn"],
        &[],
        &[],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::TailCall, 0, 0),
            0,
        ],
    );
    let mismatched_tail_call = make_chunk_with_tables(
        Layout::new(Endian::Little, 4, 4, 4, 8),
        Some(b"tail-call-offset"),
        &[b"fn"],
        &[],
        &[],
        &[
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::TailCall, 0, 1),
            0,
        ],
    );

    assert_eq!(
        decompile(&result_chunk).expect("call expression should parse"),
        "result = fn(1)\n"
    );
    assert_eq!(
        decompile(&tail_call_chunk).expect("tail call should parse"),
        "return fn(1)\n"
    );
    let error = decompile(&mismatched_tail_call)
        .expect_err("tail call with a different return base is unsupported");
    assert!(error.contains("return offset 1"), "{error}");
}
