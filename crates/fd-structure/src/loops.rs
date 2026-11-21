//! The loop forest of a function: natural loops, their nesting, latches and exits.
//!
//! A *back edge* is an edge `u -> h` whose target dominates its source; `h` is a loop header and
//! the loop's body is every block that reaches a back edge of `h` without passing through `h`.
//! All back edges of one header form one loop. Bodies of different loops are either disjoint or
//! nested, which gives the forest.
//!
//! A retreating edge (one that goes backwards in reverse postorder) whose target does *not*
//! dominate its source closes an irreducible cycle: a cycle with more than one entry. Such an
//! edge forms no loop here. It is listed in [`LoopForest::irreducible_edges`] so that clients
//! know the forest does not cover every cycle; with those edges and the back edges removed the
//! graph is acyclic.

use fd_core::{IdxVec, define_id};
use fd_ir::{Block, Cfg, DomTree, Edge, Function};

define_id! {
    /// A loop of a [`LoopForest`]. Ids are a preorder of the forest: a loop's descendants are
    /// the ids directly after it.
    pub struct LoopId = "L";
}

#[derive(Clone, Copy, Debug)]
struct LoopData {
    header: Block,
    parent: LoopId,
    /// One past the last descendant: the subtree is the id range `self..end`.
    end: LoopId,
    /// 1 for an outermost loop.
    depth: u32,
    first_block: u32,
    num_own_blocks: u32,
    first_latch: u32,
    num_latches: u32,
}

/// Natural loops of a function. Owns its buffers; `compute` reuses them.
#[derive(Default, Debug)]
pub struct LoopForest {
    loops: IdxVec<LoopId, LoopData>,
    /// The innermost loop containing each block.
    block_loop: IdxVec<Block, LoopId>,
    /// Blocks grouped by innermost loop, loops in id order, blocks in reverse postorder. The
    /// body of a loop is one contiguous slice because its descendants follow it.
    blocks: Vec<Block>,
    /// Back edges grouped by loop, and their source blocks.
    latches: Vec<Edge>,
    latch_blocks: Vec<Block>,
    irreducible: Vec<Edge>,

    // Scratch. Temporary loops are numbered in creation order (inner loops first).
    tmp_header: Vec<Block>,
    tmp_parent: Vec<u32>,
    /// Union-find over temporary loops: the outermost loop found so far around each.
    tmp_top: Vec<u32>,
    tmp_new: Vec<LoopId>,
    /// Back edges as (reverse postorder index of the header, edge, source block).
    back: Vec<(u32, Edge, Block)>,
    stack: Vec<Block>,
    work: Vec<(u32, LoopId)>,
    cursor: Vec<u32>,
    order: Vec<u32>,
}

const NO_LOOP: u32 = u32::MAX;

impl LoopForest {
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes the forest of `func` from its up-to-date `cfg` and `dom`. Near-linear in
    /// blocks plus edges. Unreachable blocks belong to no loop.
    pub fn compute(&mut self, func: &Function, cfg: &Cfg, dom: &DomTree) {
        let n = func.num_blocks();
        self.loops.clear();
        self.blocks.clear();
        self.latches.clear();
        self.latch_blocks.clear();
        self.irreducible.clear();
        self.block_loop.reset(n, LoopId::NONE);
        self.tmp_header.clear();
        self.tmp_parent.clear();
        self.tmp_top.clear();
        self.back.clear();

        // Retreating edges, keyed by the position of their target in reverse postorder.
        let rpo = cfg.rpo();
        for (index, &block) in rpo.iter().enumerate() {
            for edge in func.block_succs(block) {
                let target = func.edge_target(edge);
                let Some(target_index) = cfg.rpo_index(target) else { continue };
                if target_index as usize > index {
                    continue;
                }
                if dom.dominates(target, block, cfg) {
                    self.back.push((target_index, edge, block));
                } else {
                    self.irreducible.push(edge);
                }
            }
        }
        if self.back.is_empty() {
            return;
        }
        // Inner headers first: a header comes after the headers of the loops around it.
        self.back.sort_unstable_by_key(|&(index, edge, _)| (core::cmp::Reverse(index), edge));

        // `block_loop` holds temporary loop numbers during discovery.
        let tmp = |id: LoopId| id.as_u32();
        let mut start = 0;
        while start < self.back.len() {
            let header_index = self.back[start].0;
            let mut end = start;
            while end < self.back.len() && self.back[end].0 == header_index {
                end += 1;
            }
            let header = rpo[header_index as usize];
            let this = self.tmp_header.len() as u32;
            self.tmp_header.push(header);
            self.tmp_parent.push(NO_LOOP);
            self.tmp_top.push(this);
            self.stack.clear();
            for &(_, _, source) in &self.back[start..end] {
                self.stack.push(source);
            }
            while let Some(block) = self.stack.pop() {
                if block == header {
                    continue;
                }
                let inner = tmp(self.block_loop[block]);
                let from = if inner == NO_LOOP {
                    self.block_loop[block] = LoopId::from_u32(this);
                    block
                } else {
                    let top = self.find_top(inner);
                    if top == this {
                        continue;
                    }
                    self.tmp_top[top as usize] = this;
                    self.tmp_parent[top as usize] = this;
                    self.tmp_header[top as usize]
                };
                for &pred in cfg.preds(from) {
                    if cfg.is_reachable(pred) {
                        self.stack.push(pred);
                    }
                }
            }
            self.block_loop[header] = LoopId::from_u32(this);
            start = end;
        }

        self.number_loops(cfg);
        self.fill_blocks(cfg);
        self.fill_latches(func);
    }

