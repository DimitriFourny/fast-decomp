//! Lowering: SSA function + region tree -> [`Ast`].
//!
//! The passes, each linear in the function (`docs/EMIT.md` gives the rules and why they are
//! sound):
//!
//! 1. `classify`: which instructions are needed, how often each value is used, and what each
//!    value becomes: a leaf rebuilt at every use, a part of its only user's expression, or a
//!    variable.
//! 2. `coalesce`: liveness of the values that block parameters connect, at the positions where
//!    the lowered text reads them, and merging of parameters with their arguments when their
//!    live ranges do not intersect.
//! 3. `build`: one walk of the region tree that writes statements, conditions and the parallel
//!    copies of every edge.
//! 4. `vars`: the declared type class of every variable, and the frame layout.

mod build;
mod classify;
mod coalesce;
mod rotate;
mod vars;

use fd_core::{BitSet, IdxVec};
use fd_ir::{AbiDesc, Block, Cfg, DomTree, Function, Inst, Op, UndefReason};
use fd_structure::{NodeId, Regions};

use crate::ast::{Arg, Ast, Case, ExprId, VarId};
use crate::{EmitInput, EmitOptions, EmitStats, Facts};

/// What a value (or a void instruction) becomes in the text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Class {
    /// Not emitted on its own: dead, or a void instruction handled by its region node.
    None,
    /// A constant or a frame address: rebuilt at every use.
    Leaf,
    /// A width cast of a variable that is used several times: rebuilt at every use.
    Cast,
    /// A repeated `EntryReg` of a register: the first one stands for it.
    Alias,
    /// Part of the expression of its only user.
    Inline,
    /// A variable assigned where the instruction stands.
    Var,
    /// A variable assigned by the call, unknown effect or intrinsic it projects.
    Out,
    /// A block parameter: a variable assigned by the copies of the incoming edges.
    Param,
    /// The value of a register at function entry.
    Input,
    /// A statement of its own: store, call, unknown effect, trap check, unused division.
    Stmt,
}

impl Class {
    /// The value lives in a variable.
    #[inline]
    pub fn is_variable(self) -> bool {
        matches!(self, Class::Var | Class::Out | Class::Param | Class::Input)
    }
}

/// The instruction is emitted (or part of something emitted).
pub(crate) const NEEDED: u8 = 1;
/// The value must be a variable: it is used from a block the entry does not reach.
pub(crate) const FORCE_VAR: u8 = 2;
/// The value's expression must be evaluated exactly once and unconditionally: it holds a
/// division that can trap, or a call.
pub(crate) const ONCE: u8 = 4;
/// The value's expression holds a call.
pub(crate) const CALL: u8 = 8;

pub(crate) const NO_SENS: u32 = u32::MAX;
pub(crate) const NO_CAND: u32 = u32::MAX;

/// Deepest expression a value is inlined into; beyond it the value becomes a variable. Bounds
/// the recursion of everything that walks expressions, and the length of a printed line.
pub(crate) const MAX_EXPR_DEPTH: u8 = 12;

/// One entry of a candidate's live range: what the lowered text does with it in one block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LiveEntry {
    pub block: u32,
    /// Position number of the last statement of the block that reads the value; 0 when none.
    pub last_use: u32,
    pub live_out: bool,
    pub live_in: bool,
}

