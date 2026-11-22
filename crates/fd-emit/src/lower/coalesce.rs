//! Out of SSA, the part that decides which values share a variable.
//!
//! Candidates are the block parameters and the variable-like values passed to them. Two
//! candidates may share a variable when their live ranges do not intersect. In strict SSA that
//! is: neither is live just after the definition of the other, and only the value whose
//! definition dominates the other's can be (Budimlić et al., "Fast copy coalescing and
//! live-range identification"). Liveness is computed for the *lowered* text: a value is read
//! where the statement that contains its (possibly inlined) user stands, and block arguments are
//! read on their edge. Copies run on their edge, all reads before all writes, which is how the
//! region tree places them and how `build` sequentialises them.
//!
//! Everything is near-linear: liveness walks each candidate's live range once (with a budget:
//! past it nothing is coalesced), a merge of two classes walks both once in dominance order
//! (classes above a size limit are not merged).

use fd_ir::{Block, Inst};

use super::{Class, LiveEntry, Lower, NO_CAND};

const NONE: u32 = u32::MAX;

/// Classes larger than this are not merged further: every attempt walks both classes.
const MAX_CLASS: u32 = 256;

impl Lower<'_, '_> {
    pub(crate) fn coalesce(&mut self) {
        self.roots_and_uses();
        let n = self.t.cand_value.len();
        let t = &mut *self.t;
        t.uf_parent.clear();
        t.uf_parent.extend(0..n as u32);
        t.class_head.clear();
        t.class_head.extend(0..n as u32);
        t.class_next.clear();
        t.class_next.resize(n, NONE);
        t.class_size.clear();
        t.class_size.resize(n, 1);
        if n == 0 || self.opts.no_coalesce {
            return;
        }
        self.number_dominators();
        self.candidate_keys();
        if !self.liveness() {
            self.stats.coalesce_skipped = true;
            return;
        }
        self.merge_all();
    }

    /// Preorder numbers of the dominator tree.
    /// Preorder numbers of the dominator tree, and per block the last number of its subtree,
    /// so that dominance is an interval test.
    fn number_dominators(&mut self) {
        let t = &mut *self.t;
        t.dom_pre.reset(self.func.num_blocks(), 0);
        t.dom_last.reset(self.func.num_blocks(), 0);
        t.block_stack.clear();
        t.dom_order.clear();
        let Some(entry) = self.func.entry().expand() else { return };
        t.block_stack.push(entry);
        while let Some(block) = t.block_stack.pop() {
            t.dom_pre[block] = t.dom_order.len() as u32;
            t.dom_order.push(block);
            t.block_stack.extend(self.dom.children(block).iter().rev());
        }
        // Children come after their parent in preorder: sizes bottom-up, in reverse.
        for &block in t.dom_order.iter().rev() {
            t.dom_last[block] += 1;
            if let Some(parent) = self.dom.idom(block)
                && parent != block
            {
                t.dom_last[parent] += t.dom_last[block];
            }
        }
        for &block in &t.dom_order {
            t.dom_last[block] = t.dom_pre[block] + t.dom_last[block] - 1;
        }
    }

    fn def_block(&self, cand: u32) -> Block {
        self.func.inst_block(self.t.cand_value[cand as usize]).unwrap_or(Block::NONE)
    }

    /// Whether the candidate is defined at the entry of its block: a parameter, or a register
    /// value at function entry.
    fn defined_at_block_entry(&self, cand: u32) -> bool {
        matches!(self.t.class[self.t.cand_value[cand as usize]], Class::Param | Class::Input)
    }

    /// Sort keys: dominator preorder of the defining block, then position in the block. A
    /// register input is defined before every instruction of the entry block.
    fn candidate_keys(&mut self) {
        self.t.cand_key.clear();
        self.t.cand_dom.clear();
        for cand in 0..self.t.cand_value.len() as u32 {
            let value = self.t.cand_value[cand as usize];
            let block = self.def_block(cand);
            let position = if self.t.class[value] == Class::Input { 0 } else { self.t.num[value] };
            let pre = self.t.dom_pre.get(block).copied().unwrap_or(0);
            let last = self.t.dom_last.get(block).copied().unwrap_or(0);
            self.t.cand_key.push(u64::from(pre) << 32 | u64::from(position));
            self.t.cand_dom.push((pre, last));
        }
    }

