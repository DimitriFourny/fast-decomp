//! Un-threading: undoing the compiler's jump threading before structuring.
//!
//! Jump threading turns `if (a) x = 1; else x = f(); if (x) T; else F;` into a jump from the
//! first arm straight to `T`: the second test is skipped on a path where its outcome was known.
//! The result has two joins that cross, which C can only print with a `goto`. This pass sends
//! such an edge back to the test, whose outcome on that edge is still known, so that the
//! diamond-then-test shape comes back. `docs/OPT.md` section 5 states the conditions and why the
//! rewrite preserves the semantics of the function.

use fd_core::BitSet;
use fd_ir::{Block, Cfg, DomTree, Edge, Function, Inst, InstData, Op, Ty, Value};
use fd_structure::{Metrics, Regions, StructureScratch, Transfer, structure};

use crate::cond::CondEval;
use crate::undo::UndoLog;

/// Largest test block considered: instructions besides its parameters and its branch.
const MAX_TEST_INSTS: usize = 24;
/// Most values tried for the parameter that decides a test.
const MAX_TRIES: usize = 16;
/// Most rounds of merges and redirects.
const MAX_ROUNDS: u32 = 16;

/// Reusable state of [`unthread`]: one per worker thread.
#[derive(Default)]
pub struct UnthreadScratch {
    cfg: Cfg,
    dom: DomTree,
    tests: BitSet<Block>,
    escapes: BitSet<Inst>,
    invariant: Vec<Inst>,
    escaped: BitSet<Block>,
    eval: CondEval,
    /// The arguments chosen for the test's parameters.
    args: Vec<Arg>,
    params: Vec<Inst>,
    tries: Vec<u64>,
    plan: Vec<Redirect>,
    /// Arguments of the planned redirects, `Redirect::args` indexes it.
    plan_args: Vec<Inst>,
    /// Blocks the facts of a planned redirect read a parameter of.
    plan_reads: Vec<Block>,
    targets: BitSet<Block>,
    merge: crate::merge::MergeScratch,
    split: crate::split::SplitScratch,
    /// The tree of a trial.
    regions: Regions,
    /// Targets of jumps C prints as `goto`.
    entered: BitSet<Block>,
    joins: Vec<Block>,
    ranges: Vec<(usize, usize)>,
    log: UndoLog,
    /// With `use_focus`: the targets of jumps C prints as `goto`, the only ones rewritten.
    focus: BitSet<Block>,
    use_focus: bool,
}

impl UnthreadScratch {
    pub fn new() -> Self {
        Self::default()
    }

}

/// What [`unthread`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct UnthreadStats {
    /// Edges sent back to a test.
    pub redirected: u32,
    /// Redirects dropped because their proof read a parameter of another redirect's test.
    pub conflicts: u32,
    /// Blocks whose duplicated test was merged with others into a new block.
    pub merged: u32,
    /// Rounds run (the last one changed nothing, unless the bound was reached).
    pub rounds: u32,
    /// Copies of join blocks made.
    pub split: u32,
    /// Time per phase (experiment): merge, cross, redirect, split, structure.
    pub nanos: [u64; 5],
    /// [`unthread_structured`] took the rewrites back: they did not make the tree better.
    pub reverted: bool,
}

/// An argument for one parameter of a test.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Arg {
    /// Not decided: the parameter does not influence the outcome or the arguments that matter.
    Free,
    /// This value, which is available at the end of the edge's source.
    Value(Inst),
    /// A constant to create.
    Const(u64),
}

#[derive(Clone, Copy, Debug)]
struct Redirect {
    edge: Edge,
    source: Block,
    test: Block,
    /// Range of `plan_args`: one argument per parameter of `test`, `Inst::NONE` for a constant
    /// still to create (its value in `consts`).
    args: (u32, u32),
    /// Range of `plan_reads`.
    reads: (u32, u32),
}

/// Merges duplicated tests and sends edges that skip a test whose outcome is known on them back
/// to the test. Returns what it did; the function stays verifier-clean and equivalent.
pub fn unthread(func: &mut Function, scratch: &mut UnthreadScratch) -> UnthreadStats {
    scratch.use_focus = false;
    let stats = rewrite(func, scratch);
    scratch.log.commit(func);
    stats
}

