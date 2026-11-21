//! Control-flow graph utilities: predecessors, reverse postorder, dominator tree.
//!
//! Both structures own their buffers and are recomputed in place, so one instance per worker
//! thread serves every function.

use fd_core::IdxVec;

use crate::{Block, Edge, Function};

/// Predecessor lists and reverse postorder of a function's blocks.
#[derive(Default, Debug)]
pub struct Cfg {
    /// CSR offsets into `preds`/`pred_edges`: block `b` owns `pred_start[b]..pred_start[b + 1]`.
    pred_start: Vec<u32>,
    preds: Vec<Block>,
    pred_edges: Vec<Edge>,
    rpo: Vec<Block>,
    rpo_index: IdxVec<Block, u32>,
    stack: Vec<(Block, u32)>,
    cursor: Vec<u32>,
}

const UNREACHABLE: u32 = u32::MAX;

impl Cfg {
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes everything for `func`. Linear in blocks plus edges.
    pub fn compute(&mut self, func: &Function) {
        let n = func.num_blocks();
        // Predecessors by counting sort over the edges, in (source block id, edge order).
        self.pred_start.clear();
        self.pred_start.resize(n + 1, 0);
        for block in func.blocks() {
            for edge in func.block_succs(block) {
                self.pred_start[func.edge_target(edge).index() + 1] += 1;
            }
        }
        for i in 0..n {
            self.pred_start[i + 1] += self.pred_start[i];
        }
        let total = self.pred_start[n] as usize;
        self.preds.clear();
        self.preds.resize(total, Block::NONE);
        self.pred_edges.clear();
        self.pred_edges.resize(total, Edge::NONE);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.pred_start[..n]);
        for block in func.blocks() {
            for edge in func.block_succs(block) {
                let slot = &mut self.cursor[func.edge_target(edge).index()];
                self.preds[*slot as usize] = block;
                self.pred_edges[*slot as usize] = edge;
                *slot += 1;
            }
        }

        // Postorder by iterative depth-first search, successors in edge order; then reverse.
        self.rpo.clear();
        self.rpo_index.reset(n, UNREACHABLE);
        self.stack.clear();
        if let Some(entry) = func.entry().expand() {
            // 0 marks "on the stack or finished" until the real index is assigned below.
            self.rpo_index[entry] = 0;
            self.stack.push((entry, 0));
        }
        while let Some(&mut (block, ref mut next)) = self.stack.last_mut() {
            let mut succs = func.block_succs(block);
            match succs.nth(*next as usize) {
                Some(edge) => {
                    *next += 1;
                    let target = func.edge_target(edge);
                    if self.rpo_index[target] == UNREACHABLE {
                        self.rpo_index[target] = 0;
                        self.stack.push((target, 0));
                    }
                }
                None => {
                    self.rpo.push(block);
                    self.stack.pop();
                }
            }
        }
        self.rpo.reverse();
        for (i, &block) in self.rpo.iter().enumerate() {
            self.rpo_index[block] = i as u32;
        }
    }

    /// Source blocks of the edges into `block`, ordered by (source block id, edge order). A block
    /// with two edges to `block` appears twice.
    pub fn preds(&self, block: Block) -> &[Block] {
        &self.preds[self.pred_start[block.index()] as usize..self.pred_start[block.index() + 1] as usize]
    }

    /// The edges into `block`, parallel to [`preds`](Self::preds).
    pub fn pred_edges(&self, block: Block) -> &[Edge] {
        &self.pred_edges[self.pred_start[block.index()] as usize..self.pred_start[block.index() + 1] as usize]
    }

    /// Blocks reachable from the entry, in reverse postorder (the entry first).
    pub fn rpo(&self) -> &[Block] {
        &self.rpo
    }

    /// Position of `block` in [`rpo`](Self::rpo); `None` when it is unreachable.
    pub fn rpo_index(&self, block: Block) -> Option<u32> {
        self.rpo_index.get(block).copied().filter(|&i| i != UNREACHABLE)
    }

    pub fn is_reachable(&self, block: Block) -> bool {
        self.rpo_index(block).is_some()
    }
}

