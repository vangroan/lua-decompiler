//! Static discovery of boolean conditions encoded as jump clusters.
//!
//! The reference compiler (`lcode.c`) compiles a condition such as
//! `a and (b or c < d)` into a sequence of *atoms*. Each atom is expression
//! code that pushes one or two operands, followed by a conditional jump that
//! consumes them. Short-circuit operators never appear as instructions; they
//! are encoded only in where each atom jumps or falls through to.
//!
//! A cluster is used in one of two contexts:
//!
//! - **Statement**: the condition of an `if`, `while` or `repeat`
//!   (`cond` in `lparser.c`). The last atom falls through to the body, the
//!   *true exit*; every other path leads either there or to one *false exit*.
//! - **Value**: an `and`/`or`/comparison expression whose value is pushed
//!   (`luaK_tostack`). Its exits produce the value at a final position:
//!   `OP_JMPONT`/`OP_JMPONF` jumps keep their tested operand, a jump to an
//!   `OP_PUSHNILJMP` produces `nil`, and a jump to the `OP_PUSHINT 1` after it
//!   produces `1`. A value cluster may end with plain value code, which is
//!   then the value of the last operand.
//!
//! Discovery works on the instruction stream alone, before the parser builds
//! any syntax. It finds the atoms, determines the context, and reduces the
//! jump graph to a [`BoolTree`] of `and`, `or` and `not` by repeatedly merging
//! adjacent nodes. Each merge preserves the control flow exactly, so the tree
//! evaluates to the same exits as the bytecode.

use super::cfg::{expression_effect, Branch, Cfg, Ip, Test};
use super::decoder::Op;
use crate::errors::{Error, Result};

/// Longest atom chain considered for one cluster.
///
/// This bounds the work spent on long runs of conditions; the corpus uses
/// clusters of a few atoms.
const MAX_ATOMS: usize = 512;

/// One test of a condition: operand code followed by a conditional jump.
#[derive(Debug, Clone, Copy)]
pub(super) struct Atom {
    /// The conditional jump that ends the atom.
    pub(super) jump: Ip,
    pub(super) test: Test,
    pub(super) target: Ip,
    /// Whether the jump is an `OP_JMPT` that produces the value `1` of a
    /// value cluster instead of reaching another atom.
    ///
    /// Such a jump tests `x ~= nil` (`lcode.c` compiles `x ~= nil` to
    /// `OP_JMPT`), so the atom must be written as a comparison to keep the
    /// value `1` instead of `x`. An `OP_JMPT` that produces `nil` is a plain
    /// `not x`.
    pub(super) boolean_exit: bool,
}

impl Atom {
    /// First instruction of the atom following this one.
    pub(super) fn fallthrough(&self) -> Ip {
        self.jump.offset(1)
    }
}

/// Boolean structure of a cluster, with atoms referenced by index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BoolTree {
    /// Atom by index, in its natural sense: the comparison for comparison
    /// jumps and the tested value otherwise.
    Atom(usize),
    /// The trailing value of a value cluster.
    Tail,
    Not(Box<BoolTree>),
    And(Box<BoolTree>, Box<BoolTree>),
    Or(Box<BoolTree>, Box<BoolTree>),
}

/// How a value cluster produces its value after the last atom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValueTail {
    /// The last atom is a jump, followed by `OP_PUSHNILJMP; OP_PUSHINT 1` at
    /// `at`. The cluster ends after them.
    Boolean { at: Ip },
    /// Plain value code in `[start, end)`, which ends the cluster.
    Value { start: Ip, end: Ip },
    /// Plain value code in `[start, jump)`, then `OP_JMP` over the dead
    /// `OP_POP 1` and the `OP_PUSHNILJMP; OP_PUSHINT 1` pair.
    ValueThenBoolean { start: Ip, jump: Ip },
}

/// Discovered cluster.
#[derive(Debug, Clone)]
pub(super) enum Shape {
    /// Condition of a statement; `tree` is true when control reaches `body`.
    Statement {
        atoms: Vec<Atom>,
        tree: BoolTree,
        /// True exit: the instruction after the last atom.
        body: Ip,
        /// False exit, which may be threaded or backward.
        exit: Ip,
    },
    /// Expression that pushes one value, ending at `end`.
    Value {
        atoms: Vec<Atom>,
        tree: BoolTree,
        tail: ValueTail,
        end: Ip,
    },
}

