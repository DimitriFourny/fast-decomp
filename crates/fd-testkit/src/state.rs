//! The CPU state the harness installs before, and reads back after, one instruction.

use std::fmt;

/// RFLAGS bit positions of the flags the harness models.
pub mod flag {
    pub const CF: u64 = 1 << 0;
    pub const PF: u64 = 1 << 2;
    pub const AF: u64 = 1 << 4;
    pub const ZF: u64 = 1 << 6;
    pub const SF: u64 = 1 << 7;
    pub const DF: u64 = 1 << 10;
    pub const OF: u64 = 1 << 11;
    /// The six arithmetic status flags.
    pub const STATUS: u64 = CF | PF | AF | ZF | SF | OF;
    /// Every flag carried by [`CpuState::rflags`](super::CpuState::rflags).
    pub const ALL: u64 = STATUS | DF;

    /// `(bit, name)` for each modelled flag, in ascending bit order.
    pub const NAMES: [(u64, &str); 7] =
        [(CF, "CF"), (PF, "PF"), (AF, "AF"), (ZF, "ZF"), (SF, "SF"), (DF, "DF"), (OF, "OF")];
}

/// Indices into [`CpuState::gpr`]: the hardware register numbers.
pub mod gpr {
    pub const RAX: usize = 0;
    pub const RCX: usize = 1;
    pub const RDX: usize = 2;
    pub const RBX: usize = 3;
    pub const RSP: usize = 4;
    pub const RBP: usize = 5;
    pub const RSI: usize = 6;
    pub const RDI: usize = 7;
    pub const R8: usize = 8;
    pub const R9: usize = 9;
    pub const R10: usize = 10;
    pub const R11: usize = 11;
    pub const R12: usize = 12;
    pub const R13: usize = 13;
    pub const R14: usize = 14;
    pub const R15: usize = 15;

    pub const NAMES: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
        "r14", "r15",
    ];
}

/// MXCSR at process start under both x86-64 ABIs: all exceptions masked, round to nearest.
pub const MXCSR_DEFAULT: u32 = 0x1F80;
/// The x87 control word after `fninit`: all exceptions masked, 64-bit precision, round to nearest.
pub const FCW_DEFAULT: u16 = 0x037F;

/// x87 / MMX register state, in the layout of the FXSAVE image.
///
/// `st[i]` is the 80-bit value of `ST(i)` (stack-relative). MMX register `MMk` is the low 64 bits
/// of *physical* register `k`, i.e. of `ST((k - TOP) & 7)` where `TOP` is bits 11..=13 of `fsw`;
/// see [`X87State::mm`]. The last-instruction pointers and opcode (FIP, FDP, FOP) are not modelled:
/// the harness installs zero and does not report them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X87State {
    /// Control word.
    pub fcw: u16,
    /// Status word (condition codes, TOP, exception flags).
    pub fsw: u16,
    /// Abridged tag word as FXSAVE stores it: bit `k` set means physical register `k` is not empty.
    pub ftw: u8,
    /// `ST(0)..ST(7)`, each 10 bytes little-endian (64-bit significand, then sign and exponent).
    pub st: [[u8; 10]; 8],
}

impl Default for X87State {
    fn default() -> Self {
        Self { fcw: FCW_DEFAULT, fsw: 0, ftw: 0, st: [[0; 10]; 8] }
    }
}

impl X87State {
    /// The top-of-stack field of the status word.
    pub fn top(&self) -> usize {
        usize::from((self.fsw >> 11) & 7)
    }

    /// The value of MMX register `MMk`.
    pub fn mm(&self, k: usize) -> u64 {
        let st = &self.st[k.wrapping_sub(self.top()) & 7];
        u64::from_le_bytes([st[0], st[1], st[2], st[3], st[4], st[5], st[6], st[7]])
    }

    /// Sets `MMk` the way an MMX instruction does: significand written, exponent all ones. The tag
    /// word and TOP are left alone (a real MMX write also marks every register valid and clears TOP).
    pub fn set_mm(&mut self, k: usize, value: u64) {
        let i = k.wrapping_sub(self.top()) & 7;
        self.st[i][..8].copy_from_slice(&value.to_le_bytes());
        self.st[i][8..].copy_from_slice(&[0xFF, 0xFF]);
    }
}

