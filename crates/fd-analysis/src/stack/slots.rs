//! Frame accesses, escapes, sites and slots. STACK.md sections 1 and 3 ("Which slots are promoted").

use fd_ir::{AbiDesc, Block, Cfg, Function, Inst, Op};

use super::classify::Val;
use super::frame::AlignedBase;

/// A `Load` or `Store` at `base + off`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Access {
    pub(crate) inst: Inst,
    pub(crate) block: Block,
    pub(crate) base: u8,
    pub(crate) off: i64,
    pub(crate) size: u32,
    pub(crate) store: bool,
    /// Entry-offset range the access may cover: `[lo, hi)`; exact on the entry base.
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) slot: u32,
}

/// A use of a frame address other than as an access address or a snapshot's stack pointer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Escape {
    pub(crate) inst: Inst,
    /// Entry-offset range `[lo, hi]` of the escaping address (`lo == hi` on the entry base); `None`
    /// for an escape of the stack as a whole (an unknown effect, a stack pointer written by a call).
    pub(crate) at: Option<(i64, i64)>,
    /// Lowest entry offset the escaping value can take; `None`: unbounded.
    pub(crate) floor: Option<i64>,
    /// The escaping value may be used to access the escape's offset. Not when it is only compared,
    /// nor for a stack pointer moved down by a run-time amount (P8(d)), which points below the fixed
    /// frame.
    pub(crate) designates: bool,
    /// The frame address sits in a callee-saved register that a call's snapshot lists (its
    /// callee's summary may read the register): a frame pointer handed to code that, by premise
    /// P1, uses a callee-saved register only to hand it back. It is an escape like any other,
    /// except that it does not make the slot at its offset a variable: a saved-register slot
    /// there stays one (MSVC's `mov rbp, rsp` after the pushes points at the last one saved).
    pub(crate) handed_on: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SiteKind {
    Call { noreturn: bool },
    TailCall,
    Return,
    IndirectJump,
}

/// The stack pointer of a site's snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SpAt {
    /// Somewhere in the entry-offset range `[lo, hi]` (`lo == hi` on the entry base).
    Known { lo: i64, hi: i64 },
    /// At or below entry offset `hi` (after a dynamic allocation).
    Below(i64),
    /// Not provable (or absent from the snapshot).
    Unknown,
}

impl SpAt {
    /// The exact entry offset, when there is one.
    pub(crate) fn exact(self) -> Option<i64> {
        match self {
            SpAt::Known { lo, hi } if lo == hi => Some(lo),
            _ => None,
        }
    }

    /// The highest entry offset the stack pointer can have.
    pub(crate) fn upper(self) -> Option<i64> {
        match self {
            SpAt::Known { hi, .. } | SpAt::Below(hi) => Some(hi),
            SpAt::Unknown => None,
        }
    }
}

/// A call or an exit, with the stack pointer of its snapshot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SiteRec {
    pub(crate) inst: Inst,
    pub(crate) kind: SiteKind,
    pub(crate) sp: SpAt,
}

/// Where a slot's promotion decision stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Decision {
    Promote,
    /// A promoted P8(b) slot: saved register `r`.
    Saved(fd_ir::RegId),
    Memory(super::frame::MemoryReason),
}

/// A maximal group of accesses with overlapping ranges.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SlotData {
    /// Hull of the accesses' entry-offset ranges.
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    /// The highest possible start (equal to `lo` on the entry base).
    pub(crate) start_hi: i64,
    /// The common base, `None` when the accesses use several.
    pub(crate) base: Option<u8>,
    /// Range into `Scan::order` (access indices sorted by position).
    pub(crate) first: u32,
    pub(crate) len: u32,
    pub(crate) loads: u32,
    pub(crate) stores: u32,
    pub(crate) decision: Decision,
}

impl SlotData {
    pub(crate) fn size(&self) -> u32 {
        (self.hi - self.lo) as u32
    }
}

#[derive(Default)]
pub(crate) struct Scan {
    pub(crate) accesses: Vec<Access>,
    /// Access index per instruction (`u32::MAX`: not an access).
    pub(crate) access_of: Vec<u32>,
    pub(crate) escapes: Vec<Escape>,
    pub(crate) sites: Vec<SiteRec>,
    pub(crate) unclassified: u32,
    pub(crate) order: Vec<u32>,
    pub(crate) slots: Vec<SlotData>,
}

