//! Redundant block parameters: the forwarding table shared with SSA construction, the
//! strongly-connected-component search of Braun et al. (Algorithm 5) and the physical removal of
//! parameters together with their edge arguments.
//!
//! A set of parameters is *redundant* when its members only receive each other and one outside
//! value `v`: every member then equals `v`. A single parameter fed by `v` and itself is the common
//! case; irreducible loops produce larger sets that no local rule sees.

use fd_ir::{Cfg, Function, Inst, Op};

const NONE: u32 = u32::MAX;

/// How deep the search recurses into the inner parameters of a component that has several
/// outside values. Each level strips the parameters that touch the outside, so real code needs
/// one or two; the bound keeps the search near-linear on adversarial input.
const MAX_DEPTH: u32 = 8;

/// `value -> replacement` for values that no longer exist (a `GetReg`, a removed parameter).
#[derive(Default, Debug)]
pub(crate) struct Forward {
    to: Vec<Inst>,
}

impl Forward {
    /// Empties the table and sizes it for `len` instruction ids.
    pub(crate) fn reset(&mut self, len: usize) {
        self.to.clear();
        self.to.resize(len, Inst::NONE);
    }

    pub(crate) fn set(&mut self, from: Inst, to: Inst) {
        if self.to.len() <= from.index() {
            self.to.resize(from.index() + 1, Inst::NONE);
        }
        self.to[from.index()] = to;
    }

    /// The value that stands for `value` now.
    #[inline]
    pub(crate) fn resolve(&self, mut value: Inst) -> Inst {
        while let Some(&next) = self.to.get(value.index()) {
            if next.is_none() {
                break;
            }
            value = next;
        }
        value
    }

