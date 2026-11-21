//! Throughput of control-flow structuring.
//!
//! ```sh
//! cargo run --release -p fd-structure --example structure_bench
//! ```
//!
//! Each workload is a set of functions built once; the measured loop only calls `structure`
//! (the CFG and the dominator tree are computed beforehand and timed separately), with one
//! `Regions` and one `StructureScratch` reused for every function. The counting allocator
//! shows that the steady state allocates nothing. Timings are the best of five runs.

// The only unsafe code: a global allocator that counts calls and forwards to the system one.
#![allow(unsafe_code)]

#[path = "../tests/support/generate.rs"]
mod generate;

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fd_ir::{Cfg, DomTree, Function};
use fd_structure::{Metrics, Regions, StructureScratch, structure, verify_regions};
use generate::{Graph, ProgramOptions, Rng, random_graph, random_program};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: every method forwards its arguments unchanged to the system allocator, which upholds
// the `GlobalAlloc` contract; the counter is a relaxed atomic increment.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's obligations are passed on as they are.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's obligations are passed on as they are.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

struct Prepared {
    func: Function,
    cfg: Cfg,
    dom: DomTree,
}

fn prepare(graphs: &[Graph]) -> Vec<Prepared> {
    graphs
        .iter()
        .map(|graph| {
            let func = graph.to_function();
            let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
            cfg.compute(&func);
            dom.compute(&func, &cfg);
            Prepared { func, cfg, dom }
        })
        .collect()
}

fn run(name: &str, graphs: &[Graph]) {
    let prepared = prepare(graphs);
    let blocks: usize = prepared.iter().map(|p| p.func.num_live_blocks()).sum();
    let insts: usize = prepared.iter().map(|p| p.func.num_live_insts()).sum();
    let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());

    // Correctness first, and the quality counters; this also warms the buffers.
    let mut total = Metrics::default();
    for p in &prepared {
        structure(&p.func, &p.cfg, &p.dom, &mut regions, &mut scratch);
        if let Err(error) = verify_regions(&p.func, &p.cfg, &regions) {
            panic!("{name}: {error}");
        }
        total.add(&Metrics::of(&p.func, &regions));
    }

    // The machine is shared: every figure is the best of five runs.
    // The analyses the structurer takes as input, for scale.
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let mut analyses = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for p in &prepared {
            cfg.compute(&p.func);
            dom.compute(&p.func, &cfg);
        }
        analyses = analyses.min(start.elapsed().as_secs_f64());
    }

    let rounds = (400_000 / blocks.max(1)).clamp(1, 400);
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    let mut seconds = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..rounds {
            for p in &prepared {
                structure(&p.func, &p.cfg, &p.dom, &mut regions, &mut scratch);
                black_box(regions.root());
            }
        }
        seconds = seconds.min(start.elapsed().as_secs_f64());
    }
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
    let rate = (blocks * rounds) as f64 / seconds / 1e6;
    println!(
        "{name:<26} {:>6} funcs {blocks:>8} blocks {:>5.1} insts/block  {rate:>6.2} M blocks/s  \
         (cfg+dom {:>6.2} M blocks/s)  allocs {allocations}  gotos {} (+{} labelled)  depth {}",
        prepared.len(),
        insts as f64 / blocks.max(1) as f64,
        blocks as f64 / analyses / 1e6,
        total.gotos,
        total.labeled_breaks + total.labeled_continues,
        total.max_depth,
    );
}

fn programs(count: u64, max_depth: usize, simplify: bool, padding: u32) -> Vec<Graph> {
    (0..count)
        .map(|seed| {
            let mut rng = Rng::new(seed);
            let mut graph =
                random_program(&mut rng, ProgramOptions { max_depth, ..ProgramOptions::DEFAULT }).graph;
            if simplify {
                graph.simplify();
            }
            graph.padding = padding;
            graph
        })
        .collect()
}

fn main() {
    println!("realistic shapes (structured programs, simplified as an optimiser would):");
    run("programs, small", &programs(4000, 2, true, 0));
    run("programs, medium", &programs(2000, 3, true, 0));
    run("programs, large", &programs(200, 5, true, 0));
    run("programs, unsimplified", &programs(2000, 3, false, 0));
    run("medium, 12 insts/block", &programs(2000, 3, true, 9));

    println!("arbitrary graphs (irreducible, unreachable blocks, block parameters):");
    let random: Vec<Graph> = (0..2000u64)
        .map(|seed| {
            let mut rng = Rng::new(seed);
            let n = 5 + rng.below(60);
            random_graph(&mut rng, n, true, seed % 2 == 0)
        })
        .collect();
    run("random, 5-64 blocks", &random);
    let mut rng = Rng::new(7);
    run("random, 10,000 blocks", &[random_graph(&mut rng, 10_000, true, false)]);
    run("random, 100,000 blocks", &[random_graph(&mut rng, 100_000, true, false)]);
    run("random non-local, 10,000", &[random_graph(&mut rng, 10_000, false, false)]);

    println!("stress shapes:");
    run("10,000 sequential ifs", &[generate::if_chain(10_000)]);
    run("10,000 nested ifs", &[generate::nested_ifs(10_000)]);
    run("10,000 nested loops", &[generate::nested_loops(10_000)]);
    run("5,000-case switch", &[generate::big_switch(5_000)]);
    run("50,000-case switch", &[generate::big_switch(50_000)]);
    run("3,000 irreducible cycles", &[generate::irreducible_ladder(3_000)]);
}
