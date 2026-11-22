//! Why do gotos remain on real code? Structures every function of a binary (the pipeline's
//! IR after stack analysis, printed and parsed back) and classifies every jump that C has to print as
//! `goto`: a `Goto`, or a `Break`/`Continue` of a construct that is not the innermost one.
//!
//! ```sh
//! cargo run --release -p fd-structure --example goto_census -- FILE [--sample N] [--list]
//!     [--function NAME|0xADDR] [--top N] [--jobs N]
//! ```
//!
//! `--list` prints every classified jump; `--function` dumps one function's blocks and tree.
//! The classes are documented at [`Class`] and in `docs/STRUCTURE.md`.

use std::fmt::Write as _;
use std::process::ExitCode;

use fd_ir::{Block, Cfg, DomTree, Edge, Function, Op};
use fd_pipeline::{FuncId, IrStage, Options, Selector, Session, TextOptions, Va};
use fd_structure::{
    CondExit, LoopForest, Metrics, Node, NodeId, Regions, StructureScratch, Transfer, condition_blocks, dump,
    structure, verify_regions,
};

/// Why a jump is a `goto`, by the shape of the CFG around it. The first class that applies.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Class {
    /// The source is not reachable from the entry (the unreachable list).
    Unreachable,
    /// The function was not structured (size cut-off).
    Flat,
    /// A retreating edge that is no back edge, or an edge into a block such an edge enters:
    /// a cycle with several entries.
    Irreducible,
    /// The source node is nested at the `max_depth` limit.
    Depth,
    /// A back edge (to the header of a loop around the source) that is not a plain
    /// `continue`: a continue of an outer loop, or of a loop whose tail is the continue target.
    Continue,
    /// The target ends the function (return, tail call, trap, unreachable, unresolved jump)
    /// and has at most `SMALL` instructions besides parameters and terminator.
    ExitSmall,
    /// As `ExitSmall`, but larger.
    ExitLarge,
    /// The target reaches an exit block through at most four jump blocks.
    ExitChain,
    /// A `break` of a loop or switch that is not the innermost one.
    MultiBreak,
    /// A jump to a latch of a loop around the source (a block with a back edge to the loop's
    /// header) that is not the loop's continue target: a `continue` of a loop with several
    /// latches.
    ToLatch,
    /// A jump past a test whose outcome the compiler knew: the code that would run next if the
    /// jump fell through is a test with an edge to the jump's target.
    KnownTest,
    /// A jump past code that contains a test with an edge to the jump's target (in the tree's
    /// order, between the jump and its target): a join that the code in between also reaches.
    SkipsTest,
    /// A jump-threaded test: the source (or the test right before an empty jump block that is
    /// the source) branches to the same two places as another test of the function, as when a
    /// compiler copies a test into the paths that lead to it.
    Threaded,
    /// An `&&`/`||` that did not form: the source or its predecessor tests what the
    /// predecessor's test shares a target with, and the jump goes to that shared target or past it.
    CondShape,
    /// The source is a switch head (a case edge) or sits in a case body.
    Switch,
    /// The edge leaves a loop (the target is outside the innermost forest loop of the source).
    LoopExit,
    /// Any other forward edge: a join that the source cannot fall into.
    Join,
}

const CLASSES: [Class; 17] = [
    Class::Unreachable,
    Class::Flat,
    Class::Irreducible,
    Class::Depth,
    Class::Continue,
    Class::ExitSmall,
    Class::ExitLarge,
    Class::ExitChain,
    Class::MultiBreak,
    Class::CondShape,
    Class::ToLatch,
    Class::KnownTest,
    Class::Threaded,
    Class::SkipsTest,
    Class::Switch,
    Class::LoopExit,
    Class::Join,
];

/// Largest exit block counted as small: instructions other than parameters and terminator.
const SMALL: usize = 8;

/// Why the second test of a would-be `&&`/`||` stayed out of the condition.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum CondWhy {
    Params,
    Preds,
    Effect,
    Escapes,
    Args,
    Other,
}

const COND_WHYS: [CondWhy; 6] =
    [CondWhy::Params, CondWhy::Preds, CondWhy::Effect, CondWhy::Escapes, CondWhy::Args, CondWhy::Other];

/// Where the target's node is, seen from the jump's node, in the tree.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Rel {
    /// Later in the body of an ancestor (or of the node itself), skipping this many nodes.
    Skip1,
    Skip2,
    Skip4,
    SkipMore,
    /// Earlier in the body of an ancestor.
    Earlier,
    /// Right after an ancestor: the jump skips what comes after it inside that ancestor.
    Out,
    /// Not in the body of an ancestor: inside another construct.
    Into,
    /// In the unreachable list or not placed.
    Elsewhere,
}

