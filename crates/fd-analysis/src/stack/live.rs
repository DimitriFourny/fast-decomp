//! Slot liveness: which slots are live after each call, the possible argument area of each call, and
//! the slots live across a call below its stack pointer or in its shadow space. STACK.md section 3.

use fd_ir::{Block, Cfg, Function, Op};

use super::slots::{Scan, SiteKind, SpAt};

/// Liveness is a bitset per block over the slots; past this many words in total (blocks × slots / 64)
/// it is not computed and the conservative answers are used (`Liveness::cut_off`).
const MAX_WORDS: usize = 1 << 22;

/// What liveness says about one call.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CallBound {
    /// Index of the call in `Scan::sites`.
    pub(crate) site: u32,
    /// Exclusive upper end of the possible argument area (entry offset, at most 0).
    pub(crate) area_end: i64,
}

#[derive(Default)]
pub(crate) struct Liveness {
    words: usize,
    live_in: Vec<u64>,
    work: Vec<u64>,
    /// Per block, the range of its accesses in `Scan::accesses` (they are grouped by block).
    block_accesses: Vec<(u32, u32)>,
    site_of: Vec<u32>,
    pub(crate) calls: Vec<CallBound>,
    /// Per slot: live after some call while (partly) below its stack pointer plus shadow space.
    pub(crate) below_call: Vec<bool>,
    pub(crate) cut_off: bool,
}

impl Liveness {
    /// Whether slot `slot` is live on entry to `block`.
    pub(crate) fn live_in(&self, block: Block, slot: u32) -> bool {
        if self.cut_off {
            return true;
        }
        let word = block.index() * self.words + slot as usize / 64;
        self.live_in.get(word).is_some_and(|w| w >> (slot % 64) & 1 != 0)
    }

    /// The index in `Scan::sites` of the site instruction `inst`.
    pub(crate) fn site_index(&self, inst: fd_ir::Inst) -> Option<u32> {
        self.site_of.get(inst.index()).copied().filter(|&i| i != u32::MAX)
    }

    /// The end of the possible argument area of call `inst` (`None` for a call without a bound:
    /// a `noreturn` call, whose area may reach up to 0).
    pub(crate) fn area_end(&self, inst: fd_ir::Inst) -> Option<i64> {
        let site = self.site_index(inst)?;
        let i = self.calls.binary_search_by_key(&site, |c| c.site).ok()?;
        Some(self.calls[i].area_end)
    }

    pub(crate) fn run(&mut self, func: &Function, cfg: &Cfg, scan: &Scan, shadow: i64) {
        let slots = scan.slots.len();
        self.words = slots.div_ceil(64);
        self.calls.clear();
        self.below_call.clear();
        self.below_call.resize(slots, false);
        self.cut_off = self.words * func.num_blocks() > MAX_WORDS;
        self.live_in.clear();
        self.block_accesses.clear();
        self.block_accesses.resize(func.num_blocks(), (0, 0));
        for (i, access) in scan.accesses.iter().enumerate() {
            let entry = &mut self.block_accesses[access.block.index()];
            if entry.1 == 0 {
                entry.0 = i as u32;
            }
            entry.1 += 1;
        }
        self.site_of.clear();
        self.site_of.resize(func.num_insts(), u32::MAX);
        for (i, site) in scan.sites.iter().enumerate() {
            self.site_of[site.inst.index()] = i as u32;
        }
        if self.cut_off {
            // Without liveness every slot may be live after every call: no argument area can be
            // bounded, and a slot below a call's stack pointer is taken as live across it.
            for (i, site) in scan.sites.iter().enumerate() {
                if let SiteKind::Call { noreturn: false } = site.kind {
                    self.calls.push(CallBound { site: i as u32, area_end: 0 });
                    mark_zone(scan, site.sp, shadow, 0..slots, &mut self.below_call);
                }
            }
            return;
        }
        self.live_in.resize(self.words * func.num_blocks(), 0);
        // Backward dataflow in postorder until stable.
        let mut changed = true;
        while changed {
            changed = false;
            for &block in cfg.rpo().iter().rev() {
                self.live_out(func, block);
                self.transfer_block(scan, block);
                let start = block.index() * self.words;
                let row = &mut self.live_in[start..start + self.words];
                if row != self.work.as_slice() {
                    row.copy_from_slice(&self.work);
                    changed = true;
                }
            }
        }
        // One more walk per block, instruction by instruction, for the calls.
        for &block in cfg.rpo() {
            self.live_out(func, block);
            let (first, count) = self.block_accesses[block.index()];
            let mut next = first + count;
            let mut cursor = func.terminator(block);
            while let Some(inst) = cursor {
                cursor = func.prev_inst(inst);
                match func.op(inst) {
                    Op::Load | Op::Store => {
                        if let Some(access) = scan.access(inst) {
                            next -= 1;
                            debug_assert_eq!(scan.accesses[next as usize].inst, inst);
                            apply(&mut self.work, access.slot, access.store);
                        }
                    }
                    Op::Call => {
                        let site = self.site_of[inst.index()];
                        let Some(rec) = scan.sites.get(site as usize) else { continue };
                        if rec.kind == (SiteKind::Call { noreturn: true }) {
                            continue;
                        }
                        let area_end = area_end(scan, rec.sp, shadow, &self.work);
                        self.calls.push(CallBound { site, area_end });
                        let live = live_slots(&self.work);
                        mark_zone(scan, rec.sp, shadow, live, &mut self.below_call);
                    }
                    _ => {}
                }
            }
        }
        self.calls.sort_unstable_by_key(|c| c.site);
    }

