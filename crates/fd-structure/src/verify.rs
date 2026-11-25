//! Proves that a region tree represents a function's CFG exactly.
//!
//! The check is independent of how the tree was built. From the tree alone it derives, for every
//! edge of every block, the block that the edge's [`Transfer`] leads to (the next node, what
//! follows a loop or switch, a loop's continue target, a label) and compares it with the target
//! of the CFG edge. It also checks that every block and every edge occurs exactly once, that
//! condition operands are evaluated exactly when the CFG executes them and are condition blocks,
//! and that the annotations (`LoopInfo`, labels, `falls_through`) describe the tree.

use core::fmt;

use fd_core::BitSet;
use fd_ir::{Block, Cfg, Edge, Function, Op};

use crate::build::MAX_COND_DEPTH;
use crate::purity::condition_blocks_with;
use crate::regions::{Cond, CondId, LoopForm, Node, NodeId, Regions, Transfer};

/// What is wrong with a region tree. `node`, `block` and `edge` locate it when they apply;
/// `detail` says which check failed, and `reached` is where a wrong transfer leads instead of
/// the edge's target. [`RegionError::describe`] prints it with the blocks' machine addresses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RegionError {
    pub kind: RegionErrorKind,
    pub node: NodeId,
    pub block: Block,
    pub edge: Edge,
    pub detail: &'static str,
    pub reached: Block,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegionErrorKind {
    /// A node id out of range, or a node reached twice (shared or cyclic).
    BadNode,
    /// A block that occurs twice other than as a copy, is not live, is in the wrong list
    /// (reachable blocks belong to the body, the others to the unreachable list), or whose
    /// `node_of` is not its occurrence; or a copy that is not a `Block` or `If` node.
    BadBlock,
    /// A live block that occurs nowhere.
    MissingBlock,
    /// The node kind does not match the block's terminator.
    WrongTerminator,
    /// A malformed condition tree: bad id, too deep, or its first leaf is not the head.
    BadCondition,
    /// A later condition operand that has parameters, is not a condition block, or has an
    /// in-edge that is not an operand entry of this condition.
    BadOperand,
    /// An edge with no transfer, or with one that cannot stand where the edge is.
    BadTransfer,
    /// The transfer leads to another block than the CFG edge.
    WrongTarget,
    /// The edges of one arm or case differ in target or block arguments.
    MixedArm,
    /// A body is not entered by the edges of the arm or case that owns it.
    BodyNotEntered,
    /// A switch whose cases do not hold each edge of its terminator exactly once.
    BadCases,
    /// A `Break`/`Continue` naming a node that does not enclose the edge or has the wrong kind.
    BadJumpScope,
    /// A jump that C writes as `goto` (a `Goto`, or a `Break`/`Continue` of a construct that is
    /// not the innermost one) to a block without a label, or a label no such jump uses.
    BadLabel,
    /// A loop record that does not describe its node (header, form, continue target, step).
    BadLoopInfo,
    /// A `falls_through` flag on a case that cannot fall into the next one.
    BadFallthrough,
}

impl fmt::Display for RegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} (node {}, block {}, edge {})", self.kind, self.node, self.block, self.edge)?;
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        Ok(())
    }
}

impl RegionError {
    fn because(self, detail: &'static str) -> RegionError {
        RegionError { detail, ..self }
    }

    /// The error with the machine address of every block it names, and the node's kind and
    /// head: `WrongTarget: the transfer leads to another block than the edge's target; at if n12
    /// (head b4 @0x401a2c); edge e17 b6 @0x401a40 -> b9 @0x401a80, reaches b7 @0x401a52`.
    pub fn describe<'a>(&'a self, func: &'a Function, regions: &'a Regions) -> impl fmt::Display + 'a {
        Described { error: self, func, regions }
    }
}

struct Described<'a> {
    error: &'a RegionError,
    func: &'a Function,
    regions: &'a Regions,
}

impl Described<'_> {
    fn block(&self, f: &mut fmt::Formatter<'_>, block: Block) -> fmt::Result {
        let func = self.func;
        if block.index() >= func.num_blocks() {
            return write!(f, "{block} (no such block)");
        }
        // The first instruction with a machine address (parameters and copies may have none).
        let va = func.block_insts(block).map(|inst| func.inst_va(inst)).find(|&va| va != fd_ir::SYNTHETIC);
        match va {
            Some(va) => write!(f, "{block} @{:#x}", va.0),
            None => write!(f, "{block} (synthetic)"),
        }
    }
}

