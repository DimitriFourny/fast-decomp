//! Adjustments of the finished tree that the resolved transfers show to be free.
//!
//! The placement decides from dominators which nodes follow an `if`. When the `if` jumps over
//! those nodes to a later node of the same body and nothing but its own other arm falls into
//! them, they can just as well be that arm's body: the jump becomes the fallthrough, the arm
//! enters its body, and what the moved nodes fall into is unchanged (what follows the `if` is
//! what followed them). Everything else that reached them did so by a jump, which does not
//! depend on where its label is. After a change the transfers are derived again.

use fd_core::IdxVec;
use fd_ir::{Block, Edge, Function};

use crate::regions::{CondExit, Node, NodeId, Regions, Transfer};

/// How far past an `if` the node its jump goes to is looked for.
const SCAN_LIMIT: usize = 64;

pub(crate) struct Refiner<'a> {
    pub func: &'a Function,
    pub out: &'a mut Regions,
    pub max_depth: u32,
    /// Per block: edges into it that fall through (`Transfer::Next`).
    pub next_in: &'a mut IdxVec<Block, u32>,
    /// Per node: the height of its subtree (0 for a node without bodies).
    pub height: &'a mut IdxVec<NodeId, u32>,
    pub exits: &'a mut Vec<(Edge, CondExit)>,
    pub changed: bool,
}

impl Refiner<'_> {
    pub fn run(&mut self) {
        let func = self.func;
        self.next_in.reset(func.num_blocks(), 0);
        for block in func.blocks() {
            for edge in func.block_succs(block) {
                if self.out.transfers[edge] == Transfer::Next {
                    self.next_in[func.edge_target(edge)] += 1;
                }
            }
        }
        self.height.reset(self.out.num_nodes(), 0);
        let root = self.out.root;
        self.out.root = self.body(root, 0);
    }

    /// Refines the body that starts at `first`, nested at `depth`, children first. Returns
    /// its first node.
    fn body(&mut self, first: NodeId, depth: u32) -> NodeId {
        let mut at = first;
        while let Some(node) = at.expand() {
            at = self.out.next[node];
            let height = match self.out.nodes[node] {
                Node::Block { .. } => 0,
                Node::If { head, cond, then_body, else_body } => {
                    let then_body = self.body(then_body, depth + 1);
                    let else_body = self.body(else_body, depth + 1);
                    self.out.nodes[node] = Node::If { head, cond, then_body, else_body };
                    1 + self.body_height(then_body).max(self.body_height(else_body))
                }
                Node::Switch { first_case, num_cases, .. } => {
                    let mut height = 0;
                    for index in first_case as usize..(first_case + num_cases) as usize {
                        let body = self.out.cases[index].body;
                        let body = self.body(body, depth + 1);
                        self.out.cases[index].body = body;
                        height = height.max(1 + self.body_height(body));
                    }
                    height
                }
                Node::Loop { index, body } => {
                    let body = self.body(body, depth + 1);
                    self.out.nodes[node] = Node::Loop { index, body };
                    1 + self.body_height(body)
                }
            };
            self.height[node] = height;
        }
        self.adopt(first, depth);
        first
    }

    fn body_height(&self, first: NodeId) -> u32 {
        self.out.body(first).map(|node| self.height[node]).max().unwrap_or(0)
    }

    /// Moves the nodes an `if` of this body jumps over into its other arm, wherever that is
    /// free (see the module comment).
    fn adopt(&mut self, first: NodeId, depth: u32) {
        let mut at = first;
        while let Some(node) = at.expand() {
            at = self.out.next[node];
            let Some((side, target, follower)) = self.jump_over(node) else { continue };
            // The run of nodes from `follower` up to the node that starts with `target`.
            let mut last = follower;
            let mut height = self.height[follower];
            let mut found = None;
            for _ in 0..SCAN_LIMIT {
                match self.out.next[last].expand() {
                    Some(next) if self.out.entry_block(next) == target => {
                        found = Some(next);
                        break;
                    }
                    Some(next) => {
                        last = next;
                        height = height.max(self.height[next]);
                    }
                    None => break,
                }
            }
            let Some(rest) = found else { continue };
            if depth + 1 + height > self.max_depth {
                continue;
            }
            self.out.next[last] = NodeId::NONE;
            self.out.next[node] = rest;
            let Node::If { head, cond, then_body, else_body } = self.out.nodes[node] else { continue };
            let (then_body, else_body) =
                if side == 0 { (follower, else_body) } else { (then_body, follower) };
            self.out.nodes[node] = Node::If { head, cond, then_body, else_body };
            self.height[node] = self.height[node].max(1 + height);
            // The jump now falls through.
            self.next_in[target] += 1;
            self.changed = true;
            // The moved nodes form a new body, which may hold the same pattern.
            self.adopt(follower, depth + 1);
            at = rest;
        }
    }

    /// For an `if` without bodies whose one arm falls into the next node and whose other arm
    /// is a `goto`: the side that falls through, the other arm's target and the next node, when
    /// the arm's edges are the only fallthrough into that node.
    fn jump_over(&mut self, node: NodeId) -> Option<(usize, Block, NodeId)> {
        let Node::If { cond, then_body: NodeId::NONE, else_body: NodeId::NONE, .. } = self.out.nodes[node]
        else {
            return None;
        };
        let follower = self.out.next[node].expand()?;
        let next = self.out.entry_block(follower);
        let mut exits = core::mem::take(self.exits);
        exits.clear();
        self.out.for_each_cond_exit(self.func, cond, &mut |edge, exit| exits.push((edge, exit)));
        let mut target = [Block::NONE; 2];
        let mut count = [0u32; 2];
        let mut jumps = [false; 2];
        let mut gotos = [false; 2];
        for &(edge, exit) in &exits {
            let side = match exit {
                CondExit::Then => 0,
                CondExit::Else => 1,
                CondExit::Operand(_) => continue,
            };
            target[side] = self.func.edge_target(edge);
            count[side] += 1;
            jumps[side] |= self.out.transfers[edge] != Transfer::Next;
            gotos[side] |= self.out.transfers[edge] == Transfer::Goto;
        }
        *self.exits = exits;
        let side = (0..2).find(|&side| target[side] == next && !jumps[side])?;
        let other = target[1 - side];
        // A plain `break` or `continue` reads as well as the nesting; only a `goto` is replaced.
        let free = gotos[1 - side] && other != next && self.next_in[next] == count[side];
        free.then_some((side, other, follower))
    }
}
