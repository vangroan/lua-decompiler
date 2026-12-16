//! Extents of structured statements: the blocks of an `if`, the conditions of
//! loops, and the jumps that are a `break`.
//!
//! The compiler retargets a jump that lands on an `OP_JMP` to that jump's own
//! destination (see [`super::cfg`]). The target of a jump therefore often is
//! not the end of its construct, and several readings can fit the same
//! instructions. The rules that choose one are all in this module:
//!
//! - where an `if` ends when its false exit was threaded through the jump
//!   that follows it ([`Structure::threaded_if_end`]);
//! - where an `else` block starts when the false exit was threaded through a
//!   `break` at its start ([`Structure::threaded_else`] and
//!   [`Structure::contested_else`]);
//! - how many conditional jumps belong to one condition, where the tests of
//!   nested statements could be read as one ([`discover`]).
//!
//! [`Structure`] answers the parser's questions from the instructions alone.
//! It uses the jumps from [`super::cfg`] and the boolean trees from
//! [`super::branch`], and knows nothing of the parser's operand stack or
//! syntax nodes.

use super::branch::{self, Atom, BoolTree, Shape};
use super::cfg::{Branch, Cfg, Ip};
use crate::errors::{Error, Result};

/// Statement block being parsed.
#[derive(Debug, Clone, Copy)]
pub(super) struct Scope {
    /// First instruction of the block.
    pub(super) start: Ip,
    /// Instruction right after the last instruction of the block.
    pub(super) end: Ip,
    /// Head of the `repeat` loop whose body is this block. A condition whose
    /// false exit returns there is the loop's `until` condition.
    pub(super) until_head: Option<Ip>,
}

/// Blocks of an `if` statement. Each range includes its start, but not its
/// end.
#[derive(Debug, Clone, Copy)]
pub(super) struct IfRanges {
    pub(super) then: (Ip, Ip),
    pub(super) else_: Option<(Ip, Ip)>,
    /// Instruction after the statement.
    pub(super) end: Ip,
}

/// An `if` statement that forms the whole `else` block of another one.
pub(super) struct ElseIf {
    /// Conditional jump that ends the first atom of the condition.
    pub(super) first: Ip,
    /// Operand-stack depth below the condition.
    pub(super) base: u32,
    pub(super) atoms: Vec<Atom>,
    pub(super) tree: BoolTree,
    pub(super) ranges: IfRanges,
}

/// Statement condition found by [`Structure::while_condition`].
pub(super) struct Condition {
    pub(super) atoms: Vec<Atom>,
    /// Holds when control reaches `body`.
    pub(super) tree: BoolTree,
    /// Instruction after the last atom.
    pub(super) body: Ip,
}

/// Structured reading of a prototype's jumps, inside a given loop.
#[derive(Clone, Copy)]
pub(super) struct Structure<'a> {
    cfg: &'a Cfg<'a>,
    /// First instruction after the innermost loop, where `break` goes. `None`
    /// outside loops.
    loop_exit: Option<Ip>,
}

impl<'a> Structure<'a> {
    pub(super) fn new(cfg: &'a Cfg<'a>, loop_exit: Option<Ip>) -> Self {
        Self { cfg, loop_exit }
    }

    /// Discover the condition of the `while` loop from `head` to the backward
    /// `OP_JMP` at `back`, above operand-stack depth `base`.
    ///
    /// Returns `None` for `while 1`, which has no condition. `self` describes
    /// the code around the loop, not its body.
    pub(super) fn while_condition(&self, head: Ip, back: Ip, base: u32) -> Option<Condition> {
        let exit = back.offset(1);
        let inside = Self::new(self.cfg, Some(exit));
        let first = branch::first_atom(self.cfg, head, base).filter(|&jump| jump < back)?;
        let shape = discover_condition(self.cfg, first, base, |atoms, body, false_exit| {
            // A test that has an `else` block belongs to an `if` at the start
            // of the body.
            body <= back
                && self.cfg.chain_reaches(exit, false_exit)
                && !inside.any_owns_else(atoms, back, (body, false_exit))
        })?;
        match shape {
            Shape::Statement {
                atoms, tree, body, ..
            } => Some(Condition { atoms, tree, body }),
            Shape::Value { .. } => None,
        }
    }