pub(crate) const NO_ACCESS: u32 = u32::MAX;

impl Scan {
    pub(crate) fn clear(&mut self, num_insts: usize) {
        self.accesses.clear();
        self.access_of.clear();
        self.access_of.resize(num_insts, NO_ACCESS);
        self.escapes.clear();
        self.sites.clear();
        self.unclassified = 0;
        self.order.clear();
        self.slots.clear();
    }

    pub(crate) fn access(&self, inst: Inst) -> Option<&Access> {
        let index = *self.access_of.get(inst.index())?;
        self.accesses.get(index as usize)
    }

    /// Collects accesses, escapes and sites of the reachable blocks.
    pub(crate) fn run(
        &mut self,
        func: &Function,
        cfg: &Cfg,
        abi: &AbiDesc,
        vals: &[Val],
        aligned: &[AlignedBase],
        callees: Option<&dyn crate::interface::CalleeFacts>,
    ) {
        self.clear(func.num_insts());
        let val = |inst: Inst| vals.get(inst.index()).copied().unwrap_or(Val::None);
        let range = |base: u8, off: i64| -> (i64, i64) {
            match base.checked_sub(1).and_then(|k| aligned.get(k as usize)) {
                Some(b) => (b.lo + off, b.hi + off),
                None => (off, off),
            }
        };
        for &block in cfg.rpo() {
            for inst in func.block_insts(block) {
                let data = func.inst(inst);
                let args = func.args(inst);
                // `floor`: `Some(None)` makes the escape unbounded; `None` is the value's own floor.
                let escape_as = |at: Inst, floor: Option<Option<i64>>, handed_on: bool, me: &mut Self| {
                    let (base, off, own) = match val(at) {
                        Val::Frame { base, off } => (base, off, true),
                        Val::Indexed { base, off, nonneg } => (base, off, nonneg),
                        _ => return,
                    };
                    let (lo, hi) = range(base, off);
                    let floor = floor.unwrap_or(if own { Some(lo) } else { None });
                    // A comparison accesses nothing (a loop's end pointer one past an array may
                    // be the address of the slot above it); a stack pointer moved down by a
                    // run-time amount points below the fixed frame (P8(d)).
                    let designates = !matches!(val(inst), Val::Below { .. }) && data.op != Op::ICmp;
                    me.escapes.push(Escape { inst, at: Some((lo, hi)), floor, designates, handed_on });
                };
                let escape =
                    |at: Inst, floor: Option<Option<i64>>, me: &mut Self| escape_as(at, floor, false, me);
                match data.op {
                    Op::Load | Op::Store => {
                        let store = data.op == Op::Store;
                        match val(args[0]) {
                            Val::Frame { base, off } => {
                                let ty = if store { func.ty(args[1]) } else { data.ty };
                                let size = ty.bits() / 8;
                                let (lo, hi) = range(base, off);
                                self.access_of[inst.index()] = self.accesses.len() as u32;
                                self.accesses.push(Access {
                                    inst,
                                    block,
                                    base,
                                    off,
                                    size,
                                    store,
                                    lo,
                                    hi: hi + i64::from(size),
                                    slot: 0,
                                });
                            }
                            Val::Indexed { .. } => {
                                self.unclassified += 1;
                                escape(args[0], None, self);
                            }
                            Val::Derived | Val::Below { .. } => self.unclassified += 1,
                            _ => {}
                        }
                        if store {
                            escape(args[1], None, self);
                        }
                    }
                    Op::Call | Op::TailCall | Op::Return | Op::IndirectJump => {
                        let site = data.site();
                        let reads = func.site_reads(site);
                        let head = args.len() - reads.len();
                        let mut sp = SpAt::Unknown;
                        for (i, &arg) in args.iter().enumerate() {
                            let reg = i.checked_sub(head).and_then(|r| reads.get(r)).copied();
                            if reg == Some(abi.sp) {
                                sp = match val(arg) {
                                    Val::Frame { base, off } => {
                                        let (lo, hi) = range(base, off);
                                        SpAt::Known { lo, hi }
                                    }
                                    Val::Below { base, off } => SpAt::Below(range(base, off).1),
                                    _ => SpAt::Unknown,
                                };
                                continue;
                            }
                            match (data.op, reg) {
                                // After a return nothing of this activation runs; an unknown
                                // continuation is handled by keeping the stores that reach it.
                                (Op::Return, _) | (Op::IndirectJump, Some(_)) => {}
                                // The target of a call or jump: code on the stack.
                                (_, None) => escape(arg, Some(None), self),
                                // A position the callee does not read: nothing reaches it.
                                (_, Some(reg))
                                    if crate::interface::unread_entry(callees, abi, func, inst, reg) => {}
                                (_, Some(reg)) => escape_as(arg, None, abi.callee_saved.contains(reg), self),
                            }
                        }
                        let kind = match data.op {
                            Op::Call => SiteKind::Call { noreturn: func.site(site).noreturn },
                            Op::TailCall => SiteKind::TailCall,
                            Op::Return => SiteKind::Return,
                            _ => SiteKind::IndirectJump,
                        };
                        if data.op == Op::Call && func.site(site).writes.contains(abi.sp) {
                            self.escapes.push(Escape {
                                inst,
                                at: None,
                                floor: None,
                                designates: true,
                                handed_on: false,
                            });
                        }
                        self.sites.push(SiteRec { inst, kind, sp });
                    }
                    Op::Unknown => {
                        let stack = args.iter().any(|&a| val(a).is_stack());
                        if stack || func.site(data.site()).writes.contains(abi.sp) {
                            self.escapes.push(Escape {
                                inst,
                                at: None,
                                floor: None,
                                designates: true,
                                handed_on: false,
                            });
                        }
                    }
                    Op::Jump | Op::Branch | Op::Switch => {
                        for edge in func.succ_edges(inst) {
                            let target = func.edge_target(edge);
                            for (&arg, param) in func.edge_args(edge).iter().zip(func.block_params(target)) {
                                if val(arg) != val(param) {
                                    escape(arg, None, self);
                                }
                            }
                        }
                    }
                    op if op.is_pure() => {
                        // A constant offset or an index added: a derivation, the escape (if any) is
                        // where the result is used.
                        let result = val(inst);
                        if matches!(result, Val::Frame { .. } | Val::Indexed { .. }) {
                            continue;
                        }
                        // Other arithmetic yielding a stack-derived value: an unbounded escape.
                        let floor = if result != Val::None { Some(None) } else { None };
                        for &arg in args {
                            escape(arg, floor, self);
                        }
                    }
                    _ => {
                        for &arg in args {
                            escape(arg, None, self);
                        }
                    }
                }
            }
        }
    }

