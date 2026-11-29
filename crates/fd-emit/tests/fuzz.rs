//! Random validity tests: thousands of generated SSA functions are structured, lowered, run
//! against the IR interpreter, and printed.

mod support;

use fd_emit::{AstChecker, CallFact, EmitOptions, EmitScratch, Facts, NoNames, ResultFact, TypeHint};
use fd_ir::test_isa::{ABI, R0, SP};
use fd_ir::{Cfg, DomTree, Function, Inst, Op, RegId};
use fd_structure::{Options, Regions, StructureScratch, structure_with, verify_regions};
use support::generate::{GenOptions, Graph, Rng, build_function};
use support::structure_generate::{ProgramOptions, random_graph, random_program};
use support::{balanced, ir_text};

struct Harness {
    cfg: Cfg,
    dom: DomTree,
    regions: Regions,
    structure: StructureScratch,
    scratch: EmitScratch,
    checker: AstChecker,
    text: String,
    functions: u64,
    statements: u64,
    /// Region trees with copied blocks among those checked.
    with_copies: u64,
    /// Guarded `do-while` loops printed as `while`.
    rotated: u64,
    likely: fd_emit::LikelyScratch,
    /// Texts whose random likely facts hide a computation (taken back).
    withdrawn: u64,
}

impl Harness {
    fn new() -> Harness {
        Harness {
            cfg: Cfg::new(),
            dom: DomTree::new(),
            regions: Regions::new(),
            structure: StructureScratch::new(),
            scratch: EmitScratch::new(),
            checker: {
                // Random facts hide computation on purpose: no likely-facts check.
                let mut checker = AstChecker::new();
                checker.check_likely = false;
                // Arbitrary graphs have unreachable blocks whose parameters nothing passes.
                checker.unreachable_reads = false;
                checker
            },
            text: String::new(),
            functions: 0,
            statements: 0,
            with_copies: 0,
            rotated: 0,
            likely: fd_emit::LikelyScratch::default(),
            withdrawn: 0,
        }
    }

