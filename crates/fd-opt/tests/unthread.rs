//! The CFG rewrites in front of structuring (`unthread`, `unthread_structured`) on random
//! programs and on real functions: the result verifies, behaves like its input (validity check
//! V3), `unthread` is a fixpoint, and `unthread_structured` leaves a tree that verifies and has
//! no more gotos than the input's.
//!
//! Random programs come from two sources: `fd_opt::gen` (general shapes, where the rewrites
//! rarely apply) and the generator below, which builds what jump threading and tail
//! duplication leave: chains of `if`s whose arms pass a flag to a test, some arms jumping
//! straight to the arm of the test their flag decides, some with the test copied into them.

use fd_ir::{Cfg, DomTree, Function, parse, print, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{OptScratch, UnthreadScratch, UnthreadStats, optimize, unthread, unthread_structured};
use fd_structure::{Metrics, Regions, StructureScratch, structure, verify_regions};

struct Harness {
    unthread: UnthreadScratch,
    checker: EquivChecker,
    cfg: Cfg,
    dom: DomTree,
    regions: Regions,
    structure: StructureScratch,
    plain: UnthreadStats,
    structured: UnthreadStats,
    runs: u64,
    /// The stack pointer of the functions checked (not scribbled through).
    sp: fd_ir::RegId,
}

fn dump(before: &Function, after: &Function) -> String {
    let (mut a, mut b) = (String::new(), String::new());
    print(before, &mut a);
    print(after, &mut b);
    format!("--- before\n{a}\n--- after\n{b}")
}

fn add(total: &mut UnthreadStats, stats: &UnthreadStats) {
    total.redirected += stats.redirected;
    total.merged += stats.merged;
    total.split += stats.split;
    total.conflicts += stats.conflicts;
    total.dropped += stats.dropped;
    total.refused += stats.refused;
}

impl Harness {
    fn new() -> Harness {
        Harness {
            unthread: UnthreadScratch::new(),
            checker: EquivChecker::new(),
            cfg: Cfg::new(),
            dom: DomTree::new(),
            regions: Regions::new(),
            structure: StructureScratch::new(),
            plain: UnthreadStats::default(),
            structured: UnthreadStats::default(),
            runs: 0,
            sp: test_isa::SP,
        }
    }

    fn equivalent(&mut self, what: &str, before: &Function, after: &Function, seed: u64, runs: u32) {
        if let Err(violations) = verify(after) {
            panic!("{what}: the result does not verify: {}\n{}", violations[0], dump(before, after));
        }
        // Random states rarely reach deep paths of real functions: every block the entry
        // reached, it must still reach (an endless cycle of redirects lost one, unseen by V3).
        let mut reached = Cfg::new();
        reached.compute(before);
        self.cfg.compute(after);
        if let Some(block) = before.blocks().find(|&b| reached.is_reachable(b) && !self.cfg.is_reachable(b)) {
            panic!("{what}: {block} is no longer reached\n{}", dump(before, after));
        }
        let mut sp = fd_ir::RegSet::EMPTY;
        sp.insert(self.sp);
        let options =
            EquivOptions { runs, seed, step_limit: 3000, scribble_skip: sp, ..EquivOptions::default() };
        match self.checker.check(before, after, &options) {
            Ok(stats) => self.runs += u64::from(stats.runs),
            Err(mismatch) => panic!("{what}: {mismatch}\n{}", dump(before, after)),
        }
    }

    /// C gotos and labels of the tree of `func`.
    /// C gotos, labels, and instructions printed (`unthread_structured`'s goal).
    fn gotos(&mut self, func: &Function) -> (u32, u32, usize) {
        self.cfg.compute(func);
        self.dom.compute(func, &self.cfg);
        structure(func, &self.cfg, &self.dom, &mut self.regions, &mut self.structure);
        let metrics = Metrics::of(func, &self.regions);
        (metrics.c_gotos(), metrics.labels, printed(func) + metrics.copied_insts as usize)
    }

    /// Both entry points on `before` (an SSA function).
    fn check(&mut self, what: &str, before: &Function, seed: u64, runs: u32) {
        let mut after = before.clone();
        let stats = unthread(&mut after, &mut self.unthread);
        if stats.changed() {
            self.equivalent(what, before, &after, seed, runs);
            let mut again = after.clone();
            let second = unthread(&mut again, &mut self.unthread);
            assert!(!second.changed(), "{what}: not a fixpoint ({second:?})\n{}", dump(&after, &again));
        }
        add(&mut self.plain, &stats);

        let old = self.gotos(before);
        let mut after = before.clone();
        let stats = unthread_structured(
            &mut after,
            &mut self.unthread,
            &mut self.cfg,
            &mut self.dom,
            &mut self.regions,
            &mut self.structure,
        );
        if let Err(error) = verify_regions(&after, &self.cfg, &self.regions) {
            panic!("{what}: the tree left does not verify: {error}\n{}", dump(before, &after));
        }
        let left = Metrics::of(&after, &self.regions).c_gotos();
        if stats.changed() {
            self.equivalent(what, before, &after, seed, runs);
        }
        let new = self.gotos(&after);
        assert_eq!(left, new.0, "{what}: the tree left is not the function's");
        assert!(
            new < old || (new == old && !stats.changed()),
            "{what}: {old:?} (gotos, labels, printed) before, {new:?} after"
        );
        add(&mut self.structured, &stats);
    }

    fn report(&self, name: &str) {
        println!("{name}: {} runs; unthread {:?}; structured {:?}", self.runs, self.plain, self.structured);
    }
}

#[test]
fn general_random_programs() {
    let mut harness = Harness::new();
    let mut generator = Generator::new(&test_isa::ISA, &test_isa::ABI);
    let mut scratch = OptScratch::new();
    let mut func = Function::new(&test_isa::ISA);
    for seed in 0..1500u64 {
        let config = if seed % 3 == 0 {
            GenConfig::lifted(2 + (seed as usize % 24), 6)
        } else {
            GenConfig::stress(1 + (seed as usize % 10), 1 + (seed as usize % 6))
        };
        generator.generate(&mut func, seed, &config);
        optimize(&mut func, &mut scratch);
        harness.check(&format!("seed {seed}"), &func, seed, 8);
    }
    harness.report("general");
}

/// A small deterministic generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// How a segment's first arm reaches the test of its flag.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Arm {
    /// Passes the flag to the test.
    Plain,
    /// Jumps to the arm of the test its constant flag decides (jump threading).
    Threaded,
    /// The last of the other arms has the test copied into it (tail duplication).
    Duplicated,
}

