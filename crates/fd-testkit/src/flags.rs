//! What an instruction does to the status flags, as RFLAGS bit masks.
//!
//! The per-instruction sets come from `iced-x86`; [`undefined_after`] refines the undefined set
//! with the operand values, following the Intel SDM. `docs/internals/TESTKIT.md` lists how the host CPU
//! was observed to behave where the two differ.

use iced_x86::{Instruction, Mnemonic, OpKind, Register, RflagsBits};

use crate::state::{CpuState, flag, gpr};

/// Converts an iced `RflagsBits` set to RFLAGS bit positions, keeping the flags the harness
/// models (the six status flags and DF).
pub fn rflags_mask(iced_bits: u32) -> u64 {
    const MAP: [(u32, u64); 7] = [
        (RflagsBits::OF, flag::OF),
        (RflagsBits::SF, flag::SF),
        (RflagsBits::ZF, flag::ZF),
        (RflagsBits::AF, flag::AF),
        (RflagsBits::CF, flag::CF),
        (RflagsBits::PF, flag::PF),
        (RflagsBits::DF, flag::DF),
    ];
    MAP.iter().filter(|(iced, _)| iced_bits & iced != 0).fold(0, |mask, (_, bit)| mask | bit)
}

/// How an instruction may use each flag: iced's sets as RFLAGS masks. The sets describe the
/// instruction form, not one execution: a shift by `cl` is listed as writing flags although a
/// count of zero leaves them alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlagEffects {
    pub read: u64,
    /// Written with a value that depends on the operands.
    pub written: u64,
    pub cleared: u64,
    pub set: u64,
    /// Architecturally undefined for at least some operand values.
    pub undefined: u64,
}

impl FlagEffects {
    /// Every flag the instruction may change. Flags outside this set are preserved.
    pub fn modified(&self) -> u64 {
        self.written | self.cleared | self.set | self.undefined
    }
}

pub fn effects(instruction: &Instruction) -> FlagEffects {
    FlagEffects {
        read: rflags_mask(instruction.rflags_read()),
        written: rflags_mask(instruction.rflags_written()),
        cleared: rflags_mask(instruction.rflags_cleared()),
        set: rflags_mask(instruction.rflags_set()),
        undefined: rflags_mask(instruction.rflags_undefined()),
    }
}

/// The count operand of a shift or rotate: an immediate, or CL from the state.
fn shift_count(instruction: &Instruction, before: &CpuState) -> Option<u64> {
    let last = instruction.op_count().checked_sub(1)?;
    match instruction.op_kind(last) {
        OpKind::Immediate8 => Some(u64::from(instruction.immediate8())),
        OpKind::Register if instruction.op_register(last) == Register::CL => {
            Some(before.gpr[gpr::RCX] & 0xFF)
        }
        _ => None,
    }
}

/// Width in bits of the first operand (the shifted one).
fn operand_bits(instruction: &Instruction) -> u64 {
    let bytes = match instruction.op0_kind() {
        OpKind::Register => instruction.op0_register().size(),
        _ => instruction.memory_size().size(),
    };
    bytes as u64 * 8
}