/// Per-thread buffers of the lowering. Nothing in it survives a function.
#[derive(Default)]
pub struct LowerScratch {
    // -- per instruction --
    pub(crate) uses: IdxVec<Inst, u32>,
    pub(crate) user: IdxVec<Inst, Inst>,
    pub(crate) class: IdxVec<Inst, Class>,
    pub(crate) flags: IdxVec<Inst, u8>,
    /// Position number: increasing along every block, parameters first.
    pub(crate) num: IdxVec<Inst, u32>,
    /// Number of barrier instructions before this one in its block.
    pub(crate) epoch: IdxVec<Inst, u32>,
    /// Epoch of the earliest load or trapping op in the value's inline expression.
    pub(crate) sens: IdxVec<Inst, u32>,
    pub(crate) depth: IdxVec<Inst, u8>,
    /// The statement an inlined instruction ends up in.
    pub(crate) root: IdxVec<Inst, Inst>,
    pub(crate) cand: IdxVec<Inst, u32>,
    pub(crate) var: IdxVec<Inst, VarId>,
    /// The first `EntryReg` of each register.
    pub(crate) first_entry: Vec<Inst>,
    /// Scratch list of the values one instruction reads.
    pub(crate) block_stack_insts: Vec<Inst>,
    /// Worklist of the needed-instruction marking.
    pub(crate) work: Vec<Inst>,
    /// Stores a call fact says the call's arguments carry (left out of the text).
    pub(crate) removable: BitSet<Inst>,
    /// Per register: how many low bits of its entry value the text reads (`u32::MAX`: all, in
    /// a way no narrower variable can serve), and the width its input variable is declared with
    /// when a parameter fact makes it narrower (0: not narrowed).
    pub(crate) input_bits: Vec<u32>,
    pub(crate) narrow_bits: Vec<u32>,
    // -- liveness and coalescing (indexed by candidate) --
    pub(crate) cand_value: Vec<Inst>,
    pub(crate) cand_key: Vec<u64>,
    pub(crate) eff_uses: Vec<(u32, u32, u32)>,
    pub(crate) use_start: Vec<u32>,
    pub(crate) sorted_uses: Vec<(u32, u32)>,
    pub(crate) live_start: Vec<u32>,
    pub(crate) live: Vec<LiveEntry>,
    pub(crate) block_stamp: Vec<u32>,
    pub(crate) block_slot: Vec<u32>,
    pub(crate) block_stack: Vec<Block>,
    pub(crate) dom_pre: IdxVec<Block, u32>,
    pub(crate) dom_last: IdxVec<Block, u32>,
    pub(crate) dom_order: Vec<Block>,
    pub(crate) cand_dom: Vec<(u32, u32)>,
    pub(crate) uf_parent: Vec<u32>,
    pub(crate) class_next: Vec<u32>,
    pub(crate) class_head: Vec<u32>,
    pub(crate) class_size: Vec<u32>,
    pub(crate) class_var: Vec<VarId>,
    pub(crate) walk_stack: Vec<(u32, bool)>,
    pub(crate) merged: Vec<u32>,
    pub(crate) rotate_copies: Vec<(VarId, ExprId)>,
    pub(crate) rotate_skipped: Vec<VarId>,
    // -- building --
    pub(crate) break_count: IdxVec<NodeId, u32>,
    pub(crate) extra_label: BitSet<Block>,
    pub(crate) node_stack: Vec<NodeId>,
    pub(crate) arg_stack: Vec<Arg>,
    pub(crate) shown_stack: Vec<u32>,
    pub(crate) expr_stack: Vec<ExprId>,
    pub(crate) seq_stack: Vec<(VarId, ExprId)>,
    pub(crate) moves: Vec<Move>,
    pub(crate) move_reads: Vec<VarId>,
    pub(crate) read_count: Vec<u32>,
    pub(crate) case_stack: Vec<Case>,
    pub(crate) case_groups: Vec<(u64, u32, u32)>,
    pub(crate) value_stack: Vec<u64>,
    pub(crate) frame_uses: Vec<FrameUse>,
    pub(crate) var_votes: Vec<u8>,
}

/// One pending assignment of a parallel copy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Move {
    pub dst: VarId,
    pub src: ExprId,
    /// The variables `src` reads: a range of `move_reads`.
    pub reads: (u32, u32),
    pub done: bool,
}

/// A use of a frame address: an access of `size` bytes, or (size 0) the address as a value.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct FrameUse {
    pub offset: i64,
    pub size: u32,
}

pub(crate) struct Lower<'a, 's> {
    pub func: &'a Function,
    pub cfg: &'a Cfg,
    pub dom: &'a DomTree,
    pub regions: &'a Regions,
    pub abi: &'a AbiDesc,
    pub facts: Facts<'a>,
    pub opts: EmitOptions,
    pub t: &'s mut LowerScratch,
    pub ast: &'s mut Ast,
    pub stats: &'s mut EmitStats,
}

