//! Un-threading: undoing what compilers do to control flow before it is structured.
//!
//! Jump threading turns `if (a) x = 1; else x = f(); if (x) T; else F;` into a jump from the
//! first arm straight to `T`: the second test is skipped on a path where its outcome was known.
//! Tail duplication copies a test into the paths that lead to it. Both leave joins that cross,
//! which C prints with `goto`. Three rewrites take them back:
//!
//! - *merging duplicated tests* ([`crate::merge`]): blocks that end with the same computation and
//!   branch the same way get one common end;
//! - *redirects*: an edge that skips a test whose outcome is known on it goes back to the test,
//!   which re-creates the diamond-then-test shape;
//! - *node splitting* ([`crate::split`], only in [`unthread_structured`]): a small join that a
//!   `goto` jumps past is copied once per way in.
//!
//! `docs/internals/OPT.md` section 5 states the conditions and why each rewrite preserves the semantics
//! of the function.

use fd_core::BitSet;
use fd_ir::{Block, Cfg, DomTree, Edge, Function, Inst, InstData, Op, Ty, Value};
use fd_structure::{Metrics, Regions, StructureScratch, Transfer, structure};

use crate::cond::CondEval;
use crate::undo::UndoLog;

/// Largest test block considered: instructions besides its parameters and its branch.
const MAX_TEST_INSTS: usize = 24;
/// Most blocks searched for a cycle a redirect would close.
const MAX_SEARCH: usize = 512;
/// Most values tried for the parameter that decides a test.
const MAX_TRIES: usize = 16;
/// Most rounds of merges and redirects in [`unthread`] (a fixpoint in practice).
const MAX_ROUNDS: u32 = 8;
/// Rounds of merges and redirects in [`unthread_structured`]: the second finds little
/// (measured: one goto less on `sqlite-gcc-O2`) for a third more of the pass's own time.
const STRUCTURED_ROUNDS: u32 = 1;
/// Rounds of node splitting in [`unthread_structured`] (one structuring each).
const SPLIT_ROUNDS: usize = 2;
/// The instructions node splitting may add to a function, as a fraction of its own.
const SPLIT_BUDGET_DIVISOR: usize = 4;

/// Reusable state of [`unthread`]: one per worker thread.
#[derive(Default)]
pub struct UnthreadScratch {
    cfg: Cfg,
    dom: DomTree,
    /// The blocks an edge may be sent back to (`cond::retestable`), of those checked.
    tests: BitSet<Block>,
    tests_checked: BitSet<Block>,
    entry_once: bool,
    /// `cfg` and `dom` describe the function as it is.
    graph_current: bool,
    escapes: BitSet<Inst>,
    invariant: Vec<Inst>,
    eval: CondEval,
    seen: BitSet<Block>,
    stack: Vec<Block>,
    /// The arguments chosen for the test's parameters.
    args: Vec<Arg>,
    params: Vec<Inst>,
    tries: Vec<u64>,
    plan: Vec<Redirect>,
    plan_keep: Vec<Redirect>,
    /// Constants the planned redirects create: (index in `plan_args`, type, value).
    consts: Vec<(u32, Ty, u64)>,
    /// Arguments of the planned redirects, `Redirect::args` indexes it.
    plan_args: Vec<Inst>,
    /// Blocks the facts of a planned redirect read a parameter of.
    plan_reads: Vec<Block>,
    /// The arguments the redirected edges passed before, `Redirect::passed` indexes it.
    plan_passed: Vec<Inst>,
    /// The edges of the planned redirects, and the edges their tests take, sorted.
    plan_edges: Vec<Edge>,
    plan_throughs: Vec<Edge>,
    /// The blocks the entry reached before the round's redirects.
    reached: BitSet<Block>,
    /// The blocks the entry reached before [`unthread_structured`].
    reached_before: BitSet<Block>,
    targets: BitSet<Block>,
    merge: crate::merge::MergeScratch,
    split: crate::split::SplitScratch,
    /// The tree of a trial.
    regions: Regions,
    /// Targets of jumps C prints as `goto`.
    entered: BitSet<Block>,
    joins: Vec<Block>,
    /// The targets of the branches of the function, as ordered pairs (`has_twin_tests`).
    pairs: Vec<(Block, Block)>,
    log: UndoLog,
    /// With `use_focus`: the targets of jumps C prints as `goto`, the only ones rewritten.
    focus: BitSet<Block>,
    use_focus: bool,
}

