//! Round-trip tests against the reference Lua 4.0 compiler.
//!
//! A round trip decompiles a function, compiles the decompiled source with
//! the reference compiler, and checks that the result has the same
//! instructions and constant tables as the original. Equal bytecode shows
//! that the source keeps the original's behavior, which a decompile that
//! merely succeeds does not.
//!
//! The tests are ignored by default because they need tools that a plain
//! `cargo test` does not build or have:
//!
//! ```text
//! cargo build -p luac40 --release
//! cargo test -- --ignored round_trip
//! ```
//!
//! The compiler is `target/{release,debug}/luac40`, or the path in the
//! `LUAC40` environment variable. The corpus test also needs the local game
//! scripts under `data/aquanox`, which are not committed. The test suite
//! that comes with Lua 4.0 is in `vendor/lua40/test`.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::decoder::{Decoder, Proto};
use super::{Parser, Scribe};

/// Mismatches printed in full before a test fails.
const MISMATCHES_SHOWN: usize = 10;

/// Lua sources whose compiled main chunks must survive a round trip.
///
/// They cover each construct the decompiler reconstructs.
const FIXTURES: [&str; 64] = [
    // Statements and expressions.
    "x = 1 y = -2.5 z = \"text\\n\" w = nil",
    "x = (a + 1) * b / c ^ 2 - -d",
    "local a = 1 local b = a + 2 print(a, b)",
    "t = {1, 2, 3; x = 4, [\"y z\"] = 5} t.a.b = t[1] obj:method(t.x, 2)",
    "s = a .. b",
    "x = (-2) ^ 2 y = (-2.5) ^ -2 z = -2 ^ 2 w = -(-2.5) v = a ^ -b - -2.5 u = (-a) ^ (-2) ^ b",
    "s = \"caf\\233\" .. \"\\195\\169\" .. \"\\194\\1332\" .. \"\\0001\\2552\" t[\"\\233\"] = {[\"\\255\"] = 1}",
    // Conditions.
    "if a then x = 1 elseif b then x = 2 else x = 3 end",
    "if a then if b then x = 1 end else x = 2 end",
    "while z do if a then f() elseif b and c then local x = f() g(x) elseif d then while e do h() end elseif not e then break end end",
    "if a then f() else while b do g() end end if a then f() else if b then g() end h() end if a then f() else x = b and c if x then g() end end if a then f() elseif f(b and c) then g() end",
    "if a and b or c then x = 1 end if not a then x = 2 end",
    "if a == 1 or a ~= b and a < c then f() end if a <= 1 and a > 2 or a >= 3 then g() end",
    "x = a and b y = a or b z = a < b w = not a or not b",
    "x = a and b or c y = a < b and c or d z = a and b < c or d w = (a or b) and (c or d)",
    "x = not not a or b y = c and not not a and b z = not not not a or b if not not a then f() end",
    "f(a and b or c, not (a and b or c)) if f(a and b or c) then g((a and b or c) + 1) end",
    // Loops.
    "while a < 10 do a = a + 1 end",
    "while 1 do if a then break end a = a + 1 end",
    "while a do if b then x = 1 end end",
    "while a do local t = b if t then break end end",
    "while a do local t = b if t then t.x = 1 break end t.x = 2 end",
    "while a do local t = b if t then t.x, a = 1, 2 break end t.x, t.y = 1, 2 end",
    "repeat a = a + 1 until a > 10",
    "repeat while a do b = 1 end until c repeat while a do b = 1 end x = 2 until c and d",
    "repeat repeat a = 1 until b x = 1 until c or d repeat while 1 do a = 1 end until b",
    "for i = 1, 10 do f(i) end for i = 10, 1, -1 do f(i) end for k, v in t do f(k, v) end",
    "while a do for i = 1, 2 do if b then break end end end if a then for k, v in t do f() end else g() end",
    "if z then repeat f() until a or b else g() end while z do repeat f() until a and b or c end",
    "while a do f() if b or c then break end g() end while a do if b or c then break end g() end",
    "repeat if a then break end b = 1 until c repeat if a then b = 1 else break end until c",
    "repeat f() if a then g() end break until b repeat if a then break end f() until (b or c) and d",
    "while a do local t = 1 do f() break end local x, y g(x) end do return 1 end g() \
     while z do if a then f() else do break end g() end h() end if a then f() else repeat do break end g() until b end while z do if a then if b then f() end h() else do break end g() end end \
     while z do if a then if b then f() else do break end g() end h() else do break end g() end end",
    "while z do if a then if b then break end else break end end \
     repeat if a then if b then break end f() else do break end g() end until c",
    "repeat if a then f() end do break end if b then break end until c \
     while 1 do do break end if a then f() end break end",
    "repeat if a then f() if b then f() end do break end else do break end end until c \
     repeat if a then f() if b or d then break end else do break end if e then f() break end end until c",
    "repeat if a then repeat do break end do break end until b end until c \
     if a then f() end repeat repeat break until b until c",
    // Functions, parameters and varargs.
    "function f(a, b) return a + b end function g() end",
    "function t.f(x) return x end function t:m(y) return self.v + y end",
    "function v(a, ...) return arg end function w(...) local n = arg.n return n end",
    "local f = function(x) return x * 2 end g(f, function() h() end)",
    "t = {1, function() end; x = function(a) return a end}",
    // Methods that the chunk calls, which `infer_self` finds. A method in a
    // method can read the outer `self` only under another name, and a global
    // `self` must stay reachable.
    "function t:m(y) return self.v + y end function t:n(...) return self:m(arg.n) end t:n(1)",
    "function t:m() function u.m(a) return %self, a end return self end t:m()",
    "function t:m() function u:m() return self end return self end t:m()",
    "function t.m(a) return a, self end t:m()",
    "function t.m(a) return function() return self end end t:m()",
    "function t.m() return 1 end t.k = {m = function(a) return a end} t:m()",
    // Upvalues, and generated names that must not capture globals.
    "local x = 1 function f(a) return %x + %y + a end",
    "local a = 1 function f(b) local c = b return %a + c + d end e = a",
    "local x = 1 function f(y) return y end g(x)",
    // Calls that keep all of their results.
    "f(a, g(b)) x = h(g()) o:m(g(), k(1, l())) if f(g()) then h() end",
    "function r(x) return x, g(x) end function s(...) return h(unpack(arg)) end",
    "local x = 1 return x, f(x, g())",
    // Multiple assignment and declarations.
    "a, b = b, a t.x, a, u[k] = 1, 2, 3 a, t.x = 1, 2 a = 1, 2 a, b, c = 1",
    "a, b = f() local c, d = f() local e, g = 1, f() a = f(), g()",
    "local p, q a, p, q = 1 p, q = q, p t[p], t[q] = t[q], t[p]",
    // Blocks and their locals.
    "do local x = 1 end do local x = f() end local y = 2 do local y = y g(y) end g(y)",
    "local a, b = 1, 2, 3 local c = f(), 4, g() do local d do local e end end",
    "while a do if b then local x = f() else local y end do local z = 1 t.x = z end break end",
    "for k, v in t do do local x = 1 t.x = x end break end",
    // Concatenation chains.
    "s = a .. b .. c .. d s = (a .. b) .. c s = a .. (b .. c) .. d",
    "s = f(a .. b, c) .. g() .. \"x\"",
    "local s = \"a\" .. (b or c) .. e .. (d and f)",
];