impl fmt::Display for Described<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (e, r, func) = (self.error, self.regions, self.func);
        write!(f, "{:?}", e.kind)?;
        if !e.detail.is_empty() {
            write!(f, ": {}", e.detail)?;
        }
        if let Some(node) = e.node.expand().filter(|node| node.index() < r.num_nodes()) {
            let (kind, head) = match r.node(node) {
                Node::Block { block } => ("block", block),
                Node::If { head, .. } => ("if", head),
                Node::Switch { head, .. } => ("switch", head),
                Node::Loop { index, .. } => {
                    ("loop", r.loops().get(index as usize).map_or(Block::NONE, |info| info.header))
                }
            };
            let copy = if r.is_copy(node) { " (a copy)" } else { "" };
            write!(f, "; at {kind} {node}{copy} (")?;
            self.block(f, head)?;
            f.write_str(")")?;
        }
        if e.block.is_some() && e.edge.is_none() {
            f.write_str("; block ")?;
            self.block(f, e.block)?;
        }
        if e.edge.is_some() && e.edge.index() < func.num_edges() {
            write!(f, "; edge {} ", e.edge)?;
            self.block(f, e.block)?;
            f.write_str(" -> ")?;
            self.block(f, func.edge_target(e.edge))?;
            if e.reached.is_some() {
                f.write_str(", reaches ")?;
                self.block(f, e.reached)?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for RegionError {}

/// Checks that `regions` represents `func` exactly; `cfg` must be up to date. Returns the first
/// violation found. Linear in the size of the tree and the function, times the nesting depth
/// for `Break`/`Continue` scopes.
pub fn verify_regions(func: &Function, cfg: &Cfg, regions: &Regions) -> Result<(), RegionError> {
    verify_regions_with(func, cfg, regions, &mut VerifyScratch::default())
}

/// [`verify_regions`] with reusable buffers, so that nothing is allocated in the steady state
/// (the pipeline checks every tree it prints).
pub fn verify_regions_with(
    func: &Function,
    cfg: &Cfg,
    regions: &Regions,
    scratch: &mut VerifyScratch,
) -> Result<(), RegionError> {
    let s = scratch;
    reset(&mut s.parent, regions.num_nodes(), NodeId::NONE);
    reset(&mut s.follow, regions.num_nodes(), Block::NONE);
    reset(&mut s.node_seen, regions.num_nodes(), false);
    reset(&mut s.block_seen, func.num_blocks(), false);
    reset(&mut s.edge_seen, func.num_edges(), false);
    reset(&mut s.operand_in, func.num_blocks(), 0);
    reset(&mut s.goto_target, func.num_blocks(), false);
    reset(&mut s.loop_seen, regions.loops().len(), false);
    s.exits.clear();
    condition_blocks_with(func, &mut s.cond_blocks, &mut s.escaped);
    Verifier { func, cfg, r: regions, s: &mut *s }.run()?;
    verify_loop_info(func, regions, &s.cond_blocks)
}

fn reset<T: Clone>(buffer: &mut Vec<T>, len: usize, value: T) {
    buffer.clear();
    buffer.resize(len, value);
}

/// Where an edge leaving a condition leaf goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dest {
    Then,
    Else,
    Operand(CondId),
}

/// The buffers of [`verify_regions_with`]; one per thread, reused.
#[derive(Default)]
pub struct VerifyScratch {
    parent: Vec<NodeId>,
    /// Per node: the block control reaches when the node completes.
    follow: Vec<Block>,
    node_seen: Vec<bool>,
    block_seen: Vec<bool>,
    edge_seen: Vec<bool>,
    /// Per block: number of operand-entry edges into it.
    operand_in: Vec<u32>,
    goto_target: Vec<bool>,
    cond_blocks: BitSet<Block>,
    escaped: BitSet<Block>,
    exits: Vec<(Block, Edge, Dest)>,
    loop_seen: Vec<bool>,
    /// The bodies still to walk: (first node, its parent, the block reached when it completes).
    stack: Vec<(NodeId, NodeId, Block)>,
}

impl VerifyScratch {
    pub fn new() -> VerifyScratch {
        VerifyScratch::default()
    }
}

struct Verifier<'a> {
    func: &'a Function,
    cfg: &'a Cfg,
    r: &'a Regions,
    s: &'a mut VerifyScratch,
}

type Check = Result<(), RegionError>;

fn error(kind: RegionErrorKind, node: NodeId, block: Block, edge: Edge) -> RegionError {
    RegionError { kind, node, block, edge, detail: "", reached: Block::NONE }
}

