//! Random register-form functions shaped like a lifter's output, for equivalence tests and
//! benchmarks. Not used by the optimiser itself.
//!
//! The generator emits one "machine instruction" at a time, each a short run of IR in the style
//! `docs/internals/IR.md` asks of a lifter: registers read with `GetReg` and written with `SetReg`,
//! sub-register writes expanded into `insert`/`zext`, flags computed from their formulas, calls
//! and exits with ABI snapshots. It is ISA-neutral: registers come from the `IsaDesc` (64-bit
//! general-purpose registers, 1-bit flags, 128-bit vector registers) and the `AbiDesc`.
//!
//! Besides ordinary code it produces the shapes the simplifier has rules for (flag conditions,
//! wide divisions with their overflow check, multiply-high division by constants, sub-register
//! chains) and the ones that must be left alone (wrong magic numbers, possibly trapping
//! divisions, `Undef`s, unreachable blocks, irreducible loops).

use fd_ir::{
    AbiDesc, Block, Builder, FToIMode, FloatCC, Function, Inst, IntCC, IsaDesc, Lane, MemEffect, MinMaxKind,
    Op, RegClass, RegId, RegSet, RoundMode, SiteData, TrapKind, Ty, UndefReason, UnknownReason, Va,
};

use crate::equiv::Rng;

/// What kind of code to generate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// Every feature with similar weight, odd control flow included: for finding bugs.
    Stress,
    /// The instruction mix of compiled code (moves, arithmetic, compares and branches, stack
    /// accesses, calls), mostly forward control flow: for throughput measurements.
    Lifted,
}

#[derive(Clone, Copy, Debug)]
pub struct GenConfig {
    pub shape: Shape,
    pub blocks: usize,
    /// Machine instructions per block (each becomes about six IR instructions).
    pub insts_per_block: usize,
}

impl GenConfig {
    pub const fn stress(blocks: usize, insts_per_block: usize) -> GenConfig {
        GenConfig { shape: Shape::Stress, blocks, insts_per_block }
    }

    pub const fn lifted(blocks: usize, insts_per_block: usize) -> GenConfig {
        GenConfig { shape: Shape::Lifted, blocks, insts_per_block }
    }
}

/// The registers of an ISA by role, computed once per generator.
struct Regs {
    gprs: Vec<RegId>,
    flags: Vec<RegId>,
    vecs: Vec<RegId>,
    sp: RegId,
}

/// How a block of a structured function ends: indices into the block list.
#[derive(Clone, Debug)]
enum Plan {
    Jump(usize),
    /// Taken target, then the target when the condition is false.
    Branch(usize, usize),
    /// Case targets, then the default.
    Switch(Vec<usize>, usize),
    Exit,
    /// The block was absorbed into its only predecessor and is not part of the function.
    Absorbed,
}

/// Plans structured control flow over `count` blocks in layout order: sequences, `if`,
/// `if`/`else`, loops with the test at the top or at the bottom, switches, and early exits to
/// the last block (the epilogue). The result is reducible and every block is reachable, like
/// the control flow of compiled code.
fn plan_structured(count: usize, rng: &mut Rng, plan: &mut Vec<Plan>) {
    plan.clear();
    plan.resize(count, Plan::Exit);
    if count < 2 {
        return;
    }
    let epilogue = count - 1;
    // Regions to plan: blocks `lo..hi`, entered at `lo`, leaving to block `exit`.
    let mut work = vec![(0, epilogue, epilogue)];
    while let Some((lo, hi, exit)) = work.pop() {
        let n = hi - lo;
        if n == 1 {
            plan[lo] = Plan::Jump(exit);
            continue;
        }
        let roll = rng.below(100);
        let sequence = if n > 6 { 55 } else { 30 };
        if roll < sequence {
            let mid = lo + 1 + rng.below(n - 1);
            work.push((lo, mid, mid));
            work.push((mid, hi, exit));
        } else if roll < sequence + 15 {
            // if (c) { body }; now and then the other way is an early exit.
            let skip = if rng.chance(5) { epilogue } else { exit };
            plan[lo] = Plan::Branch(skip, lo + 1);
            work.push((lo + 1, hi, exit));
        } else if roll < sequence + 27 && n >= 3 {
            let mid = lo + 2 + rng.below(n - 2);
            plan[lo] = Plan::Branch(mid, lo + 1);
            work.push((lo + 1, mid, exit));
            work.push((mid, hi, exit));
        } else if roll < sequence + 35 {
            // while (c) { body }
            plan[lo] = Plan::Branch(exit, lo + 1);
            work.push((lo + 1, hi, lo));
        } else if n >= 5 {
            let arms = 2 + rng.below((n - 1).min(6) - 1);
            let mut starts: Vec<usize> = (0..arms - 1).map(|_| lo + 2 + rng.below(n - 2)).collect();
            starts.push(lo + 1);
            starts.sort_unstable();
            starts.dedup();
            for (i, &start) in starts.iter().enumerate() {
                let end = starts.get(i + 1).copied().unwrap_or(hi);
                work.push((start, end, exit));
            }
            plan[lo] = Plan::Switch(starts, exit);
        } else {
            let mid = lo + 1 + rng.below(n - 1);
            work.push((lo, mid, mid));
            work.push((mid, hi, exit));
        }
    }
    // A block that only jumps to a block nothing else enters would not be a block of its own
    // in compiled code: it absorbs that block's ending (and the absorbed block is left out).
    let mut preds = vec![0u32; count];
    for ending in plan.iter() {
        match ending {
            Plan::Jump(target) => preds[*target] += 1,
            Plan::Branch(taken, other) => {
                preds[*taken] += 1;
                preds[*other] += 1;
            }
            Plan::Switch(targets, default) => {
                targets.iter().for_each(|&target| preds[target] += 1);
                preds[*default] += 1;
            }
            Plan::Exit | Plan::Absorbed => {}
        }
    }
    for block in 0..count {
        while let Plan::Jump(target) = plan[block]
            && preds[target] == 1
            && target != block
            && target != 0
        {
            plan[block] = core::mem::replace(&mut plan[target], Plan::Absorbed);
        }
    }
}