/// Ways to round trip a source: whether to strip its chunk, and whether to
/// infer `self`, which only affects stripped chunks.
const MODES: [(bool, bool); 3] = [(false, false), (true, false), (true, true)];

/// The reference compiler, `luac` 4.0, built by the `luac40` crate.
struct Luac {
    program: PathBuf,
    /// Directory for compiled output, removed when the compiler is dropped.
    scratch: PathBuf,
}

impl Luac {
    /// Find the compiler, or panic with instructions to build it.
    fn locate() -> Luac {
        let program = std::env::var_os("LUAC40").map(PathBuf::from).or_else(|| {
            let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
            let file = format!("luac40{}", std::env::consts::EXE_SUFFIX);
            ["release", "debug"]
                .iter()
                .map(|profile| target.join(profile).join(&file))
                .find(|path| path.is_file())
        });
        let Some(program) = program.filter(|path| path.is_file()) else {
            panic!(
                "the reference compiler is missing: run `cargo build -p luac40 --release` \
                 or set LUAC40 to its path"
            );
        };
        static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);
        let scratch = std::env::temp_dir().join(format!(
            "lua-decompiler-round-trip-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&scratch).expect("scratch directory should be creatable");
        Luac { program, scratch }
    }

    /// Compile Lua source into a chunk, with or without debug information.
    fn compile(&self, source: &str, strip: bool) -> Result<Vec<u8>, String> {
        let output = self.scratch.join("out.luac");
        let mut command = Command::new(&self.program);
        if strip {
            command.arg("-s");
        }
        // `-` reads the source from standard input.
        let mut child = command
            .arg("-o")
            .arg(&output)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run {}: {error}", self.program.display()))?;
        child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(source.as_bytes())
            .map_err(|error| format!("cannot write source to luac: {error}"))?;
        let result = child
            .wait_with_output()
            .map_err(|error| format!("luac did not finish: {error}"))?;
        if !result.status.success() {
            return Err(String::from_utf8_lossy(&result.stderr).trim().to_owned());
        }
        fs::read(&output).map_err(|error| format!("cannot read compiled chunk: {error}"))
    }
}

impl Drop for Luac {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

/// The parts of a function that decompiled source must reproduce, including
/// its nested functions.
///
/// Debug information (names, lines, source) is left out: it does not change
/// behavior, and stripped chunks have none.
#[derive(Debug, PartialEq)]
struct Bytecode {
    num_params: u32,
    is_vararg: bool,
    max_stack: u32,
    ops: Vec<String>,
    /// String constants, with bytes that are not printable ASCII escaped.
    strings: Vec<String>,
    /// Number constants as bit patterns, so that equality is exact.
    numbers: Vec<u64>,
    protos: Vec<Bytecode>,
}

impl Bytecode {
    fn of(proto: &Proto) -> Bytecode {
        Bytecode {
            num_params: proto.num_params,
            is_vararg: proto.is_vararg,
            max_stack: proto.max_stack,
            ops: proto.ops.iter().map(ToString::to_string).collect(),
            strings: proto
                .constants
                .strings
                .iter()
                .map(|string| string.escape_ascii().to_string())
                .collect(),
            numbers: proto
                .constants
                .numbers
                .iter()
                .map(|n| n.to_bits())
                .collect(),
            protos: proto.constants.protos.iter().map(Bytecode::of).collect(),
        }
    }

