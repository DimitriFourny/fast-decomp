//! Fused conditions against the CPU: a flag-setting instruction followed by `setcc`, `cmovcc` or
//! `jcc`, lifted with the real flag liveness (so the flags are dead and the condition is computed
//! from the first instruction's operands), executed natively as two single steps.

mod common;

use common::{V1, print_ir};
use fd_ir::{Op, RegClass};
use fd_testkit::generate::codes_of;
use fd_testkit::iced_x86::{Mnemonic, Register};
use fd_testkit::state::flag;
use fd_testkit::{Outcome, flags, skip_without_native};
use fd_x86::ISA;

/// The readers appended to the flag-setting instruction, for condition number `cc` (0..16).
fn readers(cc: u8) -> [Vec<u8>; 3] {
    [
        vec![0x41, 0x0F, 0x90 | cc, 0xC3], // setcc r11b
        vec![0x4D, 0x0F, 0x40 | cc, 0xD1], // cmovcc r10, r9
        vec![0x70 | cc, 0x10],             // jcc +0x10
    ]
}

/// Instructions put between the flag source and the reader in a third of the sequences. They
/// change no flag, so the reader is still fused across them: an x87 instruction that becomes an
/// `Unknown` effect, and a `rep stosb` (run with RCX = 0), which becomes a loop of IR blocks.
const FILLERS: [&[u8]; 3] = [&[], &[0xD9, 0xD0], &[0xF3, 0xAA]];

/// Which conditions (by number) each class of flag source can be fused with.
fn fusable(mnemonic: Mnemonic) -> &'static [u8] {
    use Mnemonic as M;
    const ALL: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    match mnemonic {
        M::Add | M::Adc | M::Sbb | M::Inc | M::Dec => &[4, 5, 8, 9, 10, 11],
        M::Bt | M::Bts | M::Btr | M::Btc => &[2, 3],
        _ => ALL,
    }
}

#[test]
fn fused_conditions_match_the_cpu() {
    use Mnemonic as M;
    let runner = skip_without_native!();
    let mut v1 = V1::new(runner, 0xF05E);
    let sources = [
        M::Cmp,
        M::Sub,
        M::Neg,
        M::Test,
        M::And,
        M::Or,
        M::Xor,
        M::Add,
        M::Adc,
        M::Sbb,
        M::Inc,
        M::Dec,
        M::Bt,
        M::Bts,
        M::Btr,
        M::Btc,
        M::Comiss,
        M::Comisd,
        M::Ucomiss,
        M::Ucomisd,
        M::Vcomiss,
        M::Vucomisd,
    ];
    let (mut runs, mut fused_functions) = (0u64, 0u64);
    for mnemonic in sources {
        for &code in codes_of(mnemonic) {
            for index in 0..v1.generator.form_count(code).clamp(2, 3) {
                let Ok(instance) = v1.generator.instance(code, index) else { continue };
                for cc in 0..16u8 {
                    // One of the three readers per condition, a different one for each instance.
                    let kind = (index as usize + usize::from(cc)) % 3;
                    {
                        let reader = &readers(cc)[kind];
                        // `rep stosb` needs RCX = 0 when it runs: not after an instruction that
                        // addresses through RCX or writes it.
                        let uses_rcx = instance.constraints.iter().any(
                            |c| matches!(c, fd_testkit::generate::Constraint::Gpr { reg, .. } if *reg == 1),
                        ) || instance.instruction.op0_register().full_register()
                            == Register::RCX;
                        let filler = if uses_rcx {
                            FILLERS[0]
                        } else {
                            FILLERS[(index as usize / 3 + usize::from(cc)) % 3]
                        };
                        let mut bytes = instance.bytes.clone();
                        bytes.extend_from_slice(filler);
                        bytes.extend_from_slice(reader);
                        // The sequence and the `int3` that follows it.
                        let count = 3 + usize::from(!filler.is_empty());
                        assert_eq!(v1.lift_sequence(&bytes), count, "{instance}");
                        let text = print_ir(&v1.func);
                        let reads_flags = v1.func.blocks().any(|block| {
                            v1.func.block_insts(block).any(|inst| {
                                let data = v1.func.inst(inst);
                                data.op == Op::GetReg
                                    && ISA.regs[data.reg().index()].class == RegClass::Flag
                                    && data.reg() != fd_x86::regs::DF
                            })
                        });
                        let expect_fused = fusable(mnemonic).contains(&cc) && !reads_carry_in(mnemonic);
                        if expect_fused {
                            assert!(!reads_flags, "{instance} + cc {cc}: not fused\n{text}");
                            fused_functions += 1;
                        }
                        let read = flags::effects(&fd_testkit::x86::decode(reader, 0)).read;
                        for variant in 0..2 {
                            let mut scenario = v1.generator.scenario(&instance, variant);
                            // A condition on a flag the first instruction leaves undefined has
                            // no defined outcome.
                            if flags::undefined_after(&instance.instruction, &scenario.state) & read != 0 {
                                continue;
                            }
                            scenario.mem = {
                                let mut mem = v1.layout().memory(&bytes);
                                for region in scenario.mem.regions().iter().filter(|r| r.perm.writable()) {
                                    assert!(mem.write(region.addr, &region.data));
                                }
                                mem
                            };
                            if !filler.is_empty() {
                                scenario.state.gpr[1] = 0;
                            }
                            let Ok(Outcome::Stepped { state: mut middle, mem: changes }) =
                                v1.runner.run(&scenario.state, &scenario.mem)
                            else {
                                continue;
                            };
                            let mut memory = scenario.mem.clone();
                            memory.apply(&changes);
                            if !filler.is_empty() {
                                let Ok(Outcome::Stepped { state, .. }) = v1.runner.run(&middle, &memory)
                                else {
                                    panic!("{instance}: the filler did not complete");
                                };
                                middle = state;
                            }
                            let Ok(Outcome::Stepped { state: last, mem: more }) =
                                v1.runner.run(&middle, &memory)
                            else {
                                panic!("{instance} + reader {kind} cc {cc}: the reader did not complete");
                            };
                            memory.apply(&more);
                            let mut native =
                                Outcome::Stepped { state: last, mem: scenario.mem.changes_to(&memory) };
                            let mut model = v1.run_model(&instance, &scenario).unwrap_or_else(|e| {
                                panic!("{instance} + reader {kind} cc {cc}: {e}\n{text}");
                            });
                            native.state_mut().mxcsr &= !0x3F;
                            model.state_mut().mxcsr &= !0x3F;
                            // The status flags are dead after the pair, so the model leaves them.
                            if let Some(diff) = native.mismatch(&model, flag::STATUS) {
                                panic!(
                                    "{instance} + reader {kind} cc {cc}, index {index} variant {variant}\n{diff}\n{text}"
                                );
                            }
                            runs += 1;
                        }
                    }
                }
            }
        }
    }
    println!("{runs} runs agree; {fused_functions} fused sequences");
    assert!(runs > 10_000 && fused_functions > 4_000);
}

/// `adc` and `sbb` read CF themselves, which is a flag read that has nothing to do with fusion.
fn reads_carry_in(mnemonic: Mnemonic) -> bool {
    matches!(mnemonic, Mnemonic::Adc | Mnemonic::Sbb)
}
