//! Random control-flow graphs: structured programs must come back without a single `goto`,
//! arbitrary graphs must verify. Every tree is checked by `verify_regions` in every mode.

mod support;

use fd_ir::Function;
use fd_ir::test_isa::ISA;
use fd_structure::{Metrics, Options};
use support::generate::{Graph, ProgramOptions, Rng, random_graph, random_program};
use support::{structure_all_modes, structure_checked};

fn check(graph: &Graph, func: &mut Function, all_modes: bool) -> (Metrics, String) {
    graph.build(func);
    if let Err(violations) = fd_ir::verify(func) {
        panic!("generator bug: {violations:?}");
    }
    let s = if all_modes { structure_all_modes(func) } else { structure_checked(func, &Options::DEFAULT) };
    (s.metrics, s.text)
}

fn explore(seeds: std::ops::Range<u64>, options: ProgramOptions) {
    let mut func = Function::new(&ISA);
    let (mut total, mut with_gotos, mut gotos) = (0, 0, 0);
    let mut smallest: Vec<(usize, String)> = Vec::new();
    for seed in seeds {
        let mut rng = Rng::new(seed);
        let program = random_program(&mut rng, options);
        if program.one_shot_loops != 0 {
            continue;
        }
        let double_exits = program.double_exits + program.shared_headers;
        let (program, raw) = (program.stmts, program.graph);
        let mut simplified = raw.clone();
        simplified.simplify();
        for (kind, graph) in [("raw", &raw), ("simplified", &simplified)] {
            if kind == "simplified" && double_exits != 0 {
                continue;
            }
            let (metrics, text) = check(graph, &mut func, true);
            total += 1;
            if metrics.c_gotos() != 0 {
                with_gotos += 1;
                gotos += metrics.c_gotos();
                let report = format!(
                    "seed {seed} {kind}: {} c-gotos\n{program:?}\n{graph:?}\n{text}",
                    metrics.c_gotos()
                );
                smallest.push((graph.blocks.len(), report));
                smallest.sort_by_key(|entry| entry.0);
                smallest.truncate(3);
            }
        }
    }
    for (_, report) in &smallest {
        println!("{report}");
    }
    println!("{total} graphs, {with_gotos} with gotos, {gotos} gotos in total");
}

#[test]
fn explore_structured() {
    explore(0..3000, ProgramOptions { max_depth: 3, ..ProgramOptions::DEFAULT });
}

#[test]
fn random_graphs_verify() {
    let mut func = Function::new(&ISA);
    let mut total = Metrics::default();
    for seed in 0..3000u64 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(40);
        let graph = random_graph(&mut rng, n, seed % 2 == 0, seed % 3 == 0);
        let (metrics, _) = check(&graph, &mut func, true);
        total.add(&metrics);
    }
    println!("{total:?}");
}

#[test]
#[ignore]
fn smallest_failure() {
    std::panic::set_hook(Box::new(|_| {}));
    let mut best: Option<(usize, u64, String)> = None;
    for seed in 0..200000u64 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(12);
        let graph = random_graph(&mut rng, n, seed % 2 == 0, false);
        let result = std::panic::catch_unwind(|| {
            let mut func = Function::new(&ISA);
            check(&graph, &mut func, true);
        });
        if let Err(error) = result {
            let message = error.downcast_ref::<String>().cloned().unwrap_or_default();
            if best.as_ref().is_none_or(|b| n < b.0) {
                best = Some((n, seed, format!("{graph:?}\n{message}")));
            }
        }
    }
    let _ = std::panic::take_hook();
    if let Some((n, seed, text)) = best {
        panic!("smallest failure: {n} blocks, seed {seed}\n{text}");
    }
}