    /// Builds the live range of every candidate from the recorded reads. Returns `false` when
    /// the ranges are too large to be worth it.
    fn liveness(&mut self) -> bool {
        let func = self.func;
        let n = self.t.cand_value.len();
        let budget = (func.num_live_insts() * 32).max(1 << 16);
        let t = &mut *self.t;
        // Bucket the reads by candidate.
        t.use_start.clear();
        t.use_start.resize(n + 1, 0);
        for &(cand, _, _) in &t.eff_uses {
            t.use_start[cand as usize + 1] += 1;
        }
        for i in 0..n {
            t.use_start[i + 1] += t.use_start[i];
        }
        t.sorted_uses.clear();
        t.sorted_uses.resize(t.eff_uses.len(), (0, 0));
        // `class_size` is free until merging starts: use it as the fill cursor.
        for i in 0..n {
            t.class_size[i] = t.use_start[i];
        }
        for &(cand, block, position) in &t.eff_uses {
            let slot = &mut t.class_size[cand as usize];
            t.sorted_uses[*slot as usize] = (block, position);
            *slot += 1;
        }
        t.class_size.fill(1);

        t.live.clear();
        t.live_start.clear();
        t.block_stamp.clear();
        t.block_stamp.resize(func.num_blocks(), 0);
        t.block_slot.clear();
        t.block_slot.resize(func.num_blocks(), 0);
        for cand in 0..n {
            let first = t.live.len();
            t.live_start.push(first as u32);
            let def_block = func.inst_block(t.cand_value[cand]).unwrap_or(Block::NONE);
            let stamp = cand as u32 + 1;
            for index in t.use_start[cand] as usize..t.use_start[cand + 1] as usize {
                let (block, position) = t.sorted_uses[index];
                let block = Block::from_u32(block);
                let slot = entry_of(&mut t.block_stamp, &mut t.block_slot, &mut t.live, stamp, block);
                t.live[slot].last_use = t.live[slot].last_use.max(position);
                if block == def_block {
                    continue;
                }
                // Walk up from this read to the definition.
                t.block_stack.clear();
                t.block_stack.push(block);
                while let Some(block) = t.block_stack.pop() {
                    let slot = entry_of(&mut t.block_stamp, &mut t.block_slot, &mut t.live, stamp, block);
                    if t.live[slot].live_in {
                        continue;
                    }
                    t.live[slot].live_in = true;
                    for &pred in self.cfg.preds(block) {
                        if !self.cfg.is_reachable(pred) {
                            continue;
                        }
                        let slot = entry_of(&mut t.block_stamp, &mut t.block_slot, &mut t.live, stamp, pred);
                        t.live[slot].live_out = true;
                        if pred != def_block && !t.live[slot].live_in {
                            t.block_stack.push(pred);
                        }
                    }
                }
            }
            if t.live.len() > budget {
                return false;
            }
            t.live[first..].sort_unstable_by_key(|entry| entry.block);
        }
        t.live_start.push(t.live.len() as u32);
        true
    }

    pub(crate) fn live_entry(&self, cand: u32, block: Block) -> Option<&LiveEntry> {
        let t = &*self.t;
        let range = t.live_start[cand as usize] as usize..t.live_start[cand as usize + 1] as usize;
        let entries = &t.live[range];
        let index = entries.binary_search_by_key(&block.as_u32(), |entry| entry.block).ok()?;
        entries.get(index)
    }

    /// Whether `above` (whose definition dominates that of `below`) is live just after the
    /// definition of `below`.
    fn interferes(&self, above: u32, below: u32) -> bool {
        let Some(entry) = self.live_entry(above, self.def_block(below)) else { return false };
        if entry.live_out {
            return true;
        }
        if self.defined_at_block_entry(below) {
            entry.last_use != 0
        } else {
            entry.last_use > self.t.num[self.t.cand_value[below as usize]]
        }
    }

