//! The region tree: the output of structuring and the input of emission.
//!
//! `docs/internals/STRUCTURE.md` is the normative description. In short: a *body* is a list of nodes
//! executed in order; a node is a block, an `if`, a `switch` or a loop; every CFG edge has one
//! [`Transfer`] saying how the tree expresses it.

use fd_core::{BitSet, IdxVec, define_id};
use fd_ir::{Block, Edge, Function, Op};

define_id! {
    /// A node of the region tree.
    pub struct NodeId = "n";
}

define_id! {
    /// A node of a condition tree.
    pub struct CondId = "c";
}

/// One statement-level region. Bodies are given by their first node ([`NodeId::NONE`] for an
/// empty body) and continue through [`Regions::next`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Node {
    /// The instructions of `block`, whose terminator is a `Jump` (then the transfer of its edge
    /// follows) or has no successor (`Return`, `TailCall`, `Trap`, `Unreachable`, `IndirectJump`).
    Block { block: Block },
    /// The instructions of `head`, then the test `cond`; `then_body` runs when it is true.
    /// A missing body means the arm consists of the transfer of its edges alone.
    If { head: Block, cond: CondId, then_body: NodeId, else_body: NodeId },
    /// The instructions of `head`, then its `Switch`. Cases are in [`Regions::cases`]. A case
    /// that completes leaves the switch, unless it is marked [`Case::falls_through`].
    Switch { head: Block, first_case: u32, num_cases: u32 },
    /// `for (;;) { body }`: reaching the end of the body starts it again. `index` names the
    /// loop's [`LoopInfo`].
    Loop { index: u32, body: NodeId },
}

/// A condition over the `Branch` terminators of blocks, with short-circuit evaluation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cond {
    /// True when `block`'s branch takes its first edge (its condition value is 1); the opposite
    /// when `negated`. A leaf other than the first of its tree also evaluates the block's
    /// instructions, which are then all pure (see `condition_blocks`).
    Leaf {
        block: Block,
        negated: bool,
    },
    Not(CondId),
    /// The second operand is evaluated only when the first is true.
    And(CondId, CondId),
    /// The second operand is evaluated only when the first is false.
    Or(CondId, CondId),
}

/// Where an edge leaving a condition leaf goes inside its `if`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CondExit {
    /// The condition is true: the `then` arm.
    Then,
    /// The condition is false: the `else` arm.
    Else,
    /// Evaluation continues with the operand headed by this block.
    Operand(Block),
}

/// One case of a `switch`: the switch edges that share it and, optionally, the body they enter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Case {
    pub(crate) first_edge: u32,
    pub(crate) num_edges: u32,
    /// The case body, or [`NodeId::NONE`] when the case is the transfer of its edges alone.
    pub body: NodeId,
    /// The end of this case's body continues into the body of the next case instead of leaving
    /// the switch. Both cases then have a body, and the next one's block takes no parameters.
    pub falls_through: bool,
}

/// How the tree expresses one CFG edge. The block arguments of the edge are copied at the place
/// of the transfer, before it is performed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transfer {
    /// No transfer recorded: an edge id that belongs to no live terminator.
    Unset,
    /// The target is where control continues anyway: the body the arm or case owns, the next
    /// node, what follows the enclosing `if` or switch, the next case after a case that falls
    /// through, or the start of the enclosing loop body. No jump is needed.
    Next,
    /// Leave the loop or switch `node`: continue with whatever follows it.
    Break(NodeId),
    /// Go to the continue target of the loop `node` ([`LoopInfo::continue_target`]): its header,
    /// or the tail its back edges leave from.
    Continue(NodeId),
    /// Jump to the label of the target block.
    Goto,
    /// Inside a condition: the edge enters the next operand. It carries no arguments.
    Operand,
}

/// The surface forms a loop may be printed in. The tree itself is always the endless form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopForm {
    /// `for (;;) { body }`.
    Endless,
    /// The first node of the body is an `if` on the header that only chooses between leaving
    /// the loop and going on, and the header is a condition block: `while (c) { rest }`.
    While,
    /// The last node of the body is an `if` that only chooses between repeating and leaving,
    /// and no other edge repeats the loop: `do { rest; head's instructions } while (c)`.
    DoWhile,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LoopInfo {
    /// The `Loop` node.
    pub node: NodeId,
    /// The first block of the body.
    pub header: Block,
    pub form: LoopForm,
    /// Where `Transfer::Continue` of this loop goes. When every back edge leaves from the last
    /// node of the body (the loop's *tail*), it is the block heading that node; else the header.
    pub continue_target: Block,
    /// For a `While` loop: the block that ends the body with the only jump back to the header
    /// (the `step` of a `for`), or [`Block::NONE`].
    pub step: Block,
}