/// Discover the cluster whose first conditional jump is `first`.
///
/// `base` is the absolute operand-stack depth below the first atom's
/// operands, which every atom returns to. A statement condition must satisfy
/// `fits`, which is given its atoms, true exit and false exit.
pub(super) fn discover(
    cfg: &Cfg,
    first: Ip,
    base: u32,
    fits: impl Fn(&[Atom], Ip, Ip) -> bool,
) -> Result<Shape> {
    let atoms = atom_chain(cfg, first, base)
        .ok_or_else(|| Error::new_parser(format!("ip{first} is not a conditional jump")))?;
    for count in (1..=atoms.len()).rev() {
        if let Some(shape) = value_shape(cfg, &atoms[..count], base) {
            return Ok(shape);
        }
    }
    if let Some(shape) = condition_shape(cfg, &atoms, fits) {
        return Ok(shape);
    }
    let targets: Vec<String> = atoms
        .iter()
        .map(|atom| format!("ip{}->ip{}", atom.jump, atom.target))
        .collect();
    Error::new_parser(format!(
        "conditional jumps [{}] do not form a structured condition",
        targets.join(", ")
    ))
    .into()
}

/// Discover the longest statement condition whose first conditional jump is
/// `first` and whose atoms, true exit and false exit satisfy `fits`.
///
/// The start of a loop body may continue its condition: the jumps of
/// `while a do if b then break end end` also read as one condition. A loop
/// knows where its condition must exit, which selects the right reading.
pub(super) fn discover_condition(
    cfg: &Cfg,
    first: Ip,
    base: u32,
    fits: impl Fn(&[Atom], Ip, Ip) -> bool,
) -> Option<Shape> {
    condition_shape(cfg, &atom_chain(cfg, first, base)?, fits)
}

/// Find the longest prefix of `atoms` that is a statement condition and whose
/// atoms, true exit and false exit satisfy `fits`.
fn condition_shape(
    cfg: &Cfg,
    atoms: &[Atom],
    fits: impl Fn(&[Atom], Ip, Ip) -> bool,
) -> Option<Shape> {
    (1..=atoms.len()).rev().find_map(|count| {
        let atoms = &atoms[..count];
        [statement_shape(atoms), threaded_statement_shape(cfg, atoms)]
            .into_iter()
            .flatten()
            .find(
                |shape| matches!(shape, Shape::Statement { body, exit, .. } if fits(atoms, *body, *exit)),
            )
    })
}

/// Find the conditional jump ending the first atom of a condition starting
/// at `start`, if the code there is a condition at depth `base`.
pub(super) fn first_atom(cfg: &Cfg, start: Ip, base: u32) -> Option<Ip> {
    match scan(cfg, start, base, Stop::Atom) {
        Some(ScanEnd::Atom(jump)) => Some(jump),
        _ => None,
    }
}

/// Collect the candidate atoms starting with the jump at `first`.
///
/// The chain extends while the instruction after an atom starts another
/// atom: pure operand code at depth `base`, reached only from atoms already
/// in the chain. The chain may be longer than the cluster; callers try its
/// prefixes.
fn atom_chain(cfg: &Cfg, first: Ip, base: u32) -> Option<Vec<Atom>> {
    let mut atoms = vec![atom_at(cfg, first)?];
    while atoms.len() < MAX_ATOMS {
        let next = atoms.last()?.fallthrough();
        let from_outside = cfg
            .incoming(next)
            .iter()
            .any(|source| !atoms.iter().any(|atom| atom.jump == *source));
        if from_outside {
            break;
        }
        match scan(cfg, next, base, Stop::Atom) {
            Some(ScanEnd::Atom(jump)) => atoms.push(atom_at(cfg, jump)?),
            _ => break,
        }
    }
    Some(atoms)
}

fn atom_at(cfg: &Cfg, jump: Ip) -> Option<Atom> {
    match cfg.branch(jump)? {
        Branch::Cond { test, target } => Some(Atom {
            jump,
            test,
            target,
            boolean_exit: false,
        }),
        _ => None,
    }
}