    /// Whether the definition of candidate `a` dominates that of `b`, given that `a` sorts
    /// before `b`.
    fn def_dominates(&self, a: u32, b: u32) -> bool {
        let ((pre_a, last_a), (pre_b, _)) = (self.t.cand_dom[a as usize], self.t.cand_dom[b as usize]);
        pre_a <= pre_b && pre_b <= last_a
    }

    fn find(&mut self, mut cand: u32) -> u32 {
        let parent = &mut self.t.uf_parent;
        while parent[cand as usize] != cand {
            let up = parent[cand as usize];
            parent[cand as usize] = parent[up as usize];
            cand = up;
        }
        cand
    }

    #[inline]
    fn sorts_before(&self, a: u32, b: u32) -> bool {
        (self.t.cand_key[a as usize], a) < (self.t.cand_key[b as usize], b)
    }

    /// Merges the classes of `a` and `b` when no member of one is live at the definition of a
    /// member of the other.
    fn try_merge(&mut self, a: u32, b: u32) {
        let (root_a, root_b) = (self.find(a), self.find(b));
        if root_a == root_b {
            return;
        }
        if self.t.class_size[root_a as usize] + self.t.class_size[root_b as usize] > MAX_CLASS {
            return;
        }
        // Two lone values (most attempts): one test, no walk.
        if self.t.class_size[root_a as usize] == 1 && self.t.class_size[root_b as usize] == 1 {
            let (first, second) =
                if self.sorts_before(root_a, root_b) { (root_a, root_b) } else { (root_b, root_a) };
            if self.def_dominates(first, second) && self.interferes(first, second) {
                return;
            }
            self.t.class_next[first as usize] = second;
            self.t.class_next[second as usize] = NONE;
            self.t.uf_parent[root_b as usize] = root_a;
            self.t.class_head[root_a as usize] = first;
            self.t.class_size[root_a as usize] = 2;
            self.stats.coalesced += 1;
            return;
        }
        // A lone value joining a class (the next most common case).
        if self.t.class_size[root_b as usize] == 1 {
            return self.insert_single(root_a, root_b);
        }
        if self.t.class_size[root_a as usize] == 1 {
            return self.insert_single(root_b, root_a);
        }
        // Walk the union in dominance order, keeping the chain of dominating members on a
        // stack. It is enough to test each member against the nearest dominating member when
        // that one belongs to the other class: a farther member of the other class that is live
        // here is live at the definition of every member in between as well, and so was found
        // there (members of one class do not interfere with each other).
        let (mut i, mut j) = (self.t.class_head[root_a as usize], self.t.class_head[root_b as usize]);
        let mut stack = core::mem::take(&mut self.t.walk_stack);
        let mut merged = core::mem::take(&mut self.t.merged);
        stack.clear();
        merged.clear();
        let mut clash = false;
        while i != NONE || j != NONE {
            let from_a = j == NONE || (i != NONE && self.sorts_before(i, j));
            let cand = if from_a { i } else { j };
            if from_a {
                i = self.t.class_next[i as usize];
            } else {
                j = self.t.class_next[j as usize];
            }
            while let Some(&(top, _)) = stack.last() {
                if self.def_dominates(top, cand) {
                    break;
                }
                stack.pop();
            }
            if let Some(&(top, top_from_a)) = stack.last()
                && top_from_a != from_a
                && self.interferes(top, cand)
            {
                clash = true;
                break;
            }
            stack.push((cand, from_a));
            merged.push(cand);
        }
        if !clash {
            // The merged members, still in dominance order.
            for pair in merged.windows(2) {
                self.t.class_next[pair[0] as usize] = pair[1];
            }
            if let Some(&last) = merged.last() {
                self.t.class_next[last as usize] = NONE;
            }
            self.t.uf_parent[root_b as usize] = root_a;
            self.t.class_head[root_a as usize] = merged[0];
            self.t.class_size[root_a as usize] += self.t.class_size[root_b as usize];
            self.stats.coalesced += 1;
        }
        self.t.walk_stack = stack;
        self.t.merged = merged;
    }