impl UnthreadScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// The first block that the entry reached before the last [`unthread_structured`] and does
    /// not reach in `cfg` (the function's graph after it), if any. None ever should: every rewrite
    /// keeps every path; a caller checks it before printing the function's control flow.
    pub fn lost_block(&self, func: &Function, cfg: &Cfg) -> Option<Block> {
        func.blocks().find(|&block| self.reached_before.contains(block) && !cfg.is_reachable(block))
    }

    /// The blocks [`unthread_structured`] copied in its last call: what facts about the
    /// originals say holds for the copies.
    pub fn copies(&self) -> Copies<'_> {
        Copies { pairs: &self.split.copied, ranges: &self.split.copy_ranges }
    }
}

/// The blocks node splitting copied: for each copy, the (instruction, copy) pairs of its
/// instructions, parameters included.
#[derive(Clone, Copy, Debug, Default)]
pub struct Copies<'a> {
    pairs: &'a [(Inst, Inst)],
    ranges: &'a [(u32, u32)],
}

impl<'a> Copies<'a> {
    /// One slice of pairs per copied block.
    pub fn blocks(&self) -> impl Iterator<Item = &'a [(Inst, Inst)]> + '_ {
        self.ranges
            .iter()
            .map(|&(start, len)| self.pairs.get(start as usize..(start + len) as usize).unwrap_or(&[]))
    }
}

/// What [`unthread`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct UnthreadStats {
    /// Edges sent back to a test.
    pub redirected: u32,
    /// Redirects dropped because their proof read a parameter of another redirect's test.
    pub conflicts: u32,
    /// Redirects dropped because the edge their test takes to the target was redirected too
    /// (OPT.md section 5, condition 8). Counted in [`unthread_structured`] whether the round
    /// was kept or not, like `refused`.
    pub dropped: u32,
    /// Redirects taken back because their proof did not hold once the round's redirects were
    /// all applied (condition 9).
    pub refused: u32,
    /// Blocks whose duplicated test was merged with others into a new block.
    pub merged: u32,
    /// Rounds run (the last one changed nothing, unless the bound was reached).
    pub rounds: u32,
    /// Copies of join blocks made.
    pub split: u32,
    /// [`unthread_structured`] took the merges and redirects back: they did not make the tree
    /// better.
    pub reverted: bool,
}

impl UnthreadStats {
    /// Whether the function was changed.
    pub fn changed(&self) -> bool {
        self.merged + self.redirected + self.split > 0
    }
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
    /// The edge's target before the redirect.
    target: Block,
    /// The edge of `test` to `target` that the test takes on the redirected path.
    through: Edge,
    /// Range of `plan_passed`: the arguments the edge passed before.
    passed: (u32, u32),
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
    let stats = rewrite(func, scratch, MAX_ROUNDS);
    scratch.log.commit(func);
    stats
}

