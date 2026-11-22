//! Random SSA functions for validity tests of the emitter.
//!
//! The control flow comes from the graph generators of `fd-structure` (structured programs,
//! arbitrary graphs); this module fills the blocks. Every block takes one parameter per
//! "variable" and every edge passes the current values, sometimes permuted, so the functions are
//! full of parallel copies, swaps and loop-carried values. Blocks compute nested expressions over
//! all widths, load and store through a few addresses (frame locations of mixed width among
//! them), call, run unknown effects and intrinsics, divide, and use values of the blocks that
//! dominate them.

use fd_ir::test_isa::{ABI, CF, CPUID, CRC32, ISA, R0, R1, R2, R3, R4, RDTSC, SP, V0, ZF};
use fd_ir::{
    Block, Builder, Cfg, DomTree, FToIMode, FloatCC, Form, Function, Inst, InstData, IntCC, Lane, MemEffect,
    Op, RegSet, RoundMode, SiteData, Sub, TrapKind, Ty, UndefReason, UnknownReason, Va,
};

pub use super::structure_generate::{Graph, Rng, Term};

#[derive(Clone, Copy, Debug)]
pub struct GenOptions {
    /// Loads, stores, calls, unknown effects, intrinsics, undefs.
    pub effects: bool,
    /// Divisions that may trap and `trapif`.
    pub traps: bool,
    /// 128-bit values.
    pub wide: bool,
    /// Lane-wise operations, shuffles and floats.
    pub vector: bool,
    /// Without `effects`: loads and stores, all through the base pointer `r2`.
    pub memory: bool,
    /// Without `effects`: returns `r0` and `r1`.
    pub two_results: bool,
    /// Widths C has no type for (9, 17, 33 bits).
    pub odd: bool,
    /// Deepest generated expression.
    pub depth: u32,
}

impl GenOptions {
    pub const FULL: GenOptions = GenOptions {
        effects: true,
        traps: true,
        wide: true,
        vector: true,
        memory: false,
        two_results: false,
        odd: true,
        depth: 3,
    };
    /// Integer computation only: no memory, no calls, nothing that traps.
    pub const PURE: GenOptions = GenOptions {
        effects: false,
        traps: false,
        wide: false,
        vector: false,
        memory: false,
        two_results: false,
        odd: false,
        depth: 4,
    };
    /// Scalar integers of every width, 128 bits and odd widths included, without effects:
    /// what the compiled-C test runs.
    pub const PURE_INT: GenOptions = GenOptions {
        effects: false,
        traps: false,
        wide: true,
        vector: false,
        memory: false,
        two_results: false,
        odd: true,
        depth: 4,
    };
    /// Scalar integers, loads and stores through `r2`, two results: what the compiled-C test
    /// runs with a buffer at `r2`.
    pub const MEMORY: GenOptions = GenOptions {
        effects: false,
        traps: false,
        wide: true,
        vector: false,
        memory: true,
        two_results: true,
        odd: true,
        depth: 3,
    };
    /// Scalar integers with memory, calls and traps: what the C syntax check compiles.
    pub const INT: GenOptions = GenOptions {
        effects: true,
        traps: true,
        wide: true,
        vector: false,
        memory: false,
        two_results: false,
        odd: true,
        depth: 3,
    };
}

struct Gen<'f> {
    b: Builder<'f>,
    rng: Rng,
    opts: GenOptions,
    var_tys: Vec<Ty>,
    /// Current value of each variable in the block being built.
    cur: Vec<Inst>,
    /// Values usable in the block being built: its own temporaries and what dominators export.
    pool: Vec<Inst>,
    entry_sp: Inst,
    base: Inst,
    saved: Inst,
    exports: Vec<Vec<Inst>>,
    effect_counter: u64,
    /// Decisions about chained calls and narrow-shaped arguments, drawn apart from `rng` so
    /// that the rest of each program stays what it was before they existed.
    chain_rng: Rng,
    /// A call result to pass to the call made right after it (once, so that it is inlined),
    /// and the pointer that call was given (it may write there).
    chained: Option<(Inst, Inst)>,
}

const INT_TYS: [Ty; 5] = [Ty::I64, Ty::I32, Ty::I8, Ty::I16, Ty::I1];

