//! Throughput of the IR's hot paths, and the measurement behind the instruction-order layout.
//!
//! ```sh
//! cargo run --release -p fd-ir --example ir_bench
//! ```
//!
//! 1. builder: a synthetic lifter-like workload of one million instructions, built into one
//!    `Function` that is `clear()`ed between functions;
//! 2. interpreter: a register-form and an SSA-form loop;
//! 3. text: print and parse;
//! 4. verifier, CFG and dominators, use lists, compaction; dominators on deep and wide shapes
//!    (a chain, nested `if`s that share their exit, nested loops, a wide switch);
//! 5. layout: the linked instruction order against per-block vectors on build, iteration and a
//!    simplifier-like edit mix, for several block sizes.

use std::hint::black_box;
use std::time::Instant;

use fd_ir::test_isa::{ABI, CF, ISA, OF, R1, R2, R3, SF, SP, ZF};
use fd_ir::*;

const BLOCKS: usize = 40;

/// Emits what a lifter emits for a handful of typical machine instructions, about 50 IR
/// instructions per block: register reads and writes, an ALU op with its four flags, a load, a
/// store, a compare and branch.
fn build_function(func: &mut Function, seed: u64, reads: &[RegId]) {
    func.va = Va(0x40_0000 + seed * 0x1000);
    let mut b = Builder::new(func);
    let blocks: Vec<Block> = (0..BLOCKS).map(|_| b.new_block()).collect();
    for (i, &block) in blocks.iter().enumerate() {
        b.switch_to(block);
        let mut va = 0x40_0000 + seed * 0x1000 + i as u64 * 0x40;
        for round in 0..3u64 {
            // add r1, r2 (with flags)
            b.set_va(Va(va));
            let x = b.get_reg(R1);
            let y = b.get_reg(R2);
            let sum = b.add(x, y);
            b.set_reg(R1, sum);
            let zero = b.iconst(Ty::I64, 0);
            let carry_in = b.iconst(Ty::I1, 0);
            let zf = b.icmp(IntCC::Eq, sum, zero);
            b.set_reg(ZF, zf);
            let cf = b.add_carry(x, y, carry_in);
            b.set_reg(CF, cf);
            let sf = b.icmp(IntCC::Slt, sum, zero);
            b.set_reg(SF, sf);
            let of = b.add_overflow(x, y, carry_in);
            b.set_reg(OF, of);
            // mov r3, [sp + disp]; shl r3, 3; mov [sp + disp], r3d
            va += 4;
            b.set_va(Va(va));
            let sp = b.get_reg(SP);
            let disp = b.iconst(Ty::I64, 0x20 + round * 8);
            let addr = b.add(sp, disp);
            let loaded = b.load(Ty::I64, addr);
            let count = b.iconst(Ty::I8, 3);
            let shifted = b.shl(loaded, count);
            b.set_reg(R3, shifted);
            va += 8;
            b.set_va(Va(va));
            let low = b.trunc(Ty::I32, shifted);
            b.store(addr, low);
            va += 4;
        }
        b.set_va(Va(va));
        match i {
            // A call in the middle, a return at the end, compare-and-branch elsewhere.
            _ if i + 1 == BLOCKS => {
                b.ret(reads, &[]);
            }
            20 => {
                let target = b.iconst(Ty::I64, 0x50_0000);
                b.call(target, SiteData::call(Some(Va(0x50_0000)), false, ABI.call_clobbers), reads, &[]);
                b.jump(blocks[i + 1]);
            }
            _ => {
                let x = b.get_reg(R1);
                let limit = b.iconst(Ty::I64, 1000 + i as u64);
                let below = b.icmp(IntCC::Ult, x, limit);
                b.branch(below, blocks[i + 1], blocks[(i * 7 + 3) % BLOCKS]);
            }
        }
    }
}

fn rate(count: u64, seconds: f64) -> String {
    format!("{:.1} M/s", count as f64 / seconds / 1e6)
}