    /// Groups the accesses into slots (maximal sets of transitively overlapping ranges).
    pub(crate) fn build_slots(&mut self) {
        self.order.extend(0..self.accesses.len() as u32);
        let accesses = &self.accesses;
        self.order.sort_unstable_by_key(|&i| (accesses[i as usize].lo, accesses[i as usize].hi, i));
        let mut i = 0;
        while i < self.order.len() {
            let first = &self.accesses[self.order[i] as usize];
            let mut slot = SlotData {
                lo: first.lo,
                hi: first.hi,
                start_hi: first.lo,
                base: Some(first.base),
                first: i as u32,
                len: 0,
                loads: 0,
                stores: 0,
                decision: Decision::Promote,
            };
            let index = self.slots.len() as u32;
            while let Some(&a) = self.order.get(i) {
                let access = &mut self.accesses[a as usize];
                if access.lo >= slot.hi {
                    break;
                }
                access.slot = index;
                slot.hi = slot.hi.max(access.hi);
                slot.start_hi = slot.start_hi.max(access.hi - i64::from(access.size));
                if slot.base != Some(access.base) {
                    slot.base = None;
                }
                if access.store {
                    slot.stores += 1;
                } else {
                    slot.loads += 1;
                }
                slot.len += 1;
                i += 1;
            }
            self.slots.push(slot);
        }
    }

    /// The accesses of slot `slot`, sorted by position.
    pub(crate) fn slot_accesses(&self, slot: u32) -> impl Iterator<Item = &Access> + '_ {
        let data = &self.slots[slot as usize];
        self.order[data.first as usize..][..data.len as usize].iter().map(|&a| &self.accesses[a as usize])
    }

    /// The index of the slot whose hull contains entry offset `offset`.
    pub(crate) fn slot_at(&self, offset: i64) -> Option<u32> {
        let index = self.slots.partition_point(|s| s.hi <= offset);
        self.slots.get(index).filter(|s| s.lo <= offset).map(|_| index as u32)
    }
}