/// Builds an SSA function over the control flow of `graph`.
pub fn build_function(graph: &Graph, seed: u64, opts: &GenOptions) -> Function {
    // Dominators of the shape, so that blocks can use values of their dominators.
    let skeleton = graph.to_function();
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    cfg.compute(&skeleton);
    dom.compute(&skeleton, &cfg);

    let mut func = Function::new(&ISA);
    func.form = Form::Ssa;
    func.va = Va(0x40_0000 + (seed & 0xffff) * 16);
    let mut rng = Rng::new(seed ^ 0x5bd1_e995);
    let var_count = 2 + rng.below(5);
    let mut var_tys: Vec<Ty> = (0..var_count)
        .map(|index| match index {
            0 => Ty::I64,
            _ => INT_TYS[rng.below(INT_TYS.len())],
        })
        .collect();
    if opts.odd && rng.chance(30) {
        var_tys.push([Ty::bits_of(9), Ty::bits_of(17), Ty::bits_of(33)][rng.below(3)]);
    }
    if opts.wide && rng.chance(40) {
        var_tys.push(Ty::I128);
    }
    let mut b = Builder::new(&mut func);
    let blocks: Vec<Block> = graph.blocks.iter().map(|_| b.new_block()).collect();
    for &block in blocks.iter().skip(1) {
        for &ty in &var_tys {
            b.param(block, ty);
        }
    }
    b.switch_to(blocks[0]);
    b.set_va(Va(0x1000));
    let entry_sp = b.entry_reg(SP);
    let base = b.entry_reg(R2);
    let saved = b.entry_reg(R4);
    let mut generator = Gen {
        b,
        rng,
        opts: *opts,
        var_tys,
        cur: Vec::new(),
        pool: Vec::new(),
        entry_sp,
        base,
        saved,
        exports: vec![Vec::new(); graph.blocks.len()],
        effect_counter: 0,
        chain_rng: Rng::new(seed ^ 0xc4a1),
        chained: None,
    };
    let order: Vec<usize> = cfg.rpo().iter().map(|block| block.index()).collect();
    let unreachable: Vec<usize> =
        (0..graph.blocks.len()).filter(|&index| !cfg.is_reachable(Block::from_u32(index as u32))).collect();
    for &index in order.iter().chain(&unreachable) {
        let reachable = cfg.is_reachable(blocks[index]);
        generator.block(graph, &blocks, index, reachable, &dom);
    }
    func
}

