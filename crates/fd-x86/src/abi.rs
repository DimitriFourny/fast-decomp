//! The two x86-64 calling conventions as plain data over the register roots.

use fd_ir::{AbiDesc, RegId, RegSet};

use crate::regs::*;

/// State both conventions let a callee destroy besides its own volatile registers: the status
/// flags, the upper YMM halves, the x87 / MMX data registers with their status and tag words, and
/// the AVX-512-only state. Not included, because a conforming callee leaves them alone: `df`
/// (clear at every call and return, premise P3), `mxcsr` and `fpcw` (control bits are preserved;
/// MXCSR's status bits are not modelled), the FS and GS bases.
const COMMON_CLOBBERS: RegSet =
    STATUS_FLAG_SET.union(YMM_HI_ALL).union(FPR_ALL).union(RegSet::from_regs(&[FPSW, FPTW, AVX512]));

const SYSV_INT_ARGS: [RegId; 6] = [RDI, RSI, RDX, RCX, R8, R9];
const SYSV_VEC_ARGS: [RegId; 8] = [XMM0, XMM1, XMM2, XMM3, XMM4, XMM5, XMM6, XMM7];

/// System V AMD64 (Linux, BSD, macOS).
pub static SYSV: AbiDesc = AbiDesc {
    name: "sysv",
    int_args: &SYSV_INT_ARGS,
    vec_args: &SYSV_VEC_ARGS,
    args_share_positions: false,
    int_results: &[RAX, RDX],
    vec_results: &[XMM0, XMM1],
    callee_saved: RegSet::from_regs(&[RBX, RBP, R12, R13, R14, R15]),
    sp: RSP,
    shadow_space: 0,
    red_zone: 128,
    call_clobbers: RegSet::from_regs(&[RAX, RCX, RDX, RSI, RDI, R8, R9, R10, R11])
        .union(XMM_ALL)
        .union(COMMON_CLOBBERS),
    stack_align: 16,
    return_address_bytes: 8,
    link: None,
};

/// Windows x64.
pub static WIN64: AbiDesc = AbiDesc {
    name: "win64",
    int_args: &[RCX, RDX, R8, R9],
    vec_args: &[XMM0, XMM1, XMM2, XMM3],
    args_share_positions: true,
    int_results: &[RAX],
    vec_results: &[XMM0],
    callee_saved: RegSet::from_regs(&[
        RBX, RBP, RSI, RDI, R12, R13, R14, R15, XMM6, XMM7, XMM8, XMM9, XMM10, XMM11, XMM12, XMM13, XMM14,
        XMM15,
    ]),
    sp: RSP,
    shadow_space: 32,
    red_zone: 0,
    call_clobbers: RegSet::from_regs(&[RAX, RCX, RDX, R8, R9, R10, R11, XMM0, XMM1, XMM2, XMM3, XMM4, XMM5])
        .union(COMMON_CLOBBERS),
    stack_align: 16,
    return_address_bytes: 8,
    link: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clobbers_and_callee_saved_are_disjoint() {
        for abi in [&SYSV, &WIN64] {
            assert!(abi.call_clobbers.intersection(abi.callee_saved).is_empty(), "{}", abi.name);
            assert!(!abi.call_clobbers.contains(abi.sp) && !abi.callee_saved.contains(abi.sp));
            // Every general-purpose register is either volatile, preserved or the stack pointer.
            for reg in ALL_GPRS {
                let known = abi.call_clobbers.contains(reg) || abi.callee_saved.contains(reg) || reg == RSP;
                assert!(known, "{} {reg:?}", abi.name);
            }
            assert!(abi.int_args.iter().chain(abi.vec_args).all(|&r| abi.call_clobbers.contains(r)));
            assert!(abi.int_results.iter().chain(abi.vec_results).all(|&r| abi.call_clobbers.contains(r)));
            assert!(STATUS_FLAG_SET.is_subset(&abi.call_clobbers) && !abi.call_clobbers.contains(DF));
            assert!(YMM_HI_ALL.is_subset(&abi.call_clobbers));
            assert_eq!(abi.return_address_bytes, 8);
        }
    }

    #[test]
    fn the_two_conventions() {
        assert_eq!((SYSV.red_zone, SYSV.shadow_space), (128, 0));
        assert_eq!((WIN64.red_zone, WIN64.shadow_space), (0, 32));
        assert!(WIN64.args_share_positions && !SYSV.args_share_positions);
        assert!(WIN64.callee_saved.contains(XMM6) && WIN64.callee_saved.contains(XMM15));
        assert!(WIN64.call_clobbers.contains(XMM5) && !WIN64.call_clobbers.contains(XMM6));
        assert!(WIN64.callee_saved.contains(RSI) && SYSV.call_clobbers.contains(RSI));
        let mut reads = Vec::new();
        SYSV.call_reads(&mut reads);
        assert_eq!(reads.len(), 6 + 8 + 1);
        WIN64.return_reads(&mut reads);
        assert_eq!(reads.len(), 1 + 1 + 18 + 1);
    }
}