/// A reusable generator of random functions for one ISA and ABI.
pub struct Generator {
    isa: &'static IsaDesc,
    abi: AbiDesc,
    regs: Regs,
    call_reads: Vec<RegId>,
    return_reads: Vec<RegId>,
    tail_reads: Vec<RegId>,
    blocks: Vec<Block>,
    plan: Vec<Plan>,
}

/// Unsigned multiply-high magic for dividing an `n`-bit value by `d`: the multiplier (which may
/// need `n + 1` bits) and the shift applied to the high half of the product.
pub fn unsigned_magic(d: u64, n: u32) -> (u128, u32) {
    for s in 0..=n {
        let p = 1u128 << (n + s);
        let m = p.div_ceil(u128::from(d));
        if m * u128::from(d) - p <= 1 << s {
            return (m, s);
        }
    }
    (0, 0)
}

/// Signed multiply-high magic for dividing an `n`-bit value by `d >= 2`: the multiplier (which
/// may need `n` bits, i.e. be negative as an `n`-bit signed number) and the arithmetic shift
/// applied to the high half of the product.
pub fn signed_magic(d: u64, n: u32) -> (u128, u32) {
    for s in 0..n {
        let p = 1u128 << (n + s);
        let m = p / u128::from(d) + 1;
        if m * u128::from(d) - p <= 1 << (s + 1) {
            return (m, s);
        }
    }
    (0, 0)
}

struct Emit<'g, 'f> {
    g: &'g Generator,
    b: Builder<'f>,
    rng: Rng,
    shape: Shape,
    va: u64,
}

impl Generator {
    pub fn new(isa: &'static IsaDesc, abi: &AbiDesc) -> Generator {
        let of_class = |class: RegClass, bits: u16| {
            let regs = isa.regs.iter().enumerate();
            regs.filter(|(i, d)| d.class == class && d.bits == bits && RegId(*i as u16) != abi.sp)
                .map(|(i, _)| RegId(i as u16))
                .collect::<Vec<_>>()
        };
        let regs = Regs {
            gprs: of_class(RegClass::Gpr, 64),
            flags: of_class(RegClass::Flag, 1),
            vecs: of_class(RegClass::Vector, 128),
            sp: abi.sp,
        };
        assert!(regs.gprs.len() >= 4 && regs.flags.len() >= 4, "the generator needs 4 GPRs and 4 flags");
        let (mut call_reads, mut return_reads, mut tail_reads) = (Vec::new(), Vec::new(), Vec::new());
        abi.call_reads(&mut call_reads);
        abi.return_reads(&mut return_reads);
        abi.tail_call_reads(&mut tail_reads);
        Generator {
            isa,
            abi: *abi,
            regs,
            call_reads,
            return_reads,
            tail_reads,
            blocks: Vec::new(),
            plan: Vec::new(),
        }
    }

    /// Fills `func` (cleared first) with a random register-form function. The same `seed` and
    /// `config` always give the same function.
    pub fn generate(&mut self, func: &mut Function, seed: u64, config: &GenConfig) {
        func.reset(self.isa);
        func.va = Va(0x40_0000 + (seed & 0xffff) * 0x100);
        let mut blocks = core::mem::take(&mut self.blocks);
        blocks.clear();
        let count = config.blocks.max(1);
        blocks.extend((0..count).map(|_| func.add_block()));
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x1234_5678);
        let mut plan = core::mem::take(&mut self.plan);
        if config.shape == Shape::Lifted {
            plan_structured(count, &mut rng, &mut plan);
        }
        let mut emit = Emit {
            g: self,
            b: Builder::new(func),
            rng,
            shape: config.shape,
            va: 0x40_0000 + (seed & 0xffff) * 0x100,
        };
        for (index, &block) in blocks.iter().enumerate() {
            emit.b.switch_to(block);
            if matches!(plan.get(index), Some(Plan::Absorbed)) {
                emit.b.trap(TrapKind::InvalidOpcode);
                continue;
            }
            let insts = match config.shape {
                Shape::Stress => emit.rng.below(config.insts_per_block * 2 + 1),
                Shape::Lifted => config.insts_per_block / 2 + emit.rng.below(config.insts_per_block + 1),
            };
            for _ in 0..insts {
                emit.next_va();
                emit.machine_inst();
                if emit.b.is_terminated() {
                    break;
                }
            }
            if !emit.b.is_terminated() {
                emit.next_va();
                match config.shape {
                    Shape::Stress => emit.terminator(&blocks, index),
                    Shape::Lifted => emit.planned_terminator(&blocks, &plan[index]),
                }
            }
        }
        self.blocks = blocks;
        self.plan = plan;
    }
}

const WIDTHS: [u32; 4] = [8, 16, 32, 64];

impl Emit<'_, '_> {
    fn next_va(&mut self) {
        self.va += 1 + self.rng.below(7) as u64;
        self.b.set_va(Va(self.va));
    }

    fn gpr(&mut self) -> RegId {
        // A few registers get most of the traffic, as in compiled code.
        let gprs = &self.g.regs.gprs;
        if self.rng.chance(60) { gprs[self.rng.below(4)] } else { gprs[self.rng.below(gprs.len())] }
    }

    fn width(&mut self) -> u32 {
        match self.shape {
            Shape::Stress => self.rng.pick(&WIDTHS),
            Shape::Lifted => self.rng.pick(&[64, 64, 64, 32, 32, 32, 32, 8, 16]),
        }
    }

    fn ty(bits: u32) -> Ty {
        Ty::bits_of(bits)
    }

    /// The low `bits` of `reg`.
    fn read(&mut self, reg: RegId, bits: u32) -> Inst {
        let root = self.b.get_reg(reg);
        if bits == 64 { root } else { self.b.trunc(Self::ty(bits), root) }
    }

    /// Writes `value` to the low bits of `reg` the way x86 does: a 64-bit write replaces the
    /// register, a 32-bit write zero-extends, narrower writes keep the other bits.
    fn write(&mut self, reg: RegId, value: Inst) {
        let root = match self.b.ty(value).bits() {
            64 => value,
            32 => self.b.zext(Ty::I64, value),
            _ => {
                let old = self.b.get_reg(reg);
                self.b.insert(old, value, 0)
            }
        };
        self.b.set_reg(reg, root);
    }

