//! Throughput of `emit` (lowering + printing) on real functions, and of lowering alone, with one
//! reused scratch; counts the allocations of the measured loop.
//!
//! ```text
//! cargo run --release -p fd-emit --example emit_bench -- [FILE] [--repeat N]
//! ```
//!
//! Default file: `$FD_CORPUS/bin/sqlite-gcc-O2`. Also times one synthetic 50,000-instruction
//! function full of loop-carried parameters (liveness and coalescing on a large function).

// The counting allocator needs `unsafe`: it only forwards to the system allocator.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_emit::{EmitInput, EmitOptions, EmitScratch, Facts, NoNames};
use fd_image::{Bytes, Image};
use fd_ir::{Builder, Cfg, DomTree, Form, Function, IntCC, Ty};
use fd_opt::OptScratch;
use fd_structure::{Regions, StructureScratch, structure};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards to the system allocator and only counts calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

struct Prepared {
    func: Function,
    cfg: Cfg,
    dom: DomTree,
    regions: Regions,
}

fn prepare(func: Function, structure_scratch: &mut StructureScratch) -> Prepared {
    let (mut cfg, mut dom, mut regions) = (Cfg::new(), DomTree::new(), Regions::new());
    cfg.compute(&func);
    dom.compute(&func, &cfg);
    structure(&func, &cfg, &dom, &mut regions, structure_scratch);
    Prepared { func, cfg, dom, regions }
}

fn load(path: &str) -> Vec<Function> {
    let image = Image::open(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let abi = if image.abi() == fd_image::Abi::Win64 { &fd_x86::WIN64 } else { &fd_x86::SYSV };
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let code = |va: Va, len: usize| match image.bytes_at(va.0, len as u64) {
        Bytes::Mapped(bytes) => Some(bytes),
        _ => None,
    };
    let (mut builder, mut graph) = (FuncGraphBuilder::new(), FuncGraph::new());
    let (mut lift, mut opt) = (fd_x86::LiftScratch::new(), OptScratch::new());
    let mut funcs = Vec::new();
    for function in program.functions() {
        if function.graph(&mut builder, &mut graph).is_err() {
            continue;
        }
        let mut func = Function::new(&fd_x86::ISA);
        fd_x86::lift(&graph, &code, abi, &mut func, &mut lift);
        fd_opt::optimize(&mut func, &mut opt);
        func.va = function.entry();
        funcs.push(func);
    }
    funcs
}

/// A chain of `n` loops, each carrying four values that rotate (a parallel copy with a cycle per
/// back edge) and adding to a running total.
fn big_function(loops: usize) -> Function {
    use fd_ir::test_isa::{ISA, R0, R1, R2};
    let mut func = Function::new(&ISA);
    func.form = Form::Ssa;
    let mut b = Builder::new(&mut func);
    let entry = b.new_block();
    b.switch_to(entry);
    let x = b.entry_reg(R1);
    let y = b.entry_reg(R2);
    let mut carried = [x, y, x, y];
    let mut total = b.iconst(Ty::I64, 0);
    for _ in 0..loops {
        let (header, exit) = (b.new_block(), b.new_block());
        let params: Vec<_> = (0..5).map(|_| b.param(header, Ty::I64)).collect();
        let mut args = carried.to_vec();
        args.push(total);
        b.jump_args(header, &args);
        b.switch_to(header);
        let one = b.iconst(Ty::I64, 1);
        let next = b.add(params[4], one);
        let sum = b.add(next, params[0]);
        let limit = b.iconst(Ty::I64, 100);
        let again = b.icmp(IntCC::Ult, sum, limit);
        let back = [params[1], params[2], params[3], params[0], sum];
        b.branch_args(again, header, &back, exit, &[]);
        b.switch_to(exit);
        carried = [params[1], params[2], params[3], params[0]];
        total = sum;
    }
    b.ret(&[R0], &[total]);
    func
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut file = None;
    let mut repeat = 5usize;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--repeat" => repeat = args.next().and_then(|v| v.parse().ok()).unwrap_or(5),
            _ => file = Some(arg),
        }
    }
    let file = file.unwrap_or_else(|| {
        let corpus = std::env::var("FD_CORPUS").expect("FILE or FD_CORPUS");
        format!("{corpus}/bin/sqlite-gcc-O2")
    });
    let mut structure_scratch = StructureScratch::new();
    let prepared: Vec<Prepared> =
        load(&file).into_iter().map(|f| prepare(f, &mut structure_scratch)).collect();
    let insts: u64 = prepared.iter().map(|p| p.func.num_live_insts() as u64).sum();
    let facts = Facts::default();
    let inputs: Vec<EmitInput<'_>> = prepared
        .iter()
        .map(|p| EmitInput {
            func: &p.func,
            cfg: &p.cfg,
            dom: &p.dom,
            regions: &p.regions,
            abi: if file.ends_with(".exe") { &fd_x86::WIN64 } else { &fd_x86::SYSV },
            facts: &facts,
            names: &NoNames,
            options: EmitOptions::default(),
        })
        .collect();

    let mut scratch = EmitScratch::new();
    let mut text = String::new();
    // Warm-up: grows every buffer to its largest size.
    for input in &inputs {
        text.clear();
        fd_emit::emit(input, &mut text, &mut scratch);
    }
    let (mut best_emit, mut best_lower, mut bytes) = (f64::MAX, f64::MAX, 0u64);
    let mut allocations = 0;
    for _ in 0..repeat {
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let clock = Instant::now();
        bytes = 0;
        for input in &inputs {
            text.clear();
            fd_emit::emit(input, &mut text, &mut scratch);
            bytes += text.len() as u64;
        }
        best_emit = best_emit.min(clock.elapsed().as_secs_f64());
        allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
        let clock = Instant::now();
        for input in &inputs {
            fd_emit::lower(input, &mut scratch);
        }
        best_lower = best_lower.min(clock.elapsed().as_secs_f64());
    }
    println!("{file}: {} functions, {insts} IR instructions, {bytes} bytes of text", inputs.len());
    println!(
        "lower + print: {:.1} ms, {:.2} M IR instructions/s, {:.1} MB/s of text; lower alone: {:.1} ms, {:.2} M/s",
        best_emit * 1e3,
        insts as f64 / best_emit / 1e6,
        bytes as f64 / best_emit / 1e6,
        best_lower * 1e3,
        insts as f64 / best_lower / 1e6
    );
    println!("allocations in the last measured pass: {allocations}");

    let loops = std::env::var("FD_BIG_LOOPS").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000);
    let big = prepare(big_function(loops), &mut structure_scratch);
    let input = EmitInput {
        func: &big.func,
        cfg: &big.cfg,
        dom: &big.dom,
        regions: &big.regions,
        abi: &fd_ir::test_isa::ABI,
        facts: &facts,
        names: &NoNames,
        options: EmitOptions::default(),
    };
    let mut best = f64::MAX;
    let mut stats = fd_emit::EmitStats::default();
    for _ in 0..repeat {
        text.clear();
        let clock = Instant::now();
        stats = fd_emit::emit(&input, &mut text, &mut scratch);
        best = best.min(clock.elapsed().as_secs_f64());
    }
    println!(
        "synthetic: {} IR instructions, {} blocks: {:.1} ms ({:.2} M IR instructions/s), {} copies, {} coalesced, \
         {} temps, coalescing skipped: {}",
        big.func.num_live_insts(),
        big.func.num_live_blocks(),
        best * 1e3,
        big.func.num_live_insts() as f64 / best / 1e6,
        stats.copies,
        stats.coalesced,
        stats.temps,
        stats.coalesce_skipped
    );
}
