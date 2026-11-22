//! `unthread` on random programs: the result verifies, behaves like its input (validity check
//! V3) and is a fixpoint of the pass.

use fd_ir::{Function, print, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{OptScratch, UnthreadScratch, UnthreadStats, optimize, unthread};

struct Harness {
    generator: Generator,
    scratch: OptScratch,
    unthread: UnthreadScratch,
    checker: EquivChecker,
    before: Function,
    total: UnthreadStats,
    runs: u64,
}

impl Harness {
    fn new() -> Harness {
        Harness {
            generator: Generator::new(&test_isa::ISA, &test_isa::ABI),
            scratch: OptScratch::new(),
            unthread: UnthreadScratch::new(),
            checker: EquivChecker::new(),
            before: Function::new(&test_isa::ISA),
            total: UnthreadStats::default(),
            runs: 0,
        }
    }

    fn check(&mut self, seed: u64, config: &GenConfig, runs: u32) {
        self.generator.generate(&mut self.before, seed, config);
        optimize(&mut self.before, &mut self.scratch);
        let mut after = self.before.clone();
        let stats = unthread(&mut after, &mut self.unthread);
        let dump = |before: &Function, after: &Function| {
            let (mut a, mut b) = (String::new(), String::new());
            print(before, &mut a);
            print(after, &mut b);
            format!("--- before\n{a}\n--- after\n{b}")
        };
        if let Err(violations) = verify(&after) {
            panic!("seed {seed}: the result does not verify: {}\n{}", violations[0], dump(&self.before, &after));
        }
        let mut sp = fd_ir::RegSet::EMPTY;
        sp.insert(test_isa::SP);
        let options = EquivOptions { runs, seed, step_limit: 3000, scribble_skip: sp, ..EquivOptions::default() };
        match self.checker.check(&self.before, &after, &options) {
            Ok(stats) => self.runs += u64::from(stats.runs),
            Err(mismatch) => panic!("seed {seed}: {mismatch}\n{}", dump(&self.before, &after)),
        }
        let mut again = after.clone();
        let second = unthread(&mut again, &mut self.unthread);
        if second.merged + second.redirected != 0 {
            panic!("seed {seed}: not a fixpoint ({second:?})\n{}", dump(&after, &again));
        }
        self.total.redirected += stats.redirected;
        self.total.merged += stats.merged;
        self.total.conflicts += stats.conflicts;
    }
}

#[test]
fn stress_programs() {
    let mut harness = Harness::new();
    for seed in 0..3000 {
        let config = GenConfig::stress(1 + (seed as usize % 10), 1 + (seed as usize % 6));
        harness.check(seed, &config, 10);
    }
    println!("stress: {} runs, {:?}", harness.runs, harness.total);
}

#[test]
fn lifted_programs() {
    let mut harness = Harness::new();
    for seed in 0..600 {
        let config = GenConfig::lifted(2 + (seed as usize % 24), 6);
        harness.check(seed, &config, 8);
    }
    println!("lifted: {} runs, {:?}", harness.runs, harness.total);
}

/// Real functions: every function of three corpus binaries, lifted, optimized and un-threaded,
/// verified and compared with the optimized function. Needs `FD_CORPUS`.
#[test]
fn corpus_functions() {
    use fd_core::{FuncGraph, FuncGraphBuilder, Va};
    use fd_image::{Abi, Image};
    use fd_x86::{ISA, LiftScratch, SYSV, WIN64, lift};
    let Some(corpus) = std::env::var_os("FD_CORPUS") else {
        println!("FD_CORPUS is not set: skipping the corpus test");
        return;
    };
    let corpus = std::path::PathBuf::from(corpus);
    let mut scratch = OptScratch::new();
    let mut unthread_scratch = UnthreadScratch::new();
    let mut lift_scratch = LiftScratch::new();
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let (mut lifted, mut optimized) = (Function::new(&ISA), Function::new(&ISA));
    let mut checker = EquivChecker::new();
    let mut total = UnthreadStats::default();
    let mut functions = 0;
    for file in ["bin/sqlite-gcc-O2", "bin/lua-gcc-O2", "small/m-pe-O2.exe"] {
        let path = corpus.join(file);
        let image = Image::open(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
        let mut skip = fd_ir::RegSet::EMPTY;
        skip.insert(abi.sp);
        let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
        let program = fd_discover::discover(&image, &fd_discover::Options::default())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for function in program.functions() {
            function.graph(&mut builder, &mut graph).expect("a valid graph");
            let start = function.entry().0;
            lift(&graph, &code, abi, &mut lifted, &mut lift_scratch);
            lifted.compact_into(&mut optimized);
            optimize(&mut optimized, &mut scratch);
            let mut after = optimized.clone();
            let stats = unthread(&mut after, &mut unthread_scratch);
            if let Err(violations) = verify(&after) {
                let mut text = String::new();
                print(&after, &mut text);
                panic!("{file} {start:#x}: the result does not verify: {}\n{text}", violations[0]);
            }
            if stats.merged + stats.redirected != 0 {
                let options =
                    EquivOptions { runs: 6, seed: start, step_limit: 4000, scribble_skip: skip, ..EquivOptions::default() };
                if let Err(mismatch) = checker.check(&optimized, &after, &options) {
                    panic!("{file} {start:#x}: {mismatch}");
                }
                let again = unthread(&mut after.clone(), &mut unthread_scratch);
                assert_eq!(again.merged + again.redirected, 0, "{file} {start:#x}: not a fixpoint: {again:?}");
            }
            total.redirected += stats.redirected;
            total.merged += stats.merged;
            functions += 1;
        }
    }
    println!("{functions} corpus functions: {total:?}");
}
