//! Throughput of SSA construction and simplification on generated functions shaped like lifted
//! x86-64 code: `cargo run --release -p fd-opt --example opt_bench`.
//!
//! The functions are written against an x86-64-like register table (16 general registers, the
//! status flags, 16 vector registers with their upper halves, control state) and a SysV-like
//! ABI, because the number of registers and the size of a call's clobber set are what SSA
//! construction pays for. Sizes run from 20 to 50,000 IR instructions, plus one function of
//! 10,000 blocks. For each size the example reports input instructions per second for
//! `build_ssa` alone and for the whole `optimize`, checks that a second pass over the same
//! functions with the same scratch state allocates nothing, and prints memory in use.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fd_ir::{AbiDesc, Function, IsaDesc, RegClass, RegDesc, RegId, RegSet, verify};
use fd_opt::r#gen::{GenConfig, Generator};
use fd_opt::{OptScratch, OptStats, RuleKind, SsaScratch, build_ssa, optimize, simplify};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards to the system allocator unchanged; only counts calls.
#[allow(unsafe_code)]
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

macro_rules! regs {
    ($($name:literal $bits:literal $class:ident;)*) => {
        static REGS: &[RegDesc] = &[$(RegDesc::new($name, $bits, RegClass::$class)),*];
    };
}

regs! {
    "rax" 64 Gpr; "rcx" 64 Gpr; "rdx" 64 Gpr; "rbx" 64 Gpr; "rsp" 64 Gpr; "rbp" 64 Gpr; "rsi" 64 Gpr; "rdi" 64 Gpr;
    "r8" 64 Gpr; "r9" 64 Gpr; "r10" 64 Gpr; "r11" 64 Gpr; "r12" 64 Gpr; "r13" 64 Gpr; "r14" 64 Gpr; "r15" 64 Gpr;
    "cf" 1 Flag; "pf" 1 Flag; "af" 1 Flag; "zf" 1 Flag; "sf" 1 Flag; "of" 1 Flag; "df" 1 Flag;
    "xmm0" 128 Vector; "xmm1" 128 Vector; "xmm2" 128 Vector; "xmm3" 128 Vector;
    "xmm4" 128 Vector; "xmm5" 128 Vector; "xmm6" 128 Vector; "xmm7" 128 Vector;
    "xmm8" 128 Vector; "xmm9" 128 Vector; "xmm10" 128 Vector; "xmm11" 128 Vector;
    "xmm12" 128 Vector; "xmm13" 128 Vector; "xmm14" 128 Vector; "xmm15" 128 Vector;
    "ymm0h" 128 Other; "ymm1h" 128 Other; "ymm2h" 128 Other; "ymm3h" 128 Other;
    "ymm4h" 128 Other; "ymm5h" 128 Other; "ymm6h" 128 Other; "ymm7h" 128 Other;
    "ymm8h" 128 Other; "ymm9h" 128 Other; "ymm10h" 128 Other; "ymm11h" 128 Other;
    "ymm12h" 128 Other; "ymm13h" 128 Other; "ymm14h" 128 Other; "ymm15h" 128 Other;
    "mxcsr" 32 Control; "fsbase" 64 Segment; "gsbase" 64 Segment; "x87" 512 Float;
}

static ISA: IsaDesc = IsaDesc { name: "x64like", ptr_bits: 64, regs: REGS, intrinsics: &[] };

const fn reg_range<const N: usize>(first: u16) -> [RegId; N] {
    let mut regs = [RegId(0); N];
    let mut i = 0;
    while i < N {
        regs[i] = RegId(first + i as u16);
        i += 1;
    }
    regs
}

/// rax rcx rdx rsi rdi r8-r11, the six status flags, every vector register and upper half, x87.
const CLOBBERS: RegSet = RegSet::from_regs(&[
    RegId(0),
    RegId(1),
    RegId(2),
    RegId(6),
    RegId(7),
    RegId(8),
    RegId(9),
    RegId(10),
    RegId(11),
])
.union(RegSet::from_regs(&reg_range::<6>(16)))
.union(RegSet::from_regs(&reg_range::<32>(23)))
.union(RegSet::from_regs(&[RegId(58)]));

static ABI: AbiDesc = AbiDesc {
    name: "sysv-like",
    int_args: &[RegId(7), RegId(6), RegId(2), RegId(1), RegId(8), RegId(9)],
    vec_args: &reg_range::<8>(23),
    args_share_positions: false,
    int_results: &[RegId(0), RegId(2)],
    vec_results: &[RegId(23), RegId(24)],
    callee_saved: RegSet::from_regs(&[RegId(3), RegId(5), RegId(12), RegId(13), RegId(14), RegId(15)]),
    sp: RegId(4),
    shadow_space: 0,
    red_zone: 128,
    call_clobbers: CLOBBERS,
    stack_align: 16,
    return_address_bytes: 8,
    link: None,
};

struct Measured {
    input: u64,
    ssa: Duration,
    simplify: Duration,
    total: Duration,
    stats: OptStats,
    fired: [u64; RuleKind::COUNT],
}

