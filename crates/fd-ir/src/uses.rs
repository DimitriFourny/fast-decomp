//! Use counts and user lists, computed on demand and kept up to date by the pass that asked.
//!
//! A [`Function`] does not track uses: lifting and SSA construction never need them. A pass that
//! does (simplification, dead-code elimination) computes a [`Uses`] once, in one linear sweep,
//! and then makes its edits through the methods here, which keep the counts exact.
//!
//! Counts are exact. User lists are a superset: an entry stays after the user stops using the
//! value or is removed, and a user that uses a value twice is listed twice. That is the right
//! trade for a worklist ("revisit everything that may use `v`"): visiting a stale user is
//! harmless, and no list ever has to be searched or unlinked.

use fd_core::IdxVec;

use crate::{Function, Inst, InstData};

const NIL: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Node {
    user: Inst,
    next: u32,
}

#[derive(Default, Debug)]
pub struct Uses {
    count: IdxVec<Inst, u32>,
    head: IdxVec<Inst, u32>,
    nodes: Vec<Node>,
}

impl Uses {
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes counts and user lists of every value from the instructions currently in blocks.
    pub fn compute(&mut self, func: &Function) {
        self.count.reset(func.num_insts(), 0);
        self.head.reset(func.num_insts(), NIL);
        self.nodes.clear();
        for block in func.blocks() {
            for inst in func.block_insts(block) {
                // (The tables are sized for every instruction already.)
                func.for_each_use(inst, |value| self.add_use(value, inst));
            }
        }
    }

    fn grow(&mut self, func: &Function) {
        if self.count.len() < func.num_insts() {
            self.count.resize(func.num_insts(), 0);
            self.head.resize(func.num_insts(), NIL);
        }
    }

    /// Number of uses of `value` (operands and edge arguments of instructions in blocks).
    #[inline]
    pub fn count(&self, value: Inst) -> u32 {
        self.count.get(value).copied().unwrap_or(0)
    }

    /// Instructions that may use `value`: every current user (once per use), possibly stale ones.
    pub fn users(&self, value: Inst) -> impl Iterator<Item = Inst> + '_ {
        let mut next = self.head.get(value).copied().unwrap_or(NIL);
        core::iter::from_fn(move || {
            let node = self.nodes.get(next as usize)?;
            next = node.next;
            Some(node.user)
        })
    }

    /// Records that `user` now uses `value` once more.
    #[inline]
    pub fn add_use(&mut self, value: Inst, user: Inst) {
        self.count[value] += 1;
        self.nodes.push(Node { user, next: self.head[value] });
        self.head[value] = self.nodes.len() as u32 - 1;
    }

    /// Records that one use of `value` is gone.
    #[inline]
    pub fn remove_use(&mut self, value: Inst) {
        self.count[value] -= 1;
    }

    /// Records the uses made by `inst`, an instruction created and inserted after `compute`.
    pub fn add_uses_of(&mut self, func: &Function, inst: Inst) {
        self.grow(func);
        func.for_each_use(inst, |value| self.add_use(value, inst));
    }

    /// Removes `inst` from the function and drops the uses it made.
    pub fn remove_inst(&mut self, func: &mut Function, inst: Inst) {
        func.for_each_use(inst, |value| self.count[value] -= 1);
        func.remove(inst);
    }

    /// Overwrites `inst` with `data` ([`Function::replace`]) and moves its uses over.
    pub fn replace_inst(&mut self, func: &mut Function, inst: Inst, data: InstData) {
        func.for_each_use(inst, |value| self.count[value] -= 1);
        func.replace(inst, data);
        self.add_uses_of(func, inst);
    }

    /// Makes every user of `old` use `new` instead. Afterwards `old` has no uses.
    pub fn replace_all_uses(&mut self, func: &mut Function, old: Inst, new: Inst) {
        debug_assert_ne!(old, new);
        self.grow(func);
        let mut next = core::mem::replace(&mut self.head[old], NIL);
        while let Some(&node) = self.nodes.get(next as usize) {
            next = node.next;
            if func.inst_block(node.user).is_none() {
                continue; // removed since it was listed
            }
            let mut replaced = 0;
            func.map_uses(node.user, |value| {
                if value == old {
                    replaced += 1;
                    new
                } else {
                    value
                }
            });
            for _ in 0..replaced {
                self.add_use(new, node.user);
            }
        }
        self.count[old] = 0;
    }
}
