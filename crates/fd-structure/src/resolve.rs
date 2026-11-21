//! Derives the transfer of every edge from the finished tree, then the loop forms.
//!
//! The rules are purely lexical. For an edge to block `T` leaving a place in the tree:
//!
//! 1. `Next` when `T` is where control continues from that place anyway;
//! 2. otherwise `Break`/`Continue` of the innermost enclosing loop or switch that is followed by
//!    `T`, or whose loop starts at `T`;
//! 3. otherwise `Goto`.
//!
//! Because the tree is given, every assignment is valid whatever shape the builder chose.

use fd_ir::{Block, Edge, Function};

use crate::build::StructureScratch;
use crate::regions::{CondExit, LoopForm, Node, NodeId, Regions, Transfer};

pub(crate) struct Resolver<'a> {
    pub func: &'a Function,
    pub out: &'a mut Regions,
    pub s: &'a mut StructureScratch,
    /// The innermost loop or switch around the node being resolved.
    pub breakable: NodeId,
    /// The innermost loop around it.
    pub loop_: NodeId,
}

impl Resolver<'_> {
    pub fn run(&mut self) {
        let n = self.func.num_blocks();
        self.out.labels.reset(n);
        self.s.brk.reset(n, (NodeId::NONE, 0));
        self.s.cnt.reset(n, (NodeId::NONE, 0));
        self.s.exits.clear();
        self.body(self.out.root, Block::NONE, 1);
        self.body(self.out.unreachable, Block::NONE, 1);
        self.loop_forms();
    }

    fn classify(&mut self, edge: Edge, cont: Block) -> Transfer {
        let target = self.func.edge_target(edge);
        if target == cont {
            return Transfer::Next;
        }
        let (brk, brk_depth) = self.s.brk[target];
        let (cnt, cnt_depth) = self.s.cnt[target];
        let transfer = match (brk.expand(), cnt.expand()) {
            (Some(node), None) => Transfer::Break(node),
            (None, Some(node)) => Transfer::Continue(node),
            // Both lead there. Prefer what C prints without a label: a `break` of the innermost
            // loop or switch, a `continue` of the innermost loop; else the inner construct.
            (Some(brk), Some(cnt)) => {
                if brk == self.breakable || (cnt != self.loop_ && brk_depth >= cnt_depth) {
                    Transfer::Break(brk)
                } else {
                    Transfer::Continue(cnt)
                }
            }
            (None, None) => Transfer::Goto,
        };
        // What C can only write as a `goto` needs a label on its target.
        let plain = match transfer {
            Transfer::Break(node) => node == self.breakable,
            Transfer::Continue(node) => node == self.loop_,
            _ => false,
        };
        if !plain {
            self.out.labels.insert(target);
        }
        transfer
    }

    /// Resolves the edges of an arm: into its body when it has one, else a transfer.
    fn arm(&mut self, edge: Edge, body: NodeId, cont: Block) {
        let transfer = if body.is_some() { Transfer::Next } else { self.classify(edge, cont) };
        self.out.transfers[edge] = transfer;
    }

    fn body(&mut self, first: NodeId, cont_after: Block, depth: u32) {
        let mut at = first;
        while let Some(node) = at.expand() {
            at = self.out.next[node];
            let cont = match at.expand() {
                Some(next) => self.out.entry_block(next),
                None => cont_after,
            };
            match self.out.nodes[node] {
                Node::Block { block } => {
                    if let Some(edge) = self.s.term[block].jump_edge() {
                        self.out.transfers[edge] = self.classify(edge, cont);
                    }
                }
                Node::If { cond, then_body, else_body, .. } => {
                    let base = self.s.exits.len();
                    let mut exits = core::mem::take(&mut self.s.exits);
                    self.out.for_each_cond_exit(self.func, cond, &mut |edge, exit| exits.push((edge, exit)));
                    for &(edge, exit) in &exits[base..] {
                        match exit {
                            CondExit::Then => self.arm(edge, then_body, cont),
                            CondExit::Else => self.arm(edge, else_body, cont),
                            CondExit::Operand(_) => self.out.transfers[edge] = Transfer::Operand,
                        }
                    }
                    exits.truncate(base);
                    self.s.exits = exits;
                    self.body(then_body, cont, depth + 1);
                    self.body(else_body, cont, depth + 1);
                }
                Node::Switch { first_case, num_cases, .. } => {
                    let saved = self.enter(node, cont, depth);
                    let outer = core::mem::replace(&mut self.breakable, node);
                    for position in 0..num_cases as usize {
                        let index = first_case as usize + position;
                        let case = self.out.cases[index];
                        // A case body ends the switch unless it falls into the next body.
                        let next_body = match self.out.cases.get(index + 1) {
                            Some(next) if case.falls_through && position + 1 < num_cases as usize => {
                                next.body
                            }
                            _ => NodeId::NONE,
                        };
                        let case_cont = next_body.expand().map_or(cont, |body| self.out.entry_block(body));
                        for i in 0..case.num_edges {
                            let edge = self.out.case_edges[(case.first_edge + i) as usize];
                            self.arm(edge, case.body, case_cont);
                        }
                        self.body(case.body, case_cont, depth + 1);
                    }
                    self.breakable = outer;
                    self.leave(cont, saved);
                }
                Node::Loop { index, body } => {
                    let header = self.out.entry_block(node);
                    // Jumps to the loop's tail from anywhere in the body are its `continue`s;
                    // without a tail, jumps to the header are.
                    let continue_target =
                        match body.expand().map(|first| self.loop_tail(index as usize, first)) {
                            Some((_, tail, true)) => tail,
                            _ => header,
                        };
                    if let Some(info) = self.out.loops.get_mut(index as usize) {
                        info.continue_target = continue_target;
                    }
                    let saved = self.enter(node, cont, depth);
                    let saved_cnt = match self.s.cnt.get_mut(continue_target) {
                        Some(slot) => core::mem::replace(slot, (node, depth)),
                        None => (NodeId::NONE, 0),
                    };
                    let outer = (self.breakable, self.loop_);
                    (self.breakable, self.loop_) = (node, node);
                    self.body(body, header, depth + 1);
                    (self.breakable, self.loop_) = outer;
                    if let Some(slot) = self.s.cnt.get_mut(continue_target) {
                        *slot = saved_cnt;
                    }
                    self.leave(cont, saved);
                }
            }
        }
    }

    /// Makes `node` the innermost construct that a jump to `follow` leaves.
    fn enter(&mut self, node: NodeId, follow: Block, depth: u32) -> (NodeId, u32) {
        match self.s.brk.get_mut(follow) {
            Some(slot) => core::mem::replace(slot, (node, depth)),
            None => (NodeId::NONE, 0),
        }
    }

    fn leave(&mut self, follow: Block, saved: (NodeId, u32)) {
        if let Some(slot) = self.s.brk.get_mut(follow) {
            *slot = saved;
        }
    }

    /// The transfer shared by the edges of one arm of a body-less `if`, if they agree.
    fn arm_transfers(&mut self, node: NodeId) -> Option<[Option<Transfer>; 2]> {
        let Node::If { cond, then_body: NodeId::NONE, else_body: NodeId::NONE, .. } = self.out.nodes[node]
        else {
            return None;
        };
        let mut arms: [Option<Transfer>; 2] = [None, None];
        let mut agree = true;
        let out = &*self.out;
        out.for_each_cond_exit(self.func, cond, &mut |edge, exit| {
            let side = match exit {
                CondExit::Then => 0,
                CondExit::Else => 1,
                CondExit::Operand(_) => return,
            };
            let transfer = out.transfers[edge];
            agree &= arms[side].is_none_or(|t| t == transfer);
            arms[side] = Some(transfer);
        });
        agree.then_some(arms)
    }

    /// The last node of the body of region loop `index`, the block that heads it, and whether
    /// every back edge of the loop leaves from that node: then it is the loop's tail.
    fn loop_tail(&self, index: usize, first: NodeId) -> (NodeId, Block, bool) {
        let mut last = first;
        while let Some(next) = self.out.next[last].expand() {
            last = next;
        }
        let tail = match self.out.nodes[last] {
            Node::Block { block } => block,
            Node::If { head, .. } | Node::Switch { head, .. } => head,
            Node::Loop { .. } => Block::NONE,
        };
        let single = match self.s.region_loops.get(index) {
            Some(&forest_loop) if tail.is_some() => {
                self.s.loops.latches(forest_loop).iter().all(|&latch| self.s.cond_head_of(latch) == tail)
            }
            _ => false,
        };
        (last, tail, single)
    }

    /// Recognises the `while` and `do-while` shapes and the step of every loop.
    fn loop_forms(&mut self) {
        for index in 0..self.out.loops.len() {
            let info = self.out.loops[index];
            let Node::Loop { body, .. } = self.out.nodes[info.node] else { continue };
            let Some(first) = body.expand() else { continue };
            let leave = Some(Transfer::Break(info.node));
            let mut form = LoopForm::Endless;

            // `while`: the header only tests, one way out of the loop, the other onwards.
            if let Some(arms) = self.arm_transfers(first)
                && self.out.entry_block(first) == info.header
                && self.s.cond_blocks_valid
                && self.s.cond_blocks.contains(info.header)
                && ((arms[0] == leave && arms[1] == Some(Transfer::Next))
                    || (arms[1] == leave && arms[0] == Some(Transfer::Next)))
            {
                form = LoopForm::While;
            }

            let (last, tail, single_tail) = self.loop_tail(index, first);

            // `do-while`: the last node only tests, one way back to the header, the other out.
            if form == LoopForm::Endless
                && single_tail
                && let Some(arms) = self.arm_transfers(last)
            {
                let repeats = |arm: Option<Transfer>| {
                    arm == Some(Transfer::Next) || arm == Some(Transfer::Continue(info.node))
                };
                if (repeats(arms[0]) && arms[1] == leave) || (repeats(arms[1]) && arms[0] == leave) {
                    form = LoopForm::DoWhile;
                }
            }

            let continue_target = if single_tail { tail } else { info.header };
            let step = match self.out.nodes[last] {
                Node::Block { block } if form == LoopForm::While && continue_target == block => block,
                _ => Block::NONE,
            };
            let info = &mut self.out.loops[index];
            info.form = form;
            info.continue_target = continue_target;
            info.step = step;
        }
    }
}