/// Find the end of a nested value cluster whose first jump is `first`.
///
/// A nested cluster is an operand of its own, so control enters it only at
/// its first atom. When a jump from outside lands between `first` and the
/// end, the jump at `first` belongs to a larger cluster instead. In
/// `b and c or d`, the atom `c` and the value `d` look like the cluster
/// `c or d`, but the `and` also jumps to `d`:
///
/// ```text
/// b; JMPF d; c; JMPONT end; d: d; end:
/// ```
fn value_end(cfg: &Cfg, first: Ip, base: u32) -> Option<Ip> {
    cfg.value_end_memo(first, base, || {
        let atoms = atom_chain(cfg, first, base)?;
        (1..=atoms.len())
            .rev()
            .find_map(|count| match value_shape(cfg, &atoms[..count], base)? {
                Shape::Value { end, .. } => Some(end),
                Shape::Statement { .. } => None,
            })
            .filter(|&end| !is_entered_from_outside(cfg, first, end))
    })
}

/// Check whether a jump outside `[first, end)` lands strictly between
/// `first` and `end`.
///
/// Jumps to `end` itself do not count: the value-keeping jumps of an
/// enclosing cluster may share its final position.
fn is_entered_from_outside(cfg: &Cfg, first: Ip, end: Ip) -> bool {
    (first.offset(1).0..end.0).any(|ip| {
        cfg.incoming(Ip(ip))
            .iter()
            .any(|&source| source < first || source >= end)
    })
}

/// Node of the jump graph during reduction.
#[derive(Debug, Clone)]
struct Node {
    tree: BoolTree,
    /// First instruction of the node; `None` for the cluster's first node,
    /// which no jump inside the cluster may target.
    entry: Option<Ip>,
    on_true: Label,
    on_false: Label,
}

/// Where a node continues after its test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    At(Ip),
    /// True exit of a value cluster.
    True,
    /// False exit of a value cluster.
    False,
}

/// Build the graph node of an atom whose jump goes to `target` and whose
/// fallthrough goes to `next`.
fn atom_node(index: usize, atom: &Atom, entry: Option<Ip>, target: Label, next: Label) -> Node {
    let (on_true, on_false) = if atom.test.jumps_on_true() {
        (target, next)
    } else {
        (next, target)
    };
    Node {
        tree: BoolTree::Atom(index),
        entry,
        on_true,
        on_false,
    }
}

/// Interpret `atoms` as the condition of a statement.
fn statement_shape(atoms: &[Atom]) -> Option<Shape> {
    if atoms.iter().any(|atom| atom.test.keeps_value()) {
        return None;
    }
    let body = atoms.last()?.fallthrough();
    let nodes = atoms
        .iter()
        .enumerate()
        .map(|(index, atom)| {
            let entry = (index > 0).then(|| atoms[index - 1].fallthrough());
            atom_node(
                index,
                atom,
                entry,
                Label::At(atom.target),
                Label::At(atom.fallthrough()),
            )
        })
        .collect();
    let node = reduce(nodes)?;
    let (tree, exit) = match (node.on_true, node.on_false) {
        (Label::At(on_true), Label::At(exit)) if on_true == body => (node.tree, exit),
        (Label::At(exit), Label::At(on_false)) if on_false == body => (negate(node.tree), exit),
        _ => return None,
    };
    Some(Shape::Statement {
        atoms: atoms.to_vec(),
        tree,
        body,
        exit,
    })
}

/// Interpret `atoms` as the condition of a statement whose body starts with
/// an `OP_JMP`, as in `if a or b then break end`.
///
/// The jump of `a` to the body is then threaded to the destination of that
/// `OP_JMP`. It is resolved back to the body here.
fn threaded_statement_shape(cfg: &Cfg, atoms: &[Atom]) -> Option<Shape> {
    let body = atoms.last()?.fallthrough();
    if !matches!(cfg.branch(body), Some(Branch::Jump { .. })) {
        return None;
    }
    let mut resolved = atoms.to_vec();
    for atom in &mut resolved {
        if cfg.chain_reaches(body, atom.target) {
            atom.target = body;
        }
    }
    statement_shape(&resolved)
        .filter(|shape| matches!(shape, Shape::Statement { body, exit, .. } if body != exit))
}

