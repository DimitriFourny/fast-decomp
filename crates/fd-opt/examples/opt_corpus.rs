//! Runs `optimize` on every function `fd-discover` finds in the given x86-64 binaries, lifted by
//! `fd-x86`, and reports sizes, validity and throughput.
//!
//! ```sh
//! cargo run --release -p fd-opt --example opt_corpus -- [--check RUNS] [--repeat N] [--slowest K] FILE...
//! cargo run -p fd-opt --example opt_corpus -- --dump 0x401230 FILE    # one function after `optimize`
//! cargo run -p fd-opt --example opt_corpus -- --find trapif FILE      # functions whose result has the op
//! ```
//!
//! `--check RUNS` verifies every result and compares it with the lifted function on `RUNS`
//! random register states (validity checks V2 and V3). Functions and their graphs (jump tables
//! included) come from `fd_discover::discover` with its default options.

use std::time::{Duration, Instant};

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_discover::Program;
use fd_image::{Abi, Image};
use fd_ir::{Function, RegSet};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::{OptScratch, RuleKind, SsaScratch, build_ssa, optimize};
use fd_x86::{ISA, LiftScratch, SYSV, WIN64, lift};

/// CPU time of this thread (the machine is shared); wall-clock time where unavailable.
fn cpu_time(start: Instant) -> Duration {
    use std::io::Read;
    let mut buffer = [0u8; 64];
    let nanoseconds = std::fs::File::open("/proc/thread-self/schedstat")
        .and_then(|mut file| file.read(&mut buffer))
        .ok()
        .and_then(|length| {
            std::str::from_utf8(&buffer[..length]).ok()?.split_whitespace().next()?.parse().ok()
        });
    nanoseconds.map_or_else(|| start.elapsed(), Duration::from_nanos)
}

#[derive(Default)]
struct Totals {
    functions: u64,
    machine_insts: u64,
    lifted_insts: u64,
    ssa_insts: u64,
    output_insts: u64,
    lifted_blocks: u64,
    output_blocks: u64,
    rounds: u64,
    fired: [u64; RuleKind::COUNT],
    violations: u64,
    differences: u64,
    compared_runs: u64,
    step_limited: u64,
    /// (time of `optimize`, start address, machine instructions)
    slowest: Vec<(Duration, u64, u32)>,
    /// Instructions of the results, by operation.
    ops: Vec<u64>,
}

struct Workspace {
    lift: LiftScratch,
    builder: FuncGraphBuilder,
    graph: FuncGraph,
    lifted: Function,
    work: Function,
    opt: OptScratch,
    ssa: SsaScratch,
    checker: EquivChecker,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Lift only: the baseline the other timings are measured against.
    Lift,
    /// Lift and build SSA form.
    Ssa,
    /// Lift and optimize, collecting statistics and (with `check`) validating.
    Optimize,
}