/// The region tree of one function. `clear()` keeps every allocation.
#[derive(Clone, Debug)]
pub struct Regions {
    pub(crate) nodes: IdxVec<NodeId, Node>,
    pub(crate) next: IdxVec<NodeId, NodeId>,
    /// Per node: it is a copy of a block that also occurs elsewhere (see [`Regions::is_copy`]).
    pub(crate) copy: IdxVec<NodeId, bool>,
    pub(crate) conds: IdxVec<CondId, Cond>,
    pub(crate) cases: Vec<Case>,
    pub(crate) case_edges: Vec<Edge>,
    pub(crate) loops: Vec<LoopInfo>,
    pub(crate) transfers: IdxVec<Edge, Transfer>,
    pub(crate) labels: BitSet<Block>,
    pub(crate) block_node: IdxVec<Block, NodeId>,
    pub(crate) root: NodeId,
    pub(crate) unreachable: NodeId,
    pub(crate) flat: bool,
}

impl Default for Regions {
    fn default() -> Self {
        Self::new()
    }
}

impl Regions {
    pub fn new() -> Self {
        Regions {
            nodes: IdxVec::new(),
            next: IdxVec::new(),
            copy: IdxVec::new(),
            conds: IdxVec::new(),
            cases: Vec::new(),
            case_edges: Vec::new(),
            loops: Vec::new(),
            transfers: IdxVec::new(),
            labels: BitSet::new(),
            block_node: IdxVec::new(),
            root: NodeId::NONE,
            unreachable: NodeId::NONE,
            flat: false,
        }
    }