/// Interpret `atoms` as the leading atoms of a value cluster.
fn value_shape(cfg: &Cfg, atoms: &[Atom], base: u32) -> Option<Shape> {
    let next = atoms.last()?.fallthrough();
    // All value-keeping jumps go to the final position.
    let mut kept_targets = atoms
        .iter()
        .filter(|atom| atom.test.keeps_value())
        .map(|atom| atom.target);
    let kept_final = kept_targets.next();
    if kept_targets.any(|target| Some(target) != kept_final) {
        return None;
    }

    // Positions of the `nil`, `1` and final value, and the trailing value.
    let (nil_at, one_at, end, tail) = if is_boolean_pair(cfg, next) {
        let end = next.offset(2);
        (
            Some(next),
            Some(next.offset(1)),
            end,
            ValueTail::Boolean { at: next },
        )
    } else {
        match scan(cfg, next, base, Stop::Value { end: kept_final })? {
            ScanEnd::Final(end) => (None, None, end, ValueTail::Value { start: next, end }),
            ScanEnd::Pattern { jump } => {
                let end = jump.offset(4);
                (
                    Some(jump.offset(2)),
                    Some(jump.offset(3)),
                    end,
                    ValueTail::ValueThenBoolean { start: next, jump },
                )
            }
            ScanEnd::Atom(_) => return None,
        }
    };
    if kept_final.is_some_and(|target| target != end) {
        return None;
    }

    let entries: Vec<Ip> = atoms.iter().map(Atom::fallthrough).collect();
    let classify = |target: Ip, atom: &Atom| -> Option<Label> {
        if Some(target) == one_at {
            Some(Label::True)
        } else if Some(target) == nil_at {
            Some(Label::False)
        } else if target == end && atom.test.keeps_value() {
            Some(if atom.test == Test::OnTrue {
                Label::True
            } else {
                Label::False
            })
        } else if entries.contains(&target) && target > atom.jump {
            // Another atom, or the trailing value code.
            Some(Label::At(target))
        } else {
            None
        }
    };

    let mut shaped = atoms.to_vec();
    let mut nodes = Vec::with_capacity(atoms.len() + 1);
    for (index, atom) in shaped.iter_mut().enumerate() {
        let target = classify(atom.target, atom)?;
        let fallthrough = atom.fallthrough();
        let next_label = if Some(fallthrough) == nil_at {
            Label::False
        } else {
            Label::At(fallthrough)
        };
        atom.boolean_exit = atom.test == Test::True && target == Label::True;
        let entry = (index > 0).then(|| entries[index - 1]);
        nodes.push(atom_node(index, atom, entry, target, next_label));
    }
    if !matches!(tail, ValueTail::Boolean { .. }) {
        nodes.push(Node {
            tree: BoolTree::Tail,
            entry: Some(next),
            on_true: Label::True,
            on_false: Label::False,
        });
    }

    let node = reduce(nodes)?;
    let tree = match (node.on_true, node.on_false) {
        (Label::True, Label::False) => node.tree,
        (Label::False, Label::True) => negate(node.tree),
        _ => return None,
    };
    Some(Shape::Value {
        atoms: shaped,
        tree,
        tail,
        end,
    })
}

/// Check for the `OP_PUSHNILJMP; OP_PUSHINT 1` pair that `luaK_tostack`
/// emits to turn jumps into the values `nil` and `1`.
fn is_boolean_pair(cfg: &Cfg, at: Ip) -> bool {
    matches!(cfg.op(at), Some(Op::PushNilJump))
        && matches!(cfg.op(at.offset(1)), Some(Op::PushInt { value: 1 }))
}