/// [`unthread`] where it makes the structured function better: structures `func` before and
/// after each phase of the pass and keeps a phase only when the tree gets fewer jumps that C
/// prints as `goto` (then fewer labels). Afterwards `cfg`, `dom` and `regions` describe `func`
/// (the loop forest in `structure_scratch` need not).
pub fn unthread_structured(
    func: &mut Function,
    scratch: &mut UnthreadScratch,
    cfg: &mut Cfg,
    dom: &mut DomTree,
    regions: &mut Regions,
    structure_scratch: &mut StructureScratch,
) -> UnthreadStats {
    let structure_nanos = core::cell::Cell::new(0u64);
    let mut compute = |func: &Function, regions: &mut Regions| {
        let _t = Defer(&structure_nanos, std::time::Instant::now());
        cfg.compute(func);
        dom.compute(func, cfg);
        structure(func, cfg, dom, regions, structure_scratch);
        let metrics = Metrics::of(func, regions);
        (metrics.c_gotos(), metrics.labels)
    };
    let mut best = compute(func, regions);
    let mut stats = UnthreadStats::default();
    if best.0 == 0 {
        stats.nanos[4] = structure_nanos.get();
        return stats;
    }
    // Phase A: merges and redirects, of what the jumps C prints as `goto` go to.
    scratch.focus.reset(func.num_blocks());
    for block in func.blocks() {
        if regions.has_label(block) {
            scratch.focus.insert(block);
        }
    }
    scratch.use_focus = crate::knobs::knob("FD_FOCUS") != Some("0");
    let phase = rewrite(func, scratch);
    scratch.use_focus = false;
    if !scratch.log.is_empty() {
        let after = compute(func, &mut scratch.regions);
        if after < best || crate::knobs::knob("FD_TRIAL") == Some("0") {
            scratch.log.commit(func);
            core::mem::swap(regions, &mut scratch.regions);
            best = after;
            let nanos = stats.nanos;
            stats = phase;
            stats.nanos = nanos;
            stats.nanos[0] = phase.nanos[0];
            stats.nanos[2] = phase.nanos[2];
        } else {
            scratch.log.undo(func);
            stats.reverted = true;
        }
    }
    // Phase B: copies of joins that a jump C prints as `goto` crosses.
    let t_b = std::time::Instant::now();
    let rounds: usize = crate::knobs::knob("FD_ROUNDS").and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut budget = func.num_live_insts() / 8;
    for _ in 0..rounds {
    if crate::knobs::knob("FD_SPLIT") == Some("1") {
        let before_round = best;
        find_crossed_joins(func, scratch, regions);
        let max_trials: usize = crate::knobs::knob("FD_TRIALS").and_then(|v| v.parse().ok()).unwrap_or(1);
        // All of them at once; when that is no better, each half on its own, and so on, within
        // a bounded number of structurings.
        scratch.ranges.clear();
        if crate::knobs::knob("FD_SINGLE") == Some("1") {
            for i in (0..scratch.joins.len()).rev() {
                scratch.ranges.push((i, i + 1));
            }
        } else {
            scratch.ranges.push((0, scratch.joins.len()));
        }
        let mut trials = 0;
        while trials < max_trials {
            let Some((start, end)) = scratch.ranges.pop() else { break };
            scratch.log.clear();
            let mut trial_budget = budget;
            let mut copies = 0;
            for i in start..end {
                let block = scratch.joins[i];
                copies += crate::split::split_one(func, &mut scratch.split, &mut scratch.log, block, &mut trial_budget);
            }
            if copies == 0 {
                continue;
            }
            trials += 1;
            let after = compute(func, &mut scratch.regions);
            if after < best {
                scratch.log.commit(func);
                core::mem::swap(regions, &mut scratch.regions);
                best = after;
                budget = trial_budget;
                stats.split += copies;
                crate::split::refresh(func, &mut scratch.split);
            } else {
                scratch.log.undo(func);
                if end - start > 1 {
                    let middle = (start + end) / 2;
                    scratch.ranges.push((middle, end));
                    scratch.ranges.push((start, middle));
                }
            }
        }
        if best == before_round {
            break;
        }
    }
    }
    stats.nanos[3] = t_b.elapsed().as_nanos() as u64;
    cfg.compute(func);
    dom.compute(func, cfg);
    stats.nanos[4] = structure_nanos.get();
    stats.nanos[3] -= stats.nanos[3].min(stats.nanos[4]);
    stats
}