const RELS: [Rel; 8] =
    [Rel::Skip1, Rel::Skip2, Rel::Skip4, Rel::SkipMore, Rel::Earlier, Rel::Out, Rel::Into, Rel::Elsewhere];

struct Site {
    class: Class,
    rel: Rel,
    cond_why: Option<CondWhy>,
    source: Block,
    target: Block,
    /// Instructions of the target besides parameters and terminator.
    target_size: usize,
    target_va: u64,
    source_va: u64,
    /// Address of the source block's terminator.
    jump_va: u64,
    /// Instructions with an effect in the target block.
    target_effects: usize,
    /// When everything reachable from the target ends the function within 8 blocks: those
    /// blocks and their effects.
    target_region: Option<(usize, usize)>,
    why: u32,
}

struct Args {
    file: String,
    sample: Option<usize>,
    list: bool,
    function: Option<String>,
    top: usize,
    jobs: usize,
    /// Run `fd_opt::unthread` before structuring.
    unthread: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args { file: String::new(), sample: None, list: false, function: None, top: 15, jobs: 3, unthread: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--sample" => args.sample = Some(value()?.parse().map_err(|e| format!("{e}"))?),
            "--top" => args.top = value()?.parse().map_err(|e| format!("{e}"))?,
            "--jobs" => args.jobs = value()?.parse().map_err(|e| format!("{e}"))?,
            "--function" => args.function = Some(value()?),
            "--list" => args.list = true,
            "--unthread" => args.unthread = true,
            _ if args.file.is_empty() => args.file = arg,
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    if args.file.is_empty() {
        return Err("usage: goto_census FILE [--sample N] [--list] [--function NAME|0xADDR] [--top N]".into());
    }
    Ok(args)
}

/// The functions with the smallest hash of their address (the `selfcheck --sample` rule).
fn sample(session: &Session, count: usize) -> Vec<FuncId> {
    let mix = |mut x: u64| {
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^ (x >> 33)
    };
    let mut all: Vec<(u64, FuncId)> = session.functions().map(|f| (mix(f.entry.0), f.id)).collect();
    all.sort_unstable();
    all.truncate(count);
    let mut ids: Vec<FuncId> = all.into_iter().map(|(_, id)| id).collect();
    ids.sort_unstable();
    ids
}

struct FuncResult {
    id: FuncId,
    /// Best of five runs of `structure` alone, in nanoseconds.
    nanos: u64,
    /// Nodes nested 4 levels deep or more, and all nodes.
    deep: usize,
    /// Do-while loops guarded by a test that leads where the loop exits to.
    rotated: usize,
    nodes: usize,
    metrics: Metrics,
    error: Option<String>,
    blocks: usize,
    insts: usize,
    sites: Vec<Site>,
    unthread: fd_opt::UnthreadStats,
    /// `unthread_structured` (both structurings included), in nanoseconds.
    unthread_nanos: u64,
}

fn analyse(session: &Session, ids: &[FuncId], show: bool, unthread: bool) -> Vec<FuncResult> {
    let mut worker = session.new_worker();
    let mut text = String::new();
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
    let mut func = Function::new(&fd_x86::ISA);
    let mut unthread_scratch = fd_opt::UnthreadScratch::new();
    let mut results = Vec::with_capacity(ids.len());
    for &id in ids {
        text.clear();
        let mut result = FuncResult {
            id,
            nanos: 0,
            rotated: 0,
            deep: 0,
            nodes: 0,
            metrics: Metrics::default(),
            error: None,
            blocks: 0,
            insts: 0,
            sites: Vec::new(),
            unthread: fd_opt::UnthreadStats::default(),
            unthread_nanos: 0,
        };
        let options = TextOptions { addresses: true };
        if let Err(error) = session.ir_text(id, IrStage::Analyzed, options, &mut worker, &mut text) {
            result.error = Some(error);
            results.push(result);
            continue;
        }
        if let Err(error) = fd_ir::parse_into(&text, &fd_x86::ISA, &mut func) {
            result.error = Some(format!("parse: {error}"));
            results.push(result);
            continue;
        }
        if unthread {
            if show {
                { let mut t = String::new(); fd_ir::print(&func, &mut t); println!("{t}"); }
            }
            let clock = std::time::Instant::now();
            let stats = fd_opt::unthread_structured(
                &mut func,
                &mut unthread_scratch,
                &mut cfg,
                &mut dom,
                &mut regions,
                &mut scratch,
            );
            result.unthread = stats;
            result.unthread_nanos = clock.elapsed().as_nanos() as u64;
            if show {
                { let mut t = String::new(); fd_ir::print(&func, &mut t); println!("{t}"); }
            }
            if let Err(violations) = fd_ir::verify(&func) {
                result.error = Some(format!("unthread: {:?}", violations.first()));
            }
        }
        cfg.compute(&func);
        dom.compute(&func, &cfg);
        result.nanos = u64::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            structure(&func, &cfg, &dom, &mut regions, &mut scratch);
            result.nanos = result.nanos.min(start.elapsed().as_nanos() as u64);
        }
        if let Err(error) = verify_regions(&func, &cfg, &regions) {
            result.error = Some(format!("verify: {error}"));
        }
        result.metrics = Metrics::of(&func, &regions);
        result.blocks = func.num_live_blocks();
        result.insts = func.num_live_insts();
        let mut classifier = Classifier::new(&func, &cfg, &dom, &regions, scratch.loops());
        classifier.run();
        result.sites = classifier.sites;
        result.deep = classifier.deep;
        result.rotated = classifier.rotated;
        result.nodes = regions.num_nodes();
        if show {
            print_function(&func, &regions, &result.sites);
        }
        results.push(result);
    }
    results
}

