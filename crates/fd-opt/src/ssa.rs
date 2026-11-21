//! SSA construction: register form to SSA form, in place.
//!
//! The algorithm is Braun, Buchwald, Hack, Leißa, Mallon, Zwinkau, "Simple and Efficient
//! Construction of Static Single Assignment Form" (2013), adapted to a control-flow graph that is
//! complete before construction starts and to block parameters instead of phi functions.
//! `docs/OPT.md` describes it; `docs/IR.md` section 4 is the specification of the result.

use std::collections::VecDeque;

use fd_ir::{Block, Cfg, Form, Function, Inst, InstData, Op, RegId, SYNTHETIC, Sub, Ty};

use crate::params::{Forward, ParamScratch};

/// A definition-table entry: "the register is not defined in this block (so far)".
const NONE: u32 = u32::MAX;
/// A definition-table entry with this bit is a call or unknown effect that wrote the register
/// and whose projection has not been asked for yet; the low bits are the instruction.
const PENDING: u32 = 1 << 31;

/// A parameter whose incoming values are still to be read from the predecessors.
#[derive(Clone, Copy, Debug)]
struct Incomplete {
    block: Block,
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
    /// Parameters of sealed blocks waiting for their arguments, completed first in, first out:
    /// the arguments of one edge are appended in the order the target's parameters were created.
    queue: VecDeque<Incomplete>,
    walk: Vec<Block>,
    operands: Vec<Inst>,
    dead: Vec<Inst>,
    params: ParamScratch,
    last_entry_reg: Option<Inst>,
    /// Instruction ids from here on were created by the construction (parameters, projections,
    /// entry values).
    created: u32,
    /// Instructions with an operand or edge argument created by the construction: the only
    /// ones that can name a parameter removed after they were written.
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
            + self.queue.capacity() * size_of::<Incomplete>()
    }
}

/// Rewrites `func` from register form into SSA form (`docs/IR.md` section 4).
///
/// `func` must be a register-form function the verifier accepts. Blocks that cannot be reached
/// from the entry are removed. A function that is already in SSA form is left alone.
pub fn build_ssa(func: &mut Function, scratch: &mut SsaScratch) {
    if func.form == Form::Ssa {
        return;
    }
    func.form = Form::Ssa;
    let Some(entry) = func.entry().expand() else { return };
    let mut build = Build { func, s: scratch };
    build.prepare(entry);
    for i in 0..build.s.cfg.rpo().len() {
        let block = build.s.cfg.rpo()[i];
        build.fill(block);
        build.complete_queued();
    }
    build.finish();
}

