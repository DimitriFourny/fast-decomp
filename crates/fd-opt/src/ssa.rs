//! SSA construction: register form to SSA form, in place.
//!
//! The algorithm is Braun, Buchwald, Hack, Leißa, Mallon, Zwinkau, "Simple and Efficient
//! Construction of Static Single Assignment Form" (2013), adapted to a control-flow graph that is
//! complete before construction starts and to block parameters instead of phi functions.
//! `docs/internals/OPT.md` describes it; `docs/internals/IR.md` section 4 is the specification of the result.

use fd_ir::{Block, Cfg, Form, Function, Inst, InstData, Op, RegId, RegSet, SYNTHETIC, Sub, Ty};

use crate::params::{Forward, ParamScratch};

/// A definition-table entry: "the register is not defined in this block (so far)".
const NONE: u32 = u32::MAX;
/// A definition-table entry with this bit is a call or unknown effect that wrote the register
/// and whose projection has not been asked for yet; the low bits are the instruction.
const PENDING: u32 = 1 << 31;

/// A definition-table entry of a merge block whose predecessors are being read for the
/// register: reaching it again means the value flows around a loop.
const IN_PROGRESS: u32 = u32::MAX - 1;
/// A definition-table entry: a call or unknown effect clobbered the register, whose value is
/// then the function's one `undef.clobber` of it.
const CLOBBERED: u32 = u32::MAX - 2;

/// A merge block whose predecessors are being read for one register.
#[derive(Clone, Copy, Debug)]
struct Frame {
    block: Block,
    /// The parameter, once something needed it: a loop back to the block before every
    /// predecessor was read. Otherwise it is created only if the predecessors disagree.
    param: Inst,
    /// The next predecessor to read.
    next_pred: u32,
    /// Where this frame's values start in `incoming`, and the outer walk in `walk`.
    incoming_base: u32,
    walk_base: u32,
}

/// A parameter whose incoming values are still to be read from the predecessors.
#[derive(Clone, Copy, Debug)]
struct Incomplete {
    reg: RegId,
    param: Inst,
}

/// Reusable buffers of [`build_ssa`]. One per worker thread serves every function.
#[derive(Default, Debug)]
pub struct SsaScratch {
    cfg: Cfg,
    /// The reaching definition of each register at the end of each block (at the current point
    /// of the block being filled): `stride` entries per block, indexed by register id.
    defs: Vec<u32>,
    stride: usize,
    forward: Forward,
    /// Per block: incoming edges whose source block is not filled yet. Zero means *sealed*.
    unfilled: Vec<u32>,
    /// Per block: its parameters created while it was not sealed, as a list through `waiting`.
    waiting_head: Vec<u32>,
    waiting_tail: Vec<u32>,
    waiting: Vec<(Incomplete, u32)>,
    /// The single-predecessor blocks passed by the read in progress.
    walk: Vec<Block>,
    frames: Vec<Frame>,
    /// Values read from predecessors, a run per frame.
    incoming: Vec<Inst>,
    operands: Vec<Inst>,
    /// Per block: its last parameter.
    last_param: Vec<Inst>,
    /// Per block: its terminator is in `fixups`.
    terminator_listed: Vec<bool>,
    /// The registers some instruction of the function writes.
    written: RegSet,
    /// Per register nothing writes: its entry value, once read.
    entry_values: Vec<Inst>,
    /// Per register: its `undef.clobber`, once read.
    clobber_values: Vec<Inst>,
    /// For each instruction the construction created, in order: whether it is a parameter.
    is_param: Vec<bool>,
    dead: Vec<Inst>,
    params: ParamScratch,
    last_entry_reg: Option<Inst>,
    /// Instruction ids from here on were created by the construction (parameters, projections,
    /// entry values).
    created: u32,
    /// Instructions with a parameter as operand or edge argument: the only ones that can name
    /// a parameter removed after they were written.
    fixups: Vec<Inst>,
    /// Whether a parameter was removed after it may have been used as an operand.
    stale_operands: bool,
}