impl Gen<'_> {
    fn block(&mut self, graph: &Graph, blocks: &[Block], index: usize, reachable: bool, dom: &DomTree) {
        let block = blocks[index];
        self.b.switch_to(block);
        self.b.set_va(Va(0x1000 + index as u64 * 0x40));
        self.pool.clear();
        if index == 0 {
            self.init_entry();
        } else {
            self.cur = self.b.func().block_params(block).collect();
        }
        if reachable {
            // Values of up to three dominators.
            let mut at = dom.idom(block);
            for _ in 0..3 {
                let Some(dominator) = at else { break };
                let exported = self.exports[dominator.index()].clone();
                self.pool.extend(exported);
                at = dom.idom(dominator);
            }
        }
        let own_start = self.b.func().num_insts();
        let statements = graph.blocks[index].stmts as usize + self.rng.below(4);
        for step in 0..statements {
            self.b.set_va(Va(0x1000 + index as u64 * 0x40 + step as u64 + 1));
            self.statement();
        }
        self.b.set_va(Va(0x1000 + index as u64 * 0x40 + 0x3f));
        self.terminator(graph, blocks, index);
        // Export some of what this block defined.
        let own_end = self.b.func().num_insts();
        let mut exported = Vec::new();
        for raw in own_start..own_end {
            let inst = Inst::from_u32(raw as u32);
            let func = self.b.func();
            let ty = func.ty(inst);
            if func.inst_block(inst) == Some(block)
                && !ty.is_void()
                && ty.bits() <= 128
                && self.rng.chance(25)
            {
                exported.push(inst);
            }
        }
        self.exports[index] = exported;
    }

    fn init_entry(&mut self) {
        self.cur.clear();
        let regs = [R1, R2, R3];
        for index in 0..self.var_tys.len() {
            let ty = self.var_tys[index];
            let reg = self.b.entry_reg(regs[index % regs.len()]);
            let value = if self.rng.chance(15) && ty.bits() <= 64 {
                let value = self.rng.next();
                self.b.iconst(ty, value)
            } else {
                self.convert(reg, ty)
            };
            self.cur.push(value);
        }
    }

    /// `value` (an integer of any width up to 128) as a value of type `ty`.
    fn convert(&mut self, value: Inst, ty: Ty) -> Inst {
        let from = self.b.ty(value);
        if from == ty {
            value
        } else if ty == Ty::I1 {
            let zero = self.zero(from);
            self.b.icmp(IntCC::Ne, value, zero)
        } else if from.bits() < ty.bits() {
            if self.rng.chance(50) { self.b.zext(ty, value) } else { self.b.sext(ty, value) }
        } else {
            self.b.trunc(ty, value)
        }
    }

    fn zero(&mut self, ty: Ty) -> Inst {
        self.constant(ty, 0)
    }

    fn constant(&mut self, ty: Ty, value: u64) -> Inst {
        if ty.bits() <= 64 {
            self.b.iconst(ty, value)
        } else {
            let wide =
                fd_ir::Value::from_u128(ty, u128::from(value) | (u128::from(value.rotate_left(17)) << 64));
            let wide = if self.rng.chance(50) { fd_ir::Value::new(ty, value) } else { wide };
            self.b.const_value(&wide)
        }
    }

    fn random_const(&mut self, ty: Ty) -> Inst {
        let raw = self.rng.next();
        let value = match self.rng.below(6) {
            0 => 0,
            1 => 1,
            2 => u64::MAX,
            3 => raw & 0xff,
            4 => 1u64 << (raw % 64),
            _ => raw,
        };
        self.constant(ty, value)
    }

    /// An existing value of type `ty`: a variable, a pooled value, or a constant.
    fn leaf(&mut self, ty: Ty) -> Inst {
        let roll = self.rng.below(100);
        if roll < 55 {
            let candidates: Vec<usize> = (0..self.cur.len()).filter(|&k| self.var_tys[k] == ty).collect();
            if !candidates.is_empty() {
                return self.cur[candidates[self.rng.below(candidates.len())]];
            }
        }
        if roll < 80 {
            let candidates: Vec<Inst> = self.pool.iter().copied().filter(|&v| self.b.ty(v) == ty).collect();
            if !candidates.is_empty() {
                return candidates[self.rng.below(candidates.len())];
            }
        }
        if roll < 90 || self.cur.is_empty() {
            return self.random_const(ty);
        }
        // A variable of another width, converted.
        let source = self.cur[self.rng.below(self.cur.len())];
        self.convert(source, ty)
    }

    fn keep(&mut self, value: Inst) -> Inst {
        if self.rng.chance(30) {
            self.pool.push(value);
        }
        value
    }

    /// A shift count for a value of `bits` bits: mostly in range in a way the printer can see.
    fn shift_count(&mut self, bits: u32, depth: u32) -> Inst {
        let count_ty = if self.rng.chance(60) { Ty::I8 } else { Ty::I64 };
        match self.rng.below(10) {
            0..=4 => {
                let count = self.rng.below(bits as usize) as u64;
                self.b.iconst(count_ty, count)
            }
            5..=7 if bits.is_power_of_two() => {
                let raw = self.value(count_ty, depth);
                let mask = self.b.iconst(count_ty, u64::from(bits) - 1);
                self.b.and(raw, mask)
            }
            _ => self.value(count_ty, depth),
        }
    }

    /// A value of type `ty` computed by a fresh expression of at most `depth` operations.
    fn value(&mut self, ty: Ty, depth: u32) -> Inst {
        if depth == 0 || self.rng.chance(25) {
            return self.leaf(ty);
        }
        let depth = depth - 1;
        let bits = ty.bits();
        let value = if bits == 1 {
            self.bool_value(depth)
        } else if bits == 128 {
            self.wide_value(depth)
        } else {
            self.int_value(ty, depth)
        };
        debug_assert_eq!(self.b.ty(value), ty);
        self.keep(value)
    }

    fn bool_value(&mut self, depth: u32) -> Inst {
        match self.rng.below(12) {
            0..=6 => {
                let ty = self.operand_ty();
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let cc = IntCC::ALL[self.rng.below(IntCC::ALL.len())];
                self.b.icmp(cc, a, c)
            }
            7 => {
                let (a, c) = (self.value(Ty::I1, depth), self.value(Ty::I1, depth));
                let op = [Op::And, Op::Or, Op::Xor, Op::Add, Op::Sub][self.rng.below(5)];
                self.b.binary(op, a, c)
            }
            8 => {
                let a = self.value(Ty::I1, depth);
                self.b.unary(Op::Not, a)
            }
            9 => {
                let ty = self.operand_ty();
                let ty = if ty.bits() < 8 { Ty::I8 } else { ty };
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let carry = self.value(Ty::I1, 0);
                let op = [Op::AddCarry, Op::AddOverflow, Op::SubBorrow, Op::SubOverflow][self.rng.below(4)];
                self.b.emit(InstData::ternary(op, Sub::NONE, Ty::I1, a, c, carry))
            }
            10 => {
                let ty = [Ty::I8, Ty::I32, Ty::I64][self.rng.below(3)];
                let a = self.value(ty, depth);
                self.b.parity(a)
            }
            _ => {
                let ty = self.operand_ty();
                let ty = if ty.bits() < 8 { Ty::I8 } else { ty };
                let a = self.value(ty, depth);
                let lo = self.rng.below(ty.bits() as usize) as u32;
                self.b.extract(Ty::I1, a, lo)
            }
        }
    }

    /// A type for the operands of a comparison.
    fn operand_ty(&mut self) -> Ty {
        let mut tys = vec![Ty::I64, Ty::I32, Ty::I8, Ty::I16, Ty::I1];
        if self.opts.odd {
            tys.extend([Ty::bits_of(9), Ty::bits_of(33)]);
        }
        tys[self.rng.below(tys.len())]
    }

    fn int_value(&mut self, ty: Ty, depth: u32) -> Inst {
        let bits = ty.bits();
        let standard = matches!(bits, 8 | 16 | 32 | 64);
        match self.rng.below(40) {
            0..=9 => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let op = [Op::Add, Op::Sub, Op::Mul, Op::And, Op::Or, Op::Xor][self.rng.below(6)];
                self.b.binary(op, a, c)
            }
            10..=13 => {
                let a = self.value(ty, depth);
                let count = self.shift_count(bits, depth);
                let op = [Op::Shl, Op::LShr, Op::AShr, Op::Rol, Op::Ror][self.rng.below(5)];
                self.b.binary(op, a, count)
            }
            14 | 15 => {
                let a = self.value(ty, depth);
                let op = [Op::Not, Op::Neg][self.rng.below(2)];
                self.b.unary(op, a)
            }
            16 => {
                let a = self.value(ty, depth);
                let mut ops = vec![Op::Clz, Op::Ctz, Op::Popcnt];
                if bits.is_multiple_of(8) && bits >= 16 {
                    ops.push(Op::Bswap);
                }
                self.b.unary(ops[self.rng.below(ops.len())], a)
            }
            17 | 18 => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let ops = [
                    Op::UMin,
                    Op::UMax,
                    Op::SMin,
                    Op::SMax,
                    Op::MulHiU,
                    Op::MulHiS,
                    Op::AddSatU,
                    Op::AddSatS,
                    Op::SubSatU,
                    Op::SubSatS,
                ];
                self.b.binary(ops[self.rng.below(ops.len())], a, c)
            }
            19..=21 => {
                let cond = self.value(Ty::I1, depth);
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                self.b.select(cond, a, c)
            }
            // Width changes.
            22..=25 => {
                let narrower: Vec<Ty> =
                    [Ty::I1, Ty::I8, Ty::I16, Ty::I32].into_iter().filter(|t| t.bits() < bits).collect();
                if narrower.is_empty() {
                    return self.leaf(ty);
                }
                let from = narrower[self.rng.below(narrower.len())];
                let a = self.value(from, depth);
                if self.rng.chance(50) { self.b.zext(ty, a) } else { self.b.sext(ty, a) }
            }
            26..=28 => {
                let mut wider: Vec<Ty> =
                    [Ty::I16, Ty::I32, Ty::I64].into_iter().filter(|t| t.bits() > bits).collect();
                if self.opts.wide {
                    wider.push(Ty::I128);
                }
                if wider.is_empty() {
                    return self.leaf(ty);
                }
                let from = wider[self.rng.below(wider.len())];
                let a = self.value(from, depth);
                match self.rng.below(4) {
                    0 | 1 => self.b.trunc(ty, a),
                    2 => {
                        let lo = self.rng.below((from.bits() - bits + 1) as usize) as u32;
                        self.b.extract(ty, a, lo)
                    }
                    _ => {
                        let op = [Op::TruncSatU, Op::TruncSatS, Op::TruncSatSU][self.rng.below(3)];
                        self.b.emit(InstData::unary(op, Sub::NONE, ty, a, 0))
                    }
                }
            }
            29 | 30 if bits >= 16 => {
                // insert / concat
                let part_ty = [Ty::I1, Ty::I8][self.rng.below(2)];
                if self.rng.chance(50) || !standard {
                    let (a, part) = (self.value(ty, depth), self.value(part_ty, depth));
                    let lo = self.rng.below((bits - part_ty.bits() + 1) as usize) as u32;
                    self.b.insert(a, part, lo)
                } else {
                    let half = Ty::bits_of(bits / 2);
                    let (high, low) = (self.value(half, depth), self.value(half, depth));
                    self.b.concat(high, low)
                }
            }
            31 if self.opts.traps => {
                let a = self.value(ty, depth);
                let raw = self.value(ty, depth);
                // Mostly a divisor that cannot be zero.
                let divisor = if self.rng.chance(85) {
                    let one = self.b.iconst(ty, 1);
                    self.b.or(raw, one)
                } else {
                    raw
                };
                let op = [Op::UDiv, Op::URem, Op::SDiv, Op::SRem][self.rng.below(4)];
                self.b.binary(op, a, divisor)
            }
            31 => {
                // A division that cannot trap: the divisor is in 1..=127.
                let a = self.value(ty, depth);
                let raw = self.value(ty, depth);
                let (mask, one) = (self.b.iconst(ty, 0x7e), self.b.iconst(ty, 1));
                let masked = self.b.and(raw, mask);
                let divisor = self.b.or(masked, one);
                let op = [Op::UDiv, Op::URem, Op::SDiv, Op::SRem][self.rng.below(4)];
                self.b.binary(op, a, divisor)
            }
            32 if self.opts.effects && bits == 32 => {
                let (a, c) = (self.value(Ty::I32, depth), self.value(Ty::I8, depth));
                let call = self.b.intrinsic(CRC32, &[a, c]);
                self.b.result(call, 0)
            }
            33 if (self.opts.effects || self.opts.memory) && bits.is_multiple_of(8) => {
                let addr = self.address(depth);
                self.b.load(ty, addr)
            }
            34 if self.opts.effects => self.b.undef(ty, UndefReason::Value),
            35 if self.opts.vector && matches!(bits, 32 | 64) => self.float_value(ty, depth),
            _ => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                self.b.binary(Op::Add, a, c)
            }
        }
    }

    fn float_value(&mut self, ty: Ty, depth: u32) -> Inst {
        let (a, c) = (self.value(ty, depth), self.value(ty, depth));
        match self.rng.below(7) {
            0 => self.b.binary(Op::FAdd, a, c),
            1 => self.b.binary(Op::FMul, a, c),
            2 => self.b.binary(Op::FDiv, a, c),
            3 => self.b.unary(Op::FSqrt, a),
            4 => {
                let other = if ty == Ty::I32 { Ty::I64 } else { Ty::I32 };
                let wide = self.b.emit(InstData::unary(Op::FConvert, Sub::NONE, other, a, 0));
                self.b.emit(InstData::unary(Op::FConvert, Sub::NONE, ty, wide, 0))
            }
            5 => {
                let int = self.b.ftosi(FToIMode::new(RoundMode::TowardZero, false), Ty::I32, a);
                self.b.emit(InstData::unary(Op::SIToF, Sub::NONE, ty, int, 0))
            }
            _ => {
                let less = self.b.fcmp(FloatCC::ALL[self.rng.below(FloatCC::ALL.len())], a, c);
                self.b.select(less, a, c)
            }
        }
    }

    fn wide_value(&mut self, depth: u32) -> Inst {
        let ty = Ty::I128;
        // The last three choices are lane-wise.
        let choices = if self.opts.vector { 9 } else { 6 };
        match self.rng.below(choices) {
            0 => {
                let (high, low) = (self.value(Ty::I64, depth), self.value(Ty::I64, depth));
                self.b.concat(high, low)
            }
            1 => {
                let a = self.value(Ty::I64, depth);
                self.b.zext(ty, a)
            }
            2 | 3 => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let op = [Op::Add, Op::Sub, Op::And, Op::Xor, Op::Mul][self.rng.below(5)];
                self.b.binary(op, a, c)
            }
            4 => {
                let a = self.value(ty, depth);
                let count = self.shift_count(128, depth);
                let op = [Op::Shl, Op::LShr, Op::AShr][self.rng.below(3)];
                self.b.binary(op, a, count)
            }
            5 => {
                let (a, part) = (self.value(ty, depth), self.value(Ty::I32, depth));
                self.b.insert(a, part, 32 * self.rng.below(4) as u32)
            }
            6 => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                let lane = [Lane::X8, Lane::X32, Lane::X64][self.rng.below(3)];
                let op = [Op::Add, Op::Sub, Op::UMin, Op::Xor][self.rng.below(4)];
                self.b.vbinary(op, lane, a, c)
            }
            7 => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                self.b.shuffle(Lane::X32, a, c, &[0, 5, 0xff, 2])
            }
            _ => {
                let (a, c) = (self.value(ty, depth), self.value(ty, depth));
                self.b.vbinary_kind(Op::ICmp, IntCC::Sgt as u8, Lane::X16, a, c)
            }
        }
    }

    /// One of a few addresses, so that loads meet stores: off a base pointer, or in the frame.
    fn address(&mut self, depth: u32) -> Inst {
        // Without other effects only addresses off the base pointer: a buffer the compiled-C
        // test owns.
        let choice = if self.opts.effects { self.rng.below(10) } else { [0, 1, 2, 3, 8][self.rng.below(5)] };
        match choice {
            0..=3 => {
                let offset = [0u64, 4, 8, 16, 1][self.rng.below(5)];
                let offset = self.b.iconst(Ty::I64, offset);
                self.b.add(self.base, offset)
            }
            4..=7 => {
                let offset = [-8i64, -12, -16, -24, -32, -10, 8, 16, 24][self.rng.below(9)];
                let offset = self.b.iconst(Ty::I64, offset as u64);
                self.b.add(self.entry_sp, offset)
            }
            8 => {
                let raw = self.value(Ty::I64, depth.min(1));
                let mask = self.b.iconst(Ty::I64, 0x18);
                let index = self.b.and(raw, mask);
                self.b.add(self.base, index)
            }
            _ => self.value(Ty::I64, depth.min(1)),
        }
    }

    fn random_var(&mut self, accept: impl Fn(Ty) -> bool) -> Option<usize> {
        let candidates: Vec<usize> = (0..self.cur.len()).filter(|&k| accept(self.var_tys[k])).collect();
        if candidates.is_empty() { None } else { Some(candidates[self.rng.below(candidates.len())]) }
    }

    fn assign(&mut self) {
        let k = self.rng.below(self.cur.len());
        let depth = self.rng.below(self.opts.depth as usize + 1) as u32;
        self.cur[k] = self.value(self.var_tys[k], depth);
    }

    fn statement(&mut self) {
        if !self.opts.effects {
            // Loads and stores only (`memory`): the choices 10..=14 below.
            let choice = if self.opts.memory { self.rng.below(15) } else { 0 };
            return match choice {
                10..=14 => self.memory_statement(choice),
                _ => self.assign(),
            };
        }
        match self.rng.below(24) {
            choice @ 10..=14 => self.memory_statement(choice),
            0..=9 => self.assign(),
            15..=17 => self.call(),
            18 => self.unknown(),
            19 => self.intrinsic(),
            20 if self.opts.traps => {
                // A check that rarely fires.
                let raw = self.value(Ty::I64, 1);
                let (mask, magic) = (self.b.iconst(Ty::I64, 0x3f), self.b.iconst(Ty::I64, 0x2a));
                let low = self.b.and(raw, mask);
                let cond = self.b.icmp(IntCC::Eq, low, magic);
                self.b.trap_if(cond, TrapKind::Overflow);
            }
            21 => {
                let k = self.rng.below(self.cur.len());
                let ty = self.var_tys[k];
                self.cur[k] = self.b.undef(ty, UndefReason::Flag);
            }
            _ => self.assign(),
        }
    }

    /// A store (`choice` 10..=12) or a load into a variable (13, 14).
    fn memory_statement(&mut self, choice: usize) {
        if choice <= 12 {
            let ty = [Ty::I8, Ty::I16, Ty::I32, Ty::I64, Ty::I64][self.rng.below(5)];
            let ty = if self.opts.wide && self.rng.chance(10) { Ty::I128 } else { ty };
            let addr = self.address(1);
            let value = self.value(ty, 2);
            self.b.store(addr, value);
        } else {
            let Some(k) = self.random_var(|ty| ty.bits().is_multiple_of(8)) else { return self.assign() };
            let addr = self.address(1);
            self.cur[k] = self.b.load(self.var_tys[k], addr);
        }
    }

    fn call_target(&mut self) -> (Inst, Option<Va>) {
        self.effect_counter += 1;
        if self.rng.chance(70) {
            let va = 0x40_1000 + self.effect_counter * 0x10;
            (self.b.iconst(Ty::I64, va), Some(Va(va)))
        } else {
            (self.value(Ty::I64, 1), None)
        }
    }

    fn snapshot(&mut self) -> [Inst; 4] {
        // A chained call's result next to a load in an argument that may be narrowed (with
        // nothing else in the call that C must order): the load must not come first.
        let chained = self.chained.take();
        let first = if chained.is_some() {
            self.leaf(Ty::I64)
        } else if self.rng.chance(25) {
            // The address of a frame location escapes.
            let offset = self.b.iconst(Ty::I64, (-16i64) as u64);
            self.b.add(self.entry_sp, offset)
        } else {
            self.value(Ty::I64, 2)
        };
        let mut second = if self.rng.chance(30) { self.base } else { self.value(Ty::I64, 1) };
        let mut third = self.value(Ty::I64, 1);
        if let Some((result, pointer)) = chained {
            // `f(.., *p, g(p))`: the load from what the call may have written comes first in
            // the order of the arguments, which is the order the AST check evaluates them in.
            second = self.narrow_shaped(Some(pointer));
            third = result;
        } else if self.chain_rng.chance(30) {
            third = self.narrow_shaped(None);
        }
        let delta = self.b.iconst(Ty::I64, (-40i64) as u64);
        let sp = self.b.add(self.entry_sp, delta);
        [first, second, third, sp]
    }

    /// An argument whose low 8, 16 or 32 bits are another value than itself, as a register
    /// written with `mov dl, 1` or `movzx`: a narrowed argument prints that value, which the
    /// call's snapshot does not hold. Here it is a load made just now (after any earlier call)
    /// from `addr`, or from a new address.
    fn narrow_shaped(&mut self, addr: Option<Inst>) -> Inst {
        let addr = addr.unwrap_or_else(|| self.address(1));
        let loaded = self.b.load(Ty::I64, addr);
        let ty = [Ty::I8, Ty::I16, Ty::I32][self.chain_rng.below(3)];
        let low = self.b.trunc(ty, loaded);
        if self.chain_rng.chance(50) {
            self.b.zext(Ty::I64, low)
        } else {
            let other = self.value(Ty::I64, 0);
            self.b.insert(other, low, 0)
        }
    }

    fn call(&mut self) {
        // Sometimes the result goes straight into the next call, which is made at once.
        if self.chained.is_none() && self.chain_rng.chance(25) {
            let (target, direct) = self.call_target();
            let mut snapshot = self.snapshot();
            snapshot[0] = self.address(1);
            let site = SiteData::call(direct, false, RegSet::from_regs(&[R0, R1, ZF, V0]));
            let call = self.b.call(target, site, &[R1, R2, R3, SP], &snapshot);
            self.chained = Some((self.b.call_def(call, R0), snapshot[0]));
        }
        let (target, direct) = self.call_target();
        let snapshot = self.snapshot();
        let writes = RegSet::from_regs(&[R0, R1, ZF, V0]);
        let mut site = SiteData::call(direct, false, writes);
        let clobbers = self.rng.chance(50);
        if clobbers {
            site = site.with_clobbers(RegSet::from_regs(&[R2, R3, CF]));
        }
        if self.rng.chance(15) {
            site.mem = MemEffect::Read;
        }
        let call = self.b.call(target, site, &[R1, R2, R3, SP], &snapshot);
        // Projections directly follow, in any order; some are used, some not.
        let result = self.rng.chance(75).then(|| self.b.call_def(call, R0));
        let flag = self.rng.chance(25).then(|| self.b.call_def(call, ZF));
        let vector = (self.opts.wide && self.rng.chance(25)).then(|| self.b.call_def(call, V0));
        if let (Some(result), Some(k)) = (result, self.random_var(|ty| ty == Ty::I64)) {
            if self.rng.chance(70) {
                self.cur[k] = result;
            } else {
                self.pool.push(result);
            }
        }
        if let (Some(flag), Some(k)) = (flag, self.random_var(|ty| ty == Ty::I1)) {
            self.cur[k] = flag;
        }
        if let (Some(vector), Some(k)) = (vector, self.random_var(|ty| ty == Ty::I128)) {
            self.cur[k] = vector;
        }
        // What the call left in a clobbered register (premise P1).
        if clobbers
            && self.rng.chance(40)
            && let Some(k) = self.random_var(|ty| ty == Ty::I64)
        {
            self.cur[k] = self.b.clobbered(R3);
        }
    }

    fn unknown(&mut self) {
        let read = self.value(Ty::I64, 1);
        let mem = [MemEffect::None, MemEffect::Read, MemEffect::ReadWrite][self.rng.below(3)];
        let site = SiteData::unknown(UnknownReason::Unlifted, mem, RegSet::from_regs(&[R3, CF]));
        let unknown = self.b.unknown(site, &[R2], &[read]);
        if self.rng.chance(60) {
            let value = self.b.effect_def(unknown, R3);
            if let Some(k) = self.random_var(|ty| ty == Ty::I64) {
                self.cur[k] = value;
            }
        }
        if self.rng.chance(40) {
            let flag = self.b.effect_def(unknown, CF);
            if let Some(k) = self.random_var(|ty| ty == Ty::I1) {
                self.cur[k] = flag;
            }
        }
    }

    fn intrinsic(&mut self) {
        if self.rng.chance(50) {
            let call = self.b.intrinsic(RDTSC, &[]);
            let value = self.b.result(call, 0);
            if let Some(k) = self.random_var(|ty| ty == Ty::I64) {
                self.cur[k] = value;
            }
        } else {
            let (a, c) = (self.value(Ty::I32, 1), self.value(Ty::I32, 1));
            let call = self.b.intrinsic(CPUID, &[a, c]);
            for index in 0..4 {
                if self.rng.chance(50) {
                    let value = self.b.result(call, index);
                    if let Some(k) = self.random_var(|ty| ty == Ty::I32) {
                        self.cur[k] = value;
                    } else {
                        self.pool.push(value);
                    }
                }
            }
        }
    }

    /// The arguments of an edge into `target`: the current values, sometimes permuted among
    /// variables of the same type, sometimes replaced by something else.
    fn edge_args(&mut self, target: usize) -> Vec<Inst> {
        if target == 0 {
            return Vec::new();
        }
        let mut args = self.cur.clone();
        for k in 0..args.len() {
            let roll = self.rng.below(100);
            if roll < 15 {
                // Swap with another variable of the same type.
                let ty = self.var_tys[k];
                if let Some(other) = self.random_var(|other| other == ty) {
                    args.swap(k, other);
                }
            } else if roll < 22 {
                args[k] = self.leaf(self.var_tys[k]);
            } else if roll < 30 {
                args[k] = self.value(self.var_tys[k], 1);
            }
        }
        args
    }

    fn exit(&mut self) {
        let result = if self.opts.effects && self.rng.chance(10) {
            // A function that returns nothing meaningful after a call.
            self.b.clobbered(R0)
        } else {
            self.value(Ty::I64, 1)
        };
        match self.rng.below(if self.opts.effects { 12 } else { 1 }) {
            0..=7 => {
                let saved = if self.rng.chance(50) { self.saved } else { self.value(Ty::I64, 0) };
                let delta = self.b.iconst(Ty::I64, 8);
                let sp = self.b.add(self.entry_sp, delta);
                if self.opts.effects {
                    self.b.ret(&[R0, R4, SP], &[result, saved, sp]);
                } else if self.opts.two_results {
                    let second = self.value(Ty::I64, 1);
                    self.b.ret(&[R0, R1], &[result, second]);
                } else {
                    self.b.ret(&[R0], &[result]);
                }
            }
            8 | 9 => {
                let (target, direct) = self.call_target();
                let snapshot = self.snapshot();
                self.b.tail_call(target, direct, &[R1, R2, R3, SP], &snapshot);
            }
            10 => {
                let target = self.value(Ty::I64, 1);
                self.b.indirect_jump(target, &[R0, SP], &[result, self.entry_sp]);
            }
            _ => {
                let (target, direct) = self.call_target();
                let snapshot = self.snapshot();
                let site = SiteData::call(direct, true, ABI.call_clobbers);
                self.b.call(target, site, &[R1, R2, R3, SP], &snapshot);
                self.b.unreachable();
            }
        }
    }

    fn terminator(&mut self, graph: &Graph, blocks: &[Block], index: usize) {
        match &graph.blocks[index].term {
            Term::Open | Term::Return => self.exit(),
            Term::Trap => {
                if self.opts.effects {
                    self.b.trap(TrapKind::InvalidOpcode);
                } else {
                    self.exit();
                }
            }
            Term::Jump(target) => {
                let args = self.edge_args(*target);
                self.b.jump_args(blocks[*target], &args);
            }
            Term::Branch(taken, not_taken) => {
                let cond = self.value(Ty::I1, 2);
                let args = self.edge_args(*taken);
                let other = self.edge_args(*not_taken);
                self.b.branch_args(cond, blocks[*taken], &args, blocks[*not_taken], &other);
            }
            Term::Switch(cases, default) => {
                let selector_ty = [Ty::I8, Ty::I32, Ty::I64][self.rng.below(3)];
                let raw = self.value(selector_ty, 1);
                let selector = if self.rng.chance(80) {
                    let mask = self.b.iconst(selector_ty, 7);
                    self.b.and(raw, mask)
                } else {
                    raw
                };
                // Case values: mostly the index, sometimes a "negative" value.
                let negative = self.rng.chance(20);
                let pairs: Vec<(u64, Block)> = cases
                    .iter()
                    .enumerate()
                    .map(|(value, &target)| {
                        let value = value as u64;
                        let value = if negative && value % 2 == 1 {
                            value.wrapping_neg() & low_mask(selector_ty)
                        } else {
                            value
                        };
                        (value, blocks[target])
                    })
                    .collect();
                let all_args: Vec<Vec<Inst>> =
                    cases.iter().chain([default]).map(|&target| self.edge_args(target)).collect();
                let term = self.b.switch(selector, &pairs, blocks[*default]);
                let edges: Vec<_> = self.b.func().succ_edges(term).collect();
                for (edge, args) in edges.into_iter().zip(all_args) {
                    for arg in args {
                        self.b.func_mut().edge_push_arg(edge, arg);
                    }
                }
            }
        }
    }
}

fn low_mask(ty: Ty) -> u64 {
    if ty.bits() >= 64 { u64::MAX } else { (1u64 << ty.bits()) - 1 }
}
