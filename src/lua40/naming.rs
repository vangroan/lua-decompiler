//! Names of local variables, for [`super::parser`].
//!
//! Locals are named from the chunk's debug information when it has it, and
//! are given generated names otherwise. Lua 4.0 resolves names in ways that
//! a careless choice breaks:
//!
//! - A local hides a global of the same name, so a generated name must not
//!   be the name of a global that the function reads or writes.
//! - A nested function may not read a global whose name is a local active
//!   in an enclosing function ("cannot access a variable in outer scope"),
//!   and `%name` is an error when the nested function itself has a visible
//!   local `name`.
//!
//! Generated names therefore avoid every global name and every debug name of
//! the chunk, and the names visible in the enclosing functions. Within one
//! function they are never reused, so each refers to one stack slot only.
//!
//! A value on the operand stack may turn out to be a local only after a
//! nested function in its scope has been parsed and named. That function
//! cannot refer to the local, so sharing a name would be valid, but hard to
//! read. The name of the local then avoids those generated in the nested
//! function instead.

use std::collections::HashSet;
use std::rc::Rc;

use super::ast::is_lua_name;
use super::cfg::Ip;
use super::decoder::{Op, Proto};

/// Characters that generated names are made of.
const ASCII_CHARS: [u8; 26] = *b"abcdefghijklmnopqrstuvwxyz";

/// Names generated in a nested function.
pub(super) struct ClosureNames {
    /// The `OP_CLOSURE` that creates the function.
    pub(super) ip: Ip,
    /// Names generated for the locals of the function and of all functions
    /// nested in it.
    pub(super) names: HashSet<String>,
}

/// Generator of local names for a function whose chunk has no debug names.
pub(super) struct Namer {
    /// Number of candidate names tried so far.
    count: usize,
    /// Names that generated names must avoid in the whole chunk: see
    /// [`reserved_names`].
    reserved: Rc<HashSet<String>>,
    /// Names of the locals visible in the enclosing functions where the
    /// function is created.
    pub(super) outer: HashSet<String>,
    /// Names generated so far.
    pub(super) generated: HashSet<String>,
}

/// Collect the names that generated local names must avoid in a chunk:
/// every global that a function of the chunk reads or writes, every debug
/// local name, and `arg` and `self`, which the language gives fixed
/// meanings in function headers.
pub(super) fn reserved_names(root: &Proto) -> HashSet<String> {
    let mut names: HashSet<String> = ["arg", "self"].map(str::to_owned).into();
    let mut pending = vec![root];
    while let Some(proto) = pending.pop() {
        for op in &proto.ops {
            if let Op::GetGlobal { string_id } | Op::SetGlobal { string_id } = op {
                names.extend(text_constant(proto, *string_id).map(str::to_owned));
            }
        }
        names.extend(proto.locals.iter().map(|local| local.varname.clone()));
        pending.extend(proto.constants.protos.iter());
    }
    names
}

/// Collect the names of the methods that the functions of a chunk call, as in
/// `object:name()`. `OP_PUSHSELF` is emitted for nothing else.
///
/// The result is empty if the chunk uses a global named `self`: a parameter
/// of that name would hide it, or make it an error for a nested function to
/// read it.
pub(super) fn method_names(root: &Proto) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut pending = vec![root];
    while let Some(proto) = pending.pop() {
        for op in &proto.ops {
            match op {
                Op::PushSelf { string_id } => {
                    names.extend(text_constant(proto, *string_id).map(str::to_owned));
                }
                Op::GetGlobal { string_id } | Op::SetGlobal { string_id }
                    if text_constant(proto, *string_id) == Some("self") =>
                {
                    return HashSet::new();
                }
                _ => {}
            }
        }
        pending.extend(proto.constants.protos.iter());
    }
    names
}

/// Look up a string constant that is a name, or `None` if it is missing or not
/// UTF-8. The parser reports an error for such a name when it parses the
/// instruction, so it needs no error here.
fn text_constant(proto: &Proto, string_id: u32) -> Option<&str> {
    std::str::from_utf8(proto.string_constant(string_id)?).ok()
}

impl Namer {
    pub(super) fn new(reserved: Rc<HashSet<String>>, outer: HashSet<String>) -> Self {
        Self {
            count: 0,
            reserved,
            outer,
            generated: HashSet::new(),
        }
    }

    /// Generate the next name that is a valid Lua name and not reserved.
    pub(super) fn next(&mut self) -> String {
        self.next_avoiding(|_| false)
    }

    /// Generate the next name as [`Self::next`] does, skipping the names for
    /// which `avoid` is true. Skipped names are not generated later either.
    pub(super) fn next_avoiding(&mut self, avoid: impl Fn(&str) -> bool) -> String {
        loop {
            let name = self.next_candidate();
            if is_lua_name(&name)
                && !self.reserved.contains(&name)
                && !self.outer.contains(&name)
                && !avoid(&name)
            {
                self.generated.insert(name.clone());
                return name;
            }
        }
    }

    fn next_candidate(&mut self) -> String {
        // Determine the length of the name to generate,
        // depending on whether we've wrapped the available character set.
        let len = self.count / ASCII_CHARS.len();
        let mut buf = String::new();

        for i in 0..len + 1 {
            let c = ASCII_CHARS[(self.count + i) % ASCII_CHARS.len()];
            buf.push(c as char);
        }

        self.count += 1;

        buf
    }
}
