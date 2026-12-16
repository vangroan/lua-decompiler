//! End-to-end tests for nested functions, upvalues, parameters and local
//! names.
//!
//! Each valid fixture is the chunk that the reference Lua 4.0 compiler
//! produces for the Lua source quoted in its test: `luac -s` for stripped
//! fixtures, plain `luac` for those with debug locals. Frame sizes are the
//! `stacks` reported by `luac -l`. The invalid fixtures are hand-written
//! variations that no compiler produces.

use super::control_flow_tests::{ab, op, s, u};
use super::decoder::tests::{decompile, decompile_with, FunctionFixture};
use super::decoder::Opcode;

/// Stripped function without parameters.
fn function<'a>(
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

fn decompile_fixture(main: &FunctionFixture) -> String {
    decompile(&main.chunk()).unwrap_or_else(|error| panic!("fixture should decompile: {error}"))
}

fn decompile_error(main: &FunctionFixture) -> String {
    match decompile(&main.chunk()) {
        Ok(source) => panic!("fixture should be rejected, got:\n{source}"),
        Err(error) => error,
    }
}

#[test]
fn writes_function_statements_with_generated_parameters() {
    // function f(a, b) return a + b end
    //
    // `function f` stores the closure like the assignment `f = function`.
    let main = function(
        1,
        &["f"],
        vec![FunctionFixture {
            num_params: 2,
            ..function(
                4,
                &[],
                vec![],
                vec![
                    u(Opcode::GetLocal, 0),
                    u(Opcode::GetLocal, 1),
                    op(Opcode::Add),
                    u(Opcode::Return, 2),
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
        concat!("function f(a, b)\n", "    return (a + b)\n", "end\n")
    );
}

#[test]
fn names_upvalues_after_captured_locals_and_globals() {
    // local x = 1 function g() return %x + %y end
    //
    // The closure's two upvalues are pushed right before `OP_CLOSURE`: the
    // local `x` (ip1) and the global `y` (ip2).
    let main = function(
        3,
        &["g", "y"],
        vec![function(
            2,
            &[],
            vec![],
            vec![
                u(Opcode::PushUpvalue, 0),
                u(Opcode::PushUpvalue, 1),
                op(Opcode::Add),
                u(Opcode::Return, 0),
                op(Opcode::End),
            ],
        )],
        vec![
            s(Opcode::PushInt, 1),
            u(Opcode::GetLocal, 0),
            u(Opcode::GetGlobal, 1),
            ab(Opcode::Closure, 0, 2),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "local a = 1\n",
            "function g()\n",
            "    return (%a + %y)\n",
            "end\n",
        )
    );
}

#[test]
fn generated_names_avoid_globals_and_enclosing_locals() {
    // local x = 1
    // function f(y) local z = y return %x + z + a + b end
    // c = x
    //
    // `a`, `b`, `c` and `f` are globals, so no local may take those names:
    // the main chunk's local would hide `c`, and the nested function may not
    // even read a global that names an enclosing local. The nested function
    // also avoids `d`, the enclosing local it captures, because `%d` is an
    // error where a local `d` is visible.
    let main = function(
        2,
        &["f", "c"],
        vec![FunctionFixture {
            num_params: 1,
            ..function(
                4,
                &["a", "b"],
                vec![],
                vec![
                    u(Opcode::GetLocal, 0),
                    u(Opcode::PushUpvalue, 0),
                    u(Opcode::GetLocal, 1),
                    op(Opcode::Add),
                    u(Opcode::GetGlobal, 0),
                    op(Opcode::Add),
                    u(Opcode::GetGlobal, 1),
                    op(Opcode::Add),
                    u(Opcode::Return, 2),
                    op(Opcode::End),
                ],
            )
        }],
        vec![
            s(Opcode::PushInt, 1),
            u(Opcode::GetLocal, 0),
            ab(Opcode::Closure, 0, 1),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetLocal, 0),
            u(Opcode::SetGlobal, 1),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "local d = 1\n",
            "function f(e)\n",
            "    local g = e\n",
            "    return (((%d + g) + a) + b)\n",
            "end\n",
            "c = d\n",
        )
    );
}

/// Stripped `function(y) return y end`.
fn identity<'a>() -> FunctionFixture<'a> {
    FunctionFixture {
        num_params: 1,
        ..function(
            2,
            &[],
            vec![],
            vec![
                u(Opcode::GetLocal, 0),
                u(Opcode::Return, 1),
                op(Opcode::End),
            ],
        )
    }
}

#[test]
fn late_local_names_avoid_those_of_nested_functions() {
    // local x = 1 function f(y) return y end g(x)
    //
    // Only the read at ip4 shows that the value pushed at ip0 is a local.
    // The parameter of `f` is named `a` by then.
    let main = function(
        3,
        &["f", "g"],
        vec![identity()],
        vec![
            s(Opcode::PushInt, 1),
            ab(Opcode::Closure, 0, 0),
            u(Opcode::SetGlobal, 0),
            u(Opcode::GetGlobal, 1),
            u(Opcode::GetLocal, 0),
            ab(Opcode::Call, 1, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "local b = 1\n",
            "function f(a)\n",
            "    return a\n",
            "end\n",
            "g(b)\n",
        )
    );
}

#[test]
fn late_local_names_avoid_those_of_deeper_functions() {
    // local x = 1 function f(y) h = function(z) return z end end
    //
    // The parameter of `f` is `a`, which its nested function avoids with
    // `b`, so the main chunk's local must avoid both. It is found only at
    // the end of the chunk.
    let main = function(
        2,
        &["f"],
        vec![FunctionFixture {
            num_params: 1,
            ..function(
                2,
                &["h"],
                vec![identity()],
                vec![
                    ab(Opcode::Closure, 0, 0),
                    u(Opcode::SetGlobal, 0),
                    op(Opcode::End),
                ],
            )
        }],
        vec![
            s(Opcode::PushInt, 1),
            ab(Opcode::Closure, 0, 0),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "local c = 1\n",
            "function f(a)\n",
            "    function h(b)\n",
            "        return b\n",
            "    end\n",
            "end\n",
        )
    );
}

#[test]
fn names_outside_the_scope_of_a_late_local_do_not_affect_it() {
    // g(1, function(y) return y end)
    // local f = function(y) return y end
    //
    // The first function is created before the local exists, and the second
    // is its initializer, where it is not visible. The pending argument `1`
    // is not a local, so it does not affect the first function's names.
    let main = function(
        3,
        &["g"],
        vec![identity(), identity()],
        vec![
            u(Opcode::GetGlobal, 0),
            s(Opcode::PushInt, 1),
            ab(Opcode::Closure, 0, 0),
            ab(Opcode::Call, 0, 0),
            ab(Opcode::Closure, 1, 0),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "g(1, function(a)\n",
            "    return a\n",
            "end)\n",
            "local a = function(a)\n",
            "    return a\n",
            "end\n",
        )
    );
}

#[test]
fn writes_methods_and_varargs_with_debug_names() {
    // function t:m(a, ...) local n = arg.n return self[a], n end
    //
    // Unstripped: `self` and `a` are the parameters and `arg` the implicit
    // vararg local, all live from ip0; `n` is live after its initializer.
    // A field function whose first parameter is `self` is a method.
    let main = function(
        3,
        &["t", "m"],
        vec![FunctionFixture {
            num_params: 2,
            is_vararg: true,
            max_stack: 6,
            strings: &["n"],
            locals: &[("self", 0, 7), ("a", 0, 7), ("arg", 0, 7), ("n", 2, 7)],
            protos: vec![],
            instructions: vec![
                u(Opcode::GetLocal, 2),
                u(Opcode::GetDotted, 0),
                u(Opcode::GetLocal, 0),
                u(Opcode::GetIndexed, 1),
                u(Opcode::GetLocal, 3),
                u(Opcode::Return, 4),
                op(Opcode::End),
            ],
        }],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            ab(Opcode::Closure, 0, 0),
            ab(Opcode::SetTable, 3, 3),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "function t:m(a, ...)\n",
            "    local n = arg.n\n",
            "    return self[a], n\n",
            "end\n",
        )
    );
}

#[test]
fn writes_stripped_vararg_functions_with_the_fixed_arg_name() {
    // function t:m(a, ...) local n = arg.n return self[a], n end
    //
    // Stripped, the parameter names are unknown, so the method is written
    // as a field function with an explicit first parameter; that compiles
    // to the same instructions. The vararg table keeps its fixed name.
    let main = function(
        3,
        &["t", "m"],
        vec![FunctionFixture {
            num_params: 2,
            is_vararg: true,
            ..function(
                6,
                &["n"],
                vec![],
                vec![
                    u(Opcode::GetLocal, 2),
                    u(Opcode::GetDotted, 0),
                    u(Opcode::GetLocal, 0),
                    u(Opcode::GetIndexed, 1),
                    u(Opcode::GetLocal, 3),
                    u(Opcode::Return, 4),
                    op(Opcode::End),
                ],
            )
        }],
        vec![
            u(Opcode::GetGlobal, 0),
            u(Opcode::PushString, 1),
            ab(Opcode::Closure, 0, 0),
            ab(Opcode::SetTable, 3, 3),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "function t.m(a, b, ...)\n",
            "    local c = arg.n\n",
            "    return a[b], c\n",
            "end\n",
        )
    );
}

#[test]
fn writes_function_expressions_in_calls_and_constructors() {
    // g(function() h() end)
    // t = {1; f = function(a) return a end}
    //
    // A constructor holding a function writes one field per line.
    let main = function(
        3,
        &["g", "f", "t"],
        vec![
            function(
                1,
                &["h"],
                vec![],
                vec![
                    u(Opcode::GetGlobal, 0),
                    ab(Opcode::Call, 0, 0),
                    op(Opcode::End),
                ],
            ),
            FunctionFixture {
                num_params: 1,
                ..function(
                    2,
                    &[],
                    vec![],
                    vec![
                        u(Opcode::GetLocal, 0),
                        u(Opcode::Return, 1),
                        op(Opcode::End),
                    ],
                )
            },
        ],
        vec![
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Closure, 0, 0),
            ab(Opcode::Call, 0, 0),
            u(Opcode::CreateTable, 2),
            s(Opcode::PushInt, 1),
            ab(Opcode::SetList, 0, 1),
            u(Opcode::PushString, 1),
            ab(Opcode::Closure, 1, 0),
            u(Opcode::SetMap, 1),
            u(Opcode::SetGlobal, 2),
            op(Opcode::End),
        ],
    );
    assert_eq!(
        decompile_fixture(&main),
        concat!(
            "g(function()\n",
            "    h()\n",
            "end)\n",
            "t = {\n",
            "    1;\n",
            "    f = function(a)\n",
            "        return a\n",
            "    end\n",
            "}\n",
        )
    );
}

#[test]
fn declares_values_left_at_the_end_of_a_function_as_locals() {
    // local x = 1
    //
    // `close_func` emits no `OP_POP` for the outermost block's locals, so the
    // value stays on the stack until `OP_END`.
    let main = function(1, &[], vec![], vec![s(Opcode::PushInt, 1), op(Opcode::End)]);
    assert_eq!(decompile_fixture(&main), "local a = 1\n");
}

#[test]
fn uses_valid_debug_names_and_generates_the_others() {
    // local x = 1 local y = 2, with `y` renamed to `end` in the debug
    // information. `end` cannot name a local, so a name is generated.
    let main = FunctionFixture {
        locals: &[("x", 1, 3), ("end", 2, 3)],
        ..function(
            2,
            &[],
            vec![],
            vec![
                s(Opcode::PushInt, 1),
                s(Opcode::PushInt, 2),
                op(Opcode::End),
            ],
        )
    };
    assert_eq!(decompile_fixture(&main), "local x = 1\nlocal a = 2\n");
}

#[test]
fn rejects_upvalues_in_a_function_without_them() {
    // The main chunk cannot have upvalues: `%x` there is a syntax error.
    let main = function(
        1,
        &[],
        vec![],
        vec![
            u(Opcode::PushUpvalue, 0),
            u(Opcode::Return, 0),
            op(Opcode::End),
        ],
    );
    let error = decompile_error(&main);
    assert!(
        error.contains("upvalue 0 is read by a function without upvalues"),
        "{error}"
    );
}

#[test]
fn rejects_upvalues_beyond_those_captured() {
    // The closure captures one upvalue, but its function reads a second.
    // The error names the nested function.
    let main = function(
        2,
        &["x", "f"],
        vec![function(
            1,
            &[],
            vec![],
            vec![
                u(Opcode::PushUpvalue, 1),
                u(Opcode::Return, 0),
                op(Opcode::End),
            ],
        )],
        vec![
            u(Opcode::GetGlobal, 0),
            ab(Opcode::Closure, 0, 1),
            u(Opcode::SetGlobal, 1),
            op(Opcode::End),
        ],
    );
    let error = decompile_error(&main);
    assert!(
        error.contains("\"fixture\".kproto[0]@ip0")
            && error.contains("upvalue 1 is out of range: the closure captures 1"),
        "{error}"
    );
}

#[test]
fn rejects_upvalues_that_are_not_variables() {
    // `pushclosure` only pushes variables as upvalues; a constant has no
    // name for `%name` to refer to.
    let main = function(
        2,
        &["f"],
        vec![function(
            1,
            &[],
            vec![],
            vec![
                u(Opcode::PushUpvalue, 0),
                u(Opcode::Return, 0),
                op(Opcode::End),
            ],
        )],
        vec![
            s(Opcode::PushInt, 1),
            ab(Opcode::Closure, 0, 1),
            u(Opcode::SetGlobal, 0),
            op(Opcode::End),
        ],
    );
    let error = decompile_error(&main);
    assert!(
        error.contains("upvalue 0 of the closure, pushed at ip0, is not a local or global"),
        "{error}"
    );
}

/// Instructions of the statement `t:m()` in a function whose first two
/// strings are `t` and `m`.
fn call_method() -> Vec<u64> {
    vec![
        u(Opcode::GetGlobal, 0),
        u(Opcode::PushSelf, 1),
        ab(Opcode::Call, 0, 0),
    ]
}

/// Chunk of `function t.m` with the given function, followed by the
/// instructions in `rest`.
fn store_in_field<'a>(method: FunctionFixture<'a>, rest: Vec<u64>) -> FunctionFixture<'a> {
    let mut instructions = vec![
        u(Opcode::GetGlobal, 0),
        u(Opcode::PushString, 1),
        ab(Opcode::Closure, 0, 0),
        ab(Opcode::SetTable, 3, 3),
    ];
    instructions.extend(rest);
    instructions.push(op(Opcode::End));
    function(3, &["t", "m", "self"], vec![method], instructions)
}

