//! Control-flow facts of one prototype's instruction stream.
//!
//! The parser reconstructs structured statements from jumps. This module
//! gives it the facts it relies on, computed once per prototype:
//!
//! - the control-transfer role of every instruction ([`Branch`]), with its
//!   target resolved to an absolute, bounds-checked [`Ip`];
//! - the incoming jump edges of every instruction, so a label can be checked
//!   for jumps from outside the construct being reconstructed;
//! - jump threading: the reference compiler retargets a jump that would land
//!   on an `OP_JMP` to that jump's own destination (the `jlt` list in
//!   `lcode.c`), so [`Cfg::chain_reaches`] follows such chains;
//! - the operand-stack effect of the instructions that may appear inside an
//!   expression, used to statically delimit condition operands.
//!
//! Lua 4.0 instructions are one word each, so every instruction index is an
//! instruction boundary; the only invalid targets are outside the stream.
//! Every jump offset is relative to the instruction after the jump.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::{self, Formatter};

use super::ast::BinOp;
use super::decoder::Op;
use crate::errors::{Error, Result};

/// `MULT_RET` from `lopcodes.h`: a call that keeps all of its results.
pub(super) const MULT_RET: u32 = 255;

/// Instruction pointer.
///
/// Acts as the identifier for an instruction within the current function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Ip(pub(super) u32);

impl Ip {
    pub(super) fn as_usize(self) -> usize {
        self.0 as usize
    }

    /// The instruction `delta` positions after this one.
    ///
    /// Instruction counts fit in `u32` (checked when the [`Cfg`] is built),
    /// and callers only step within the instruction stream.
    pub(super) fn offset(self, delta: u32) -> Ip {
        Ip(self.0.saturating_add(delta))
    }
}

impl fmt::Display for Ip {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// What a conditional jump tests before jumping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Test {
    /// `OP_JMPNE` .. `OP_JMPGE`: pops `x y` and jumps when `x op y` holds.
    Compare(BinOp),
    /// `OP_JMPT`: pops `x` and jumps when it is not `nil`.
    True,
    /// `OP_JMPF`: pops `x` and jumps when it is `nil`.
    False,
    /// `OP_JMPONT`: jumps keeping `x` when it is not `nil`; pops it otherwise.
    OnTrue,
    /// `OP_JMPONF`: jumps keeping `x` when it is `nil`; pops it otherwise.
    OnFalse,
}

impl Test {
    /// Number of operand-stack values the test reads.
    pub(super) fn operands(self) -> u32 {
        match self {
            Test::Compare(_) => 2,
            Test::True | Test::False | Test::OnTrue | Test::OnFalse => 1,
        }
    }

    /// Whether the jump keeps its operand when it is taken.
    pub(super) fn keeps_value(self) -> bool {
        matches!(self, Test::OnTrue | Test::OnFalse)
    }

    /// Whether the jump is taken when the tested condition is true.
    ///
    /// Comparisons and `OP_JMPT`/`OP_JMPONT` jump on true; `OP_JMPF` and
    /// `OP_JMPONF` jump on false.
    pub(super) fn jumps_on_true(self) -> bool {
        matches!(self, Test::Compare(_) | Test::True | Test::OnTrue)
    }
}

/// Control-transfer role of an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Branch {
    /// Conditional jump.
    Cond { test: Test, target: Ip },
    /// `OP_JMP`: unconditional jump.
    Jump { target: Ip },
    /// `OP_FORPREP`: skips a numeric `for` loop, jumping past its
    /// `OP_FORLOOP`, when the loop runs zero times.
    ForPrep { target: Ip },
    /// `OP_FORLOOP`: jumps back to the first instruction of the loop body.
    ForLoop { target: Ip },
    /// `OP_LFORPREP`: skips a table `for` loop over an empty table.
    LForPrep { target: Ip },
    /// `OP_LFORLOOP`: jumps back to the first instruction of the loop body.
    LForLoop { target: Ip },
    /// `OP_PUSHNILJMP`: pushes `nil` and skips the next instruction.
    PushNilJump { target: Ip },
}

impl Branch {
    /// The instruction that the branch jumps to when taken.
    fn target(self) -> Ip {
        match self {
            Branch::Cond { target, .. }
            | Branch::Jump { target }
            | Branch::ForPrep { target }
            | Branch::ForLoop { target }
            | Branch::LForPrep { target }
            | Branch::LForLoop { target }
            | Branch::PushNilJump { target } => target,
        }
    }

