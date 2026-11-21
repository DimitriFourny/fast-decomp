//! Which status flags each instruction must produce: backward liveness of the six status flags
//! over a function, from iced's per-instruction flag sets, and the *fusion* of a condition with
//! the instruction that set the flags it tests.
//!
//! A flag is computed by the lifter only when it is live after the instruction. A conditional
//! instruction (`jcc`, `setcc`, `cmovcc`) whose flags all come from one earlier instruction of the
//! same block is *fused*: it tests that instruction's operands directly (`cmp a, b; jl` becomes
//! `slt a, b`) and counts as reading no flag at all.
//!
//! The direction flag is not part of this: it is always written (`cld`, `std`) and read from its
//! register root (premise P3).

use fd_core::{FgBlock, FuncGraph};
use iced_x86::{ConditionCode, Instruction, Mnemonic, OpKind, Register, RflagsBits};

pub(crate) const CF: u8 = 1;
pub(crate) const PF: u8 = 2;
pub(crate) const AF: u8 = 4;
pub(crate) const ZF: u8 = 8;
pub(crate) const SF: u8 = 16;
pub(crate) const OF: u8 = 32;
pub(crate) const ALL: u8 = 63;
/// Set in an instruction's liveness byte when it is a fused condition reader.
pub(crate) const FUSED: u8 = 64;

/// iced's `RflagsBits` restricted to the status flags, as a lifter flag mask.
#[inline]
pub(crate) fn mask(iced_bits: u32) -> u8 {
    const TABLE: [u8; 64] = {
        let mut table = [0u8; 64];
        let mut i = 0;
        while i < 64 {
            let bits = i as u32;
            let mut m = 0;
            if bits & RflagsBits::OF != 0 {
                m |= OF;
            }
            if bits & RflagsBits::SF != 0 {
                m |= SF;
            }
            if bits & RflagsBits::ZF != 0 {
                m |= ZF;
            }
            if bits & RflagsBits::AF != 0 {
                m |= AF;
            }
            if bits & RflagsBits::CF != 0 {
                m |= CF;
            }
            if bits & RflagsBits::PF != 0 {
                m |= PF;
            }
            table[i] = m;
            i += 1;
        }
        table
    };
    TABLE[(iced_bits & 63) as usize]
}

/// What kind of flag-setting instruction a condition can be fused with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FlagClass {
    /// All six flags are those of `a - b` (`cmp`, `sub`, `neg`).
    Sub,
    /// CF = OF = 0, ZF SF PF from the result (`test`, `and`, `or`, `xor`).
    Logic,
    /// ZF SF PF from the result; the other flags are something else (`add`, `inc`, `dec`, ...).
    Result,
    /// CF is one bit of an operand (`bt`, `bts`, `btr`, `btc`).
    Carry,
    /// A scalar float comparison (`comiss`, `ucomisd`, ...).
    FCmp,
}

/// The fusion class of a flag-setting instruction. The lifter's semantics of these mnemonics
/// record the matching flag source whenever they lift the instruction.
pub(crate) fn flag_class(mnemonic: Mnemonic) -> Option<FlagClass> {
    use Mnemonic as M;
    Some(match mnemonic {
        M::Cmp | M::Sub | M::Neg => FlagClass::Sub,
        M::Test | M::And | M::Or | M::Xor => FlagClass::Logic,
        M::Add | M::Adc | M::Sbb | M::Inc | M::Dec => FlagClass::Result,
        M::Bt | M::Bts | M::Btr | M::Btc => FlagClass::Carry,
        M::Comiss | M::Comisd | M::Ucomiss | M::Ucomisd => FlagClass::FCmp,
        M::Vcomiss | M::Vcomisd | M::Vucomiss | M::Vucomisd => FlagClass::FCmp,
        _ => return None,
    })
}

/// The condition a `jcc`, `setcc` or `cmovcc` tests; `None` for everything else (the `loop`
/// family and `jrcxz` included: they are not pure flag tests).
#[inline]
pub(crate) fn condition_of(ins: &Instruction) -> Option<ConditionCode> {
    let cc = ins.condition_code();
    if cc == ConditionCode::None || matches!(ins.mnemonic(), Mnemonic::Loope | Mnemonic::Loopne) {
        return None;
    }
    Some(cc)
}

/// The count of a shift or rotate when it is an immediate, already masked as the CPU masks it.
pub(crate) fn immediate_count(ins: &Instruction, operand: u32, bits: u32) -> Option<u32> {
    (ins.op_kind(operand) == OpKind::Immediate8)
        .then(|| u32::from(ins.immediate8()) & if bits == 64 { 63 } else { 31 })
}

fn operand_bits(ins: &Instruction) -> u32 {
    match ins.op0_kind() {
        OpKind::Register => ins.op0_register().size() as u32 * 8,
        _ => ins.memory_size().size() as u32 * 8,
    }
}

/// A near `call` that transfers control (not the `call $+5` idiom, which only pushes).
pub(crate) fn is_real_call(ins: &Instruction) -> bool {
    ins.mnemonic() == Mnemonic::Call && !is_call_next(ins)
}

/// `call` to the next instruction: the position-independent-code idiom for reading RIP.
pub(crate) fn is_call_next(ins: &Instruction) -> bool {
    ins.mnemonic() == Mnemonic::Call
        && ins.op0_kind() == OpKind::NearBranch64
        && ins.near_branch_target() == ins.next_ip()
}