    /// Describe how `recompiled` differs from `self`, the original, at the
    /// first function of the tree that differs.
    fn describe_difference(&self, recompiled: &Bytecode) -> String {
        let mut text = String::new();
        self.describe_first_difference(recompiled, "function", &mut text);
        text
    }

    /// Describe the first difference in the function trees of `self` and
    /// `recompiled`, the function at `path` itself first.
    fn describe_first_difference(&self, recompiled: &Bytecode, path: &str, text: &mut String) {
        let own_differs = (
            self.num_params,
            self.is_vararg,
            self.max_stack,
            &self.ops,
            &self.strings,
            &self.numbers,
            self.protos.len(),
        ) != (
            recompiled.num_params,
            recompiled.is_vararg,
            recompiled.max_stack,
            &recompiled.ops,
            &recompiled.strings,
            &recompiled.numbers,
            recompiled.protos.len(),
        );
        if !own_differs {
            for (index, (original, other)) in self.protos.iter().zip(&recompiled.protos).enumerate()
            {
                if original != other {
                    let path = format!("{path}.kproto[{index}]");
                    original.describe_first_difference(other, &path, text);
                    return;
                }
            }
            return;
        }
        let _ = writeln!(text, "{path}:");
        if (self.num_params, self.is_vararg, self.max_stack)
            != (
                recompiled.num_params,
                recompiled.is_vararg,
                recompiled.max_stack,
            )
        {
            let _ = writeln!(
                text,
                "params/vararg/max stack: {}/{}/{} -> {}/{}/{}",
                self.num_params,
                self.is_vararg,
                self.max_stack,
                recompiled.num_params,
                recompiled.is_vararg,
                recompiled.max_stack
            );
        }
        if self.protos.len() != recompiled.protos.len() {
            let _ = writeln!(
                text,
                "nested functions: {} -> {}",
                self.protos.len(),
                recompiled.protos.len()
            );
        }
        if self.strings != recompiled.strings {
            let _ = writeln!(
                text,
                "strings: {:?} -> {:?}",
                self.strings, recompiled.strings
            );
        }
        if self.numbers != recompiled.numbers {
            let _ = writeln!(text, "number constants differ");
        }
        let _ = writeln!(text, "      {:<32} recompiled", "original");
        for index in 0..self.ops.len().max(recompiled.ops.len()) {
            let original = self.ops.get(index).map_or("", String::as_str);
            let other = recompiled.ops.get(index).map_or("", String::as_str);
            let marker = if original == other { ' ' } else { '*' };
            let _ = writeln!(text, "{marker}{index:4} {original:<32} {other}");
        }
    }
}

fn decode(chunk: &[u8]) -> Proto {
    Decoder::new(chunk)
        .decode()
        .unwrap_or_else(|error| panic!("reference compiler output should decode: {error}"))
}

/// Decompiled function, with its nested functions.
struct Decompiled {
    /// Source of the function body.
    body: String,
    /// Parameter list as written in a function header, such as `a, b, ...`.
    params: String,
}

fn decompile(proto: &Proto, infer_self: bool) -> Result<Decompiled, String> {
    let syntax = Parser::new(proto)
        .infer_self(infer_self)
        .parse()
        .map_err(|error| error.to_string())?;
    let mut body = String::new();
    Scribe::new()
        .fmt_syntax(&mut body, &syntax)
        .map_err(|error| error.to_string())?;
    let mut params: Vec<String> = syntax.params.iter().map(ToString::to_string).collect();
    if syntax.is_vararg {
        params.push("...".to_owned());
    }
    Ok(Decompiled {
        body,
        params: params.join(", "),
    })
}

/// Wrap a decompiled function body in a function statement named `name`.
fn wrap_function(decompiled: &Decompiled, name: &str) -> String {
    format!(
        "function {name}({})\n{}end\n",
        decompiled.params, decompiled.body
    )
}

/// Function that failed its round trip.
struct Mismatch {
    location: String,
    source: String,
    reason: String,
}

/// Fail with a report of the mismatches, if there are any.
fn assert_no_mismatches(mismatches: &[Mismatch], checked: usize) {
    if mismatches.is_empty() {
        return;
    }
    let mut report = String::new();
    for mismatch in mismatches.iter().take(MISMATCHES_SHOWN) {
        let _ = writeln!(
            report,
            "--- {}\n{}\n{}",
            mismatch.location, mismatch.source, mismatch.reason
        );
    }
    panic!(
        "{report}{} of {checked} function trees do not compile back to their original bytecode \
         (the first {} are shown)",
        mismatches.len(),
        mismatches.len().min(MISMATCHES_SHOWN)
    );
}

/// Compile `source`, decompile it, and check that the result compiles back
/// to the same bytecode. `name` identifies the source in failure reports.
///
/// `infer_self` is the setting of [`Parser::infer_self`].
fn round_trip_source(
    luac: &Luac,
    name: &str,
    source: &str,
    strip: bool,
    infer_self: bool,
) -> Result<(), Box<Mismatch>> {
    let original = decode(
        &luac
            .compile(source, strip)
            .unwrap_or_else(|error| panic!("{name} should compile: {error}")),
    );
    let mismatch = |source: String, reason: String| {
        Box::new(Mismatch {
            location: format!("{name} (stripped: {strip}, infer self: {infer_self})"),
            source,
            reason,
        })
    };
    let decompiled = decompile(&original, infer_self)
        .map_err(|error| mismatch(source.to_owned(), format!("does not decompile: {error}")))?
        .body;
    let chunk = match luac.compile(&decompiled, strip) {
        Ok(chunk) => chunk,
        Err(error) => return Err(mismatch(decompiled, format!("does not compile: {error}"))),
    };
    let expected = Bytecode::of(&original);
    let actual = Bytecode::of(&decode(&chunk));
    if expected != actual {
        return Err(mismatch(decompiled, expected.describe_difference(&actual)));
    }
    Ok(())
}

#[test]
#[ignore = "needs the luac40 compiler: cargo build -p luac40 --release"]
fn round_trip_fixtures() {
    let luac = Luac::locate();
    let mut mismatches = Vec::new();
    let mut checked = 0;
    for fixture in FIXTURES {
        // With debug information the decompiler uses the original local
        // names; without it, generated ones, or an inferred `self`.
        for (strip, infer_self) in MODES {
            checked += 1;
            let name = format!("{fixture:?}");
            if let Err(mismatch) = round_trip_source(&luac, &name, fixture, strip, infer_self) {
                mismatches.push(*mismatch);
            }
        }
    }
    assert_no_mismatches(&mismatches, checked);
}

/// Scripts of the Lua 4.0 test suite that do not survive a round trip yet,
/// as paths under `vendor/lua40/test` with a part of the expected reason.
///
/// `round_trip_lua_test_suite` fails when one of them starts to pass or
/// fails in another way, so that this list stays accurate.
const SUITE_KNOWN_FAILURES: &[(&str, &str)] = &[];

/// Round trip every script of the test suite that comes with Lua 4.0.
#[test]
#[ignore = "needs the luac40 compiler: cargo build -p luac40 --release"]
fn round_trip_lua_test_suite() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/lua40/test");
    let luac = Luac::locate();
    let scripts = find_files(&root, "lua");
    assert!(!scripts.is_empty(), "no scripts under {}", root.display());

