//! SSA construction on random programs: the verifier accepts the result and it behaves like the
//! register form.

use fd_ir::{Form, Function, print, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{SsaScratch, build_ssa, build_ssa_with};

fn check(seed: u64, config: &GenConfig, generator: &mut Generator, scratch: &mut SsaScratch) {
    let mut before = Function::new(&test_isa::ISA);
    generator.generate(&mut before, seed, config);
    if let Err(violations) = verify(&before) {
        let mut text = String::new();
        print(&before, &mut text);
        panic!("seed {seed}: the generator produced invalid IR: {}\n{text}", violations[0]);
    }
    let mut after = before.clone();
    build_ssa(&mut after, scratch);
    assert_eq!(after.form, Form::Ssa);
    let dump = |after: &Function| {
        let (mut a, mut b) = (String::new(), String::new());
        print(&before, &mut a);
        print(after, &mut b);
        format!("--- before\n{a}\n--- after\n{b}")
    };
    if let Err(violations) = verify(&after) {
        panic!("seed {seed}: SSA form does not verify: {}\n{}", violations[0], dump(&after));
    }
    let options = EquivOptions { runs: 12, seed, step_limit: 4000, ..EquivOptions::default() };
    if let Err(mismatch) = EquivChecker::new().check(&before, &after, &options) {
        panic!("seed {seed}: {mismatch}\n{}", dump(&after));
    }
}

#[test]
fn random_programs_keep_their_behaviour() {
    let mut generator = Generator::new(&test_isa::ISA, &test_isa::ABI);
    let mut scratch = SsaScratch::new();
    for seed in 0..1500 {
        let config = GenConfig::stress(1 + (seed as usize % 9), 1 + (seed as usize % 5));
        check(seed, &config, &mut generator, &mut scratch);
    }
}

// ---- directed cases: register-form text in, expected SSA text out ----

fn function(form: &str, body: &str) -> Function {
    let mut text = format!("func @0x0 isa=test form={form} {{\n");
    for line in body.trim().split(';') {
        text.push_str(line.trim());
        text.push('\n');
    }
    text.push_str("}\n");
    fd_ir::parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

#[track_caller]
fn ssa(register_form: &str, expected: &str) {
    let before = function("reg", register_form);
    verify(&before).unwrap_or_else(|violations| panic!("input: {}", violations[0]));
    let mut built = before.clone();
    build_ssa(&mut built, &mut SsaScratch::new());
    let mut after = Function::new(&test_isa::ISA);
    built.compact_into(&mut after);
    verify(&after).unwrap_or_else(|violations| panic!("result: {}\n{after}", violations[0]));
    EquivChecker::new()
        .check(&before, &after, &EquivOptions::default())
        .unwrap_or_else(|mismatch| panic!("{mismatch}"));
    let expected = function("ssa", expected);
    let canonical = |func: &Function| {
        let mut text = String::new();
        fd_ir::print_canonical(func, &mut text);
        text
    };
    assert!(
        after.structural_eq(&expected),
        "unexpected SSA form:\n--- got\n{}--- expected\n{}",
        canonical(&after),
        canonical(&expected)
    );
}

#[test]
fn registers_become_values() {
    // A read before any write is the entry value; a write is just the value written.
    ssa(
        "b0:; v0:64 = getreg r1; v1:64 = const 1; v2:64 = add v0, v1; setreg r0, v2; v3:64 = getreg r0; setreg r2, v3; return [r0, r2, r3]",
        "b0:; v0:64 = entryreg r1; v1:64 = entryreg r3; v2:64 = const 1; v3:64 = add v0, v2; return [r0=v3, r2=v3, r3=v1]",
    );
}

#[test]
fn a_register_with_an_entry_value_reads_as_the_constant() {
    // `zf` stands for a premise register (x86-64 `df`): its entry value is 0. It keeps that value
    // across a call that neither writes nor clobbers it, and a write in the code still flows.
    let text = "b0:; v0:1 = getreg zf; v1:64 = const 8; v2:64 = const 0xfffffffffffffff8; \
                v3:64 = select v0, v2, v1; setreg r0, v3; v4:64 = const 0x1000; \
                v5 = call v4 direct=0x1000 [r1, sp] -> {r0}; v6:1 = getreg zf; v7:64 = zext v6; \
                setreg r2, v7; v8:1 = const 1; setreg zf, v8; v9:1 = getreg zf; v10:64 = zext v9; \
                setreg r3, v10; return [r0, r2, r3]";
    let before = function("reg", text);
    let mut after = before.clone();
    build_ssa_with(&mut after, &mut SsaScratch::new(), &[(test_isa::ZF, 0)]);
    verify(&after).unwrap_or_else(|violations| panic!("result: {}\n{after}", violations[0]));
    let mut printed = String::new();
    print(&after, &mut printed);
    assert!(!printed.contains("entryreg zf"), "{printed}");
    // The check gives both sides the premise; without it the random states disagree.
    let premise = EquivOptions { entry_values: &[(test_isa::ZF, 0)], ..EquivOptions::default() };
    EquivChecker::new().check(&before, &after, &premise).unwrap_or_else(|mismatch| panic!("{mismatch}"));
    assert!(EquivChecker::new().check(&before, &after, &EquivOptions::default()).is_err());
}

#[test]
fn calls_take_snapshots_and_define_what_is_read_later() {
    // The snapshot is the read list in order. r0 and r1 are clobbered; only r0 is read
    // afterwards, so only it gets a projection. r4 is not clobbered and keeps its value.
    ssa(
        "b0:; v0:64 = getreg r4; setreg r1, v0; v1:64 = const 0x1000; v2 = call v1 direct=0x1000 [r1, r2, sp] -> {r0, r1}; \
         v3:64 = getreg r0; v4:64 = getreg r4; v5:64 = add v3, v4; setreg r0, v5; return [r0, r4]",
        "b0:; v0:64 = entryreg r4; v1:64 = entryreg r2; v2:64 = entryreg sp; v3:64 = const 0x1000; \
         v4 = call v3 direct=0x1000 [r1=v0, r2=v1, sp=v2] -> {r0, r1}; v5:64 = calldef v4, r0; v6:64 = add v5, v0; return [r0=v6, r4=v0]",
    );
    // An unknown effect likewise, with `effectdef`.
    ssa(
        "b0:; v0 = unknown syscall mem=rw [r0, r1] -> {r0, zf}; v1:1 = getreg zf; v2:64 = zext v1; setreg r2, v2; return [r0, r2]",
        "b0:; v0:64 = entryreg r0; v1:64 = entryreg r1; v2 = unknown syscall mem=rw [r0=v0, r1=v1] -> {r0, zf}; \
         v3:64 = effectdef v2, r0; v4:1 = effectdef v2, zf; v5:64 = zext v4; return [r0=v3, r2=v5]",
    );
}

#[test]
fn clobbered_registers_read_as_one_value() {
    // After the call r1 and r2 are clobbered: one `undef.clobber` each, in the entry block, for
    // both calls; no projection. Only r0 is written.
    ssa(
        "b0:; v0:64 = const 0x1000; v1 = call v0 [r1, r2, sp] -> {r0} clobbers {r1, r2}; \
         v2 = call v0 [r1, r2, sp] -> {r0} clobbers {r1, r2}; v3:64 = getreg r0; setreg r1, v3; v4 = call v0 [r1, r2, sp] -> {r0} clobbers {r1, r2}; \
         return [r0, r1, r2]",
        "b0:; v0:64 = entryreg r1; v1:64 = entryreg r2; v2:64 = entryreg sp; v3:64 = undef.clobber r1; v4:64 = undef.clobber r2; \
         v5:64 = const 0x1000; v6 = call v5 [r1=v0, r2=v1, sp=v2] -> {r0} clobbers {r1, r2}; \
         v7 = call v5 [r1=v3, r2=v4, sp=v2] -> {r0} clobbers {r1, r2}; v8:64 = calldef v7, r0; \
         v9 = call v5 [r1=v8, r2=v4, sp=v2] -> {r0} clobbers {r1, r2}; v10:64 = calldef v9, r0; \
         return [r0=v10, r1=v3, r2=v4]",
    );
    // An unknown effect's clobbers too.
    ssa(
        "b0:; v0 = unknown io mem=none [] -> {r0} clobbers {zf}; return [r0, zf]",
        "b0:; v0:1 = undef.clobber zf; v1 = unknown io mem=none [] -> {r0} clobbers {zf}; v2:64 = effectdef v1, r0; return [r0=v2, zf=v0]",
    );
}

#[test]
fn paths_that_both_clobber_agree_at_the_merge() {
    // Different calls on the two paths clobber r1: no parameter for it. r0 is each call's
    // result: a parameter. r2 is clobbered on one path only: a parameter.
    ssa(
        "b0:; v0:1 = getreg zf; v1:64 = const 0x1000; branch v0, b1, b2; \
         b1:; v2 = call v1 [sp] -> {r0} clobbers {r1, r2}; jump b3; \
         b2:; v3 = call v1 [sp] -> {r0} clobbers {r1}; jump b3; \
         b3:; return [r0, r1, r2]",
        "b0:; v0:1 = entryreg zf; v1:64 = entryreg sp; v3:64 = undef.clobber r1; v2:64 = undef.clobber r2; v4:64 = entryreg r2; \
         v5:64 = const 0x1000; branch v0, b1, b2; \
         b1:; v6 = call v5 [sp=v1] -> {r0} clobbers {r1, r2}; v7:64 = calldef v6, r0; jump b3(v7, v2); \
         b2:; v8 = call v5 [sp=v1] -> {r0} clobbers {r1}; v9:64 = calldef v8, r0; jump b3(v9, v4); \
         b3(v10:64, v11:64):; return [r0=v10, r1=v3, r2=v11]",
    );
    // Around a loop: a register the loop body clobbers is the clobbered value at the header
    // only if it was clobbered before the loop too.
    ssa(
        "b0:; v0:64 = const 0x1000; v1 = call v0 [sp] -> {r0} clobbers {r1}; jump b1; \
         b1:; v2:1 = getreg zf; v3 = call v0 [r1, sp] -> {r0} clobbers {r1}; branch v2, b1, b2; b2:; return [r1]",
        "b0:; v0:64 = entryreg sp; v1:1 = entryreg zf; v2:64 = undef.clobber r1; v3:64 = const 0x1000; \
         v4 = call v3 [sp=v0] -> {r0} clobbers {r1}; jump b1; \
         b1:; v5 = call v3 [r1=v2, sp=v0] -> {r0} clobbers {r1}; branch v1, b1, b2; b2:; return [r1=v2]",
    );
}

#[test]
fn merges_become_parameters() {
    // r0 differs on the two paths: a parameter. r1 is the same on both: none.
    ssa(
        "b0:; v0:1 = getreg zf; branch v0, b1, b2; b1:; v1:64 = const 1; setreg r0, v1; jump b3; b2:; v2:64 = const 2; setreg r0, v2; jump b3; \
         b3:; return [r0, r1]",
        "b0:; v0:1 = entryreg zf; v1:64 = entryreg r1; branch v0, b1, b2; b1:; v2:64 = const 1; jump b3(v2); b2:; v3:64 = const 2; jump b3(v3); \
         b3(v4:64):; return [r0=v4, r1=v1]",
    );
}

#[test]
fn loops_carry_only_what_changes() {
    // r0 is updated in the loop; r1 is only read there.
    ssa(
        "b0:; jump b1; b1:; v0:64 = getreg r0; v1:64 = getreg r1; v2:64 = add v0, v1; setreg r0, v2; v3:1 = ult v2, v1; branch v3, b1, b2; b2:; return [r0, r1]",
        "b0:; v0:64 = entryreg r1; v1:64 = entryreg r0; jump b1(v1); b1(v2:64):; v3:64 = add v2, v0; v4:1 = ult v3, v0; branch v4, b1(v3), b2; \
         b2:; return [r0=v3, r1=v0]",
    );
}

#[test]
fn an_entry_with_predecessors_gets_a_block_in_front() {
    // The function starts with its loop: entry values cannot live in a merge block. (The new
    // block has the highest id; the expected text places it last and names it as the entry.)
    let before = function(
        "reg",
        "b0:; v0:64 = getreg r0; v1:64 = const 1; v2:64 = sub v0, v1; setreg r0, v2; v3:64 = const 0; v4:1 = ne v2, v3; branch v4, b0, b1; b1:; return [r0]",
    );
    let mut after = before.clone();
    build_ssa(&mut after, &mut SsaScratch::new());
    verify(&after).unwrap_or_else(|violations| panic!("{}", violations[0]));
    EquivChecker::new().check(&before, &after, &EquivOptions::default()).unwrap();
    let entry = after.entry();
    assert_eq!(after.num_params(entry), 0);
    assert_eq!(
        after.block_insts(entry).map(|inst| after.op(inst)).collect::<Vec<_>>(),
        [fd_ir::Op::EntryReg, fd_ir::Op::Jump]
    );
    let loop_block = after.block_succs(entry).map(|edge| after.edge_target(edge)).next().unwrap();
    assert_eq!(after.num_params(loop_block), 1);
}

#[test]
fn unreachable_blocks_are_dropped() {
    ssa(
        "b0:; v0:64 = getreg r1; setreg r0, v0; return [r0]; b1:; v1:64 = getreg r2; setreg r0, v1; jump b1",
        "b0:; v0:64 = entryreg r1; return [r0=v0]",
    );
}

/// An irreducible loop (two entries). r0 is never written: Braun's simple rule leaves a pair of
/// parameters that only receive each other and the entry value; the component search removes
/// them. r1 is written in one of the two blocks and needs its parameters.
#[test]
fn irreducible_loops_get_minimal_parameters() {
    ssa(
        "b0:; v0:1 = getreg zf; branch v0, b1, b2; \
         b1:; v1:64 = getreg r0; v2:64 = getreg r1; v3:64 = add v2, v1; setreg r1, v3; v4:1 = ult v3, v1; branch v4, b2, b3; \
         b2:; v5:64 = getreg r0; v6:64 = getreg r1; v7:1 = ult v6, v5; branch v7, b1, b3; \
         b3:; return [r0, r1]",
        "b0:; v0:1 = entryreg zf; v1:64 = entryreg r0; v2:64 = entryreg r1; branch v0, b1(v2), b2(v2); \
         b1(v3:64):; v4:64 = add v3, v1; v5:1 = ult v4, v1; branch v5, b2(v4), b3(v4); \
         b2(v6:64):; v7:1 = ult v6, v1; branch v7, b1(v6), b3(v6); \
         b3(v8:64):; return [r0=v1, r1=v8]",
    );
}

#[test]
fn values_used_across_blocks_and_ssa_input() {
    // A value of a dominating block used directly (allowed in register form).
    ssa(
        "b0:; v0:64 = getreg r1; v1:64 = not v0; jump b1; b1:; setreg r0, v1; return [r0]",
        "b0:; v0:64 = entryreg r1; v1:64 = not v0; jump b1; b1:; return [r0=v1]",
    );
    // A function already in SSA form is left alone.
    let mut func = function("ssa", "b0:; v0:64 = entryreg r1; return [r0=v0]");
    let copy = func.clone();
    build_ssa(&mut func, &mut SsaScratch::new());
    assert!(func.structural_eq(&copy));
}