    fn imm(&mut self, bits: u32) -> Inst {
        let value = self.rng.edge_u64();
        self.b.iconst(Self::ty(bits), value)
    }

    /// A register operand or, sometimes, an immediate.
    fn operand(&mut self, bits: u32) -> Inst {
        if self.rng.chance(35) {
            self.imm(bits)
        } else {
            let reg = self.gpr();
            self.read(reg, bits)
        }
    }

    fn flag(&self, index: usize) -> RegId {
        self.g.regs.flags[index]
    }

    /// Writes the flags of `a - b` (zero, carry, sign, overflow), each only sometimes, as a
    /// lifter with flag liveness does.
    fn flags_of_sub(&mut self, a: Inst, b: Inst) {
        let bits = self.b.ty(a).bits();
        let keep = if self.shape == Shape::Lifted { 45 } else { 75 };
        let zero = self.b.iconst(Self::ty(bits), 0);
        if self.rng.chance(keep) {
            let zf = if self.rng.chance(50) {
                let diff = self.b.sub(a, b);
                self.b.icmp(IntCC::Eq, diff, zero)
            } else {
                self.b.icmp(IntCC::Eq, a, b)
            };
            self.b.set_reg(self.flag(0), zf);
        }
        let no_borrow = self.b.iconst(Ty::I1, 0);
        if self.rng.chance(keep) {
            let cf = if self.rng.chance(50) {
                self.b.icmp(IntCC::Ult, a, b)
            } else {
                self.b.sub_borrow(a, b, no_borrow)
            };
            self.b.set_reg(self.flag(1), cf);
        }
        if self.rng.chance(keep) {
            let diff = self.b.sub(a, b);
            let sf = if self.rng.chance(50) {
                self.b.icmp(IntCC::Slt, diff, zero)
            } else {
                self.b.extract(Ty::I1, diff, bits - 1)
            };
            self.b.set_reg(self.flag(2), sf);
        }
        if self.rng.chance(keep) {
            let of = self.b.sub_overflow(a, b, no_borrow);
            self.b.set_reg(self.flag(3), of);
        }
    }

    /// Writes the flags of a logic result: zero and sign from the value, carry and overflow 0.
    fn flags_of_result(&mut self, result: Inst) {
        let bits = self.b.ty(result).bits();
        let zero = self.b.iconst(Self::ty(bits), 0);
        let zf = self.b.icmp(IntCC::Eq, result, zero);
        self.b.set_reg(self.flag(0), zf);
        let sf = self.b.icmp(IntCC::Slt, result, zero);
        self.b.set_reg(self.flag(2), sf);
        if self.rng.chance(70) {
            let clear = self.b.iconst(Ty::I1, 0);
            self.b.set_reg(self.flag(1), clear);
            self.b.set_reg(self.flag(3), clear);
        } else {
            let undef = self.b.undef(Ty::I1, UndefReason::Flag);
            self.b.set_reg(self.flag(1), undef);
        }
    }

    /// A condition: one of the x86 conditions computed from the flag registers, or (as a lifter
    /// does when the compare is in the same block) a direct comparison of two operands,
    /// sometimes combined with a second one of the same pair.
    fn condition(&mut self) -> Inst {
        // Compiled code mostly tests what it just compared; a lifter fuses those.
        if self.rng.chance(if self.shape == Shape::Lifted { 80 } else { 30 }) {
            let bits = self.width();
            let reg = self.gpr();
            let a = self.read(reg, bits);
            let b = self.operand(bits);
            let first = self.b.icmp(self.rng.pick(IntCC::ALL), a, b);
            if !self.rng.chance(35) {
                return first;
            }
            let (x, y) = if self.rng.chance(50) { (a, b) } else { (b, a) };
            let second = self.b.icmp(self.rng.pick(IntCC::ALL), x, y);
            return match self.rng.below(3) {
                0 => self.b.and(first, second),
                1 => self.b.or(first, second),
                _ => self.b.xor(first, second),
            };
        }
        // Conditions on the carry flag alone are constant after a logic instruction; the
        // lifted shape leaves them out so that its functions are not mostly dead code.
        let which = if self.shape == Shape::Lifted {
            self.rng.pick(&[0, 1, 4, 5, 8, 9, 10, 13])
        } else {
            self.rng.below(14)
        };
        let (zf, cf, sf, of) = (self.flag(0), self.flag(1), self.flag(2), self.flag(3));
        let b = &mut self.b;
        match which {
            0 => b.get_reg(zf),
            1 => {
                let z = b.get_reg(zf);
                b.not(z)
            }
            2 => b.get_reg(cf),
            3 => {
                let c = b.get_reg(cf);
                let one = b.iconst(Ty::I1, 1);
                b.xor(c, one)
            }
            4 | 5 => {
                let (c, z) = (b.get_reg(cf), b.get_reg(zf));
                let be = b.or(c, z);
                if which == 4 { be } else { b.not(be) }
            }
            6 | 7 => {
                let (s, o) = (b.get_reg(sf), b.get_reg(of));
                if which == 6 { b.xor(s, o) } else { b.icmp(IntCC::Eq, s, o) }
            }
            8 | 9 => {
                let (z, s, o) = (b.get_reg(zf), b.get_reg(sf), b.get_reg(of));
                let lt = b.icmp(IntCC::Ne, s, o);
                let le = b.or(z, lt);
                if which == 8 { le } else { b.not(le) }
            }
            10 => {
                let (z, s, o) = (b.get_reg(zf), b.get_reg(sf), b.get_reg(of));
                let nz = b.not(z);
                let ge = b.icmp(IntCC::Eq, s, o);
                b.and(nz, ge)
            }
            11 => b.get_reg(sf),
            12 => {
                let (z, s) = (b.get_reg(zf), b.get_reg(sf));
                let ns = b.not(s);
                let nz = b.not(z);
                b.and(nz, ns)
            }
            _ => {
                let (z, s) = (b.get_reg(zf), b.get_reg(sf));
                b.or(z, s)
            }
        }
    }