/// The joins worth copying, into `scratch.joins`: blocks `split` may copy that a jump C prints
/// as `goto` enters, or that jump to the target of one without being that jump themselves (the
/// `goto` skips them: once each path has its own copy, the paths no longer cross).
fn find_crossed_joins(func: &Function, scratch: &mut UnthreadScratch, regions: &Regions) {
    let is_goto = |edge: Edge| match regions.transfer(edge) {
        Transfer::Goto => true,
        Transfer::Break(_) | Transfer::Continue(_) => regions.has_label(func.edge_target(edge)),
        _ => false,
    };
    crate::split::find_candidates(func, &mut scratch.split, None);
    scratch.entered.reset(func.num_blocks());
    for block in func.blocks() {
        let Some(term) = func.terminator(block) else { continue };
        for edge in func.succ_edges(term) {
            if is_goto(edge) {
                scratch.entered.insert(func.edge_target(edge));
            }
        }
    }
    scratch.joins.clear();
    for &block in crate::split::candidates(&scratch.split) {
        let Some(jump) = func.terminator(block).and_then(|t| func.succ_edges(t).next()) else { continue };
        let skipped = regions.has_label(func.edge_target(jump)) && !is_goto(jump);
        if skipped || scratch.entered.contains(block) {
            scratch.joins.push(block);
        }
    }
}

/// The rounds of the pass, logged in `scratch.log` (not yet committed).
fn rewrite(func: &mut Function, scratch: &mut UnthreadScratch) -> UnthreadStats {
    scratch.log.clear();
    let mut stats = UnthreadStats::default();
    // A merge can expose a redirect and the other way round: rounds until nothing changes.
    for _ in 0..MAX_ROUNDS {
        let t0 = std::time::Instant::now();
        let merged = if crate::knobs::knob("FD_MERGE") != Some("0") {
            crate::merge::merge_tests(func, &mut scratch.merge, &mut scratch.log, scratch.use_focus.then_some(&scratch.focus))
        } else {
            0
        };
        stats.nanos[0] += t0.elapsed().as_nanos() as u64;
        let t2 = std::time::Instant::now();
        let redirected = redirect_round(func, scratch, &mut stats);
        stats.nanos[2] += t2.elapsed().as_nanos() as u64;
        stats.merged += merged;
        stats.redirected += redirected;
        stats.rounds += 1;
        if merged == 0 && redirected == 0 {
            break;
        }
    }
    stats
}

/// One round of redirects: plans them on the current graph, then applies them all.
fn redirect_round(func: &mut Function, s: &mut UnthreadScratch, stats: &mut UnthreadStats) -> u32 {
    s.cfg.compute(func);
    s.dom.compute(func, &s.cfg);
    retestable_blocks(func, s);
    s.plan.clear();
    s.plan_args.clear();
    s.plan_reads.clear();
    let mut consts: Vec<(u32, Ty, u64)> = Vec::new();
    for index in 0..s.cfg.rpo().len() {
        let source = s.cfg.rpo()[index];
        let Some(term) = func.terminator(source) else { continue };
        for edge in func.succ_edges(term) {
            plan_edge(func, s, source, index as u32, edge, &mut consts);
        }
    }
    // A redirect whose proof read a parameter of another redirect's test is dropped: on its new
    // path that parameter may hold the other redirect's argument (see OPT.md).
    s.targets.reset(func.num_blocks());
    for redirect in &s.plan {
        s.targets.insert(redirect.test);
    }
    let mut kept = 0;
    for i in 0..s.plan.len() {
        let redirect = s.plan[i];
        let reads = &s.plan_reads[redirect.reads.0 as usize..redirect.reads.1 as usize];
        if reads.iter().any(|&block| block != redirect.test && s.targets.contains(block)) {
            stats.conflicts += 1;
            continue;
        }
        s.plan[kept] = redirect;
        kept += 1;
    }
    s.plan.truncate(kept);
    if crate::knobs::knob("FD_UNTHREAD") != Some("all") {
        // Only where every other way into the target goes through the same test: the target
        // becomes single-entry, an arm of the test.
        let plan = s.plan.clone();
        s.plan.retain(|r| {
            let target = func.edge_target(r.edge);
            s.cfg.preds(target).iter().zip(s.cfg.pred_edges(target)).all(|(&pred, &edge)| {
                pred == r.test || plan.iter().any(|o| o.edge == edge && o.test == r.test)
            })
        });
    }
    for i in 0..s.plan.len() {
        let redirect = s.plan[i];
        apply(func, &s.plan_args, &mut s.log, redirect, &consts);
    }
    s.plan.len() as u32
}