/// The dominator tree of the reachable blocks (Cooper, Harvey, Kennedy: "A Simple, Fast Dominance
/// Algorithm"), with constant-time dominance queries.
#[derive(Default, Debug)]
pub struct DomTree {
    idom: IdxVec<Block, Block>,
    /// Entry and exit times of a depth-first walk of the tree: `a` dominates `b` exactly when
    /// `a`'s interval contains `b`'s.
    enter: IdxVec<Block, u32>,
    leave: IdxVec<Block, u32>,
    child_start: Vec<u32>,
    children: Vec<Block>,
    stack: Vec<(Block, u32)>,
    cursor: Vec<u32>,
}

impl DomTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes the tree from an up-to-date `cfg` of `func`.
    pub fn compute(&mut self, func: &Function, cfg: &Cfg) {
        let n = func.num_blocks();
        self.idom.reset(n, Block::NONE);
        let rpo = cfg.rpo();
        let Some(&entry) = rpo.first() else {
            self.enter.reset(n, 0);
            self.leave.reset(n, 0);
            self.child_start.clear();
            self.child_start.resize(n + 1, 0);
            self.children.clear();
            return;
        };
        let index = |block: Block| cfg.rpo_index(block).unwrap_or(UNREACHABLE);
        self.idom[entry] = entry;
        let mut changed = true;
        while changed {
            changed = false;
            for &block in &rpo[1..] {
                let mut new_idom = Block::NONE;
                for &pred in cfg.preds(block) {
                    if self.idom[pred].is_none() {
                        continue; // unreachable, or not processed yet in the first sweep
                    }
                    new_idom = if new_idom.is_none() { pred } else { self.intersect(pred, new_idom, &index) };
                }
                if self.idom[block] != new_idom {
                    self.idom[block] = new_idom;
                    changed = true;
                }
            }
        }

        // Children lists (CSR, in reverse postorder), then interval numbering.
        self.child_start.clear();
        self.child_start.resize(n + 1, 0);
        for &block in &rpo[1..] {
            self.child_start[self.idom[block].index() + 1] += 1;
        }
        for i in 0..n {
            self.child_start[i + 1] += self.child_start[i];
        }
        self.children.clear();
        self.children.resize(rpo.len() - 1, Block::NONE);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.child_start[..n]);
        for &block in &rpo[1..] {
            let slot = &mut self.cursor[self.idom[block].index()];
            self.children[*slot as usize] = block;
            *slot += 1;
        }
        self.enter.reset(n, 0);
        self.leave.reset(n, 0);
        let mut clock = 0;
        self.stack.clear();
        self.stack.push((entry, 0));
        self.enter[entry] = clock;
        while let Some(&mut (block, ref mut next)) = self.stack.last_mut() {
            let children = &self.children
                [self.child_start[block.index()] as usize..self.child_start[block.index() + 1] as usize];
            match children.get(*next as usize) {
                Some(&child) => {
                    *next += 1;
                    clock += 1;
                    self.enter[child] = clock;
                    self.stack.push((child, 0));
                }
                None => {
                    self.leave[block] = clock;
                    self.stack.pop();
                }
            }
        }
        // The entry is its own idom only inside the algorithm.
        self.idom[entry] = Block::NONE;
    }

    fn intersect(&self, mut a: Block, mut b: Block, index: &impl Fn(Block) -> u32) -> Block {
        while a != b {
            while index(a) > index(b) {
                a = self.idom[a];
            }
            while index(b) > index(a) {
                b = self.idom[b];
            }
        }
        a
    }

    /// The immediate dominator of `block`; `None` for the entry and for unreachable blocks.
    pub fn idom(&self, block: Block) -> Option<Block> {
        self.idom.get(block).and_then(|b| b.expand())
    }

    /// Blocks whose immediate dominator is `block`, in reverse postorder.
    pub fn children(&self, block: Block) -> &[Block] {
        let (Some(&start), Some(&end)) =
            (self.child_start.get(block.index()), self.child_start.get(block.index() + 1))
        else {
            return &[];
        };
        &self.children[start as usize..end as usize]
    }

    /// Whether `a` dominates `b` (every block dominates itself). `false` when either block is
    /// unreachable and they differ. `cfg` is the graph the tree was computed from.
    pub fn dominates(&self, a: Block, b: Block, cfg: &Cfg) -> bool {
        if a == b {
            return true;
        }
        if !cfg.is_reachable(a) || !cfg.is_reachable(b) {
            return false;
        }
        self.enter[a] <= self.enter[b] && self.leave[b] <= self.leave[a]
    }
}