    /// An address: a register plus a displacement, sometimes with a scaled index.
    fn address(&mut self) -> Inst {
        let stack = self.rng.chance(if self.shape == Shape::Lifted { 60 } else { 30 });
        let base_reg = if stack { self.g.regs.sp } else { self.gpr() };
        let base = self.b.get_reg(base_reg);
        let disp = (self.rng.below(32) as u64 * 8).wrapping_sub(if stack { 0 } else { 64 });
        let disp = self.b.iconst(Ty::I64, disp);
        let mut addr = self.b.add(base, disp);
        if self.rng.chance(20) {
            let index_reg = self.gpr();
            let index = self.b.get_reg(index_reg);
            let scale = self.b.iconst(Ty::I64, self.rng.below(4) as u64);
            let scaled = self.b.shl(index, scale);
            addr = self.b.add(addr, scaled);
        }
        addr
    }

    fn machine_inst(&mut self) {
        let roll = self.rng.below(100);
        match self.shape {
            Shape::Lifted => match roll {
                0..=17 => self.mov(),
                18..=31 => self.load(),
                32..=41 => self.store(),
                42..=57 => self.alu(),
                58..=67 => self.compare(),
                68..=72 => self.setcc_or_cmov(),
                73..=76 => self.lea(),
                77..=80 => self.extend(),
                81..=84 => self.shift(),
                85..=88 => self.push_pop(),
                89..=92 => self.call(),
                93..=94 => self.magic_division(),
                95 => self.wide_division(),
                96 => self.float_op(),
                97 => self.vector_op(),
                98 => self.bit_op(),
                _ => self.multiply(),
            },
            Shape::Stress => match roll {
                0..=7 => self.mov(),
                8..=13 => self.load(),
                14..=19 => self.store(),
                20..=31 => self.alu(),
                32..=41 => self.compare(),
                42..=49 => self.setcc_or_cmov(),
                50..=53 => self.lea(),
                54..=58 => self.extend(),
                59..=64 => self.shift(),
                65..=66 => self.push_pop(),
                67..=70 => self.call(),
                71..=75 => self.magic_division(),
                76..=79 => self.wide_division(),
                80..=82 => self.float_op(),
                83..=86 => self.vector_op(),
                87..=89 => self.bit_op(),
                90..=92 => self.multiply(),
                93 => self.unknown_effect(),
                94 => self.intrinsic(),
                95 => self.undef(),
                96 => self.plain_division(),
                97 => self.carry_chain(),
                98 => self.division_pair(),
                _ => self.high_byte(),
            },
        }
    }

    fn mov(&mut self) {
        let bits = self.width();
        let value = self.operand(bits);
        let dst = self.gpr();
        self.write(dst, value);
    }

    fn load(&mut self) {
        let bits = self.width();
        let addr = self.address();
        let value = self.b.load(Self::ty(bits), addr);
        let dst = self.gpr();
        self.write(dst, value);
    }

    fn store(&mut self) {
        let bits = self.width();
        let value = self.operand(bits);
        let addr = self.address();
        self.b.store(addr, value);
    }

    fn alu(&mut self) {
        let bits = self.width();
        let dst = self.gpr();
        let a = self.read(dst, bits);
        let same = self.rng.chance(8);
        let b = if same { a } else { self.operand(bits) };
        let op = self.rng.pick(&[Op::Add, Op::Add, Op::Sub, Op::Sub, Op::And, Op::Or, Op::Xor, Op::Xor]);
        let result = self.b.binary(op, a, b);
        self.write(dst, result);
        if self.rng.chance(40) {
            match op {
                Op::Sub => self.flags_of_sub(a, b),
                Op::Add => {
                    let zero = self.b.iconst(Self::ty(bits), 0);
                    let zf = self.b.icmp(IntCC::Eq, result, zero);
                    self.b.set_reg(self.flag(0), zf);
                    let carry_in = self.b.iconst(Ty::I1, 0);
                    let cf = self.b.add_carry(a, b, carry_in);
                    self.b.set_reg(self.flag(1), cf);
                    let of = self.b.add_overflow(a, b, carry_in);
                    self.b.set_reg(self.flag(3), of);
                }
                _ => self.flags_of_result(result),
            }
        }
    }

    fn compare(&mut self) {
        let bits = self.width();
        let reg = self.gpr();
        let a = self.read(reg, bits);
        if self.rng.chance(25) {
            // test a, a / test a, b
            let b = if self.rng.chance(60) { a } else { self.operand(bits) };
            let masked = self.b.and(a, b);
            self.flags_of_result(masked);
        } else {
            let b = self.operand(bits);
            self.flags_of_sub(a, b);
        }
    }

    fn setcc_or_cmov(&mut self) {
        let cond = self.condition();
        let dst = self.gpr();
        if self.rng.chance(50) {
            let byte = self.b.zext(Ty::I8, cond);
            self.write(dst, byte);
        } else {
            let bits = self.rng.pick(&[32, 64]);
            let old = self.read(dst, bits);
            let new = self.operand(bits);
            let chosen = self.b.select(cond, new, old);
            self.write(dst, chosen);
        }
    }

    fn lea(&mut self) {
        let base_reg = self.gpr();
        let base = self.b.get_reg(base_reg);
        let index_reg = if self.rng.chance(40) { base_reg } else { self.gpr() };
        let index = self.b.get_reg(index_reg);
        let scale = self.b.iconst(Ty::I64, self.rng.below(4) as u64);
        let scaled = self.b.shl(index, scale);
        let mut value = self.b.add(base, scaled);
        if self.rng.chance(50) {
            let disp = self.imm(64);
            value = self.b.add(value, disp);
        }
        let dst = self.gpr();
        self.write(dst, value);
    }

