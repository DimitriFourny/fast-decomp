//! Loads from memory that cannot change (premise P5), and the calls they make direct.
//!
//! The simplifier knows nothing about images: the caller passes a [`ConstMemory`] that answers
//! for the bytes it can prove constant (the pipeline's answers from the image's read-only
//! mappings). A `load` of a constant address whose bytes it knows becomes the constant; a `call`
//! or `tailcall` whose target becomes a constant gets that static target.

use fd_core::Va;
use fd_ir::{Inst, InstData, Value};

use super::{RuleKind, Simplifier};

/// Memory whose content is known and does not change while the program runs.
///
/// `read` fills `out` with the bytes at `va .. va + out.len()` and returns `true` only when every
/// one of them is provably the value the running program reads there (premise P5: read-only
/// bytes do not change; a byte the loader writes is known only when the image says what it
/// writes). `false` means "not provably constant", never an error. `out` is at most 16 bytes.
pub trait ConstMemory {
    fn read(&self, va: u64, out: &mut [u8]) -> bool;
}

/// Widest load folded: 128 bits (vector constants).
const MAX_BYTES: usize = 16;

impl Simplifier<'_> {
    /// `load c` → the constant the memory holds at `c`, for a scalar or vector load of up to
    /// 128 bits whose bytes [`ConstMemory`] knows.
    pub(super) fn fold_constant_load(&mut self, inst: Inst, data: &InstData) {
        let Some(memory) = self.memory else { return };
        let bits = data.ty.bits();
        let len = (bits / 8) as usize;
        if !bits.is_multiple_of(8) || len == 0 || len > MAX_BYTES {
            return;
        }
        let Some(address) = self.konst(self.func.args(inst)[0]) else { return };
        let mut bytes = [0u8; MAX_BYTES];
        if !memory.read(address, &mut bytes[..len]) {
            return;
        }
        let value = Value::from_le_bytes(data.ty, &bytes[..len]);
        let constant = self.func.const_data(&value);
        self.replace_with_data(inst, constant);
        self.count(RuleKind::ConstFold);
        self.s.stats.loads_folded += 1;
    }

    /// A `call`/`tailcall` whose target operand is a constant and whose site names no static
    /// target gets that target (IR.md section 4: a proven target may be set). Part of the
    /// memory rules: it runs only when a [`ConstMemory`] is given, as folded loads are what
    /// makes such targets constant.
    pub(super) fn direct_target(&mut self, inst: Inst, data: &InstData) {
        if self.memory.is_none() {
            return;
        }
        let site = data.site();
        if self.func.site(site).target.is_some() {
            return;
        }
        let Some(target) = self.konst(self.func.args(inst)[0]) else { return };
        if self.func.ty(self.func.args(inst)[0]).bits() != u32::from(self.func.isa().ptr_bits) {
            return;
        }
        self.func.site_mut(site).target = Some(Va(target));
        self.s.edits += 1;
        self.s.cse_clean = false;
        self.s.stats.calls_made_direct += 1;
    }
}