/// User-visible CPU state of one x86-64 thread, as far as the harness controls it.
///
/// Plain data: build one, change fields, compare with `==` or [`CpuState::diff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuState {
    /// General-purpose registers by hardware number (see [`gpr`]).
    pub gpr: [u64; 16],
    pub rip: u64,
    /// Only the bits in [`flag::ALL`] are installed and reported; every other bit reads as zero.
    pub rflags: u64,
    /// XMM registers: bit 0 of the `u128` is bit 0 of the register.
    pub xmm: [u128; 16],
    /// Bits 128..=255 of the YMM registers.
    pub ymm_hi: [u128; 16],
    pub mxcsr: u32,
    pub fs_base: u64,
    pub gs_base: u64,
    pub x87: X87State,
}

impl Default for CpuState {
    /// All registers zero, flags clear, default MXCSR and x87 control word, empty x87 stack.
    fn default() -> Self {
        Self {
            gpr: [0; 16],
            rip: 0,
            rflags: 0,
            xmm: [0; 16],
            ymm_hi: [0; 16],
            mxcsr: MXCSR_DEFAULT,
            fs_base: 0,
            gs_base: 0,
            x87: X87State::default(),
        }
    }
}

/// A place in a [`CpuState`], as named by [`CpuState::diff`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Loc {
    Gpr(u8),
    Rip,
    /// One flag, identified by its RFLAGS bit mask (a constant of [`flag`]).
    Flag(u64),
    Xmm(u8),
    YmmHi(u8),
    Mxcsr,
    FsBase,
    GsBase,
    Fcw,
    Fsw,
    Ftw,
    St(u8),
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Loc::Gpr(i) => f.write_str(gpr::NAMES[usize::from(i) & 15]),
            Loc::Rip => f.write_str("rip"),
            Loc::Flag(bit) => {
                let name = flag::NAMES.iter().find(|(b, _)| *b == bit).map_or("flag?", |(_, n)| n);
                f.write_str(name)
            }
            Loc::Xmm(i) => write!(f, "xmm{i}"),
            Loc::YmmHi(i) => write!(f, "ymm{i}[255:128]"),
            Loc::Mxcsr => f.write_str("mxcsr"),
            Loc::FsBase => f.write_str("fs_base"),
            Loc::GsBase => f.write_str("gs_base"),
            Loc::Fcw => f.write_str("fcw"),
            Loc::Fsw => f.write_str("fsw"),
            Loc::Ftw => f.write_str("ftw"),
            Loc::St(i) => write!(f, "st{i}"),
        }
    }
}

/// One differing location: its value in the state `diff` was called on, and in the other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffEntry {
    pub loc: Loc,
    pub left: u128,
    pub right: u128,
}

/// The locations at which two states differ, in a fixed order. Empty means equal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateDiff {
    pub entries: Vec<DiffEntry>,
}

impl StateDiff {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops the flag entries whose bit is in `rflags_mask` (e.g. the undefined flags of the
    /// instruction under test).
    #[must_use]
    pub fn ignoring_flags(mut self, rflags_mask: u64) -> Self {
        self.entries.retain(|e| !matches!(e.loc, Loc::Flag(bit) if bit & rflags_mask != 0));
        self
    }

    /// Drops every entry for which `ignore` returns true.
    #[must_use]
    pub fn ignoring(mut self, ignore: impl Fn(Loc) -> bool) -> Self {
        self.entries.retain(|e| !ignore(e.loc));
        self
    }
}

impl fmt::Display for StateDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.entries.is_empty() {
            return f.write_str("(states are equal)");
        }
        for (i, e) in self.entries.iter().enumerate() {
            if i != 0 {
                f.write_str("\n")?;
            }
            match e.loc {
                Loc::Flag(_) => write!(f, "{}: {} != {}", e.loc, e.left, e.right)?,
                Loc::Xmm(_) | Loc::YmmHi(_) => write!(f, "{}: {:#034x} != {:#034x}", e.loc, e.left, e.right)?,
                Loc::St(_) => write!(f, "{}: {:#022x} != {:#022x}", e.loc, e.left, e.right)?,
                Loc::Mxcsr | Loc::Fcw | Loc::Fsw | Loc::Ftw => {
                    write!(f, "{}: {:#06x} != {:#06x}", e.loc, e.left, e.right)?;
                }
                _ => write!(f, "{}: {:#018x} != {:#018x}", e.loc, e.left, e.right)?,
            }
        }
        Ok(())
    }
}

fn st_value(st: &[u8; 10]) -> u128 {
    let mut bytes = [0u8; 16];
    bytes[..10].copy_from_slice(st);
    u128::from_le_bytes(bytes)
}

impl CpuState {
    pub fn flag(&self, bit: u64) -> bool {
        self.rflags & bit != 0
    }

    pub fn set_flag(&mut self, bit: u64, value: bool) {
        if value {
            self.rflags |= bit;
        } else {
            self.rflags &= !bit;
        }
    }