    /// The same branch with another target.
    fn with_target(self, target: Ip) -> Branch {
        match self {
            Branch::Cond { test, .. } => Branch::Cond { test, target },
            Branch::Jump { .. } => Branch::Jump { target },
            Branch::ForPrep { .. } => Branch::ForPrep { target },
            Branch::ForLoop { .. } => Branch::ForLoop { target },
            Branch::LForPrep { .. } => Branch::LForPrep { target },
            Branch::LForLoop { .. } => Branch::LForLoop { target },
            Branch::PushNilJump { .. } => Branch::PushNilJump { target },
        }
    }
}

/// Jump targets and edges of one prototype.
pub(super) struct Cfg<'a> {
    ops: &'a [Op],
    branches: Box<[Option<Branch>]>,
    /// Sources of the jumps that target each instruction. Fallthrough edges
    /// are not listed.
    incoming: Box<[Vec<Ip>]>,
    /// First jump whose target lies outside the instruction stream, kept so
    /// that [`Cfg::validate`] can report it with context.
    invalid: Option<(Ip, i64)>,
    /// Memoized ends of value clusters, keyed by first jump and base depth.
    ///
    /// Discovery asks for the value cluster at every conditional jump it
    /// scans over; without memoization a chain of `n` atoms costs `2^n`.
    value_ends: RefCell<HashMap<(Ip, u32), Option<Ip>>>,
}

impl<'a> Cfg<'a> {
    /// Resolve every jump target of `ops`.
    ///
    /// Building never fails, so that a [`super::Parser`] can be constructed
    /// infallibly; [`Cfg::validate`] reports any invalid jump.
    pub(super) fn new(ops: &'a [Op]) -> Self {
        let mut branches = vec![None; ops.len()];
        let mut incoming = vec![Vec::new(); ops.len()];
        let mut invalid = None;
        for (index, op) in ops.iter().enumerate() {
            let Ok(ip) = u32::try_from(index).map(Ip) else {
                invalid.get_or_insert((Ip(u32::MAX), i64::MAX));
                break;
            };
            let Some((offset, branch)) = branch_of(op) else {
                continue;
            };
            // Offsets are relative to the instruction after the jump.
            let target = i64::from(ip.0) + 1 + i64::from(offset);
            let valid = usize::try_from(target)
                .ok()
                .filter(|&target| target < ops.len())
                .and_then(|target| u32::try_from(target).ok());
            match valid {
                Some(target) => {
                    branches[index] = Some(branch.with_target(Ip(target)));
                    incoming[target as usize].push(ip);
                }
                None => {
                    invalid.get_or_insert((ip, target));
                }
            }
        }
        Self {
            ops,
            branches: branches.into_boxed_slice(),
            incoming: incoming.into_boxed_slice(),
            invalid,
            value_ends: RefCell::new(HashMap::new()),
        }
    }

    /// Check that every jump targets an instruction of the stream and that
    /// the stream ends with `OP_END`.
    pub(super) fn validate(&self) -> Result<()> {
        if let Some((ip, target)) = self.invalid {
            return Error::new_parser(format!(
                "jump at ip{ip} targets ip{target}, outside the {} instructions",
                self.ops.len()
            ))
            .into();
        }
        if !matches!(self.ops.last(), Some(Op::End)) {
            return Error::new_parser("instruction stream does not end with OP_END").into();
        }
        Ok(())
    }

    /// Position of the terminating `OP_END`.
    pub(super) fn end(&self) -> Ip {
        Ip(u32::try_from(self.ops.len().saturating_sub(1)).unwrap_or(u32::MAX))
    }

