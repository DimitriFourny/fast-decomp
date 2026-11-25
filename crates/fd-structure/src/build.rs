//! The structuring algorithm: decides where every block goes in the region tree.
//!
//! The steps, each linear in blocks plus edges (see `docs/internals/STRUCTURE.md`):
//!
//! 1. per-block facts over the dominator tree: forward in-degree, depth, subtree size, and
//!    whether a subtree has an edge leaving it; per loop, where it exits to;
//! 2. short-circuit conditions: a block that is only a condition is folded into the `if` of
//!    its single predecessor;
//! 3. placement, bottom-up: each block becomes an arm or case of its dominator, a node that
//!    follows it, the tail of its loop, the follow of a loop, or a deferred tail;
//! 4. emission, top-down: the tree is written out; an `if`/`else` whose arm cannot complete
//!    gives up the `else`, a switch with one live case gives up that case's continuation.
//!
//! This module only chooses a *shape*. Which edge is a fallthrough, `break`, `continue` or `goto`
//! is derived afterwards from the finished tree (`resolve`), so no choice made here can produce a
//! wrong program, only more or fewer gotos.

use fd_core::{BitSet, IdxVec};
use fd_ir::{Block, Cfg, DomTree, Edge, Function, Op};

use crate::Options;
use crate::loops::{LoopForest, LoopId};
use crate::regions::{Case, Cond, CondId, ListBuilder, LoopForm, LoopInfo, Node, NodeId, Regions};

/// Bound on the height of a condition tree, so that its consumers can recurse over it.
pub const MAX_COND_DEPTH: u8 = 24;

/// How far up the dominator tree a search for an enclosing case or loop exit may climb.
const CASE_CLIMB_LIMIT: u32 = 256;

const UNREACHABLE: u32 = u32::MAX;

/// How good a loop-exit candidate is as the loop's follow: gain in plain `break`s (first for a
/// block that is not a copyable tail, then for one that is: jumps to a copyable tail become
/// copies anyway), exit of the loop's test, join of its dominator's arms, leads on (a block
/// that only returns can stay inside the loop), size, position.
type FollowKey = (i32, i32, bool, bool, bool, u32, u32);

/// A case body whose node is not emitted yet.
const PENDING: NodeId = NodeId::from_u32(u32::MAX - 1);

/// Bounds of a *tail*: a block that ends the function, or a chain of jump blocks leading to
/// one, small enough to be copied to every place that enters it (see `find_tails`).
const TAIL_BLOCKS: u32 = 6;
/// Instructions with an effect (stores, calls, unknown effects, possible traps) in a tail. A
/// copy repeats text: an exit that computes its result (`return x + 1;`) or runs one statement
/// first (`*p = 0; return 1;`, MSVC's `__security_check_cookie(..); return x;`) reads as well
/// repeated as a jump; a cleanup of several statements, or one that tests (`if (p) free(p);
/// return;`), reads better written once behind a label, as the source's own `goto cleanup;`
/// idiom does. So a tail has at most one, and none when it tests.
const TAIL_EFFECTS: u32 = 1;
/// Instructions of a tail, parameters and terminators not counted.
const TAIL_INSTS: u32 = 40;
/// Blocks of the body that a guard (`if (c) return; body`) keeps from nesting.
const GUARDED_BODY: u32 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    /// Not decided yet. Only the entry block keeps this.
    Unset,
    /// The body of an `if` arm or switch case of the block that dominates it.
    Arm,
    /// A switch case body entered by its case edges and by the end of the previous case.
    CaseFall,
    /// A node after the node of its dominator, in the same body.
    Follower,
    /// A node after a loop: the loop's follow, or another exit.
    AfterLoop,
    /// At the end of the function body: a region nothing falls into or out of.
    Deferred,
    /// An operand of its predecessor's condition: not a node of its own.
    Operand,
    /// The last node of its loop's body: the only block that jumps back to the header.
    LoopTail,
    /// A copyable tail that has no place of its own: every way into it gets a copy, the first
    /// of which is the original.
    Copy,
}

/// The targets of the edges at the end of a fragment: where control may go when the fragment
/// completes. A few targets are kept exactly, more degrade to "any".
#[derive(Clone, Copy, Debug)]
struct TailSet {
    blocks: [Block; 4],
    many: bool,
}

impl TailSet {
    const EMPTY: TailSet = TailSet { blocks: [Block::NONE; 4], many: false };

    fn add(&mut self, block: Block) {
        if self.many || self.blocks.contains(&block) {
            return;
        }
        match self.blocks.iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => *slot = block,
            None => self.many = true,
        }
    }

    fn union(&mut self, other: TailSet) {
        self.many |= other.many;
        for block in other.blocks {
            if block.is_some() {
                self.add(block);
            }
        }
    }

    fn may_contain(&self, block: Block) -> bool {
        block.is_some() && (self.many || self.blocks.contains(&block))
    }
}

#[derive(Clone, Copy, Debug)]
struct Info {
    /// Position in reverse postorder; `UNREACHABLE` for a block the entry does not reach.
    rpo: u32,
    /// In-edges that are not back edges of the loop the block heads.
    fwd_in: u32,
    /// Depth in the dominator tree.
    depth: u32,
    /// Blocks in the dominator subtree.
    size: u32,
    /// Smallest dominator depth an edge of the subtree reaches: the subtree has an edge leaving
    /// it exactly when this is below `depth`.
    low: u32,
    /// For a block just outside a loop its dominator is in: the outermost such loop.
    level: LoopId,
    /// The block whose condition absorbed this one.
    operand_of: Block,
    op_next: Block,
    fol_start: u32,
    fol_len: u32,
    /// The case body that this case body falls into.
    case_next: Block,
    /// The case target whose blocks are this case target's other predecessors.
    case_from: Block,
    cand_next: Block,
    tails: TailSet,
    place: Place,
    /// The loop whose body holds the block's edges, once `home_known` (see `lexical_loop`).
    home: LoopId,
    home_known: bool,
    /// The innermost switch with a case that is expected to hold the block.
    switch: Block,
    /// A loop-exit candidate that one arm of its dominator could own.
    ownable: bool,
    /// A loop-exit candidate that is the join of its dominator's arms: it follows that node
    /// unless it becomes the loop's follow.
    natural: bool,
    /// An ownable loop-exit candidate that would be a case another case falls into.
    falls_in: bool,
    /// A loop-exit candidate with an edge into another candidate of the same loop.
    leads_on: bool,
    /// As the start of a tail (see `find_tails`): its blocks, effects and instructions; 0
    /// blocks when it is none.
    tail_blocks: u8,
    tail_effects: u8,
    tail_insts: u16,
    /// The tail holds a test (a `Branch`).
    tail_tests: bool,
    /// A tail entered by several edges: a place that would jump to it gets a copy instead.
    copyable: bool,
    /// A copyable tail, or a block of a tail that only a block in a copy jumps to: a block
    /// that may occur more than once.
    in_copy: bool,
}

impl Info {
    const DEFAULT: Info = Info {
        rpo: UNREACHABLE,
        fwd_in: 0,
        depth: 0,
        size: 1,
        low: u32::MAX,
        level: LoopId::NONE,
        operand_of: Block::NONE,
        op_next: Block::NONE,
        fol_start: 0,
        fol_len: 0,
        case_next: Block::NONE,
        case_from: Block::NONE,
        cand_next: Block::NONE,
        tails: TailSet::EMPTY,
        place: Place::Unset,
        home: LoopId::NONE,
        home_known: false,
        switch: Block::NONE,
        ownable: false,
        natural: false,
        falls_in: false,
        leads_on: false,
        tail_blocks: 0,
        tail_effects: 0,
        tail_insts: 0,
        tail_tests: false,
        copyable: false,
        in_copy: false,
    };

    fn is_sink(&self) -> bool {
        self.low >= self.depth
    }
}

/// The (possibly compound) condition of a block that ends in a `Branch`: index 0 is the outcome
/// "true", index 1 "false".
#[derive(Clone, Copy, Debug)]
struct CondState {
    cond: CondId,
    out: [Block; 2],
    /// One edge of each outcome; all edges of an outcome carry the same arguments.
    edge: [Edge; 2],
    /// Number of CFG edges of each outcome.
    n: [u32; 2],
    /// The height of `cond` (a leaf is 1), every `Not` counted: at most `MAX_COND_DEPTH`.
    depth: u8,
    op_first: Block,
    op_last: Block,
}

impl CondState {
    const DEFAULT: CondState = CondState {
        cond: CondId::NONE,
        out: [Block::NONE; 2],
        edge: [Edge::NONE; 2],
        n: [0; 2],
        depth: 0,
        op_first: Block::NONE,
        op_last: Block::NONE,
    };
}

/// The terminator of a block, read once per function: looking it up through the instruction
/// list on every visit is what the passes would otherwise spend most of their time on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Term {
    /// `None` for a block without terminator.
    pub op: Option<Op>,
    first_edge: u32,
    num_edges: u32,
}

impl Term {
    const NONE: Term = Term { op: None, first_edge: 0, num_edges: 0 };

    /// The successor edges, in order (the edges of one terminator have consecutive ids).
    pub fn edges(self) -> impl DoubleEndedIterator<Item = Edge> + ExactSizeIterator + Clone + use<> {
        (self.first_edge..self.first_edge + self.num_edges).map(Edge::from_u32)
    }