    /// Check whether an `else` block that starts with a `break` belongs to the
    /// test of one of `atoms` (see [`Self::threaded_else`]).
    ///
    /// The atoms are read as a condition that holds at `body` and fails at
    /// `exit`. When the body starts with a `break`, a jump to the `break`'s
    /// own target can be one to the body, as that of `a` in
    /// `if not a or b then break end`. It can also be the false exit of an
    /// `if` whose `else` block starts with another `break`:
    ///
    /// ```text
    /// if a then if b then break end A else do break end B end
    ///     a (false to loop exit); b (false to A); JMP loop exit; A; JMP end;
    ///     JMP loop exit; B; end:
    /// ```
    fn any_owns_else(&self, atoms: &[Atom], end: Ip, (body, exit): (Ip, Ip)) -> bool {
        atoms.iter().any(|atom| {
            let target = atom.target;
            let threaded_to_body = target != body && self.cfg.chain_reaches(body, target);
            (target == exit || threaded_to_body)
                && self
                    .threaded_else(atom.fallthrough(), end, target)
                    .is_some()
        })
    }

    /// Find the blocks of the `if` statement whose condition holds when
    /// control reaches `body` and fails when it reaches `exit`:
    ///
    /// ```text
    /// if c then A end           c; A; exit:
    /// if c then A else B end    c; A; JMP end; exit: B; end:
    /// ```
    ///
    /// Jumps to an `OP_JMP` are threaded to that jump's target, so `exit` or
    /// `end` may lie past the enclosing block, or before it in a loop; they
    /// are then resolved through the jump that closes the enclosing block.
    pub(super) fn if_ranges(&self, body: Ip, exit: Ip, scope: Scope) -> Result<IfRanges> {
        if body > scope.end {
            return Error::new_parser(format!(
                "condition runs past the end of its block at ip{}",
                scope.end
            ))
            .into();
        }

        // A `repeat` body is followed by the `until` condition, which ends at
        // `scope.end`. No statement of the body can end there, so a jump to
        // that point leaves the loop: it belongs to a `break`.
        let end = match scope.until_head {
            Some(_) => Ip(scope.end.0.saturating_sub(1)),
            None => scope.end,
        };
        let exit = self
            .threaded_else(body, end, exit)
            .or_else(|| self.contested_else(body, end, exit))
            .unwrap_or(exit);
        let Some(exit) = self.threaded_if_end(body, end, exit) else {
            return if exit < body {
                Error::new_parser(format!(
                    "backward conditional branch to ip{exit} does not close an enclosing loop"
                ))
            } else {
                Error::new_parser(format!(
                    "conditional branch to ip{exit} leaves the enclosing block ending at ip{end}"
                ))
            }
            .into();
        };
        // The instruction before the false exit may be the jump that skips
        // the `else` block.
        let escape = exit
            .0
            .checked_sub(1)
            .map(Ip)
            .filter(|&jump| jump >= body)
            .and_then(|jump| match self.cfg.branch(jump) {
                Some(Branch::Jump { target }) => Some((jump, target)),
                _ => None,
            });
        let (then_end, else_range, end) = match escape {
            Some((jump, target)) if exit <= target && target <= end => {
                let else_end = self.threaded_if_end(exit, end, target).unwrap_or(target);
                (jump, Some((exit, else_end)), else_end)
            }
            Some((jump, target)) if !self.is_break(target) => {
                match self.threaded_end(exit, end, target) {
                    Some(else_end) => (jump, Some((exit, else_end)), else_end),
                    None => (exit, None, exit),
                }
            }
            _ => (exit, None, exit),
        };
        Ok(IfRanges {
            then: (body, then_end),
            else_: else_range,
            end,
        })
    }

    /// Find the `if` statement that forms the whole `else` block in
    /// `[start, end)`, if there is one. `base` is the operand-stack depth
    /// there.
    ///
    /// This only looks at the instructions. When the block is anything else,
    /// or is malformed, the caller parses it as an ordinary block.
    pub(super) fn find_elseif(&self, start: Ip, end: Ip, base: u32) -> Option<ElseIf> {
        // A loop that starts here may begin with a condition too.
        let starts_loop = self.cfg.while_back_jump(start, end).is_some()
            || self.cfg.repeat_back_jumps(start, end).next().is_some();
        let first = branch::first_atom(self.cfg, start, base)
            .filter(|&first| !starts_loop && first < end)?;
        let Ok(Shape::Statement {
            atoms,
            tree,
            body,
            exit,
        }) = self.discover_cluster(first, base, end)
        else {
            return None;
        };
        let scope = Scope {
            start,
            end,
            until_head: None,
        };
        self.if_ranges(body, exit, scope)
            .ok()
            .filter(|ranges| ranges.end == end)
            .map(|ranges| ElseIf {
                first,
                base,
                atoms,
                tree,
                ranges,
            })
    }

