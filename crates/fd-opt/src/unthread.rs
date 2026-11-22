//! Un-threading: undoing the compiler's jump threading before structuring.
//!
//! Jump threading turns `if (a) x = 1; else x = f(); if (x) T; else F;` into a jump from the
//! first arm straight to `T`: the second test is skipped on a path where its outcome was known.
//! The result has two joins that cross, which C can only print with a `goto`. This pass sends
//! such an edge back to the test, whose outcome on that edge is still known, so that the
//! diamond-then-test shape comes back. `docs/OPT.md` section 5 states the conditions and why the
//! rewrite preserves the semantics of the function.

use fd_core::BitSet;
use fd_ir::{Block, Cfg, DomTree, Edge, Function, Inst, InstData, Op, Ty, Value, eval_small};
use fd_structure::{Metrics, Regions, StructureScratch, structure};

use crate::undo::UndoLog;

/// Largest test block considered: instructions besides its parameters and its branch.
const MAX_TEST_INSTS: usize = 24;
/// How far up the dominator tree the facts at an edge are collected.
const MAX_FACT_DEPTH: usize = 32;
/// Most values tried for the parameter that decides a test.
const MAX_TRIES: usize = 16;
/// Most rounds of merges and redirects.
const MAX_ROUNDS: u32 = 4;

/// Reusable state of [`unthread`]: one per worker thread.
#[derive(Default)]
pub struct UnthreadScratch {
    cfg: Cfg,
    dom: DomTree,
    tests: BitSet<Block>,
    escaped: BitSet<Block>,
    /// Values known on the edge being looked at: (value, its value).
    facts: Vec<(Inst, u64)>,
    /// Values of the test's instructions during one evaluation, in block order.
    local: Vec<(Inst, Option<u64>)>,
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
    log: UndoLog,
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
    let stats = rewrite(func, scratch);
    scratch.log.commit(func);
    stats
}

/// [`unthread`] where it makes the structured function better: structures `func` before and
/// after the pass (into `regions`, with `cfg` and `dom`) and keeps the version with fewer jumps C
/// prints as `goto` (then fewer labels). Afterwards `cfg`, `dom` and `regions` describe `func`.
pub fn unthread_structured(
    func: &mut Function,
    scratch: &mut UnthreadScratch,
    cfg: &mut Cfg,
    dom: &mut DomTree,
    regions: &mut Regions,
    structure_scratch: &mut StructureScratch,
) -> UnthreadStats {
    let mut compute = |func: &Function, regions: &mut Regions| {
        cfg.compute(func);
        dom.compute(func, cfg);
        structure(func, cfg, dom, regions, structure_scratch);
        Metrics::of(func, regions)
    };
    let before = compute(func, regions);
    if before.c_gotos() == 0 {
        return UnthreadStats::default();
    }
    let mut stats = rewrite(func, scratch);
    if scratch.log.is_empty() {
        return stats;
    }
    let after = compute(func, regions);
    let better = (after.c_gotos(), after.labels) < (before.c_gotos(), before.labels);
    if better {
        scratch.log.commit(func);
        return stats;
    }
    // Back to the function before; structured again, so that the scratch's loop forest is
    // the function's too.
    scratch.log.undo(func);
    compute(func, regions);
    stats.reverted = true;
    stats
}