impl Verifier<'_> {
    fn run(&mut self) -> Check {
        use RegionErrorKind::*;
        self.walk(self.r.root(), true)?;
        self.walk(self.r.unreachable_root(), false)?;
        for block in self.func.blocks() {
            if !self.s.block_seen[block.index()] {
                return Err(error(MissingBlock, NodeId::NONE, block, Edge::NONE)
                    .because("no node holds this live block"));
            }
            if self.s.goto_target[block.index()] != self.r.has_label(block) {
                return Err(error(BadLabel, NodeId::NONE, block, Edge::NONE).because("label mismatch: a block that C jumps to by `goto` must have a label, and only such a block"));
            }
        }
        if self.s.loop_seen.iter().any(|&seen| !seen) {
            return Err(error(BadLoopInfo, NodeId::NONE, Block::NONE, Edge::NONE)
                .because("a loop record whose node is not in the tree"));
        }
        Ok(())
    }

    /// The first block `node` executes; fails on an empty loop body or a bad id.
    fn entry(&self, mut node: NodeId) -> Result<Block, RegionError> {
        for _ in 0..=self.r.num_nodes() {
            if node.index() >= self.r.num_nodes() {
                break;
            }
            match self.r.node(node) {
                Node::Block { block } => return Ok(block),
                Node::If { head, .. } | Node::Switch { head, .. } => return Ok(head),
                Node::Loop { body, .. } => node = body,
            }
        }
        Err(error(RegionErrorKind::BadNode, node, Block::NONE, Edge::NONE)
            .because("a node id out of range, or a loop whose body never reaches a block"))
    }

    /// Walks every body below `first`. The stack holds (first node of a body, its parent, the
    /// block reached when the body completes).
    fn walk(&mut self, first: NodeId, reachable: bool) -> Check {
        let mut stack = core::mem::take(&mut self.s.stack);
        stack.clear();
        stack.push((first, NodeId::NONE, Block::NONE));
        while let Some((first, parent, after)) = stack.pop() {
            let mut at = first;
            while let Some(node) = at.expand() {
                if node.index() >= self.r.num_nodes()
                    || core::mem::replace(&mut self.s.node_seen[node.index()], true)
                {
                    return Err(error(RegionErrorKind::BadNode, node, Block::NONE, Edge::NONE)
                        .because("a node id out of range, or a node reached twice"));
                }
                at = self.r.next(node).unwrap_or(NodeId::NONE);
                let follow = match at.expand() {
                    Some(next) => self.entry(next)?,
                    None => after,
                };
                self.s.parent[node.index()] = parent;
                self.s.follow[node.index()] = follow;
                self.node(node, follow, reachable, &mut stack)?;
            }
        }
        self.s.stack = stack;
        Ok(())
    }

    /// Records an occurrence of `block` at `node`. A copy may repeat a block; every other
    /// occurrence is the only one, and the one `node_of` names.
    fn claim_block(&mut self, node: NodeId, block: Block, reachable: bool, terminator: Option<Op>) -> Check {
        use RegionErrorKind::*;
        let copy = self.r.is_copy(node);
        if !self.func.is_block_live(block)
            || self.cfg.is_reachable(block) != reachable
            || (copy && !matches!(self.r.node(node), Node::Block { .. } | Node::If { .. }))
            || (!copy
                && (core::mem::replace(&mut self.s.block_seen[block.index()], true)
                    || self.r.node_of(block) != Some(node)))
        {
            return Err(error(BadBlock, node, block, Edge::NONE).because("the block is dead, in the wrong list (reachable or not), occurs twice as an original, is not where `node_of` says, or is a copy in a node other than a block or an if"));
        }
        let op = self.func.terminator(block).map(|t| self.func.op(t));
        let matches = match terminator {
            Some(expected) => op == Some(expected),
            None => !matches!(op, Some(Op::Branch | Op::Switch)),
        };
        if matches {
            Ok(())
        } else {
            Err(error(WrongTerminator, node, block, Edge::NONE)
                .because("the node kind does not match the block's terminator"))
        }
    }

    fn node(
        &mut self,
        node: NodeId,
        follow: Block,
        reachable: bool,
        stack: &mut Vec<(NodeId, NodeId, Block)>,
    ) -> Check {
        use RegionErrorKind::*;
        match self.r.node(node) {
            Node::Block { block } => {
                self.claim_block(node, block, reachable, None)?;
                if let Some(edge) = self.func.block_succs(block).next() {
                    self.transfer(edge, node, block, follow, false)?;
                }
            }
            Node::If { head, cond, then_body, else_body } => {
                self.s.exits.clear();
                self.cond(cond, Dest::Then, Dest::Else, 1, node)?;
                let exits = core::mem::take(&mut self.s.exits);
                if exits.first().map(|e| e.0) != Some(head) {
                    return Err(error(BadCondition, node, head, Edge::NONE)
                        .because("the first leaf of the condition is not the head of the if"));
                }
                let mut arm_first: [Option<Edge>; 2] = [None, None];
                for (index, &(block, edge, dest)) in exits.iter().enumerate() {
                    // Each leaf contributes its two edges, taken first.
                    if index % 2 == 0 {
                        self.claim_block(node, block, reachable, Some(Op::Branch))?;
                        if block != head
                            && (self.func.num_params(block) != 0 || !self.s.cond_blocks.contains(block))
                        {
                            return Err(error(BadOperand, node, block, Edge::NONE).because(
                                "a condition operand with parameters, or that is not a condition block",
                            ));
                        }
                    }
                    let target = self.func.edge_target(edge);
                    match dest {
                        Dest::Operand(operand) => {
                            let entered = self.cond_head(operand, node)?;
                            if target != entered
                                || self.r.transfer(edge) != Transfer::Operand
                                || !self.func.edge_args(edge).is_empty()
                            {
                                return Err(error(BadTransfer, node, block, edge).because("an edge between condition leaves that is not an `Operand` transfer without arguments into the operand short-circuit evaluation reaches"));
                            }
                            self.s.operand_in[entered.index()] += 1;
                        }
                        Dest::Then | Dest::Else => {
                            let side = usize::from(dest == Dest::Else);
                            let body = [then_body, else_body][side];
                            self.arm_edge(edge, &mut arm_first[side], body, node, block, follow, false)?;
                        }
                    }
                }
                for &(block, edge, _) in exits.iter().step_by(2) {
                    if block != head
                        && self.s.operand_in[block.index()] as usize != self.cfg.preds(block).len()
                    {
                        return Err(error(BadOperand, node, block, edge).because("a condition operand entered by an edge that is not an operand entry of this condition"));
                    }
                }
                // A copy of this `if` counts its operand entries afresh.
                for &(block, _, _) in exits.iter().step_by(2) {
                    self.s.operand_in[block.index()] = 0;
                }
                self.s.exits = exits;
                stack.push((then_body, node, follow));
                stack.push((else_body, node, follow));
            }
            Node::Switch { head, .. } => {
                self.claim_block(node, head, reachable, Some(Op::Switch))?;
                let cases = self.r.cases(node);
                let term_edges = self.func.block_succs(head);
                let (low, count) =
                    term_edges.fold((u32::MAX, 0usize), |(low, n), e| (low.min(e.as_u32()), n + 1));
                let mut covered = 0;
                for (position, case) in cases.iter().enumerate() {
                    // A case ends the switch, unless it is marked as falling into the next
                    // case: then both have a body and the next one takes no block arguments
                    // (the copies of its case edges would run on the way).
                    let case_follow = if case.falls_through {
                        let next = cases.get(position + 1).map_or(NodeId::NONE, |next| next.body);
                        let entry = match next.expand() {
                            Some(next) if case.body.is_some() => self.entry(next)?,
                            _ => return Err(error(BadFallthrough, node, head, Edge::NONE).because("a case marked as falling through without a body, or into a next case without one")),
                        };
                        if self.func.num_params(entry) != 0 {
                            return Err(error(BadFallthrough, node, head, Edge::NONE)
                                .because("a case falls into a case whose block takes parameters"));
                        }
                        entry
                    } else {
                        follow
                    };
                    let edges = self.r.case_edges(case);
                    if edges.is_empty() {
                        return Err(error(BadCases, node, head, Edge::NONE).because("a case without edges"));
                    }
                    let mut arm_first = None;
                    for &edge in edges {
                        let in_range = edge.as_u32() >= low && ((edge.as_u32() - low) as usize) < count;
                        if !in_range || core::mem::replace(&mut self.s.edge_seen[edge.index()], true) {
                            return Err(error(BadCases, node, head, edge)
                                .because("a case edge not of this switch's terminator, or in two cases"));
                        }
                        covered += 1;
                        self.arm_edge(edge, &mut arm_first, case.body, node, head, case_follow, true)?;
                    }
                    stack.push((case.body, node, case_follow));
                }
                if covered != count {
                    return Err(error(BadCases, node, head, Edge::NONE)
                        .because("the cases do not hold every edge of the terminator"));
                }
            }
            Node::Loop { index, body } => {
                let bad = || {
                    error(BadLoopInfo, node, Block::NONE, Edge::NONE)
                        .because("a loop node whose record is missing, names another node or another header, or whose body is empty")
                };
                let info = *self.r.loops().get(index as usize).ok_or_else(bad)?;
                if body.is_none()
                    || info.node != node
                    || core::mem::replace(&mut self.s.loop_seen[index as usize], true)
                {
                    return Err(bad());
                }
                let header = self.entry(body)?;
                if info.header != header {
                    return Err(bad());
                }
                // Reaching the end of the body starts it again.
                stack.push((body, node, header));
            }
        }
        Ok(())
    }

    /// Checks one edge of an `if` arm or switch case.
    #[allow(clippy::too_many_arguments)]
    fn arm_edge(
        &mut self,
        edge: Edge,
        first: &mut Option<Edge>,
        body: NodeId,
        node: NodeId,
        block: Block,
        follow: Block,
        in_switch: bool,
    ) -> Check {
        use RegionErrorKind::*;
        let func = self.func;
        match *first {
            Some(first) => {
                if func.edge_target(first) != func.edge_target(edge)
                    || func.edge_args(first) != func.edge_args(edge)
                {
                    return Err(error(MixedArm, node, block, edge)
                        .because("the edges of one arm or case differ in target or block arguments"));
                }
            }
            None => *first = Some(edge),
        }
        match body.expand() {
            Some(body) => {
                if self.r.transfer(edge) != Transfer::Next || self.entry(body)? != func.edge_target(edge) {
                    return Err(error(BodyNotEntered, node, block, edge).because("an arm or case body that its edges do not enter (not `Next`, or another first block)"));
                }
                Ok(())
            }
            None => self.transfer(edge, node, block, follow, in_switch),
        }
    }

    /// Checks that the transfer of `edge`, which leaves `block` at `node`, leads to its target.
    /// `follow` is the block control reaches from there without a jump.
    fn transfer(&mut self, edge: Edge, node: NodeId, block: Block, follow: Block, in_switch: bool) -> Check {
        use RegionErrorKind::*;
        let target = self.func.edge_target(edge);
        let reached = match self.r.transfer(edge) {
            Transfer::Next => follow,
            Transfer::Break(scope) => {
                let is_self = in_switch && scope == node;
                if !is_self && !self.encloses(scope, node) {
                    return Err(error(BadJumpScope, node, block, edge)
                        .because("`break` of a node that does not enclose the edge"));
                }
                self.s.goto_target[target.index()] |= scope != self.innermost(node, in_switch, false);
                match self.r.node(scope) {
                    Node::Loop { .. } | Node::Switch { .. } => self.s.follow[scope.index()],
                    _ => {
                        return Err(error(BadJumpScope, node, block, edge)
                            .because("`break` of a node that is no loop or switch"));
                    }
                }
            }
            Transfer::Continue(scope) => {
                if !self.encloses(scope, node) {
                    return Err(error(BadJumpScope, node, block, edge)
                        .because("`continue` of a node that does not enclose the edge"));
                }
                self.s.goto_target[target.index()] |= scope != self.innermost(node, false, true);
                match self.r.loop_info(scope) {
                    Some(info) => info.continue_target,
                    None => {
                        return Err(error(BadJumpScope, node, block, edge)
                            .because("`continue` of a node that is no loop"));
                    }
                }
            }
            Transfer::Goto => {
                self.s.goto_target[target.index()] = true;
                target
            }
            Transfer::Operand | Transfer::Unset => {
                return Err(error(BadTransfer, node, block, edge)
                    .because("an edge outside a condition with an `Operand` transfer, or none"));
            }
        };
        if reached == target {
            Ok(())
        } else {
            let error = error(WrongTarget, node, block, edge)
                .because("the transfer leads to another block than the edge's target");
            Err(RegionError { reached, ..error })
        }
    }

    /// The innermost loop (or, unless `loops_only`, loop or switch) around an edge at `node`:
    /// what a plain `continue` or `break` there refers to. The case edges of a switch are inside
    /// it (`in_switch`).
    fn innermost(&self, node: NodeId, in_switch: bool, loops_only: bool) -> NodeId {
        if in_switch && !loops_only {
            return node;
        }
        let mut at = self.s.parent[node.index()];
        while let Some(ancestor) = at.expand() {
            match self.r.node(ancestor) {
                Node::Loop { .. } => return ancestor,
                Node::Switch { .. } if !loops_only => return ancestor,
                _ => at = self.s.parent[ancestor.index()],
            }
        }
        NodeId::NONE
    }

    /// Whether `scope` is a proper ancestor of `node`.
    fn encloses(&self, scope: NodeId, node: NodeId) -> bool {
        if scope.index() >= self.r.num_nodes() {
            return false;
        }
        let mut at = self.s.parent[node.index()];
        while let Some(ancestor) = at.expand() {
            if ancestor == scope {
                return true;
            }
            at = self.s.parent[ancestor.index()];
        }
        false
    }

    fn cond_at(&self, cond: CondId, node: NodeId) -> Result<Cond, RegionError> {
        self.r.conds.get(cond).copied().ok_or_else(|| {
            error(RegionErrorKind::BadCondition, node, Block::NONE, Edge::NONE)
                .because("a condition id out of range")
        })
    }

    /// The first leaf of a condition.
    fn cond_head(&self, mut cond: CondId, node: NodeId) -> Result<Block, RegionError> {
        for _ in 0..=MAX_COND_DEPTH {
            match self.cond_at(cond, node)? {
                Cond::Leaf { block, .. } => return Ok(block),
                Cond::Not(inner) | Cond::And(inner, _) | Cond::Or(inner, _) => cond = inner,
            }
        }
        Err(error(RegionErrorKind::BadCondition, node, Block::NONE, Edge::NONE)
            .because("the leftmost path of the condition is deeper than MAX_COND_DEPTH"))
    }

    /// Lists the edges leaving the leaves of `cond` in evaluation order, with where short-circuit
    /// evaluation sends them.
    fn cond(&mut self, cond: CondId, on_true: Dest, on_false: Dest, depth: u8, node: NodeId) -> Check {
        use RegionErrorKind::*;
        if depth > MAX_COND_DEPTH {
            return Err(error(BadCondition, node, Block::NONE, Edge::NONE)
                .because("the condition is higher than MAX_COND_DEPTH (24) levels, every `!` counted"));
        }
        match self.cond_at(cond, node)? {
            Cond::Leaf { block, negated } => {
                let term = self.func.is_block_live(block).then(|| self.func.terminator(block)).flatten();
                let Some(term) = term.filter(|&t| self.func.op(t) == Op::Branch) else {
                    return Err(error(WrongTerminator, node, block, Edge::NONE).because(
                        "a condition leaf on a dead block or on one that does not end in a branch",
                    ));
                };
                let mut edges = self.func.succ_edges(term);
                let (Some(taken), Some(not_taken)) = (edges.next(), edges.next()) else {
                    return Err(error(WrongTerminator, node, block, Edge::NONE)
                        .because("a condition leaf whose branch has not two edges"));
                };
                let (on_taken, on_not_taken) =
                    if negated { (on_false, on_true) } else { (on_true, on_false) };
                self.s.exits.push((block, taken, on_taken));
                self.s.exits.push((block, not_taken, on_not_taken));
                Ok(())
            }
            Cond::Not(inner) => self.cond(inner, on_false, on_true, depth + 1, node),
            Cond::And(first, second) => {
                self.cond(first, Dest::Operand(second), on_false, depth + 1, node)?;
                self.cond(second, on_true, on_false, depth + 1, node)
            }
            Cond::Or(first, second) => {
                self.cond(first, on_true, Dest::Operand(second), depth + 1, node)?;
                self.cond(second, on_true, on_false, depth + 1, node)
            }
        }
    }
}