    /// Structures, lowers, checks and prints `func` under several structuring and emission
    /// options, each structuring also with the random analysis facts `facts`.
    fn check(&mut self, func: &Function, seeds: &[u64], what: &str, facts: &RandomFacts) {
        if let Err(violations) = fd_ir::verify(func) {
            panic!("{what}: generator produced invalid IR: {violations:?}\n{}", ir_text(func));
        }
        self.cfg.compute(func);
        self.dom.compute(func, &self.cfg);
        let structurings = [
            Options::DEFAULT,
            Options { max_blocks: 0, ..Options::DEFAULT },
            Options { short_circuit: false, ..Options::DEFAULT },
            Options { max_depth: 1, ..Options::DEFAULT },
        ];
        for (mode, structuring) in structurings.iter().enumerate() {
            structure_with(func, &self.cfg, &self.dom, structuring, &mut self.regions, &mut self.structure);
            if let Err(error) = verify_regions(func, &self.cfg, &self.regions) {
                panic!("{what}: {error}\n{}", ir_text(func));
            }
            self.with_copies += u64::from(fd_structure::Metrics::of(func, &self.regions).copies != 0);
            let presentations = [
                EmitOptions::default(),
                EmitOptions { raw: true, addr_comments: true, ..EmitOptions::default() },
                EmitOptions { no_coalesce: true, ..EmitOptions::default() },
            ];
            // The default structuring gets every presentation, the others the default one;
            // each also the default presentation with facts.
            let count = if mode == 0 { presentations.len() } else { 1 };
            let none = Facts::default();
            let calls = facts.call_facts();
            let with_facts =
                Facts { calls: &calls, result: facts.result.map(narrow_result), ..Facts::default() };
            let runs = presentations[..count].iter().map(|options| (options, &none));
            for (options, facts) in runs.chain([(&presentations[0], &with_facts)]) {
                let input = fd_emit::EmitInput {
                    func,
                    cfg: &self.cfg,
                    dom: &self.dom,
                    regions: &self.regions,
                    abi: &ABI,
                    facts,
                    names: &NoNames,
                    options: *options,
                };
                let checked = self.checker.check(&input, &mut self.scratch, seeds);
                self.text.clear();
                let stats = fd_emit::emit(&input, &mut self.text, &mut self.scratch);
                if let Err(error) = checked {
                    let facts = if facts.calls.is_empty() && facts.result.is_none() { "" } else { ", facts" };
                    panic!(
                        "{what} (structuring {mode}, {options:?}{facts}): {error}\n{}\n{}\n{}",
                        ir_text(func),
                        fd_structure::dump(func, &self.regions),
                        self.text
                    );
                }
                if let Err(error) = balanced(&self.text) {
                    panic!("{what}: {error}\n{}", self.text);
                }
                // The run's likely-facts check, on the lowering just printed, finds what the
                // reference check finds; with the decisions it names taken back, the reference
                // finds nothing (the pipeline prints that text).
                if !options.raw {
                    let reference = fd_emit::check_likely(&input, &mut self.likely);
                    let lowered = fd_emit::check_likely_lowered(&input, &self.scratch, &mut self.likely);
                    if let Err(error) = &reference {
                        assert!(
                            lowered.is_err(),
                            "{what}: the lowered check misses: {error}\n{}\n{}",
                            ir_text(func),
                            self.text
                        );
                    }
                    if lowered.is_err() {
                        self.withdrawn += 1;
                        let (calls, result) = fd_emit::withdrawn(&self.likely);
                        let select = (calls.to_vec(), result);
                        let mut check = fd_emit::LikelyScratch::default();
                        let after = fd_emit::with_withdrawn_facts(
                            &input,
                            &mut self.likely,
                            (&select.0, select.1),
                            |input| fd_emit::check_likely(input, &mut check),
                        );
                        if let Err(error) = after {
                            panic!(
                                "{what}: hidden after the withdrawal: {error}\n{}\n{}",
                                ir_text(func),
                                self.text
                            );
                        }
                    }
                }
                // Every label once (copies print none).
                let mut labels: Vec<&str> = self
                    .text
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("L_") && line.contains(':'))
                    .collect();
                let count = labels.len();
                labels.sort_unstable();
                labels.dedup();
                assert_eq!(labels.len(), count, "{what}: a label printed twice\n{}", self.text);
                self.rotated += u64::from(stats.rotated);
                self.functions += 1;
                self.statements += u64::from(stats.statements);
            }
        }
    }
}

const SEEDS: &[u64] = &[1, 2, 3, 4, 5, 6, 7, 8];

/// What an analysis may say about a function, drawn at random: per call, its arguments (the
/// snapshot's registers but the stack pointer, a few of them left out: hidden entries), the
/// argument registers the callee reads only in their low 8, 16 or 32 bits (narrowed arguments),
/// the primary result; and sometimes a result narrower than its register. The AST check gives
/// the IR the same narrowing and hiding (EMIT.md section 6), so every claim is checkable.
struct RandomFacts {
    calls: Vec<RandomCall>,
    result: Option<u16>,
}

struct RandomCall {
    call: Inst,
    args: Vec<Inst>,
    narrow: Vec<(RegId, u16)>,
    likely: bool,
}

impl RandomFacts {
    fn new(func: &Function, rng: &mut Rng) -> RandomFacts {
        let mut calls = Vec::new();
        for block in func.blocks() {
            for inst in func.block_insts(block) {
                if !matches!(func.op(inst), Op::Call | Op::TailCall) {
                    continue;
                }
                let regs = func.site_reads(func.inst(inst).site());
                let (mut args, mut narrow) = (Vec::new(), Vec::new());
                for (&reg, &value) in regs.iter().zip(&func.args(inst)[1..]) {
                    if reg == SP || rng.chance(20) {
                        continue;
                    }
                    args.push(value);
                    if rng.chance(40) {
                        narrow.push((reg, [8, 16, 32][rng.below(3)]));
                    }
                }
                calls.push(RandomCall { call: inst, args, narrow, likely: rng.chance(20) });
            }
        }
        calls.sort_by_key(|call| call.call);
        let result = rng.chance(30).then(|| [8, 16, 32][rng.below(3)]);
        RandomFacts { calls, result }
    }