    /// [`resolve`](Self::resolve), shortening the chain it walked.
    #[inline]
    pub(crate) fn resolve_mut(&mut self, value: Inst) -> Inst {
        match self.to.get(value.index()) {
            Some(next) if next.is_some() => {
                let root = self.resolve(*next);
                self.to[value.index()] = root;
                root
            }
            _ => value,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    /// The components of one search, as a range of `scc_ends`; `next` is the one to look at.
    next: u32,
    end: u32,
    first: u32,
    nodes_base: u32,
    depth: u32,
}

/// Reusable state of [`ParamScratch::find_redundant`].
#[derive(Default, Debug)]
pub(crate) struct ParamScratch {
    /// The parameters under consideration; a *node* is an index into this list.
    nodes: Vec<Inst>,
    /// Instruction id -> node. Entries are reset after each search, so the table stays all-`NONE`.
    node_of: Vec<u32>,
    /// CSR: the incoming values of node `i` are `ops[ops_start[i]..ops_start[i + 1]]`.
    ops_start: Vec<u32>,
    ops: Vec<Inst>,
    /// Which sub-search a node currently belongs to.
    set_of: Vec<u32>,
    set_nodes: Vec<u32>,
    // Tarjan's algorithm, iterative.
    index: Vec<u32>,
    low: Vec<u32>,
    on_stack: Vec<bool>,
    stack: Vec<u32>,
    calls: Vec<(u32, u32)>,
    /// Components in the order found (operands before users), concatenated.
    scc_nodes: Vec<u32>,
    scc_ends: Vec<u32>,
    /// Stamp of the component a node was last examined in.
    member: Vec<u32>,
    frames: Vec<Frame>,
    /// The result: `(parameter, the value it always equals)`.
    replaced: Vec<(Inst, Inst)>,
    removed: Vec<u32>,
}

impl ParamScratch {
    /// The parameters found redundant by the last search, with their replacement (already
    /// resolved through `forward` at the time it was found).
    pub(crate) fn replaced(&self) -> &[(Inst, Inst)] {
        &self.replaced
    }

    /// Finds every redundant parameter of `func`, records `forward[param] = value` for each and
    /// lists them in [`replaced`](Self::replaced). Nothing is removed. `cfg` must be current and
    /// every block reachable.
    pub(crate) fn find_redundant(&mut self, func: &Function, cfg: &Cfg, forward: &mut Forward) {
        self.begin();
        self.collect(func, cfg, forward);
        self.search_candidates(forward);
    }

    /// Starts a search whose candidates the caller supplies with
    /// [`add_candidate`](Self::add_candidate).
    pub(crate) fn begin(&mut self) {
        self.replaced.clear();
        self.nodes.clear();
        self.ops.clear();
        self.ops_start.clear();
    }

    /// Adds a parameter that could be redundant, with the values it receives: it receives other
    /// parameters and at most one value that is not a parameter (anything else is settled
    /// without a search).
    pub(crate) fn add_candidate(&mut self, param: Inst, incoming: &[Inst]) {
        if self.node_of.len() <= param.index() {
            self.node_of.resize(param.index() + 1, NONE);
        }
        self.node_of[param.index()] = self.nodes.len() as u32;
        self.nodes.push(param);
        self.ops_start.push(self.ops.len() as u32);
        self.ops.extend_from_slice(incoming);
    }

    /// Searches the candidates for sets that only receive each other and one outside value.
    pub(crate) fn search_candidates(&mut self, forward: &mut Forward) {
        self.ops_start.push(self.ops.len() as u32);
        let count = self.nodes.len();
        if count == 0 {
            return;
        }
        self.set_of.clear();
        self.set_of.resize(count, 1);
        self.member.clear();
        self.member.resize(count, 0);
        self.index.clear();
        self.index.resize(count, 0);
        self.low.clear();
        self.low.resize(count, 0);
        self.on_stack.clear();
        self.on_stack.resize(count, false);
        self.scc_nodes.clear();
        self.scc_ends.clear();
        self.frames.clear();
        self.set_nodes.clear();
        self.set_nodes.extend(0..count as u32);
        let mut next_set = 2;
        let mut stamp = 0;
        self.search(1, 0, forward);
        while let Some(frame) = self.frames.last_mut() {
            if frame.next == frame.end {
                self.scc_ends.truncate(frame.first as usize);
                self.scc_nodes.truncate(frame.nodes_base as usize);
                self.frames.pop();
                continue;
            }
            let scc = frame.next as usize;
            frame.next += 1;
            let depth = frame.depth;
            let start = if scc == 0 { 0 } else { self.scc_ends[scc - 1] as usize };
            let end = self.scc_ends[scc] as usize;
            stamp += 1;
            for &node in &self.scc_nodes[start..end] {
                self.member[node as usize] = stamp;
            }
            // The distinct values the component receives from outside: none, one, or several.
            let mut outside = Inst::NONE;
            let mut several = false;
            self.set_nodes.clear();
            for &node in &self.scc_nodes[start..end] {
                let mut inner = true;
                for &op in self.operands(node) {
                    let value = forward.resolve(op);
                    let op_node = self.node_of.get(value.index()).copied().unwrap_or(NONE);
                    if op_node != NONE && self.member[op_node as usize] == stamp {
                        continue;
                    }
                    inner = false;
                    if outside.is_none() {
                        outside = value;
                    } else if outside != value {
                        several = true;
                    }
                }
                if inner {
                    self.set_nodes.push(node);
                }
            }
            if outside.is_none() {
                continue;
            }
            if !several {
                for i in start..end {
                    let param = self.nodes[self.scc_nodes[i] as usize];
                    forward.set(param, outside);
                    self.replaced.push((param, outside));
                }
            } else if end - start > 1 && !self.set_nodes.is_empty() && depth < MAX_DEPTH {
                for &node in &self.set_nodes {
                    self.set_of[node as usize] = next_set;
                }
                self.search(next_set, depth + 1, forward);
                next_set += 1;
            }
        }
        for &param in &self.nodes {
            self.node_of[param.index()] = NONE;
        }
    }

    fn operands(&self, node: u32) -> &[Inst] {
        &self.ops[self.ops_start[node as usize] as usize..self.ops_start[node as usize + 1] as usize]
    }

    /// Looks at what every parameter receives on its incoming edges and sorts it into one of
    /// three kinds:
    ///
    /// - it receives two different values that are not parameters: it is needed whatever
    ///   happens to other parameters, and is treated as an ordinary value from here on;
    /// - it receives one value that is not a parameter, and otherwise only itself: it is that
    ///   value (recorded as replaced at once);
    /// - it receives other parameters and at most one other value: a node of the search, with
    ///   its incoming values listed.
    fn collect(&mut self, func: &Function, cfg: &Cfg, forward: &mut Forward) {
        for block in func.blocks() {
            let count = func.num_params(block);
            let edges = cfg.pred_edges(block);
            if count == 0 || edges.iter().any(|&edge| func.edge_args(edge).len() != count) {
                continue;
            }
            for (position, param) in func.block_params(block).enumerate() {
                let start = self.ops.len();
                let mut plain = Inst::NONE;
                let mut several_plain = false;
                let mut other_param = false;
                for &edge in edges {
                    let value = forward.resolve(func.edge_args(edge)[position]);
                    if value == param {
                        continue;
                    }
                    self.ops.push(value);
                    if func.op(value) == Op::Param {
                        other_param = true;
                    } else if plain.is_none() {
                        plain = value;
                    } else if plain != value {
                        several_plain = true;
                        break;
                    }
                }
                if several_plain || !other_param {
                    self.ops.truncate(start);
                    if !several_plain && plain.is_some() {
                        forward.set(param, plain);
                        self.replaced.push((param, plain));
                    }
                    continue;
                }
                if self.node_of.len() <= param.index() {
                    self.node_of.resize(func.num_insts(), NONE);
                }
                self.node_of[param.index()] = self.nodes.len() as u32;
                self.nodes.push(param);
                self.ops_start.push(start as u32);
            }
        }
    }

    /// Finds the strongly connected components of the nodes in `set_nodes` (all of set `set`),
    /// over the edges "receives the value of", and pushes a frame listing them, operands first.
    fn search(&mut self, set: u32, depth: u32, forward: &Forward) {
        let first = self.scc_ends.len() as u32;
        let nodes_base = self.scc_nodes.len() as u32;
        for &node in &self.set_nodes {
            self.index[node as usize] = 0;
        }
        let mut counter = 0;
        for i in 0..self.set_nodes.len() {
            let root = self.set_nodes[i];
            if self.index[root as usize] != 0 {
                continue;
            }
            self.calls.clear();
            self.enter(root, &mut counter);
            while let Some(&mut (node, ref mut cursor)) = self.calls.last_mut() {
                let position = self.ops_start[node as usize] + *cursor;
                if position < self.ops_start[node as usize + 1] {
                    *cursor += 1;
                    let value = forward.resolve(self.ops[position as usize]);
                    let next = self.node_of.get(value.index()).copied().unwrap_or(NONE);
                    if next == NONE || self.set_of[next as usize] != set {
                        continue;
                    }
                    if self.index[next as usize] == 0 {
                        self.enter(next, &mut counter);
                    } else if self.on_stack[next as usize] {
                        self.low[node as usize] = self.low[node as usize].min(self.index[next as usize]);
                    }
                    continue;
                }
                self.calls.pop();
                if let Some(&(parent, _)) = self.calls.last() {
                    self.low[parent as usize] = self.low[parent as usize].min(self.low[node as usize]);
                }
                if self.low[node as usize] == self.index[node as usize] {
                    while let Some(member) = self.stack.pop() {
                        self.on_stack[member as usize] = false;
                        self.scc_nodes.push(member);
                        if member == node {
                            break;
                        }
                    }
                    self.scc_ends.push(self.scc_nodes.len() as u32);
                }
            }
        }
        let end = self.scc_ends.len() as u32;
        self.frames.push(Frame { next: first, end, first, nodes_base, depth });
    }

    fn enter(&mut self, node: u32, counter: &mut u32) {
        *counter += 1;
        self.index[node as usize] = *counter;
        self.low[node as usize] = *counter;
        self.on_stack[node as usize] = true;
        self.stack.push(node);
        self.calls.push((node, 0));
    }

    /// Removes the parameters `params` from their blocks and the matching argument from every
    /// incoming edge. `dropped(func, argument)` is called for each argument removed, before the
    /// removal. The parameters must have no remaining use; `cfg` must be current.
    pub(crate) fn remove_params(
        &mut self,
        func: &mut Function,
        cfg: &Cfg,
        params: &[Inst],
        mut dropped: impl FnMut(&Function, Inst),
    ) {
        // Group by block without sorting the caller's list: mark, then sweep each block once.
        if self.node_of.len() < func.num_insts() {
            self.node_of.resize(func.num_insts(), NONE);
        }
        for &param in params {
            self.node_of[param.index()] = 0;
        }
        for &param in params {
            if self.node_of[param.index()] == NONE {
                continue; // its block was handled through an earlier parameter
            }
            let Some(block) = func.inst_block(param) else {
                self.node_of[param.index()] = NONE;
                continue;
            };
            self.removed.clear();
            for (position, candidate) in func.block_params(block).enumerate() {
                if self.node_of[candidate.index()] == 0 {
                    self.node_of[candidate.index()] = NONE;
                    self.removed.push(position as u32);
                }
            }
            for &edge in cfg.pred_edges(block) {
                // Highest position first, so the positions below stay valid.
                for &position in self.removed.iter().rev() {
                    if let Some(&arg) = func.edge_args(edge).get(position as usize) {
                        dropped(func, arg);
                        func.edge_remove_arg(edge, position as usize);
                    }
                }
            }
            // Collect the instructions before unlinking any of them.
            let first = self.nodes.len();
            self.nodes.extend(
                func.block_params(block)
                    .enumerate()
                    .filter(|(position, _)| self.removed.binary_search(&(*position as u32)).is_ok())
                    .map(|(_, param)| param),
            );
            for i in first..self.nodes.len() {
                func.remove_param(self.nodes[i]);
            }
            self.nodes.truncate(first);
        }
    }
}