fn block_va(func: &Function, block: Block) -> u64 {
    func.block_insts(block).map(|i| func.inst_va(i).0).find(|&va| va != u64::MAX).unwrap_or(0)
}

/// Instructions of `block` with an effect: stores, calls, unknown effects, possible traps.
fn effects(func: &Function, block: Block) -> usize {
    func.block_insts(block)
        .filter(|&inst| {
            let op = func.op(inst);
            !(op == Op::Param || op == Op::Load || op.is_terminator() || func.is_removable_when_unused(inst))
        })
        .count()
}

/// Instructions of `block` other than its parameters and its terminator.
fn body_size(func: &Function, block: Block) -> usize {
    func.block_insts(block).count().saturating_sub(func.num_params(block) + 1)
}

fn print_function(func: &Function, regions: &Regions, sites: &[Site]) {
    let mut out = String::new();
    for block in func.blocks() {
        let term = func.terminator(block).map(|t| func.op(t));
        let _ = writeln!(
            out,
            "{block} @{:#x} body={} params={} {term:?} -> {:?}",
            block_va(func, block),
            body_size(func, block),
            func.num_params(block),
            func.block_succs(block).map(|e| func.edge_target(e)).collect::<Vec<_>>()
        );
    }
    out.push_str(&dump(func, regions));
    for site in sites {
        let _ = writeln!(out, "  {} -> {}: {:?} {:?}", site.source, site.target, site.class, site.cond_why);
    }
    println!("{out}");
}

#[derive(Clone, Copy)]
struct Scope {
    depth: u32,
    breakable: NodeId,
    loop_: NodeId,
    in_case: bool,
}

struct Classifier<'a> {
    func: &'a Function,
    cfg: &'a Cfg,
    dom: &'a DomTree,
    r: &'a Regions,
    loops: &'a LoopForest,
    cond_blocks: fd_core::BitSet<Block>,
    irreducible_target: Vec<bool>,
    /// Per node: its parent node, the first node of its body, its position in that body.
    parent: Vec<NodeId>,
    body_of: Vec<NodeId>,
    pos: Vec<u32>,
    /// Per node: its position in a preorder walk of the tree.
    pre: Vec<u32>,
    sites: Vec<Site>,
    deep: usize,
    rotated: usize,
}

impl<'a> Classifier<'a> {
    fn new(
        func: &'a Function,
        cfg: &'a Cfg,
        dom: &'a DomTree,
        r: &'a Regions,
        loops: &'a LoopForest,
    ) -> Self {
        let mut cond_blocks = fd_core::BitSet::new();
        condition_blocks(func, &mut cond_blocks);
        let mut irreducible_target = vec![false; func.num_blocks()];
        for &edge in loops.irreducible_edges() {
            irreducible_target[func.edge_target(edge).index()] = true;
        }
        let n = r.num_nodes();
        let mut classifier = Classifier {
            func,
            cfg,
            dom,
            r,
            loops,
            cond_blocks,
            irreducible_target,
            parent: vec![NodeId::NONE; n],
            body_of: vec![NodeId::NONE; n],
            pos: vec![0; n],
            pre: vec![0; n],
            sites: Vec::new(),
            deep: 0,
            rotated: 0,
        };
        classifier.index(r.root(), NodeId::NONE);
        classifier.index(r.unreachable_root(), NodeId::NONE);
        classifier.sites.clear();
        classifier
    }

    fn index(&mut self, first: NodeId, parent: NodeId) {
        for (pos, node) in self.r.body(first).enumerate() {
            self.pre[node.index()] = self.sites.len() as u32;
            // The site list is empty while indexing: it counts the nodes.
            self.sites.push(Site {
                class: Class::Join,
                rel: Rel::Into,
                cond_why: None,
                source: Block::NONE,
                target: Block::NONE,
                target_size: 0,
                target_va: 0,
                source_va: 0,
                jump_va: 0,
                target_effects: 0,
                target_region: None,
                why: 0,
            });
            self.parent[node.index()] = parent;
            self.body_of[node.index()] = first;
            self.pos[node.index()] = pos as u32;
            match self.r.node(node) {
                Node::If { then_body, else_body, .. } => {
                    self.index(then_body, node);
                    self.index(else_body, node);
                }
                Node::Switch { .. } => {
                    for case in self.r.cases(node) {
                        self.index(case.body, node);
                    }
                }
                Node::Loop { body, .. } => self.index(body, node),
                Node::Block { .. } => {}
            }
        }
    }