    /// The two edges of a `Branch`: taken, not taken.
    pub fn branch_edges(self) -> Option<(Edge, Edge)> {
        (self.op == Some(Op::Branch) && self.num_edges == 2)
            .then(|| (Edge::from_u32(self.first_edge), Edge::from_u32(self.first_edge + 1)))
    }

    /// The edge of a `Jump`.
    pub fn jump_edge(self) -> Option<Edge> {
        (self.op == Some(Op::Jump) && self.num_edges == 1).then(|| Edge::from_u32(self.first_edge))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Root,
    LoopBody,
    Arm,
}

/// Reusable buffers of [`structure`](crate::structure). After a call it also gives access to
/// the analyses the structuring computed.
#[derive(Default, Debug)]
pub struct StructureScratch {
    pub(crate) loops: LoopForest,
    pub(crate) cond_blocks: BitSet<Block>,
    pub(crate) cond_blocks_valid: bool,
    escaped: BitSet<Block>,
    pub(crate) term: IdxVec<Block, Term>,
    info: IdxVec<Block, Info>,
    cs: IdxVec<Block, CondState>,
    /// Per loop: head of the list of exit candidates (linked through `Info::cand_next`).
    cand_first: IdxVec<LoopId, Block>,
    /// Per loop: its nodes after the loop, as a range of `after_pool`.
    after: IdxVec<LoopId, (u32, u32)>,
    /// Per loop: the smallest dominator depth an edge of the loop's body reaches. Below the
    /// header's depth, the loop has an exit to a block its header does not dominate.
    loop_low: IdxVec<LoopId, u32>,
    /// Per loop: the targets of the edges that leave its body.
    loop_exits: IdxVec<LoopId, TailSet>,
    /// Per loop: the block placed last in its body (`Place::LoopTail`).
    tail: IdxVec<LoopId, Block>,
    after_pool: Vec<Block>,
    fol_pool: Vec<Block>,
    sinks: Vec<Block>,
    path: Vec<LoopId>,
    path_blocks: Vec<Block>,
    kids: Vec<Block>,
    tmp: Vec<Block>,
    counts: IdxVec<Block, u32>,
    /// Per block: the last switch head with an edge to it.
    switch_pred: IdxVec<Block, Block>,
    // Emission.
    work: Vec<(Block, bool)>,
    deferred: Vec<Block>,
    /// Blocks that copies of tails may still add.
    copy_budget: u32,
    /// Tails are chains of jump blocks only, not tests (a second attempt after a test that may
    /// be copied had to be laid out too deep to nest its arms).
    pub(crate) no_branching: bool,
    /// A test that may be copied was too deep to nest its arms: its copies would differ.
    pub(crate) copy_failed: bool,
    /// Where a `continue` of the innermost loop being emitted goes: its tail or its header.
    loop_continue: Option<Block>,
    /// Where a `break` of the innermost loop or switch being emitted goes.
    break_to: Option<Block>,
    group_of: IdxVec<Block, u32>,
    groups: Vec<Group>,
    edge_group: Vec<u32>,
    order: Vec<u32>,
    /// The forest loop of each region loop, parallel to `Regions::loops`.
    pub(crate) region_loops: Vec<LoopId>,
    // Resolution (see `resolve`).
    pub(crate) brk: IdxVec<Block, (NodeId, u32)>,
    pub(crate) cnt: IdxVec<Block, (NodeId, u32)>,
    pub(crate) exits: Vec<(Edge, crate::regions::CondExit)>,
    /// Loops and switches that some edge leaves by `break` (`prune`).
    pub(crate) broken: BitSet<NodeId>,
}

#[derive(Clone, Copy, Debug)]
struct Group {
    target: Block,
    rep: Edge,
    count: u32,
    body: bool,
    emitted: bool,
    /// The next case in the layout is the one this case's body falls into.
    falls: bool,
}

impl StructureScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// The loop forest of the function last structured.
    pub fn loops(&self) -> &LoopForest {
        &self.loops
    }

    /// The forest loop a region loop (an index of `Regions::loops`) was made from.
    pub fn forest_loop(&self, index: usize) -> Option<LoopId> {
        self.region_loops.get(index).copied()
    }

    /// The block whose condition holds `block`: itself unless it is a condition operand.
    pub(crate) fn cond_head_of(&self, mut block: Block) -> Block {
        while let Some(head) = self.info.get(block).and_then(|i| i.operand_of.expand()) {
            block = head;
        }
        block
    }
}

pub(crate) struct Builder<'a> {
    pub func: &'a Function,
    pub cfg: &'a Cfg,
    pub dom: &'a DomTree,
    pub opts: &'a Options,
    pub out: &'a mut Regions,
    pub s: &'a mut StructureScratch,
}

