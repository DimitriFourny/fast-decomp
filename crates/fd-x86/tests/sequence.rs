//! Straight-line sequences of random instructions against the CPU, lifted as one block with the
//! lifter's real flag liveness: what the single-instruction sweep cannot see (register values
//! reused across instructions, flags computed only for the instructions that read them, flags
//! skipped when dead).
//!
//! ```sh
//! cargo test -p fd-x86 --test sequence
//! FD_SEQUENCES=200000 tools/heavy cargo test --release -p fd-x86 --test sequence -- --nocapture
//! ```

mod common;

use common::{Lifted, V1, print_ir};
use fd_ir::Op;
use fd_testkit::generate::{Instance, host_codes};
use fd_testkit::iced_x86::{Code, FlowControl, Mnemonic, OpKind};
use fd_testkit::state::flag;
use fd_testkit::{Outcome, Rng, flags, skip_without_native};

/// Instances that can sit anywhere in a sequence: no control flow, no register the memory
/// operand depends on, nothing addressed relative to RIP.
fn usable(v1: &mut V1, code: Code, index: u32) -> Option<Instance> {
    let instance = v1.generator.instance(code, index).ok()?;
    let ins = &instance.instruction;
    let ok = ins.flow_control() == FlowControl::Next
        && instance.constraints.is_empty()
        && !ins.is_ip_rel_memory_operand()
        && !ins.is_string_instruction()
        && !matches!(ins.mnemonic(), Mnemonic::Enter | Mnemonic::Wrfsbase | Mnemonic::Wrgsbase | Mnemonic::Ldmxcsr | Mnemonic::Vldmxcsr)
        // Their NaN results are compared loosely (see `loose_nan_lanes`), which a later
        // instruction of the sequence would turn into a real difference.
        && common::loose_nan_lanes(ins.mnemonic()).is_none()
        && v1.lift(&instance, false) != Lifted::Unknown;
    ok.then_some(instance)
}

fn touches_vectors(instance: &Instance) -> bool {
    let ins = &instance.instruction;
    (0..ins.op_count()).any(|i| ins.op_kind(i) == OpKind::Register && ins.op_register(i).is_vector_register())
}

#[test]
fn sequences_match_the_cpu() {
    let runner = skip_without_native!();
    let mut v1 = V1::new(runner, 0x5E9);
    let sequences: u64 = std::env::var("FD_SEQUENCES").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    // Integer instructions are a minority of the codes and the majority of real code: draw
    // them separately.
    let (mut integer, mut vector) = (Vec::new(), Vec::new());
    for &code in host_codes() {
        for index in 0..v1.generator.form_count(code).min(6) {
            if let Some(instance) = usable(&mut v1, code, index) {
                if touches_vectors(&instance) { vector.push(instance) } else { integer.push(instance) }
            }
        }
    }
    println!("{} integer and {} vector instances", integer.len(), vector.len());
    let mut rng = Rng::new(0x5E9_0001);
    let (mut compared, mut skipped, mut instructions) = (0u64, 0u64, 0u64);
    'sequence: for round in 0..sequences {
        let length = 2 + rng.below(6) as usize;
        let picks: Vec<&Instance> = (0..length)
            .map(|_| {
                let pool = if rng.below(4) == 0 { &vector } else { &integer };
                &pool[rng.below(pool.len() as u64) as usize]
            })
            .collect();
        let bytes: Vec<u8> = picks.iter().flat_map(|i| i.bytes.iter().copied()).collect();
        let mut scenario = v1.generator.scenario(picks[0], round as u32);
        let mut memory = v1.layout().memory(&bytes);
        for region in scenario.mem.regions().iter().filter(|r| r.perm.writable()) {
            assert!(memory.write(region.addr, &region.data));
        }
        scenario.mem = memory.clone();

        // Native: one step per instruction. A fault, an undefined result, or a read of a flag
        // an earlier instruction left undefined ends the attempt.
        let mut state = scenario.state.clone();
        let mut undefined = 0u64;
        for pick in &picks {
            let ins = &pick.instruction;
            let effects = flags::effects(ins);
            if effects.read & undefined != 0 || common::skip_undefined_result(ins, &state) {
                skipped += 1;
                continue 'sequence;
            }
            let after = flags::undefined_after(ins, &state);
            let Ok(Outcome::Stepped { state: next, mem: changes }) = v1.runner.run(&state, &memory) else {
                skipped += 1;
                continue 'sequence;
            };
            // A flag stays undefined until an instruction certainly rewrites it; a shift by a
            // variable count may leave everything alone.
            let rewritten = if next.rflags & flag::STATUS == state.rflags & flag::STATUS && after == 0 {
                0
            } else {
                effects.modified()
            };
            undefined = undefined & !rewritten | after;
            memory.apply(&changes);
            state = next;
        }
        let mut native = Outcome::Stepped { state, mem: scenario.mem.changes_to(&memory) };

        assert_eq!(v1.lift_sequence(&bytes), length + 1);
        let has_unknown =
            v1.func.blocks().any(|b| v1.func.block_insts(b).any(|i| v1.func.op(i) == Op::Unknown));
        assert!(!has_unknown);
        let listing: Vec<String> = picks.iter().map(|p| p.to_string()).collect();
        let mut model = v1.run_model(picks[0], &scenario).unwrap_or_else(|e| {
            panic!("round {round}\n{}\n{e}\n{}", listing.join("\n"), print_ir(&v1.func));
        });
        native.state_mut().mxcsr &= !0x3F;
        model.state_mut().mxcsr &= !0x3F;
        // The status flags are dead at the end of the sequence.
        if let Some(diff) = native.mismatch(&model, flag::STATUS) {
            panic!("round {round}\n{}\n{diff}\n{}", listing.join("\n"), print_ir(&v1.func));
        }
        compared += 1;
        instructions += length as u64;
    }
    println!("{compared} sequences ({instructions} instructions) agree; {skipped} skipped");
    assert!(compared * 2 > sequences);
}