/// Checks the loop records against the tree: form, continue target and step. It runs after the
/// edge check, which has validated every node and condition it reads.
fn verify_loop_info(
    func: &Function,
    regions: &Regions,
    cond_blocks: &BitSet<Block>,
) -> Result<(), RegionError> {
    use RegionErrorKind::BadLoopInfo;
    for info in regions.loops() {
        let bad = || error(BadLoopInfo, info.node, info.header, Edge::NONE);
        let Node::Loop { body, .. } = regions.node(info.node) else {
            return Err(bad().because("a loop record whose node is no loop"));
        };
        let empty = || bad().because("a loop with an empty body");
        let first = body.expand().ok_or_else(empty)?;
        let last = regions.body(first).last().ok_or_else(empty)?;
        let leave = Some(Transfer::Break(info.node));
        let repeats =
            |arm: Option<Transfer>| arm == Some(Transfer::Next) || arm == Some(Transfer::Continue(info.node));
        let tail = match regions.node(last) {
            Node::Block { block } => block,
            Node::If { head, .. } | Node::Switch { head, .. } => head,
            Node::Loop { .. } => Block::NONE,
        };
        if info.continue_target != info.header && info.continue_target != tail {
            return Err(
                bad().because("a continue target that is neither the header nor the last node of the body")
            );
        }
        match info.form {
            LoopForm::Endless => {}
            LoopForm::While => {
                let arms = arm_transfers(func, regions, first)
                    .ok_or_else(|| bad().because("a `while` loop that does not start with a body-less if"))?;
                let shape = (arms[0] == leave && arms[1] == Some(Transfer::Next))
                    || (arms[1] == leave && arms[0] == Some(Transfer::Next));
                if !shape || regions.entry_block(first) != info.header || !cond_blocks.contains(info.header) {
                    return Err(bad().because("a `while` loop that does not start with a pure test on its header that breaks or goes on"));
                }
            }
            LoopForm::DoWhile => {
                let arms = arm_transfers(func, regions, last).ok_or_else(|| {
                    bad().because("a `do-while` loop that does not end with a body-less if")
                })?;
                if !((repeats(arms[0]) && arms[1] == leave) || (repeats(arms[1]) && arms[0] == leave)) {
                    return Err(bad()
                        .because("a `do-while` loop that does not end with a test that repeats or breaks"));
                }
            }
        }
        if info.step.is_some() {
            let is_step = info.form == LoopForm::While
                && regions.node(last) == (Node::Block { block: info.step })
                && info.continue_target == info.step;
            if !is_step {
                return Err(bad()
                    .because("a step that is not the last block of a `while` loop and its continue target"));
            }
        }
    }
    Ok(())
}