    /// `work` = the union of the successors' live-in sets.
    fn live_out(&mut self, func: &Function, block: Block) {
        self.work.clear();
        self.work.resize(self.words, 0);
        for edge in func.block_succs(block) {
            let start = func.edge_target(edge).index() * self.words;
            for (w, &x) in self.work.iter_mut().zip(&self.live_in[start..start + self.words]) {
                *w |= x;
            }
        }
    }

    /// Applies the block's accesses to `work`, last to first.
    fn transfer_block(&mut self, scan: &Scan, block: Block) {
        let (first, count) = self.block_accesses[block.index()];
        for access in scan.accesses[first as usize..][..count as usize].iter().rev() {
            apply(&mut self.work, access.slot, access.store);
        }
    }
}

/// A store kills its slot (it overlaps it: an under-approximation of liveness for slots with partial
/// stores), a load makes it live.
fn apply(set: &mut [u64], slot: u32, store: bool) {
    let (word, bit) = (slot as usize / 64, 1u64 << (slot % 64));
    if store {
        set[word] &= !bit;
    } else {
        set[word] |= bit;
    }
}

fn live_slots(set: &[u64]) -> impl Iterator<Item = usize> + '_ {
    set.iter().enumerate().flat_map(|(w, &bits)| {
        let mut bits = bits;
        core::iter::from_fn(move || {
            (bits != 0).then(|| {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                w * 64 + bit
            })
        })
    })
}

/// The lowest start, at or above `sp + shadow`, of a slot live after the call (exact slots on the
/// entry base only), capped at 0; 0 when the stack pointer is not exact.
fn area_end(scan: &Scan, sp: SpAt, shadow: i64, live: &[u64]) -> i64 {
    let Some(sp) = sp.exact() else { return 0 };
    let start = sp + shadow;
    // Slots are sorted by position, so the first qualifying live slot is the lowest.
    live_slots(live)
        .map(|i| &scan.slots[i])
        .find(|slot| slot.base == Some(0) && slot.lo >= start)
        .map_or(0, |slot| slot.lo.min(0))
}

/// Marks the live slots that reach below `sp + shadow` (all live slots when `sp` is unknown).
fn mark_zone(scan: &Scan, sp: SpAt, shadow: i64, live: impl Iterator<Item = usize>, below: &mut [bool]) {
    let limit = sp.upper().map(|hi| hi + shadow);
    for i in live {
        if limit.is_none_or(|limit| scan.slots[i].lo < limit) {
            below[i] = true;
        }
    }
}