fn run(
    image: &Image,
    program: &Program,
    mode: Mode,
    check: u32,
    keep: usize,
    find: Option<&str>,
    w: &mut Workspace,
) -> (Totals, Duration) {
    let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
    let mut skip = RegSet::EMPTY;
    skip.insert(abi.sp);
    let mut totals = Totals::default();
    let clock = Instant::now();
    let begin = cpu_time(clock);
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    for function in program.functions() {
        if function.graph(&mut w.builder, &mut w.graph).is_err() {
            continue;
        }
        let start = function.entry().0;
        let stats = lift(&w.graph, &code, abi, &mut w.lifted, &mut w.lift);
        match mode {
            Mode::Lift => continue,
            Mode::Ssa => {
                build_ssa(&mut w.lifted, &mut w.ssa);
                continue;
            }
            Mode::Optimize => {}
        }
        totals.functions += 1;
        totals.machine_insts += u64::from(stats.machine_insts);
        if check > 0 || keep > 0 {
            w.lifted.compact_into(&mut w.work);
        }
        let timer = Instant::now();
        let target = if check > 0 { &mut w.work } else { &mut w.lifted };
        let opt = optimize(target, &mut w.opt);
        let elapsed = timer.elapsed();
        totals.lifted_insts += u64::from(opt.input_insts);
        totals.lifted_blocks += u64::from(opt.input_blocks);
        totals.ssa_insts += u64::from(opt.ssa_insts);
        totals.output_insts += u64::from(opt.output_insts);
        totals.output_blocks += u64::from(opt.output_blocks);
        totals.rounds += u64::from(opt.simplify.rounds);
        for (total, &fired) in totals.fired.iter_mut().zip(&opt.simplify.fired) {
            *total += u64::from(fired);
        }
        if let Some(name) = find {
            let optimized: &Function = if check > 0 { &w.work } else { &w.lifted };
            let count = optimized
                .blocks()
                .flat_map(|block| optimized.block_insts(block))
                .filter(|&inst| optimized.op(inst).name() == name)
                .count();
            if count > 0 {
                println!("{start:#x}: {count} {name} in {} machine instructions", stats.machine_insts);
            }
        }
        let optimized: &Function = if check > 0 { &w.work } else { &w.lifted };
        totals.ops.resize(fd_ir::Op::ALL.len(), 0);
        for block in optimized.blocks() {
            for inst in optimized.block_insts(block) {
                totals.ops[optimized.op(inst) as usize] += 1;
            }
        }
        if keep > 0 {
            totals.slowest.push((elapsed, start, stats.machine_insts));
            if totals.slowest.len() > 4 * keep {
                totals.slowest.sort_unstable_by(|a, b| b.cmp(a));
                totals.slowest.truncate(keep);
            }
        }
        if check > 0 {
            if let Err(violations) = fd_ir::verify(&w.work) {
                totals.violations += 1;
                if totals.violations <= 5 {
                    eprintln!("function {start:#x}: the result does not verify: {}", violations[0]);
                }
                continue;
            }
            let options = EquivOptions {
                runs: check,
                seed: start,
                step_limit: 4000,
                scribble_skip: skip,
                ..EquivOptions::default()
            };
            match w.checker.check(&w.lifted, &w.work, &options) {
                Ok(stats) => {
                    totals.compared_runs += u64::from(stats.runs);
                    totals.step_limited += u64::from(stats.step_limited);
                }
                Err(mismatch) => {
                    totals.differences += 1;
                    if totals.differences <= 5 {
                        eprintln!("function {start:#x}: {mismatch}");
                    }
                }
            }
        }
    }
    totals.slowest.sort_unstable_by(|a, b| b.cmp(a));
    totals.slowest.truncate(keep);
    (totals, cpu_time(clock) - begin)
}

/// Prints the function that contains `va` as lifted (with `FD_DUMP_LIFTED`) and after `optimize`.
fn dump_function(image: &Image, program: &Program, va: u64, w: &mut Workspace) {
    let contains =
        |f: &fd_discover::Function<'_>| f.block_ranges().any(|(start, end)| start.0 <= va && va < end.0);
    let Some(function) = program.functions().find(contains) else {
        eprintln!("no function contains {va:#x}");
        return;
    };
    if function.graph(&mut w.builder, &mut w.graph).is_err() {
        return;
    }
    let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    let stats = lift(&w.graph, &code, abi, &mut w.lifted, &mut w.lift);
    let mut text = String::new();
    if std::env::var_os("FD_DUMP_LIFTED").is_some() {
        fd_ir::print(&w.lifted, &mut text);
        println!("{text}");
        text.clear();
    }
    let opt = optimize(&mut w.lifted, &mut w.opt);
    fd_ir::print(&w.lifted, &mut text);
    println!("{text}");
    println!(
        "; {} machine instructions, {} lifted IR instructions, {} after SSA construction, {} after simplification",
        stats.machine_insts, opt.input_insts, opt.ssa_insts, opt.output_insts
    );
}

