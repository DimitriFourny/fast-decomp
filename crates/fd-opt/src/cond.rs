//! Deciding a test from what is known on a path: the outcomes of the branches that lead there,
//! constants, and chosen values for the test's parameters.

use fd_ir::{Block, Cfg, DomTree, Edge, Function, Inst, InstData, Op, Ty, eval_small};

/// How far up the dominator tree facts are collected.
const MAX_FACT_DEPTH: usize = 32;

/// Reusable state of one evaluation.
#[derive(Default)]
pub(crate) struct CondEval {
    /// Values known on the path: (value, its value).
    facts: Vec<(Inst, u64)>,
    /// Values given to parameters of the test.
    params: Vec<(Inst, u64)>,
    /// Values of the test's instructions during one evaluation, in block order.
    local: Vec<(Inst, Option<u64>)>,
}

impl CondEval {
    pub(crate) fn clear(&mut self) {
        self.facts.clear();
        self.params.clear();
    }

    pub(crate) fn facts(&self) -> &[(Inst, u64)] {
        &self.facts
    }

    pub(crate) fn set_param(&mut self, param: Inst, value: u64) {
        match self.params.iter_mut().find(|(p, _)| *p == param) {
            Some(entry) => entry.1 = value,
            None => self.params.push((param, value)),
        }
    }

    pub(crate) fn unset_param(&mut self, param: Inst) {
        self.params.retain(|&(p, _)| p != param);
    }

    /// The facts at the end of `block`: the outcome of every branch whose edge leads to a block
    /// that dominates `block` and is entered from that branch alone (back edges into it aside),
    /// and, when `edge` (an edge of `block`'s own branch) is given, the outcome that takes it.
    ///
    /// A branch value is defined in a block that dominates the branch, so it has not changed
    /// between the last execution of that branch and the end of `block`: every path to
    /// `block` passes the edge after the branch's last execution.
    pub(crate) fn collect_facts(
        &mut self,
        func: &Function,
        cfg: &Cfg,
        dom: &DomTree,
        block: Block,
        edge: Option<Edge>,
    ) {
        if let Some(edge) = edge
            && let Some(term) = func.terminator(block)
            && func.op(term) == Op::Branch
        {
            let first = func.succ_edges(term).next();
            self.facts.push((func.args(term)[0], u64::from(first == Some(edge))));
        }
        let mut here = block;
        for _ in 0..MAX_FACT_DEPTH {
            let Some(idom) = dom.idom(here) else { break };
            let entered_once =
                cfg.preds(here).iter().filter(|&&pred| !dom.dominates(here, pred, cfg)).count() == 1;
            if entered_once
                && let Some(term) = func.terminator(idom)
                && func.op(term) == Op::Branch
            {
                let mut edges = func.succ_edges(term);
                if let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) {
                    let (a, b) = (func.edge_target(taken) == here, func.edge_target(not_taken) == here);
                    if a != b {
                        self.facts.push((func.args(term)[0], u64::from(a)));
                    }
                }
            }
            here = idom;
        }
    }

    /// The value of `value` (an instruction or parameter of `test`, or a value from outside it)
    /// under the parameters given and the facts, if it is decided. A load is never decided.
    pub(crate) fn evaluate(&mut self, func: &Function, test: Block, value: Inst) -> Option<u64> {
        self.local.clear();
        let mut result = None;
        for inst in func.block_insts(test) {
            let op = func.op(inst);
            if op == Op::Param || op.is_terminator() {
                continue;
            }
            let known = self.evaluate_inst(func, inst);
            self.local.push((inst, known));
            if inst == value {
                result = known;
            }
        }
        if func.inst_block(value) != Some(test) || func.op(value) == Op::Param {
            result = self.operand(func, value);
        }
        result
    }

    fn evaluate_inst(&self, func: &Function, inst: Inst) -> Option<u64> {
        let data = *func.inst(inst);
        // A fact about an equal instruction that reads a value of the test itself is about an
        // earlier run of the test, with other parameters: this run computes it anew. (Where
        // the test does not dominate the place of the facts no such fact exists; on the graph
        // with a round's redirects applied it may, `unthread::prove_round`.)
        let reads_test = func.args(inst).iter().any(|&arg| func.inst_block(arg) == func.inst_block(inst));
        if !reads_test && let Some(value) = self.fact(func, &data) {
            return Some(value);
        }
        if data.op == Op::Load || !data.op.is_pure() || !data.lane().is_scalar() || data.ty.bits() > 64 {
            return None;
        }
        if matches!(data.op, Op::Const | Op::ConstWide) {
            return func.const_u64(inst);
        }
        let args = func.args(inst);
        if args.is_empty() || args.len() > 3 || args.iter().any(|&arg| func.ty(arg).bits() > 64) {
            return None;
        }
        let mut values = [0u64; 3];
        for (slot, &arg) in values.iter_mut().zip(args) {
            *slot = self.operand(func, arg)?;
        }
        let ty = |i: usize| args.get(i).map_or(Ty::I1, |&arg| func.ty(arg));
        eval_small(data.op, data.sub, data.ty, data.aux(), values[0], values[1], values[2], ty(0), ty(1)).ok()
    }

    /// A fact about an instruction equal to `data`: the same computation, done again.
    fn fact(&self, func: &Function, data: &InstData) -> Option<u64> {
        if matches!(data.op, Op::Param | Op::Load) || !data.op.is_pure() {
            return None;
        }
        self.facts.iter().find(|&&(value, _)| func.inst(value) == data).map(|&(_, known)| known)
    }

    fn operand(&self, func: &Function, value: Inst) -> Option<u64> {
        if let Some(&(_, known)) = self.local.iter().find(|&&(inst, _)| inst == value) {
            return known;
        }
        if let Some(&(_, known)) = self.params.iter().find(|&&(param, _)| param == value) {
            return Some(known);
        }
        if func.ty(value).bits() > 64 {
            return None;
        }
        if let Some(constant) = func.const_u64(value) {
            return Some(constant);
        }
        self.facts.iter().find(|&&(fact, _)| fact == value).map(|&(_, known)| known)
    }
}

