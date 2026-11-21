//! Call snapshots under premise P1: a register a callee clobbered holds nothing a compiler would
//! pass, so a call that reads it does not take it as an argument.

use fd_ir::{Inst, InstData, Op, UndefReason};

use super::{RuleKind, Simplifier};

impl Simplifier<'_> {
    /// Drops from the snapshot of a `Call` or `TailCall` every register whose value is that
    /// register's `undef.clobber`: the register and its operand leave the site's read list and
    /// the instruction together. `Return` and `IndirectJump` snapshots are left to analysis.
    pub(super) fn drop_clobbered_reads(&mut self, inst: Inst, data: &InstData) {
        let site = data.site();
        let args = self.func.args(inst);
        let reads = self.func.site_reads(site);
        let clobbered = |reg: fd_ir::RegId, value: Inst| {
            let value = self.func.inst(value);
            value.op == Op::Undef && value.undef_reason() == UndefReason::Clobber && value.reg() == reg
        };
        // The target comes first, then one operand per register read.
        let Some(snapshot) = args.get(1..).filter(|snapshot| snapshot.len() == reads.len()) else { return };
        if !reads.iter().zip(snapshot).any(|(&reg, &value)| clobbered(reg, value)) {
            return;
        }
        let mut regs = core::mem::take(&mut self.s.regs);
        let mut operands = core::mem::take(&mut self.s.operands);
        regs.clear();
        operands.clear();
        operands.push(args[0]);
        let mut dropped = 0;
        for (&reg, &value) in reads.iter().zip(snapshot) {
            if clobbered(reg, value) {
                dropped += 1;
            } else {
                regs.push(reg);
                operands.push(value);
            }
        }
        self.func.set_site_reads(site, &regs);
        let rewritten = self.func.variadic(data.op, data.sub, data.ty, &operands, &[], data.aux());
        self.replace_with_data(inst, rewritten);
        self.s.stats.fired[RuleKind::Call as usize] += dropped;
        self.s.regs = regs;
        self.s.operands = operands;
    }
}