/// The tests an edge may be sent back to, into `s.tests` (`cfg` current).
fn retestable_blocks(func: &Function, s: &mut UnthreadScratch) {
    crate::merge::compute_escapes(func, &mut s.escapes);
    let entry_once = crate::cond::entry_runs_once(func, &s.cfg);
    s.tests.reset(func.num_blocks());
    for block in func.blocks() {
        if crate::cond::retestable(func, block, &s.escapes, entry_once, &mut s.invariant) {
            s.tests.insert(block);
        }
    }
}

fn fd_structure_condition_blocks(func: &Function, set: &mut BitSet<Block>, escaped: &mut BitSet<Block>) {
    fd_structure::condition_blocks_with(func, set, escaped);
}

/// Looks for a test `edge` (from `source`) can be sent to, and records the redirect.
fn plan_edge(
    func: &Function,
    s: &mut UnthreadScratch,
    source: Block,
    source_rpo: u32,
    edge: Edge,
    consts: &mut Vec<(u32, Ty, u64)>,
) {
    let target = func.edge_target(edge);
    if s.use_focus && !s.focus.contains(target) {
        return;
    }
    let mut best: Option<(u32, Block)> = None;
    for i in 0..s.cfg.preds(target).len() {
        let test = s.cfg.preds(target)[i];
        if test == source || !s.tests.contains(test) || best.is_some_and(|(_, b)| b == test) {
            continue;
        }
        let Some(test_rpo) = s.cfg.rpo_index(test) else { continue };
        if test_rpo <= source_rpo || best.is_some_and(|(rpo, _)| rpo <= test_rpo) {
            continue;
        }
        // The new edge must keep every dominance relation: the test's dominators must dominate
        // the source, and the test must not dominate it (its parameters would be live there).
        let Some(idom) = s.dom.idom(test) else { continue };
        if !s.dom.dominates(idom, source, &s.cfg) || s.dom.dominates(test, source, &s.cfg) {
            continue;
        }
        if body_len(func, test) > MAX_TEST_INSTS {
            continue;
        }
        if is_tail(func, s, target) {
            break;
        }
        if decide(func, s, source, edge, test) {
            best = Some((test_rpo, test));
        }
    }
    let Some((_, test)) = best else { return };
    // Decide again for the chosen test (the scratch holds the last one tried) and record it.
    let decided = decide(func, s, source, edge, test);
    debug_assert!(decided);
    let reads_start = s.plan_reads.len() as u32;
    for &(value, _) in s.eval.facts() {
        if func.op(value) == Op::Param
            && let Some(block) = func.inst_block(value)
        {
            s.plan_reads.push(block);
        }
    }
    let args_start = s.plan_args.len() as u32;
    for (position, &arg) in s.args.iter().enumerate() {
        let param = s.params[position];
        let value = match arg {
            Arg::Value(value) => value,
            Arg::Const(value) => {
                consts.push((s.plan_args.len() as u32, func.ty(param), value));
                Inst::NONE
            }
            Arg::Free => match available_arg(func, s, test, position, source) {
                Some(value) => value,
                None => {
                    consts.push((s.plan_args.len() as u32, func.ty(param), 0));
                    Inst::NONE
                }
            },
        };
        s.plan_args.push(value);
    }
    s.plan.push(Redirect {
        edge,
        source,
        test,
        args: (args_start, s.plan_args.len() as u32),
        reads: (reads_start, s.plan_reads.len() as u32),
    });
}

fn body_len(func: &Function, block: Block) -> usize {
    func.block_insts(block).count().saturating_sub(func.num_params(block) + 1)
}