/// Whether `test` (a block ending in a branch) may run again on a path that skipped it: every
/// instruction before its branch is pure and cannot trap (or is a load), and every value it
/// defines that is used outside it (`escapes`) is the same whenever it is computed: it reads
/// only constants, values of the entry block (which runs once when nothing jumps back to it)
/// and other such values of the block. So running the block again changes nothing anyone
/// reads, and its loads are dead or feed only the branch.
pub(crate) fn retestable(
    func: &Function,
    test: Block,
    escapes: &fd_core::BitSet<Inst>,
    entry_runs_once: bool,
    invariant_local: &mut Vec<Inst>,
) -> bool {
    let Some(term) = func.terminator(test) else { return false };
    if func.op(term) != Op::Branch {
        return false;
    }
    invariant_local.clear();
    let invariant = |value: Inst, invariant_local: &[Inst]| {
        func.const_u64(value).is_some()
            || invariant_local.contains(&value)
            || (entry_runs_once && func.inst_block(value) == Some(func.entry()) && func.op(value) != Op::Load)
    };
    for inst in func.block_insts(test) {
        let op = func.op(inst);
        if op == Op::Param || inst == term {
            continue;
        }
        if op != Op::Load && !func.is_removable_when_unused(inst) {
            return false;
        }
        let stable = op != Op::Load && func.args(inst).iter().all(|&arg| invariant(arg, invariant_local));
        if stable {
            invariant_local.push(inst);
        } else if escapes.contains(inst) {
            return false;
        }
    }
    // A value passed on as a block argument escapes as well.
    func.succ_edges(term).all(|edge| {
        func.edge_args(edge).iter().all(|&arg| {
            func.inst_block(arg) != Some(test) || func.op(arg) == Op::Param || invariant_local.contains(&arg)
        })
    })
}

/// Whether no edge enters the entry block: its values are computed once per call.
pub(crate) fn entry_runs_once(func: &Function, cfg: &Cfg) -> bool {
    cfg.preds(func.entry()).is_empty()
}