/// A chain of segments `if (s < b) { *p = s; f = s < p ? K : *s } else if (s == a) f = *p;
/// else f = s; if (f <cc> C) T(s) else F(s);` with the variations of [`Arm`] for the arm that
/// sets `f = K`, ending in a return.
fn threaded_program(seed: u64) -> String {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let segments = 1 + rng.below(5) as usize;
    let mut text = String::from(
        "func @0x0 isa=test form=ssa {\nb0:\n  v0:64 = entryreg r0\n  v1:64 = entryreg r1\n  v2:64 = entryreg r2\n  jump b1(v0)\n",
    );
    let mut value = 10;
    let mut fresh = || {
        value += 1;
        format!("v{value}")
    };
    for i in 0..segments {
        let head = 1 + i * 10;
        let (h, a, b, b1, b2, j, t, f, a1, a2, next) = (
            head,
            head + 1,
            head + 2,
            head + 3,
            head + 4,
            head + 5,
            head + 6,
            head + 7,
            head + 8,
            head + 9,
            head + 10,
        );
        let arm = match rng.below(3) {
            0 => Arm::Plain,
            1 => Arm::Threaded,
            _ => Arm::Duplicated,
        };
        let flag = [0u64, 1, 5, 7][rng.below(4) as usize];
        let (cc, c) = [("ne", 0u64), ("eq", 5), ("ult", 3), ("ugt", 4)][rng.below(4) as usize];
        // The test's outcome for the first arm's flag, under the comparison.
        let taken = match cc {
            "ne" => flag != c,
            "eq" => flag == c,
            "ult" => flag < c,
            _ => flag > c,
        };
        let s = fresh();
        let (cond, k) = (fresh(), fresh());
        text += &format!("b{h}({s}:64):\n  {cond}:1 = ult {s}, v1\n  branch {cond}, b{a}, b{b}\n");
        // The first arm splits once more, so that the test keeps a way in from this side.
        let (cond3, y3) = (fresh(), fresh());
        text +=
            &format!("b{a}:\n  store v2, {s}\n  {cond3}:1 = ult {s}, v2\n  branch {cond3}, b{a1}, b{a2}\n");
        text += &format!("b{a1}:\n  {k}:64 = const {flag}\n");
        if arm == Arm::Threaded {
            let to = if taken { t } else { f };
            text += &format!("  jump b{to}({s})\n");
        } else {
            text += &format!("  jump b{j}({k}, {s})\n");
        }
        text += &format!("b{a2}:\n  {y3}:64 = load {s}\n  jump b{j}({y3}, {s})\n");
        let (cond2, x) = (fresh(), fresh());
        text += &format!("b{b}:\n  {cond2}:1 = eq {s}, v0\n  branch {cond2}, b{b1}, b{b2}\n");
        text += &format!("b{b1}:\n  {x}:64 = load v2\n  jump b{j}({x}, {s})\n");
        if arm == Arm::Duplicated {
            let (kc, d2) = (fresh(), fresh());
            text += &format!(
                "b{b2}:\n  {kc}:64 = const {c}\n  {d2}:1 = {cc} {s}, {kc}\n  branch {d2}, b{t}({s}), b{f}({s})\n"
            );
        } else {
            text += &format!("b{b2}:\n  jump b{j}({s}, {s})\n");
        }
        let (fl, tv, kc, d, u, y, one, w, z) =
            (fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh());
        text += &format!(
            "b{j}({fl}:64, {tv}:64):\n  {kc}:64 = const {c}\n  {d}:1 = {cc} {fl}, {kc}\n  branch {d}, b{t}({tv}), b{f}({tv})\n"
        );
        text += &format!(
            "b{t}({u}:64):\n  store v2, {u}\n  {one}:64 = const 1\n  {y}:64 = add {u}, {one}\n  jump b{next}({y})\n"
        );
        text += &format!("b{f}({w}:64):\n  {z}:64 = xor {w}, v1\n  jump b{next}({z})\n");
    }
    let last = 1 + segments * 10;
    let r = fresh();
    text += &format!("b{last}({r}:64):\n  return [r0={r}]\n}}\n");
    text
}