/// The transfers of the two arms of a body-less `if`, when all edges of each arm agree.
fn arm_transfers(func: &Function, regions: &Regions, node: NodeId) -> Option<[Option<Transfer>; 2]> {
    let Node::If { cond, then_body: NodeId::NONE, else_body: NodeId::NONE, .. } = regions.node(node) else {
        return None;
    };
    let mut arms: [Option<Transfer>; 2] = [None, None];
    let mut agree = true;
    regions.for_each_cond_exit(func, cond, &mut |edge, exit| {
        let side = match exit {
            crate::regions::CondExit::Then => 0,
            crate::regions::CondExit::Else => 1,
            crate::regions::CondExit::Operand(_) => return,
        };
        let transfer = regions.transfer(edge);
        agree &= arms[side].is_none_or(|t| t == transfer);
        arms[side] = Some(transfer);
    });
    agree.then_some(arms)
}

#[cfg(test)]
mod tests {
    use fd_ir::{Block, Cfg, DomTree, Edge, Function};

    use super::{RegionErrorKind, VerifyScratch, verify_regions, verify_regions_with};
    use crate::regions::{Cond, LoopForm, Node, NodeId, Regions, Transfer};
    use crate::support::cfg_ir;
    use crate::support::generate::{ProgramOptions, Rng, random_graph, random_program};
    use crate::{Options, StructureScratch, structure_with};