/// [`unthread`] and node splitting where they make the structured function better: structures
/// `func` before and after each phase and keeps a phase only when the tree gets fewer jumps that
/// C prints as `goto` (then fewer labels, then fewer instructions printed, copies of exit tails
/// counted). The merges and redirects are limited to the targets of such jumps; in a function
/// without them, only tests duplicated on the way to the same two blocks are merged, when that
/// prints less (a loop test the compiler copied into both arms of an `if`). Afterwards `cfg`, `dom` and `regions` describe `func` (the loop forest in
/// `structure_scratch` need not), and [`UnthreadScratch::copies`] lists the blocks copied.
pub fn unthread_structured(
    func: &mut Function,
    scratch: &mut UnthreadScratch,
    cfg: &mut Cfg,
    dom: &mut DomTree,
    regions: &mut Regions,
    structure_scratch: &mut StructureScratch,
) -> UnthreadStats {
    let compute = |func: &Function,
                   cfg: &mut Cfg,
                   dom: &mut DomTree,
                   regions: &mut Regions,
                   st: &mut StructureScratch| {
        cfg.compute(func);
        dom.compute(func, cfg);
        structure(func, cfg, dom, regions, st);
        let metrics = Metrics::of(func, regions);
        (metrics.c_gotos(), metrics.labels, printed_size(func) + metrics.copied_insts as usize)
    };
    scratch.split.copied.clear();
    scratch.split.copy_ranges.clear();
    let t = fd_core::phase!("unthread.structure");
    let mut best = compute(func, cfg, dom, regions, structure_scratch);
    drop(t);
    scratch.reached_before.reset(func.num_blocks());
    for &block in cfg.rpo() {
        scratch.reached_before.insert(block);
    }
    let mut stats = UnthreadStats::default();
    if best.0 == 0 {
        if has_twin_tests(func, &mut scratch.pairs) {
            scratch.log.clear();
            let merged = crate::merge::merge_tests(func, &mut scratch.merge, &mut scratch.log, None, false);
            if merged > 0 {
                let after = {
                    let _t = fd_core::phase!("unthread.trial");
                    compute(func, cfg, dom, &mut scratch.regions, structure_scratch)
                };
                if after < best {
                    scratch.log.commit(func);
                    core::mem::swap(regions, &mut scratch.regions);
                    stats.merged = merged;
                } else {
                    scratch.log.undo(func);
                    cfg.compute(func);
                    dom.compute(func, cfg);
                    stats.reverted = true;
                }
            }
        }
        return stats;
    }
    // The graph just computed serves the first round of redirects.
    core::mem::swap(cfg, &mut scratch.cfg);
    core::mem::swap(dom, &mut scratch.dom);
    scratch.graph_current = true;
    // `cfg` and `dom` describe `func` (else they are computed again at the end).
    let mut current = false;
    // Phase A: merges and redirects, of what the jumps C prints as `goto` go to.
    scratch.focus.reset(func.num_blocks());
    for block in func.blocks() {
        if regions.has_label(block) {
            scratch.focus.insert(block);
        }
    }
    scratch.use_focus = true;
    let t = fd_core::phase!("unthread.rewrite");
    let phase = rewrite(func, scratch, STRUCTURED_ROUNDS);
    drop(t);
    scratch.use_focus = false;
    scratch.graph_current = false;
    if !scratch.log.is_empty() {
        let after = {
            let _t = fd_core::phase!("unthread.trial");
            compute(func, cfg, dom, &mut scratch.regions, structure_scratch)
        };
        current = after < best;
        if current {
            scratch.log.commit(func);
            core::mem::swap(regions, &mut scratch.regions);
            best = after;
            stats = phase;
        } else {
            scratch.log.undo(func);
            stats.reverted = true;
        }
    }
    stats.dropped = phase.dropped;
    stats.refused = phase.refused;
    // Phase B: copies of the joins that jumps C prints as `goto` cross, in rounds (a copy can
    // make the next one worth it), all of a round tried at once.
    let mut budget = func.num_live_insts() / SPLIT_BUDGET_DIVISOR;
    for _ in 0..SPLIT_ROUNDS {
        let t = fd_core::phase!("unthread.split");
        find_crossed_joins(func, scratch, regions);
        scratch.log.clear();
        let mut round_budget = budget;
        let mut copies = 0;
        for i in 0..scratch.joins.len() {
            let block = scratch.joins[i];
            copies +=
                crate::split::split_one(func, &mut scratch.split, &mut scratch.log, block, &mut round_budget);
        }
        drop(t);
        if copies == 0 {
            break;
        }
        let after = {
            let _t = fd_core::phase!("unthread.trial");
            compute(func, cfg, dom, &mut scratch.regions, structure_scratch)
        };
        current = after < best;
        if !current {
            scratch.log.undo(func);
            scratch.split.drop_last(copies as usize);
            break;
        }
        scratch.log.commit(func);
        core::mem::swap(regions, &mut scratch.regions);
        best = after;
        budget = round_budget;
        stats.split += copies;
    }
    if !current {
        cfg.compute(func);
        dom.compute(func, cfg);
    }
    stats
}