/// For a parameter whose value does not matter: an argument another edge into `test` passes at
/// `position` that is available at the end of `source` (its block dominates it), so that the copy most likely coalesces with what is there anyway.
fn available_arg(func: &Function, s: &UnthreadScratch, test: Block, position: usize, source: Block) -> Option<Inst> {
    s.cfg.pred_edges(test).iter().find_map(|&edge| {
        let value = *func.edge_args(edge).get(position)?;
        let block = func.inst_block(value)?;
        (block != test && s.dom.dominates(block, source, &s.cfg)).then_some(value)
    })
}

/// Whether `edge` (from `source`, to a successor of `test`) can be sent to `test`: arguments for
/// the test's parameters exist under which the test takes the edge to that successor with the
/// same block arguments. Leaves them in `s.args` (and the facts used in `s.facts`).
fn decide(func: &Function, s: &mut UnthreadScratch, source: Block, edge: Edge, test: Block) -> bool {
    let target = func.edge_target(edge);
    let Some(branch) = func.terminator(test) else { return false };
    let mut edges = func.succ_edges(branch);
    let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) else { return false };
    let (want, through) = match (func.edge_target(taken) == target, func.edge_target(not_taken) == target) {
        (true, false) => (1, taken),
        (false, true) => (0, not_taken),
        _ => return false,
    };
    s.params.clear();
    s.params.extend(func.block_params(test));
    s.args.clear();
    s.args.resize(s.params.len(), Arg::Free);
    // The arguments the test would pass on must be those of the edge.
    let (passed, wanted) = (func.edge_args(through), func.edge_args(edge));
    if passed.len() != wanted.len() {
        return false;
    }
    for (&passed, &wanted) in passed.iter().zip(wanted) {
        match s.params.iter().position(|&param| param == passed) {
            Some(index) => match s.args[index] {
                Arg::Free => s.args[index] = Arg::Value(wanted),
                Arg::Value(value) if value == wanted => {}
                _ => return false,
            },
            None if passed == wanted => {}
            None => return false,
        }
    }
    s.eval.clear();
    s.eval.collect_facts(func, &s.cfg, &s.dom, source, Some(edge));
    for index in 0..s.params.len() {
        if let Arg::Value(value) = s.args[index]
            && let Some(known) = known_value(func, &s.eval, value)
        {
            s.eval.set_param(s.params[index], known);
        }
    }
    let cond = func.args(branch)[0];
    if let Some(value) = s.eval.evaluate(func, test, cond) {
        return value & 1 == want;
    }
    // One undecided parameter may decide the test: try the values its instructions suggest.
    for index in 0..s.params.len() {
        if s.args[index] != Arg::Free {
            continue;
        }
        let ty = func.ty(s.params[index]);
        if ty.bits() > 64 {
            continue;
        }
        candidate_values(func, s, test, ty);
        for t in 0..s.tries.len() {
            s.args[index] = Arg::Const(s.tries[t]);
            s.eval.set_param(s.params[index], s.tries[t]);
            if s.eval.evaluate(func, test, cond).is_some_and(|value| value & 1 == want) {
                return true;
            }
        }
        s.args[index] = Arg::Free;
        s.eval.unset_param(s.params[index]);
    }
    false
}

/// Values worth trying for a parameter of type `ty`: 0, 1, all ones, and the constants the
/// test's instructions use, with their neighbours.
fn candidate_values(func: &Function, s: &mut UnthreadScratch, test: Block, ty: Ty) {
    let mask = if ty.bits() >= 64 { u64::MAX } else { (1u64 << ty.bits()) - 1 };
    s.tries.clear();
    let push = |tries: &mut Vec<u64>, value: u64| {
        let value = value & mask;
        if tries.len() < MAX_TRIES && !tries.contains(&value) {
            tries.push(value);
        }
    };
    push(&mut s.tries, 0);
    push(&mut s.tries, 1);
    push(&mut s.tries, u64::MAX);
    for inst in func.block_insts(test) {
        for &arg in func.args(inst) {
            if let Some(value) = func.const_u64(arg) {
                push(&mut s.tries, value);
                push(&mut s.tries, value.wrapping_add(1));
                push(&mut s.tries, value.wrapping_sub(1));
            }
        }
    }
}

