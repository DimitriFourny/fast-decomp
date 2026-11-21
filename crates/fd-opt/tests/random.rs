//! The whole optimiser on random programs: the result verifies, behaves like the input (validity
//! check V3) and is a fixpoint of `simplify`.

use fd_ir::{Function, print, print_canonical, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{OptScratch, RuleKind, SimplifyStats, optimize, simplify};

struct Harness {
    generator: Generator,
    scratch: OptScratch,
    checker: EquivChecker,
    before: Function,
    fired: [u64; RuleKind::COUNT],
    step_limited: u64,
    runs: u64,
}

impl Harness {
    fn new() -> Harness {
        Harness {
            generator: Generator::new(&test_isa::ISA, &test_isa::ABI),
            scratch: OptScratch::new(),
            checker: EquivChecker::new(),
            before: Function::new(&test_isa::ISA),
            fired: [0; RuleKind::COUNT],
            step_limited: 0,
            runs: 0,
        }
    }

    fn check(&mut self, seed: u64, config: &GenConfig, runs: u32) {
        self.generator.generate(&mut self.before, seed, config);
        let mut after = self.before.clone();
        let stats = optimize(&mut after, &mut self.scratch);
        let dump = |before: &Function, after: &Function| {
            let (mut a, mut b) = (String::new(), String::new());
            print(before, &mut a);
            print(after, &mut b);
            format!("--- before\n{a}\n--- after\n{b}")
        };
        if let Err(violations) = verify(&after) {
            panic!(
                "seed {seed}: the result does not verify: {}\n{}",
                violations[0],
                dump(&self.before, &after)
            );
        }
        let mut sp = fd_ir::RegSet::EMPTY;
        sp.insert(test_isa::SP);
        let options =
            EquivOptions { runs, seed, step_limit: 3000, scribble_skip: sp, ..EquivOptions::default() };
        match self.checker.check(&self.before, &after, &options) {
            Ok(stats) => {
                self.step_limited += u64::from(stats.step_limited);
                self.runs += u64::from(stats.runs);
            }
            Err(mismatch) => panic!("seed {seed}: {mismatch}\n{}", dump(&self.before, &after)),
        }
        // Idempotence: simplifying the (compacted) result again changes nothing.
        let mut again = after.clone();
        let second: SimplifyStats = simplify(&mut again, &mut self.scratch.simplify);
        if second.total_fired() != 0 || !again.structural_eq(&after) {
            let (mut a, mut b) = (String::new(), String::new());
            print_canonical(&after, &mut a);
            print_canonical(&again, &mut b);
            panic!(
                "seed {seed}: simplify is not idempotent ({:?})\n--- once\n{a}\n--- twice\n{b}",
                second.fired
            );
        }
        for (total, &fired) in self.fired.iter_mut().zip(&stats.simplify.fired) {
            *total += u64::from(fired);
        }
    }

    fn report(&self, name: &str) {
        let fired: Vec<String> = RuleKind::ALL
            .iter()
            .map(|&kind| format!("{} {}", kind.name(), self.fired[kind as usize]))
            .collect();
        println!(
            "{name}: {} runs, {} step-limited; rules fired: {}",
            self.runs,
            self.step_limited,
            fired.join(", ")
        );
    }
}

#[test]
fn stress_programs() {
    let mut harness = Harness::new();
    for seed in 0..3000 {
        let config = GenConfig::stress(1 + (seed as usize % 10), 1 + (seed as usize % 6));
        harness.check(seed, &config, 10);
    }
    harness.report("stress");
    // Every family of rules must have been exercised.
    for kind in RuleKind::ALL {
        assert!(harness.fired[kind as usize] > 0, "no {} rule fired", kind.name());
    }
}

#[test]
fn lifted_programs() {
    let mut harness = Harness::new();
    for seed in 0..600 {
        let config = GenConfig::lifted(2 + (seed as usize % 24), 6);
        harness.check(seed, &config, 8);
    }
    harness.report("lifted");
}

/// The deep sweep: `cargo test -p fd-opt --release --test random -- --ignored` (through
/// `tools/heavy`). `FD_OPT_SWEEP` sets the number of programs (default 200,000).
#[test]
#[ignore = "long: run in release mode through tools/heavy"]
fn deep_sweep() {
    let programs: u64 = std::env::var("FD_OPT_SWEEP").ok().and_then(|n| n.parse().ok()).unwrap_or(200_000);
    let mut harness = Harness::new();
    for seed in 0..programs {
        let seed = 1_000_000 + seed;
        harness.check(seed, &sweep_config(seed), 24);
    }
    harness.report("deep sweep");
}

fn sweep_config(seed: u64) -> GenConfig {
    if seed.is_multiple_of(4) {
        GenConfig::lifted(1 + (seed as usize % 40), 1 + (seed as usize / 7 % 9))
    } else {
        GenConfig::stress(1 + (seed as usize % 14), 1 + (seed as usize / 5 % 8))
    }
}

/// Reproduces one program of the deep sweep: `FD_OPT_SEED=1007257 cargo test -p fd-opt --test
/// random one_seed -- --ignored`.
#[test]
#[ignore = "reproduces a seed of the deep sweep"]
fn one_seed() {
    let Some(seed) = std::env::var("FD_OPT_SEED").ok().and_then(|n| n.parse::<u64>().ok()) else {
        println!("FD_OPT_SEED is not set: nothing to reproduce");
        return;
    };
    Harness::new().check(seed, &sweep_config(seed), 24);
}