    pub(super) fn op(&self, ip: Ip) -> Option<&'a Op> {
        self.ops.get(ip.as_usize())
    }

    pub(super) fn branch(&self, ip: Ip) -> Option<Branch> {
        self.branches.get(ip.as_usize()).copied().flatten()
    }

    /// Sources of the jumps that land on `ip`.
    pub(super) fn incoming(&self, ip: Ip) -> &[Ip] {
        self.incoming.get(ip.as_usize()).map_or(&[], Vec::as_slice)
    }

    /// Check whether control that reaches `from` continues to `target`
    /// through a chain of unconditional `OP_JMP`s, or `from` is `target`.
    ///
    /// The reference compiler threads jumps through such chains, so a branch
    /// that logically ends at `from` may be encoded as a jump to `target`.
    ///
    /// A chain ends at its first backward jump, the closing jump of a `while`
    /// loop. The compiler resolves that jump to the loop head right away, so
    /// it never threads a jump on through a `break` at the head.
    pub(super) fn chain_reaches(&self, from: Ip, target: Ip) -> bool {
        let mut ip = from;
        // Every step moves forward, so the walk ends.
        while ip != target {
            match self.branch(ip) {
                Some(Branch::Jump { target: next }) if next > ip => ip = next,
                Some(Branch::Jump { target: next }) => return next == target,
                _ => return false,
            }
        }
        true
    }

    /// Find where a construct that logically exits to `target` ends, given
    /// that it starts at `from` and must end at or before `end`.
    ///
    /// A target inside `[from, end]` is the end itself. Otherwise the jump
    /// was threaded, so the end is the last `OP_JMP` in `[from, end]` whose
    /// chain reaches `target`: the construct is followed directly by that
    /// jump, which is either the enclosing block's closing jump or a `break`.
    pub(super) fn threaded_end(&self, from: Ip, end: Ip, target: Ip) -> Option<Ip> {
        if from <= target && target <= end {
            return Some(target);
        }
        (from.0..=end.0).rev().map(Ip).find(|&ip| {
            matches!(self.branch(ip), Some(Branch::Jump { .. })) && self.chain_reaches(ip, target)
        })
    }

    /// Find where an `if` statement without an `else` block ends, given that
    /// its `then` block starts at `body`, its false exit is encoded as a jump
    /// to `exit`, and it must end at or before `end`. `loop_exit` is the exit
    /// of the innermost loop.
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
    pub(super) fn threaded_if_end(
        &self,
        body: Ip,
        end: Ip,
        exit: Ip,
        loop_exit: Option<Ip>,
    ) -> Option<Ip> {
        let last = self.threaded_end(body, end, exit)?;
        if last == exit && !self.enters_block(body, last) {
            return Some(last);
        }
        self.closing_jump(body, last, exit, loop_exit)
            // Let the parser report the jump that does not fit.
            .or(Some(last))
    }

    /// Find the last `OP_JMP` in `[body, end]` that leads to `exit` and leaves
    /// a closed block between `body` and itself.
    fn closing_jump(&self, body: Ip, end: Ip, exit: Ip, loop_exit: Option<Ip>) -> Option<Ip> {
        (body.0..=end.0).rev().map(Ip).find(|&ip| {
            matches!(self.branch(ip), Some(Branch::Jump { .. }))
                && self.chain_reaches(ip, exit)
                && self.is_closed_block(body, ip, [exit, exit], loop_exit)
        })
    }

    /// Find the start of the `else` block of an `if` whose false exit was threaded through
    /// the `break` that starts the block.
    ///
    /// The `then` block starts at `body`, the false exit is encoded as a jump
    /// to `exit`, and the statement must end at or before `end`. `loop_exit`
    /// is the exit of the innermost loop.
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
    pub(super) fn threaded_else(
        &self,
        body: Ip,
        end: Ip,
        exit: Ip,
        loop_exit: Option<Ip>,
    ) -> Option<Ip> {
        let mut elses = self.breaking_elses(body, end, exit, loop_exit);
        let mut take_else = |body: Ip| {
            let index = elses
                .iter()
                .position(|&else_| self.fits_else(body, else_, exit, loop_exit))?;
            Some(elses.remove(index).0)
        };
        for jump in (body.0..end.0).rev().map(Ip) {
            if matches!(self.branch(jump), Some(Branch::Cond { target, .. }) if target == exit) {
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
    pub(super) fn contested_else(
        &self,
        body: Ip,
        end: Ip,
        exit: Ip,
        loop_exit: Option<Ip>,
    ) -> Option<Ip> {
        if body <= exit && exit <= end {
            return None;
        }
        let conditions = |from: Ip, to: Ip| {
            (from.0..to.0).map(Ip).filter(|&jump| {
                matches!(self.branch(jump), Some(Branch::Cond { target, .. }) if target == exit)
            })
        };
        let last_end = self.closing_jump(body, end, exit, loop_exit);
        let elses = self.breaking_elses(body, end, exit, loop_exit);
        elses
            .iter()
            .filter(|&&else_| self.fits_else(body, else_, exit, loop_exit))
            .filter(|&&else_| {
                // Without the `else` block, the statement ends at `last_end`.
                // The block then needs an owner after that point.
                last_end.is_none_or(|last_end| {
                    last_end < else_.0
                        && !conditions(last_end, else_.0)
                            .any(|jump| self.fits_else(jump.offset(1), else_, exit, loop_exit))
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
                        matches!(self.branch(test), Some(Branch::Cond { .. }))
                            && matches!(self.branch(body), Some(Branch::Jump { .. }))
                            && self.chain_reaches(body, exit)
                    });
                    holds_at_break
                        || self.closing_jump(inner, skip, exit, loop_exit).is_some()
                        || elses.iter().any(|&else_| {
                            else_.0 < start && self.fits_else(inner, else_, exit, loop_exit)
                        })
                })
            })
    }

    /// Find the possible `else` blocks in `[body, end)` that start with a
    /// `break` to `exit`, as their start and the target of the jump over them.
    fn breaking_elses(&self, body: Ip, end: Ip, exit: Ip, loop_exit: Option<Ip>) -> Vec<(Ip, Ip)> {
        (body.0.saturating_add(1)..end.0)
            .map(Ip)
            .filter_map(|start| {
                let (Some(Branch::Jump { .. }), Some(Branch::Jump { target })) =
                    (self.branch(start), self.branch(Ip(start.0 - 1)))
                else {
                    return None;
                };
                let starts_with_break = start != exit && self.chain_reaches(start, exit);
                let skips_else = target != start
                    && !loop_exit.is_some_and(|loop_exit| self.chain_reaches(loop_exit, target))
                    // The `else` block must end inside the enclosing block. A
                    // jump out of it, such as that of an `until` condition,
                    // shows that the two `OP_JMP`s are `break`s of a loop
                    // that started earlier. Jumps into the block are fine:
                    // `exit` is inside it when the `break` leaves a loop at
                    // the start of the block.
                    && self.threaded_end(start, end, target).is_some_and(|else_end| {
                        !self.leaves_block(start, else_end, [target, exit], loop_exit)
                    });
                (starts_with_break && skips_else).then_some((start, target))
            })
            .collect()
    }

    /// Check whether the `then` block at `body` can end right before an
    /// `else` block found by [`Self::breaking_elses`].
    fn fits_else(
        &self,
        body: Ip,
        (start, target): (Ip, Ip),
        exit: Ip,
        loop_exit: Option<Ip>,
    ) -> bool {
        let skip = Ip(start.0 - 1);
        body <= skip && self.is_closed_block(body, skip, [target, exit], loop_exit)
    }

    /// Check whether `[body, end)` can be the `then` block of an `if`, where
    /// the instruction at `end` is the jump over the `else` block or a `break`
    /// after the statement: no jump may enter or leave the block (see
    /// [`Self::enters_block`] and [`Self::leaves_block`]).
    fn is_closed_block(&self, body: Ip, end: Ip, exits: [Ip; 2], loop_exit: Option<Ip>) -> bool {
        !self.enters_block(body, end) && !self.leaves_block(body, end, exits, loop_exit)
    }

    /// Check whether a jump from outside `[body, end]` enters `[body, end)`,
    /// other than one from before the block to `body`.
    fn enters_block(&self, body: Ip, end: Ip) -> bool {
        (body.0..end.0).map(Ip).any(|ip| {
            self.incoming(ip)
                .iter()
                .any(|&source| source > end || (source < body && ip != body))
        })
    }

    /// Check whether a jump leaves `[body, end)` for anywhere but `end`, one
    /// of `exits` or `loop_exit`. Jumps to those are the ones of a `break` and
    /// of statements at the end of the block.
    fn leaves_block(&self, body: Ip, end: Ip, exits: [Ip; 2], loop_exit: Option<Ip>) -> bool {
        (body.0..end.0).map(Ip).any(|ip| {
            self.branch(ip).is_some_and(|branch| {
                let target = branch.target();
                !(body <= target && target <= end
                    || exits.contains(&target)
                    || loop_exit.is_some_and(|exit| self.chain_reaches(exit, target)))
            })
        })
    }

    /// Look up the memoized end of the value cluster starting with the jump
    /// at `first` above depth `base`. The outer option is `None` when
    /// [`Self::memoize_value_end`] has not recorded it yet.
    pub(super) fn memoized_value_end(&self, first: Ip, base: u32) -> Option<Option<Ip>> {
        self.value_ends.borrow().get(&(first, base)).copied()
    }

    /// Record the end of the value cluster starting with the jump at `first`
    /// above depth `base`, or that there is no such cluster.
    pub(super) fn memoize_value_end(&self, first: Ip, base: u32, end: Option<Ip>) {
        self.value_ends.borrow_mut().insert((first, base), end);
    }

    /// Last backward `OP_JMP` to `head` from inside `[head, end)`, which
    /// closes a `while` loop starting at `head`.
    pub(super) fn while_back_jump(&self, head: Ip, end: Ip) -> Option<Ip> {
        self.incoming(head)
            .iter()
            .copied()
            .filter(|&source| head <= source && source < end)
            .filter(|&source| matches!(self.branch(source), Some(Branch::Jump { .. })))
            .max()
    }

    /// Backward conditional jumps to `head` from inside `(head, end)`. The
    /// last one closes a `repeat` loop starting at `head`, unless a `while`
    /// loop there closes after it.
    pub(super) fn repeat_back_jumps(&self, head: Ip, end: Ip) -> impl Iterator<Item = Ip> + '_ {
        self.incoming(head)
            .iter()
            .copied()
            .filter(move |&source| head < source && source < end)
            .filter(|&source| matches!(self.branch(source), Some(Branch::Cond { .. })))
    }
}