    fn find_top(&mut self, mut loop_: u32) -> u32 {
        let mut root = loop_;
        while self.tmp_top[root as usize] != root {
            root = self.tmp_top[root as usize];
        }
        while self.tmp_top[loop_ as usize] != root {
            let next = self.tmp_top[loop_ as usize];
            self.tmp_top[loop_ as usize] = root;
            loop_ = next;
        }
        root
    }

    /// Renumbers the temporary loops into a preorder of the forest, siblings by the reverse
    /// postorder of their headers.
    fn number_loops(&mut self, cfg: &Cfg) {
        let count = self.tmp_header.len();
        // Children lists (CSR over temporary numbers; slot `count` holds the roots). Temporary
        // numbers decrease with the header's reverse postorder, so walking them backwards
        // fills every list in increasing header order.
        self.cursor.clear();
        self.cursor.resize(count + 2, 0);
        let slot = |parent: u32| if parent == NO_LOOP { count } else { parent as usize };
        for &parent in &self.tmp_parent {
            self.cursor[slot(parent) + 1] += 1;
        }
        for i in 0..=count {
            self.cursor[i + 1] += self.cursor[i];
        }
        self.order.clear();
        self.order.resize(count, 0);
        // `cursor[i]` is the start of list `i`; fill from a moving copy kept in `tmp_top`.
        self.tmp_top.clear();
        self.tmp_top.extend_from_slice(&self.cursor[..=count]);
        for loop_ in (0..count as u32).rev() {
            let at = &mut self.tmp_top[slot(self.tmp_parent[loop_ as usize])];
            self.order[*at as usize] = loop_;
            *at += 1;
        }

        self.tmp_new.clear();
        self.tmp_new.resize(count, LoopId::NONE);
        // Depth-first walk; the stack holds (temporary loop, new id of its parent).
        let mut work = core::mem::take(&mut self.work);
        work.clear();
        let children = |cursor: &[u32], list: usize| cursor[list] as usize..cursor[list + 1] as usize;
        for i in children(&self.cursor, count).rev() {
            work.push((self.order[i], LoopId::NONE));
        }
        while let Some((loop_, parent)) = work.pop() {
            let depth = parent.expand().map_or(1, |p| self.loops[p].depth + 1);
            let id = self.loops.push(LoopData {
                header: self.tmp_header[loop_ as usize],
                parent,
                end: LoopId::NONE,
                depth,
                first_block: 0,
                num_own_blocks: 0,
                first_latch: 0,
                num_latches: 0,
            });
            self.tmp_new[loop_ as usize] = id;
            for i in children(&self.cursor, loop_ as usize).rev() {
                work.push((self.order[i], id));
            }
        }
        self.work = work;
        // Subtree ends: a loop ends where the next loop that is not deeper starts.
        let total = self.loops.len() as u32;
        for id in (0..total).rev() {
            let id = LoopId::from_u32(id);
            let mut end = id.as_u32() + 1;
            while end < total && self.loops[LoopId::from_u32(end)].depth > self.loops[id].depth {
                end = self.loops[LoopId::from_u32(end)].end.as_u32();
            }
            self.loops[id].end = LoopId::from_u32(end);
        }
        for &block in cfg.rpo() {
            let old = self.block_loop[block];
            if old.is_some() {
                self.block_loop[block] = self.tmp_new[old.index()];
            }
        }
    }

    fn fill_blocks(&mut self, cfg: &Cfg) {
        for &block in cfg.rpo() {
            if let Some(loop_) = self.block_loop[block].expand() {
                self.loops[loop_].num_own_blocks += 1;
            }
        }
        let mut next = 0;
        for data in self.loops.iter_mut() {
            data.first_block = next;
            next += data.num_own_blocks;
        }
        self.blocks.resize(next as usize, Block::NONE);
        self.cursor.clear();
        self.cursor.extend(self.loops.iter().map(|data| data.first_block));
        for &block in cfg.rpo() {
            if let Some(loop_) = self.block_loop[block].expand() {
                let at = &mut self.cursor[loop_.index()];
                self.blocks[*at as usize] = block;
                *at += 1;
            }
        }
    }