/// Function with parameters `a, b` that returns them.
fn returns_its_parameters<'a>() -> FunctionFixture<'a> {
    FunctionFixture {
        num_params: 2,
        ..function(
            4,
            &[],
            vec![],
            vec![
                u(Opcode::GetLocal, 0),
                u(Opcode::GetLocal, 1),
                u(Opcode::Return, 2),
                op(Opcode::End),
            ],
        )
    }
}

fn decompile_inferring_self(main: &FunctionFixture) -> String {
    decompile_with(&main.chunk(), true)
        .unwrap_or_else(|error| panic!("fixture should decompile: {error}"))
}

#[test]
fn infers_self_of_called_methods_only_when_enabled() {
    // function t:m(b) return self, b end t:m()
    let main = store_in_field(returns_its_parameters(), call_method());
    assert_eq!(
        decompile_fixture(&main),
        "function t.m(a, b)\n    return a, b\nend\nt:m()\n"
    );
    assert_eq!(
        decompile_inferring_self(&main),
        "function t:m(a)\n    return self, a\nend\nt:m()\n"
    );
}

#[test]
fn infers_self_from_calls_in_other_functions() {
    // function t:m(b) return self, b end function t() t:m() end
    let mut main = store_in_field(
        returns_its_parameters(),
        vec![ab(Opcode::Closure, 1, 0), u(Opcode::SetGlobal, 0)],
    );
    let mut instructions = call_method();
    instructions.push(op(Opcode::End));
    main.protos
        .push(function(2, &["t", "m"], vec![], instructions));
    let source = decompile_inferring_self(&main);
    assert!(source.starts_with("function t:m(a)\n"), "{source}");
}