/// The status flags that are architecturally undefined after executing `instruction` from
/// `before` (Intel SDM vol. 2). A comparison of native and modelled flags must ignore them.
///
/// For most instructions this is iced's static set. Shifts and rotates depend on the count,
/// masked to 5 bits (6 for 64-bit operands):
/// - count 0: no flag is touched, so none is undefined;
/// - `shl` / `shr` / `sar`: AF undefined; OF undefined unless the count is 1; CF undefined for
///   `shl` and `shr` when the count is at least the operand width (8- and 16-bit operands);
/// - `rol` / `ror` / `rcl` / `rcr`: OF undefined unless the count is 1;
/// - `shld` / `shrd`: AF undefined; OF undefined unless the count is 1; with a count above the
///   operand width (16-bit operands) all six flags, and the destination, are undefined.
pub fn undefined_after(instruction: &Instruction, before: &CpuState) -> u64 {
    use Mnemonic as M;
    let mnemonic = instruction.mnemonic();
    let is_shift = matches!(mnemonic, M::Shl | M::Sal | M::Shr | M::Sar);
    let is_rotate = matches!(mnemonic, M::Rol | M::Ror | M::Rcl | M::Rcr);
    let is_double = matches!(mnemonic, M::Shld | M::Shrd);
    let count = if is_shift || is_rotate || is_double { shift_count(instruction, before) } else { None };
    let Some(count) = count else {
        return rflags_mask(instruction.rflags_undefined());
    };
    let bits = operand_bits(instruction);
    let count = count & if bits == 64 { 0x3F } else { 0x1F };
    let of_unless_one = if count == 1 { 0 } else { flag::OF };
    match count {
        0 => 0,
        _ if is_rotate => of_unless_one,
        _ if is_double && count > bits => flag::STATUS,
        _ if is_double => flag::AF | of_unless_one,
        _ if count >= bits && mnemonic != M::Sar => flag::AF | flag::CF | of_unless_one,
        _ => flag::AF | of_unless_one,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86::decode;

    fn undefined(bytes: &[u8], rcx: u64) -> u64 {
        let mut state = CpuState::default();
        state.gpr[gpr::RCX] = rcx;
        undefined_after(&decode(bytes, 0), &state)
    }

    #[test]
    fn iced_sets_are_translated_to_rflags_positions() {
        let add = effects(&decode(&[0x48, 0x01, 0xD8], 0)); // add rax, rbx
        assert_eq!((add.read, add.written, add.undefined), (0, flag::STATUS, 0));
        let adc = effects(&decode(&[0x48, 0x11, 0xD8], 0));
        assert_eq!(adc.read, flag::CF);
        let and = effects(&decode(&[0x48, 0x21, 0xD8], 0)); // and rax, rbx
        assert_eq!((and.cleared, and.undefined), (flag::CF | flag::OF, flag::AF));
        assert_eq!(and.modified(), flag::STATUS);
        let std = effects(&decode(&[0xFD], 0));
        assert_eq!(std.set, flag::DF);
        let cmovb = effects(&decode(&[0x0F, 0x42, 0xC3], 0));
        assert_eq!((cmovb.read, cmovb.modified()), (flag::CF, 0));
    }

    #[test]
    fn static_undefined_sets() {
        assert_eq!(undefined(&[0x48, 0xF7, 0xE3], 0), flag::SF | flag::ZF | flag::AF | flag::PF); // mul rbx
        assert_eq!(undefined(&[0x48, 0xF7, 0xF3], 0), flag::STATUS); // div rbx
        assert_eq!(undefined(&[0x48, 0x0F, 0xBC, 0xC3], 0), flag::STATUS & !flag::ZF); // bsf rax, rbx
        assert_eq!(undefined(&[0x48, 0x0F, 0xA3, 0xC3], 0), flag::OF | flag::SF | flag::AF | flag::PF); // bt rbx, rax
        assert_eq!(undefined(&[0x48, 0x01, 0xD8], 0), 0); // add
    }

    #[test]
    fn shifts_depend_on_the_count() {
        let shl_cl = [0x48, 0xD3, 0xE0]; // shl rax, cl
        assert_eq!(undefined(&shl_cl, 0), 0);
        assert_eq!(undefined(&shl_cl, 0x40), 0, "the count is masked to 6 bits");
        assert_eq!(undefined(&shl_cl, 1), flag::AF);
        assert_eq!(undefined(&shl_cl, 2), flag::AF | flag::OF);
        assert_eq!(undefined(&shl_cl, 63), flag::AF | flag::OF);
        let shl_ecx = [0xD3, 0xE0]; // shl eax, cl
        assert_eq!(undefined(&shl_ecx, 0x20), 0, "masked to 5 bits for 32-bit operands");
        assert_eq!(undefined(&shl_ecx, 0x21), flag::AF);
        let shr_al = [0xD2, 0xE8]; // shr al, cl
        assert_eq!(undefined(&shr_al, 7), flag::AF | flag::OF);
        assert_eq!(undefined(&shr_al, 8), flag::AF | flag::OF | flag::CF);
        let sar_al = [0xD2, 0xF8]; // sar al, cl
        assert_eq!(undefined(&sar_al, 9), flag::AF | flag::OF, "sar keeps a defined CF");
        assert_eq!(undefined(&[0x48, 0xC1, 0xE0, 0x00], 5), 0); // shl rax, 0
        assert_eq!(undefined(&[0x48, 0xC1, 0xE0, 0x01], 5), flag::AF); // shl rax, 1 (imm8 form)
        assert_eq!(undefined(&[0x48, 0xD1, 0xE0], 5), flag::AF); // shl rax, 1 (D1 form)
        assert_eq!(undefined(&[0x48, 0xC1, 0xE0, 0x05], 0), flag::AF | flag::OF); // shl rax, 5
    }

    #[test]
    fn rotates_and_double_shifts() {
        let rol_cl = [0x48, 0xD3, 0xC0]; // rol rax, cl
        assert_eq!(undefined(&rol_cl, 0), 0);
        assert_eq!(undefined(&rol_cl, 1), 0);
        assert_eq!(undefined(&rol_cl, 2), flag::OF);
        // rcl al, 9: the masked count is not 1, so OF is undefined even though nothing rotates.
        assert_eq!(undefined(&[0xC0, 0xD0, 0x09], 0), flag::OF);
        let shld16 = [0x66, 0x0F, 0xA5, 0xD8]; // shld ax, bx, cl
        assert_eq!(undefined(&shld16, 0), 0);
        assert_eq!(undefined(&shld16, 1), flag::AF);
        assert_eq!(undefined(&shld16, 16), flag::AF | flag::OF);
        assert_eq!(undefined(&shld16, 17), flag::STATUS);
        let shrd64 = [0x48, 0x0F, 0xAC, 0xD8, 0x3F]; // shrd rax, rbx, 63
        assert_eq!(undefined(&shrd64, 0), flag::AF | flag::OF);
    }
}