    fn extend(&mut self) {
        let from = self.rng.pick(&[8, 16, 32]);
        let to = if from == 32 { 64 } else { self.rng.pick(&[32, 64]) };
        let src = self.gpr();
        let narrow = self.read(src, from);
        let wide = if self.rng.chance(50) {
            self.b.zext(Self::ty(to), narrow)
        } else {
            self.b.sext(Self::ty(to), narrow)
        };
        let dst = self.gpr();
        self.write(dst, wide);
    }

    fn shift(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let dst = self.gpr();
        let value = self.read(dst, bits);
        let op = self.rng.pick(&[Op::Shl, Op::LShr, Op::AShr, Op::Rol, Op::Ror]);
        let count = if self.rng.chance(70) {
            self.b.iconst(Ty::I8, self.rng.below(bits as usize + 2) as u64)
        } else {
            let reg = self.gpr();
            let raw = self.read(reg, 8);
            let mask = self.b.iconst(Ty::I8, u64::from(bits) - 1);
            self.b.and(raw, mask)
        };
        let result = self.b.binary(op, value, count);
        self.write(dst, result);
        if self.rng.chance(20) {
            self.flags_of_result(result);
        }
    }

    fn push_pop(&mut self) {
        let sp_reg = self.g.regs.sp;
        let sp = self.b.get_reg(sp_reg);
        let eight = self.b.iconst(Ty::I64, 8);
        if self.rng.chance(50) {
            let lower = self.b.sub(sp, eight);
            self.b.set_reg(sp_reg, lower);
            let reg = self.gpr();
            let value = self.b.get_reg(reg);
            let addr = self.b.get_reg(sp_reg);
            self.b.store(addr, value);
        } else {
            let value = self.b.load(Ty::I64, sp);
            let reg = self.gpr();
            self.b.set_reg(reg, value);
            let sp = self.b.get_reg(sp_reg);
            let higher = self.b.add(sp, eight);
            self.b.set_reg(sp_reg, higher);
        }
    }

    fn call(&mut self) {
        let direct = self.rng.chance(75);
        let address = 0x50_0000 + self.rng.below(64) as u64 * 0x40;
        let target = if direct {
            self.b.iconst(Ty::I64, address)
        } else {
            let reg = self.gpr();
            self.b.get_reg(reg)
        };
        let noreturn = self.shape == Shape::Stress && self.rng.chance(6);
        // Mostly the ABI's defaults; sometimes what a callee summary would say: each volatile
        // register written, clobbered or preserved; sometimes everything written.
        let (mut writes, mut clobbers) = self.g.abi.call_site_sets();
        match self.rng.below(10) {
            0 | 1 => {
                let volatile = self.g.abi.call_clobbers;
                (writes, clobbers) = (RegSet::EMPTY, RegSet::EMPTY);
                for reg in volatile.iter() {
                    match self.rng.below(3) {
                        0 => writes.insert(reg),
                        1 => clobbers.insert(reg),
                        _ => false,
                    };
                }
            }
            2 => (writes, clobbers) = (self.g.abi.call_clobbers, RegSet::EMPTY),
            _ => {}
        }
        let site = SiteData::call(direct.then_some(Va(address)), noreturn, writes).with_clobbers(clobbers);
        let mut site = site;
        if self.rng.chance(15) {
            site.mem = self.rng.pick(&[MemEffect::None, MemEffect::Read]);
        }
        self.b.call(target, site, &self.g.call_reads, &[]);
        if noreturn {
            self.b.unreachable();
        }
    }

    fn unknown_effect(&mut self) {
        let mut reads = Vec::new();
        let mut writes = RegSet::EMPTY;
        for _ in 0..self.rng.below(4) {
            reads.push(self.gpr());
        }
        for _ in 0..self.rng.below(4) {
            let which = self.rng.below(4);
            let reg = if self.rng.chance(30) { self.flag(which) } else { self.gpr() };
            writes.insert(reg);
        }
        let mut clobbers = RegSet::EMPTY;
        if self.rng.chance(30) {
            for _ in 0..1 + self.rng.below(3) {
                let which = self.rng.below(4);
                clobbers.insert(if self.rng.chance(50) { self.flag(which) } else { self.gpr() });
            }
        }
        let mem = self.rng.pick(&[MemEffect::None, MemEffect::Read, MemEffect::ReadWrite]);
        let reason = self.rng.pick(&[UnknownReason::Unlifted, UnknownReason::Syscall]);
        let site = SiteData::unknown(reason, mem, writes).with_clobbers(clobbers);
        self.b.unknown(site, &reads, &[]);
    }

    fn intrinsic(&mut self) {
        let isa = self.g.isa;
        if isa.intrinsics.is_empty() {
            return self.mov();
        }
        let id = self.rng.below(isa.intrinsics.len());
        let desc = &isa.intrinsics[id];
        let mut args = Vec::with_capacity(desc.params.len());
        for &ty in desc.params {
            let reg = self.gpr();
            let value = self.b.get_reg(reg);
            args.push(match ty.bits() {
                64 => value,
                bits if bits < 64 => self.b.trunc(ty, value),
                _ => self.b.zext(ty, value),
            });
        }
        let call = self.b.intrinsic(id as u32, &args);
        // Projections directly follow their instruction; the register writes come after all of them.
        let results: Vec<Inst> =
            (0..desc.results.len()).map(|index| self.b.result(call, index as u32)).collect();
        for (result, &ty) in results.into_iter().zip(desc.results) {
            if self.rng.chance(70) && ty.bits() <= 64 {
                let dst = self.gpr();
                let wide = if ty.bits() < 64 { self.b.zext(Ty::I64, result) } else { result };
                self.b.set_reg(dst, wide);
            }
        }
    }

    fn undef(&mut self) {
        if self.rng.chance(20) {
            // What a clobbering call leaves, written explicitly (usually into its own register).
            let reg = self.gpr();
            let value = self.b.clobbered(reg);
            let dst = if self.rng.chance(80) { reg } else { self.gpr() };
            self.b.set_reg(dst, value);
        } else if self.rng.chance(50) {
            let value = self.b.undef(Ty::I1, UndefReason::Flag);
            let which = self.rng.below(4);
            self.b.set_reg(self.flag(which), value);
        } else {
            let value = self.b.undef(Ty::I64, UndefReason::Value);
            let dst = self.gpr();
            self.b.set_reg(dst, value);
        }
    }

