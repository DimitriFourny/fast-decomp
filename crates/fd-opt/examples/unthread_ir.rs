//! Runs `unthread_structured` on a function in the IR text form (`fast-decomp ir FILE --address VA
//! --stage analyzed`) and prints what it changed: every edge whose target or arguments changed,
//! the blocks reachable before and not after, and how many of `--seeds N` equivalence runs
//! (validity check V3, as `--verify` runs it) tell the two functions apart; `--dump` prints the
//! region tree the pipeline structures (`fd_structure::dump`). A debugging aid:
//! `cargo run -p fd-opt --example unthread_ir -- FILE.ir [--seeds N] [--print] [--dump]`.
use fd_ir::{Cfg, DomTree, Function, RegSet, parse, print};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::{UnthreadScratch, unthread_structured};
use fd_structure::{Regions, StructureScratch};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: unthread_ir FILE.ir [--seeds N] [--print] [--dump]");
        std::process::exit(2);
    };
    let (mut show, mut tree, mut seeds, mut probe) = (false, false, 0u32, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--print" => show = true,
            "--dump" => tree = true,
            "--probe" => {
                probe = args.next().and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            }
            "--seeds" => seeds = args.next().and_then(|s| s.parse().ok()).unwrap_or(64),
            other => panic!("unknown argument {other}"),
        }
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let before = parse(&text, &fd_x86::ISA).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    let mut func = before.clone();
    let (mut cfg, mut dom, mut regions, mut st) =
        (Cfg::new(), DomTree::new(), Regions::new(), StructureScratch::new());
    let stats = unthread_structured(
        &mut func,
        &mut UnthreadScratch::new(),
        &mut cfg,
        &mut dom,
        &mut regions,
        &mut st,
    );
    println!("{stats:?}");
    let mut cfg_before = Cfg::new();
    cfg_before.compute(&before);
    describe_edges(&before, &func);
    for block in before.blocks() {
        if cfg_before.is_reachable(block) && !cfg.is_reachable(block) {
            println!("reachable before, not after: {block:?} @{:#x}", block_va(&before, block));
        }
    }
    if seeds > 0 {
        let mut checker = EquivChecker::new();
        let options = EquivOptions {
            runs: 1,
            step_limit: 4000,
            scribble_skip: RegSet::from_regs(&[fd_x86::SYSV.sp]),
            entry_values: fd_x86::SYSV.entry_values,
            ..EquivOptions::default()
        };
        let (mut failed, mut limited, mut probed) = (0, 0, 0);
        let mut first = None;
        for run in 0..seeds {
            let seed = before.va.0.wrapping_add(u64::from(run));
            if let Some(va) = probe {
                probed += u32::from(reaches(&before, seed, run % 2 == 1, &options, va));
            }
            match checker.check_run(&before, &func, seed, run % 2 == 1, &options) {
                Ok((_, cut)) => limited += u32::from(cut),
                Err(difference) => {
                    failed += 1;
                    first.get_or_insert((seed, difference));
                }
            }
        }
        println!("{seeds} runs: {failed} differ, {limited} cut by the step limit on both sides");
        if let Some(va) = probe {
            println!("{probed} runs of the function before have an event at {va:#x}");
        }
        if let Some((seed, difference)) = first {
            println!("first difference, seed {seed:#x}: {difference}");
        }
    }
    if tree {
        println!("{}", fd_structure::dump(&func, &regions));
    }
    if show {
        let mut out = String::new();
        print(&func, &mut out);
        println!("{out}");
    }
}

fn block_va(func: &Function, block: fd_ir::Block) -> u64 {
    func.block_insts(block).map(|i| func.inst_va(i).0).find(|&va| va != 0 && va != u64::MAX).unwrap_or(0)
}

fn describe_edges(before: &Function, after: &Function) {
    for block in before.blocks() {
        let (Some(t0), Some(t1)) = (before.terminator(block), after.terminator(block)) else { continue };
        for (e0, e1) in before.succ_edges(t0).zip(after.succ_edges(t1)) {
            let (a, b) = (before.edge_target(e0), after.edge_target(e1));
            if a != b || before.edge_args(e0) != after.edge_args(e1) {
                println!(
                    "edge {e0:?} of {block:?} @{:#x}: -> {a:?} @{:#x} {:?}  now -> {b:?} @{:#x} {:?}",
                    block_va(before, block),
                    block_va(before, a),
                    before.edge_args(e0),
                    block_va(after, b),
                    after.edge_args(e1),
                );
            }
        }
    }
}

/// Whether a run of `func` as the checker runs it has an event (a store, a call) at `va`.
fn reaches(func: &Function, seed: u64, scribble: bool, options: &EquivOptions, va: u64) -> bool {
    let mut regs = fd_opt::equiv::edge_biased_state(func.isa(), seed);
    for &(reg, value) in options.entry_values {
        regs.set_u64(reg, value);
    }
    let mut memory = fd_ir::Memory::new(seed);
    let mut oracle = fd_ir::HashOracle::new(seed);
    oracle.scribble = scribble;
    oracle.scribble_skip = options.scribble_skip;
    let mut trace = fd_ir::Trace::default();
    fd_ir::Interp::default().run(func, &regs, &mut memory, &mut oracle, options.step_limit, &mut trace);
    trace.events.iter().any(|event| event.va.0 == va)
}