fn bench_builder() -> Function {
    let mut reads = Vec::new();
    ABI.return_reads(&mut reads);
    let mut func = Function::new(&ISA);
    build_function(&mut func, 0, &reads);
    let per_function = func.num_insts() as u64;
    let functions = 1_000_000 / per_function + 1;
    let bytes = func.allocated_bytes();
    // Steady state: the buffers are warm, `clear()` reuses them.
    let start = Instant::now();
    let mut total = 0;
    for seed in 0..functions {
        func.clear();
        build_function(&mut func, seed, &reads);
        total += func.num_insts() as u64;
    }
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(func.allocated_bytes(), bytes, "steady-state building must not allocate");
    println!(
        "builder      {total} instructions in {functions} functions of {per_function}: {}",
        rate(total, seconds)
    );
    println!(
        "memory       {:.1} bytes/instruction in use ({} blocks, {} sites; 16 instruction + 12 order + 8 provenance + pools), {:.1} reserved",
        memory_in_use(&func) as f64 / per_function as f64,
        func.num_blocks(),
        func.num_sites(),
        bytes as f64 / per_function as f64,
    );
    func
}

/// Bytes the function's contents occupy (lengths, not capacities), from its public counts.
fn memory_in_use(func: &Function) -> usize {
    let mut pool_words = 0;
    let mut edges = 0;
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            if func.op(inst).shape() == Shape::Variadic {
                pool_words += func.args(inst).len();
            }
            for edge in func.succ_edges(inst) {
                edges += 1;
                pool_words += func.edge_args(edge).len();
            }
        }
    }
    let read_lists: usize =
        (0..func.num_sites()).map(|i| func.site_reads(Site::from_u32(i as u32)).len()).sum();
    func.num_insts() * (16 + 12 + 8)
        + func.num_blocks() * 16
        + pool_words * 4
        + edges * 24
        + func.num_sites() * 64
        + read_lists * 2
}

const LOOP_REG: &str = "\
func @0x1000 isa=test form=reg {
b0:
  v0:64 = const 0
  setreg r0, v0
  jump b1
b1:
  v1:64 = getreg r1
  v2:64 = getreg r0
  v3:64 = add v2, v1
  v4:64 = const 13
  v5:64 = rol v3, v4
  v6:64 = xor v5, v1
  setreg r0, v6
  v7:64 = getreg sp
  v8:64 = const 0xff8
  v9:64 = and v6, v8
  v10:64 = add v7, v9
  v11:64 = load v10
  v12:64 = add v11, v6
  store v10, v12
  v13:64 = const 1
  v14:64 = sub v1, v13
  setreg r1, v14
  v15:64 = const 0
  v16:1 = eq v14, v15
  setreg zf, v16
  branch v16, b2, b1
b2:
  return [r0, sp]
}
";

const LOOP_SSA: &str = "\
func @0x1000 isa=test form=ssa {
b0:
  v0:64 = const 0
  v1:64 = entryreg r1
  v2:64 = entryreg sp
  jump b1(v0, v1)
b1(v3:64, v4:64):
  v5:64 = add v3, v4
  v6:64 = const 13
  v7:64 = rol v5, v6
  v8:64 = xor v7, v4
  v9:64 = const 0xff8
  v10:64 = and v8, v9
  v11:64 = add v2, v10
  v12:64 = load v11
  v13:64 = add v12, v8
  store v11, v13
  v14:64 = const 1
  v15:64 = sub v4, v14
  v16:64 = const 0
  v17:1 = eq v15, v16
  branch v17, b2(v8), b1(v8, v15)
b2(v18:64):
  return [r0=v18, sp=v2]
}
";

fn bench_interpreter() {
    let iterations = 400_000u64;
    let mut results = Vec::new();
    for (name, text) in [("register form", LOOP_REG), ("SSA form", LOOP_SSA)] {
        let func = parse(text, &ISA).expect("benchmark text parses");
        verify(&func).expect("benchmark function verifies");
        let mut regs = RegState::zeroed(&ISA);
        regs.set_u64(R1, iterations);
        regs.set_u64(SP, 0x7fff_0000);
        let mut memory = Memory::new(1);
        let mut trace = Trace::new();
        let mut interp = Interp::new();
        let start = Instant::now();
        let stats = interp.run(&func, &regs, &mut memory, &mut HashOracle::new(1), u64::MAX, &mut trace);
        let seconds = start.elapsed().as_secs_f64();
        println!(
            "interpreter  {name}: {} steps, {} trace events: {}",
            stats.steps,
            trace.events.len(),
            rate(stats.steps, seconds)
        );
        results.push(trace);
    }
    let difference = results[0].first_difference(&results[1], &TraceCompare::default(), &ISA);
    assert_eq!(difference, None, "both forms of the loop must leave the same trace");
}

