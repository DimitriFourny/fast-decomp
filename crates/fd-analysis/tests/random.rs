//! `analyze` on random lifter-shaped programs (`fd_opt::gen`, test ISA): no panic, the result
//! verifies and agrees with the optimized input under the frame-aware checker. The programs push,
//! pop, spill to `sp + disp` and call, so every part of the analysis runs; sizes are bounded.
//! `FD_STACK_RANDOM=N` runs N programs of each shape instead of the default.

use fd_analysis::check::{FrameCheckOptions, FrameChecker};
use fd_analysis::stack::StackContext;
use fd_analysis::{AnalysisScratch, Context, Facts, analyze};
use fd_ir::{Function, print, test_isa, verify};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{OptScratch, optimize};

fn dump(func: &Function) -> String {
    let mut text = String::new();
    print(func, &mut text);
    text
}

#[test]
fn random_programs() {
    let count: u64 = std::env::var("FD_STACK_RANDOM").ok().and_then(|n| n.parse().ok()).unwrap_or(400);
    let mut generator = Generator::new(&test_isa::ISA, &test_isa::ABI);
    let mut opt = OptScratch::new();
    let mut scratch = AnalysisScratch::new();
    let mut facts = Facts::default();
    let mut checker = FrameChecker::new();
    let (mut func, mut optimized) = (Function::new(&test_isa::ISA), Function::new(&test_isa::ISA));
    let ctx =
        Context { stack: StackContext::default(), interface: Default::default(), types: Default::default() };
    let (mut promoted, mut compared) = (0u64, 0u64);
    for seed in 0..count {
        for config in [
            GenConfig::lifted(1 + seed as usize % 12, 4 + seed as usize % 9),
            GenConfig::stress(1 + seed as usize % 8, 6),
        ] {
            generator.generate(&mut func, seed, &config);
            optimize(&mut func, &mut opt);
            optimized.clone_from(&func);
            let stats = analyze(&mut func, &test_isa::ABI, &ctx, &mut facts, &mut scratch);
            promoted += u64::from(stats.stack.accesses_promoted);
            if let Err(violations) = verify(&func) {
                panic!(
                    "seed {seed} {config:?}: {}\n--- before\n{}--- after\n{}",
                    violations[0],
                    dump(&optimized),
                    dump(&func)
                );
            }
            let options = FrameCheckOptions {
                runs: 6,
                seed,
                step_limit: 3_000,
                sp: test_isa::SP,
                shadow_space: 0,
                object_bytes: 64,
                escape_rule: ctx.stack.escape_rule,
                frame: &facts.frame,
                is_check: None,
                canary: &[],
                independent_answers: false,
            };
            match checker.check(&optimized, &func, &options) {
                Ok(stats) => compared += u64::from(stats.runs),
                Err(mismatch) => panic!(
                    "seed {seed} {config:?}: {mismatch}\n--- before\n{}--- after\n{}",
                    dump(&optimized),
                    dump(&func)
                ),
            }
        }
    }
    eprintln!("{count} programs per shape: {promoted} accesses promoted, {compared} runs compared");
    assert!(promoted > 0);
}
