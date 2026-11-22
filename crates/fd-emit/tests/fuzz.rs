//! Random validity tests: thousands of generated SSA functions are structured, lowered, run
//! against the IR interpreter, and printed.

mod support;

use fd_emit::{AstChecker, EmitOptions, EmitScratch, Facts, NoNames};
use fd_ir::test_isa::ABI;
use fd_ir::{Cfg, DomTree, Function};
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
}

impl Harness {
    fn new() -> Harness {
        Harness {
            cfg: Cfg::new(),
            dom: DomTree::new(),
            regions: Regions::new(),
            structure: StructureScratch::new(),
            scratch: EmitScratch::new(),
            checker: AstChecker::new(),
            text: String::new(),
            functions: 0,
            statements: 0,
            with_copies: 0,
            rotated: 0,
        }
    }

    /// Structures, lowers, checks and prints `func` under several structuring and emission
    /// options.
    fn check(&mut self, func: &Function, seeds: &[u64], what: &str) {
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
            // The default structuring gets every presentation, the others the default one.
            let count = if mode == 0 { presentations.len() } else { 1 };
            for options in &presentations[..count] {
                let facts = Facts::default();
                let input = fd_emit::EmitInput {
                    func,
                    cfg: &self.cfg,
                    dom: &self.dom,
                    regions: &self.regions,
                    abi: &ABI,
                    facts: &facts,
                    names: &NoNames,
                    options: *options,
                };
                let checked = self.checker.check(&input, &mut self.scratch, seeds);
                self.text.clear();
                let stats = fd_emit::emit(&input, &mut self.text, &mut self.scratch);
                if let Err(error) = checked {
                    panic!(
                        "{what} (structuring {mode}, {options:?}): {error}\n{}\n{}\n{}",
                        ir_text(func),
                        fd_structure::dump(func, &self.regions),
                        self.text
                    );
                }
                if let Err(error) = balanced(&self.text) {
                    panic!("{what}: {error}\n{}", self.text);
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

fn program_graph(rng: &mut Rng, depth: usize) -> Graph {
    let options = ProgramOptions { max_depth: depth, impure_operands: 0, switches: true };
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
        harness.check(&func, SEEDS, &format!("program {index} of base {base}"));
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
        harness.check(&func, SEEDS, &format!("graph {index} of base {base}"));
    }
    harness
}

#[test]
fn structured_programs_behave_like_their_ir() {
    let harness = run_programs(150, 3, &GenOptions::FULL, 1);
    println!(
        "{} emissions, {} statements, {} trees with copies, {} rotated loops",
        harness.functions, harness.statements, harness.with_copies, harness.rotated
    );
    assert!(harness.with_copies > 50, "{}", harness.with_copies);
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

/// The deep run: `tools/heavy cargo test --release -p fd-emit --test fuzz -- --ignored`.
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