fn bench_text(func: &Function) {
    let mut text = String::new();
    let rounds = 200;
    let start = Instant::now();
    for _ in 0..rounds {
        text.clear();
        print(func, &mut text);
        black_box(&text);
    }
    let print_seconds = start.elapsed().as_secs_f64();
    let mut parsed = Function::new(&ISA);
    let start = Instant::now();
    for _ in 0..rounds {
        parse_into(&text, &ISA, &mut parsed).expect("printed text parses");
    }
    let parse_seconds = start.elapsed().as_secs_f64();
    assert!(parsed.structural_eq(func), "text round trip must preserve the function");
    let insts = (func.num_live_insts() * rounds) as u64;
    let megabytes = (text.len() * rounds) as f64 / 1e6;
    println!(
        "text         {} instructions, {} bytes: print {} ({:.0} MB/s), parse {} ({:.0} MB/s), round trip equal",
        func.num_live_insts(),
        text.len(),
        rate(insts, print_seconds),
        megabytes / print_seconds,
        rate(insts, parse_seconds),
        megabytes / parse_seconds,
    );
}

fn bench_analyses(func: &Function) {
    let rounds = 500u64;
    let insts = func.num_live_insts() as u64 * rounds;
    let mut verifier = Verifier::new();
    let mut violations = Vec::new();
    let start = Instant::now();
    for _ in 0..rounds {
        verifier.verify(func, &mut violations);
    }
    assert!(violations.is_empty(), "{violations:?}");
    println!("verifier     {}", rate(insts, start.elapsed().as_secs_f64()));

    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let start = Instant::now();
    for _ in 0..rounds {
        cfg.compute(func);
        dom.compute(func, &cfg);
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "cfg + doms   {:.2} M blocks/s ({})",
        (func.num_blocks() as u64 * rounds) as f64 / seconds / 1e6,
        rate(insts, seconds)
    );

    let mut uses = Uses::new();
    let start = Instant::now();
    for _ in 0..rounds {
        uses.compute(func);
    }
    println!("use lists    {}", rate(insts, start.elapsed().as_secs_f64()));

    let mut out = Function::new(&ISA);
    let start = Instant::now();
    for _ in 0..rounds {
        func.compact_into(&mut out);
    }
    println!("compaction   {}", rate(insts, start.elapsed().as_secs_f64()));
}

/// A function of `n` blocks of the given control-flow shape, every block a lone terminator.
fn shape(kind: &str, n: usize) -> Function {
    let mut func = Function::new(&ISA);
    let mut b = Builder::new(&mut func);
    let blocks: Vec<Block> = (0..n).map(|_| b.new_block()).collect();
    let exit = b.new_block();
    let cond = |b: &mut Builder<'_>| b.get_reg(ZF);
    match kind {
        // b0 -> b1 -> ... -> exit
        "chain" => {
            for i in 0..n {
                b.switch_to(blocks[i]);
                b.jump(blocks.get(i + 1).copied().unwrap_or(exit));
            }
        }
        // if (c) { if (c) { ... } }: every block branches inwards or to the shared exit.
        "nested ifs" => {
            for i in 0..n {
                b.switch_to(blocks[i]);
                let c = cond(&mut b);
                b.branch(c, blocks.get(i + 1).copied().unwrap_or(exit), exit);
            }
        }
        // Heads h0 -> h1 -> ...; each latch repeats its loop or goes on to the latch outside it.
        "nested loops" => {
            let half = n / 2;
            for i in 0..half {
                b.switch_to(blocks[i]);
                b.jump(blocks[if i + 1 < half { i + 1 } else { half + i }]);
                b.switch_to(blocks[half + i]);
                let c = cond(&mut b);
                b.branch(c, blocks[i], if i == 0 { exit } else { blocks[half + i - 1] });
            }
        }
        // One switch over every other block, each of which jumps to the exit.
        _ => {
            b.switch_to(blocks[0]);
            let selector = b.get_reg(R1);
            let cases: Vec<(u64, Block)> = (1..n).map(|i| (i as u64, blocks[i])).collect();
            b.switch(selector, &cases, exit);
            for &block in &blocks[1..] {
                b.switch_to(block);
                b.jump(exit);
            }
        }
    }
    b.switch_to(exit);
    b.ret(&[SP], &[]);
    func
}