/// Runs `build_ssa`, then `simplify`, then the whole `optimize`, over copies of `funcs`.
fn measure(funcs: &[Function], scratch: &mut OptScratch, work: &mut Function) -> Measured {
    let mut measured = Measured {
        input: 0,
        ssa: Duration::ZERO,
        simplify: Duration::ZERO,
        total: Duration::ZERO,
        stats: OptStats::default(),
        fired: [0; RuleKind::COUNT],
    };
    for func in funcs {
        measured.input += func.num_live_insts() as u64;
        func.compact_into(work);
        let start = Instant::now();
        build_ssa(work, &mut scratch.ssa);
        measured.ssa += start.elapsed();
        let start = Instant::now();
        simplify(work, &mut scratch.simplify);
        measured.simplify += start.elapsed();

        func.compact_into(work);
        let start = Instant::now();
        let stats = optimize(work, scratch);
        measured.total += start.elapsed();
        measured.stats.ssa_insts += stats.ssa_insts;
        measured.stats.output_insts += stats.output_insts;
        measured.stats.simplify.rounds += stats.simplify.rounds;
        measured.stats.simplify.visits += stats.simplify.visits;
        for (total, &fired) in measured.fired.iter_mut().zip(&stats.simplify.fired) {
            *total += u64::from(fired);
        }
    }
    measured
}

fn rate(insts: u64, time: Duration) -> f64 {
    insts as f64 / time.as_secs_f64() / 1e6
}

fn main() {
    let mut generator = Generator::new(&ISA, &ABI);
    let mut scratch = OptScratch::new();
    let mut work = Function::new(&ISA);
    println!(
        "{:>22} {:>6} {:>9} | {:>8} {:>9} {:>9} | {:>6} {:>6} {:>6} | {:>6}",
        "size (IR insts)",
        "funcs",
        "insts",
        "ssa M/s",
        "simpl M/s",
        "optim M/s",
        "ssa/in",
        "out/in",
        "rounds",
        "allocs"
    );
    // (label, blocks, machine instructions per block, total instructions to generate)
    let sizes: [(&str, usize, usize, u64); 8] = [
        ("20", 1, 3, 400_000),
        ("100", 3, 5, 1_000_000),
        ("500", 13, 6, 2_000_000),
        ("2,000", 52, 6, 2_000_000),
        ("10,000", 260, 6, 2_000_000),
        ("50,000", 1300, 6, 1_000_000),
        ("10,000 blocks", 10_000, 1, 500_000),
        ("one block of 50,000", 1, 6000, 500_000),
    ];
    let mut fired = [0u64; RuleKind::COUNT];
    for (label, blocks, per_block, budget) in sizes {
        let mut funcs = Vec::new();
        let mut total = 0;
        let mut seed = 1;
        while total < budget {
            let mut func = Function::new(&ISA);
            generator.generate(&mut func, seed, &GenConfig::lifted(blocks, per_block));
            seed += 1;
            total += func.num_live_insts() as u64;
            funcs.push(func);
        }
        if let Err(violations) = verify(&funcs[0]) {
            panic!("generated function does not verify: {}", violations[0]);
        }
        // Warm-up sizes every buffer; the second pass must not allocate.
        measure(&funcs, &mut scratch, &mut work);
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let mut best = measure(&funcs, &mut scratch, &mut work);
        let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
        for _ in 0..2 {
            let again = measure(&funcs, &mut scratch, &mut work);
            if again.total < best.total {
                best = again;
            }
        }
        for (total, &count) in fired.iter_mut().zip(&best.fired) {
            *total += count;
        }
        println!(
            "{:>22} {:>6} {:>9} | {:>8.1} {:>9.1} {:>9.1} | {:>6.2} {:>6.2} {:>6.2} | {:>6}",
            label,
            funcs.len(),
            best.input,
            rate(best.input, best.ssa),
            rate(best.input, best.simplify),
            rate(best.input, best.total),
            f64::from(best.stats.ssa_insts) / best.input as f64,
            f64::from(best.stats.output_insts) / best.input as f64,
            f64::from(best.stats.simplify.rounds) / funcs.len() as f64,
            allocations,
        );
    }
    let fired: Vec<String> =
        RuleKind::ALL.iter().map(|&kind| format!("{} {}", kind.name(), fired[kind as usize])).collect();
    println!("rules fired: {}", fired.join(", "));

    // Memory: one 50,000-instruction function and the scratch state that processed it.
    let mut func = Function::new(&ISA);
    generator.generate(&mut func, 7, &GenConfig::lifted(1300, 6));
    let input = func.num_live_insts();
    let mut ssa = SsaScratch::new();
    build_ssa(&mut func, &mut ssa);
    println!(
        "memory for a function of {input} instructions: function {} bytes/instruction, SSA scratch {} bytes/instruction",
        func.allocated_bytes() / input,
        ssa.allocated_bytes() / input,
    );
}