/// The instructions of `func` that print something: not its parameters, not its jumps.
fn printed_size(func: &Function) -> usize {
    func.blocks()
        .flat_map(|block| func.block_insts(block))
        .filter(|&inst| !matches!(func.op(inst), Op::Param | Op::Jump))
        .count()
}

/// Whether two blocks of `func` end in branches to the same two blocks (the candidates of
/// `merge::merge_tests`).
fn has_twin_tests(func: &Function, pairs: &mut Vec<(Block, Block)>) -> bool {
    pairs.clear();
    for block in func.blocks() {
        let Some(term) = func.terminator(block).filter(|&t| func.op(t) == Op::Branch) else { continue };
        let mut edges = func.succ_edges(term);
        let (Some(a), Some(b)) = (edges.next(), edges.next()) else { continue };
        let (a, b) = (func.edge_target(a), func.edge_target(b));
        if a != b {
            pairs.push((a.min(b), a.max(b)));
        }
    }
    pairs.sort_unstable();
    pairs.windows(2).any(|w| w[0] == w[1])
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
    crate::split::prepare(func, &mut scratch.split);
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
    for block in func.blocks() {
        let Some(jump) = func.terminator(block).filter(|&t| func.op(t) == Op::Jump) else { continue };
        let Some(jump) = func.succ_edges(jump).next() else { continue };
        let skipped = regions.has_label(func.edge_target(jump)) && !is_goto(jump);
        if (skipped || scratch.entered.contains(block))
            && crate::split::splittable(func, &scratch.split, block)
        {
            scratch.joins.push(block);
        }
    }
}

/// The rounds of the pass, logged in `scratch.log` (not yet committed).
fn rewrite(func: &mut Function, scratch: &mut UnthreadScratch, rounds: u32) -> UnthreadStats {
    scratch.log.clear();
    let mut stats = UnthreadStats::default();
    // A merge can expose a redirect and the other way round: rounds until nothing changes.
    for _ in 0..rounds {
        let t = fd_core::phase!("unthread.redirect");
        let redirected = redirect_round(func, scratch, &mut stats);
        drop(t);
        let _t = fd_core::phase!("unthread.merge");
        let focus = scratch.use_focus.then_some(&scratch.focus);
        // Without a redirect the uses the round computed still hold.
        if redirected == 0 {
            core::mem::swap(&mut scratch.escapes, &mut scratch.merge.escapes);
        }
        let merged =
            crate::merge::merge_tests(func, &mut scratch.merge, &mut scratch.log, focus, redirected == 0);
        stats.merged += merged;
        stats.redirected += redirected;
        stats.rounds += 1;
        if merged == 0 && redirected == 0 {
            break;
        }
    }
    stats
}