    /// A division whose divisor may be zero or minus one: it must stay where it is.
    fn plain_division(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let (a_reg, dst) = (self.gpr(), self.gpr());
        let a = self.read(a_reg, bits);
        let b = self.operand(bits);
        let op = self.rng.pick(&[Op::UDiv, Op::SDiv, Op::URem, Op::SRem]);
        let result = if self.rng.chance(30) {
            // At double width on extended operands, without an overflow check: for a signed
            // division this differs from the narrow one on MIN / -1.
            let wide = Self::ty(bits * 2);
            let signed = matches!(op, Op::SDiv | Op::SRem) != self.rng.chance(10);
            let (wide_a, wide_b) = if signed {
                (self.b.sext(wide, a), self.b.sext(wide, b))
            } else {
                (self.b.zext(wide, a), self.b.zext(wide, b))
            };
            let wide_result = self.b.binary(op, wide_a, wide_b);
            self.b.trunc(Self::ty(bits), wide_result)
        } else {
            self.b.binary(op, a, b)
        };
        if self.rng.chance(80) {
            self.write(dst, result);
        }
    }

    /// A quotient and a remainder of the same operands, in either order, sometimes with a store
    /// between them and sometimes with one of the two results unused.
    fn division_pair(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let (a_reg, b_reg) = (self.gpr(), self.gpr());
        let a = self.read(a_reg, bits);
        let b = if self.rng.chance(25) { self.imm(bits) } else { self.read(b_reg, bits) };
        let (div, rem) = if self.rng.chance(50) { (Op::UDiv, Op::URem) } else { (Op::SDiv, Op::SRem) };
        let (first_op, second_op) = if self.rng.chance(50) { (div, rem) } else { (rem, div) };
        let first = self.b.binary(first_op, a, b);
        if self.rng.chance(40) {
            let addr = self.address();
            self.b.store(addr, a);
        }
        let second = self.b.binary(second_op, a, b);
        let (first_dst, second_dst) = (self.gpr(), self.gpr());
        if self.rng.chance(60) {
            self.write(first_dst, first);
        }
        if self.rng.chance(60) {
            self.write(second_dst, second);
        }
    }

    /// The x86 `div`/`idiv` shape: a double-width dividend from two registers, a double-width
    /// division, a trap when the quotient does not fit, and the two halves written back.
    fn wide_division(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let (narrow, wide) = (Self::ty(bits), Self::ty(bits * 2));
        let signed = self.rng.chance(50);
        let (lo_reg, hi_reg) = (self.g.regs.gprs[0], self.g.regs.gprs[2]);
        // Usually prepare the high half the way compilers do (cqo / xor edx, edx).
        if self.rng.chance(75) {
            let lo = self.read(lo_reg, bits);
            let hi = if signed {
                let count = self.b.iconst(Ty::I8, u64::from(bits) - 1);
                self.b.ashr(lo, count)
            } else {
                self.b.iconst(narrow, 0)
            };
            self.write(hi_reg, hi);
            self.next_va();
        }
        let divisor_reg = self.gpr();
        let divisor = if self.rng.chance(20) { self.imm(bits) } else { self.read(divisor_reg, bits) };
        let hi = self.read(hi_reg, bits);
        let lo = self.read(lo_reg, bits);
        let dividend = self.b.concat(hi, lo);
        let (div, rem, wide_divisor) = if signed {
            (Op::SDiv, Op::SRem, self.b.sext(wide, divisor))
        } else {
            (Op::UDiv, Op::URem, self.b.zext(wide, divisor))
        };
        let rem_first = self.rng.chance(30);
        let early_rem = rem_first.then(|| self.b.binary(rem, dividend, wide_divisor));
        let quotient = self.b.binary(div, dividend, wide_divisor);
        let overflow = if signed {
            let low = self.b.trunc(narrow, quotient);
            let back = self.b.sext(wide, low);
            self.b.icmp(IntCC::Ne, back, quotient)
        } else {
            let high = self.b.extract(narrow, quotient, bits);
            let zero = self.b.iconst(narrow, 0);
            self.b.icmp(IntCC::Ne, high, zero)
        };
        self.b.trap_if(overflow, TrapKind::DivideError);
        let remainder = early_rem.unwrap_or_else(|| self.b.binary(rem, dividend, wide_divisor));
        let q = self.b.trunc(narrow, quotient);
        let r = self.b.trunc(narrow, remainder);
        self.write(lo_reg, q);
        self.write(hi_reg, r);
    }