impl Builder<'_> {
    /// Reads the terminator of every live block.
    pub fn read_terminators(&mut self) {
        let func = self.func;
        self.s.term.reset(func.num_blocks(), Term::NONE);
        for block in func.blocks() {
            let Some(term) = func.terminator(block) else { continue };
            let mut edges = func.succ_edges(term);
            let num_edges = edges.len() as u32;
            let first_edge = edges.next().map_or(0, |edge| edge.as_u32());
            self.s.term[block] = Term { op: Some(func.op(term)), first_edge, num_edges };
        }
    }

    /// Builds the tree of the reachable blocks (no transfers yet).
    pub fn run(&mut self) {
        self.s.copy_failed = false;
        let Some(&entry) = self.cfg.rpo().first() else { return };
        let term = &self.s.term;
        self.s.loops.compute_with(self.func, self.cfg, self.dom, |block| term[block].edges());
        self.analyse();
        crate::purity::condition_blocks_with(self.func, &mut self.s.cond_blocks, &mut self.s.escaped);
        self.s.cond_blocks_valid = true;
        self.merge_conditions();
        if self.opts.tail_copies {
            self.find_tails();
        }
        self.analyse_subtrees();
        self.loop_tails();
        self.exit_levels();
        if !self.s.loops.is_empty() {
            self.exit_order();
            self.enclosing_switches();
        }
        self.place_blocks();
        self.s.loop_continue = None;
        self.s.break_to = None;
        self.out.root = self.emit_scope(entry, Scope::Root, 0, Block::NONE);
    }

    /// The plain list of the reachable blocks in reverse postorder: the fallback for functions
    /// over the size limit.
    pub fn run_flat(&mut self) {
        let term = &self.s.term;
        self.s.loops.compute_with(self.func, self.cfg, self.dom, |block| term[block].edges());
        self.s.cond_blocks_valid = false;
        self.out.flat = true;
        let mut list = ListBuilder::new();
        for &block in self.cfg.rpo() {
            let node = self.emit_flat_node(block);
            list.push(self.out, node);
        }
        self.out.root = list.first;
    }

    /// Lists the blocks the entry does not reach, one flat node each.
    pub fn emit_unreachable(&mut self) {
        if self.cfg.rpo().len() == self.func.num_live_blocks() {
            return;
        }
        let mut list = ListBuilder::new();
        for block in self.func.blocks() {
            if !self.cfg.is_reachable(block) {
                let node = self.emit_flat_node(block);
                list.push(self.out, node);
            }
        }
        self.out.unreachable = list.first;
    }

    // ---- 1. per-block facts ----

    fn analyse(&mut self) {
        let (func, cfg, dom) = (self.func, self.cfg, self.dom);
        let s = &mut *self.s;
        let n = func.num_blocks();
        s.info.reset(n, Info::DEFAULT);
        s.cs.reset(n, CondState::DEFAULT);
        s.counts.reset(n, 0);
        s.switch_pred.reset(n, Block::NONE);
        s.group_of.reset(n, u32::MAX);
        s.cand_first.reset(s.loops.len(), Block::NONE);
        s.after.reset(s.loops.len(), (0, 0));
        s.loop_low.reset(s.loops.len(), u32::MAX);
        s.loop_exits.reset(s.loops.len(), TailSet::EMPTY);
        s.tail.reset(s.loops.len(), Block::NONE);
        s.after_pool.clear();
        s.fol_pool.clear();
        s.sinks.clear();
        s.region_loops.clear();
        s.work.clear();
        s.deferred.clear();
        // Edges from blocks the entry does not reach are gotos from the unreachable list: they
        // do not count as ways into a block.
        let all_reachable = cfg.rpo().len() == func.num_live_blocks();
        for (index, &block) in cfg.rpo().iter().enumerate() {
            let back = s.loops.headed_by(block).map_or(0, |l| s.loops.back_edges(l).len());
            let preds = cfg.preds(block);
            let entering = if all_reachable {
                preds.len()
            } else {
                preds.iter().filter(|&&p| cfg.is_reachable(p)).count()
            };
            let depth = dom.idom(block).map_or(0, |d| s.info[d].depth + 1);
            let info = &mut s.info[block];
            info.rpo = index as u32;
            info.fwd_in = (entering - back) as u32;
            info.depth = depth;
        }
    }

    /// Per-block facts over the dominator tree (subtree sizes and the edges that leave
    /// subtrees) and per loop (its exits). After `find_tails`: an edge into a copyable tail
    /// enters the source's own copy.
    fn analyse_subtrees(&mut self) {
        let (func, cfg, dom) = (self.func, self.cfg, self.dom);
        let s = &mut *self.s;
        for &block in cfg.rpo().iter().rev() {
            let mut own = u32::MAX;
            for edge in s.term[block].edges() {
                let target = func.edge_target(edge);
                // The deepest dominator of `block` that also dominates the target: the target
                // itself for a back edge (only an edge that goes backwards can be one), the
                // block itself for a tail it gets its own copy of.
                let backwards = s.info[target].rpo <= s.info[block].rpo;
                let meet = if s.info[target].copyable {
                    Some(block)
                } else if backwards && dom.dominates(target, block, cfg) {
                    Some(target)
                } else {
                    dom.idom(target)
                };
                own = own.min(meet.map_or(0, |m| s.info[m].depth));
            }
            if let Some(loop_) = s.loops.innermost(block) {
                s.loop_low[loop_] = s.loop_low[loop_].min(own);
                for edge in s.term[block].edges() {
                    let target = func.edge_target(edge);
                    if !s.loops.contains(loop_, target) && !s.info[target].copyable {
                        s.loop_exits[loop_].add(target);
                    }
                }
            }
            let low = s.info[block].low.min(own);
            s.info[block].low = low;
            if let Some(parent) = dom.idom(block) {
                let size = s.info[block].size;
                let up = &mut s.info[parent];
                up.size += size;
                up.low = up.low.min(low);
            }
        }
        // Loop ids are a preorder: children come after their parent.
        for loop_ in s.loops.loops().rev() {
            if let Some(parent) = s.loops.parent(loop_) {
                s.loop_low[parent] = s.loop_low[parent].min(s.loop_low[loop_]);
                let inner = s.loop_exits[loop_];
                s.loop_exits[parent].many |= inner.many;
                for target in inner.blocks {
                    if target.is_some() && !s.loops.contains(parent, target) {
                        s.loop_exits[parent].add(target);
                    }
                }
            }
        }
    }

    /// Finds the copyable tails. A *tail* is a block that ends the function (`Return`,
    /// `TailCall`, `Trap`, `Unreachable`, `IndirectJump`), or a block that jumps to a tail,
    /// within `TAIL_BLOCKS`, `TAIL_EFFECTS` and `TAIL_INSTS`. A tail entered by two or more
    /// edges is *copyable*: a place that cannot fall into it gets a copy of it (emission
    /// decides, within a budget) instead of a jump. Nothing a tail executes leads anywhere but
    /// to the end of the function, so its copies change no other block's dominators, and the
    /// analyses treat an edge into it as entering a copy of the source's own.
    fn find_tails(&mut self) {
        let (func, cfg) = (self.func, self.cfg);
        let s = &mut *self.s;
        // Successors first: a jump block's tail continues its target's, a test's both of its
        // outcomes'.
        for &block in cfg.rpo().iter().rev() {
            let term = s.term[block];
            let info = s.info[block];
            let mut next = [Block::NONE; 2];
            match term.op {
                Some(Op::Return | Op::TailCall | Op::Trap | Op::Unreachable | Op::IndirectJump) => {}
                Some(Op::Jump) => match term.jump_edge() {
                    Some(edge) => next[0] = func.edge_target(edge),
                    None => continue,
                },
                Some(Op::Branch) if !s.no_branching && info.operand_of.is_none() => {
                    let state = s.cs[block];
                    if state.out[0] == state.out[1] {
                        continue;
                    }
                    next = state.out;
                }
                _ => continue,
            }
            let (mut blocks, mut effects, mut insts) = (1, 0, 0);
            let mut tests = term.op == Some(Op::Branch);
            let mut fits = true;
            for (side, &after) in next.iter().enumerate() {
                let Some(after) = after.expand() else { continue };
                let after = s.info[after];
                // Where a copy leads must be the same in every copy: to the blocks copied with it
                // (entered only from it) or to copies of their own.
                let entered = if term.op == Some(Op::Branch) { s.cs[block].n[side] } else { 1 };
                fits &= after.tail_blocks != 0
                    && after.rpo > info.rpo
                    && (after.fwd_in == entered || after.copyable);
                blocks += u32::from(after.tail_blocks);
                tests |= after.tail_tests;
                effects += u32::from(after.tail_effects);
                insts += u32::from(after.tail_insts);
            }
            if !fits {
                continue;
            }
            // The block and the operands of its condition.
            let mut member = block;
            loop {
                for inst in func.block_insts(member) {
                    let op = func.op(inst);
                    if op == Op::Param || op.is_terminator() {
                        continue;
                    }
                    insts += 1;
                    effects += match op {
                        Op::Store => 1,
                        Op::Load => 0,
                        _ if func.is_removable_when_unused(inst) => 0,
                        _ => 1,
                    };
                }
                let operand = if member == block { s.cs[block].op_first } else { s.info[member].op_next };
                match operand.expand() {
                    Some(operand) => {
                        member = operand;
                        blocks += 1;
                    }
                    None => break,
                }
            }
            let max_effects = if tests { 0 } else { TAIL_EFFECTS };
            if blocks <= TAIL_BLOCKS && effects <= max_effects && insts <= TAIL_INSTS {
                let info = &mut s.info[block];
                info.tail_tests = tests;
                info.tail_blocks = blocks as u8;
                info.tail_effects = effects as u8;
                info.tail_insts = insts as u16;
                info.copyable = info.fwd_in >= 2;
            }
        }
        // Predecessors first: a block entered only from a block that may be copied is copied
        // with it.
        for &block in cfg.rpo() {
            let info = &mut s.info[block];
            info.in_copy |= info.copyable;
            if !info.in_copy {
                continue;
            }
            if let Some(edge) = s.term[block].jump_edge() {
                let next = &mut s.info[func.edge_target(edge)];
                next.in_copy |= next.tail_blocks != 0 && next.fwd_in == 1;
            } else if s.term[block].op == Some(Op::Branch) && s.info[block].tail_blocks != 0 {
                let state = s.cs[block];
                for side in 0..2 {
                    let next = &mut s.info[state.out[side]];
                    next.in_copy |= next.fwd_in == state.n[side];
                }
            }
        }
        s.copy_budget = cfg.rpo().len() as u32;
    }

    fn is_copyable(&self, block: Block) -> bool {
        self.s.info.get(block).is_some_and(|info| info.copyable)
    }

    /// Whether a place that would otherwise jump to `block` gets a copy of it: a copyable tail,
    /// within the function's budget (a tail that has no place of its own gets its first
    /// occurrence for free). Takes the copy from the budget.
    fn take_copy(&mut self, block: Block) -> bool {
        let Some(info) = self.s.info.get(block) else { return false };
        if !info.copyable {
            return false;
        }
        if info.place == Place::Copy && self.out.block_node[block].is_none() {
            return true;
        }
        let cost = u32::from(info.tail_blocks);
        if cost > self.s.copy_budget {
            return false;
        }
        self.s.copy_budget -= cost;
        true
    }

    // ---- 2. short-circuit conditions ----

    fn merge_conditions(&mut self) {
        let rpo = self.cfg.rpo();
        for &block in rpo.iter().rev() {
            let Some((taken, not_taken)) = self.s.term[block].branch_edges() else { continue };
            let cond = self.out.conds.push(Cond::Leaf { block, negated: false });
            let mut state = CondState {
                cond,
                out: [self.func.edge_target(taken), self.func.edge_target(not_taken)],
                edge: [taken, not_taken],
                n: [1, 1],
                depth: 1,
                op_first: Block::NONE,
                op_last: Block::NONE,
            };
            if self.opts.short_circuit {
                while let Some(merged) =
                    self.absorb(block, &state, 0).or_else(|| self.absorb(block, &state, 1))
                {
                    state = merged;
                }
            }
            self.s.cs[block] = state;
        }
    }

    /// Folds the block that outcome `side` of `head`'s condition leads to into that condition,
    /// when the block is only a test and shares its other exit with `head`.
    fn absorb(&mut self, head: Block, state: &CondState, side: usize) -> Option<CondState> {
        let func = self.func;
        let operand = state.out[side];
        let shared = state.out[1 - side];
        if operand == shared || operand == head {
            return None;
        }
        let info = self.s.info[operand];
        // Executed exactly when the condition so far has outcome `side`: every edge into the
        // block is one of that outcome's edges.
        if info.rpo == UNREACHABLE
            || info.rpo <= self.s.info[head].rpo
            || info.operand_of.is_some()
            || !self.s.cond_blocks.contains(operand)
            || func.num_params(operand) != 0
            || self.cfg.preds(operand).len() as u32 != state.n[side]
        {
            return None;
        }
        let inner = self.s.cs[operand];
        if inner.out[0] == inner.out[1] {
            return None;
        }
        let to_shared = if inner.out[0] == shared {
            0
        } else if inner.out[1] == shared {
            1
        } else {
            return None;
        };
        // One transfer will stand for all edges into the shared target: same copies required.
        if func.edge_args(inner.edge[to_shared]) != func.edge_args(state.edge[1 - side]) {
            return None;
        }
        let onward = 1 - to_shared;
        // The operand's condition enters negated when its onward (`&&`) or shared (`||`)
        // outcome is "false"; `negate` wraps a compound condition in a `Not`, one level more.
        let negated = if side == 0 { onward == 1 } else { to_shared == 1 };
        let wraps = negated && matches!(self.out.conds[inner.cond], Cond::And(..) | Cond::Or(..));
        let depth = state.depth.max(inner.depth + u8::from(wraps)) + 1;
        if depth > MAX_COND_DEPTH {
            return None;
        }
        let mut merged = *state;
        merged.depth = depth;
        if side == 0 {
            // true -> operand: `head && operand-goes-onward`.
            let second = if onward == 0 { inner.cond } else { self.negate(inner.cond) };
            merged.cond = self.out.conds.push(Cond::And(state.cond, second));
            merged.out[0] = inner.out[onward];
            merged.edge[0] = inner.edge[onward];
            merged.n[0] = inner.n[onward];
            merged.n[1] += inner.n[to_shared];
        } else {
            // false -> operand: `head || operand-goes-to-shared`.
            let second = if to_shared == 0 { inner.cond } else { self.negate(inner.cond) };
            merged.cond = self.out.conds.push(Cond::Or(state.cond, second));
            merged.out[1] = inner.out[onward];
            merged.edge[1] = inner.edge[onward];
            merged.n[1] = inner.n[onward];
            merged.n[0] += inner.n[to_shared];
        }
        // The operand and the operands it had absorbed join this condition's chain.
        let s = &mut *self.s;
        s.info[operand].operand_of = head;
        s.info[operand].place = Place::Operand;
        s.info[operand].op_next = inner.op_first;
        let last = inner.op_last.expand().unwrap_or(operand);
        match merged.op_last.expand() {
            Some(tail) => s.info[tail].op_next = operand,
            None => merged.op_first = operand,
        }
        merged.op_last = last;
        Some(merged)
    }

    fn negate(&mut self, cond: CondId) -> CondId {
        match self.out.conds[cond] {
            Cond::Leaf { block, negated } => self.out.conds.push(Cond::Leaf { block, negated: !negated }),
            Cond::Not(inner) => inner,
            Cond::And(..) | Cond::Or(..) => self.out.conds.push(Cond::Not(cond)),
        }
    }

    // ---- 3. placement ----

    /// A loop whose back edges all leave one block (other than the header) gets that block as
    /// the last node of its body, wherever its dominator is: every path that repeats the loop
    /// ends there, so jumps to it from anywhere in the body are the loop's `continue`s. This
    /// is the step of a `for` and the test of a `do-while`.
    fn loop_tails(&mut self) {
        for loop_ in self.s.loops.loops() {
            let latches = self.s.loops.latches(loop_);
            let Some(tail) = latches.first().map(|&latch| self.s.cond_head_of(latch)) else { continue };
            if latches.iter().all(|&latch| self.s.cond_head_of(latch) == tail)
                && tail != self.s.loops.header(loop_)
                && self.s.loops.innermost(tail) == Some(loop_)
            {
                self.s.info[tail].place = Place::LoopTail;
                self.s.tail[loop_] = tail;
            }
        }
    }

    /// The loop directly around `block`, not counting the loop it heads.
    fn loop_around(&self, block: Block) -> Option<LoopId> {
        let inner = self.s.loops.innermost(block)?;
        if self.s.loops.header(inner) == block { self.s.loops.parent(inner) } else { Some(inner) }
    }

    /// Finds the blocks that sit just outside a loop their dominator is in (the roots of the
    /// code a loop exits to) and, for each, the outermost such loop: the loop it may follow.
    fn exit_levels(&mut self) {
        if self.s.loops.is_empty() {
            return;
        }
        let rpo = self.cfg.rpo();
        // Bucket by the innermost loop of the dominator.
        for &block in rpo.iter().skip(1).rev() {
            let Some(dominator) = self.dom.idom(block) else { continue };
            let Some(inner) = self.s.loops.innermost(dominator) else { continue };
            if self.loop_around(block) == Some(inner) {
                continue;
            }
            self.s.info[block].cand_next = self.s.cand_first[inner];
            self.s.cand_first[inner] = block;
        }
        // Loop ids are a preorder, so `path[d]` is the ancestor at depth `d` of the loop visited.
        self.s.path.clear();
        for loop_ in self.s.loops.loops() {
            let depth = self.s.loops.depth(loop_) as usize;
            if self.s.path.len() <= depth {
                self.s.path.resize(depth + 1, LoopId::NONE);
            }
            self.s.path[depth] = loop_;
            let mut next = core::mem::replace(&mut self.s.cand_first[loop_], Block::NONE);
            while let Some(block) = next.expand() {
                next = core::mem::replace(&mut self.s.info[block].cand_next, Block::NONE);
                let depth = self.loop_around(block).map_or(0, |l| self.s.loops.depth(l)) as usize + 1;
                self.s.info[block].level = self.s.path.get(depth).copied().unwrap_or(LoopId::NONE);
            }
        }
    }

    /// Marks the loop-exit candidates that lead into another candidate of the same loop. Such
    /// a block is not the follow: the other one would be entered from after the loop.
    fn exit_order(&mut self) {
        for &block in self.cfg.rpo() {
            let Some(level) = self.s.info[block].level.expand() else { continue };
            for &pred in self.cfg.preds(block) {
                if self.s.info[pred].rpo == UNREACHABLE || self.s.loops.contains(level, pred) {
                    continue;
                }
                // The exit candidate above `pred` in the dominator tree.
                let mut above = pred;
                for _ in 0..CASE_CLIMB_LIMIT {
                    if self.s.info[above].level == level || above == block {
                        break;
                    }
                    match self.dom.idom(above) {
                        Some(parent) => above = parent,
                        None => break,
                    }
                }
                if above != block && self.s.info[above].level == level {
                    self.s.info[above].leads_on = true;
                }
            }
        }
    }

    /// Finds, for each block, the innermost switch with a case that the block's dominators put
    /// it in. Only the follow choice reads this, to tell a `break` C can print from one it
    /// cannot.
    fn enclosing_switches(&mut self) {
        for &block in self.cfg.rpo() {
            let Some(dominator) = self.dom.idom(block) else { continue };
            let is_switch = self.s.term[dominator].op == Some(Op::Switch);
            let from_switch = || self.cfg.preds(block).iter().filter(|&&p| p == dominator).count() as u32;
            // A switch whose edges all go to one block is not expected to keep it as a case.
            let entries = if is_switch { from_switch() } else { 0 };
            let in_case = entries != 0
                && entries == self.s.info[block].fwd_in
                && (entries as usize) < self.s.term[dominator].edges().len();
            self.s.info[block].switch = if in_case { dominator } else { self.s.info[dominator].switch };
        }
    }

    /// The loop whose body directly holds the edges of `block`, as far as placement is decided:
    /// blocks not placed yet (the exit candidates of the loop being decided) count as staying
    /// with their dominator. [`LoopId::NONE`] when no loop holds it, or when it is not known.
    fn lexical_loop(&mut self, block: Block) -> LoopId {
        let mut path = core::mem::take(&mut self.s.path_blocks);
        path.clear();
        let mut at = block;
        // After a jump to the header of the loop a block follows: the body that holds the loop.
        let mut around_loop = false;
        let mut settled = true;
        let mut result = LoopId::NONE;
        for step in 0.. {
            let info = self.s.info[at];
            if !around_loop {
                if info.home_known {
                    result = info.home;
                    break;
                }
                if let Some(own) = self.s.loops.headed_by(at) {
                    result = own;
                    break;
                }
                path.push(at);
            }
            around_loop = false;
            let next = match info.place {
                Place::AfterLoop => {
                    around_loop = true;
                    Some(self.s.loops.header(info.level))
                }
                Place::Deferred => None,
                Place::LoopTail => {
                    result = self.s.loops.innermost(at).unwrap_or(LoopId::NONE);
                    break;
                }
                Place::Unset if info.level.is_some() => {
                    settled = false;
                    self.dom.idom(at)
                }
                _ => self.dom.idom(at),
            };
            match next {
                Some(next) if step < CASE_CLIMB_LIMIT => at = next,
                Some(_) => {
                    settled = false;
                    break;
                }
                None => break,
            }
        }
        if settled {
            for &on_path in &path {
                let info = &mut self.s.info[on_path];
                info.home = result;
                info.home_known = true;
            }
        }
        self.s.path_blocks = path;
        result
    }

    fn place_blocks(&mut self) {
        let rpo = self.cfg.rpo();
        for &block in rpo.iter().rev() {
            if self.s.info[block].operand_of.is_some() {
                continue;
            }
            self.place_children(block);
            if let Some(loop_) = self.s.loops.headed_by(block) {
                self.choose_follow(block, loop_);
            }
        }
        let info = &self.s.info;
        self.s.sinks.sort_unstable_by_key(|&block| info[block].rpo);
    }

    /// Whether one arm (or the cases) of `head` could own `child` as its body: every forward
    /// edge into the child comes from that arm.
    fn arm_owns(&self, head: Block, term: Option<Op>, child: Block) -> bool {
        let fwd_in = self.s.info[child].fwd_in;
        match term {
            Some(Op::Branch) => {
                let state = &self.s.cs[head];
                (0..2).any(|side| {
                    state.out[side] == child && state.out[1 - side] != child && state.n[side] == fwd_in
                })
            }
            Some(Op::Switch) => self.s.counts[child] != 0 && self.s.counts[child] == fwd_in,
            _ => false,
        }
    }

    /// The tails of an arm of `head` that leads to `target`.
    fn arm_tails(&self, head: Block, target: Block) -> TailSet {
        let info = &self.s.info[target];
        let mut tails = TailSet::EMPTY;
        if info.place == Place::Copy {
            // The arm's own copy of a tail, which ends the function.
            return tails;
        }
        let forward = info.rpo != UNREACHABLE && info.rpo > self.s.info[head].rpo;
        if forward && matches!(info.place, Place::Arm | Place::CaseFall) {
            return info.tails;
        }
        tails.add(target);
        if forward && info.place == Place::Unset && info.ownable {
            // A loop-exit candidate: it becomes the arm's body or the follow of the loop.
            tails.union(info.tails);
        }
        tails
    }

    /// Where control may go when the node of `head` (with the arms it owns) completes.
    fn node_tails(&self, head: Block, term: Option<Op>) -> TailSet {
        let mut tails = TailSet::EMPTY;
        match term {
            Some(Op::Jump) => {
                for edge in self.s.term[head].edges() {
                    let target = self.func.edge_target(edge);
                    if self.s.info[target].place != Place::Copy {
                        tails.add(target);
                    }
                }
            }
            Some(Op::Branch) => {
                let state = self.s.cs[head];
                tails.union(self.arm_tails(head, state.out[0]));
                tails.union(self.arm_tails(head, state.out[1]));
            }
            Some(Op::Switch) => {
                for edge in self.s.term[head].edges() {
                    if tails.many {
                        break;
                    }
                    tails.union(self.arm_tails(head, self.func.edge_target(edge)));
                }
                // A case that falls into the next one does not complete there.
                for slot in &mut tails.blocks {
                    let is_case = self.s.info.get(*slot).is_some_and(|info| info.place == Place::CaseFall)
                        && self.s.switch_pred[*slot] == head;
                    if is_case {
                        *slot = Block::NONE;
                    }
                }
            }
            _ => {}
        }
        tails
    }

    /// Decides the placement of the blocks `head` (and the operands of its condition)
    /// immediately dominates, and the list of nodes that follow `head`'s node.
    fn place_children(&mut self, head: Block) {
        let func = self.func;
        let term = self.s.term[head].op;

        // The children, in reverse postorder.
        let mut kids = core::mem::take(&mut self.s.kids);
        kids.clear();
        let mut member = head;
        let mut members = 0;
        loop {
            // A copied tail is placed where it is entered, not by its dominator.
            kids.extend(self.dom.children(member).iter().filter(|&&c| {
                let info = &self.s.info[c];
                info.operand_of.is_none() && info.place != Place::Copy
            }));
            members += 1;
            let next = if member == head { self.s.cs[head].op_first } else { self.s.info[member].op_next };
            match next.expand() {
                Some(operand) => member = operand,
                None => break,
            }
        }
        if members > 1 {
            let info = &self.s.info;
            kids.sort_unstable_by_key(|&c| info[c].rpo);
        }
        if term == Some(Op::Switch) {
            for edge in self.s.term[head].edges() {
                let target = func.edge_target(edge);
                self.s.counts[target] += 1;
                self.s.switch_pred[target] = head;
            }
        }

        // Arms and case bodies.
        for &child in &kids {
            if self.s.info[child].place == Place::LoopTail {
                continue;
            }
            let owned = self.arm_owns(head, term, child);
            if self.s.info[child].level.is_some() {
                self.s.info[child].ownable = owned;
            } else if owned {
                self.s.info[child].place = Place::Arm;
            }
        }
        let mut node_tails = self.node_tails(head, term);
        if term == Some(Op::Switch) {
            self.place_fallthrough_cases(head, &kids);
            node_tails = self.node_tails(head, term);
        }

        // Followers: first the children that lead on, then at most one that does not.
        let fol_start = self.s.fol_pool.len();
        let mut last = Block::NONE;
        for &child in &kids {
            let info = &mut self.s.info[child];
            if info.place == Place::Unset && info.level.is_none() && !(info.is_sink() && info.fwd_in >= 2) {
                info.place = Place::Follower;
                self.s.fol_pool.push(child);
                last = child;
            }
        }
        let before_sink = last.expand().map_or(node_tails, |b| self.s.info[b].tails);
        let last_rpo = last.expand().map_or(0, |b| self.s.info[b].rpo);
        let mut kept = false;
        // A copyable sink in the place after the node would take it from a join the node also
        // completes into: then it is better copied.
        let other_join =
            before_sink.many || before_sink.blocks.iter().any(|&b| b.is_some() && !self.s.info[b].copyable);
        for &child in &kids {
            let info = &mut self.s.info[child];
            if info.place != Place::Unset || info.level.is_some() {
                continue;
            }
            let keep = !(info.copyable && other_join);
            if !kept && keep && before_sink.may_contain(child) && info.rpo > last_rpo {
                kept = true;
                info.place = Place::Follower;
                self.s.fol_pool.push(child);
                last = child;
            } else if info.copyable {
                // Rather than at the end of the function, behind a label: where it is entered.
                info.place = Place::Copy;
            } else {
                info.place = Place::Deferred;
                self.s.sinks.push(child);
            }
        }

        // Children outside a loop that `head` is in compete to be the loop's follow. A join of
        // this node's arms follows the node unless it wins.
        let mut tails_if_hoisted = None;
        for &child in &kids {
            let info = self.s.info[child];
            let Some(level) = info.level.expand() else { continue };
            if info.place == Place::LoopTail {
                continue;
            }
            if info.fwd_in >= 2
                && !info.ownable
                && self.s.fol_pool.len() == fol_start
                && node_tails.may_contain(child)
            {
                self.s.info[child].place = Place::Follower;
                self.s.info[child].natural = true;
                self.s.fol_pool.push(child);
                last = child;
                tails_if_hoisted = Some(node_tails);
            }
            self.s.info[child].cand_next = self.s.cand_first[level];
            self.s.cand_first[level] = child;
        }

        if term == Some(Op::Switch) {
            for edge in self.s.term[head].edges() {
                self.s.counts[func.edge_target(edge)] = 0;
            }
        }
        let mut tails = last.expand().map_or(node_tails, |b| self.s.info[b].tails);
        if let Some(other) = tails_if_hoisted {
            tails.union(other);
        }
        let info = &mut self.s.info[head];
        info.fol_start = fol_start as u32;
        info.fol_len = (self.s.fol_pool.len() - fol_start) as u32;
        info.tails = tails;
        self.s.kids = kids;
    }

    /// Finds the case targets of the switch `head` that are entered from one other case as well
    /// and makes each the case that one falls into. The last of them may instead be where
    /// every case ends up: then it follows the switch.
    fn place_fallthrough_cases(&mut self, head: Block, kids: &[Block]) {
        let mut last = Block::NONE;
        for &child in kids {
            let info = self.s.info[child];
            if info.place == Place::Unset && !info.ownable {
                let from = self.case_before(head, child);
                self.s.info[child].case_from = from;
                if from.is_some() {
                    last = child;
                }
            }
        }
        let Some(last) = last.expand() else { return };

        // Does a case lead to a block other than `last` that it can only reach by falling out
        // of the switch? Not counted: other cases, and the continue target of a loop.
        let head_rpo = self.s.info[head].rpo;
        let mut elsewhere = false;
        let mut seen = 0;
        for edge in self.s.term[head].edges() {
            let target = self.func.edge_target(edge);
            if target == last {
                continue;
            }
            let info = &self.s.info[target];
            let is_case = info.rpo != UNREACHABLE
                && info.rpo > head_rpo
                && (matches!(info.place, Place::Arm | Place::Copy)
                    || (info.place == Place::Unset && info.ownable)
                    || info.case_from.is_some());
            let leads = if is_case { info.tails } else { TailSet::EMPTY };
            let direct = if is_case { Block::NONE } else { target };
            elsewhere |= leads.many;
            for to in leads.blocks.into_iter().chain([direct]) {
                let Some(info) = self.s.info.get(to) else { continue };
                let is_other_case = self.s.switch_pred[to] == head
                    && (matches!(info.place, Place::Arm | Place::Copy)
                        || (info.place == Place::Unset && info.ownable)
                        || info.case_from.is_some());
                let is_continue = info.rpo <= head_rpo || info.place == Place::LoopTail;
                elsewhere |= to != last && !is_other_case && !is_continue;
            }
            // Bounded: a case target is examined once however many values share it.
            seen += 1;
            if elsewhere || seen > 4 * kids.len() + 16 {
                break;
            }
        }

        for &child in kids {
            let from = self.s.info[child].case_from;
            // The last one is the join after the switch when nothing else needs that place,
            // unless it only returns and is entered from the end of the other case alone.
            let info = &self.s.info[child];
            let only_falls = info.is_sink() && info.fwd_in - self.s.counts[child] == 1;
            let is_join = child == last && !elsewhere && !only_falls;
            if from.is_none() || is_join {
                continue;
            }
            let previous = &mut self.s.info[from];
            // The previous case: a case body, or a loop exit that will be one unless it becomes
            // the loop's follow.
            let is_case = matches!(previous.place, Place::Arm | Place::CaseFall)
                || (previous.place == Place::Unset && previous.level.is_some() && previous.ownable);
            if !is_case || previous.case_next.is_some() {
                continue;
            }
            previous.case_next = child;
            let info = &mut self.s.info[child];
            if info.level.is_some() {
                // A loop exit: decided with the loop's follow.
                info.ownable = true;
                info.falls_in = true;
            } else {
                info.place = Place::CaseFall;
            }
        }
    }

    /// For `child`, a case target of the switch `head` that also has other predecessors: the
    /// case target of `head` whose blocks all those predecessors are, if there is one. The
    /// child must take no block arguments, so that falling into it needs no copies.
    fn case_before(&self, head: Block, child: Block) -> Block {
        if self.s.counts[child] == 0 || self.func.num_params(child) != 0 {
            return Block::NONE;
        }
        let mut from = Block::NONE;
        for &pred in self.cfg.preds(child) {
            if pred == head || self.dom.dominates(child, pred, self.cfg) {
                continue;
            }
            if !self.cfg.is_reachable(pred) {
                return Block::NONE;
            }
            if from.is_none() {
                // The child of `head` above this predecessor in the dominator tree.
                let mut top = pred;
                let mut steps = 0;
                loop {
                    match self.dom.idom(top) {
                        Some(parent) if self.s.cond_head_of(parent) == head => break,
                        Some(parent) if steps < CASE_CLIMB_LIMIT => {
                            top = parent;
                            steps += 1;
                        }
                        _ => return Block::NONE,
                    }
                }
                from = top;
            } else if !self.dom.dominates(from, pred, self.cfg) {
                return Block::NONE;
            }
        }
        from
    }

    /// Whether the header's test or the single latch's test of `loop_` has `block` as an exit.
    fn is_test_exit(&self, loop_: LoopId, header: Block, block: Block) -> bool {
        let tests = |head: Block| {
            let state = &self.s.cs[head];
            if state.cond.is_some() {
                state.out[0] == block || state.out[1] == block
            } else {
                self.s.switch_pred[block] == head
            }
        };
        if tests(header) {
            return true;
        }
        let latches = self.s.loops.latches(loop_);
        match latches.first().map(|&latch| self.s.cond_head_of(latch)) {
            Some(head) if latches.iter().all(|&l| self.s.cond_head_of(l) == head) => tests(head),
            _ => false,
        }
    }

    /// Whether a jump from `pred` out of `loop_` can be a plain `break`: `pred` is in the loop
    /// but in no inner loop and in no switch of the loop.
    fn breaks_plainly(&mut self, pred: Block, loop_: LoopId) -> bool {
        let info = self.s.info[pred];
        if info.rpo == UNREACHABLE || self.lexical_loop(pred) != loop_ {
            return false;
        }
        let is_switch = self.s.term[pred].op == Some(Op::Switch);
        !is_switch && info.switch.expand().is_none_or(|head| self.lexical_loop(head) != loop_)
    }

    /// Chooses the follow of the loop headed by `header` among its exit candidates and places
    /// the others.
    fn choose_follow(&mut self, header: Block, loop_: LoopId) {
        let mut cands = core::mem::take(&mut self.s.tmp);
        cands.clear();
        let mut next = self.s.cand_first[loop_];
        while let Some(block) = next.expand() {
            cands.push(block);
            next = self.s.info[block].cand_next;
        }
        {
            let info = &self.s.info;
            cands.sort_unstable_by_key(|&c| info[c].rpo);
        }

        // What a candidate gains as the follow: its in-edges that become plain `break`s, when
        // it would otherwise be reached by gotos. A candidate that can stay where it is (an arm
        // body, or the join of its dominator's arms) gains nothing and loses the in-edges that
        // cannot be a plain `break`: those from an inner loop or from inside a switch. Ties go
        // to the exit of the loop's own test, a join, the larger continuation, the later block.
        let mut best: Option<(FollowKey, Block)> = None;
        for &cand in &cands {
            let info = self.s.info[cand];
            if info.leads_on {
                continue;
            }
            let mut plain = 0;
            for index in 0..self.cfg.preds(cand).len() {
                plain += i32::from(self.breaks_plainly(self.cfg.preds(cand)[index], loop_));
            }
            let gain = if info.ownable || info.natural { plain - info.fwd_in as i32 } else { plain };
            let test_exit = self.is_test_exit(loop_, header, cand);
            let gains = if info.copyable { (0, gain) } else { (gain, 0) };
            let key = (gains.0, gains.1, test_exit, info.natural, !info.is_sink(), info.size, info.rpo);
            if best.is_none_or(|(best_key, _)| key > best_key) {
                best = Some((key, cand));
            }
        }
        // Without a gain the loop gets a follow only when that reads as the loop's exit, and
        // not when the loop also leaves to a block its header does not dominate: only a loop
        // with nothing after it can reach that block by `break`.
        let outer_exit = self.s.loop_low[loop_] < self.s.info[header].depth;
        let follow = best.and_then(|((gain, copy_gain, test_exit, natural, ..), cand)| {
            let reads_as_exit = test_exit || natural || !self.s.info[cand].is_sink();
            let gain = if self.s.info[cand].copyable { copy_gain } else { gain };
            (gain > 0 || (gain == 0 && !outer_exit && reads_as_exit)).then_some(cand)
        });

        let start = self.s.after_pool.len();
        if let Some(follow) = follow {
            if self.s.info[follow].natural {
                // It was provisionally the only follower of its dominator's node.
                let owner = self.dom.idom(follow).map(|d| self.s.cond_head_of(d));
                if let Some(owner) = owner {
                    self.s.info[owner].fol_len = 0;
                }
            }
            self.s.info[follow].place = Place::AfterLoop;
            self.s.after_pool.push(follow);
        }
        for &cand in &cands {
            if Some(cand) == follow || self.s.info[cand].natural {
                continue;
            }
            let info = &mut self.s.info[cand];
            if info.ownable {
                info.place = if info.falls_in { Place::CaseFall } else { Place::Arm };
            } else if info.copyable {
                info.place = Place::Copy;
            } else if info.is_sink() {
                info.place = Place::Deferred;
                self.s.sinks.push(cand);
            } else {
                info.place = Place::AfterLoop;
                self.s.after_pool.push(cand);
            }
        }
        let len = self.s.after_pool.len() - start;
        self.s.after[loop_] = (start as u32, len as u32);
        self.s.info[header].tails = match self.s.after_pool.last() {
            Some(&last) if len > 0 => self.s.info[last].tails,
            // Nothing follows the loop: it completes where its exits lead, through the
            // exit blocks that stay inside it.
            _ => {
                let exits = self.s.loop_exits[loop_];
                let mut tails = TailSet { many: exits.many, ..TailSet::EMPTY };
                for target in exits.blocks {
                    let Some(info) = self.s.info.get(target) else { continue };
                    let inside = matches!(info.place, Place::Arm | Place::CaseFall)
                        || (info.natural && info.place == Place::Follower);
                    if inside { tails.union(info.tails) } else { tails.add(target) }
                }
                tails
            }
        };
        self.s.tmp = cands;
    }

    // ---- 4. emission ----

    /// Emits the body that starts with `start` and returns its first node. `depth` is the
    /// nesting depth of the body's nodes, `cont_after` the block control reaches after it
    /// (a hint for the shape only).
    fn emit_scope(&mut self, start: Block, scope: Scope, depth: u32, cont_after: Block) -> NodeId {
        self.emit_scope_with_tail(start, scope, depth, cont_after, Block::NONE)
    }

    /// [`emit_scope`](Self::emit_scope) for a loop body that ends with the node of `tail`.
    fn emit_scope_with_tail(
        &mut self,
        start: Block,
        scope: Scope,
        depth: u32,
        mut cont_after: Block,
        mut tail: Block,
    ) -> NodeId {
        if tail.is_some() {
            core::mem::swap(&mut cont_after, &mut tail);
        }
        // From here `cont_after` is what follows the nodes being emitted, and `tail`, if any,
        // what follows the loop tail once that is emitted (the header).
        let base = self.s.work.len();
        let deferred_base = self.s.deferred.len();
        let mut list = ListBuilder::new();
        // The header of a loop body is emitted as itself, not as the loop again.
        self.s.work.push((start, scope == Scope::LoopBody));
        let mut sinks_done = scope != Scope::Root;
        loop {
            while self.s.work.len() > base {
                let Some((block, raw)) = self.s.work.pop() else { break };
                let header_of = if raw { None } else { self.s.loops.headed_by(block) };
                let Some(loop_) = header_of else {
                    self.emit_block(block, depth, base, cont_after, &mut list);
                    continue;
                };
                let (after_start, after_len) = self.s.after[loop_];
                for i in (after_start..after_start + after_len).rev() {
                    self.s.work.push((self.s.after_pool[i as usize], false));
                }
                let loop_tail = self.s.tail[loop_];
                if depth >= self.opts.max_depth {
                    // Too deep for another loop: its blocks stay here and its back edges
                    // become gotos.
                    if loop_tail.is_some() {
                        self.s.work.push((loop_tail, false));
                    }
                    self.emit_block(block, depth, base, cont_after, &mut list);
                    continue;
                }
                let index = self.out.loops.len() as u32;
                let node = self.out.push_node(Node::Loop { index, body: NodeId::NONE });
                self.out.loops.push(LoopInfo {
                    node,
                    header: block,
                    form: LoopForm::Endless,
                    continue_target: block,
                    step: Block::NONE,
                });
                self.s.region_loops.push(loop_);
                list.push(self.out, node);
                let continue_to = loop_tail.expand().unwrap_or(block);
                let outer = self.s.loop_continue.replace(continue_to);
                let follow = self.next_in_scope(base, cont_after);
                let outer_break = self.s.break_to.replace(follow);
                let body = self.emit_scope_with_tail(block, Scope::LoopBody, depth + 1, block, loop_tail);
                self.s.loop_continue = outer;
                self.s.break_to = outer_break;
                self.out.nodes[node] = Node::Loop { index, body };
            }
            if !sinks_done {
                sinks_done = true;
                for i in (0..self.s.sinks.len()).rev() {
                    self.s.work.push((self.s.sinks[i], false));
                }
                continue;
            }
            // Bodies that were too deep to nest end the enclosing loop body or the function.
            if scope != Scope::Arm && self.s.deferred.len() > deferred_base {
                for i in (deferred_base..self.s.deferred.len()).rev() {
                    let block = self.s.deferred[i];
                    // A copied tail needs one occurrence for the jumps to it, no more.
                    if !(self.s.info[block].place == Place::Copy && self.out.block_node[block].is_some()) {
                        self.s.work.push((block, false));
                    }
                }
                self.s.deferred.truncate(deferred_base);
                continue;
            }
            if tail.is_some() {
                // `cont_after` was the tail; after it comes the header again.
                self.s.work.push((cont_after, false));
                cont_after = core::mem::replace(&mut tail, Block::NONE);
                continue;
            }
            break;
        }
        list.first
    }

    /// The block the next node of the body under construction starts with.
    fn next_in_scope(&self, base: usize, cont_after: Block) -> Block {
        if self.s.work.len() > base { self.s.work.last().map_or(cont_after, |w| w.0) } else { cont_after }
    }

    fn emit_block(
        &mut self,
        block: Block,
        depth: u32,
        base: usize,
        cont_after: Block,
        list: &mut ListBuilder,
    ) {
        let info = self.s.info[block];
        for i in (info.fol_start..info.fol_start + info.fol_len).rev() {
            self.s.work.push((self.s.fol_pool[i as usize], false));
        }
        let cont = self.next_in_scope(base, cont_after);
        match self.s.term[block].op {
            Some(Op::Branch) => self.emit_if(block, depth, cont, list),
            Some(Op::Switch) => {
                let cont = self.followers_out_of_the_way(block, base, cont_after).unwrap_or(cont);
                self.emit_switch(block, depth, cont, false, list)
            }
            _ => {
                let node = self.out.push_node(Node::Block { block });
                if self.out.block_node[block].is_some() {
                    // Another occurrence of a copied tail (or of a block it leads to).
                    self.out.copy[node] = true;
                } else {
                    self.out.block_node[block] = node;
                }
                list.push(self.out, node);
                // A jump to a copyable tail that does not come next: its copy comes next. Within
                // a tail this is part of the copy being made, and the same in every copy.
                if let Some(edge) = self.s.term[block].jump_edge() {
                    let target = self.func.edge_target(edge);
                    let within = info.in_copy && self.is_copyable(target);
                    // Within a tail the jump must be the same in every copy: only a fallthrough.
                    let copy = if within { target != cont } else { !self.reached_plainly(target, cont) };
                    if copy && (within || self.take_copy(target)) {
                        self.s.work.push((target, false));
                    }
                }
            }
        }
    }

    /// The followers of a switch head take the place after the switch. When the cases jump to
    /// what comes after those followers more often than to the first of them, the followers
    /// make room: they move to the end of the enclosing loop body or of the function (where
    /// only jumps reach them, as before, apart from the cases that fell into the first), and
    /// the jumps to what comes after them become `break`s. Returns that block when they moved.
    fn followers_out_of_the_way(&mut self, head: Block, base: usize, cont_after: Block) -> Option<Block> {
        let count = self.s.info[head].fol_len as usize;
        let top = self.s.work.len();
        if count == 0 || top < base + count {
            return None;
        }
        let first = self.s.work[top - 1].0;
        let beyond = if top - count > base { self.s.work[top - count - 1].0 } else { cont_after };
        if beyond.is_none() || self.s.info[beyond].rpo == UNREACHABLE {
            return None;
        }
        // The last follower may fall into `beyond`; that would become a jump.
        let gain = self.case_exits(head, beyond) as i64 - self.case_exits(head, first) as i64 - 1;
        if gain <= 0 {
            return None;
        }
        // The first follower is on top; deferred bodies are emitted in the order they come.
        for _ in 0..count {
            if let Some((block, _)) = self.s.work.pop() {
                self.s.deferred.push(block);
            }
        }
        Some(beyond)
    }

    /// How many jumps from the switch `head` (one per case) and from inside its case bodies
    /// lead to `target`.
    fn case_exits(&self, head: Block, target: Block) -> u32 {
        let mut count = 0;
        let mut from_head = false;
        for &pred in self.cfg.preds(target) {
            if pred == head {
                count += u32::from(!from_head);
                from_head = true;
                continue;
            }
            // The child of `head` above `pred`: a case body, or something else.
            let mut at = pred;
            for _ in 0..CASE_CLIMB_LIMIT {
                match self.dom.idom(at) {
                    Some(parent) if parent == head => {
                        let info = &self.s.info[at];
                        count += u32::from(matches!(info.place, Place::Arm | Place::CaseFall));
                        break;
                    }
                    Some(parent) => at = parent,
                    None => break,
                }
            }
        }
        count
    }

    /// Whether a jump to `target` from where emission is needs no copy of it: control gets there
    /// by falling through (`cont`), or by a plain `break` or `continue`.
    fn reached_plainly(&self, target: Block, cont: Block) -> bool {
        target == cont || Some(target) == self.s.break_to || Some(target) == self.s.loop_continue
    }

    /// Makes sure that a copyable tail that has no place of its own occurs somewhere, for a
    /// jump to it from a place too deep for a copy: at the end of the enclosing loop body or of
    /// the function.
    fn defer_copy(&mut self, target: Block) {
        if self.s.info[target].place == Place::Copy {
            self.s.deferred.push(target);
        }
    }

    /// Whether the arm of `head` leading to `target` owns it as its body: the target was
    /// placed as an arm or case body, and by this node (a case that another case falls into
    /// also has edges from the blocks of that other case).
    fn owns(&self, head: Block, target: Block, places: &[Place]) -> bool {
        let info = &self.s.info[target];
        places.contains(&info.place)
            && self.dom.idom(target).is_some_and(|dominator| self.s.cond_head_of(dominator) == head)
    }

    fn emit_if(&mut self, head: Block, depth: u32, cont: Block, list: &mut ListBuilder) {
        let state = self.s.cs[head];
        let distinct = state.out[0] != state.out[1];
        let mut body = [0, 1].map(|side| distinct && self.owns(head, state.out[side], &[Place::Arm]));
        // In a test that may be copied every arm must lead the same way in every copy: only a
        // fallthrough or a body, so a copy of what it jumps to otherwise, whatever the budget.
        let within = self.s.info[head].in_copy;
        if within && depth >= self.opts.max_depth {
            self.s.copy_failed = true;
        }
        // An arm that would jump to a copyable tail gets a copy as its body.
        for side in 0..2 {
            let target = state.out[side];
            let plain = if within { target == cont } else { self.reached_plainly(target, cont) };
            if body[side] || plain || !self.is_copyable(target) {
                continue;
            }
            if depth >= self.opts.max_depth {
                self.defer_copy(target);
            } else if !distinct {
                if within || self.take_copy(target) {
                    self.s.work.push((target, false));
                }
                break;
            } else {
                body[side] = within || self.take_copy(target);
            }
        }
        // A guard: an arm that goes on to a copyable tail, which is what follows the `if`,
        // opposite a body of its own. The arm gets a copy of the tail (`if (c) return;`) and the
        // body follows the `if` instead of nesting in it.
        if distinct && depth < self.opts.max_depth {
            for side in 0..2 {
                let (target, other) = (state.out[side], state.out[1 - side]);
                let guard = !body[side]
                    && body[1 - side]
                    && target == cont
                    && self.is_copyable(target)
                    && self.s.info[other].size >= GUARDED_BODY;
                if guard && self.take_copy(target) {
                    body[side] = true;
                    break;
                }
            }
        }
        if depth >= self.opts.max_depth {
            for side in 0..2 {
                if core::mem::take(&mut body[side]) {
                    self.s.deferred.push(state.out[side]);
                }
            }
        }
        // An arm that cannot reach what follows the `if` lets the other arm's body follow the
        // `if` instead of nesting in an `else`.
        // The same when the arm is the loop's `continue` and the other body is more than one
        // block: `if (c) continue; rest` nests less than `if (!c) { rest }`.
        let may_complete = [0, 1].map(|side| {
            let target = state.out[side];
            if body[side] {
                self.s.info[target].tails.may_contain(cont)
            } else {
                let repeats =
                    Some(target) == self.s.loop_continue && self.s.info[state.out[1 - side]].size >= 2;
                cont.is_some() && target == cont && !repeats
            }
        });
        let hoist = match (body, may_complete) {
            ([true, true], [false, false]) => {
                let larger_then = self.s.info[state.out[0]].size > self.s.info[state.out[1]].size;
                Some(if larger_then { 0 } else { 1 })
            }
            ([_, true], [false, _]) => Some(1),
            ([true, _], [_, false]) => Some(0),
            _ => None,
        };
        let mut cont_inside = cont;
        if let Some(side) = hoist {
            body[side] = false;
            self.s.work.push((state.out[side], false));
            cont_inside = state.out[side];
        }

        let node = self.out.push_node(Node::If {
            head,
            cond: state.cond,
            then_body: NodeId::NONE,
            else_body: NodeId::NONE,
        });
        // Another occurrence of a test that is copied with a tail: a copy, condition included.
        let copy = self.out.block_node[head].is_some();
        self.out.copy[node] = copy;
        let mut member = head;
        while let Some(block) = member.expand() {
            if !copy {
                self.out.block_node[block] = node;
            }
            member = if block == head { state.op_first } else { self.s.info[block].op_next };
        }
        list.push(self.out, node);
        let mut bodies = [NodeId::NONE; 2];
        for side in 0..2 {
            if body[side] {
                bodies[side] = self.emit_scope(state.out[side], Scope::Arm, depth + 1, cont_inside);
            }
        }
        self.out.nodes[node] =
            Node::If { head, cond: state.cond, then_body: bodies[0], else_body: bodies[1] };
    }

    /// Emits the `switch` of `head`. With `flat`, no case owns a body.
    fn emit_switch(&mut self, head: Block, depth: u32, cont: Block, flat: bool, list: &mut ListBuilder) {
        let func = self.func;
        let term = self.s.term[head];
        let nest = !flat && depth < self.opts.max_depth;

        // Group the edges by target; edges to one target with different arguments get groups
        // of their own, and only the first group of a target can own it.
        self.s.groups.clear();
        self.s.edge_group.clear();
        for edge in term.edges() {
            let target = func.edge_target(edge);
            let known = self.s.group_of[target];
            let group = if known != u32::MAX
                && func.edge_args(self.s.groups[known as usize].rep) == func.edge_args(edge)
            {
                self.s.groups[known as usize].count += 1;
                known
            } else {
                let index = self.s.groups.len() as u32;
                let primary = known == u32::MAX;
                if primary {
                    self.s.group_of[target] = index;
                }
                let owned = !flat && primary && self.owns(head, target, &[Place::Arm, Place::CaseFall]);
                if owned && !nest {
                    self.s.deferred.push(target);
                }
                self.s.groups.push(Group {
                    target,
                    rep: edge,
                    count: 1,
                    body: owned && nest,
                    emitted: false,
                    falls: false,
                });
                index
            };
            self.s.edge_group.push(group);
        }

        // When a single case can reach what follows the switch, that code is better placed
        // after the switch than inside the case: its last top-level join (then the jumps to it
        // from inside the case are `break`s), or for a default case that breaks at most once
        // the whole body (`switch (x) { case 1: return a; } rest` rather than `default: rest`).
        let mut cont_inside = cont;
        if !flat {
            let reaches = |group: &Group| {
                if group.body {
                    let info = &self.s.info[group.target];
                    !info.is_sink() || info.tails.may_contain(cont)
                } else {
                    cont.is_some() && group.target == cont
                }
            };
            let mut live = self.s.groups.iter().enumerate().filter(|(_, group)| reaches(group));
            let single = match (live.next(), live.next()) {
                (Some((index, _)), None) => Some(index),
                (None, _) if self.s.groups.len() == 1 => Some(0),
                _ => None,
            };
            if let Some(index) = single {
                let group = self.s.groups[index];
                let info = self.s.info[group.target];
                let plain_body = group.body
                    && info.place == Place::Arm
                    && info.case_next.is_none()
                    && self.s.loops.headed_by(group.target).is_none();
                // Outside the switch the body can reach what follows only by running into it:
                // a second jump there would no longer be a `break`.
                let few_breaks = cont.is_none() || {
                    let breaks = self.cfg.preds(cont);
                    let from_body = |&&pred: &&Block| self.dom.dominates(group.target, pred, self.cfg);
                    breaks.len() <= 64 && breaks.iter().filter(from_body).count() <= 1
                };
                let is_default = self.s.edge_group.last() == Some(&(index as u32));
                // The last join at the top level of the body: followers of followers.
                let mut last_join = None;
                let mut owner = group.target;
                for _ in 0..CASE_CLIMB_LIMIT {
                    let above = self.s.info[owner];
                    if above.fol_len == 0 || self.s.loops.headed_by(owner).is_some() {
                        break;
                    }
                    let last = self.s.fol_pool[(above.fol_start + above.fol_len - 1) as usize];
                    if self.s.info[last].fwd_in >= 2 {
                        last_join = Some((owner, last));
                    }
                    owner = last;
                }
                if plain_body && is_default && few_breaks && info.fol_len == 0 {
                    self.s.groups[index].body = false;
                    self.s.work.push((group.target, false));
                    cont_inside = group.target;
                } else if let Some((owner, join)) = last_join.filter(|_| plain_body) {
                    self.s.info[owner].fol_len -= 1;
                    self.s.work.push((join, false));
                    cont_inside = join;
                }
            }
        }

        // A case that would jump to a copyable tail gets a copy as its body.
        if !flat {
            for index in 0..self.s.groups.len() {
                let group = self.s.groups[index];
                // A `break` here leaves the switch: what follows it, not what follows a loop.
                let plain = group.target == cont_inside || Some(group.target) == self.s.loop_continue;
                if group.body || plain || !self.is_copyable(group.target) {
                    continue;
                }
                if !nest {
                    self.defer_copy(group.target);
                } else if self.take_copy(group.target) {
                    self.s.groups[index].body = true;
                }
            }
        }

        // Case order: edge order, except that a case another one falls into comes right after it.
        self.s.order.clear();
        for index in 0..self.s.groups.len() {
            let group = self.s.groups[index];
            if group.emitted || (group.body && self.s.info[group.target].place == Place::CaseFall) {
                continue;
            }
            self.s.groups[index].emitted = true;
            self.s.order.push(index as u32);
            let mut current = index;
            while self.s.groups[current].body {
                let target = self.s.groups[current].target;
                let Some(next) = self.s.info[target].case_next.expand() else { break };
                let next_group = self.s.group_of[next];
                if next_group == u32::MAX {
                    break;
                }
                let follower = self.s.groups[next_group as usize];
                if follower.emitted || !follower.body {
                    break;
                }
                self.s.groups[current].falls = true;
                self.s.groups[next_group as usize].emitted = true;
                self.s.order.push(next_group);
                current = next_group as usize;
            }
        }
        // A fall-through case whose predecessor case could not be laid out before it.
        for index in 0..self.s.groups.len() {
            if !self.s.groups[index].emitted {
                self.s.groups[index].emitted = true;
                self.s.order.push(index as u32);
            }
        }

        // Write the cases and their edge lists (a counting sort of the edges by case).
        let first_case = self.out.cases.len();
        let num_cases = self.s.order.len();
        let mut first_edge = self.out.case_edges.len() as u32;
        for position in 0..num_cases {
            let group = &mut self.s.groups[self.s.order[position] as usize];
            self.out.cases.push(Case {
                first_edge,
                num_edges: 0,
                body: if group.body { PENDING } else { NodeId::NONE },
                falls_through: group.falls,
            });
            first_edge += group.count;
            // From here on `count` is the case's position.
            group.count = position as u32;
        }
        self.out.case_edges.resize(first_edge as usize, Edge::NONE);
        for (edge, &group) in term.edges().zip(&self.s.edge_group) {
            let case = &mut self.out.cases[first_case + self.s.groups[group as usize].count as usize];
            self.out.case_edges[(case.first_edge + case.num_edges) as usize] = edge;
            case.num_edges += 1;
        }
        for group in &self.s.groups {
            self.s.group_of[group.target] = u32::MAX;
        }

        let node = self.out.push_node(Node::Switch {
            head,
            first_case: first_case as u32,
            num_cases: num_cases as u32,
        });
        self.out.block_node[head] = node;
        list.push(self.out, node);
        // Bodies last: emitting them reuses the group buffers.
        let outer_break = self.s.break_to.replace(cont_inside);
        for position in 0..num_cases {
            let case = self.out.cases[first_case + position];
            if case.body != PENDING {
                continue;
            }
            let target = func.edge_target(self.out.case_edges[case.first_edge as usize]);
            let after = match self.out.cases.get(first_case + position + 1) {
                Some(next) if case.falls_through => {
                    func.edge_target(self.out.case_edges[next.first_edge as usize])
                }
                _ => cont_inside,
            };
            let body = self.emit_scope(target, Scope::Arm, depth + 1, after);
            self.out.cases[first_case + position].body = body;
        }
        self.s.break_to = outer_break;
    }

    /// A node for `block` that owns nothing: every successor is reached by a transfer.
    fn emit_flat_node(&mut self, block: Block) -> NodeId {
        let func = self.func;
        match self.s.term[block].op {
            Some(Op::Branch) => {
                let cond = self.out.conds.push(Cond::Leaf { block, negated: false });
                let node = self.out.push_node(Node::If {
                    head: block,
                    cond,
                    then_body: NodeId::NONE,
                    else_body: NodeId::NONE,
                });
                self.out.block_node[block] = node;
                node
            }
            Some(Op::Switch) => {
                if self.s.group_of.len() < func.num_blocks() {
                    self.s.group_of.reset(func.num_blocks(), u32::MAX);
                }
                let mut list = ListBuilder::new();
                self.emit_switch(block, 0, Block::NONE, true, &mut list);
                list.first
            }
            _ => {
                let node = self.out.push_node(Node::Block { block });
                self.out.block_node[block] = node;
                node
            }
        }
    }
}