fn main() {
    let (mut check, mut repeat, mut keep, mut dump) = (0, 1, 0, None);
    let mut find: Option<String> = None;
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = || args.next().and_then(|n| n.parse().ok()).unwrap_or(1);
        match arg.as_str() {
            "--check" => check = number(),
            "--repeat" => repeat = number(),
            "--slowest" => keep = number() as usize,
            "--find" => find = args.next(),
            "--dump" => {
                let text = args.next().unwrap_or_default();
                dump = u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
            }
            _ => files.push(arg),
        }
    }
    let mut w = Workspace {
        lift: LiftScratch::new(),
        builder: FuncGraphBuilder::new(),
        graph: FuncGraph::new(),
        lifted: Function::new(&ISA),
        work: Function::new(&ISA),
        opt: OptScratch::new(),
        ssa: SsaScratch::new(),
        checker: EquivChecker::new(),
    };
    for file in &files {
        let image = match Image::open(file) {
            Ok(image) => image,
            Err(error) => {
                eprintln!("{file}: {error}");
                continue;
            }
        };
        let program = match fd_discover::discover(&image, &fd_discover::Options::default()) {
            Ok(program) => program,
            Err(error) => {
                eprintln!("{file}: {error}");
                continue;
            }
        };
        if let Some(va) = dump {
            dump_function(&image, &program, va, &mut w);
            continue;
        }
        let name =
            std::path::Path::new(file).file_name().map_or(file.clone(), |n| n.to_string_lossy().into_owned());
        // Validation and statistics first; then the timings, each the best of `repeat` passes.
        let (totals, _) = run(&image, &program, Mode::Optimize, check, keep, find.as_deref(), &mut w);
        let best = |mode: Mode, w: &mut Workspace| {
            (0..repeat).map(|_| run(&image, &program, mode, 0, 0, None, w).1).min().unwrap_or_default()
        };
        let lift_time = best(Mode::Lift, &mut w);
        let ssa_time = best(Mode::Ssa, &mut w).saturating_sub(lift_time);
        let opt_time = best(Mode::Optimize, &mut w).saturating_sub(lift_time);
        let rate = |time: Duration| totals.machine_insts as f64 / time.as_secs_f64() / 1e6;
        let per = |count: u64| count as f64 / totals.machine_insts.max(1) as f64;
        println!("{name}: {} functions, {} machine instructions", totals.functions, totals.machine_insts);
        println!(
            "  IR instructions: {} lifted ({:.2} per machine instruction), {} after SSA construction ({:.2}), {} after simplification ({:.2}); blocks {} -> {}",
            totals.lifted_insts,
            per(totals.lifted_insts),
            totals.ssa_insts,
            per(totals.ssa_insts),
            totals.output_insts,
            per(totals.output_insts),
            totals.lifted_blocks,
            totals.output_blocks,
        );
        println!(
            "  SSA construction {:.2} M machine instructions/s ({:.1} M IR instructions/s), optimize {:.2} M machine instructions/s ({:.1} M IR instructions/s) on one core; {:.2} rounds per function",
            rate(ssa_time),
            rate(ssa_time) * per(totals.lifted_insts),
            rate(opt_time),
            rate(opt_time) * per(totals.lifted_insts),
            totals.rounds as f64 / totals.functions.max(1) as f64,
        );
        let fired: Vec<String> = RuleKind::ALL
            .iter()
            .map(|&kind| format!("{} {}", kind.name(), totals.fired[kind as usize]))
            .collect();
        println!("  rules fired: {}", fired.join(", "));
        if check > 0 {
            println!(
                "  verifier violations: {}; V3 differences: {} ({} runs compared, {} of them cut at the step limit)",
                totals.violations, totals.differences, totals.compared_runs, totals.step_limited
            );
        }
        if !totals.ops.is_empty() {
            let share =
                |op: fd_ir::Op| 100.0 * totals.ops[op as usize] as f64 / totals.output_insts.max(1) as f64;
            println!(
                "  call plumbing in the result: calldef {:.1} %, param {:.1} %, entryreg {:.1} %, undef {:.1} %",
                share(fd_ir::Op::CallDef),
                share(fd_ir::Op::Param),
                share(fd_ir::Op::EntryReg),
                share(fd_ir::Op::Undef),
            );
        }
        if keep > 0 {
            let mut ops: Vec<(u64, &str)> = fd_ir::Op::ALL
                .iter()
                .map(|&op| (totals.ops[op as usize], op.name()))
                .filter(|&(n, _)| n > 0)
                .collect();
            ops.sort_unstable_by(|a, b| b.cmp(a));
            let ops: Vec<String> = ops.iter().map(|(n, name)| format!("{name} {n}")).collect();
            println!("  result by operation: {}", ops.join(", "));
        }
        for (time, start, insts) in &totals.slowest {
            println!("  slow: {start:#x}, {insts} machine instructions, {:.2} ms", time.as_secs_f64() * 1e3);
        }
    }
}