/// Dominator trees of deep and wide shapes: the time per block must not grow with `n`.
fn bench_dominator_shapes() {
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    for kind in ["chain", "nested ifs", "nested loops", "wide switch"] {
        let mut line = format!("doms {kind:<13}");
        for n in [100, 1_000, 10_000, 100_000] {
            let func = shape(kind, n);
            cfg.compute(&func);
            // At least a million blocks or a second, whichever comes first.
            let (start, mut rounds) = (Instant::now(), 0);
            while rounds * n < 1_000_000 && (rounds == 0 || start.elapsed().as_secs_f64() < 1.0) {
                dom.compute(&func, &cfg);
                rounds += 1;
            }
            let seconds = start.elapsed().as_secs_f64();
            line.push_str(&format!("  {n}: {:.2} M blocks/s", (n * rounds) as f64 / seconds / 1e6));
            if seconds > 2.0 {
                break; // the larger sizes would take too long
            }
        }
        println!("{line}");
    }
}

// ---- layout experiment ----

/// A cheap deterministic generator for the edit positions.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The candidate the IR uses: a doubly linked list threaded through arrays indexed by
/// instruction id.
struct Linked {
    prev: Vec<u32>,
    next: Vec<u32>,
    first: Vec<u32>,
    last: Vec<u32>,
}

const NONE: u32 = u32::MAX;

impl Linked {
    fn build(blocks: usize, block_size: usize) -> Linked {
        let mut order = Linked {
            prev: Vec::new(),
            next: Vec::new(),
            first: vec![NONE; blocks],
            last: vec![NONE; blocks],
        };
        for block in 0..blocks {
            for _ in 0..block_size {
                let inst = order.prev.len() as u32;
                order.prev.push(order.last[block]);
                order.next.push(NONE);
                match order.last[block] {
                    NONE => order.first[block] = inst,
                    last => order.next[last as usize] = inst,
                }
                order.last[block] = inst;
            }
        }
        order
    }

    fn sum(&self, payload: &[u32]) -> u64 {
        let mut total = 0;
        for &first in &self.first {
            let mut inst = first;
            while inst != NONE {
                total += u64::from(payload[inst as usize]);
                inst = self.next[inst as usize];
            }
        }
        total
    }

    fn remove(&mut self, block: usize, inst: u32) {
        let (prev, next) = (self.prev[inst as usize], self.next[inst as usize]);
        match prev {
            NONE => self.first[block] = next,
            prev => self.next[prev as usize] = next,
        }
        match next {
            NONE => self.last[block] = prev,
            next => self.prev[next as usize] = prev,
        }
    }

    fn insert_after(&mut self, block: usize, at: u32) -> u32 {
        let inst = self.prev.len() as u32;
        let next = self.next[at as usize];
        self.prev.push(at);
        self.next.push(next);
        self.next[at as usize] = inst;
        match next {
            NONE => self.last[block] = inst,
            next => self.prev[next as usize] = inst,
        }
        inst
    }
}

/// The alternative: each block owns a vector of instruction ids.
struct PerBlock {
    blocks: Vec<Vec<u32>>,
    count: u32,
}

impl PerBlock {
    fn build(blocks: usize, block_size: usize) -> PerBlock {
        let mut order = PerBlock { blocks: vec![Vec::new(); blocks], count: 0 };
        for block in 0..blocks {
            for _ in 0..block_size {
                order.blocks[block].push(order.count);
                order.count += 1;
            }
        }
        order
    }

    fn sum(&self, payload: &[u32]) -> u64 {
        self.blocks.iter().flatten().map(|&inst| u64::from(payload[inst as usize])).sum()
    }

    /// A pass holds an instruction id, not its position: the position has to be found.
    fn remove(&mut self, block: usize, inst: u32) {
        if let Some(position) = self.blocks[block].iter().position(|&i| i == inst) {
            self.blocks[block].remove(position);
        }
    }