/// One round of redirects: plans them on the current graph, applies them all, and proves each
/// again on the graph they make together; one whose proof no longer holds is taken back.
fn redirect_round(func: &mut Function, s: &mut UnthreadScratch, stats: &mut UnthreadStats) -> u32 {
    if !s.graph_current {
        s.cfg.compute(func);
        s.dom.compute(func, &s.cfg);
    }
    s.graph_current = false;
    crate::merge::compute_escapes(func, &mut s.escapes);
    s.entry_once = crate::cond::entry_runs_once(func, &s.cfg);
    s.tests_checked.reset(func.num_blocks());
    s.tests.reset(func.num_blocks());
    s.plan.clear();
    s.plan_args.clear();
    s.plan_reads.clear();
    s.plan_passed.clear();
    let mut consts = core::mem::take(&mut s.consts);
    consts.clear();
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
    s.plan.sort_unstable_by_key(|r| r.edge);
    // The two filters below read the plan: each runs again on what the other left, until
    // neither drops anything.
    loop {
        let planned = s.plan.len();
        keep_single_ways_in(s);
        keep_uncrossed(s, stats);
        if s.plan.len() == planned {
            break;
        }
    }
    s.reached.reset(func.num_blocks());
    for &block in s.cfg.rpo() {
        s.reached.insert(block);
    }
    let mark = s.log.mark();
    loop {
        for i in 0..s.plan.len() {
            let redirect = s.plan[i];
            apply(func, &s.plan_args, &mut s.log, redirect, &consts);
        }
        if s.plan.is_empty() || prove_round(func, s) {
            break;
        }
        // Some redirect does not hold among the others: take the round back and apply the
        // ones that hold (each pass drops at least one, or all of them).
        s.log.undo_to(func, mark);
        let before = s.plan.len();
        s.plan.retain(|r| r.through != Edge::NONE);
        if s.plan.len() == before {
            s.plan.clear();
        }
        stats.refused += (before - s.plan.len()) as u32;
    }
    s.consts = consts;
    s.plan.len() as u32
}

/// Keeps the redirects whose target has, besides the test's own edge, only ways in that are
/// redirected to the same test: the target then has a single way in and becomes an arm of the
/// test (measured: redirecting edges to targets that keep other ways in makes more gotos than
/// it removes). `s.plan` is sorted by edge and stays so.
fn keep_single_ways_in(s: &mut UnthreadScratch) {
    s.plan_keep.clear();
    for i in 0..s.plan.len() {
        let r = s.plan[i];
        let single = s.cfg.preds(r.target).iter().zip(s.cfg.pred_edges(r.target)).all(|(&pred, &edge)| {
            pred == r.test
                || s.plan.binary_search_by_key(&edge, |o| o.edge).is_ok_and(|at| s.plan[at].test == r.test)
        });
        if single {
            s.plan_keep.push(r);
        }
    }
    core::mem::swap(&mut s.plan, &mut s.plan_keep);
}

/// Drops a redirect whose test's edge to the target is the edge of another redirect, or whose
/// edge is the edge another redirect's test takes. A redirect proves that its test takes the
/// edge to the target; if that edge is redirected too, the test sends control elsewhere: two
/// such redirects send each other's edges to each other's test, an endless cycle that no
/// longer reaches the target (OPT.md section 5, condition 8). Edge order decides which of two
/// such redirects stays.
fn keep_uncrossed(s: &mut UnthreadScratch, stats: &mut UnthreadStats) {
    s.plan_edges.clear();
    s.plan_throughs.clear();
    let mut kept = 0;
    for i in 0..s.plan.len() {
        let r = s.plan[i];
        if s.plan_edges.contains(&r.through) || s.plan_throughs.contains(&r.edge) {
            stats.dropped += 1;
            continue;
        }
        s.plan_edges.push(r.edge);
        s.plan_throughs.push(r.through);
        s.plan[kept] = r;
        kept += 1;
    }
    s.plan.truncate(kept);
}