#[test]
fn threaded_programs() {
    let mut harness = Harness::new();
    for seed in 0..2000u64 {
        let text = threaded_program(seed);
        let func =
            parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("seed {seed}: {error}\n{text}"));
        if let Err(violations) = verify(&func) {
            panic!("seed {seed}: the generated program does not verify: {}\n{text}", violations[0]);
        }
        harness.check(&format!("seed {seed}"), &func, seed, 16);
    }
    harness.report("threaded");
    assert!(harness.plain.redirected > 500, "redirects must happen: {:?}", harness.plain);
    assert!(harness.plain.merged > 500, "merges must happen: {:?}", harness.plain);
}

/// A chain of segments where two tests of one value, each a bit test, both have an edge into
/// the same block `T` (SQLite's `sqlite3SubqueryColumnTypes`: `m & 1` and `m & 2` both lead to
/// the BLOB affinity): `if (s < b) { if (m & A) T else FA } else { if (m & B) T else FB }`, the
/// tests in either polarity, the second sometimes also reached from the first's other arm.
/// Each edge into `T` can be sent to the other test with a constant for `m`; sent to each
/// other, they would loop.
fn bit_tests_program(seed: u64) -> String {
    let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
    let segments = 1 + rng.below(4) as usize;
    let mut text = String::from(
        "func @0x0 isa=test form=ssa {\nb0:\n  v0:64 = entryreg r0\n  v1:64 = entryreg r1\n  v2:64 = entryreg r2\n  v3:64 = const 0\n  jump b1(v0)\n",
    );
    let mut value = 10;
    let mut fresh = || {
        value += 1;
        format!("v{value}")
    };
    for i in 0..segments {
        let (h, a, b, t, fa, fb, next) =
            (1 + i * 8, 2 + i * 8, 3 + i * 8, 4 + i * 8, 5 + i * 8, 6 + i * 8, 9 + i * 8);
        let (m, cond) = (fresh(), fresh());
        text += &format!("b{h}({m}:64):\n  {cond}:1 = ult {m}, v1\n  branch {cond}, b{a}({m}), b{b}({m})\n");
        let sequential = rng.below(2) == 0;
        for (block, other, then_other) in [(a, fa, sequential), (b, fb, false)] {
            let (p, bit, masked, test) = (fresh(), fresh(), fresh(), fresh());
            let mask = 1u64 << rng.below(3);
            let set_is_true = rng.below(2) == 0;
            let cc = if set_is_true { "ne" } else { "eq" };
            let miss = if then_other { format!("b{b}({p})") } else { format!("b{other}") };
            let (yes, no) = if set_is_true { (format!("b{t}"), miss) } else { (miss, format!("b{t}")) };
            text += &format!(
                "b{block}({p}:64):\n  {bit}:64 = const {mask}\n  {masked}:64 = and {p}, {bit}\n  {test}:1 = {cc} {masked}, v3\n  branch {test}, {yes}, {no}\n"
            );
        }
        let (one, x) = (fresh(), fresh());
        text += &format!(
            "b{t}:\n  store v2, {m}\n  {one}:64 = const 1\n  {x}:64 = add {m}, {one}\n  jump b{next}({x})\n"
        );
        text += &format!("b{fa}:\n  store {m}, v2\n  jump b{next}(v1)\n");
        let y = fresh();
        text += &format!("b{fb}:\n  {y}:64 = xor {m}, v1\n  jump b{next}({y})\n");
    }
    let last = 1 + segments * 8;
    let r = fresh();
    text += &format!("b{last}({r}:64):\n  return [r0={r}]\n}}\n");
    text
}

