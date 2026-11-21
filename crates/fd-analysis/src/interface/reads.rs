//! Which values matter to what the function does: a backward marking from the instructions that
//! have an effect (memory, control, calls, exits) through pure operations and block parameters.
//! The *sound* marking gives the summary's `reads`; the presentation runs the same marking with
//! narrower roots (INTERFACE.md sections 2 and 3).

use fd_ir::{AbiDesc, Cfg, Function, Inst, Op, RegClass, RegSet};

use super::exits::unknown_sets;
use super::{Callee, InterfaceContext};

/// The value matters to the function's behaviour or to a register a caller may read.
pub(crate) const SOUND: u8 = 1;
/// The value has a use that is not passing a register on unchanged (presentation).
pub(crate) const SEMANTIC: u8 = 2;
/// The value reaches the function's printed result.
pub(crate) const RESULT: u8 = 4;

#[derive(Default)]
pub(crate) struct Relevance {
    marks: Vec<u8>,
    work: Vec<Inst>,
}

/// The registers a tail call's callee reads, and those it preserves.
pub(crate) fn tail_callee_sets(
    func: &Function,
    abi: &AbiDesc,
    ctx: &InterfaceContext,
    tail: Inst,
) -> (RegSet, RegSet) {
    let site = func.site(func.inst(tail).site());
    let callee = ctx.callees.map_or(Callee::Unknown, |c| c.callee(func.inst_va(tail), site.target));
    let all = abi.call_clobbers.union(abi.callee_saved);
    match callee {
        Callee::Summary(s, _) if s.known => (s.reads, all.difference(s.writes).difference(s.clobbers)),
        Callee::Proto(p, _) => (p.reads, all.difference(p.writes).difference(p.clobbers)),
        _ => {
            let (writes, clobbers) = unknown_sets(abi, ctx);
            let reads = RegSet::from_regs(abi.int_args).union(RegSet::from_regs(abi.vec_args));
            (reads, all.difference(writes).difference(clobbers))
        }
    }
}

impl Relevance {
    pub(crate) fn reset(&mut self, func: &Function) {
        self.marks.clear();
        self.marks.resize(func.num_insts(), 0);
        self.work.clear();
    }

    pub(crate) fn marked(&self, value: Inst, bit: u8) -> bool {
        self.marks.get(value.index()).is_some_and(|m| m & bit != 0)
    }

    pub(crate) fn push(&mut self, value: Inst, bit: u8) {
        if let Some(m) = self.marks.get_mut(value.index())
            && *m & bit == 0
        {
            *m |= bit;
            self.work.push(value);
        }
    }

    /// Marks every operand of `inst` (not its edges' arguments).
    pub(crate) fn push_args(&mut self, func: &Function, inst: Inst, bit: u8) {
        for i in 0..func.args(inst).len() {
            let value = func.args(inst)[i];
            self.push(value, bit);
        }
    }

    /// Roots every instruction has whatever the presentation decides: memory, control flow,
    /// trapping operations, unknown effects, intrinsics. Returns `false` for the site-carrying
    /// instructions whose roots depend on the callee (`Call`, `TailCall`, `Return`, `IndirectJump`).
    pub(crate) fn common_roots(&mut self, func: &Function, inst: Inst, bit: u8) -> bool {
        match func.op(inst) {
            Op::Call | Op::TailCall | Op::Return | Op::IndirectJump => false,
            Op::Store
            | Op::Load
            | Op::Unknown
            | Op::Intrinsic
            | Op::TrapIf
            | Op::Branch
            | Op::Switch
            | Op::UDiv
            | Op::SDiv
            | Op::URem
            | Op::SRem => {
                self.push_args(func, inst, bit);
                true
            }
            _ => true,
        }
    }

    /// Follows marked values back through pure operations and block parameters.
    pub(crate) fn propagate(&mut self, func: &Function, cfg: &Cfg, bit: u8) {
        while let Some(value) = self.work.pop() {
            let op = func.op(value);
            if op == Op::Param {
                let Some(block) = func.inst_block(value) else { continue };
                let Some(index) = func.block_params(block).position(|p| p == value) else { continue };
                for i in 0..cfg.pred_edges(block).len() {
                    let edge = cfg.pred_edges(block)[i];
                    if let Some(&arg) = func.edge_args(edge).get(index) {
                        self.push(arg, bit);
                    }
                }
            } else if op.is_pure() {
                self.push_args(func, value, bit);
            }
        }
    }

    /// The sound marking: a value is relevant when the function's effects or a register in
    /// `writes` at some exit may depend on it.
    pub(crate) fn sound(
        &mut self,
        func: &Function,
        cfg: &Cfg,
        abi: &AbiDesc,
        ctx: &InterfaceContext,
        writes: RegSet,
        _has_ijump: bool,
    ) {
        self.reset(func);
        for &block in cfg.rpo() {
            for inst in func.block_insts(block) {
                if self.common_roots(func, inst, SOUND) {
                    continue;
                }
                match func.op(inst) {
                    Op::Call | Op::IndirectJump => self.push_args(func, inst, SOUND),
                    Op::Return => {
                        let reads = func.site_reads(func.inst(inst).site());
                        for (i, &reg) in reads.iter().enumerate() {
                            if reg == abi.sp || writes.contains(reg) {
                                let value = func.args(inst)[i];
                                self.push(value, SOUND);
                            }
                        }
                    }
                    Op::TailCall => {
                        let (reads_t, preserves_t) = tail_callee_sets(func, abi, ctx, inst);
                        let regs = func.site_reads(func.inst(inst).site());
                        let head = func.args(inst).len() - regs.len();
                        for i in 0..head {
                            let value = func.args(inst)[i];
                            self.push(value, SOUND);
                        }
                        for (i, &reg) in regs.iter().enumerate() {
                            let relevant = reg == abi.sp
                                || reads_t.contains(reg)
                                || (preserves_t.contains(reg) && writes.contains(reg));
                            if relevant {
                                let value = func.args(inst)[head + i];
                                self.push(value, SOUND);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.propagate(func, cfg, SOUND);
    }

    /// The summary's `reads`: registers whose `EntryReg` is relevant, except the stack pointer and
    /// the status flags (compiled code reads no flag at entry; the lifter never passes them). With
    /// an unresolved jump, whose continuation may read any argument register although its
    /// snapshot lists only the general registers, also every argument register.
    pub(crate) fn read_set(&self, func: &Function, abi: &AbiDesc, has_ijump: bool) -> RegSet {
        let mut reads = RegSet::EMPTY;
        for inst in func.block_insts(func.entry()) {
            let data = func.inst(inst);
            if data.op == Op::EntryReg && self.marked(inst, SOUND) {
                reads.insert(data.reg());
            }
        }
        if has_ijump {
            reads = reads.union(RegSet::from_regs(abi.int_args)).union(RegSet::from_regs(abi.vec_args));
        }
        reads.remove(abi.sp);
        for reg in reads.iter() {
            if func.isa().reg(reg).is_some_and(|d| d.class == RegClass::Flag) {
                reads.remove(reg);
            }
        }
        reads
    }
}