/// Proves every applied redirect of the round on the graph they make together, which `s.cfg`
/// and `s.dom` then describe: the test, entered with the arguments the edge now passes and with
/// what is known at the end of its source in that graph, takes the edge to the old target, and
/// that edge passes what the redirected edge passed. The proof of each redirect when it was
/// planned saw the graph without the others; this one sees them all. And the entry still
/// reaches every block it reached. A redirect that fails gets `through == Edge::NONE`.
fn prove_round(func: &Function, s: &mut UnthreadScratch) -> bool {
    s.cfg.compute(func);
    s.dom.compute(func, &s.cfg);
    let mut all = true;
    for i in 0..s.plan.len() {
        let redirect = s.plan[i];
        if !redirect_holds(func, s, redirect) {
            s.plan[i].through = Edge::NONE;
            all = false;
        }
    }
    all && func.blocks().all(|block| !s.reached.contains(block) || s.cfg.is_reachable(block))
}

/// Whether `redirect`, applied, sends its edge's executions on to its old target with the
/// arguments the edge passed before (see [`prove_round`]).
fn redirect_holds(func: &Function, s: &mut UnthreadScratch, r: Redirect) -> bool {
    if func.edge_target(r.edge) != r.test || func.edge_target(r.through) != r.target {
        return false;
    }
    let Some(branch) = func.terminator(r.test).filter(|&t| func.op(t) == Op::Branch) else { return false };
    let want = u64::from(func.succ_edges(branch).next() == Some(r.through));
    s.params.clear();
    s.params.extend(func.block_params(r.test));
    let args = func.edge_args(r.edge);
    let passed = &s.plan_passed[r.passed.0 as usize..r.passed.1 as usize];
    if args.len() != s.params.len() || func.edge_args(r.through).len() != passed.len() {
        return false;
    }
    let same_args = func.edge_args(r.through).iter().zip(passed).all(|(&value, &before)| {
        let value = s.params.iter().position(|&param| param == value).map_or(value, |index| args[index]);
        value == before
    });
    if !same_args {
        return false;
    }
    s.eval.clear();
    s.eval.collect_facts(func, &s.cfg, &s.dom, r.source, Some(r.edge));
    for (index, &arg) in args.iter().enumerate() {
        if let Some(known) = known_value(func, &s.eval, arg) {
            s.eval.set_param(s.params[index], known);
        }
    }
    let cond = func.args(branch)[0];
    s.eval.evaluate(func, r.test, cond).is_some_and(|value| value & 1 == want)
}

/// Whether an edge may be sent back to `block` (`cond::retestable`), computed once per round.
fn is_test(func: &Function, s: &mut UnthreadScratch, block: Block) -> bool {
    if s.tests_checked.insert(block)
        && crate::cond::retestable(func, block, &s.escapes, s.entry_once, &mut s.invariant)
    {
        s.tests.insert(block);
    }
    s.tests.contains(block)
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
        if test == source || best.is_some_and(|(_, b)| b == test) || !is_test(func, s, test) {
            continue;
        }
        let Some(test_rpo) = s.cfg.rpo_index(test) else { continue };
        if best.is_some_and(|(rpo, _)| rpo <= test_rpo) {
            continue;
        }
        // Not through a back edge of the test: that would enter the loop at its latch (and the
        // header, a test with an edge to the latch, could take the edge back the next round).
        if s.dom.dominates(target, test, &s.cfg) {
            continue;
        }
        // The new edge must not close a cycle without a back edge (an irreducible one).
        if test_rpo <= source_rpo && reaches_forward(func, s, test, source) {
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
        if decide(func, s, source, edge, test).is_some() {
            best = Some((test_rpo, test));
        }
    }
    let Some((_, test)) = best else { return };
    // Decide again for the chosen test (the scratch holds the last one tried) and record it.
    let Some(through) = decide(func, s, source, edge, test) else {
        debug_assert!(false, "a test decided once is decided again");
        return;
    };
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
    let passed_start = s.plan_passed.len() as u32;
    s.plan_passed.extend_from_slice(func.edge_args(edge));
    s.plan.push(Redirect {
        edge,
        source,
        test,
        target,
        through,
        passed: (passed_start, s.plan_passed.len() as u32),
        args: (args_start, s.plan_args.len() as u32),
        reads: (reads_start, s.plan_reads.len() as u32),
    });
}