    let mut names = Vec::new();
    let mut mismatches = Vec::new();
    let mut checked = 0;
    for path in &scripts {
        let source = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let name = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .display()
            .to_string()
            .replace('\\', "/");
        let known_failure = SUITE_KNOWN_FAILURES
            .iter()
            .find(|(script, _)| *script == name)
            .map(|(_, reason)| *reason);
        for (strip, infer_self) in MODES {
            checked += 1;
            match (
                round_trip_source(&luac, &name, &source, strip, infer_self),
                known_failure,
            ) {
                (Ok(()), None) => {}
                (Err(mismatch), Some(reason)) if mismatch.reason.contains(reason) => {}
                (Err(mismatch), _) => mismatches.push(*mismatch),
                (Ok(()), Some(_)) => panic!(
                    "{name} (stripped: {strip}, infer self: {infer_self}) now survives its round trip: \
                     remove it from SUITE_KNOWN_FAILURES"
                ),
            }
        }
        names.push(name);
    }
    for (script, _) in SUITE_KNOWN_FAILURES {
        assert!(
            names.iter().any(|name| name == script),
            "{script} in SUITE_KNOWN_FAILURES is not in the test suite"
        );
    }
    println!(
        "round trip: {} scripts of the Lua 4.0 test suite, {} known failures",
        scripts.len(),
        SUITE_KNOWN_FAILURES.len()
    );
    assert_no_mismatches(&mismatches, checked);
}

/// Function of the corpus that the decompiler can reconstruct on its own,
/// together with its nested functions.
struct Candidate<'p> {
    location: String,
    proto: &'p Proto,
    decompiled: Decompiled,
}