    /// Empties the tree and keeps the allocations.
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.next.clear();
        self.copy.clear();
        self.conds.clear();
        self.cases.clear();
        self.case_edges.clear();
        self.loops.clear();
        self.transfers.clear();
        self.labels.reset(0);
        self.block_node.clear();
        self.root = NodeId::NONE;
        self.unreachable = NodeId::NONE;
        self.flat = false;
    }

    /// Prepares an empty tree for a function with the given table sizes.
    pub(crate) fn reset(&mut self, func: &Function) {
        self.clear();
        self.transfers.reset(func.num_edges(), Transfer::Unset);
        self.labels.reset(func.num_blocks());
        self.block_node.reset(func.num_blocks(), NodeId::NONE);
    }

    /// First node of the function body: the blocks reachable from the entry.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// First node of the list of blocks unreachable from the entry, in block order. They are
    /// kept apart, one flat node per block, every edge a `goto`.
    pub fn unreachable_root(&self) -> NodeId {
        self.unreachable
    }

    /// The function was not structured (size cut-off): the body is the plain list of blocks.
    pub fn is_flat(&self) -> bool {
        self.flat
    }

    pub fn num_nodes(&self) -> usize {
        self.nodes.len()
    }

    pub fn node(&self, id: NodeId) -> Node {
        self.nodes[id]
    }

    /// The node after `id` in its body.
    pub fn next(&self, id: NodeId) -> Option<NodeId> {
        self.next[id].expand()
    }

    /// The nodes of the body that starts at `first`.
    pub fn body(&self, first: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut at = first;
        core::iter::from_fn(move || {
            let node = at.expand()?;
            at = self.next[node];
            Some(node)
        })
    }

    pub fn cond(&self, id: CondId) -> Cond {
        self.conds[id]
    }

    /// The cases of a `Switch` node, in the order they are laid out. Empty for other nodes.
    pub fn cases(&self, node: NodeId) -> &[Case] {
        match self.nodes[node] {
            Node::Switch { first_case, num_cases, .. } => {
                &self.cases[first_case as usize..][..num_cases as usize]
            }
            _ => &[],
        }
    }

    /// The switch edges of a case, in edge order. The case value of an edge is
    /// `func.edge(edge).case`; the default edge is the last edge of the terminator.
    pub fn case_edges(&self, case: &Case) -> &[Edge] {
        &self.case_edges[case.first_edge as usize..][..case.num_edges as usize]
    }

    pub fn loops(&self) -> &[LoopInfo] {
        &self.loops
    }

    /// The loop record of a `Loop` node.
    pub fn loop_info(&self, node: NodeId) -> Option<&LoopInfo> {
        match self.nodes[node] {
            Node::Loop { index, .. } => self.loops.get(index as usize),
            _ => None,
        }
    }

    /// How the tree expresses `edge`.
    pub fn transfer(&self, edge: Edge) -> Transfer {
        self.transfers.get(edge).copied().unwrap_or(Transfer::Unset)
    }

    /// Whether `block` needs a label in front of its own instructions: it is the target of a
    /// `Goto`, or of a `Break` or `Continue` that C cannot write without one (not of the
    /// innermost enclosing loop or switch, respectively loop).
    pub fn has_label(&self, block: Block) -> bool {
        self.labels.contains(block)
    }

    /// Whether `node` is a *copy*: a `Block` node of a block that also occurs elsewhere in the
    /// tree. Copies are made of small blocks that end the function (and of the jump blocks
    /// leading to them), so that each way into them runs its own copy instead of jumping to a
    /// shared one. A copy executes exactly what the block executes; only the place differs.
    /// Every block has exactly one occurrence that is not a copy, [`Regions::node_of`]; a label
    /// ([`Regions::has_label`]) stands in front of that occurrence only.
    pub fn is_copy(&self, node: NodeId) -> bool {
        self.copy.get(node).copied().unwrap_or(false)
    }

    /// The node that holds `block`: its `Block` node, the `If` or `Switch` it heads, or the
    /// `If` whose condition evaluates it. For a block with copies, the occurrence that is not
    /// a copy.
    pub fn node_of(&self, block: Block) -> Option<NodeId> {
        self.block_node.get(block).and_then(|n| n.expand())
    }

    /// The first block a node executes.
    pub fn entry_block(&self, mut node: NodeId) -> Block {
        loop {
            match self.nodes[node] {
                Node::Block { block } => return block,
                Node::If { head, .. } | Node::Switch { head, .. } => return head,
                Node::Loop { body, .. } => match body.expand() {
                    Some(first) => node = first,
                    None => return Block::NONE,
                },
            }
        }
    }

    /// The first leaf of a condition: the block whose instructions run first.
    pub fn cond_head(&self, mut cond: CondId) -> Block {
        loop {
            match self.conds[cond] {
                Cond::Leaf { block, .. } => return block,
                Cond::Not(inner) | Cond::And(inner, _) | Cond::Or(inner, _) => cond = inner,
            }
        }
    }

    /// Calls `f` with every edge that leaves a leaf of `cond` and where it goes: an arm of the
    /// `if`, or the next operand. Leaves are visited in evaluation order, the taken edge of a
    /// branch before the other.
    pub fn for_each_cond_exit(&self, func: &Function, cond: CondId, f: &mut impl FnMut(Edge, CondExit)) {
        self.cond_exits(func, cond, CondExit::Then, CondExit::Else, f);
    }

    fn cond_exits(
        &self,
        func: &Function,
        cond: CondId,
        on_true: CondExit,
        on_false: CondExit,
        f: &mut impl FnMut(Edge, CondExit),
    ) {
        match self.conds[cond] {
            Cond::Leaf { block, negated } => {
                let Some((taken, not_taken)) = branch_edges(func, block) else { return };
                let (on_taken, on_not_taken) =
                    if negated { (on_false, on_true) } else { (on_true, on_false) };
                f(taken, on_taken);
                f(not_taken, on_not_taken);
            }
            Cond::Not(inner) => self.cond_exits(func, inner, on_false, on_true, f),
            Cond::And(first, second) => {
                self.cond_exits(func, first, CondExit::Operand(self.cond_head(second)), on_false, f);
                self.cond_exits(func, second, on_true, on_false, f);
            }
            Cond::Or(first, second) => {
                self.cond_exits(func, first, on_true, CondExit::Operand(self.cond_head(second)), f);
                self.cond_exits(func, second, on_true, on_false, f);
            }
        }
    }

    // ---- construction ----

    pub(crate) fn push_node(&mut self, node: Node) -> NodeId {
        self.next.push(NodeId::NONE);
        self.copy.push(false);
        self.nodes.push(node)
    }
}

/// The two edges of a block that ends in a `Branch`: taken, not taken.
pub(crate) fn branch_edges(func: &Function, block: Block) -> Option<(Edge, Edge)> {
    let term = func.terminator(block)?;
    if func.op(term) != Op::Branch {
        return None;
    }
    let mut edges = func.succ_edges(term);
    Some((edges.next()?, edges.next()?))
}

/// The only edge of a block that ends in a `Jump`.
pub(crate) fn jump_edge(func: &Function, block: Block) -> Option<Edge> {
    let term = func.terminator(block)?;
    if func.op(term) != Op::Jump {
        return None;
    }
    func.succ_edges(term).next()
}

/// Appends nodes to a body.
#[derive(Clone, Copy)]
pub(crate) struct ListBuilder {
    pub first: NodeId,
    last: NodeId,
}

impl ListBuilder {
    pub fn new() -> Self {
        ListBuilder { first: NodeId::NONE, last: NodeId::NONE }
    }

    pub fn push(&mut self, regions: &mut Regions, node: NodeId) {
        match self.last.expand() {
            Some(last) => regions.next[last] = node,
            None => self.first = node,
        }
        self.last = node;
    }
}
