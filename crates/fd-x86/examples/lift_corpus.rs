//! Lifts every function `fd-discover` finds in the given binaries and prints coverage and
//! throughput.
//!
//! ```sh
//! cargo run --release -p fd-x86 --example lift_corpus -- [--verify] [--repeat N] [--resolver] FILE...
//! cargo run -p fd-x86 --example lift_corpus -- --dump 0x401230 FILE     # the IR of one function
//! ```
//!
//! Functions and their graphs come from `fd_discover::discover` with its default options.
//! `--resolver` also times lifting with a `CallResolver` that is asked about every call and
//! keeps the ABI's defaults: the cost of the hook itself.

use std::time::{Duration, Instant};

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_discover::Program;
use fd_image::{Abi, Image};
use fd_ir::Function;
use fd_x86::{CallResolver, CallSpec, ISA, LiftOptions, LiftScratch, LiftStats, SYSV, WIN64, lift_with};

/// Asked about every call, knows nothing.
struct Defaults;

impl CallResolver for Defaults {
    fn resolve(&self, _site: Va, _target: Option<Va>, _tail: bool) -> Option<CallSpec<'_>> {
        None
    }
}

struct Totals {
    functions: u64,
    stats: LiftStats,
    time: Duration,
    violations: u64,
}

fn run(
    image: &Image,
    program: &Program,
    options: &LiftOptions,
    verify: bool,
    scratch: &mut LiftScratch,
) -> Totals {
    let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    let mut func = Function::new(&ISA);
    let mut totals =
        Totals { functions: 0, stats: LiftStats::default(), time: Duration::ZERO, violations: 0 };
    scratch.clear_unlifted();
    for function in program.functions() {
        if function.graph(&mut builder, &mut graph).is_err() {
            continue;
        }
        let begin = Instant::now();
        let stats = lift_with(&graph, &code, abi, options, &mut func, scratch);
        totals.time += begin.elapsed();
        totals.stats.add(&stats);
        totals.functions += 1;
        if verify && fd_ir::verify(&func).is_err() {
            totals.violations += 1;
            if totals.violations <= 3 {
                eprintln!("function {} does not verify", function.entry());
            }
        }
    }
    totals
}

/// Prints the IR of the function that contains `va`, and its diagnostics.
fn dump_function(image: &Image, program: &Program, va: u64, scratch: &mut LiftScratch) {
    let contains =
        |f: &fd_discover::Function<'_>| f.block_ranges().any(|(start, end)| start.0 <= va && va < end.0);
    let Some(function) = program.functions().find(contains) else {
        eprintln!("no function contains {va:#x}");
        return;
    };
    let mut graph = FuncGraph::new();
    if function.graph(&mut FuncGraphBuilder::new(), &mut graph).is_err() {
        return;
    }
    let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
    let mut func = Function::new(&ISA);
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    lift_with(&graph, &code, abi, &LiftOptions::default(), &mut func, scratch);
    let mut text = String::new();
    fd_ir::print(&func, &mut text);
    println!("{text}");
    for diagnostic in &scratch.diagnostics {
        println!("{diagnostic}");
    }
}

fn main() {
    let mut verify = false;
    let mut resolver = false;
    let mut repeat = 1;
    let mut dump = None;
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--verify" => verify = true,
            "--resolver" => resolver = true,
            // The machine is shared: the throughput reported is the best of N runs.
            "--repeat" => repeat = args.next().and_then(|n| n.parse().ok()).unwrap_or(1),
            "--dump" => {
                let text = args.next().unwrap_or_default();
                dump = u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
            }
            _ => files.push(arg),
        }
    }
    let mut scratch = LiftScratch::new();
    for file in &files {
        let image = match Image::open(file) {
            Ok(image) => image,
            Err(e) => {
                eprintln!("{file}: {e}");
                continue;
            }
        };
        let program = match fd_discover::discover(&image, &fd_discover::Options::default()) {
            Ok(program) => program,
            Err(e) => {
                eprintln!("{file}: {e}");
                continue;
            }
        };
        if let Some(va) = dump {
            dump_function(&image, &program, va, &mut scratch);
            continue;
        }
        let name =
            std::path::Path::new(file).file_name().map_or(file.clone(), |n| n.to_string_lossy().into_owned());
        // Flags forced live first, to measure what liveness saves; then the real configuration.
        let eager = run(
            &image,
            &program,
            &LiftOptions { all_flags: true, ..LiftOptions::default() },
            false,
            &mut scratch,
        );
        let mut totals = run(&image, &program, &LiftOptions::default(), verify, &mut scratch);
        for _ in 1..repeat {
            let again = run(&image, &program, &LiftOptions::default(), false, &mut scratch);
            totals.time = totals.time.min(again.time);
        }
        let s = totals.stats;
        let n = f64::from(s.machine_insts.max(1));
        let percent = |x: u32| 100.0 * f64::from(x) / n;
        println!(
            "{name}: {} functions, {} instructions: {:.3}% exact, {:.3}% intrinsic, {:.3}% unknown",
            totals.functions,
            s.machine_insts,
            percent(s.exact),
            percent(s.intrinsic),
            percent(s.unknown)
        );
        println!(
            "  IR instructions per machine instruction: {:.2} ({:.2} with every flag computed); {} IR blocks",
            f64::from(s.ir_insts) / n,
            f64::from(eager.stats.ir_insts) / n,
            s.ir_blocks
        );
        println!(
            "  lift: {:.1} ms, {:.2} M instructions/s on one core{}",
            totals.time.as_secs_f64() * 1e3,
            n / totals.time.as_secs_f64() / 1e6,
            if verify { format!("; verifier violations: {}", totals.violations) } else { String::new() }
        );
        if resolver {
            let options = LiftOptions { resolver: Some(&Defaults), ..LiftOptions::default() };
            let mut time = Duration::MAX;
            for _ in 0..repeat {
                time = time.min(run(&image, &program, &options, false, &mut scratch).time);
            }
            println!(
                "  with a resolver asked about every call: {:.2} M instructions/s",
                n / time.as_secs_f64() / 1e6
            );
        }
        let mut unlifted: Vec<_> = scratch.unlifted().to_vec();
        unlifted.sort_by_key(|&(m, count)| (std::cmp::Reverse(count), m as u32));
        let top: Vec<String> =
            unlifted.iter().take(30).map(|(m, c)| format!("{m:?} {c}").to_lowercase()).collect();
        println!("  unlifted ({} mnemonics): {}", unlifted.len(), top.join(", "));
    }
}