impl SsaScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes of heap memory currently reserved (for benchmarks).
    pub fn allocated_bytes(&self) -> usize {
        self.defs.capacity() * 4
            + (self.unfilled.capacity() + self.waiting_head.capacity() + self.waiting_tail.capacity()) * 4
            + self.waiting.capacity() * size_of::<(Incomplete, u32)>()
    }
}

/// Rewrites `func` from register form into SSA form (`docs/internals/IR.md` section 4).
///
/// `func` must be a register-form function the verifier accepts. Blocks that cannot be reached
/// from the entry are removed. A function that is already in SSA form is left alone.
pub fn build_ssa(func: &mut Function, scratch: &mut SsaScratch) {
    build_ssa_with(func, scratch, &[]);
}

/// [`build_ssa`] where each register of `entry_values` enters the function holding the given
/// value (`AbiDesc::entry_values`, a premise): reading it before any write reads that constant
/// instead of its `EntryReg`.
pub fn build_ssa_with(func: &mut Function, scratch: &mut SsaScratch, entry_values: &[(RegId, u64)]) {
    if func.form == Form::Ssa {
        return;
    }
    func.form = Form::Ssa;
    let Some(entry) = func.entry().expand() else { return };
    let mut build = Build { func, s: scratch, fixed: entry_values };
    let t = fd_core::phase!("ssa.prepare");
    build.prepare(entry);
    drop(t);
    let t = fd_core::phase!("ssa.fill");
    for i in 0..build.s.cfg.rpo().len() {
        let block = build.s.cfg.rpo()[i];
        build.fill(block);
    }
    drop(t);
    let _t = fd_core::phase!("ssa.finish");
    build.finish();
}

struct Build<'a> {
    func: &'a mut Function,
    s: &'a mut SsaScratch,
    /// `AbiDesc::entry_values`: registers whose entry value is a known constant.
    fixed: &'a [(RegId, u64)],
}