#[test]
fn does_not_infer_self_without_a_call_or_a_parameter() {
    // function t.m(a, b) return a, b end
    let uncalled = store_in_field(returns_its_parameters(), vec![]);
    let source = decompile_inferring_self(&uncalled);
    assert!(source.starts_with("function t.m(a, b)\n"), "{source}");

    // function t.m() end t:m()
    let no_params = store_in_field(
        function(1, &[], vec![], vec![op(Opcode::End)]),
        call_method(),
    );
    let source = decompile_inferring_self(&no_params);
    assert!(source.starts_with("function t.m()\n"), "{source}");
}

#[test]
fn does_not_infer_self_in_chunks_with_a_global_self() {
    // function t.m(a, b) return a, b end t:m() self = 1
    let mut rest = call_method();
    rest.extend([s(Opcode::PushInt, 1), u(Opcode::SetGlobal, 2)]);
    let main = store_in_field(returns_its_parameters(), rest);
    let source = decompile_inferring_self(&main);
    assert!(source.starts_with("function t.m(a, b)\n"), "{source}");
}

#[test]
fn does_not_infer_self_of_a_method_that_captures_self() {
    // function t:m() function t.m(a) return %self end end t:m()
    //
    // `%self` would be an error in a function with its own `self`.
    let inner = FunctionFixture {
        num_params: 1,
        ..function(
            2,
            &[],
            vec![],
            vec![
                u(Opcode::PushUpvalue, 0),
                u(Opcode::Return, 1),
                op(Opcode::End),
            ],
        )
    };
    let outer = FunctionFixture {
        num_params: 1,
        ..function(
            4,
            &["t", "m"],
            vec![inner],
            vec![
                u(Opcode::GetGlobal, 0),
                u(Opcode::PushString, 1),
                u(Opcode::GetLocal, 0),
                ab(Opcode::Closure, 0, 1),
                ab(Opcode::SetTable, 3, 3),
                op(Opcode::End),
            ],
        )
    };
    assert_eq!(
        decompile_inferring_self(&store_in_field(outer, call_method())),
        concat!(
            "function t:m()\n",
            "    function t.m(a)\n",
            "        return %self\n",
            "    end\n",
            "end\n",
            "t:m()\n",
        )
    );
}

#[test]
fn does_not_infer_self_in_table_constructors() {
    // t = {m = function(a, b) return a, b end} t:m()
    let mut instructions = vec![
        u(Opcode::CreateTable, 1),
        u(Opcode::PushString, 1),
        ab(Opcode::Closure, 0, 0),
        u(Opcode::SetMap, 1),
        u(Opcode::SetGlobal, 0),
    ];
    instructions.extend(call_method());
    instructions.push(op(Opcode::End));
    let main = function(3, &["t", "m"], vec![returns_its_parameters()], instructions);
    let source = decompile_inferring_self(&main);
    assert!(source.contains("m = function(a, b)\n"), "{source}");
}

#[test]
fn debug_names_take_precedence_over_inferring_self() {
    // function t.m(x, y) return x, y end t:m()
    let method = FunctionFixture {
        locals: &[("x", 0, 3), ("y", 0, 3)],
        ..returns_its_parameters()
    };
    let source = decompile_inferring_self(&store_in_field(method, call_method()));
    assert!(source.starts_with("function t.m(x, y)\n"), "{source}");
}