#[test]
fn bit_tests_programs() {
    let mut harness = Harness::new();
    for seed in 0..1000u64 {
        let text = bit_tests_program(seed);
        let func =
            parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("seed {seed}: {error}\n{text}"));
        if let Err(violations) = verify(&func) {
            panic!("seed {seed}: the generated program does not verify: {}\n{text}", violations[0]);
        }
        harness.check(&format!("seed {seed}"), &func, seed, 16);
    }
    harness.report("bit tests");
    assert!(harness.plain.redirected > 300, "redirects must happen: {:?}", harness.plain);
    assert!(harness.plain.dropped > 300, "redirects to each other must be planned: {:?}", harness.plain);
}

/// Real functions: every function of three corpus binaries, lifted and optimized, through both
/// entry points. Needs `FD_CORPUS`.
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
    let mut lift_scratch = LiftScratch::new();
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let (mut lifted, mut optimized) = (Function::new(&ISA), Function::new(&ISA));
    let mut harness = Harness::new();
    let mut functions = 0;
    for file in ["bin/sqlite-gcc-O2", "bin/lua-gcc-O2", "small/m-pe-O2.exe"] {
        let path = corpus.join(file);
        let image = Image::open(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
        harness.sp = abi.sp;
        let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
        let program = fd_discover::discover(&image, &fd_discover::Options::default())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for function in program.functions() {
            function.graph(&mut builder, &mut graph).expect("a valid graph");
            let start = function.entry().0;
            lift(&graph, &code, abi, &mut lifted, &mut lift_scratch);
            lifted.compact_into(&mut optimized);
            optimize(&mut optimized, &mut scratch);
            harness.check(&format!("{file} {start:#x}"), &optimized, start, 6);
            functions += 1;
        }
    }
    harness.report(&format!("{functions} corpus functions"));
}

/// The deep run: `FD_UNTHREAD_SWEEP=N cargo test --release -p fd-opt --test unthread deep --
/// --ignored` (several minutes on all cores; default 100,000 programs of each kind).
#[test]
#[ignore = "long: run in release mode"]
fn deep_sweep() {
    let programs: u64 =
        std::env::var("FD_UNTHREAD_SWEEP").ok().and_then(|n| n.parse().ok()).unwrap_or(100_000);
    let mut harness = Harness::new();
    for seed in 0..programs {
        let seed = 1_000_000 + seed;
        let text = threaded_program(seed);
        let func =
            parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("seed {seed}: {error}\n{text}"));
        harness.check(&format!("threaded seed {seed}"), &func, seed, 24);
        let text = bit_tests_program(seed);
        let func =
            parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("seed {seed}: {error}\n{text}"));
        harness.check(&format!("bit tests seed {seed}"), &func, seed, 24);
    }
    let mut generator = Generator::new(&test_isa::ISA, &test_isa::ABI);
    let mut scratch = OptScratch::new();
    let mut func = Function::new(&test_isa::ISA);
    for seed in 0..programs {
        let seed = 1_000_000 + seed;
        let config = if seed % 4 == 0 {
            GenConfig::lifted(1 + (seed as usize % 40), 1 + (seed as usize / 7 % 9))
        } else {
            GenConfig::stress(1 + (seed as usize % 14), 1 + (seed as usize / 5 % 8))
        };
        generator.generate(&mut func, seed, &config);
        optimize(&mut func, &mut scratch);
        harness.check(&format!("general seed {seed}"), &func, seed, 12);
    }
    harness.report("deep sweep");
}

/// The instructions of `func` that print something: not parameters, not jumps.
fn printed(func: &Function) -> usize {
    func.blocks()
        .flat_map(|block| func.block_insts(block))
        .filter(|&inst| !matches!(func.op(inst), fd_ir::Op::Param | fd_ir::Op::Jump))
        .count()
}