/// Lowers the function of `input` into `ast`.
pub(crate) fn lower(input: &EmitInput<'_>, t: &mut LowerScratch, ast: &mut Ast, stats: &mut EmitStats) {
    ast.clear();
    // The raw presentation ignores every fact about calls, parameters and results.
    let facts = presented_facts(input);
    let mut lower = Lower {
        func: input.func,
        cfg: input.cfg,
        dom: input.dom,
        regions: input.regions,
        abi: input.abi,
        facts,
        opts: input.options,
        t,
        ast,
        stats,
    };
    lower.classify();
    lower.coalesce();
    lower.assign_vars();
    lower.build();
    lower.finish_vars();
}

impl Lower<'_, '_> {
    /// The value a rebuilt-at-use value stands for: the operand of a `Cast`, the first
    /// `EntryReg` of an `Alias`.
    #[inline]
    pub(crate) fn through(&self, mut value: Inst) -> Inst {
        loop {
            match self.t.class[value] {
                Class::Cast => value = self.func.args(value)[0],
                Class::Alias => {
                    let reg = self.func.inst(value).reg();
                    match self.t.first_entry.get(reg.index()).and_then(|first| first.expand()) {
                        Some(first) if first != value => value = first,
                        _ => return value,
                    }
                }
                _ => return value,
            }
        }
    }

    /// The register whose value a call statement assigns with `=` (`v = f(..)`), and the only
    /// one a call may be inlined for: the first result register of the call's fact, else the
    /// ABI's first integer result register. Other registers the call writes print as
    /// explicit outputs.
    pub(crate) fn primary_reg(&self, call: Inst) -> Option<fd_ir::RegId> {
        match self.facts.call(call) {
            Some(fact) => fact.results.first().copied(),
            None => self.abi.int_results.first().copied(),
        }
    }

    /// Whether operand `index` of `inst` is printed ([`entry_shown`]).
    #[inline]
    pub(crate) fn shown(&self, inst: Inst, index: usize) -> bool {
        entry_shown(self.func, self.abi, &self.facts, self.opts.raw, inst, index)
    }

    /// `value` as an offset from the stack pointer at entry, when it is `EntryReg(sp)` plus or
    /// minus constants.
    pub(crate) fn frame_offset(&self, value: Inst) -> Option<i64> {
        frame_offset(self.func, self.abi, value, 3)
    }
}

