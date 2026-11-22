//! Random control-flow graphs: structured programs must come back without `goto`, arbitrary
//! graphs must verify. Every tree is checked by `verify_regions`, the smaller ones in every
//! mode (flat fallback, no short-circuit, shallow nesting).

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
                tally.smallest.push((graph.blocks.len(), report));
                tally.smallest.sort_by_key(|entry| entry.0);
                tally.smallest.truncate(4);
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
/// a `goto` in about 99% of the graphs, whether the graph is lowered directly or simplified
/// first (measured over 30,000 programs in the deep run). The bound here is 2%.
#[test]
fn structured_programs_need_no_goto() {
    let small = structured(0..1500, ProgramOptions { max_depth: 3, ..ProgramOptions::DEFAULT }, true);
    report("depth 3", &small);
    assert!(small.raw > 700 && small.simplified > 500, "{small:?}");
    assert!(small.raw_with_gotos * 50 <= small.raw, "{small:?}");
    assert!(small.simplified_with_gotos * 50 <= small.simplified, "{small:?}");
    // Larger programs: few are free of the excluded constructs, all must verify.
    let large = structured(0..150, ProgramOptions::DEFAULT, false);
    report("depth 5", &large);
    assert!((large.raw_gotos + large.simplified_gotos) as u64 * 2000 <= large.blocks, "{large:?}");
}

/// With stores in `&&`/`||` operands the conditions cannot be merged: `if (a && b) A else B`
/// then needs a goto. Everything must still verify.
#[test]
fn impure_operands_verify() {
    let options = ProgramOptions { max_depth: 3, impure_operands: 50, ..ProgramOptions::DEFAULT };
    let tally = structured(0..400, options, true);
    report("impure operands", &tally);
}

/// Chains of `&&`/`||` longer than a condition may be high, with negated compound operands:
/// the structurer must stop absorbing at `MAX_COND_DEPTH` counting every `!` (it once counted
/// only the operators, and Godot and node had trees the verifier rejected).
#[test]
fn long_conditions_verify() {
    let options = ProgramOptions { max_depth: 3, long_conditions: 30, ..ProgramOptions::DEFAULT };
    let tally = structured(0..400, options, true);
    report("long conditions", &tally);
}

/// Arbitrary graphs: irreducible cycles, unreachable blocks, block parameters, switches with
/// repeated targets. The tree must verify in every mode.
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
    assert!(total.loops() > 3000 && total.switches > 3000 && total.unreachable_blocks > 10_000, "{total:?}");
}

/// Structuring is a function of its input: the same tree whatever the buffers held before.
#[test]
fn reused_buffers_give_the_same_tree() {
    use fd_ir::{Cfg, DomTree};
    use fd_structure::{Regions, StructureScratch, dump, structure};
    let graphs: Vec<Graph> = (0..200u64)
        .map(|seed| {
            let mut rng = Rng::new(seed);
            let n = 1 + rng.below(50);
            random_graph(&mut rng, n, true, seed % 2 == 0)
        })
        .collect();
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
    let mut run = |graph: &Graph, regions: &mut Regions, scratch: &mut StructureScratch| {
        let func = graph.to_function();
        cfg.compute(&func);
        dom.compute(&func, &cfg);
        structure(&func, &cfg, &dom, regions, scratch);
        dump(&func, regions)
    };
    let fresh: Vec<String> =
        graphs.iter().map(|graph| run(graph, &mut Regions::new(), &mut StructureScratch::new())).collect();
    // Forwards, then backwards, through one pair of buffers.
    for (graph, expected) in graphs.iter().zip(&fresh).chain(graphs.iter().zip(&fresh).rev()) {
        assert_eq!(&run(graph, &mut regions, &mut scratch), expected);
    }
}

/// The deep run: `tools/heavy cargo test --release -p fd-structure --test fuzz -- --ignored`.
#[test]
#[ignore]
fn deep_fuzz() {
    let mut func = Function::new(&ISA);
    let mut total = Metrics::default();
    for seed in 0..300_000u64 {
        let mut rng = Rng::new(seed ^ 0x5eed);
        let n = 1 + rng.below(if seed % 100 == 0 { 2000 } else { 60 });
        let graph = random_graph(&mut rng, n, seed % 2 == 0, seed % 3 == 0);
        let (metrics, _) = check(&graph, &mut func, seed % 10 == 0);
        total.add(&metrics);
    }
    println!("random graphs: {total:?}");
    let tally = structured(10_000..40_000, ProgramOptions { max_depth: 3, ..ProgramOptions::DEFAULT }, false);
    report("depth 3", &tally);
    for (_, text) in &tally.smallest {
        println!("{text}");
    }
    assert!(tally.raw_with_gotos * 50 <= tally.raw && tally.simplified_with_gotos * 50 <= tally.simplified);
    let tally = structured(0..2000, ProgramOptions::DEFAULT, false);
    report("depth 5", &tally);
    let tally = structured(
        0..5000,
        ProgramOptions { max_depth: 4, impure_operands: 30, ..ProgramOptions::DEFAULT },
        false,
    );
    report("depth 4, impure operands", &tally);
    let tally = structured(0..5000, ProgramOptions { long_conditions: 20, ..ProgramOptions::DEFAULT }, false);
    report("depth 5, long conditions", &tally);
}

/// Finds the smallest random graph whose tree does not verify (none is expected): a debugging
/// aid for when a change breaks the structurer.
#[test]
#[ignore]
fn smallest_failure() {
    std::panic::set_hook(Box::new(|_| {}));
    let mut best: Option<(usize, u64, String)> = None;
    for seed in 0..200_000u64 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(12);
        let graph = random_graph(&mut rng, n, seed % 2 == 0, seed % 3 == 0);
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