    /// Merges the lone candidate `single` into the class `big` when they do not interfere: the
    /// walk of `try_merge` restricted to where it can find something. `single` meets only its
    /// nearest dominating member (the last member before it in preorder that dominates it) and
    /// the members of its dominator subtree whose nearest dominating member it becomes; every
    /// other member keeps its nearest dominating member, of its own class.
    fn insert_single(&mut self, big: u32, single: u32) {
        let (mut previous, mut at, mut dominator) = (NONE, self.t.class_head[big as usize], NONE);
        while at != NONE && self.sorts_before(at, single) {
            if self.def_dominates(at, single) {
                dominator = at;
            }
            previous = at;
            at = self.t.class_next[at as usize];
        }
        if dominator != NONE && self.interferes(dominator, single) {
            return;
        }
        let mut stack = core::mem::take(&mut self.t.walk_stack);
        stack.clear();
        let mut member = at;
        let mut clash = false;
        while member != NONE && self.def_dominates(single, member) {
            while let Some(&(top, _)) = stack.last() {
                if self.def_dominates(top, member) {
                    break;
                }
                stack.pop();
            }
            if stack.is_empty() && self.interferes(single, member) {
                clash = true;
                break;
            }
            stack.push((member, true));
            member = self.t.class_next[member as usize];
        }
        self.t.walk_stack = stack;
        if clash {
            return;
        }
        self.t.class_next[single as usize] = at;
        if previous == NONE {
            self.t.class_head[big as usize] = single;
        } else {
            self.t.class_next[previous as usize] = single;
        }
        self.t.uf_parent[single as usize] = big;
        self.t.class_size[big as usize] += 1;
        self.stats.coalesced += 1;
    }

    /// Tries every (parameter, argument) pair: the edges that close loops first, because those
    /// copies run most often and make the counters.
    fn merge_all(&mut self) {
        let func = self.func;
        let cfg = self.cfg;
        for pass in 0..2 {
            for &block in cfg.rpo() {
                if func.num_params(block) == 0 {
                    continue;
                }
                let block_index = cfg.rpo_index(block).unwrap_or(0);
                for (index, param) in func.block_params(block).enumerate() {
                    let cand = self.t.cand[param];
                    if cand == NO_CAND {
                        continue;
                    }
                    for (&edge, &pred) in cfg.pred_edges(block).iter().zip(cfg.preds(block)) {
                        let Some(pred_index) = cfg.rpo_index(pred) else { continue };
                        if (pred_index >= block_index) != (pass == 0) {
                            continue;
                        }
                        let Some(&arg) = func.edge_args(edge).get(index) else { continue };
                        let arg_cand = self.arg_candidate(arg);
                        if arg_cand != NO_CAND {
                            self.try_merge(cand, arg_cand);
                        }
                    }
                }
            }
        }
    }

    /// The candidate a block argument is, when it is passed as the variable itself.
    fn arg_candidate(&self, arg: Inst) -> u32 {
        if self.t.class[arg].is_variable() { self.t.cand[arg] } else { NO_CAND }
    }

    /// The representative of the class of `value`, or `None` when it is no candidate.
    pub(crate) fn class_root(&mut self, value: Inst) -> Option<u32> {
        let cand = self.t.cand[value];
        if cand == NO_CAND { None } else { Some(self.find(cand)) }
    }
}

/// The live entry of the current candidate (`stamp`) for `block`, created on first use.
fn entry_of(
    stamps: &mut [u32],
    slots: &mut [u32],
    live: &mut Vec<LiveEntry>,
    stamp: u32,
    block: Block,
) -> usize {
    let index = block.index();
    if stamps[index] != stamp {
        stamps[index] = stamp;
        slots[index] = live.len() as u32;
        live.push(LiveEntry { block: block.as_u32(), last_use: 0, live_out: false, live_in: false });
    }
    slots[index] as usize
}
