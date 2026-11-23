//! Semantics of the string instructions (`movs`, `stos`, `lods`, `scas`, `cmps`), with and
//! without a repeat prefix. A repeated instruction becomes an explicit loop of IR blocks.

use fd_ir::{Inst, IntCC, Ty};
use iced_x86::{Mnemonic as M, OpKind, Register};

use crate::cx::{Bail, Lifter, R};
use crate::regs::{self, RCX, RDI, RSI};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Movs,
    Stos,
    Lods,
    Scas,
    Cmps,
}

#[derive(Clone, Copy)]
struct Form {
    kind: Kind,
    /// Element type.
    ty: Ty,
    /// The address size is 32 bits (`esi`, `edi`, `ecx`).
    narrow: bool,
}

impl Lifter<'_, '_> {
    pub(crate) fn string(&mut self) -> R {
        let ins = self.ins;
        let (kind, bits) = match ins.mnemonic() {
            M::Movsb => (Kind::Movs, 8),
            M::Movsw => (Kind::Movs, 16),
            M::Movsd => (Kind::Movs, 32),
            M::Movsq => (Kind::Movs, 64),
            M::Stosb => (Kind::Stos, 8),
            M::Stosw => (Kind::Stos, 16),
            M::Stosd => (Kind::Stos, 32),
            M::Stosq => (Kind::Stos, 64),
            M::Lodsb => (Kind::Lods, 8),
            M::Lodsw => (Kind::Lods, 16),
            M::Lodsd => (Kind::Lods, 32),
            M::Lodsq => (Kind::Lods, 64),
            M::Scasb => (Kind::Scas, 8),
            M::Scasw => (Kind::Scas, 16),
            M::Scasd => (Kind::Scas, 32),
            M::Scasq => (Kind::Scas, 64),
            M::Cmpsb => (Kind::Cmps, 8),
            M::Cmpsw => (Kind::Cmps, 16),
            M::Cmpsd => (Kind::Cmps, 32),
            M::Cmpsq => (Kind::Cmps, 64),
            _ => return Err(Bail),
        };
        let mut narrow = None;
        for operand in 0..ins.op_count() {
            match ins.op_kind(operand) {
                OpKind::MemorySegRSI | OpKind::MemoryESRDI => narrow = Some(false),
                OpKind::MemorySegESI | OpKind::MemoryESEDI => narrow = Some(true),
                OpKind::Register => {}
                _ => return Err(Bail),
            }
        }
        // An FS or GS override on the source is not modelled (the other segments have a zero base).
        if matches!(ins.segment_prefix(), Register::FS | Register::GS) {
            return Err(Bail);
        }
        let form = Form { kind, ty: Ty::bits_of(bits), narrow: narrow.ok_or(Bail)? };
        if !(ins.has_rep_prefix() || ins.has_repne_prefix()) {
            self.string_step(form);
            return Ok(());
        }

        // while (count != 0) { step; count -= 1; if (the comparison says stop) break; }
        let (head, body, exit) = (self.b.new_block(), self.b.new_block(), self.b.new_block());
        if form.narrow {
            // With a 32-bit address size the count is `ecx`, and the upper half of RCX is cleared
            // even when no iteration runs. `rep movs` and `rep stos` then also clear the upper
            // halves of their pointers; the other three leave them alone. (Measured on the
            // development host, an Intel Haswell; see docs/internals/X86.md.)
            let pointers: &[fd_ir::RegId] = match kind {
                Kind::Movs => &[RSI, RDI],
                Kind::Stos => &[RDI],
                _ => &[],
            };
            for &reg in [RCX].iter().chain(pointers) {
                let value = self.string_reg(reg, true);
                self.set_string_reg(reg, true, value);
            }
        }
        self.b.jump(head);
        self.start_block(head);
        let count = self.string_reg(RCX, form.narrow);
        let done = self.is_zero(count);
        self.b.branch(done, exit, body);
        self.start_block(body);
        let equal = self.string_step(form);
        let count = self.string_reg(RCX, form.narrow);
        let one = self.c(self.b.ty(count), 1);
        let count = self.b.sub(count, one);
        self.set_string_reg(RCX, form.narrow, count);
        match equal {
            // `repe` stops on the first difference, `repne` on the first match.
            Some(equal) => {
                let stop = if ins.has_repne_prefix() { equal } else { self.b.not(equal) };
                self.b.branch(stop, exit, head);
            }
            None => {
                self.b.jump(head);
            }
        }
        self.start_block(exit);
        Ok(())
    }

    /// `rsi`, `rdi` or `rcx`, or its low half under a 32-bit address size.
    fn string_reg(&mut self, reg: fd_ir::RegId, narrow: bool) -> Inst {
        let value = self.get(reg);
        if narrow { self.b.trunc(Ty::I32, value) } else { value }
    }

    fn set_string_reg(&mut self, reg: fd_ir::RegId, narrow: bool, value: Inst) {
        let value = if narrow { self.b.zext(Ty::I64, value) } else { value };
        self.set(reg, value);
    }

    /// The address held by a string pointer register.
    fn string_addr(&mut self, reg: fd_ir::RegId, narrow: bool) -> Inst {
        let value = self.string_reg(reg, narrow);
        if narrow { self.b.zext(Ty::I64, value) } else { value }
    }

    /// Advances a pointer register by one element in the direction DF gives.
    fn string_advance(&mut self, reg: fd_ir::RegId, form: Form, step: Inst) {
        let value = self.string_reg(reg, form.narrow);
        let value = self.b.add(value, step);
        self.set_string_reg(reg, form.narrow, value);
    }

    /// One iteration. Returns the equality of the two compared elements for `scas` and `cmps`.
    fn string_step(&mut self, form: Form) -> Option<Inst> {
        let Form { kind, ty, narrow } = form;
        let pointer_ty = if narrow { Ty::I32 } else { Ty::I64 };
        let size = u64::from(ty.bits() / 8);
        let backward = self.get(regs::DF);
        let (down, up) = (self.c(pointer_ty, size.wrapping_neg()), self.c(pointer_ty, size));
        let step = self.b.select(backward, down, up);
        let accumulator = regs::GprLoc { root: regs::RAX, lo: 0, bits: ty.bits() as u8 };
        let mut compared = None;
        match kind {
            Kind::Movs => {
                let (from, to) = (self.string_addr(RSI, narrow), self.string_addr(RDI, narrow));
                let v = self.b.load(ty, from);
                self.b.store(to, v);
            }
            Kind::Stos => {
                let to = self.string_addr(RDI, narrow);
                let v = self.read_loc(accumulator);
                self.b.store(to, v);
            }
            Kind::Lods => {
                let from = self.string_addr(RSI, narrow);
                let v = self.b.load(ty, from);
                self.write_loc(accumulator, v);
            }
            Kind::Scas => {
                let at = self.string_addr(RDI, narrow);
                let a = self.read_loc(accumulator);
                let b = self.b.load(ty, at);
                compared = Some((a, b));
            }
            Kind::Cmps => {
                let (first, second) = (self.string_addr(RSI, narrow), self.string_addr(RDI, narrow));
                let a = self.b.load(ty, first);
                let b = self.b.load(ty, second);
                compared = Some((a, b));
            }
        }
        if matches!(kind, Kind::Movs | Kind::Lods | Kind::Cmps) {
            self.string_advance(RSI, form, step);
        }
        if kind != Kind::Lods {
            self.string_advance(RDI, form, step);
        }
        compared.map(|(a, b)| {
            self.compare_flags(a, b);
            self.b.icmp(IntCC::Eq, a, b)
        })
    }
}