fn apply(func: &mut Function, plan_args: &[Inst], log: &mut UndoLog, redirect: Redirect, consts: &[(u32, Ty, u64)]) {
    let Some(term) = func.terminator(redirect.source) else { return };
    let va = func.inst_va(term);
    log.edge(func, redirect.edge);
    while !func.edge_args(redirect.edge).is_empty() {
        func.edge_remove_arg(redirect.edge, func.edge_args(redirect.edge).len() - 1);
    }
    for slot in redirect.args.0..redirect.args.1 {
        let mut arg = plan_args[slot as usize];
        if arg.is_none() {
            let Some(&(_, ty, value)) = consts.iter().find(|&&(at, _, _)| at == slot) else { continue };
            let data = if ty.bits() <= 64 { InstData::konst(ty, value) } else { func.const_data(&Value::zero(ty)) };
            let inst = func.create_inst(data, va);
            func.insert_before(inst, term);
            log.created(inst);
            arg = inst;
        }
        func.edge_push_arg(redirect.edge, arg);
    }
    func.set_edge_target(redirect.edge, redirect.test);
}

/// Whether everything reachable from `block` ends the function within 8 blocks, without a
/// cycle: a jump there is a copy of the tail, or a return, already.
fn is_tail(func: &Function, s: &UnthreadScratch, block: Block) -> bool {
    let mut seen = [Block::NONE; 8];
    let mut len = 1;
    seen[0] = block;
    let mut at = 0;
    while at < len {
        let here = seen[at];
        at += 1;
        let Some(rpo) = s.cfg.rpo_index(here) else { return false };
        for next in func.block_succs(here).map(|e| func.edge_target(e)) {
            if s.cfg.rpo_index(next).is_none_or(|n| n <= rpo) {
                return false;
            }
            if !seen[..len].contains(&next) {
                if len == seen.len() {
                    return false;
                }
                seen[len] = next;
                len += 1;
            }
        }
    }
    true
}

/// Debugging aid (temporary): why `edge` is not redirected. 0 ok, 1 no branching pred, 2 no
/// condition block, 3 order/dominance, 4 tail, 5 too big, 6 undecided.
#[allow(clippy::all)]
pub fn explain(func: &Function, s: &mut UnthreadScratch, edge: Edge, source: Block) -> u32 {
    s.cfg.compute(func);
    s.dom.compute(func, &s.cfg);
    fd_structure_condition_blocks(func, &mut s.tests, &mut s.escaped);
    let target = func.edge_target(edge);
    let mut best = 1;
    let Some(source_rpo) = s.cfg.rpo_index(source) else { return 1 };
    for i in 0..s.cfg.preds(target).len() {
        let test = s.cfg.preds(target)[i];
        if test == source {
            continue;
        }
        let branch = func.terminator(test).is_some_and(|t| func.op(t) == Op::Branch);
        if !branch {
            continue;
        }
        best = best.max(2);
        if !s.tests.contains(test) {
            continue;
        }
        best = best.max(3);
        let Some(test_rpo) = s.cfg.rpo_index(test) else { continue };
        let Some(idom) = s.dom.idom(test) else { continue };
        if test_rpo <= source_rpo || !s.dom.dominates(idom, source, &s.cfg) || s.dom.dominates(test, source, &s.cfg) {
            continue;
        }
        if is_tail(func, s, target) {
            return 4;
        }
        best = best.max(5);
        if body_len(func, test) > MAX_TEST_INSTS {
            continue;
        }
        best = best.max(6);
        if decide(func, s, source, edge, test) {
            return 0;
        }
    }
    best
}

/// A value from outside the test whose value is known: a constant or a fact.
fn known_value(func: &Function, eval: &CondEval, value: Inst) -> Option<u64> {
    if func.ty(value).bits() > 64 {
        return None;
    }
    func.const_u64(value).or_else(|| eval.facts().iter().find(|&&(fact, _)| fact == value).map(|&(_, known)| known))
}

struct Defer<'a>(&'a core::cell::Cell<u64>, std::time::Instant);

impl Drop for Defer<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + self.1.elapsed().as_nanos() as u64);
    }
}