/// Count the functions in the tree rooted at `proto`.
fn function_count(proto: &Proto) -> usize {
    1 + proto
        .constants
        .protos
        .iter()
        .map(function_count)
        .sum::<usize>()
}

/// Collect the largest function trees under `proto` that decompile, and
/// count the functions that do not.
///
/// A function that decompiles is checked with all its nested functions,
/// which are decompiled as part of it. One that does not is skipped, and
/// its nested functions are tried on their own; those that read upvalues
/// then fail too, because they can only be decompiled within the function
/// that creates them.
fn collect_candidates<'p>(
    proto: &'p Proto,
    location: String,
    candidates: &mut Vec<Candidate<'p>>,
    skipped: &mut usize,
) {
    if let Ok(decompiled) = decompile(proto, false) {
        candidates.push(Candidate {
            location,
            proto,
            decompiled,
        });
        return;
    }
    *skipped += 1;
    for (index, nested) in proto.constants.protos.iter().enumerate() {
        collect_candidates(
            nested,
            format!("{location}.kproto[{index}]"),
            candidates,
            skipped,
        );
    }
}

/// Compile each candidate wrapped in a function and compare it with its
/// original, recording failures in `mismatches`.
///
/// All candidates of one chunk are compiled together, which is much faster
/// than one compiler run each. If that fails, they are retried one by one so
/// that the failure is attributed to the right function.
fn check_candidates(luac: &Luac, candidates: &[Candidate], mismatches: &mut Vec<Mismatch>) {
    let wrapped: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            wrap_function(&candidate.decompiled, &format!("__round_trip_{index}"))
        })
        .collect();
    // Batch output has one nested function per candidate, in order.
    if let Ok(chunk) = luac.compile(&wrapped.concat(), true) {
        let main = decode(&chunk);
        if main.constants.protos.len() == candidates.len() {
            for ((candidate, compiled), source) in candidates
                .iter()
                .zip(main.constants.protos.iter())
                .zip(&wrapped)
            {
                compare(candidate, Ok(compiled), source, mismatches);
            }
            return;
        }
    }
    for (candidate, source) in candidates.iter().zip(&wrapped) {
        match luac.compile(source, true) {
            Ok(chunk) => {
                let main = decode(&chunk);
                match main.constants.protos.first() {
                    Some(compiled) => compare(candidate, Ok(compiled), source, mismatches),
                    None => compare(candidate, Err("no function".into()), source, mismatches),
                }
            }
            Err(error) => compare(candidate, Err(error), source, mismatches),
        }
    }
}