struct Build<'a> {
    func: &'a mut Function,
    s: &'a mut SsaScratch,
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
        self.s.queue.clear();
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
                    let (forward, created) = (&mut self.s.forward, self.s.created);
                    let mut provisional = false;
                    self.func.map_uses(inst, |value| {
                        let value = forward.resolve_mut(value);
                        provisional |= value.as_u32() >= created;
                        value
                    });
                    if provisional {
                        self.s.fixups.push(inst);
                    }
                }
            }
        }
        // The successors have one more filled predecessor; the last one seals them.
        for edge in self.func.block_succs(block) {
            let target = self.func.edge_target(edge);
            self.s.unfilled[target.index()] -= 1;
            if self.s.unfilled[target.index()] == 0 {
                let mut next = self.s.waiting_head[target.index()];
                while next != NONE {
                    let (incomplete, after) = self.s.waiting[next as usize];
                    self.s.queue.push_back(incomplete);
                    next = after;
                }
            }
        }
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
        if operands.iter().any(|value| value.as_u32() >= self.s.created) {
            self.s.fixups.push(inst);
        }
        self.s.operands = operands;
        if matches!(data.op, Op::Call | Op::Unknown) {
            for reg in self.func.site(site).writes.iter() {
                let cell = self.cell(block, reg);
                self.s.defs[cell] = PENDING | inst.as_u32();
            }
        }
    }

    /// The value of `reg` at the end of `block` (at the current point while `block` is filled).
    fn read(&mut self, block: Block, reg: RegId) -> Inst {
        self.s.walk.clear();
        let mut at = block;
        let value = loop {
            let cell = self.cell(at, reg);
            let entry = self.s.defs[cell];
            if entry != NONE {
                break if entry & PENDING != 0 {
                    self.projection(Inst::from_u32(entry & !PENDING), reg)
                } else {
                    self.s.forward.resolve_mut(Inst::from_u32(entry))
                };
            }
            if self.s.unfilled[at.index()] != 0 {
                // Not sealed: the value arrives through a parameter completed when it is.
                let param = self.func.add_param(at, self.reg_ty(reg));
                let node = self.s.waiting.len() as u32;
                self.s.waiting.push((Incomplete { block: at, reg, param }, NONE));
                match self.s.waiting_tail[at.index()] {
                    NONE => self.s.waiting_head[at.index()] = node,
                    tail => self.s.waiting[tail as usize].1 = node,
                }
                self.s.waiting_tail[at.index()] = node;
                break param;
            }
            let preds = self.s.cfg.preds(at);
            match (preds.len(), preds.first().copied()) {
                (0, _) | (_, None) => break self.entry_reg(at, reg),
                (1, Some(pred)) => {
                    self.s.walk.push(at);
                    at = pred;
                }
                _ => {
                    let param = self.func.add_param(at, self.reg_ty(reg));
                    self.s.queue.push_back(Incomplete { block: at, reg, param });
                    break param;
                }
            }
        };
        // Remember the answer in every block passed, so that each (block, register) is walked once.
        let cell = self.cell(at, reg);
        self.s.defs[cell] = value.as_u32();
        for i in 0..self.s.walk.len() {
            let cell = self.cell(self.s.walk[i], reg);
            self.s.defs[cell] = value.as_u32();
        }
        value
    }

    /// Creates the `CallDef`/`EffectDef` of `reg` right after `effect`.
    fn projection(&mut self, effect: Inst, reg: RegId) -> Inst {
        let op = if self.func.op(effect) == Op::Call { Op::CallDef } else { Op::EffectDef };
        let data = InstData::unary(op, Sub::NONE, self.reg_ty(reg), effect, u32::from(reg.0));
        let projection = self.func.create_inst(data, self.func.inst_va(effect));
        self.func.insert_after(projection, effect);
        projection
    }

    /// Creates `EntryReg reg` in the entry block, after the ones created before.
    fn entry_reg(&mut self, entry: Block, reg: RegId) -> Inst {
        let data = InstData::nullary(Op::EntryReg, Sub::NONE, self.reg_ty(reg), u32::from(reg.0));
        let inst = self.func.create_inst(data, SYNTHETIC);
        match (self.s.last_entry_reg, self.func.first_inst(entry)) {
            (Some(last), _) => self.func.insert_after(inst, last),
            (None, Some(first)) => self.func.insert_before(inst, first),
            (None, None) => self.func.append(entry, inst),
        }
        self.s.last_entry_reg = Some(inst);
        inst
    }

    /// Gives every queued parameter its arguments, or removes it when all of them are one value.
    fn complete_queued(&mut self) {
        while let Some(Incomplete { block, reg, param }) = self.s.queue.pop_front() {
            let mut operands = core::mem::take(&mut self.s.operands);
            operands.clear();
            let mut same = Inst::NONE;
            let mut trivial = true;
            for i in 0..self.s.cfg.preds(block).len() {
                let pred = self.s.cfg.preds(block)[i];
                let value = self.read(pred, reg);
                if value != param {
                    if same.is_none() {
                        same = value;
                    } else if same != value {
                        trivial = false;
                    }
                }
                operands.push(value);
            }
            if trivial && same.is_some() {
                // The parameter only ever receives `same` (or itself). No edge has an argument
                // for it yet, so removing it keeps arguments and parameters aligned.
                self.s.forward.set(param, same);
                self.func.remove_param(param);
                self.s.stale_operands = true;
            } else {
                // What the parameter receives decides whether it can still turn out redundant:
                // not with two different values that are not parameters; otherwise only through
                // a parameter it receives.
                let (mut plain, mut several_plain, mut other_param) = (Inst::NONE, false, false);
                for (i, &value) in operands.iter().enumerate() {
                    let edge = self.s.cfg.pred_edges(block)[i];
                    self.func.edge_push_arg(edge, value);
                    if value == param {
                        continue;
                    }
                    if self.func.op(value) == Op::Param {
                        other_param = true;
                    } else if plain.is_none() {
                        plain = value;
                    } else if plain != value {
                        several_plain = true;
                    }
                }
                if other_param {
                    if !several_plain {
                        self.s.params.add_candidate(param, &operands);
                    }
                    for i in 0..self.s.cfg.preds(block).len() {
                        let terminator = self.func.terminator(self.s.cfg.preds(block)[i]);
                        self.s.fixups.extend(terminator);
                    }
                }
            }
            self.s.operands = operands;
        }
    }

    /// Removes the parameters that became redundant after they were completed, then rewrites
    /// every operand that still names a removed parameter.
    fn finish(&mut self) {
        debug_assert!(self.s.queue.is_empty());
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
