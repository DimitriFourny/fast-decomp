//! Common subexpression elimination for pure operations, scoped by dominance.
//!
//! One walk of the dominator tree in preorder with a hash table of the pure instructions seen.
//! An instruction equal to one in the table is replaced by it when that one dominates it. The
//! table needs no scopes: an entry that does not dominate the current instruction belongs to a
//! subtree the walk has left for good, so it is simply overwritten.
//!
//! After a run no two remaining instructions of equal key are in a dominance relation: the
//! later one was visited with the earlier one in the table (nothing between them in the walk
//! can displace it: what lies between is dominated by it and was merged into it), and a
//! replacement's users come after it in the walk. So until an edit other than a removal (a
//! new or rewritten instruction, an operand replaced, a moved instruction, a changed graph),
//! another run would find nothing: the simplifier skips it (`SimplifyScratch::cse_clean`).
//!
//! What is merged: instructions with the same operation, kind, lane, type, aux word (or
//! constant, or shuffle table) and operands; the operands of commutative *integer* operations
//! in either order. Float operations are never commuted (the NaN a float operation returns
//! depends on operand order), `Undef` is never merged (each is its own unknown value) except
//! `undef.clobber` of one register (one value per run), and nothing that reads state is touched. A division may be merged into a dominating identical
//! one: if that one trapped, this one never runs.

use fd_ir::{Block, Inst, IntCC, Op, Shape, UndefReason};

use super::{RuleKind, Simplifier};

#[derive(Default)]
pub(super) struct Table {
    slots: Vec<Inst>,
    stack: Vec<Block>,
}

fn mix(hash: u64, value: u64) -> u64 {
    (hash.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn commutative(op: Op) -> bool {
    matches!(
        op,
        Op::Add
            | Op::Mul
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::UMin
            | Op::UMax
            | Op::SMin
            | Op::SMax
            | Op::AddSatU
            | Op::AddSatS
            | Op::MulHiU
            | Op::MulHiS
    )
}

impl Simplifier<'_> {
    /// Whether `inst` takes part, and its operands in the order used for comparing.
    fn key_operands(&self, inst: Inst) -> Option<[Inst; 3]> {
        let data = self.func.inst(inst);
        if !data.op.is_pure() || (data.op == Op::Undef && data.undef_reason() != UndefReason::Clobber) {
            return None;
        }
        let args = self.func.args(inst);
        let mut operands = [Inst::NONE; 3];
        operands[..args.len()].copy_from_slice(args);
        let swap =
            commutative(data.op) || (data.op == Op::ICmp && matches!(data.int_cc(), IntCC::Eq | IntCC::Ne));
        if swap && operands[0] > operands[1] {
            operands.swap(0, 1);
        }
        Some(operands)
    }

    fn key_hash(&self, inst: Inst, operands: &[Inst; 3]) -> u64 {
        let data = self.func.inst(inst);
        let mut hash =
            mix(u64::from(data.op as u8), u64::from(data.sub.raw()) | u64::from(data.ty.bits()) << 8);
        match data.op {
            Op::Const => hash = mix(hash, data.imm()),
            Op::ConstWide => {
                for &limb in self.func.const_value(inst).as_ref().map_or(&[][..], |value| &value.limbs()[..])
                {
                    hash = mix(hash, limb);
                }
            }
            Op::Shuffle => {
                for &lane in self.func.shuffle_table(inst) {
                    hash = mix(hash, u64::from(lane));
                }
            }
            op if !matches!(op.shape(), Shape::Fixed(3)) => hash = mix(hash, u64::from(data.aux())),
            _ => {}
        }
        for operand in operands {
            hash = mix(hash, u64::from(operand.as_u32()));
        }
        hash
    }

    fn same_key(&self, a: Inst, a_operands: &[Inst; 3], b: Inst) -> bool {
        let (da, db) = (self.func.inst(a), self.func.inst(b));
        if (da.op, da.sub, da.ty) != (db.op, db.sub, db.ty) {
            return false;
        }
        let same_extra = match da.op {
            Op::Const => da.imm() == db.imm(),
            Op::ConstWide => self.func.const_value(a) == self.func.const_value(b),
            Op::Shuffle => self.func.shuffle_table(a) == self.func.shuffle_table(b),
            op => matches!(op.shape(), Shape::Fixed(3)) || da.aux() == db.aux(),
        };
        same_extra && self.key_operands(b).as_ref() == Some(a_operands)
    }

    pub(super) fn common_subexpressions(&mut self) {
        self.s.stats.cse_runs += 1;
        if !self.s.dom_valid {
            self.s.dom.compute(self.func, &self.s.cfg);
            self.s.dom_valid = true;
        }
        let capacity = (self.func.num_live_insts() * 2).next_power_of_two().max(64);
        let mut table = core::mem::take(&mut self.s.cse);
        table.slots.clear();
        table.slots.resize(capacity, Inst::NONE);
        table.stack.clear();
        table.stack.extend(self.func.entry().expand());
        while let Some(block) = table.stack.pop() {
            // Children are pushed in reverse so that they are walked in the tree's order.
            table.stack.extend(self.s.dom.children(block).iter().rev());
            let mut cursor = self.func.first_inst(block);
            while let Some(inst) = cursor {
                cursor = self.func.next_inst(inst);
                let Some(operands) = self.key_operands(inst) else { continue };
                let mut slot = self.key_hash(inst, &operands) as usize & (capacity - 1);
                loop {
                    let Some(other) = table.slots[slot].expand() else {
                        table.slots[slot] = inst;
                        break;
                    };
                    if self.same_key(inst, &operands, other) {
                        let dominating = self
                            .func
                            .inst_block(other)
                            .filter(|&other_block| self.s.dom.dominates(other_block, block, &self.s.cfg));
                        if dominating.is_some() {
                            self.replace_with_value(inst, other);
                            self.count(RuleKind::Cse);
                        } else {
                            table.slots[slot] = inst;
                        }
                        break;
                    }
                    slot = (slot + 1) & (capacity - 1);
                }
            }
        }
        self.s.cse = table;
        self.s.cse_at = self.s.edits;
        self.s.cse_clean = true;
    }
}
