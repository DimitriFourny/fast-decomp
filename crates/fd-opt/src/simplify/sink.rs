//! Conditions over flags that arrive through block parameters.
//!
//! A conditional jump whose flags were set in another block reads them through parameters when
//! that block has several predecessors: `b(zf, sf, of): branch zf | (sf ^ of)`. No rule can turn
//! that into a comparison, because the operands of the compare are different values on each
//! incoming edge. The rewrite here computes the condition in every predecessor instead, from the
//! flags that predecessor passes, and passes the result as one parameter; in the predecessor the
//! formula meets its `sub`/`icmp` and becomes a comparison by the ordinary rules.
//!
//! It applies to a 1-bit expression made of `and or xor not`, 1-bit `eq`/`ne`/`select` and
//! constants whose leaves are at least two parameters of its block, when the parameters and the
//! inner nodes have no use outside the expression: the block then loses at least one parameter,
//! which is what makes the rewrite terminate (it can repeat in the predecessors, each time with
//! fewer parameters in total). The operations are pure and cannot trap, so computing them on
//! every path through a predecessor changes nothing observable.

use fd_ir::{Block, Inst, InstData, IntCC, Op, Ty};

use super::{RuleKind, Simplifier};

/// Nodes an expression may have.
const BUDGET: u32 = 12;

impl Simplifier<'_> {
    fn is_bit_logic(&self, inst: Inst) -> bool {
        let data = self.func.inst(inst);
        if data.ty != Ty::I1 || !data.lane().is_scalar() {
            return false;
        }
        match data.op {
            Op::And | Op::Or | Op::Xor | Op::Not | Op::Select => true,
            Op::ICmp => {
                matches!(data.int_cc(), IntCC::Eq | IntCC::Ne)
                    && self.func.ty(self.func.args(inst)[0]) == Ty::I1
            }
            _ => false,
        }
    }

    /// Runs the rewrite wherever it applies. `cfg` must be current.
    pub(super) fn sink_conditions(&mut self) {
        let before = self.s.edits;
        self.sink_in_every_block();
        self.narrow_vector_params();
        // After a change the predecessors may offer more: look again next time round.
        self.s.sink_at = if self.s.edits == before { before } else { 0 };
    }

    fn sink_in_every_block(&mut self) {
        for i in 0..self.s.cfg.rpo().len() {
            let block = self.s.cfg.rpo()[i];
            let bit_params =
                self.func.block_params(block).filter(|&param| self.func.ty(param) == Ty::I1).count();
            let edges = self.s.cfg.pred_edges(block);
            let params = self.func.num_params(block);
            if bit_params < 2 || edges.iter().any(|&edge| self.func.edge_args(edge).len() != params) {
                continue;
            }
            let mut cursor = self.func.block_insts(block).nth(params);
            while let Some(inst) = cursor {
                cursor = self.func.next_inst(inst);
                if self.is_bit_logic(inst) && self.sinkable(inst, block) {
                    self.sink(inst, block);
                }
            }
        }
    }

    /// Collects the leaves of the expression at `root` into `leaves` (parameters of `block`, with
    /// repetitions). `false` when something else is found or the expression is too large.
    fn expression_leaves(
        &self,
        value: Inst,
        root: Inst,
        block: Block,
        leaves: &mut Vec<Inst>,
        budget: &mut u32,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        match self.op(value) {
            Op::Const => true,
            Op::Param => {
                leaves.push(value);
                self.func.inst_block(value) == Some(block) && self.func.ty(value) == Ty::I1
            }
            _ => {
                // An inner node used elsewhere would keep the parameters alive.
                let inner_ok = value == root || self.single_use(value);
                inner_ok
                    && self.is_bit_logic(value)
                    && self
                        .func
                        .args(value)
                        .iter()
                        .all(|&arg| self.expression_leaves(arg, root, block, leaves, budget))
            }
        }
    }

    fn sinkable(&mut self, root: Inst, block: Block) -> bool {
        let mut leaves = core::mem::take(&mut self.s.more_insts);
        leaves.clear();
        let mut budget = BUDGET;
        let mut ok = self.expression_leaves(root, root, block, &mut leaves, &mut budget);
        if ok {
            // At least two parameters, each with every use inside the expression.
            leaves.sort_unstable();
            let mut distinct = 0;
            let mut start = 0;
            while start < leaves.len() {
                let end = start + leaves[start..].iter().take_while(|&&leaf| leaf == leaves[start]).count();
                ok &= self.s.uses.count(leaves[start]) as usize == end - start;
                distinct += 1;
                start = end;
            }
            ok &= distinct >= 2;
        }
        // A self-loop would need the expression recomputed from its own parameters.
        ok &= self.s.cfg.preds(block).iter().all(|&pred| pred != block);
        self.s.more_insts = leaves;
        ok
    }

    /// The copy of the expression at `value` for the incoming edge `edge` of `block`, built
    /// before the terminator `at` of the edge's source.
    fn copy_for_edge(&mut self, value: Inst, block: Block, edge: fd_ir::Edge, at: Inst, root: Inst) -> Inst {
        let data = *self.func.inst(value);
        match data.op {
            Op::Param => {
                let position = self.func.block_params(block).position(|param| param == value).unwrap_or(0);
                self.func.edge_args(edge)[position]
            }
            Op::Const => self.make_const(at, Ty::I1, data.imm()),
            _ => {
                let mut args = [Inst::NONE; 3];
                let count = self.func.args(value).len();
                for (i, slot) in args.iter_mut().enumerate().take(count) {
                    let arg = self.func.args(value)[i];
                    *slot = self.copy_for_edge(arg, block, edge, at, root);
                }
                let copy = match count {
                    1 => InstData::unary(data.op, data.sub, data.ty, args[0], 0),
                    2 => InstData::binary(data.op, data.sub, data.ty, args[0], args[1], 0),
                    _ => InstData::ternary(data.op, data.sub, data.ty, args[0], args[1], args[2]),
                };
                let inst = self.make(at, copy);
                self.func.set_inst_va(inst, self.func.inst_va(root));
                inst
            }
        }
    }

    fn sink(&mut self, root: Inst, block: Block) {
        self.s.edits += 1;
        self.s.cse_clean = false;
        let param = self.func.add_param(block, Ty::I1);
        for i in 0..self.s.cfg.preds(block).len() {
            let (pred, edge) = (self.s.cfg.preds(block)[i], self.s.cfg.pred_edges(block)[i]);
            let Some(terminator) = self.func.terminator(pred) else { continue };
            let arg = self.copy_for_edge(root, block, edge, terminator, root);
            self.func.edge_push_arg(edge, arg);
            self.s.uses.add_use(arg, terminator);
            self.touch(terminator);
        }
        self.replace_with_value(root, param);
        self.s.params_dirty = true;
        self.count(RuleKind::Compare);
    }
}
