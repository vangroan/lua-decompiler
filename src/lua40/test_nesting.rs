//! End-to-end tests for long and deeply nested code.
//!
//! Code that is long in the source, such as a chain of `elseif` clauses, must
//! not become recursion that is as deep as the chain is long. Code that is
//! nested in the source is parsed recursively, up to a limit. Either way, no
//! input may overflow the call stack: that ends the process, and the tests.
//!
//! The fixtures are too long to list, so each is generated from the
//! instructions that the reference compiler (`luac -s`) produces for one link
//! or level.

use super::decoder::Opcode;
use super::test_support::{ab, decompile, make_frame_chunk, op, s, u, FunctionFixture};
use super::Options;
use crate::errors::ErrorKind;

/// Strings of the fixtures, by the index that the instructions use.
const STRINGS: [&[u8]; 3] = [b"a", b"x", b"b"];
const A: u32 = 0;
const X: u32 = 1;
const B: u32 = 2;

fn decompile_main(instructions: &[u64]) -> Result<String, String> {
    decompile(&make_frame_chunk(0, 2, &STRINGS, instructions))
}

/// Jump offset over `count` instructions.
fn over(count: usize) -> i32 {
    i32::try_from(count).expect("fixture jumps should fit")
}

#[test]
fn parses_long_elseif_chains() {
    // if a then x = 0 elseif a then x = 1 elseif a then x = 2 ... end
    const CLAUSES: usize = 1_000;
    const CLAUSE_LENGTH: usize = 5;
    let length = CLAUSES * CLAUSE_LENGTH;
    let mut instructions = Vec::new();
    let mut expected = String::new();
    for index in 0..CLAUSES {
        let value = over(index);
        let next_clause = (index + 1) * CLAUSE_LENGTH;
        instructions.extend([
            u(Opcode::GetGlobal, A),
            s(Opcode::JumpFalse, 3),
            s(Opcode::PushInt, value),
            u(Opcode::SetGlobal, X),
            // Over the remaining clauses. The last clause would have no such
            // jump without the `else` block that follows here.
            s(Opcode::Jump, over(length + 2 - next_clause)),
        ]);
        let keyword = if index == 0 { "if" } else { "elseif" };
        expected.push_str(&format!("{keyword} a then\n    x = {value}\n"));
    }
    instructions.extend([s(Opcode::PushInt, -1), u(Opcode::SetGlobal, X), 0]);
    expected.push_str("else\n    x = -1\nend\n");
    assert_eq!(decompile_main(&instructions).as_ref(), Ok(&expected));
}

#[test]
fn writes_long_expression_chains() {
    const LINKS: usize = 20_000;
    let chain = |link: &[u64]| {
        let mut instructions = vec![u(Opcode::GetGlobal, A)];
        instructions.extend(link.repeat(LINKS));
        instructions.extend([u(Opcode::SetGlobal, X), 0]);
        decompile_main(&instructions)
    };

    // x = a + b + b ...
    let sum = chain(&[u(Opcode::GetGlobal, B), op(Opcode::Add)]);
    let expected = format!("x = {}a{}\n", "(".repeat(LINKS), " + b)".repeat(LINKS));
    assert_eq!(sum, Ok(expected));
    // x = a.b.b ...
    let fields = chain(&[u(Opcode::GetDotted, B)]);
    assert_eq!(fields, Ok(format!("x = a{}\n", ".b".repeat(LINKS))));
    // x = a()() ...
    let calls = chain(&[ab(Opcode::Call, 0, 1)]);
    assert_eq!(calls, Ok(format!("x = a{}\n", "()".repeat(LINKS))));
    // x = - - a ...
    let minuses = chain(&[op(Opcode::Minus)]);
    let expected = format!("x = {}a{}\n", "(-".repeat(LINKS), ")".repeat(LINKS));
    assert_eq!(minuses, Ok(expected));
}

#[test]
fn parses_long_chains_of_conditions() {
    // x = a and a ... and b
    //
    // Each `and` keeps `a` and jumps to the end when it is `nil`.
    const VALUES: usize = 1_000;
    let mut instructions = Vec::new();
    for index in 0..VALUES {
        instructions.extend([
            u(Opcode::GetGlobal, A),
            s(Opcode::JumpOnFalse, over(2 * (VALUES - index) - 1)),
        ]);
    }
    instructions.extend([u(Opcode::GetGlobal, B), u(Opcode::SetGlobal, X), 0]);
    let expected = format!("x = {}b{}\n", "(a and ".repeat(VALUES), ")".repeat(VALUES));
    assert_eq!(decompile_main(&instructions), Ok(expected));

    // if a and a ... then x = 1 end
    //
    // The condition is longer than the parser reads as one, so it is written
    // as several nested `if`s, which compile to the same instructions.
    const TESTS: usize = 1_200;
    let mut instructions = Vec::new();
    for index in 0..TESTS {
        instructions.extend([
            u(Opcode::GetGlobal, A),
            s(Opcode::JumpFalse, over(2 * (TESTS - index))),
        ]);
    }
    instructions.extend([s(Opcode::PushInt, 1), u(Opcode::SetGlobal, X), 0]);
    let source = decompile_main(&instructions).expect("a long condition should decompile");
    let tests = source.matches(" and ").count() + source.matches("if ").count();
    assert_eq!(tests, TESTS);
}