fn compare(
    candidate: &Candidate,
    compiled: Result<&Proto, String>,
    source: &str,
    mismatches: &mut Vec<Mismatch>,
) {
    let reason = match compiled {
        Err(error) => format!("does not compile: {error}"),
        Ok(compiled) => {
            let expected = Bytecode::of(candidate.proto);
            let actual = Bytecode::of(compiled);
            if expected == actual {
                return;
            }
            expected.describe_difference(&actual)
        }
    };
    mismatches.push(Mismatch {
        location: candidate.location.clone(),
        source: source.to_owned(),
        reason,
    });
}

/// Find the files with the given extension under `root`, in a stable order.
fn find_files(root: &Path, extension: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let entries = fs::read_dir(&directory)
            .unwrap_or_else(|error| panic!("cannot list {}: {error}", directory.display()));
        for entry in entries {
            let path = entry.expect("directory entry should be readable").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|found| found == extension) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

#[test]
#[ignore = "needs the luac40 compiler and the local data/aquanox corpus"]
fn round_trip_corpus() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/aquanox");
    assert!(
        root.is_dir(),
        "the corpus is missing: put the game scripts under {}",
        root.display()
    );
    let luac = Luac::locate();
    let mut mismatches = Vec::new();
    let (mut checked, mut skipped, mut covered, mut total) = (0, 0, 0, 0);
    for path in find_files(&root, "sco") {
        let chunk = fs::read(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let main = decode(&chunk);
        let name = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        let mut candidates = Vec::new();
        collect_candidates(
            &main,
            format!("{name}: main"),
            &mut candidates,
            &mut skipped,
        );
        checked += candidates.len();
        covered += candidates
            .iter()
            .map(|candidate| function_count(candidate.proto))
            .sum::<usize>();
        total += function_count(&main);
        check_candidates(&luac, &candidates, &mut mismatches);
    }
    println!(
        "round trip: {} of {checked} decompiled function trees match; they hold {covered} \
         of {total} functions; {skipped} functions do not decompile",
        checked - mismatches.len()
    );
    assert_no_mismatches(&mismatches, checked);
}