    fn relation(&self, at: NodeId, target: Block) -> Rel {
        let Some(goal) = self.r.node_of(target) else { return Rel::Elsewhere };
        if !self.cfg.is_reachable(target) {
            return Rel::Elsewhere;
        }
        let mut node = at;
        while node.is_some() {
            if self.body_of[node.index()] == self.body_of[goal.index()] {
                let (a, b) = (self.pos[node.index()], self.pos[goal.index()]);
                return match b.checked_sub(a + 1) {
                    None => Rel::Earlier,
                    Some(0) => Rel::Out,
                    Some(1) => Rel::Skip1,
                    Some(2..=3) => Rel::Skip2,
                    Some(4..=7) => Rel::Skip4,
                    Some(_) => Rel::SkipMore,
                };
            }
            node = self.parent[node.index()];
        }
        Rel::Into
    }

    fn run(&mut self) {
        let top = Scope { depth: 0, breakable: NodeId::NONE, loop_: NodeId::NONE, in_case: false };
        self.body(self.r.root(), top);
        self.body(self.r.unreachable_root(), top);
    }

    fn body(&mut self, first: NodeId, scope: Scope) {
        let inner = Scope { depth: scope.depth + 1, ..scope };
        let nodes: Vec<NodeId> = self.r.body(first).collect();
        for node in nodes {
            self.deep += usize::from(scope.depth >= 4);
            match self.r.node(node) {
                Node::Block { block } => {
                    if let Some(edge) = self.func.block_succs(block).next() {
                        self.site(node, block, edge, scope);
                    }
                }
                Node::If { cond, then_body, else_body, .. } => {
                    let mut arm_edge = [None, None];
                    self.r.for_each_cond_exit(self.func, cond, &mut |edge, exit| match exit {
                        CondExit::Then => arm_edge[0] = arm_edge[0].or(Some(edge)),
                        CondExit::Else => arm_edge[1] = arm_edge[1].or(Some(edge)),
                        CondExit::Operand(_) => {}
                    });
                    for (edge, body) in arm_edge.into_iter().zip([then_body, else_body]) {
                        if let Some(edge) = edge.filter(|_| body.is_none()) {
                            let source = self.edge_source(edge);
                            self.site(node, source, edge, scope);
                        }
                    }
                    // A rotated loop: one arm starts with a do-while (or falls into one) whose exit
                    // is where the other arm goes.
                    for (side, body) in [then_body, else_body].into_iter().enumerate() {
                        let Some(other) = arm_edge[1 - side] else { continue };
                        let first = match (body.expand(), self.r.next(node), arm_edge[side]) {
                            (Some(first), _, _) => Some(first),
                            (None, Some(next), Some(edge))
                                if self.r.entry_block(next) == self.func.edge_target(edge) =>
                            {
                                Some(next)
                            }
                            _ => None,
                        };
                        let Some(first) = first else { continue };
                        let Some(info) = self.r.loop_info(first) else { continue };
                        if info.form != fd_structure::LoopForm::DoWhile {
                            continue;
                        }
                        let Node::Loop { body: inner_body, .. } = self.r.node(first) else { continue };
                        let Some(last) = self.r.body(inner_body).last() else { continue };
                        let Node::If { cond: test, .. } = self.r.node(last) else { continue };
                        let mut exit = Block::NONE;
                        self.r.for_each_cond_exit(self.func, test, &mut |edge, _| {
                            if self.r.transfer(edge) == Transfer::Break(first) {
                                exit = self.func.edge_target(edge);
                            }
                        });
                        self.rotated += usize::from(exit.is_some() && exit == self.func.edge_target(other));
                    }
                    self.body(then_body, inner);
                    self.body(else_body, inner);
                }
                Node::Switch { head, .. } => {
                    let in_switch = Scope { breakable: node, in_case: true, ..scope };
                    let in_case = Scope { breakable: node, in_case: true, ..inner };
                    for case in self.r.cases(node) {
                        match self.r.case_edges(case).first() {
                            Some(&edge) if case.body.is_none() => self.site(node, head, edge, in_switch),
                            _ => self.body(case.body, in_case),
                        }
                    }
                }
                Node::Loop { body, .. } => {
                    self.body(body, Scope { breakable: node, loop_: node, in_case: false, ..inner });
                }
            }
        }
    }