    fn insert_after(&mut self, block: usize, at: u32) -> u32 {
        let inst = self.count;
        self.count += 1;
        if let Some(position) = self.blocks[block].iter().position(|&i| i == at) {
            self.blocks[block].insert(position + 1, inst);
        }
        inst
    }
}

/// Removes about a third of the instructions and inserts a tenth as many new ones, at positions
/// spread over the function: the shape of a simplification pass's edits.
fn layout_experiment() {
    println!(
        "layout       ns per instruction or edit; about 300k instructions; about 100k removals and 30k insertions"
    );
    println!(
        "             block size |  build: linked  per-block |  iterate: linked  per-block |  edit: linked  per-block"
    );
    for block_size in [16usize, 64, 256, 4096] {
        let blocks = 300_000 / block_size;
        let total = blocks * block_size;
        let time = |f: &mut dyn FnMut() -> u64| {
            let mut best = f64::MAX;
            let mut check = 0;
            for _ in 0..5 {
                let start = Instant::now();
                check = black_box(f());
                best = best.min(start.elapsed().as_secs_f64());
            }
            (best, check)
        };
        let per = |seconds: f64, count: usize| seconds * 1e9 / count as f64;
        let (linked_build, _) = time(&mut || Linked::build(blocks, block_size).prev.len() as u64);
        let (vec_build, _) = time(&mut || u64::from(PerBlock::build(blocks, block_size).count));

        let payload: Vec<u32> = (0..total as u32 * 2).collect();
        let linked = Linked::build(blocks, block_size);
        let per_block = PerBlock::build(blocks, block_size);
        let (linked_iterate, sum_a) = time(&mut || linked.sum(&payload));
        let (vec_iterate, sum_b) = time(&mut || per_block.sum(&payload));
        assert_eq!(sum_a, sum_b);

        // The same edit sequence for both: victims and insertion points picked by instruction id.
        let edits = total / 3 + total / 10;
        let run_edits = |remove: &mut dyn FnMut(usize, u32), insert: &mut dyn FnMut(usize, u32)| {
            let mut rng = Rng(0x2545_f491_4f6c_dd1d);
            let mut removed = vec![false; total];
            for step in 0..edits {
                let inst = rng.below(total);
                if removed[inst] {
                    continue;
                }
                let block = inst / block_size;
                if step % 13 < 3 {
                    insert(block, inst as u32);
                } else {
                    removed[inst] = true;
                    remove(block, inst as u32);
                }
            }
        };
        let (linked_edit, sum_a) = time(&mut || {
            let mut order = Linked::build(blocks, block_size);
            {
                let order = std::cell::RefCell::new(&mut order);
                run_edits(&mut |b, i| order.borrow_mut().remove(b, i), &mut |b, i| {
                    order.borrow_mut().insert_after(b, i);
                });
            }
            order.sum(&payload)
        });
        let (vec_edit, sum_b) = time(&mut || {
            let mut order = PerBlock::build(blocks, block_size);
            {
                let order = std::cell::RefCell::new(&mut order);
                run_edits(&mut |b, i| order.borrow_mut().remove(b, i), &mut |b, i| {
                    order.borrow_mut().insert_after(b, i);
                });
            }
            order.sum(&payload)
        });
        assert_eq!(sum_a, sum_b, "both layouts must end with the same instruction order");
        // The edit timings include one build and one iteration; subtract them.
        let linked_edit = (linked_edit - linked_build - linked_iterate).max(0.0);
        let vec_edit = (vec_edit - vec_build - vec_iterate).max(0.0);
        println!(
            "             {block_size:>10} | {:>14.2} {:>10.2} | {:>16.2} {:>10.2} | {:>12.1} {:>10.1}",
            per(linked_build, total),
            per(vec_build, total),
            per(linked_iterate, total),
            per(vec_iterate, total),
            per(linked_edit, edits),
            per(vec_edit, edits),
        );
    }
}

fn main() {
    println!("sizes        InstData {} bytes, Value {} bytes", size_of::<InstData>(), size_of::<Value>());
    let func = bench_builder();
    bench_interpreter();
    bench_text(&func);
    bench_analyses(&func);
    bench_dominator_shapes();
    layout_experiment();
}
