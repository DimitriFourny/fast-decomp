//! Control flow: terminators, traps, and the shape of the control-flow graph.
//!
//! Terminator rules run from the worklist; the graph rules (unreachable blocks, merging a block
//! into its only predecessor, skipping empty forwarding blocks) run as a phase whenever the
//! graph changed.

use fd_ir::{Block, Edge, Function, Inst, InstData, IntCC, Op, Sub, TrapKind, Ty};

use super::{RuleKind, Simplifier};

/// How far the overflow-check rule looks back along a block.
const SCAN: usize = 32;

impl Simplifier<'_> {
    /// Rules for instructions that are not pure.
    pub(super) fn visit_ordered(&mut self, inst: Inst, data: &InstData) {
        match data.op {
            Op::TrapIf => self.trap_if(inst, data),
            Op::Branch => self.branch(inst),
            Op::Switch => self.switch(inst),
            Op::Load => self.fold_constant_load(inst, data),
            Op::Call | Op::TailCall => {
                self.direct_target(inst, data);
                self.drop_clobbered_reads(inst, data);
            }
            _ => {}
        }
    }

    fn trap_if(&mut self, inst: Inst, data: &InstData) {
        let cond = self.func.args(inst)[0];
        match self.konst(cond) {
            Some(0) => self.remove(inst),
            Some(_) => {
                let trap = InstData::nullary(Op::Trap, Sub::kind_only(data.sub.kind()), Ty::VOID, 0);
                self.end_block_with(inst, trap);
            }
            None => {
                if data.trap_kind() != TrapKind::DivideError || !self.quotient_overflow_check(inst, cond) {
                    return;
                }
            }
        }
        self.count(RuleKind::Trap);
    }

    /// `trapif.de (sext(trunc q) != q)` after `q = sdiv(sext a, sext b)`: the check that the
    /// quotient of a double-width signed division fits the narrow width (x86 `idiv`). The wide
    /// division traps when `b = 0`, the check when `a = MIN` and `b = -1`: together exactly the
    /// cases in which the narrow `sdiv a, b` traps. So a narrow division placed before the wide
    /// one makes the check redundant, provided nothing observable lies between the two traps;
    /// the wide division and remainder then narrow by the ordinary rule.
    fn quotient_overflow_check(&mut self, inst: Inst, cond: Inst) -> bool {
        let Some((left, right)) = self.binary(cond, Op::ICmp) else { return false };
        if self.func.inst(cond).int_cc() != IntCC::Ne {
            return false;
        }
        for (extended, quotient) in [(left, right), (right, left)] {
            let Some(low) = self.unary(extended, Op::SExt) else { continue };
            if self.unary(low, Op::Trunc) != Some(quotient) {
                continue;
            }
            let Some((dividend, divisor)) = self.binary(quotient, Op::SDiv) else { continue };
            let (Some(a), Some(b)) = (self.unary(dividend, Op::SExt), self.unary(divisor, Op::SExt)) else {
                continue;
            };
            let narrow = self.func.ty(low);
            if self.func.ty(a) != narrow || self.bits(b) > narrow.bits() {
                continue;
            }
            // Walk back over what a trap may move across, to the earliest wide division or
            // remainder of these operands.
            let mut first = None;
            let mut seen_quotient = false;
            let mut cursor = self.func.prev_inst(inst);
            for _ in 0..SCAN {
                let Some(earlier) = cursor else { break };
                let sibling = matches!(self.op(earlier), Op::SDiv | Op::SRem)
                    && self.func.args(earlier) == [dividend, divisor];
                if sibling {
                    first = Some(earlier);
                    seen_quotient |= earlier == quotient;
                } else if !self.is_unobservable(earlier) {
                    break;
                }
                cursor = self.func.prev_inst(earlier);
            }
            let Some(first) = first.filter(|_| seen_quotient) else { continue };
            let b = if self.func.ty(b) == narrow {
                b
            } else {
                self.make(first, InstData::unary(Op::SExt, Sub::NONE, narrow, b, 0))
            };
            self.make(first, InstData::binary(Op::SDiv, Sub::NONE, narrow, a, b, 0));
            self.remove(inst);
            // The wide operations can now be narrowed.
            self.touch_users(dividend);
            return true;
        }
        false
    }

    /// Replaces `inst` by the terminator `data` and deletes the rest of its block, which is
    /// never executed. Blocks that became unreachable are removed at once: they may use values
    /// that were just deleted.
    fn end_block_with(&mut self, inst: Inst, data: InstData) {
        let Some(block) = self.func.inst_block(inst) else { return };
        self.s.edits += 1;
        self.s.cse_clean = false;
        while let Some(last) = self.func.last_inst(block).filter(|&last| last != inst) {
            self.releasing_operands(last, |this| this.s.uses.remove_inst(this.func, last));
        }
        self.replace_with_data(inst, data);
        self.s.cfg.compute(self.func);
        self.remove_unreachable();
        self.s.cfg_dirty = true;
        self.s.dom_valid = false;
        self.s.params_dirty = true;
    }

    fn same_edge(func: &Function, a: Edge, b: Edge) -> bool {
        func.edge_target(a) == func.edge_target(b) && func.edge_args(a) == func.edge_args(b)
    }

    fn jump_along(&mut self, inst: Inst, edge: Edge) {
        self.replace_with_data(inst, Function::jump_data(edge));
        self.s.cfg_dirty = true;
        self.s.dom_valid = false;
        self.s.params_dirty = true;
        self.count(RuleKind::ControlFlow);
    }

    fn branch(&mut self, inst: Inst) {
        let cond = self.func.args(inst)[0];
        let mut edges = self.func.succ_edges(inst);
        let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) else { return };
        if let Some(value) = self.konst(cond) {
            return self.jump_along(inst, if value & 1 != 0 { taken } else { not_taken });
        }
        if Self::same_edge(self.func, taken, not_taken) {
            return self.jump_along(inst, taken);
        }
        if let Some(inverse) = self.unary(cond, Op::Not) {
            // branch (not c), A, B is branch c, B, A.
            let mut args = core::mem::take(&mut self.s.insts);
            let mut copy = |func: &mut Function, edge: Edge| {
                args.clear();
                args.extend_from_slice(func.edge_args(edge));
                func.new_edge(func.edge_target(edge), 0, &args)
            };
            let first = copy(self.func, not_taken);
            copy(self.func, taken);
            self.s.insts = args;
            self.replace_with_data(inst, Function::branch_data(inverse, first));
            self.s.cfg_dirty = true;
            self.s.dom_valid = false;
            self.s.params_dirty = true;
            self.count(RuleKind::ControlFlow);
        }
    }

    fn switch(&mut self, inst: Inst) {
        let selector = self.func.args(inst)[0];
        let mut edges = self.func.succ_edges(inst);
        let Some(default) = edges.next_back() else { return };
        if let Some(value) = self.konst(selector) {
            let edge = edges.find(|&edge| self.func.edge(edge).case == value).unwrap_or(default);
            return self.jump_along(inst, edge);
        }
        if edges.all(|edge| Self::same_edge(self.func, edge, default)) {
            self.jump_along(inst, default);
        }
    }

    // ---- the graph phase ----

    /// Brings the control-flow graph to a fixpoint of its rules and leaves `cfg` current.
    pub(super) fn control_flow(&mut self) {
        self.s.stats.control_flow_runs += 1;
        loop {
            self.s.cfg.compute(self.func);
            if self.remove_unreachable() || self.merge_blocks() || self.skip_forwarders() {
                self.s.dom_valid = false;
                self.s.params_dirty = true;
                continue;
            }
            break;
        }
        self.s.cfg_dirty = false;
    }

    /// Removes the blocks `cfg` (which must be current) cannot reach from the entry.
    fn remove_unreachable(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.func.num_blocks() {
            let block = Block::from_u32(index as u32);
            if !self.func.is_block_live(block) || self.s.cfg.is_reachable(block) {
                continue;
            }
            self.s.edits += 1;
            self.s.cse_clean = false;
            let mut cursor = self.func.first_inst(block);
            while let Some(inst) = cursor {
                cursor = self.func.next_inst(inst);
                self.releasing_operands(inst, |this| {
                    let uses = &mut this.s.uses;
                    this.func.for_each_use(inst, |value| uses.remove_use(value));
                });
            }
            self.func.remove_block(block);
            changed = true;
            self.count(RuleKind::ControlFlow);
        }
        changed
    }

    /// Appends a block to its only predecessor when that predecessor has no other successor.
    fn merge_blocks(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.s.cfg.rpo().len() {
            let block = self.s.cfg.rpo()[i];
            if !self.func.is_block_live(block) {
                continue; // merged into its predecessor earlier in this sweep
            }
            while let Some(jump) = self.func.terminator(block).filter(|&term| self.op(term) == Op::Jump) {
                let Some(edge) = self.func.succ_edges(jump).next() else { break };
                let next = self.func.edge_target(edge);
                if next == block || next == self.func.entry() || self.s.cfg.preds(next).len() != 1 {
                    break;
                }
                // The parameters of `next` are the arguments of the jump.
                let mut params = core::mem::take(&mut self.s.insts);
                params.clear();
                params.extend(self.func.block_params(next));
                self.s.edits += 1;
                self.s.cse_clean = false;
                for (position, &param) in params.iter().enumerate() {
                    let arg = self.func.edge_args(edge)[position];
                    self.touch_users(param);
                    self.s.uses.replace_all_uses(self.func, param, arg);
                    self.func.remove_param(param);
                }
                self.s.insts = params;
                self.releasing_operands(jump, |this| this.s.uses.remove_inst(this.func, jump));
                while let Some(inst) = self.func.first_inst(next) {
                    self.func.detach(inst);
                    self.func.append(block, inst);
                }
                self.func.remove_block(next);
                changed = true;
                self.count(RuleKind::ControlFlow);
            }
        }
        changed
    }

    /// Redirects the edges into a block that only jumps on, without arguments, to where it jumps.
    fn skip_forwarders(&mut self) -> bool {
        let mut changed = false;
        // Successors first, so that a chain of forwarding blocks collapses in one sweep.
        for i in (0..self.s.cfg.rpo().len()).rev() {
            let block = self.s.cfg.rpo()[i];
            let Some(jump) = self.func.first_inst(block).filter(|&first| self.op(first) == Op::Jump) else {
                continue;
            };
            let Some(edge) = self.func.succ_edges(jump).next() else { continue };
            let target = self.func.edge_target(edge);
            if block == self.func.entry() || target == block || !self.func.edge_args(edge).is_empty() {
                continue;
            }
            for j in 0..self.s.cfg.preds(block).len() {
                let (pred, incoming) = (self.s.cfg.preds(block)[j], self.s.cfg.pred_edges(block)[j]);
                self.func.set_edge_target(incoming, target);
                self.s.edits += 1;
                self.s.cse_clean = false;
                if let Some(terminator) = self.func.terminator(pred) {
                    self.touch(terminator);
                }
                changed = true;
                self.count(RuleKind::ControlFlow);
            }
        }
        changed
    }
}