    fn edge_source(&self, edge: Edge) -> Block {
        let target = self.func.edge_target(edge);
        self.cfg
            .preds(target)
            .iter()
            .zip(self.cfg.pred_edges(target))
            .find(|(_, e)| **e == edge)
            .map_or(Block::NONE, |(b, _)| *b)
    }

    fn site(&mut self, at: NodeId, source: Block, edge: Edge, scope: Scope) {
        let is_c_goto = match self.r.transfer(edge) {
            Transfer::Goto => true,
            Transfer::Break(node) => node != scope.breakable,
            Transfer::Continue(node) => node != scope.loop_,
            _ => false,
        };
        if !is_c_goto {
            return;
        }
        let target = self.func.edge_target(edge);
        let (class, cond_why) = self.classify(at, source, edge, target, scope);
        let rel = self.relation(at, target);
        self.sites.push(Site {
            class,
            rel,
            cond_why,
            source,
            target,
            target_size: body_size(self.func, target),
            target_va: block_va(self.func, target),
            source_va: block_va(self.func, source),
            jump_va: self.func.terminator(source).map_or(0, |t| self.func.inst_va(t).0),
            target_effects: effects(self.func, target),
            target_region: self.region(target),
            why: fd_opt::explain(self.func, &mut fd_opt::UnthreadScratch::new(), edge, source),
        });
    }

    /// The blocks reachable from `start` and their effects, when they are at most 8 and all
    /// paths end the function.
    fn region(&self, start: Block) -> Option<(usize, usize)> {
        let mut seen = vec![start];
        let mut at = 0;
        while at < seen.len() {
            let block = seen[at];
            at += 1;
            for next in self.succs(block) {
                if self.cfg.rpo_index(next) <= self.cfg.rpo_index(block) {
                    return None;
                }
                if !seen.contains(&next) {
                    seen.push(next);
                    if seen.len() > 8 {
                        return None;
                    }
                }
            }
        }
        Some((seen.len(), seen.iter().map(|&b| effects(self.func, b)).sum()))
    }

    fn term(&self, block: Block) -> Option<Op> {
        self.func.terminator(block).map(|t| self.func.op(t))
    }

    fn is_exit(&self, block: Block) -> bool {
        matches!(
            self.term(block),
            Some(Op::Return | Op::TailCall | Op::Trap | Op::Unreachable | Op::IndirectJump)
        )
    }

