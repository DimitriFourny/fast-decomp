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
    /// Per block, its successor edges (`Function::block_succ_range`), read once.
    succs: Vec<(u32, u32)>,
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
        self.succs.clear();
        self.succs.resize(n, (0, 0));
        for block in func.blocks() {
            let range = func.block_succ_range(block);
            self.succs[block.index()] = (range.start, range.end);
            for edge in range {
                self.pred_start[func.edge_target(Edge::from_u32(edge)).index() + 1] += 1;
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
            let (start, end) = self.succs[block.index()];
            for edge in (start..end).map(Edge::from_u32) {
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
            let (start, end) = self.succs[block.index()];
            match (start + *next < end).then(|| Edge::from_u32(start + *next)) {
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

/// The dominator tree of the reachable blocks, with constant-time dominance queries.
///
/// Computed with the Lengauer-Tarjan algorithm (path compression without balancing, O(m log n)).
/// The iterative Cooper-Harvey-Kennedy scheme it replaces walks the tree from every predecessor
/// up to the current candidate, which is quadratic when many predecessors sit at increasing
/// depths (an exit shared by nested `if`s, the latches of nested loops).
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
    lt: LengauerTarjan,
}

/// Buffers of the Lengauer-Tarjan computation. Vertices are depth-first preorder numbers.
#[derive(Default, Debug)]
struct LengauerTarjan {
    /// Preorder number of each block (`UNREACHABLE` for a block the walk does not reach).
    number: IdxVec<Block, u32>,
    vertex: Vec<Block>,
    parent: Vec<u32>,
    semi: Vec<u32>,
    /// The forest of processed vertices, compressed as it is evaluated.
    ancestor: Vec<u32>,
    label: Vec<u32>,
    idom: Vec<u32>,
    bucket_head: Vec<u32>,
    bucket_next: Vec<u32>,
    path: Vec<u32>,
}

impl LengauerTarjan {
    /// Fills `idom` (by block) for the blocks reachable from `entry`.
    fn compute(
        &mut self,
        func: &Function,
        cfg: &Cfg,
        entry: Block,
        stack: &mut Vec<(Block, u32)>,
        idom: &mut IdxVec<Block, Block>,
    ) {
        self.number.reset(func.num_blocks(), UNREACHABLE);
        self.vertex.clear();
        self.parent.clear();
        // Depth-first preorder, successors in edge order.
        stack.clear();
        self.number[entry] = 0;
        self.vertex.push(entry);
        self.parent.push(UNREACHABLE);
        stack.push((entry, 0));
        while let Some(&mut (block, ref mut next)) = stack.last_mut() {
            match func.block_succs(block).nth(*next as usize) {
                Some(edge) => {
                    *next += 1;
                    let target = func.edge_target(edge);
                    if self.number[target] == UNREACHABLE {
                        self.number[target] = self.vertex.len() as u32;
                        self.parent.push(self.number[block]);
                        self.vertex.push(target);
                        stack.push((target, 0));
                    }
                }
                None => {
                    stack.pop();
                }
            }
        }
        let n = self.vertex.len();
        self.semi.clear();
        self.semi.extend(0..n as u32);
        self.label.clear();
        self.label.extend(0..n as u32);
        self.ancestor.clear();
        self.ancestor.resize(n, UNREACHABLE);
        self.idom.clear();
        self.idom.resize(n, 0);
        self.bucket_head.clear();
        self.bucket_head.resize(n, UNREACHABLE);
        self.bucket_next.clear();
        self.bucket_next.resize(n, UNREACHABLE);
        for w in (1..n).rev() {
            for &pred in cfg.preds(self.vertex[w]) {
                let v = self.number[pred];
                if v == UNREACHABLE {
                    continue;
                }
                let u = self.eval(v);
                self.semi[w] = self.semi[w].min(self.semi[u as usize]);
            }
            let semi = self.semi[w] as usize;
            self.bucket_next[w] = self.bucket_head[semi];
            self.bucket_head[semi] = w as u32;
            let parent = self.parent[w];
            self.ancestor[w] = parent;
            // Every vertex whose semidominator is `parent` now has its relative dominator.
            let mut v = core::mem::replace(&mut self.bucket_head[parent as usize], UNREACHABLE);
            while v != UNREACHABLE {
                let u = self.eval(v);
                self.idom[v as usize] =
                    if self.semi[u as usize] < self.semi[v as usize] { u } else { parent };
                v = self.bucket_next[v as usize];
            }
        }
        for w in 1..n {
            if self.idom[w] != self.semi[w] {
                self.idom[w] = self.idom[self.idom[w] as usize];
            }
            idom[self.vertex[w]] = self.vertex[self.idom[w] as usize];
        }
    }

    /// The vertex of least semidominator on the forest path from `v` up to (not including) its
    /// root, compressing the path on the way.
    fn eval(&mut self, v: u32) -> u32 {
        let ancestor = self.ancestor[v as usize];
        if ancestor == UNREACHABLE {
            return v;
        }
        if self.ancestor[ancestor as usize] == UNREACHABLE {
            return self.label[v as usize]; // nothing to compress
        }
        self.path.clear();
        let mut x = v;
        while self.ancestor[self.ancestor[x as usize] as usize] != UNREACHABLE {
            self.path.push(x);
            x = self.ancestor[x as usize];
        }
        // From the top of the path down: each vertex now hangs off the root's child.
        for &y in self.path.iter().rev() {
            let a = self.ancestor[y as usize] as usize;
            if self.semi[self.label[a] as usize] < self.semi[self.label[y as usize] as usize] {
                self.label[y as usize] = self.label[a];
            }
            self.ancestor[y as usize] = self.ancestor[a];
        }
        self.label[v as usize]
    }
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
        self.lt.compute(func, cfg, entry, &mut self.stack, &mut self.idom);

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