    /// Division (and sometimes remainder) by a constant the way compilers emit it: a multiply
    /// high by a magic number, shifts and fix-ups. One time in eight the magic number is wrong.
    fn magic_division(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let ty = Self::ty(bits);
        let signed = self.rng.chance(50);
        let d = match self.rng.below(4) {
            0 => self.rng.pick(&[3u64, 5, 6, 7, 9, 10, 12, 100, 1000]),
            1 => 2 + self.rng.below(60) as u64,
            2 => 2 + self.rng.next_u64() % 100_000,
            _ => (2 + self.rng.next_u64() % ((1 << (bits - 2)) - 2)).max(2),
        };
        let wrong = self.rng.chance(12);
        let src = self.gpr();
        let x = self.read(src, bits);
        let count = |b: &mut Builder<'_>, n: u32| b.iconst(Ty::I8, u64::from(n));
        let quotient = if signed {
            let (mut m, s) = signed_magic(d, bits);
            if wrong {
                m ^= 1 << self.rng.below(bits as usize - 1);
            }
            let negative = m >> (bits - 1) != 0;
            let via_wide = bits == 32 && !negative && self.rng.chance(50);
            let high = if via_wide {
                let wide_x = self.b.sext(Ty::I64, x);
                let magic = self.b.iconst(Ty::I64, m as u64);
                let product = self.b.mul(wide_x, magic);
                let shift = count(&mut self.b, 32 + s);
                let shifted = self.b.ashr(product, shift);
                self.b.trunc(ty, shifted)
            } else {
                let magic = self.b.iconst(ty, m as u64);
                let mut high = self.b.mulhis(x, magic);
                if negative {
                    high = self.b.add(high, x);
                }
                if s > 0 {
                    let shift = count(&mut self.b, s);
                    high = self.b.ashr(high, shift);
                }
                high
            };
            let top = count(&mut self.b, bits - 1);
            match self.rng.below(3) {
                0 => {
                    let sign = self.b.ashr(x, top);
                    self.b.sub(high, sign)
                }
                1 => {
                    let sign = self.b.lshr(x, top);
                    self.b.add(high, sign)
                }
                _ => {
                    let sign = self.b.lshr(high, top);
                    self.b.add(high, sign)
                }
            }
        } else {
            let (mut m, s) = unsigned_magic(d, bits);
            if wrong {
                m ^= 1 << self.rng.below(bits as usize);
            }
            if m >> bits == 0 {
                if bits == 32 && self.rng.chance(50) {
                    let wide_x = self.b.zext(Ty::I64, x);
                    let magic = self.b.iconst(Ty::I64, m as u64);
                    let product = self.b.mul(wide_x, magic);
                    let shift = count(&mut self.b, 32 + s);
                    let shifted = self.b.lshr(product, shift);
                    self.b.trunc(ty, shifted)
                } else {
                    let magic = self.b.iconst(ty, m as u64);
                    let high = self.b.mulhiu(x, magic);
                    let shift = count(&mut self.b, s);
                    self.b.lshr(high, shift)
                }
            } else {
                // The multiplier needs one bit more than the register: the add-back sequence.
                let magic = self.b.iconst(ty, m as u64);
                let high = self.b.mulhiu(x, magic);
                let diff = self.b.sub(x, high);
                let one = count(&mut self.b, 1);
                let half = self.b.lshr(diff, one);
                let sum = self.b.add(half, high);
                let shift = count(&mut self.b, s.saturating_sub(1));
                self.b.lshr(sum, shift)
            }
        };
        let result = if self.rng.chance(35) {
            let divisor = self.b.iconst(ty, d);
            let back = self.b.mul(quotient, divisor);
            self.b.sub(x, back)
        } else {
            quotient
        };
        let dst = self.gpr();
        self.write(dst, result);
    }

    fn multiply(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let (a_reg, dst) = (self.gpr(), self.gpr());
        let a = self.read(a_reg, bits);
        let b = self.operand(bits);
        let op = self.rng.pick(&[Op::Mul, Op::Mul, Op::MulHiU, Op::MulHiS]);
        let result = self.b.binary(op, a, b);
        self.write(dst, result);
    }

    fn carry_chain(&mut self) {
        // add / adc, or sub / sbb, over two registers.
        let (lo_reg, hi_reg) = (self.gpr(), self.gpr());
        let a = self.b.get_reg(lo_reg);
        let b = self.operand(64);
        let add = self.rng.chance(50);
        let no_carry = self.b.iconst(Ty::I1, 0);
        let (low, carry) = if add {
            (self.b.add(a, b), self.b.add_carry(a, b, no_carry))
        } else {
            (self.b.sub(a, b), self.b.sub_borrow(a, b, no_carry))
        };
        self.b.set_reg(lo_reg, low);
        self.b.set_reg(self.flag(1), carry);
        self.next_va();
        let c = self.b.get_reg(hi_reg);
        let d = self.operand(64);
        let carry_in = self.b.get_reg(self.flag(1));
        let wide_carry = self.b.zext(Ty::I64, carry_in);
        let (high, carry_out) = if add {
            let partial = self.b.add(c, d);
            (self.b.add(partial, wide_carry), self.b.add_carry(c, d, carry_in))
        } else {
            let partial = self.b.sub(c, d);
            (self.b.sub(partial, wide_carry), self.b.sub_borrow(c, d, carry_in))
        };
        self.b.set_reg(hi_reg, high);
        self.b.set_reg(self.flag(1), carry_out);
    }

    /// Reads or writes bits 8..16 of a register (x86 `ah`).
    fn high_byte(&mut self) {
        let (src, dst) = (self.gpr(), self.gpr());
        let root = self.b.get_reg(src);
        let high = self.b.extract(Ty::I8, root, 8);
        let value = if self.rng.chance(50) {
            let other = self.operand(8);
            self.b.add(high, other)
        } else {
            high
        };
        if self.rng.chance(50) {
            let old = self.b.get_reg(dst);
            let merged = self.b.insert(old, value, 8);
            self.b.set_reg(dst, merged);
        } else {
            self.write(dst, value);
        }
    }

    fn bit_op(&mut self) {
        let bits = self.rng.pick(&[32, 64]);
        let (src, dst) = (self.gpr(), self.gpr());
        let value = self.read(src, bits);
        let op = self.rng.pick(&[Op::Clz, Op::Ctz, Op::Popcnt, Op::Bswap, Op::Not, Op::Neg]);
        let result = self.b.unary(op, value);
        self.write(dst, result);
        if op == Op::Neg && self.rng.chance(50) {
            let zero = self.b.iconst(Self::ty(bits), 0);
            self.flags_of_sub(zero, value);
        }
    }