/// Chunk of `if a then x = 1 if a then x = 1 ... end end`, `depth` deep.
fn nested_ifs(depth: usize) -> Vec<u8> {
    let mut instructions = Vec::new();
    for index in 0..depth {
        // The test, its block and the nested statements, up to the final
        // `OP_END`. Each level has 4 instructions.
        instructions.extend([
            u(Opcode::GetGlobal, A),
            s(Opcode::JumpFalse, over(4 * (depth - index) - 2)),
            s(Opcode::PushInt, 1),
            u(Opcode::SetGlobal, X),
        ]);
    }
    instructions.push(0);
    make_frame_chunk(0, 2, &STRINGS, &instructions)
}

/// Chunk of `x = function() x = function() ... end end`, `depth` deep.
fn nested_functions(depth: usize) -> Vec<u8> {
    let function = |protos: Vec<FunctionFixture<'static>>| {
        let mut instructions = Vec::new();
        if !protos.is_empty() {
            instructions.extend([ab(Opcode::Closure, 0, 0), u(Opcode::SetGlobal, 0)]);
        }
        instructions.push(0);
        FunctionFixture {
            num_params: 0,
            is_vararg: false,
            max_stack: 2,
            strings: &["x"],
            locals: &[],
            protos,
            instructions,
        }
    };
    let innermost = function(vec![]);
    let main = (0..depth).fold(innermost, |nested, _| function(vec![nested]));
    main.chunk()
}

#[test]
fn limits_the_nesting_of_blocks_and_functions() {
    // The main chunk is the first of 200 levels.
    let source = decompile(&nested_ifs(199)).expect("199 nested blocks should decompile");
    assert_eq!(source.matches("if a then").count(), 199);
    let source = decompile(&nested_functions(199)).expect("199 nested functions should decompile");
    assert_eq!(source.matches("function x()").count(), 199);

    for chunk in [nested_ifs(200), nested_functions(200)] {
        let error = decompile(&chunk).expect_err("200 nested levels should be rejected");
        assert!(
            error.contains("code is nested more than 200 levels deep"),
            "{error}"
        );
    }
    // Far past the limit, where the recursion would overflow the stack.
    decompile(&nested_ifs(20_000)).expect_err("20,000 nested levels should be rejected");
}

#[test]
fn max_nesting_sets_the_limit_of_blocks_and_functions() {
    let options = |max_nesting| Options {
        max_nesting,
        ..Options::default()
    };
    // The main chunk is a level too. Nested functions have their own parsers,
    // which must use the same limit.
    for chunk in [nested_ifs(4), nested_functions(4)] {
        super::decompile(&chunk, &options(5)).expect("5 levels should decompile");
        let error = super::decompile(&chunk, &options(4)).expect_err("5 levels exceed 4");
        assert!(matches!(error.kind(), ErrorKind::Parser(_)), "{error}");
        assert!(
            error.to_string().contains("nested more than 4 levels deep"),
            "{error}"
        );
    }

    // Above the default.
    super::decompile(&nested_ifs(210), &options(211)).expect("211 levels should decompile");
}

#[test]
fn max_proto_depth_sets_the_limit_of_nested_functions() {
    let options = |max_proto_depth| Options {
        max_proto_depth,
        ..Options::default()
    };
    // The main function is at depth 0.
    super::decompile(&nested_functions(0), &options(0)).expect("depth 0 should decompile");
    let chunk = nested_functions(4);
    super::decompile(&chunk, &options(4)).expect("depth 4 should decompile");
    let error = super::decompile(&chunk, &options(3)).expect_err("depth 4 exceeds 3");
    assert!(matches!(error.kind(), ErrorKind::Decoder(_)), "{error}");
    assert!(
        error.to_string().contains("prototype nesting exceeds 3"),
        "{error}"
    );

    // Blocks do not count.
    super::decompile(&nested_ifs(4), &options(0)).expect("blocks are not functions");
}
