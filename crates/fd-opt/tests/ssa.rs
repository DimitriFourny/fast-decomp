//! SSA construction on random programs: the verifier accepts the result and it behaves like the
//! register form.

use fd_ir::{Form, Function, print, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{SsaScratch, build_ssa};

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