    fn call_facts(&self) -> Vec<CallFact<'_>> {
        self.calls
            .iter()
            .map(|c| CallFact {
                call: c.call,
                args: &c.args,
                results: &[R0],
                likely: c.likely,
                open: false,
                unset: &[],
                removable_stores: &[],
                // A likely list's narrowings are likely too (`CallFact::narrow_likely`).
                narrow: if c.likely { &[] } else { &c.narrow },
                narrow_likely: if c.likely { &c.narrow } else { &[] },
                vcall: None,
                this_cast: None,
            })
            .collect()
    }
}

fn narrow_result(bits: u16) -> ResultFact<'static> {
    ResultFact { regs: &[R0], ty: Some(TypeHint::Bits(bits)), bits: 0, likely: false }
}

fn program_graph(rng: &mut Rng, depth: usize) -> Graph {
    let options = ProgramOptions { max_depth: depth, ..ProgramOptions::DEFAULT };
    let mut graph = random_program(rng, options).graph;
    if rng.chance(50) {
        graph.simplify();
    }
    graph
}

fn run_programs(count: u64, depth: usize, opts: &GenOptions, base: u64) -> Harness {
    let mut harness = Harness::new();
    let mut rng = Rng::new(base);
    for index in 0..count {
        let graph = program_graph(&mut rng, depth);
        let func = build_function(&graph, base + index, opts);
        let facts = RandomFacts::new(&func, &mut Rng::new((base + index) ^ 0xfac7));
        harness.check(&func, SEEDS, &format!("program {index} of base {base}"), &facts);
    }
    harness
}

fn run_graphs(count: u64, max_blocks: usize, opts: &GenOptions, base: u64) -> Harness {
    let mut harness = Harness::new();
    let mut rng = Rng::new(base);
    for index in 0..count {
        let blocks = 1 + rng.below(max_blocks);
        let graph = random_graph(&mut rng, blocks, index % 4 != 0, false);
        let func = build_function(&graph, base + index, opts);
        let facts = RandomFacts::new(&func, &mut Rng::new((base + index) ^ 0xfac7));
        harness.check(&func, SEEDS, &format!("graph {index} of base {base}"), &facts);
    }
    harness
}

#[test]
fn structured_programs_behave_like_their_ir() {
    let harness = run_programs(150, 3, &GenOptions::FULL, 1);
    println!(
        "{} emissions, {} statements, {} trees with copies, {} rotated loops, {} with likely facts taken back",
        harness.functions, harness.statements, harness.with_copies, harness.rotated, harness.withdrawn
    );
    assert!(harness.with_copies > 50, "{}", harness.with_copies);
    assert!(harness.withdrawn > 0, "the random likely facts hide no computation");
}

#[test]
fn deep_programs_behave_like_their_ir() {
    run_programs(30, 5, &GenOptions::FULL, 7_000);
}

#[test]
fn pure_programs_behave_like_their_ir() {
    run_programs(100, 3, &GenOptions::PURE, 20_000);
}

#[test]
fn arbitrary_graphs_behave_like_their_ir() {
    let harness = run_graphs(200, 24, &GenOptions::FULL, 40_000);
    println!("{} emissions, {} statements", harness.functions, harness.statements);
}

/// The deep run: `cargo test --release -p fd-emit --test fuzz -- --ignored`.
#[test]
#[ignore]
fn deep_run() {
    let rounds: u64 = std::env::var("FD_EMIT_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let mut functions = 0;
    let mut statements = 0;
    for (index, opts) in [GenOptions::FULL, GenOptions::PURE].iter().enumerate() {
        let base = 1_000_000 * (index as u64 + 1);
        for harness in [
            run_programs(rounds, 3, opts, base),
            run_programs(rounds / 10, 5, opts, base + 300_000),
            run_graphs(rounds, 40, opts, base + 600_000),
        ] {
            functions += harness.functions;
            statements += harness.statements;
        }
    }
    println!("deep run: {functions} emissions, {statements} statements, no difference");
}