/// Relative offset and role of a control-transfer instruction.
///
/// The returned branch carries a placeholder target; [`Cfg::new`] replaces
/// it with the resolved absolute target.
fn branch_of(op: &Op) -> Option<(i32, Branch)> {
    let placeholder = Ip(0);
    let cond = |test| Branch::Cond {
        test,
        target: placeholder,
    };
    Some(match *op {
        Op::JumpNe { offset } => (offset, cond(Test::Compare(BinOp::Ne))),
        Op::JumpEq { offset } => (offset, cond(Test::Compare(BinOp::Eq))),
        Op::JumpLt { offset } => (offset, cond(Test::Compare(BinOp::Lt))),
        Op::JumpLe { offset } => (offset, cond(Test::Compare(BinOp::Le))),
        Op::JumpGt { offset } => (offset, cond(Test::Compare(BinOp::Gt))),
        Op::JumpGe { offset } => (offset, cond(Test::Compare(BinOp::Ge))),
        Op::JumpTrue { offset } => (offset, cond(Test::True)),
        Op::JumpFalse { offset } => (offset, cond(Test::False)),
        Op::JumpOnTrue { offset } => (offset, cond(Test::OnTrue)),
        Op::JumpOnFalse { offset } => (offset, cond(Test::OnFalse)),
        Op::Jump { offset } => (
            offset,
            Branch::Jump {
                target: placeholder,
            },
        ),
        Op::ForPrep { offset } => (
            offset,
            Branch::ForPrep {
                target: placeholder,
            },
        ),
        Op::ForLoop { offset } => (
            offset,
            Branch::ForLoop {
                target: placeholder,
            },
        ),
        Op::LForPrep { offset } => (
            offset,
            Branch::LForPrep {
                target: placeholder,
            },
        ),
        Op::LForLoop { offset } => (
            offset,
            Branch::LForLoop {
                target: placeholder,
            },
        ),
        // `OP_PUSHNILJMP` behaves as a jump with offset 1.
        Op::PushNilJump => (
            1,
            Branch::PushNilJump {
                target: placeholder,
            },
        ),
        _ => return None,
    })
}