    fn fill_latches(&mut self, func: &Function) {
        for &(_, edge, _) in &self.back {
            let loop_ = self.block_loop[func.edge_target(edge)];
            self.loops[loop_].num_latches += 1;
        }
        let mut next = 0;
        for data in self.loops.iter_mut() {
            data.first_latch = next;
            next += data.num_latches;
        }
        self.latches.resize(next as usize, Edge::NONE);
        self.latch_blocks.clear();
        self.latch_blocks.resize(next as usize, Block::NONE);
        self.cursor.clear();
        self.cursor.extend(self.loops.iter().map(|data| data.first_latch));
        // `back` is sorted by header, then by edge id, so each list comes out in edge order.
        for &(_, edge, source) in &self.back {
            let loop_ = self.block_loop[func.edge_target(edge)];
            let at = &mut self.cursor[loop_.index()];
            self.latch_blocks[*at as usize] = source;
            self.latches[*at as usize] = edge;
            *at += 1;
        }
    }

    /// Number of loops.
    pub fn len(&self) -> usize {
        self.loops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.loops.is_empty()
    }

    /// All loops, outer loops before the loops they contain.
    pub fn loops(&self) -> impl DoubleEndedIterator<Item = LoopId> + ExactSizeIterator + use<> {
        (0..self.loops.len() as u32).map(LoopId::from_u32)
    }

    pub fn header(&self, loop_: LoopId) -> Block {
        self.loops[loop_].header
    }

    /// The loop directly around `loop_`.
    pub fn parent(&self, loop_: LoopId) -> Option<LoopId> {
        self.loops[loop_].parent.expand()
    }

    /// Nesting depth: 1 for an outermost loop.
    pub fn depth(&self, loop_: LoopId) -> u32 {
        self.loops[loop_].depth
    }

    /// The innermost loop whose body contains `block`.
    pub fn innermost(&self, block: Block) -> Option<LoopId> {
        self.block_loop.get(block).and_then(|l| l.expand())
    }

    /// The loop `block` is the header of.
    pub fn headed_by(&self, block: Block) -> Option<LoopId> {
        self.innermost(block).filter(|&l| self.loops[l].header == block)
    }

    /// Whether `inner` is `outer` or nested in it.
    pub fn is_nested_in(&self, inner: LoopId, outer: LoopId) -> bool {
        outer <= inner && inner < self.loops[outer].end
    }

    /// Whether the body of `loop_` contains `block`.
    pub fn contains(&self, loop_: LoopId, block: Block) -> bool {
        self.innermost(block).is_some_and(|inner| self.is_nested_in(inner, loop_))
    }

    /// Every block of the loop's body, the header first, then the blocks whose innermost loop
    /// it is in reverse postorder, then the bodies of its nested loops.
    pub fn blocks(&self, loop_: LoopId) -> &[Block] {
        let data = &self.loops[loop_];
        let end = match self.loops.get(data.end) {
            Some(next) => next.first_block,
            None => self.blocks.len() as u32,
        };
        &self.blocks[data.first_block as usize..end as usize]
    }

    /// The blocks whose innermost loop is `loop_`, the header first.
    pub fn own_blocks(&self, loop_: LoopId) -> &[Block] {
        let data = &self.loops[loop_];
        &self.blocks[data.first_block as usize..][..data.num_own_blocks as usize]
    }

    /// The back edges of the loop, by edge id. Their sources are the latches.
    pub fn back_edges(&self, loop_: LoopId) -> &[Edge] {
        let data = &self.loops[loop_];
        &self.latches[data.first_latch as usize..][..data.num_latches as usize]
    }

    /// The source blocks of [`back_edges`](Self::back_edges), in the same order (a block with
    /// two back edges appears twice).
    pub fn latches(&self, loop_: LoopId) -> &[Block] {
        let data = &self.loops[loop_];
        &self.latch_blocks[data.first_latch as usize..][..data.num_latches as usize]
    }

    /// The edges that leave the loop: source in the body, target outside. Linear in the body.
    pub fn exit_edges<'a>(&'a self, func: &'a Function, loop_: LoopId) -> impl Iterator<Item = Edge> + 'a {
        self.blocks(loop_)
            .iter()
            .flat_map(move |&block| func.block_succs(block))
            .filter(move |&edge| !self.contains(loop_, func.edge_target(edge)))
    }

    /// Retreating edges that are not back edges of a natural loop: each closes a cycle that has
    /// more than one entry. Empty exactly when the reachable graph is reducible.
    pub fn irreducible_edges(&self) -> &[Edge] {
        &self.irreducible
    }

    pub fn is_reducible(&self) -> bool {
        self.irreducible.is_empty()
    }
}