    /// Discover the cluster whose first jump is `first`, in a block that ends
    /// at `end`.
    pub(super) fn discover_cluster(&self, first: Ip, base: u32, end: Ip) -> Result<Shape> {
        // The tests of nested `if`s may read as one condition. An `else`
        // block that belongs to a test before the last one shows that another
        // `if` starts after that test.
        discover(self.cfg, first, base, |atoms, body, exit| {
            let earlier = atoms.split_last().map_or(atoms, |(_, earlier)| earlier);
            !self.any_owns_else(earlier, end, (body, exit))
        })
    }

    /// Discover the `until` condition of the `repeat` loop in `[head, end)`,
    /// if the condition starting with the jump at `first` is one.
    pub(super) fn discover_until(&self, first: Ip, base: u32, head: Ip, end: Ip) -> Option<Shape> {
        discover_condition(self.cfg, first, base, |_, body, exit| {
            body == end && exit == head
        })
    }

    /// Check a `for` loop's shape and return the position of its loop
    /// instruction, the one that jumps back to the first body instruction.
    ///
    /// The prepare instruction at `prep` jumps to `target`, the exit right
    /// after the loop instruction. When the exit is an `OP_JMP`, such as the
    /// end of a `while` body or the jump over an `else` block, the compiler
    /// threads the prepare jump to that jump's own destination.
    pub(super) fn for_loop_back(&self, prep: Ip, target: Ip, scope: Scope) -> Result<Ip> {
        let body = prep.offset(1);
        self.cfg
            .incoming(body)
            .iter()
            .copied()
            .find(|&back| {
                back > prep
                    && back < scope.end
                    && matches!(
                        (self.cfg.branch(prep), self.cfg.branch(back)),
                        (Some(Branch::ForPrep { .. }), Some(Branch::ForLoop { .. }))
                            | (Some(Branch::LForPrep { .. }), Some(Branch::LForLoop { .. }))
                    )
                    && self.cfg.chain_reaches(back.offset(1), target)
            })
            .ok_or_else(|| {
                Error::new_parser(format!(
                    "loop preparation jumps to ip{target}, which does not follow a matching \
                     loop instruction in the enclosing block"
                ))
            })
    }

    /// Check whether a jump to `target` leaves the innermost loop.
    pub(super) fn is_break(&self, target: Ip) -> bool {
        self.loop_exit
            .is_some_and(|exit| self.cfg.chain_reaches(exit, target))
    }

    /// Find where a construct that logically exits to `target` ends, given
    /// that it starts at `from` and must end at or before `end`.
    ///
    /// A target inside `[from, end]` is the end itself. Otherwise the jump
    /// was threaded, so the end is the last `OP_JMP` in `[from, end]` whose
    /// chain reaches `target`: the construct is followed directly by that
    /// jump, which is either the enclosing block's closing jump or a `break`.
    fn threaded_end(&self, from: Ip, end: Ip, target: Ip) -> Option<Ip> {
        if from <= target && target <= end {
            return Some(target);
        }
        (from.0..=end.0).rev().map(Ip).find(|&ip| {
            matches!(self.cfg.branch(ip), Some(Branch::Jump { .. }))
                && self.cfg.chain_reaches(ip, target)
        })
    }

    /// Find where an `if` statement without an `else` block ends, given that
    /// its `then` block starts at `body`, its false exit is encoded as a jump
    /// to `exit`, and it must end at or before `end`.
    ///
    /// This is [`Self::threaded_end`], except that several `break`s may lead
    /// to `exit`. The statement ends at the last one that leaves a closed
    /// block before it:
    ///
    /// ```text
    /// if a then A end do break end if b then do break end end B
    ///     a (false to exit); A; JMP exit; b (false to B); JMP exit; B
    /// ```
    ///
    /// The second `break` cannot end the first `if`, because the jump of `b`
    /// to `B` would leave the block.
    ///
    /// The same goes for an `exit` in range when the statement is followed by
    /// nested loops that start with a `break`. The jump back to the outer
    /// loop's head would enter a block that ends at `exit`:
    ///
    /// ```text
    /// if a then A end repeat repeat do break end until b until c
    ///     a (false to exit); A; head: JMP exit; b (false to head); exit:
    ///     c (false to head)
    /// ```
    fn threaded_if_end(&self, body: Ip, end: Ip, exit: Ip) -> Option<Ip> {
        let last = self.threaded_end(body, end, exit)?;
        if last == exit && !self.enters_block(body, last) {
            return Some(last);
        }
        self.closing_jump(body, last, exit)
            // Let the parser report the jump that does not fit.
            .or(Some(last))
    }