    fn structured_with(func: &Function, options: &Options) -> (Regions, Cfg) {
        let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
        cfg.compute(func);
        dom.compute(func, &cfg);
        let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
        structure_with(func, &cfg, &dom, options, &mut regions, &mut scratch);
        assert_eq!(verify_regions(func, &cfg, &regions), Ok(()));
        (regions, cfg)
    }

    fn structured(func: &Function) -> (Regions, Cfg) {
        structured_with(func, &Options::DEFAULT)
    }

    /// Applies `damage` to the tree of `spec` and returns what the verifier says. The shapes are
    /// structured without tail copies, so that each keeps its one join.
    fn damaged(spec: &str, damage: impl FnOnce(&Function, &mut Regions)) -> Option<RegionErrorKind> {
        let func = cfg_ir(spec);
        let (mut regions, cfg) = structured_with(&func, &Options { tail_copies: false, ..Options::DEFAULT });
        damage(&func, &mut regions);
        verify_regions(&func, &cfg, &regions).err().map(|error| error.kind)
    }

    fn b(index: u32) -> Block {
        Block::from_u32(index)
    }

    fn jump_of(func: &Function, block: Block) -> Edge {
        func.block_succs(block).next().expect("a successor edge")
    }

    const IF_ELSE: &str = "b0: if b1 b2\nb1: S; jump b3\nb2: S; jump b3\nb3: ret";
    const WHILE: &str = "b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret";
    const GOTO: &str = "b0: if b1 b3\nb1: S; if b2 b3\nb2: S; jump b4\nb3: S; jump b4\nb4: ret";
    const SWITCH: &str =
        "b0: switch 0:b1 1:b2 2:b3 default:b4\nb1: S; jump b2\nb2: S; jump b4\nb3: S; jump b4\nb4: ret";
    const AND: &str = "b0: if b1 b3\nb1: if b2 b3\nb2: S; jump b3\nb3: ret";

    #[test]
    fn a_fallthrough_that_does_not_reach_its_target() {
        // b2's goto over b3 turned into a fallthrough would run b3.
        let kind = damaged(GOTO, |func, r| r.transfers[jump_of(func, b(2))] = Transfer::Next);
        assert_eq!(kind, Some(RegionErrorKind::WrongTarget));
    }