    /// A scalar float operation on the low lane of vector registers, or a compare into flags.
    fn float_op(&mut self) {
        let vecs = &self.g.regs.vecs;
        if vecs.is_empty() {
            return self.alu();
        }
        let bits = self.rng.pick(&[32, 64]);
        let ty = Self::ty(bits);
        let (a_reg, b_reg) = (vecs[self.rng.below(vecs.len())], vecs[self.rng.below(vecs.len())]);
        let a_root = self.b.get_reg(a_reg);
        let a = self.b.trunc(ty, a_root);
        let b_root = self.b.get_reg(b_reg);
        let b = self.b.trunc(ty, b_root);
        match self.rng.below(6) {
            0 | 1 => {
                // ucomis: ZF = unordered or equal, CF = unordered or less, "PF" = unordered.
                let zf = self.b.fcmp(FloatCC::Ueq, a, b);
                self.b.set_reg(self.flag(0), zf);
                let cf = self.b.fcmp(FloatCC::Ult, a, b);
                self.b.set_reg(self.flag(1), cf);
                let pf = self.b.fcmp(FloatCC::Uno, a, b);
                self.b.set_reg(self.flag(2), pf);
                let clear = self.b.iconst(Ty::I1, 0);
                self.b.set_reg(self.flag(3), clear);
            }
            2 => {
                let dst = self.gpr();
                let mode = FToIMode::new(RoundMode::TowardZero, false);
                let value = self.b.ftosi(mode, Ty::I32, a);
                self.write(dst, value);
            }
            3 => {
                let src = self.gpr();
                let int = self.read(src, 32);
                let value = self.b.sitof(ty, int);
                let merged = self.b.insert(a_root, value, 0);
                self.b.set_reg(a_reg, merged);
            }
            _ => {
                let value = match self.rng.below(5) {
                    0 => self.b.fadd(a, b),
                    1 => self.b.fsub(a, b),
                    2 => self.b.fmul(a, b),
                    3 => self.b.fdiv(a, b),
                    _ => self.b.fmin(MinMaxKind::X86, a, b),
                };
                let merged = self.b.insert(a_root, value, 0);
                self.b.set_reg(a_reg, merged);
            }
        }
    }

    fn vector_op(&mut self) {
        let vecs = &self.g.regs.vecs;
        if vecs.is_empty() {
            return self.alu();
        }
        let (a_reg, b_reg) = (vecs[self.rng.below(vecs.len())], vecs[self.rng.below(vecs.len())]);
        let a = self.b.get_reg(a_reg);
        let b = if self.rng.chance(15) { a } else { self.b.get_reg(b_reg) };
        let lane = self.rng.pick(&[Lane::X8, Lane::X16, Lane::X32, Lane::X64]);
        let result = match self.rng.below(8) {
            0 => self.b.vbinary(Op::Add, lane, a, b),
            1 => self.b.vbinary(Op::Sub, lane, a, b),
            2 => self.b.xor(a, b),
            3 => self.b.and(a, b),
            4 => self.b.vbinary_kind(Op::ICmp, IntCC::Eq as u8, lane, a, b),
            5 => {
                self.b.shuffle(Lane::X32, a, b, &[self.rng.below(8) as u8, 1, 0xff, self.rng.below(8) as u8])
            }
            6 => {
                // movd / movq from a general register: the upper lanes are zeroed.
                let src = self.gpr();
                let value = self.b.get_reg(src);
                self.b.zext(Ty::I128, value)
            }
            _ => {
                // pextrq-like: a lane goes to a general register.
                let value = self.b.extract(Ty::I64, a, 64 * self.rng.below(2) as u32);
                let dst = self.gpr();
                self.b.set_reg(dst, value);
                return;
            }
        };
        self.b.set_reg(a_reg, result);
    }

    fn planned_terminator(&mut self, blocks: &[Block], plan: &Plan) {
        match plan {
            Plan::Jump(target) => {
                self.b.jump(blocks[*target]);
            }
            Plan::Branch(taken, other) => {
                let cond = self.condition();
                self.b.branch(cond, blocks[*taken], blocks[*other]);
            }
            Plan::Switch(targets, default) => {
                let reg = self.gpr();
                let selector = self.read(reg, 32);
                let table: Vec<(u64, Block)> =
                    targets.iter().enumerate().map(|(case, &target)| (case as u64, blocks[target])).collect();
                self.b.switch(selector, &table, blocks[*default]);
            }
            Plan::Exit | Plan::Absorbed => self.exit(),
        }
    }

    /// An arbitrary terminator: mostly forward targets, a backward one now and then (to any
    /// block, which gives irreducible loops and jumps back to the entry), exits anywhere.
    fn terminator(&mut self, blocks: &[Block], index: usize) {
        let count = blocks.len();
        let next = blocks[(index + 1) % count];
        let last = index + 1 == count;
        let target = |rng: &mut Rng| {
            if index + 1 < count && !rng.chance(18) {
                blocks[index + 1 + rng.below((count - index - 1).min(6))]
            } else {
                blocks[rng.below(count)]
            }
        };
        let roll = self.rng.below(100);
        if last || roll >= 88 {
            return self.exit();
        }
        match roll {
            0..=27 => {
                self.b.jump(next);
            }
            28..=39 => {
                let to = target(&mut self.rng);
                self.b.jump(to);
            }
            40..=81 => {
                let cond = self.condition();
                let taken = target(&mut self.rng);
                let other = if self.rng.chance(4) { taken } else { next };
                self.b.branch(cond, taken, other);
            }
            _ => {
                let reg = self.gpr();
                let selector = self.read(reg, 32);
                let cases = 1 + self.rng.below(5) as u64;
                let table: Vec<(u64, Block)> = (0..cases).map(|case| (case, target(&mut self.rng))).collect();
                self.b.switch(selector, &table, next);
            }
        }
    }

    fn exit(&mut self) {
        let roll = self.rng.below(if self.shape == Shape::Lifted { 80 } else { 100 });
        match roll {
            0..=79 => {
                // ret: the stack pointer moves past the return address.
                let sp_reg = self.g.regs.sp;
                let sp = self.b.get_reg(sp_reg);
                let size = self.b.iconst(Ty::I64, u64::from(self.g.abi.return_address_bytes));
                let after = self.b.add(sp, size);
                self.b.set_reg(sp_reg, after);
                self.b.ret(&self.g.return_reads, &[]);
            }
            80..=89 => {
                let address = 0x60_0000 + self.rng.below(16) as u64 * 0x100;
                let target = self.b.iconst(Ty::I64, address);
                self.b.tail_call(target, Some(Va(address)), &self.g.tail_reads, &[]);
            }
            90..=94 => {
                let reg = self.gpr();
                let target = self.b.get_reg(reg);
                let reads = self.g.regs.gprs.clone();
                self.b.indirect_jump(target, &reads, &[]);
            }
            _ => {
                self.b.trap(self.rng.pick(&[TrapKind::InvalidOpcode, TrapKind::Breakpoint]));
            }
        }
    }
}