    fn succs(&self, block: Block) -> impl Iterator<Item = Block> + '_ {
        self.func.block_succs(block).map(|e| self.func.edge_target(e))
    }

    /// The node control reaches when `at` completes, if it is not the start of a loop body.
    fn follow_node(&self, mut at: NodeId) -> Option<NodeId> {
        loop {
            if let Some(next) = self.r.next(at) {
                return Some(next);
            }
            let parent = self.parent[at.index()].expand()?;
            if matches!(self.r.node(parent), Node::Loop { .. }) {
                return None;
            }
            at = parent;
        }
    }

    fn known_test(&self, at: NodeId, target: Block) -> bool {
        let Some(follow) = self.follow_node(at) else { return false };
        let Node::If { cond, .. } = self.r.node(follow) else { return false };
        let mut hit = false;
        self.r.for_each_cond_exit(self.func, cond, &mut |edge, _| {
            hit |= self.through(self.func.edge_target(edge)) == self.through(target);
        });
        hit
    }

    fn skips_test(&self, at: NodeId, source: Block, target: Block) -> bool {
        let Some(goal) = self.r.node_of(target) else { return false };
        let (from, to) = (self.pre[at.index()], self.pre[goal.index()]);
        // The tests that lead to the target, directly or through an empty jump block.
        let mut tests: Vec<Block> = self.cfg.preds(target).to_vec();
        for &pred in self.cfg.preds(target) {
            if self.term(pred) == Some(Op::Jump) && body_size(self.func, pred) == 0 {
                tests.extend_from_slice(self.cfg.preds(pred));
            }
        }
        tests.into_iter().any(|test| {
            test != source
                && self.term(test) == Some(Op::Branch)
                && self.r.node_of(test).is_some_and(|node| {
                    let pre = self.pre[node.index()];
                    from < pre && pre < to
                })
        })
    }

    fn classify(
        &self,
        at: NodeId,
        source: Block,
        edge: Edge,
        target: Block,
        scope: Scope,
    ) -> (Class, Option<CondWhy>) {
        if !self.cfg.is_reachable(source) {
            return (Class::Unreachable, None);
        }
        if self.r.is_flat() {
            return (Class::Flat, None);
        }
        let (rs, rt) = (self.cfg.rpo_index(source), self.cfg.rpo_index(target));
        let retreating = rt <= rs;
        if self.irreducible_target[target.index()]
            || (retreating && !self.dom.dominates(target, source, self.cfg))
        {
            return (Class::Irreducible, None);
        }
        if scope.depth + 1 >= fd_structure::Options::DEFAULT.max_depth {
            return (Class::Depth, None);
        }
        if retreating {
            return (Class::Continue, None);
        }
        if self.is_exit(target) {
            let class =
                if body_size(self.func, target) <= SMALL { Class::ExitSmall } else { Class::ExitLarge };
            return (class, None);
        }
        let mut next = target;
        for _ in 0..4 {
            match self.term(next) {
                Some(Op::Jump) => next = self.succs(next).next().unwrap_or(next),
                _ => break,
            }
            if self.is_exit(next) {
                return (Class::ExitChain, None);
            }
        }
        if matches!(self.r.transfer(edge), Transfer::Break(_)) {
            return (Class::MultiBreak, None);
        }
        if let Some(why) = self.cond_shape(source, target) {
            return (Class::CondShape, Some(why));
        }
        if let Some(inner) = self.loops.innermost(source).or_else(|| self.loops.innermost(target))
            && self.loops.latches(inner).contains(&target)
            && self.loops.contains(inner, source)
        {
            return (Class::ToLatch, None);
        }
        if self.known_test(at, target) {
            return (Class::KnownTest, None);
        }
        if self.threaded(source) {
            return (Class::Threaded, None);
        }
        if self.skips_test(at, source, target) {
            return (Class::SkipsTest, None);
        }
        if scope.in_case || self.term(source) == Some(Op::Switch) {
            return (Class::Switch, None);
        }
        if let Some(inner) = self.loops.innermost(source)
            && !self.loops.contains(inner, target)
        {
            return (Class::LoopExit, None);
        }
        (Class::Join, None)
    }

    /// Where control goes from `block` when it is an empty jump block (up to two in a row).
    fn through(&self, mut block: Block) -> Block {
        for _ in 0..2 {
            let empty = self.term(block) == Some(Op::Jump) && body_size(self.func, block) == 0;
            if !empty {
                break;
            }
            block = self.succs(block).next().unwrap_or(block);
        }
        block
    }

    /// The two places a test leads to, in a canonical order.
    fn test_pair(&self, block: Block) -> Option<(Block, Block)> {
        if self.term(block) != Some(Op::Branch) {
            return None;
        }
        let mut succs = self.succs(block);
        let (a, b) = (self.through(succs.next()?), self.through(succs.next()?));
        Some((a.min(b), a.max(b)))
    }

    fn threaded(&self, source: Block) -> bool {
        let test = match self.test_pair(source) {
            Some(_) => source,
            None => match self.cfg.preds(source) {
                [pred] if body_size(self.func, source) == 0 => *pred,
                _ => return false,
            },
        };
        let Some(pair) = self.test_pair(test) else { return false };
        self.func.blocks().any(|other| other != test && self.test_pair(other) == Some(pair))
    }

    /// For a jump from `source` to `target`: a test `q` (the source or its only predecessor)
    /// whose only predecessor `p` also tests, where `p` and `q` share a successor `m` and the
    /// jump leaves `q` or goes to `m` or to a successor of `m`; then why `q` is not an operand
    /// of `p`.
    fn cond_shape(&self, source: Block, target: Block) -> Option<CondWhy> {
        let mut candidates = vec![source];
        if let [pred] = self.cfg.preds(source) {
            candidates.push(*pred);
        }
        for q in candidates {
            if self.term(q) != Some(Op::Branch) {
                continue;
            }
            let preds = self.cfg.preds(q);
            let Some(&p) = preds.first() else { continue };
            if self.term(p) != Some(Op::Branch) || self.r.node_of(q) == self.r.node_of(p) {
                continue;
            }
            let p_succs: Vec<Block> = self.succs(p).collect();
            if !p_succs.contains(&q) {
                continue;
            }
            for m in self.succs(q).filter(|m| p_succs.contains(m) && *m != q) {
                if q != source && m != target && !self.succs(m).any(|s| s == target) {
                    continue;
                }
                return Some(self.why_not_operand(p, q, m));
            }
        }
        None
    }

    fn why_not_operand(&self, p: Block, q: Block, m: Block) -> CondWhy {
        if self.func.num_params(q) != 0 {
            return CondWhy::Params;
        }
        if self.cfg.preds(q).len() != 1 {
            return CondWhy::Preds;
        }
        let impure = self.func.block_insts(q).any(|inst| {
            let op = self.func.op(inst);
            !(op == Op::Param
                || op == Op::Load
                || op.is_terminator()
                || self.func.is_removable_when_unused(inst))
        });
        if impure {
            return CondWhy::Effect;
        }
        if !self.cond_blocks.contains(q) {
            return CondWhy::Escapes;
        }
        let args = |from: Block| {
            self.func
                .block_succs(from)
                .find(|&e| self.func.edge_target(e) == m)
                .map(|e| self.func.edge_args(e))
        };
        if args(p) != args(q) {
            return CondWhy::Args;
        }
        CondWhy::Other
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let session = match fd_pipeline::open(&args.file, &Options { jobs: args.jobs, ..Options::default() }) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("{}: {error}", args.file);
            return ExitCode::from(2);
        }
    };
    if let Some(name) = &args.function {
        let selector = match name.strip_prefix("0x").map(|hex| u64::from_str_radix(hex, 16)) {
            Some(Ok(va)) => Selector::Address(Va(va)),
            _ => Selector::Name(name),
        };
        let Ok(id) = session.select(selector) else {
            eprintln!("no single function {name}");
            return ExitCode::from(2);
        };
        analyse(&session, &[id], true, args.unthread);
        return ExitCode::SUCCESS;
    }
    let ids: Vec<FuncId> = match args.sample {
        Some(count) => sample(&session, count),
        None => session.functions().map(|f| f.id).collect(),
    };
    let chunk = ids.len().div_ceil(args.jobs.max(1)).max(1);
    let results: Vec<FuncResult> = std::thread::scope(|scope| {
        let handles: Vec<_> =
            ids.chunks(chunk).map(|part| scope.spawn(|| analyse(&session, part, false, args.unthread))).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    report(&session, &args, &results);
    ExitCode::SUCCESS
}

fn report(session: &Session, args: &Args, results: &[FuncResult]) {
    let names = session.names();
    let mut total = Metrics::default();
    let mut errors = 0;
    for result in results {
        total.add(&result.metrics);
        if let Some(error) = &result.error {
            errors += 1;
            eprintln!("{}: {error}", names.function(result.id));
        }
    }
    let blocks: usize = results.iter().map(|r| r.blocks).sum();
    let deep: usize = results.iter().map(|r| r.deep).sum();
    let nodes: usize = results.iter().map(|r| r.nodes).sum();
    let rotated: usize = results.iter().map(|r| r.rotated).sum();
    let insts: usize = results.iter().map(|r| r.insts).sum();
    let nanos: u64 = results.iter().map(|r| r.nanos).sum();
    println!(
        "{}: {} functions ({blocks} blocks, {insts} IR instructions), {errors} errors; structure {:.1} ms \
         (best of 5 per function), {:.2} M blocks/s",
        args.file,
        results.len(),
        nanos as f64 / 1e6,
        blocks as f64 / (nanos as f64 / 1e9) / 1e6
    );
    println!(
        "{} gotos + {} labelled breaks + {} labelled continues = {} C gotos; {} labels",
        total.gotos,
        total.labeled_breaks,
        total.labeled_continues,
        total.c_gotos(),
        total.labels
    );
    println!(
        "{} ifs, {} switches, {} loops ({} while, {} do-while, {} endless), {} short-circuit conditions, \
         max depth {}, {} copies ({} instructions); {deep} of {nodes} nodes nested 4 or deeper",
        total.ifs,
        total.switches,
        total.loops(),
        total.loops_while,
        total.loops_do_while,
        total.loops_endless,
        total.short_circuit_conditions,
        total.max_depth,
        total.copies,
        total.copied_insts
    );

    let changed = results.iter().filter(|r| r.unthread.merged + r.unthread.redirected + r.unthread.split > 0).count();
    let split: u32 = results.iter().filter(|r| !r.unthread.reverted).map(|r| r.unthread.split).sum();

    let reverted = results.iter().filter(|r| r.unthread.reverted).count();
    let merged: u32 = results.iter().filter(|r| !r.unthread.reverted).map(|r| r.unthread.merged).sum();
    let redirected: u32 = results.iter().filter(|r| !r.unthread.reverted).map(|r| r.unthread.redirected).sum();
    let unthread_ms = results.iter().map(|r| r.unthread_nanos).sum::<u64>() as f64 / 1e6;
    println!("unthread: {unthread_ms:.1} ms (with the structurings it does)");
    let mut phases = [0u64; 5];
    for r in results {
        for (t, n) in phases.iter_mut().zip(r.unthread.nanos) {
            *t += n;
        }
    }
    println!(
        "  merge {:.1} cross {:.1} redirect {:.1} split {:.1} structure {:.1} ms",
        phases[0] as f64 / 1e6,
        phases[1] as f64 / 1e6,
        phases[2] as f64 / 1e6,
        phases[3] as f64 / 1e6,
        phases[4] as f64 / 1e6
    );
    println!("unthread: {changed} functions changed, {reverted} reverted; kept {merged} merged blocks, {redirected} redirects, {split} copies");
    println!("{rotated} do-while loops guarded by a test that leads where they exit to (rotated loops)");
    let sites: Vec<&Site> = results.iter().flat_map(|r| &r.sites).collect();
    let count = sites.len().max(1);
    println!("\nclass          jumps   share");
    for class in CLASSES {
        let n = sites.iter().filter(|s| s.class == class).count();
        println!("{:<13} {n:>6} {:>6.1}%", format!("{class:?}"), 100.0 * n as f64 / count as f64);
        if n > 0 {
            let mut line = String::from("   unthread:");
            for why in 0..7 {
                let m = sites.iter().filter(|s| s.class == class && s.why == why).count();
                let _ = write!(line, " {why}={m}");
            }
            println!("{line}");
        }
        if n > 0 && matches!(class, Class::Join | Class::Switch | Class::ExitSmall | Class::ExitChain) {
            let mut line = String::from("   ");
            for rel in RELS {
                let m = sites.iter().filter(|s| s.class == class && s.rel == rel).count();
                let _ = write!(line, " {rel:?}={m}");
            }
            println!("{line}");
        }
        if class == Class::CondShape && n > 0 {
            for why in COND_WHYS {
                let m = sites.iter().filter(|s| s.cond_why == Some(why)).count();
                println!("  {:<11} {m:>6}", format!("{why:?}"));
            }
        }
    }
    let exits: Vec<usize> = sites
        .iter()
        .filter(|s| matches!(s.class, Class::ExitSmall | Class::ExitLarge))
        .map(|s| s.target_size)
        .collect();
    if !exits.is_empty() {
        let mut line = String::from("exit target body sizes:");
        for (lo, hi) in [(0, 0), (1, 2), (3, 4), (5, 8), (9, 16), (17, 32), (33, usize::MAX)] {
            let n = exits.iter().filter(|&&s| s >= lo && s <= hi).count();
            let _ = write!(line, " {lo}-{}: {n}", if hi == usize::MAX { "".into() } else { hi.to_string() });
        }
        println!("{line}");
    }

    let mut line = String::from("targets that end the function, by blocks and effects:");
    for (blocks, effects) in [(3, 4), (5, 6), (8, 8)] {
        let n = sites
            .iter()
            .filter(|s| s.target_region.is_some_and(|(b, e)| b <= blocks && e <= effects))
            .count();
        let _ = write!(line, " <= {blocks}/{effects}: {n}");
    }
    println!("{line}");
    for class in [Class::Join, Class::Switch] {
        let of: Vec<&&Site> = sites.iter().filter(|s| s.class == class).collect();
        let mut line = format!("{class:?} targets: effects");
        for (lo, hi) in [(0, 0), (1, 1), (2, 2), (3, 4), (5, usize::MAX)] {
            let n = of.iter().filter(|s| s.target_effects >= lo && s.target_effects <= hi).count();
            let _ = write!(line, " {lo}-{}: {n}", if hi == usize::MAX { "".into() } else { hi.to_string() });
        }
        let regions: Vec<(usize, usize)> = of.iter().filter_map(|s| s.target_region).collect();
        let small = regions.iter().filter(|&&(b, e)| b <= 5 && e <= 6).count();
        let _ = write!(
            line,
            "; ending the function within 8 blocks: {} (within 5 blocks and 6 effects: {small})",
            regions.len()
        );
        println!("{line}");
    }

    // Distribution over functions.
    let mut per_func: Vec<(usize, &FuncResult)> = results.iter().map(|r| (r.sites.len(), r)).collect();
    per_func.sort_by_key(|&(n, r)| (std::cmp::Reverse(n), r.id));
    let with = per_func.iter().filter(|(n, _)| *n > 0).count();
    let mut line = format!("\n{with} of {} functions have a C goto;", results.len());
    for share in [0.01, 0.05, 0.10, 0.25] {
        let k = ((results.len() as f64 * share).ceil() as usize).max(1);
        let held: usize = per_func.iter().take(k).map(|(n, _)| n).sum();
        let _ = write!(line, " top {:.0}% hold {:.1}%", share * 100.0, 100.0 * held as f64 / count as f64);
    }
    println!("{line}");
    for (n, r) in per_func.iter().take(args.top).filter(|(n, _)| *n > 0) {
        let mut classes = String::new();
        for class in CLASSES {
            let k = r.sites.iter().filter(|s| s.class == class).count();
            if k > 0 {
                let _ = write!(classes, " {class:?}={k}");
            }
        }
        println!("{n:>5} {:>6} blocks  {}:{classes}", r.blocks, names.function(r.id));
    }
    if args.list {
        println!("\nevery jump: function, source, target, class");
        for r in results {
            for s in &r.sites {
                println!(
                    "{} {}@{:#x}/{:#x} -> {}@{:#x} (body {}) {:?} {:?}{}",
                    names.function(r.id),
                    s.source,
                    s.source_va,
                    s.jump_va,
                    s.target,
                    s.target_va,
                    s.target_size,
                    s.rel,
                    s.class,
                    s.cond_why.map_or(String::new(), |w| format!(" {w:?}"))
                );
                println!("  why {}", s.why);
            }
        }
    }
}
