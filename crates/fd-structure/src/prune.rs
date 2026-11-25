//! Copies nothing enters: a copy of an exit tail laid out where no control arrives.
//!
//! Copies are made where a way into a tail cannot fall into it (STRUCTURE.md, "Copies"), and a
//! tail may also be laid out as a node of its own after a node that cannot complete (after a
//! loop that only leaves by `return`, after another exit). A copy is entered only from the
//! place it stands (by falling into it, or as the first node of the body of its arm or case):
//! one that stands after a node that cannot complete is never run, and C prints it as dead
//! code. It is removed; its blocks keep their original occurrence elsewhere. The transfers are
//! then derived again (the last node of a loop body may have changed).

use fd_ir::{Function, Op};

use crate::build::StructureScratch;
use crate::regions::{CondExit, Node, NodeId, Regions, Transfer};

pub(crate) struct Pruner<'a> {
    pub func: &'a Function,
    pub out: &'a mut Regions,
    pub s: &'a mut StructureScratch,
    pub removed: u32,
}

impl Pruner<'_> {
    /// Removes the copies nothing enters; returns how many.
    pub fn run(&mut self) -> u32 {
        let s = &mut *self.s;
        s.broken.reset(self.out.nodes.len());
        for block in self.func.blocks() {
            for edge in s.term[block].edges() {
                if let Transfer::Break(node) = self.out.transfers[edge] {
                    s.broken.insert(node);
                }
            }
        }
        self.body(self.out.root);
        self.removed
    }

    fn body(&mut self, first: NodeId) {
        let mut prev = NodeId::NONE;
        let mut at = first;
        while let Some(node) = at.expand() {
            at = self.out.next[node];
            self.inner(node);
            if let Some(before) = prev.expand()
                && !self.completes(before)
                && self.all_copies(node)
            {
                self.out.next[before] = at;
                self.removed += 1;
                continue;
            }
            prev = node;
        }
    }

    fn inner(&mut self, node: NodeId) {
        match self.out.nodes[node] {
            Node::Block { .. } => {}
            Node::If { then_body, else_body, .. } => {
                self.body(then_body);
                self.body(else_body);
            }
            Node::Loop { body, .. } => self.body(body),
            Node::Switch { first_case, num_cases, .. } => {
                for index in first_case..first_case + num_cases {
                    let body = self.out.cases[index as usize].body;
                    self.body(body);
                }
            }
        }
    }

    /// Whether `node` and everything nested in it are copies.
    fn all_copies(&self, node: NodeId) -> bool {
        if !self.out.is_copy(node) {
            return false;
        }
        match self.out.nodes[node] {
            Node::If { then_body, else_body, .. } => {
                self.out.body(then_body).all(|n| self.all_copies(n))
                    && self.out.body(else_body).all(|n| self.all_copies(n))
            }
            Node::Block { .. } => true,
            Node::Loop { .. } | Node::Switch { .. } => false,
        }
    }

    /// Whether control may fall out of the end of the body that starts at `first`.
    fn body_completes(&self, first: NodeId) -> bool {
        self.out.body(first).last().is_none_or(|last| self.completes(last))
    }

    /// Whether control may continue after `node` (C's "can complete normally"; `true` when in
    /// doubt).
    fn completes(&self, node: NodeId) -> bool {
        let next = |edge| self.out.transfers[edge] == Transfer::Next;
        match self.out.nodes[node] {
            Node::Block { block } => {
                let term = self.s.term[block];
                match term.op {
                    Some(Op::Jump) => term.jump_edge().is_none_or(next),
                    Some(Op::Return | Op::TailCall | Op::Trap | Op::Unreachable | Op::IndirectJump) => false,
                    _ => true,
                }
            }
            Node::If { cond, then_body, else_body, .. } => {
                let mut arms = [false; 2];
                self.out.for_each_cond_exit(self.func, cond, &mut |edge, exit| match exit {
                    CondExit::Then => arms[0] |= then_body.is_some() || next(edge),
                    CondExit::Else => arms[1] |= else_body.is_some() || next(edge),
                    CondExit::Operand(_) => {}
                });
                (arms[0] && (then_body.is_none() || self.body_completes(then_body)))
                    || (arms[1] && (else_body.is_none() || self.body_completes(else_body)))
            }
            Node::Loop { .. } => self.s.broken.contains(node),
            Node::Switch { .. } => {
                self.s.broken.contains(node)
                    || self.out.cases(node).iter().any(|case| {
                        if case.body.is_some() {
                            !case.falls_through && self.body_completes(case.body)
                        } else {
                            self.out.case_edges(case).iter().any(|&edge| next(edge))
                        }
                    })
            }
        }
    }
}