    /// The full 256-bit register `YMMi` as `(low 128 bits, high 128 bits)`.
    pub fn ymm(&self, i: usize) -> (u128, u128) {
        (self.xmm[i], self.ymm_hi[i])
    }

    /// Lists every register and flag whose value differs between `self` (left) and `other`
    /// (right). Flags are compared one by one; bits of `rflags` outside [`flag::ALL`] are ignored.
    pub fn diff(&self, other: &CpuState) -> StateDiff {
        let mut entries = Vec::new();
        let mut cmp = |loc: Loc, left: u128, right: u128| {
            if left != right {
                entries.push(DiffEntry { loc, left, right });
            }
        };
        for i in 0..16 {
            cmp(Loc::Gpr(i as u8), self.gpr[i].into(), other.gpr[i].into());
        }
        cmp(Loc::Rip, self.rip.into(), other.rip.into());
        for (bit, _) in flag::NAMES {
            cmp(Loc::Flag(bit), self.flag(bit).into(), other.flag(bit).into());
        }
        for i in 0..16 {
            cmp(Loc::Xmm(i as u8), self.xmm[i], other.xmm[i]);
        }
        for i in 0..16 {
            cmp(Loc::YmmHi(i as u8), self.ymm_hi[i], other.ymm_hi[i]);
        }
        cmp(Loc::Mxcsr, self.mxcsr.into(), other.mxcsr.into());
        cmp(Loc::FsBase, self.fs_base.into(), other.fs_base.into());
        cmp(Loc::GsBase, self.gs_base.into(), other.gs_base.into());
        cmp(Loc::Fcw, self.x87.fcw.into(), other.x87.fcw.into());
        cmp(Loc::Fsw, self.x87.fsw.into(), other.x87.fsw.into());
        cmp(Loc::Ftw, self.x87.ftw.into(), other.x87.ftw.into());
        for i in 0..8 {
            cmp(Loc::St(i as u8), st_value(&self.x87.st[i]), st_value(&other.x87.st[i]));
        }
        StateDiff { entries }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_states_have_an_empty_diff() {
        let a = CpuState::default();
        assert!(a.diff(&a.clone()).is_empty());
        assert_eq!(a.diff(&a).to_string(), "(states are equal)");
    }

    #[test]
    fn diff_names_registers_and_single_flags() {
        let a = CpuState::default();
        let mut b = a.clone();
        b.gpr[gpr::RBX] = 0x10;
        b.rflags = flag::CF | flag::OF;
        b.xmm[3] = 1;
        b.ymm_hi[15] = 2;
        b.mxcsr = 0x1FA0;
        b.x87.st[1][9] = 0x40;
        let d = a.diff(&b);
        let text = d.to_string();
        assert_eq!(
            text,
            "rbx: 0x0000000000000000 != 0x0000000000000010\n\
             CF: 0 != 1\n\
             OF: 0 != 1\n\
             xmm3: 0x00000000000000000000000000000000 != 0x00000000000000000000000000000001\n\
             ymm15[255:128]: 0x00000000000000000000000000000000 != 0x00000000000000000000000000000002\n\
             mxcsr: 0x1f80 != 0x1fa0\n\
             st1: 0x00000000000000000000 != 0x40000000000000000000"
        );
        let masked = d.clone().ignoring_flags(flag::OF);
        assert_eq!(masked.entries.len(), d.entries.len() - 1);
        assert!(!masked.entries.iter().any(|e| e.loc == Loc::Flag(flag::OF)));
        let only_gpr = d.ignoring(|loc| !matches!(loc, Loc::Gpr(_)));
        assert_eq!(only_gpr.entries, [DiffEntry { loc: Loc::Gpr(3), left: 0, right: 0x10 }]);
    }

    #[test]
    fn bits_outside_the_modelled_flags_are_not_compared() {
        let a = CpuState::default();
        let mut b = a.clone();
        b.rflags = 0x202;
        assert!(a.diff(&b).is_empty());
    }

    #[test]
    fn mmx_registers_follow_top() {
        let mut x = X87State::default();
        x.set_mm(2, 0x1122_3344_5566_7788);
        assert_eq!(x.mm(2), 0x1122_3344_5566_7788);
        assert_eq!(x.st[2][8..], [0xFF, 0xFF]);
        // With TOP = 3, physical register 2 is ST(7).
        let mut y = X87State { fsw: 3 << 11, ..X87State::default() };
        y.set_mm(2, 5);
        assert_eq!(y.st[7][0], 5);
        assert_eq!(y.mm(2), 5);
    }
}
