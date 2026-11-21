//! Small conveniences over `iced-x86` for 64-bit code: decode one instruction, print it.

use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter, Register};

use crate::state::CpuState;

/// Decodes the first instruction of `bytes`, assumed to be located at `rip`. Invalid or truncated
/// bytes give an instruction whose `is_invalid()` is true.
pub fn decode(bytes: &[u8], rip: u64) -> Instruction {
    Decoder::with_ip(64, bytes, rip, DecoderOptions::NONE).decode()
}

/// Intel-syntax text of an instruction, for diagnostics: `add rax, [rbx+rcx*4+0x10]`.
pub fn format(instruction: &Instruction) -> String {
    let mut formatter = IntelFormatter::new();
    let options = formatter.options_mut();
    options.set_space_after_operand_separator(true);
    options.set_hex_prefix("0x");
    options.set_hex_suffix("");
    options.set_uppercase_hex(false);
    options.set_rip_relative_addresses(true);
    let mut out = String::new();
    formatter.format(instruction, &mut out);
    out
}

/// [`decode`] then [`format`].
pub fn disasm(bytes: &[u8], rip: u64) -> String {
    format(&decode(bytes, rip))
}

/// The value of a general-purpose register of any width (`al`, `ah`, `ax`, `eax`, `rax`, ...) in
/// `state`, zero-extended. `None` for other register classes.
pub fn gpr_value(state: &CpuState, register: Register) -> Option<u64> {
    if !register.is_gpr() {
        return None;
    }
    let full = state.gpr[register.full_register().number()];
    Some(match register {
        Register::AH | Register::CH | Register::DH | Register::BH => (full >> 8) & 0xFF,
        _ => match register.size() {
            1 => full & 0xFF,
            2 => full & 0xFFFF,
            4 => full & 0xFFFF_FFFF,
            _ => full,
        },
    })
}

/// Lower-case hex of a byte string, two digits per byte, space separated.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i != 0 {
            out.push(' ');
        }
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_in_intel_syntax() {
        assert_eq!(disasm(&[0x48, 0x03, 0x44, 0x8B, 0x10], 0), "add rax, [rbx+rcx*4+0x10]");
        assert_eq!(disasm(&[0x48, 0x8B, 0x05, 0x10, 0x00, 0x00, 0x00], 0x1000), "mov rax, [rip+0x10]");
        assert_eq!(disasm(&[0xEB, 0xFE], 0x1000), "jmp short 0x0000000000001000");
        assert!(decode(&[0x0F], 0).is_invalid());
        assert_eq!(hex(&[0x0F, 0xA2]), "0f a2");
    }

    #[test]
    fn reads_sub_registers() {
        let mut state = CpuState::default();
        state.gpr[3] = 0x1122_3344_5566_7788; // rbx
        state.gpr[12] = 0xAABB_CCDD_EEFF_0011;
        assert_eq!(gpr_value(&state, Register::BL), Some(0x88));
        assert_eq!(gpr_value(&state, Register::BH), Some(0x77));
        assert_eq!(gpr_value(&state, Register::BX), Some(0x7788));
        assert_eq!(gpr_value(&state, Register::EBX), Some(0x5566_7788));
        assert_eq!(gpr_value(&state, Register::RBX), Some(0x1122_3344_5566_7788));
        assert_eq!(gpr_value(&state, Register::R12L), Some(0x11));
        assert_eq!(gpr_value(&state, Register::R12D), Some(0xEEFF_0011));
        assert_eq!(gpr_value(&state, Register::XMM0), None);
    }
}