fn frame_offset(func: &Function, abi: &AbiDesc, value: Inst, fuel: u32) -> Option<i64> {
    let data = func.inst(value);
    match data.op {
        Op::EntryReg => (data.reg() == abi.sp).then_some(0),
        Op::Add | Op::Sub if fuel > 0 && data.lane().is_scalar() => {
            let args = func.args(value);
            let (a, b) = (args[0], args[1]);
            if let Some(k) = func.const_u64(b) {
                let base = frame_offset(func, abi, a, fuel - 1)?;
                let k = k as i64;
                Some(if data.op == Op::Add { base.wrapping_add(k) } else { base.wrapping_sub(k) })
            } else if data.op == Op::Add {
                let k = func.const_u64(a)?;
                Some(frame_offset(func, abi, b, fuel - 1)?.wrapping_add(k as i64))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether operand `index` of the site instruction `inst` is printed (a call or exit
/// argument, an input of an unknown effect). The text leaves out the snapshot entries that a
/// fact says are no argument or result, and, in the readable presentation, those that provably
/// carry nothing: what a call left in the register (`undef.clobber` of itself, premise P1), the
/// stack pointer where the call model puts it, and at exits a register that still holds its value
/// at entry where the caller expects it kept. An entry the text leaves out is no use of its value
/// (`docs/EMIT.md`, "Hidden snapshot entries"). Operands that are no snapshot entry (a call's
/// target) are always printed. `facts` are those of the presentation (none when raw).
pub(crate) fn entry_shown(
    func: &Function,
    abi: &AbiDesc,
    facts: &Facts<'_>,
    raw: bool,
    inst: Inst,
    index: usize,
) -> bool {
    let op = func.op(inst);
    let fixed = match op {
        Op::Call | Op::TailCall | Op::IndirectJump => 1,
        Op::Return | Op::Unknown => 0,
        _ => return true,
    };
    if raw || index < fixed {
        return true;
    }
    let Some(&value) = func.args(inst).get(index) else { return true };
    let site = func.inst(inst).site();
    let Some(&reg) = func.site_reads(site).get(index - fixed) else { return true };
    // What a fact says.
    match op {
        Op::Call | Op::TailCall => {
            if let Some(fact) = facts.call(inst) {
                return fact.args.contains(&value);
            }
        }
        Op::Return => {
            if let Some(result) = facts.result {
                return result.regs.contains(&reg);
            }
        }
        _ => {}
    }
    let data = func.inst(value);
    if data.op == Op::Undef && data.undef_reason() == UndefReason::Clobber && data.reg() == reg {
        return false;
    }
    if op == Op::Unknown {
        return true;
    }
    if reg == abi.sp {
        return match (frame_offset(func, abi, value, 3), op) {
            (Some(offset), Op::Return) => offset != i64::from(abi.return_address_bytes),
            (Some(offset), Op::TailCall) => offset != 0,
            (Some(_), _) => false,
            (None, _) => true,
        };
    }
    let unchanged = data.op == Op::EntryReg && data.reg() == reg;
    let preserved = match op {
        // A result register keeps its place even when it returns its entry value.
        Op::Return => abi.int_results.first() != Some(&reg) && abi.vec_results.first() != Some(&reg),
        Op::TailCall | Op::IndirectJump => abi.callee_saved.contains(reg),
        _ => false,
    };
    !(unchanged && preserved)
}

/// The facts the presentation uses: none about calls, parameters and results when raw.
pub(crate) fn presented_facts<'a>(input: &EmitInput<'a>) -> Facts<'a> {
    if input.options.raw {
        Facts { notes: input.facts.notes, size: input.facts.size, ..Facts::default() }
    } else {
        *input.facts
    }
}

/// Writes into `out` the function of `input` with every snapshot entry the text leaves out
/// ([`entry_shown`]) removed from its site, and without the prepared stack-argument stores the
/// call facts state as arguments: the program the text states. Returns whether anything was
/// removed (otherwise `out` is not touched).
pub(crate) fn narrow(input: &EmitInput<'_>, out: &mut Function) -> bool {
    let func = input.func;
    let facts = presented_facts(input);
    let raw = input.options.raw;
    let hidden = |inst: Inst| {
        (0..func.args(inst).len()).any(|index| !entry_shown(func, input.abi, &facts, raw, inst, index))
    };
    let sites =
        || func.blocks().flat_map(|block| func.block_insts(block)).filter(|&inst| func.op(inst).has_site());
    let removable = || facts.calls.iter().flat_map(|call| call.removable_stores).copied();
    let is_store = |inst: Inst| inst.index() < func.num_insts() && func.op(inst) == Op::Store;
    if !sites().any(hidden) && !removable().any(is_store) {
        return false;
    }
    out.clone_from(func);
    // The prepared stack-argument stores the text states as arguments.
    for store in removable().filter(|&store| is_store(store)) {
        if out.inst_block(store).is_some() {
            out.remove(store);
        }
    }
    let (mut head, mut kept, mut regs) = (Vec::new(), Vec::new(), Vec::new());
    for inst in sites().filter(|&inst| hidden(inst)) {
        let data = *func.inst(inst);
        let site = data.site();
        let fixed = func.args(inst).len() - func.site_reads(site).len();
        head.clear();
        kept.clear();
        regs.clear();
        head.extend_from_slice(&func.args(inst)[..fixed]);
        for (offset, &reg) in func.site_reads(site).iter().enumerate() {
            if entry_shown(func, input.abi, &facts, raw, inst, fixed + offset) {
                kept.push(func.args(inst)[fixed + offset]);
                regs.push(reg);
            }
        }
        let narrowed = out.variadic(data.op, data.sub, data.ty, &head, &kept, data.aux());
        out.replace(inst, narrowed);
        out.set_site_reads(site, &regs);
    }
    true
}