/// Reduce the jump graph to one node by merging adjacent nodes.
///
/// Node `b` may merge into the node `a` before it when only `a` jumps to
/// `b`. With `e` the entry of `b`:
///
/// - `a` true to `e`, false where `b` is false: `a and b`;
/// - `a` false to `e`, true where `b` is true: `a or b`;
/// - `a` true to `e`, false where `b` is true: `not a or b`;
/// - `a` false to `e`, true where `b` is false: `not a and b`.
///
/// The merged node keeps `b`'s exits. Returns `None` when the graph does not
/// reduce to one node, which means the jumps are not a structured condition.
fn reduce(mut nodes: Vec<Node>) -> Option<Node> {
    while nodes.len() > 1 {
        let mergeable = (0..nodes.len() - 1).find_map(|index| {
            let entry = Label::At(nodes[index + 1].entry?);
            let referenced_elsewhere = nodes.iter().enumerate().any(|(other, node)| {
                other != index && (node.on_true == entry || node.on_false == entry)
            });
            if referenced_elsewhere {
                return None;
            }
            let (a, b) = (&nodes[index], &nodes[index + 1]);
            let (lhs, and) = if a.on_true == entry && a.on_false == b.on_false {
                (a.tree.clone(), true)
            } else if a.on_false == entry && a.on_true == b.on_true {
                (a.tree.clone(), false)
            } else if a.on_true == entry && a.on_false == b.on_true {
                (negate(a.tree.clone()), false)
            } else if a.on_false == entry && a.on_true == b.on_false {
                (negate(a.tree.clone()), true)
            } else {
                return None;
            };
            let rhs = Box::new(b.tree.clone());
            let tree = if and {
                BoolTree::And(Box::new(lhs), rhs)
            } else {
                BoolTree::Or(Box::new(lhs), rhs)
            };
            Some((index, tree))
        })?;
        let (index, tree) = mergeable;
        let b = nodes.remove(index + 1);
        let a = &mut nodes[index];
        a.tree = tree;
        a.on_true = b.on_true;
        a.on_false = b.on_false;
    }
    nodes.pop()
}

/// Negate a tree, cancelling a double negation.
pub(super) fn negate(tree: BoolTree) -> BoolTree {
    match tree {
        BoolTree::Not(inner) => *inner,
        tree => BoolTree::Not(Box::new(tree)),
    }
}

/// What ends a [`scan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// A conditional jump that consumes exactly the scanned operands.
    Atom,
    /// The end of a value cluster's trailing value: the position `end` when
    /// it is known, or the `OP_JMP; OP_POP 1; OP_PUSHNILJMP; OP_PUSHINT 1`
    /// sequence.
    Value { end: Option<Ip> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanEnd {
    Atom(Ip),
    Final(Ip),
    Pattern { jump: Ip },
}

/// Scan pure expression code from `start` at operand-stack depth `base`.
///
/// Expression code never pops below `base`, never stores or transfers
/// control, and is entered only at `start`: every jump into it comes from
/// within. Nested value clusters, such as `f(a and b)` in an operand, are
/// skipped whole.
fn scan(cfg: &Cfg, start: Ip, base: u32, stop: Stop) -> Option<ScanEnd> {
    let mut ip = start;
    let mut depth = base;
    while ip <= cfg.end() {
        if let Stop::Value { end: Some(end) } = stop {
            if ip == end {
                return (depth == base.checked_add(1)?).then_some(ScanEnd::Final(end));
            }
        }
        if ip != start
            && cfg
                .incoming(ip)
                .iter()
                .any(|&source| source < start || source >= ip)
        {
            return None;
        }
        match cfg.branch(ip) {
            Some(Branch::Cond { test, .. }) => {
                let below = depth.checked_sub(test.operands())?;
                if below < base {
                    return None;
                }
                if let Some(end) = value_end(cfg, ip, below) {
                    ip = end;
                    depth = below.checked_add(1)?;
                    continue;
                }
                return (stop == Stop::Atom && below == base).then_some(ScanEnd::Atom(ip));
            }
            Some(Branch::Jump { target }) => {
                let Stop::Value { end } = stop else {
                    return None;
                };
                let pattern = depth == base.checked_add(1)?
                    && target == ip.offset(4)
                    && end.is_none_or(|end| end == target)
                    && matches!(cfg.op(ip.offset(1)), Some(Op::Pop { n: 1 }))
                    && is_boolean_pair(cfg, ip.offset(2));
                return pattern.then_some(ScanEnd::Pattern { jump: ip });
            }
            Some(_) => return None,
            None => {}
        }
        let (pops, pushes) = expression_effect(cfg.op(ip)?, depth)?;
        if depth.checked_sub(pops)? < base {
            return None;
        }
        depth = depth.checked_sub(pops)?.checked_add(pushes)?;
        ip = ip.offset(1);
    }
    None
}