    #[test]
    fn errors_name_the_check_and_the_addresses() {
        let mut func = cfg_ir(GOTO);
        for block in func.blocks().collect::<Vec<_>>() {
            let insts: Vec<_> = func.block_insts(block).collect();
            for inst in insts {
                func.set_inst_va(inst, fd_core::Va(0x401000 + 0x10 * u64::from(block.as_u32())));
            }
        }
        let (mut regions, cfg) = structured_with(&func, &Options { tail_copies: false, ..Options::DEFAULT });
        regions.transfers[jump_of(&func, b(2))] = Transfer::Next;
        let error = verify_regions(&func, &cfg, &regions).expect_err("a fallthrough into b3");
        let text = error.describe(&func, &regions).to_string();
        assert!(
            text.starts_with(
                "WrongTarget: the transfer leads to another block than the edge's target; at block n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with("(b2 @0x401020); edge e4 b2 @0x401020 -> b4 @0x401040, reaches b3 @0x401030"),
            "{text}"
        );
    }

    #[test]
    fn a_goto_without_label_and_a_label_without_goto() {
        let kind = damaged(IF_ELSE, |func, r| r.transfers[jump_of(func, b(1))] = Transfer::Goto);
        assert_eq!(kind, Some(RegionErrorKind::BadLabel));
        let kind = damaged(IF_ELSE, |_, r| {
            r.labels.insert(b(3));
        });
        assert_eq!(kind, Some(RegionErrorKind::BadLabel));
    }

    #[test]
    fn swapped_arms_and_negated_conditions() {
        let swap = |_: &Function, r: &mut Regions| {
            let root = r.root;
            let Node::If { head, cond, then_body, else_body } = r.nodes[root] else { panic!("not an if") };
            r.nodes[root] = Node::If { head, cond, then_body: else_body, else_body: then_body };
        };
        assert_eq!(damaged(IF_ELSE, swap), Some(RegionErrorKind::BodyNotEntered));
        let negate = |_: &Function, r: &mut Regions| {
            let Node::If { cond, .. } = r.nodes[r.root] else { panic!("not an if") };
            r.conds[cond] = Cond::Leaf { block: b(0), negated: true };
        };
        assert_eq!(damaged(IF_ELSE, negate), Some(RegionErrorKind::BodyNotEntered));
    }

    #[test]
    fn a_condition_with_the_wrong_operator() {
        // `b0 && b1` read as `b0 || b1`: b1 would run when b0 is false.
        let kind = damaged(AND, |_, r| {
            let Node::If { cond, .. } = r.nodes[r.root] else { panic!("not an if") };
            let Cond::And(first, second) = r.conds[cond] else { panic!("not an and") };
            r.conds[cond] = Cond::Or(first, second);
        });
        assert!(kind.is_some(), "{kind:?}");
    }

    #[test]
    fn an_operand_with_an_effect() {
        // The same shape with a store in the second test: it may not be an operand.
        let func = cfg_ir("b0: if b1 b3\nb1: S; if b2 b3\nb2: S; jump b3\nb3: ret");
        let (pure, _) = structured(&cfg_ir(AND));
        let (_, cfg) = structured(&func);
        // The tree of the pure function describes the same graph, but not this function.
        assert_eq!(verify_regions(&func, &cfg, &pure).map_err(|e| e.kind), Err(RegionErrorKind::BadOperand));
    }

    #[test]
    fn missing_shared_and_cyclic_nodes() {
        // Without its last node the arms of the `if` fall into nothing.
        let drop_last = |_: &Function, r: &mut Regions| {
            let root = r.root;
            r.next[root] = NodeId::NONE;
        };
        assert_eq!(damaged(IF_ELSE, drop_last), Some(RegionErrorKind::WrongTarget));
        let drop_unreachable = |_: &Function, r: &mut Regions| r.unreachable = NodeId::NONE;
        assert_eq!(damaged("b0: ret\nb1: ret", drop_unreachable), Some(RegionErrorKind::MissingBlock));
        let misfile = |_: &Function, r: &mut Regions| core::mem::swap(&mut r.root, &mut r.unreachable);
        assert_eq!(damaged("b0: ret\nb1: ret", misfile), Some(RegionErrorKind::BadBlock));
        let cycle = |_: &Function, r: &mut Regions| {
            let root = r.root;
            let last = r.body(root).last().expect("a node");
            r.next[last] = root;
        };
        assert_eq!(damaged(IF_ELSE, cycle), Some(RegionErrorKind::BadNode));
        let twice = |_: &Function, r: &mut Regions| {
            let root = r.root;
            let Node::If { then_body, .. } = r.nodes[root] else { panic!("not an if") };
            let copy = r.push_node(r.nodes[then_body]);
            let last = r.body(root).last().expect("a node");
            r.next[last] = copy;
        };
        // Reported at the copy (it falls into nothing) or at the second sighting of the block.
        assert!(damaged(IF_ELSE, twice).is_some());
    }

    #[test]
    fn loop_records_that_do_not_describe_the_loop() {
        let wrong_target = |_: &Function, r: &mut Regions| r.loops[0].continue_target = b(0);
        assert_eq!(damaged(WHILE, wrong_target), Some(RegionErrorKind::BadLoopInfo));
        let wrong_form = |_: &Function, r: &mut Regions| r.loops[0].form = LoopForm::DoWhile;
        assert_eq!(damaged(WHILE, wrong_form), Some(RegionErrorKind::BadLoopInfo));
        let wrong_step = |_: &Function, r: &mut Regions| r.loops[0].step = b(1);
        assert_eq!(damaged(WHILE, wrong_step), Some(RegionErrorKind::BadLoopInfo));
        let wrong_header = |_: &Function, r: &mut Regions| r.loops[0].header = b(2);
        assert_eq!(damaged(WHILE, wrong_header), Some(RegionErrorKind::BadLoopInfo));
        // A `do-while` claimed for a loop whose test has a store is fine; `while` is not.
        let impure = "b0: S; jump b1\nb1: S; if b1 b2\nb2: ret";
        let claim_while = |_: &Function, r: &mut Regions| r.loops[0].form = LoopForm::While;
        assert_eq!(damaged(impure, claim_while), Some(RegionErrorKind::BadLoopInfo));
    }

    #[test]
    fn breaks_and_continues_out_of_scope() {
        // The exit of the `while` as a break of a node that does not enclose it.
        let kind = damaged(WHILE, |func, r| {
            let exit = func.block_succs(b(1)).nth(1).expect("the exit edge");
            let first = r.root;
            r.transfers[exit] = Transfer::Break(first);
        });
        assert_eq!(kind, Some(RegionErrorKind::BadJumpScope));
        let kind = damaged(WHILE, |func, r| {
            let node = r.loops[0].node;
            r.transfers[jump_of(func, b(0))] = Transfer::Continue(node);
        });
        assert_eq!(kind, Some(RegionErrorKind::BadJumpScope));
        let kind = damaged(WHILE, |func, r| r.transfers[jump_of(func, b(2))] = Transfer::Operand);
        assert_eq!(kind, Some(RegionErrorKind::BadTransfer));
    }

    #[test]
    fn damaged_switches() {
        // Case 0 no longer marked as falling into case 1.
        let unmark = |_: &Function, r: &mut Regions| r.cases[0].falls_through = false;
        assert_eq!(damaged(SWITCH, unmark), Some(RegionErrorKind::WrongTarget));
        let mark = |_: &Function, r: &mut Regions| r.cases[3].falls_through = true;
        assert_eq!(damaged(SWITCH, mark), Some(RegionErrorKind::BadFallthrough));
        let steal = |_: &Function, r: &mut Regions| r.case_edges.swap(0, 1);
        assert_eq!(damaged(SWITCH, steal), Some(RegionErrorKind::BodyNotEntered));
        let lose = |_: &Function, r: &mut Regions| r.cases[2].num_edges = 0;
        assert_eq!(damaged(SWITCH, lose), Some(RegionErrorKind::BadCases));
        let repeat = |_: &Function, r: &mut Regions| r.case_edges[3] = r.case_edges[0];
        assert!(damaged(SWITCH, repeat).is_some());
    }

    /// The nodes of the body that starts at `first` and of every body nested in it.
    fn tree_nodes(regions: &Regions, first: NodeId, out: &mut Vec<NodeId>) {
        for node in regions.body(first) {
            out.push(node);
            match regions.node(node) {
                Node::Block { .. } => {}
                Node::If { then_body, else_body, .. } => {
                    tree_nodes(regions, then_body, out);
                    tree_nodes(regions, else_body, out);
                }
                Node::Loop { body, .. } => tree_nodes(regions, body, out),
                Node::Switch { .. } => {
                    for case in regions.cases(node) {
                        tree_nodes(regions, case.body, out);
                    }
                }
            }
        }
    }

    /// Random single faults that are wrong by construction: the resolver prefers `Next` over
    /// everything else, so no other transfer can be replaced by it; a goto needs its label; a
    /// node cannot go missing.
    #[test]
    fn random_damage_is_always_detected() {
        let mut func = Function::new(&fd_ir::test_isa::ISA);
        let mut detected = [0u32; 5];
        let mut scratch = VerifyScratch::new();
        for seed in 0..1200u64 {
            let mut rng = Rng::new(seed);
            if seed % 2 == 0 {
                let n = 2 + rng.below(30);
                random_graph(&mut rng, n, true, seed % 3 == 0).build(&mut func);
            } else {
                let options = ProgramOptions { max_depth: 3, ..ProgramOptions::DEFAULT };
                let mut graph = random_program(&mut rng, options).graph;
                graph.simplify();
                graph.build(&mut func);
            }
            let (regions, cfg) = structured(&func);
            let edges: Vec<Edge> = func.blocks().flat_map(|block| func.block_succs(block)).collect();
            if edges.is_empty() {
                continue;
            }
            let mut check = |kind: usize, damaged: Regions| {
                let found = verify_regions(&func, &cfg, &damaged);
                assert!(found.is_err(), "seed {seed}, damage {kind} not detected");
                // The same answer from buffers that checked other trees before.
                assert_eq!(verify_regions_with(&func, &cfg, &damaged, &mut scratch), found);
                detected[kind] += 1;
            };
            let edge = edges[rng.below(edges.len())];
            let target = func.edge_target(edge);
            match regions.transfers[edge] {
                Transfer::Goto | Transfer::Break(_) | Transfer::Continue(_) => {
                    let mut damaged = regions.clone();
                    damaged.transfers[edge] = Transfer::Next;
                    check(0, damaged);
                }
                Transfer::Next if !regions.has_label(target) => {
                    let mut damaged = regions.clone();
                    damaged.transfers[edge] = Transfer::Goto;
                    check(1, damaged);
                }
                _ => {}
            }
            let mut damaged = regions.clone();
            if damaged.labels.contains(target) {
                damaged.labels.remove(target);
            } else {
                damaged.labels.insert(target);
            }
            check(2, damaged);
            // Unlink the second node of some body. Not a copy: without it, control may well
            // reach the block it copies, which is still a correct tree.
            let with_next: Vec<NodeId> = regions
                .next
                .iter_enumerated()
                .filter(|(_, next)| next.expand().is_some_and(|next| !regions.is_copy(next)))
                .map(|(node, _)| node)
                .collect();
            if !with_next.is_empty() {
                let node = with_next[rng.below(with_next.len())];
                let mut damaged = regions.clone();
                let removed = damaged.next[node];
                damaged.next[node] = damaged.next[removed];
                check(3, damaged);
            }
            // Turn a copy into a second original, or the original of a copied block into a
            // copy.
            let mut copies = Vec::new();
            tree_nodes(&regions, regions.root, &mut copies);
            copies.retain(|&node| regions.is_copy(node));
            if !copies.is_empty() {
                let copy = copies[rng.below(copies.len())];
                let mut damaged = regions.clone();
                if rng.below(2) == 0 {
                    damaged.copy[copy] = false;
                } else {
                    let original = regions.node_of(regions.entry_block(copy)).expect("an original");
                    damaged.copy[original] = true;
                }
                check(4, damaged);
            }
        }
        assert!(detected.iter().all(|&count| count > 100), "{detected:?}");
    }
}