impl Build<'_> {
    /// Removes unreachable blocks, gives the entry a predecessor-free block and sizes the tables.
    fn prepare(&mut self, entry: Block) {
        self.s.cfg.compute(self.func);
        let mut changed = false;
        for index in 0..self.func.num_blocks() {
            let block = Block::from_u32(index as u32);
            if self.func.is_block_live(block) && !self.s.cfg.is_reachable(block) {
                self.func.remove_block(block);
                changed = true;
            }
        }
        if changed {
            self.s.cfg.compute(self.func);
        }
        if !self.s.cfg.preds(entry).is_empty() {
            // Entry values are defined in the entry block, which therefore cannot be a merge.
            let front = self.func.add_block();
            let edge = self.func.new_edge(entry, 0, &[]);
            self.func.push_inst(front, Function::jump_data(edge), SYNTHETIC);
            self.func.set_entry(front);
            self.s.cfg.compute(self.func);
        }

        let blocks = self.func.num_blocks();
        self.s.stride = self.func.isa().regs.len();
        let cells = blocks * self.s.stride;
        if self.s.defs.len() < cells {
            self.s.defs.resize(cells, NONE);
        }
        self.s.forward.reset(self.func.num_insts());
        self.s.unfilled.clear();
        self.s.unfilled.extend((0..blocks).map(|index| {
            let block = Block::from_u32(index as u32);
            if self.func.is_block_live(block) { self.s.cfg.preds(block).len() as u32 } else { 0 }
        }));
        self.s.waiting_head.clear();
        self.s.waiting_head.resize(blocks, NONE);
        self.s.waiting_tail.clear();
        self.s.waiting_tail.resize(blocks, NONE);
        self.s.waiting.clear();
        self.s.last_param.clear();
        self.s.last_param.resize(blocks, Inst::NONE);
        self.s.terminator_listed.clear();
        self.s.terminator_listed.resize(blocks, false);
        self.s.entry_values.clear();
        self.s.entry_values.resize(self.s.stride, Inst::NONE);
        self.s.clobber_values.clear();
        self.s.clobber_values.resize(self.s.stride, Inst::NONE);
        // A register no instruction writes has its entry value everywhere: reading it needs no
        // walk over the control-flow graph (callee-saved registers, unused vector registers).
        let mut written = RegSet::EMPTY;
        for i in 0..self.s.cfg.rpo().len() {
            for inst in self.func.block_insts(self.s.cfg.rpo()[i]) {
                let data = self.func.inst(inst);
                match data.op {
                    Op::SetReg => {
                        written.insert(data.reg());
                    }
                    Op::Call | Op::Unknown => {
                        let site = self.func.site(data.site());
                        written = written.union(site.writes).union(site.clobbers);
                    }
                    _ => {}
                }
            }
        }
        self.s.written = written;
        self.s.is_param.clear();
        self.s.last_entry_reg = None;
        self.s.created = self.func.num_insts() as u32;
        self.s.fixups.clear();
        self.s.params.begin();
        self.s.stale_operands = false;
        assert!(self.func.num_insts() < (PENDING as usize) / 2, "function too large for SSA construction");
    }

    #[inline]
    fn cell(&self, block: Block, reg: RegId) -> usize {
        assert!(reg.index() < self.s.stride, "register outside the ISA's table");
        block.index() * self.s.stride + reg.index()
    }

    fn reg_ty(&self, reg: RegId) -> Ty {
        self.func.isa().regs[reg.index()].ty()
    }

    /// Whether `value` is a parameter created by the construction.
    #[inline]
    fn is_param(is_param: &[bool], created: u32, value: Inst) -> bool {
        value.as_u32() >= created && is_param[(value.as_u32() - created) as usize]
    }

    /// Appends a parameter for `reg` to `block`.
    fn new_param(&mut self, block: Block, reg: RegId) -> Inst {
        let last = self.s.last_param[block.index()].expand();
        let param = self.func.add_param_after(block, self.reg_ty(reg), last);
        self.s.last_param[block.index()] = param;
        self.s.is_param.push(true);
        param
    }

    /// Removes a parameter no edge has an argument for yet; `value` stands for it from now on.
    fn drop_param(&mut self, block: Block, param: Inst, value: Inst) {
        if self.s.last_param[block.index()] == param {
            self.s.last_param[block.index()] = self.func.prev_inst(param).unwrap_or(Inst::NONE);
        }
        self.s.forward.set(param, value);
        self.func.remove_param(param);
        self.s.stale_operands = true;
    }

    /// Rewrites the instructions of `block`; afterwards its row holds the definitions at its end.
    fn fill(&mut self, block: Block) {
        let row = block.index() * self.s.stride;
        self.s.defs[row..row + self.s.stride].fill(NONE);
        let mut cursor = self.func.first_inst(block);
        while let Some(inst) = cursor {
            cursor = self.func.next_inst(inst);
            let data = *self.func.inst(inst);
            match data.op {
                Op::GetReg => {
                    let value = self.read(block, data.reg());
                    self.s.forward.set(inst, value);
                    self.func.remove(inst);
                }
                Op::SetReg => {
                    let value = self.s.forward.resolve_mut(self.func.args(inst)[0]);
                    let cell = self.cell(block, data.reg());
                    self.s.defs[cell] = value.as_u32();
                    self.func.remove(inst);
                }
                op if op.has_site() => self.site_inst(block, inst, data),
                _ => {
                    // Register form has no edge arguments: the operands are all there is.
                    let (forward, created, is_param) =
                        (&mut self.s.forward, self.s.created, &self.s.is_param);
                    let mut provisional = false;
                    for operand in self.func.args_mut(inst) {
                        *operand = forward.resolve_mut(*operand);
                        provisional |= Self::is_param(is_param, created, *operand);
                    }
                    if provisional {
                        self.s.fixups.push(inst);
                    }
                }
            }
        }
        // The successors have one more filled predecessor; the last one seals them. A sealed
        // block's waiting parameters are completed at once, in the order they were created and
        // before any other parameter can be added to the block: the arguments of an edge are
        // appended in the order of the target's parameters.
        for edge in self.func.block_succs(block) {
            let target = self.func.edge_target(edge);
            self.s.unfilled[target.index()] -= 1;
            if self.s.unfilled[target.index()] == 0 {
                let mut next = self.s.waiting_head[target.index()];
                while next != NONE {
                    let (Incomplete { reg, param }, after) = self.s.waiting[next as usize];
                    self.complete(target, reg, param);
                    next = after;
                }
            }
        }
    }

    /// Completes a parameter created while its block was not sealed: it gets its arguments, or
    /// goes away when it only receives one value (and itself).
    fn complete(&mut self, block: Block, reg: RegId, param: Inst) {
        let base = self.s.incoming.len();
        for i in 0..self.s.cfg.preds(block).len() {
            let pred = self.s.cfg.preds(block)[i];
            let value = self.read(pred, reg);
            self.s.incoming.push(value);
        }
        // The block's own row may still name the parameter; later reads resolve it.
        self.merge(block, reg, param, base);
    }

    /// Appends the snapshot of a site-carrying instruction to its operands and, for a call or
    /// unknown effect, makes it the (not yet materialised) definition of what it writes.
    fn site_inst(&mut self, block: Block, inst: Inst, data: InstData) {
        let site = data.site();
        let mut operands = core::mem::take(&mut self.s.operands);
        operands.clear();
        for i in 0..self.func.args(inst).len() {
            let value = self.func.args(inst)[i];
            operands.push(self.s.forward.resolve_mut(value));
        }
        for i in 0..self.func.site_reads(site).len() {
            let reg = self.func.site_reads(site)[i];
            operands.push(self.read(block, reg));
        }
        let rewritten = self.func.variadic(data.op, data.sub, data.ty, &operands, &[], data.aux());
        self.func.replace(inst, rewritten);
        if operands.iter().any(|&value| Self::is_param(&self.s.is_param, self.s.created, value)) {
            self.s.fixups.push(inst);
        }
        self.s.operands = operands;
        if matches!(data.op, Op::Call | Op::Unknown) {
            for reg in self.func.site(site).writes.iter() {
                let cell = self.cell(block, reg);
                self.s.defs[cell] = PENDING | inst.as_u32();
            }
            // No projection: every clobbering effect leaves the same value, so paths that both
            // clobbered a register agree at a merge.
            for reg in self.func.site(site).clobbers.iter() {
                let cell = self.cell(block, reg);
                self.s.defs[cell] = CLOBBERED;
            }
        }
    }

    /// The value of `reg` at the end of `block` (at the current point while `block` is filled).
    ///
    /// Not defined in the block, the value is that of the only predecessor, or the entry value,
    /// or, at a merge, what the predecessors agree on. Only when they disagree does the merge
    /// get a parameter; a loop back to a merge whose predecessors are still being read gets one
    /// at once (it may turn out to receive a single value and go away again). Merges nest, so
    /// the pending ones are kept on an explicit stack: control-flow graphs are deep.
    fn read(&mut self, block: Block, reg: RegId) -> Inst {
        debug_assert!(self.s.frames.is_empty() && self.s.walk.is_empty());
        if !self.s.written.contains(reg) {
            assert!(reg.index() < self.s.stride, "register outside the ISA's table");
            if self.s.entry_values[reg.index()].is_none() {
                self.s.entry_values[reg.index()] = self.entry_reg(self.func.entry(), reg);
            }
            return self.s.entry_values[reg.index()];
        }
        let mut at = block;
        let mut walk_base = 0;
        loop {
            // Find the value at `at`, walking up through blocks with one predecessor.
            let mut value = loop {
                let cell = self.cell(at, reg);
                let entry = self.s.defs[cell];
                if entry == IN_PROGRESS {
                    let param = match self.s.frames.iter().rposition(|frame| frame.block == at) {
                        Some(index) if self.s.frames[index].param.is_some() => self.s.frames[index].param,
                        Some(index) => {
                            let param = self.new_param(at, reg);
                            self.s.frames[index].param = param;
                            param
                        }
                        None => unreachable!("a block in progress has a frame"),
                    };
                    break param;
                }
                let found = if entry == CLOBBERED {
                    self.clobbered(reg)
                } else if entry != NONE {
                    if entry & PENDING != 0 {
                        self.projection(Inst::from_u32(entry & !PENDING), reg)
                    } else {
                        self.s.forward.resolve_mut(Inst::from_u32(entry))
                    }
                } else if self.s.unfilled[at.index()] != 0 {
                    // Not sealed: the value arrives through a parameter completed when it is.
                    let param = self.new_param(at, reg);
                    let node = self.s.waiting.len() as u32;
                    self.s.waiting.push((Incomplete { reg, param }, NONE));
                    match self.s.waiting_tail[at.index()] {
                        NONE => self.s.waiting_head[at.index()] = node,
                        tail => self.s.waiting[tail as usize].1 = node,
                    }
                    self.s.waiting_tail[at.index()] = node;
                    param
                } else {
                    let preds = self.s.cfg.preds(at);
                    match (preds.len(), preds.first().copied()) {
                        (0, _) | (_, None) => self.entry_reg(at, reg),
                        (1, Some(pred)) => {
                            self.s.walk.push(at);
                            at = pred;
                            continue;
                        }
                        (_, Some(pred)) => {
                            self.s.defs[cell] = IN_PROGRESS;
                            self.s.frames.push(Frame {
                                block: at,
                                param: Inst::NONE,
                                next_pred: 0,
                                incoming_base: self.s.incoming.len() as u32,
                                walk_base,
                            });
                            walk_base = self.s.walk.len() as u32;
                            at = pred;
                            continue;
                        }
                    }
                };
                self.s.defs[cell] = found.as_u32();
                break found;
            };
            // Hand the value to whoever asked: the blocks walked through remember it, then the
            // innermost merge takes it as the value of one predecessor.
            loop {
                for i in walk_base as usize..self.s.walk.len() {
                    let cell = self.cell(self.s.walk[i], reg);
                    self.s.defs[cell] = value.as_u32();
                }
                self.s.walk.truncate(walk_base as usize);
                let Some(frame) = self.s.frames.last_mut() else { return value };
                self.s.incoming.push(value);
                frame.next_pred += 1;
                if let Some(&pred) = self.s.cfg.preds(frame.block).get(frame.next_pred as usize) {
                    at = pred;
                    break;
                }
                let frame = *frame;
                self.s.frames.pop();
                value = self.merge(frame.block, reg, frame.param, frame.incoming_base as usize);
                let cell = self.cell(frame.block, reg);
                self.s.defs[cell] = value.as_u32();
                walk_base = frame.walk_base;
            }
        }
    }

    /// Decides what a merge block's register is, from the values of its predecessors in
    /// `incoming[base..]` (removed from there): the one value they agree on, or a parameter
    /// (`param` when it exists already) that receives them.
    fn merge(&mut self, block: Block, reg: RegId, param: Inst, base: usize) -> Inst {
        let mut same = Inst::NONE;
        let mut agree = true;
        for &value in &self.s.incoming[base..] {
            if value == param {
                continue; // the parameter itself, around a loop
            }
            if same.is_none() {
                same = value;
            } else if same != value {
                agree = false;
                break;
            }
        }
        let result = if agree && same.is_some() {
            if param.is_some() {
                self.drop_param(block, param, same);
            }
            same
        } else {
            let param = if param.is_some() { param } else { self.new_param(block, reg) };
            self.give_arguments(block, param, base);
            param
        };
        self.s.incoming.truncate(base);
        result
    }

    /// Appends `incoming[base..]` to the edges into `block` as the arguments of `param`.
    fn give_arguments(&mut self, block: Block, param: Inst, base: usize) {
        // What the parameter receives decides whether it can still turn out redundant: not
        // with two different values that are not parameters; otherwise only through a
        // parameter it receives.
        let (mut plain, mut several_plain, mut other_param) = (Inst::NONE, false, false);
        for i in 0..self.s.cfg.pred_edges(block).len() {
            let (edge, value) = (self.s.cfg.pred_edges(block)[i], self.s.incoming[base + i]);
            self.func.edge_push_arg(edge, value);
            if value == param {
                continue;
            }
            if Self::is_param(&self.s.is_param, self.s.created, value) {
                other_param = true;
            } else if plain.is_none() {
                plain = value;
            } else if plain != value {
                several_plain = true;
            }
        }
        if other_param {
            if !several_plain {
                self.s.params.add_candidate(param, &self.s.incoming[base..]);
            }
            for i in 0..self.s.cfg.preds(block).len() {
                let pred = self.s.cfg.preds(block)[i];
                if !core::mem::replace(&mut self.s.terminator_listed[pred.index()], true) {
                    self.s.fixups.extend(self.func.terminator(pred));
                }
            }
        }
    }

    /// Creates the `CallDef`/`EffectDef` of `reg` right after `effect`.
    fn projection(&mut self, effect: Inst, reg: RegId) -> Inst {
        let op = if self.func.op(effect) == Op::Call { Op::CallDef } else { Op::EffectDef };
        let data = InstData::unary(op, Sub::NONE, self.reg_ty(reg), effect, u32::from(reg.0));
        let projection = self.func.create_inst(data, self.func.inst_va(effect));
        self.func.insert_after(projection, effect);
        self.s.is_param.push(false);
        projection
    }

    /// The function's `undef.clobber reg`, created in the entry block when first asked for.
    fn clobbered(&mut self, reg: RegId) -> Inst {
        if self.s.clobber_values[reg.index()].is_none() {
            let data = InstData::clobbered(reg, self.reg_ty(reg));
            self.s.clobber_values[reg.index()] = self.entry_value(self.func.entry(), data);
        }
        self.s.clobber_values[reg.index()]
    }

    /// Creates `EntryReg reg` in the entry block, after the ones created before; for a register
    /// of `fixed`, the constant it enters with.
    fn entry_reg(&mut self, entry: Block, reg: RegId) -> Inst {
        let ty = self.reg_ty(reg);
        let data = match self.fixed.iter().find(|&&(fixed, _)| fixed == reg) {
            Some(&(_, value)) => InstData::konst(ty, value),
            None => InstData::nullary(Op::EntryReg, Sub::NONE, ty, u32::from(reg.0)),
        };
        self.entry_value(entry, data)
    }

    /// Creates a value without operands at the start of the entry block, after the ones created
    /// before (entry values and clobbered values).
    fn entry_value(&mut self, entry: Block, data: InstData) -> Inst {
        let inst = self.func.create_inst(data, SYNTHETIC);
        match (self.s.last_entry_reg, self.func.first_inst(entry)) {
            (Some(last), _) => self.func.insert_after(inst, last),
            (None, Some(first)) => self.func.insert_before(inst, first),
            (None, None) => self.func.append(entry, inst),
        }
        self.s.last_entry_reg = Some(inst);
        self.s.is_param.push(false);
        inst
    }

    /// Removes the parameters that became redundant after they were completed, then rewrites
    /// every operand that still names a removed parameter.
    fn finish(&mut self) {
        self.s.params.search_candidates(&mut self.s.forward);
        if !self.s.params.replaced().is_empty() {
            self.s.dead.clear();
            self.s.dead.extend(self.s.params.replaced().iter().map(|&(param, _)| param));
            self.s.params.remove_params(self.func, &self.s.cfg, &self.s.dead, |_, _| {});
            self.s.stale_operands = true;
        }
        if self.s.stale_operands {
            let forward = &self.s.forward;
            for &inst in &self.s.fixups {
                self.func.map_uses(inst, |value| forward.resolve(value));
            }
        }
    }
}