/// Flags an instruction reads and flags it certainly overwrites.
///
/// The second set must not over-approximate: a flag is only in it when the IR the lifter emits
/// for the instruction does not depend on the flag's previous value. Shifts and rotates by `cl`
/// (or by a zero immediate) and repeated string comparisons leave the flags alone when their
/// count is zero, so they overwrite nothing for this purpose.
pub(crate) fn effect(ins: &Instruction) -> (u8, u8) {
    use Mnemonic as M;
    let read = mask(ins.rflags_read());
    let modified = mask(ins.rflags_modified());
    let kill = match ins.mnemonic() {
        M::Shl | M::Sal | M::Shr | M::Sar | M::Rol | M::Ror | M::Rcl | M::Rcr => {
            match immediate_count(ins, 1, operand_bits(ins)) {
                Some(count) if count != 0 => modified,
                _ => 0,
            }
        }
        M::Shld | M::Shrd => match immediate_count(ins, 2, operand_bits(ins)) {
            Some(count) if count != 0 => modified,
            _ => 0,
        },
        M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Cmpsq | M::Scasb | M::Scasw | M::Scasd | M::Scasq
            if ins.has_rep_prefix() || ins.has_repne_prefix() =>
        {
            0
        }
        // The callee reads no flag and returns with all of them changed (both ABIs).
        M::Call if !is_call_next(ins) => return (0, ALL),
        _ => modified,
    };
    (read, kill)
}

/// What liveness needs to know about one instruction, computed once when it is decoded.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct FlagInfo {
    /// Flags read.
    read: u8,
    /// Flags certainly overwritten.
    kill: u8,
    /// [`READER`] and the condition code of a `jcc` / `setcc` / `cmovcc`; or [`WRITER`] and the
    /// fusion class (0 for none) of an instruction that changes flags; or 0.
    role: u8,
}

const READER: u8 = 0x80;
const WRITER: u8 = 0x40;

impl FlagInfo {
    pub(crate) fn of(ins: &Instruction) -> FlagInfo {
        let (read, kill) = effect(ins);
        let role = if let Some(cc) = condition_of(ins) {
            READER | cc as u8
        } else if ins.rflags_modified() != 0 || ins.mnemonic() == Mnemonic::Call {
            WRITER
                | match flag_class(ins.mnemonic()) {
                    None => 0,
                    Some(FlagClass::Sub) => 1,
                    Some(FlagClass::Logic) => 2,
                    Some(FlagClass::Result) => 3,
                    Some(FlagClass::Carry) => 4,
                    Some(FlagClass::FCmp) => 5,
                }
        } else {
            0
        };
        FlagInfo { read, kill, role }
    }

    /// Whether a reader with this info can be fused with a writer of role `writer`.
    fn fuses_with(self, writer: u8) -> bool {
        let cc = self.role & 0x1f;
        match writer & 0x1f {
            1 | 2 | 5 => true,
            // e ne s ns p np
            3 => matches!(cc, 5 | 6 | 9 | 10 | 11 | 12),
            // b ae
            4 => matches!(cc, 3 | 4),
            _ => false,
        }
    }
}

/// Set in an instruction's liveness byte when it changes flags, so that the flag source
/// recorded by an earlier instruction is no longer current.
pub(crate) const RESETS: u8 = 128;

/// Per graph block: where its instructions are in the decoded list, and its flag summary.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct BlockFlags {
    pub first: u32,
    pub count: u32,
    /// Flags read before being overwritten in the block.
    pub used: u8,
    /// Flags certainly overwritten in the block.
    pub killed: u8,
    pub live_in: u8,
}

/// Fills `live[i]` with the flags live after instruction `i`, plus [`FUSED`] for fused readers
/// and [`RESETS`] for flag writers.
pub(crate) fn liveness(graph: &FuncGraph, infos: &[FlagInfo], blocks: &mut [BlockFlags], live: &mut Vec<u8>) {
    live.clear();
    live.resize(infos.len(), 0);

    // Fusion first: it removes flag reads. Then the local summaries.
    for block in blocks.iter_mut() {
        let range = block.first as usize..(block.first + block.count) as usize;
        let mut writer = 0;
        for i in range.clone() {
            let info = infos[i];
            if info.role & READER != 0 {
                if info.fuses_with(writer) {
                    live[i] = FUSED;
                }
            } else if info.role & WRITER != 0 {
                writer = info.role;
                live[i] = RESETS;
            }
        }
        let (mut used, mut killed) = (0, 0);
        for i in range.rev() {
            if live[i] != FUSED {
                used = infos[i].read | (used & !infos[i].kill);
                killed |= infos[i].kill;
            }
        }
        block.used = used;
        block.killed = killed;
        block.live_in = used;
    }

    // Fixpoint over the blocks, last address first (most edges go forward).
    let live_out = |blocks: &[BlockFlags], id: FgBlock| {
        let succs = graph.succs(id).iter();
        succs.fold(0, |acc, edge| acc | blocks.get(edge.target.index()).map_or(ALL, |b| b.live_in))
    };
    loop {
        let mut changed = false;
        for index in (0..blocks.len()).rev() {
            let out = live_out(blocks, FgBlock::from_u32(index as u32));
            let block = &mut blocks[index];
            let live_in = block.used | (out & !block.killed);
            if live_in != block.live_in {
                block.live_in = live_in;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    for index in 0..blocks.len() {
        let mut current = live_out(blocks, FgBlock::from_u32(index as u32));
        let block = blocks[index];
        for i in (block.first as usize..(block.first + block.count) as usize).rev() {
            let fused = live[i] == FUSED;
            live[i] |= current;
            if !fused {
                current = infos[i].read | (current & !infos[i].kill);
            }
        }
    }
}

/// Whether `reg` is `cl`, the only register a shift count can be.
pub(crate) fn is_cl(reg: Register) -> bool {
    reg == Register::CL
}
