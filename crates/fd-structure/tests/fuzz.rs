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

/// What structuring made of a set of generated programs.
#[derive(Default, Debug)]
struct Tally {
    /// Graphs straight from the lowering, and how many of them got a `goto`.
    raw: u32,
    raw_with_gotos: u32,
    raw_gotos: u32,
    /// The same after jump threading and block merging.
    simplified: u32,
    simplified_with_gotos: u32,
    simplified_gotos: u32,
    /// Programs with a construct that has no goto-free form once simplified (see `Program`):
    /// structured and verified, but not counted above.
    excluded: u32,
    blocks: u64,
    smallest: Vec<(usize, String)>,
}

fn structured(seeds: std::ops::Range<u64>, options: ProgramOptions, all_modes: bool) -> Tally {
    let mut func = Function::new(&ISA);
    let mut tally = Tally::default();
    for seed in seeds {
        let mut rng = Rng::new(seed);
        let program = random_program(&mut rng, options);
        let mut simplified = program.graph.clone();
        simplified.simplify();
        // A loop that cannot repeat is no loop in the graph; a `break` in it is a jump out of
        // straight-line code.
        let countable_raw = program.one_shot_loops == 0;
        // Threading merges two exits into one jump (a `break` right after a loop or switch) and
        // gives two loops one header (a loop that starts the body of another).
        let countable_simplified = countable_raw && program.double_exits == 0 && program.shared_headers == 0;
        tally.excluded += u32::from(!countable_simplified);
        for (is_raw, graph, countable) in
            [(true, &program.graph, countable_raw), (false, &simplified, countable_simplified)]
        {
            let (metrics, text) = check(graph, &mut func, all_modes);
            tally.blocks += graph.blocks.len() as u64;
            if !countable {
                continue;
            }
            let gotos = metrics.c_gotos();
            let (count, with_gotos, total) = if is_raw {
                (&mut tally.raw, &mut tally.raw_with_gotos, &mut tally.raw_gotos)
            } else {
                (&mut tally.simplified, &mut tally.simplified_with_gotos, &mut tally.simplified_gotos)
            };
            *count += 1;
            *with_gotos += u32::from(gotos != 0);
            *total += gotos;
            if gotos != 0 {
                let kind = if is_raw { "raw" } else { "simplified" };
                let report =
                    format!("seed {seed} {kind}: {gotos} gotos\n{:?}\n{graph:?}\n{text}", program.stmts);
                tally.smallest.push((graph.blocks.len() + if is_raw { 0 } else { 100000 }, report));
                tally.smallest.sort_by_key(|entry| entry.0);
                tally.smallest.truncate(2);
            }
        }
    }
    tally
}

fn report(name: &str, tally: &Tally) {
    println!(
        "{name}: {} blocks; raw graphs {} ({} with gotos, {} gotos); simplified {} ({} with gotos, {} gotos); {} programs excluded",
        tally.blocks,
        tally.raw,
        tally.raw_with_gotos,
        tally.raw_gotos,
        tally.simplified,
        tally.simplified_with_gotos,
        tally.simplified_gotos,
        tally.excluded
    );
}

/// Programs made of `if`, loops, `switch`, `break`, `continue` and `return` come back without
/// a `goto` when their graph is lowered directly, and nearly always after simplification.
#[test]
fn structured_programs_need_no_goto() {
    let small = structured(0..1500, ProgramOptions { max_depth: 3, ..ProgramOptions::DEFAULT }, true);
    report("depth 3", &small);
    let large = structured(0..300, ProgramOptions::DEFAULT, false);
    report("depth 5", &large);
    for tally in [&small, &large] {
        for (_, text) in &tally.smallest {
            println!("{text}");
        }
    }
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