/// The rounds of the pass, logged in `scratch.log` (not yet committed).
fn rewrite(func: &mut Function, scratch: &mut UnthreadScratch) -> UnthreadStats {
    scratch.log.clear();
    let mut stats = UnthreadStats::default();
    // A merge can expose a redirect and the other way round: rounds until nothing changes.
    for _ in 0..MAX_ROUNDS {
        let merged = if std::env::var("FD_MERGE").as_deref() != Ok("0") {
            crate::merge::merge_tests(func, &mut scratch.merge, &mut scratch.log)
        } else {
            0
        };
        let redirected = redirect_round(func, scratch, &mut stats);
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
    fd_structure_condition_blocks(func, &mut s.tests, &mut s.escaped);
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
    if std::env::var("FD_UNTHREAD").as_deref() != Ok("all") {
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
    for &(value, _) in &s.facts {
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
    collect_facts(func, s, source, edge);
    let cond = func.args(branch)[0];
    match evaluate(func, s, test, cond) {
        Some(value) => return value & 1 == want,
        None => {}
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
            if evaluate(func, s, test, cond).is_some_and(|value| value & 1 == want) {
                return true;
            }
        }
        s.args[index] = Arg::Free;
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

/// The values known at the end of `source` when it takes `edge`: the outcome of its own branch,
/// and of every branch whose edge dominates it.
fn collect_facts(func: &Function, s: &mut UnthreadScratch, source: Block, edge: Edge) {
    s.facts.clear();
    if let Some(term) = func.terminator(source)
        && func.op(term) == Op::Branch
    {
        let mut edges = func.succ_edges(term);
        let first = edges.next();
        s.facts.push((func.args(term)[0], u64::from(first == Some(edge))));
    }
    let mut block = source;
    for _ in 0..MAX_FACT_DEPTH {
        let Some(idom) = s.dom.idom(block) else { break };
        if s.cfg.preds(block).len() == 1
            && let Some(term) = func.terminator(idom)
            && func.op(term) == Op::Branch
        {
            let mut edges = func.succ_edges(term);
            if let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) {
                let (a, b) = (func.edge_target(taken) == block, func.edge_target(not_taken) == block);
                if a != b {
                    s.facts.push((func.args(term)[0], u64::from(a)));
                }
            }
        }
        block = idom;
    }
}

/// The value of `value` in `test` under the chosen arguments and the facts, if it is decided.
fn evaluate(func: &Function, s: &mut UnthreadScratch, test: Block, value: Inst) -> Option<u64> {
    s.local.clear();
    let mut result = None;
    for inst in func.block_insts(test) {
        let op = func.op(inst);
        if op == Op::Param || op.is_terminator() {
            continue;
        }
        let known = evaluate_inst(func, s, inst);
        s.local.push((inst, known));
        if inst == value {
            result = known;
        }
    }
    if func.inst_block(value) != Some(test) || func.op(value) == Op::Param {
        result = operand(func, s, value);
    }
    result
}

fn evaluate_inst(func: &Function, s: &UnthreadScratch, inst: Inst) -> Option<u64> {
    let data = *func.inst(inst);
    if let Some(value) = fact(s, func, &data) {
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
        *slot = operand(func, s, arg)?;
    }
    let ty = |i: usize| args.get(i).map_or(Ty::I1, |&arg| func.ty(arg));
    eval_small(data.op, data.sub, data.ty, data.aux(), values[0], values[1], values[2], ty(0), ty(1)).ok()
}

/// A fact about an instruction equal to `data` (the same test computed again).
fn fact(s: &UnthreadScratch, func: &Function, data: &InstData) -> Option<u64> {
    if data.op == Op::Param || data.op == Op::Load {
        return None;
    }
    s.facts.iter().find(|&&(value, _)| func.inst(value) == data).map(|&(_, known)| known)
}

fn operand(func: &Function, s: &UnthreadScratch, value: Inst) -> Option<u64> {
    if let Some(&(_, known)) = s.local.iter().find(|&&(inst, _)| inst == value) {
        return known;
    }
    if let Some(index) = s.params.iter().position(|&param| param == value) {
        return match s.args[index] {
            Arg::Free => None,
            Arg::Const(value) => Some(value),
            Arg::Value(value) => known_value(func, s, value),
        };
    }
    known_value(func, s, value)
}

/// A value defined outside the test: a constant or a fact.
fn known_value(func: &Function, s: &UnthreadScratch, value: Inst) -> Option<u64> {
    if func.ty(value).bits() > 64 {
        return None;
    }
    if let Some(constant) = func.const_u64(value) {
        return Some(constant);
    }
    if let Some(&(_, known)) = s.facts.iter().find(|&&(fact, _)| fact == value) {
        return Some(known);
    }
    None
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