    /// Find the last `OP_JMP` in `[body, end]` that leads to `exit` and leaves
    /// a closed block between `body` and itself.
    fn closing_jump(&self, body: Ip, end: Ip, exit: Ip) -> Option<Ip> {
        (body.0..=end.0).rev().map(Ip).find(|&ip| {
            matches!(self.cfg.branch(ip), Some(Branch::Jump { .. }))
                && self.cfg.chain_reaches(ip, exit)
                && self.is_closed_block(body, ip, [exit, exit])
        })
    }

    /// Find the start of the `else` block of an `if` whose false exit was
    /// threaded through the `break` that starts the block.
    ///
    /// The `then` block starts at `body`, the false exit is encoded as a jump
    /// to `exit`, and the statement must end at or before `end`.
    ///
    /// ```text
    /// if c then A else do break end B end
    ///     c (false to exit); A; JMP else_end; start: JMP exit; B; else_end:
    /// ```
    ///
    /// Nothing but the jump over the `else` block shows where it starts. The
    /// conditional jump to `exit` could otherwise be that of a `while`
    /// condition, or of an `if` that ends at a later `break`.
    ///
    /// When several conditional jumps go to `exit`, they are matched with the
    /// `else` blocks from the innermost `if` outwards: the last jump first,
    /// each taking the first block that fits and is still free. The
    /// statements compile to the same bytecode with any valid match.
    fn threaded_else(&self, body: Ip, end: Ip, exit: Ip) -> Option<Ip> {
        let mut elses = self.breaking_elses(body, end, exit);
        let mut take_else = |body: Ip| {
            let index = elses
                .iter()
                .position(|&else_| self.fits_else(body, else_, exit))?;
            Some(elses.remove(index).0)
        };
        for jump in (body.0..end.0).rev().map(Ip) {
            if matches!(self.cfg.branch(jump), Some(Branch::Cond { target, .. }) if target == exit)
            {
                take_else(jump.offset(1));
            }
        }
        take_else(body)
    }

    /// Find the `else` block of an `if` that [`Self::threaded_else`] matched
    /// with an inner `if`, when the outer one cannot do without it.
    ///
    /// ```text
    /// if a then A if b then B end do break end else do break end end
    ///     a (false to exit); A; b (false to exit); B; JMP exit; JMP end;
    ///     start: JMP exit; end:
    /// ```
    ///
    /// The `else` block fits `b` too, but then nothing after it could end the
    /// `if` of `a`. If both ended at the first `break` instead, no `if` would
    /// be left to own the `else` block.
    ///
    /// The arguments are those of [`Self::threaded_else`].
    fn contested_else(&self, body: Ip, end: Ip, exit: Ip) -> Option<Ip> {
        if body <= exit && exit <= end {
            return None;
        }
        let conditions = |from: Ip, to: Ip| {
            (from.0..to.0).map(Ip).filter(|&jump| {
                matches!(self.cfg.branch(jump), Some(Branch::Cond { target, .. }) if target == exit)
            })
        };
        let last_end = self.closing_jump(body, end, exit);
        let elses = self.breaking_elses(body, end, exit);
        elses
            .iter()
            .filter(|&&else_| self.fits_else(body, else_, exit))
            .filter(|&&else_| {
                // Without the `else` block, the statement ends at `last_end`.
                // The block then needs an owner after that point.
                last_end.is_none_or(|last_end| {
                    last_end < else_.0
                        && !conditions(last_end, else_.0)
                            .any(|jump| self.fits_else(jump.offset(1), else_, exit))
                })
            })
            .map(|&(start, _)| start)
            .find(|&start| {
                // Every inner `if` with the same exit must still have an end
                // inside the `then` block. A jump to a `break` that starts
                // the body of its own `if`, as that of `b` in
                // `if b or c then break end`, needs none.
                let skip = Ip(start.0 - 1);
                conditions(body, skip).all(|jump| {
                    let inner = jump.offset(1);
                    let holds_at_break = (inner.0..skip.0).map(Ip).any(|test| {
                        let body = test.offset(1);
                        matches!(self.cfg.branch(test), Some(Branch::Cond { .. }))
                            && matches!(self.cfg.branch(body), Some(Branch::Jump { .. }))
                            && self.cfg.chain_reaches(body, exit)
                    });
                    holds_at_break
                        || self.closing_jump(inner, skip, exit).is_some()
                        || elses
                            .iter()
                            .any(|&else_| else_.0 < start && self.fits_else(inner, else_, exit))
                })
            })
    }