/// Operand-stack effect `(pops, pushes)` of an instruction that may appear
/// inside an expression, at absolute stack depth `depth`.
///
/// Returns `None` for instructions that end a statement or transfer control
/// (assignments, `OP_POP`, call statements, returns, jumps).
///
/// A call that keeps all of its results (`MULT_RET`) counts as pushing one
/// value. The compiler emits it only as the last argument of another call,
/// which consumes every value above its function's absolute offset, so the
/// depth after that call is the same however many results there were.
pub(super) fn expression_effect(op: &Op, depth: u32) -> Option<(u32, u32)> {
    Some(match *op {
        Op::PushNil { count } => (0, count),
        Op::PushInt { .. }
        | Op::PushString { .. }
        | Op::PushNum { .. }
        | Op::PushNegNum { .. }
        | Op::PushUpvalue { .. }
        | Op::GetLocal { .. }
        | Op::GetGlobal { .. }
        | Op::CreateTable { .. } => (0, 1),
        Op::GetTable => (2, 1),
        Op::GetDotted { .. } | Op::GetIndexed { .. } => (1, 1),
        Op::PushSelf { .. } => (1, 2),
        Op::SetList { count, .. } => (count, 0),
        Op::SetMap { count } => (count.checked_mul(2)?, 0),
        Op::Add | Op::Sub | Op::Mult | Op::Div | Op::Pow => (2, 1),
        Op::AddI { .. } | Op::Minus | Op::Not => (1, 1),
        Op::Concat { count } => (count, 1),
        Op::Closure { upvalue_count, .. } => (upvalue_count, 1),
        // `OP_CALL A B` calls the function at absolute stack offset `A`,
        // consuming it and everything above it, and pushes `B` results. A
        // call with no results is a statement.
        Op::Call {
            stack_offset,
            results,
        } if results != 0 && stack_offset < depth => (
            depth - stack_offset,
            if results == MULT_RET { 1 } else { results },
        ),
        _ => return None,
    })
}