/// Whether `to` can be reached from `from` along edges that are not back edges (whose target
/// does not dominate their source); also true when the search is cut off.
fn reaches_forward(func: &Function, s: &mut UnthreadScratch, from: Block, to: Block) -> bool {
    s.seen.reset(func.num_blocks());
    s.stack.clear();
    s.stack.push(from);
    s.seen.insert(from);
    let mut count = 0;
    while let Some(block) = s.stack.pop() {
        count += 1;
        if block == to || count > MAX_SEARCH {
            return true;
        }
        for next in func.block_succs(block).map(|edge| func.edge_target(edge)) {
            if !s.dom.dominates(next, block, &s.cfg) && s.seen.insert(next) {
                s.stack.push(next);
            }
        }
    }
    false
}

fn body_len(func: &Function, block: Block) -> usize {
    func.block_insts(block).count().saturating_sub(func.num_params(block) + 1)
}

/// For a parameter whose value does not matter: an argument another edge into `test` passes at
/// `position` that is available at the end of `source` (its block dominates it), so that the
/// copy most likely coalesces with what is there anyway.
fn available_arg(
    func: &Function,
    s: &UnthreadScratch,
    test: Block,
    position: usize,
    source: Block,
) -> Option<Inst> {
    s.cfg.pred_edges(test).iter().find_map(|&edge| {
        let value = *func.edge_args(edge).get(position)?;
        let block = func.inst_block(value)?;
        (block != test && s.dom.dominates(block, source, &s.cfg)).then_some(value)
    })
}

/// Whether `edge` (from `source`, to a successor of `test`) can be sent to `test`: arguments for
/// the test's parameters exist under which the test takes the edge to that successor with the
/// same block arguments. Leaves them in `s.args` (and the facts used in `s.eval`) and returns
/// the test's edge to the successor.
fn decide(func: &Function, s: &mut UnthreadScratch, source: Block, edge: Edge, test: Block) -> Option<Edge> {
    let target = func.edge_target(edge);
    let branch = func.terminator(test)?;
    let mut edges = func.succ_edges(branch);
    let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) else { return None };
    let (want, through) = match (func.edge_target(taken) == target, func.edge_target(not_taken) == target) {
        (true, false) => (1, taken),
        (false, true) => (0, not_taken),
        _ => return None,
    };
    s.params.clear();
    s.params.extend(func.block_params(test));
    s.args.clear();
    s.args.resize(s.params.len(), Arg::Free);
    // The arguments the test would pass on must be those of the edge.
    let (passed, wanted) = (func.edge_args(through), func.edge_args(edge));
    if passed.len() != wanted.len() {
        return None;
    }
    for (&passed, &wanted) in passed.iter().zip(wanted) {
        match s.params.iter().position(|&param| param == passed) {
            Some(index) => match s.args[index] {
                Arg::Free => s.args[index] = Arg::Value(wanted),
                Arg::Value(value) if value == wanted => {}
                _ => return None,
            },
            None if passed == wanted => {}
            None => return None,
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
        return (value & 1 == want).then_some(through);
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
                return Some(through);
            }
        }
        s.args[index] = Arg::Free;
        s.eval.unset_param(s.params[index]);
    }
    None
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

fn apply(
    func: &mut Function,
    plan_args: &[Inst],
    log: &mut UndoLog,
    redirect: Redirect,
    consts: &[(u32, Ty, u64)],
) {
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
            let data =
                if ty.bits() <= 64 { InstData::konst(ty, value) } else { func.const_data(&Value::zero(ty)) };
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

/// A value from outside the test whose value is known: a constant or a fact.
fn known_value(func: &Function, eval: &CondEval, value: Inst) -> Option<u64> {
    if func.ty(value).bits() > 64 {
        return None;
    }
    func.const_u64(value)
        .or_else(|| eval.facts().iter().find(|&&(fact, _)| fact == value).map(|&(_, known)| known))
}