    /// Find the possible `else` blocks in `[body, end)` that start with a
    /// `break` to `exit`, as their start and the target of the jump over them.
    fn breaking_elses(&self, body: Ip, end: Ip, exit: Ip) -> Vec<(Ip, Ip)> {
        (body.0.saturating_add(1)..end.0)
            .map(Ip)
            .filter_map(|start| {
                let (Some(Branch::Jump { .. }), Some(Branch::Jump { target })) =
                    (self.cfg.branch(start), self.cfg.branch(Ip(start.0 - 1)))
                else {
                    return None;
                };
                let starts_with_break = start != exit && self.cfg.chain_reaches(start, exit);
                let skips_else = target != start
                    && !self.is_break(target)
                    // The `else` block must end inside the enclosing block. A
                    // jump out of it, such as that of an `until` condition,
                    // shows that the two `OP_JMP`s are `break`s of a loop
                    // that started earlier. Jumps into the block are fine:
                    // `exit` is inside it when the `break` leaves a loop at
                    // the start of the block.
                    && self.threaded_end(start, end, target).is_some_and(|else_end| {
                        !self.leaves_block(start, else_end, [target, exit])
                    });
                (starts_with_break && skips_else).then_some((start, target))
            })
            .collect()
    }

    /// Check whether the `then` block at `body` can end right before an
    /// `else` block found by [`Self::breaking_elses`].
    fn fits_else(&self, body: Ip, (start, target): (Ip, Ip), exit: Ip) -> bool {
        let skip = Ip(start.0 - 1);
        body <= skip && self.is_closed_block(body, skip, [target, exit])
    }

    /// Check whether `[body, end)` can be the `then` block of an `if`, where
    /// the instruction at `end` is the jump over the `else` block or a `break`
    /// after the statement: no jump may enter or leave the block (see
    /// [`Self::enters_block`] and [`Self::leaves_block`]).
    fn is_closed_block(&self, body: Ip, end: Ip, exits: [Ip; 2]) -> bool {
        !self.enters_block(body, end) && !self.leaves_block(body, end, exits)
    }

    /// Check whether a jump from outside `[body, end]` enters `[body, end)`,
    /// other than one from before the block to `body`.
    fn enters_block(&self, body: Ip, end: Ip) -> bool {
        (body.0..end.0).map(Ip).any(|ip| {
            self.cfg
                .incoming(ip)
                .iter()
                .any(|&source| source > end || (source < body && ip != body))
        })
    }

    /// Check whether a jump leaves `[body, end)` for anywhere but `end`, one
    /// of `exits` or the exit of the innermost loop. Jumps to those are the
    /// ones of a `break` and of statements at the end of the block.
    fn leaves_block(&self, body: Ip, end: Ip, exits: [Ip; 2]) -> bool {
        (body.0..end.0).map(Ip).any(|ip| {
            self.cfg.branch(ip).is_some_and(|branch| {
                let target = branch.target();
                !(body <= target && target <= end
                    || exits.contains(&target)
                    || self.is_break(target))
            })
        })
    }
}

/// Discover the cluster whose first conditional jump is `first`.
///
/// `base` is the absolute operand-stack depth below the first atom's
/// operands, which every atom returns to. A statement condition must satisfy
/// `fits`, which is given its atoms, true exit and false exit.
fn discover(
    cfg: &Cfg,
    first: Ip,
    base: u32,
    fits: impl Fn(&[Atom], Ip, Ip) -> bool,
) -> Result<Shape> {
    let atoms = branch::atom_chain(cfg, first, base)
        .ok_or_else(|| Error::new_parser(format!("ip{first} is not a conditional jump")))?;
    for count in (1..=atoms.len()).rev() {
        if let Some(shape) = branch::value_shape(cfg, &atoms[..count], base) {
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
fn discover_condition(
    cfg: &Cfg,
    first: Ip,
    base: u32,
    fits: impl Fn(&[Atom], Ip, Ip) -> bool,
) -> Option<Shape> {
    condition_shape(cfg, &branch::atom_chain(cfg, first, base)?, fits)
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
        [branch::statement_shape(atoms), threaded_statement_shape(cfg, atoms)]
            .into_iter()
            .flatten()
            .find(
                |shape| matches!(shape, Shape::Statement { body, exit, .. } if fits(atoms, *body, *exit)),
            )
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
    branch::statement_shape(&resolved)
        .filter(|shape| matches!(shape, Shape::Statement { body, exit, .. } if body != exit))
}
