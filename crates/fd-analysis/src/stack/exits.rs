//! Exits (preserved registers, balance, snapshot narrowing) and call-site stack facts. STACK.md
//! sections 4 and 5.

use fd_core::{DiagCode, Diagnostic};
use fd_ir::{AbiDesc, Cfg, Function, Inst, Op, RegId, RegSet, UndefReason};

use super::classify::Val;
use super::frame::{Balance, CallFrame, ExitFrame, FrameInfo, StackArg};
use super::live::Liveness;
use super::slots::{Scan, SiteKind};

#[derive(Default)]
pub(crate) struct ExitScratch {
    regs: Vec<RegId>,
    operands: Vec<Inst>,
    old_regs: Vec<RegId>,
    old_values: Vec<Inst>,
    visited: Vec<Inst>,
    stack: Vec<Inst>,
    positions: Vec<(i64, u32, Inst, Inst)>,
}

/// Largest number of values `holds_entry` looks at.
const ENTRY_WALK_LIMIT: usize = 64;

fn class(vals: &[Val], inst: Inst) -> Val {
    vals.get(inst.index()).copied().unwrap_or(Val::None)
}

/// Whether `value` is `EntryReg reg`, directly or through block parameters all of whose arguments
/// are (parameters that only receive each other and that value included).
fn holds_entry(func: &Function, cfg: &Cfg, value: Inst, reg: RegId, scratch: &mut ExitScratch) -> bool {
    scratch.visited.clear();
    scratch.stack.clear();
    scratch.stack.push(value);
    while let Some(v) = scratch.stack.pop() {
        if scratch.visited.contains(&v) {
            continue;
        }
        if scratch.visited.len() >= ENTRY_WALK_LIMIT {
            return false;
        }
        scratch.visited.push(v);
        let data = func.inst(v);
        match data.op {
            Op::EntryReg if data.reg() == reg => {}
            Op::Param => {
                let Some(block) = func.inst_block(v) else { return false };
                let Some(index) = func.block_params(block).position(|p| p == v) else { return false };
                for (&pred, &edge) in cfg.preds(block).iter().zip(cfg.pred_edges(block)) {
                    if !cfg.is_reachable(pred) {
                        continue;
                    }
                    match func.edge_args(edge).get(index) {
                        Some(&arg) => scratch.stack.push(arg),
                        None => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

/// Whether `value`, found in the callee-saved `reg`'s slot of an exit, is a reload of `reg` from
/// a frame slot of the shape of its saved-register slot (`save_shaped`), directly or through
/// block parameters whose other arguments are such reloads or `EntryReg reg`.
fn reloads_saved(
    func: &Function,
    cfg: &Cfg,
    abi: &AbiDesc,
    scan: &Scan,
    value: Inst,
    reg: RegId,
    scratch: &mut ExitScratch,
) -> bool {
    scratch.visited.clear();
    scratch.stack.clear();
    scratch.stack.push(value);
    let mut reload = false;
    while let Some(v) = scratch.stack.pop() {
        if scratch.visited.contains(&v) {
            continue;
        }
        if scratch.visited.len() >= ENTRY_WALK_LIMIT {
            return false;
        }
        scratch.visited.push(v);
        let data = func.inst(v);
        match data.op {
            Op::EntryReg if data.reg() == reg => {}
            Op::Load => {
                let saved = scan.access(v).and_then(|a| super::save_shaped(func, abi, scan, a.slot));
                if saved != Some(reg) {
                    return false;
                }
                reload = true;
            }
            Op::Param => {
                let Some(block) = func.inst_block(v) else { return false };
                let Some(index) = func.block_params(block).position(|p| p == v) else { return false };
                for (&pred, &edge) in cfg.preds(block).iter().zip(cfg.pred_edges(block)) {
                    if !cfg.is_reachable(pred) {
                        continue;
                    }
                    match func.edge_args(edge).get(index) {
                        Some(&arg) => scratch.stack.push(arg),
                        None => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    reload
}

/// Narrows the `Return` and `TailCall` snapshots and records `FrameInfo::exits`, `preserved` and
/// `balanced`. `cfg` must describe `func` as it is now (edges unchanged by promotion).
pub(crate) fn narrow_exits(
    func: &mut Function,
    cfg: &Cfg,
    abi: &AbiDesc,
    vals: &[Val],
    scan: &Scan,
    out: &mut FrameInfo,
    scratch: &mut ExitScratch,
) {
    let rab = i64::from(abi.return_address_bytes);
    let mut preserved_everywhere = abi.callee_saved;
    let mut balanced = true;
    let mut has_ijump = false;
    for site in &scan.sites {
        let tail_call = match site.kind {
            SiteKind::Return => false,
            SiteKind::TailCall => true,
            SiteKind::IndirectJump => {
                has_ijump = true;
                continue;
            }
            SiteKind::Call { .. } => continue,
        };
        let inst = site.inst;
        let data = *func.inst(inst);
        let reads = func.site_reads(data.site());
        let args = func.args(inst);
        let head = args.len() - reads.len();
        scratch.regs.clear();
        scratch.operands.clear();
        scratch.operands.extend_from_slice(&args[..head]);
        let mut preserved = RegSet::EMPTY;
        let mut clobbered = RegSet::EMPTY;
        let mut restored = RegSet::EMPTY;
        let mut balance = Balance::Unknown;
        scratch.old_regs.clear();
        scratch.old_regs.extend_from_slice(reads);
        scratch.old_values.clear();
        scratch.old_values.extend_from_slice(&args[head..]);
        for i in 0..scratch.old_regs.len() {
            let (reg, value) = (scratch.old_regs[i], scratch.old_values[i]);
            if reg == abi.sp {
                let expected = if tail_call { 0 } else { rab };
                balance = match class(vals, value) {
                    Val::Frame { base: 0, off } if off == expected => Balance::Balanced,
                    Val::Frame { base: 0, off } => Balance::Offset(off - expected),
                    _ => Balance::Unknown,
                };
                if balance == Balance::Balanced {
                    continue;
                }
            } else if abi.callee_saved.contains(reg) && holds_entry(func, cfg, value, reg, scratch) {
                preserved.insert(reg);
                continue;
            } else if abi.callee_saved.contains(reg)
                && reloads_saved(func, cfg, abi, scan, value, reg, scratch)
            {
                restored.insert(reg);
            } else {
                let data = func.inst(value);
                if data.op == Op::Undef && data.undef_reason() == UndefReason::Clobber && data.reg() == reg {
                    clobbered.insert(reg);
                }
            }
            scratch.regs.push(reg);
            scratch.operands.push(value);
        }
        // A callee-saved register the snapshot does not list is not proven at this exit.
        preserved_everywhere = preserved_everywhere.intersection(preserved);
        if balance != Balance::Balanced {
            balanced = false;
            out.diagnostics.push(
                Diagnostic::warning(DiagCode::UnprovenStack, Some(func.inst_va(inst)))
                    .with_message("stack pointer at exit not proven balanced"),
            );
        }
        if scratch.regs.len() != scratch.old_regs.len() {
            let site_id = data.site();
            func.set_site_reads(site_id, &scratch.regs);
            let new = func.variadic(data.op, data.sub, data.ty, &[], &scratch.operands, site_id.as_u32());
            func.replace(inst, new);
        }
        out.premises.reloaded_saves |= !restored.is_empty();
        out.exits.push(ExitFrame { inst, tail_call, balance, preserved, clobbered, restored });
    }
    if out.exits.is_empty() || has_ijump {
        preserved_everywhere = RegSet::EMPTY;
    }
    out.preserved = preserved_everywhere;
    out.balanced = balanced && !out.exits.is_empty();
}

/// Records `FrameInfo::calls` and `stack_args`: the stack pointer at each call and its prepared
/// stack arguments.
pub(crate) fn call_facts(
    func: &Function,
    abi: &AbiDesc,
    vals: &[Val],
    scan: &Scan,
    live: &Liveness,
    out: &mut FrameInfo,
    scratch: &mut ExitScratch,
) {
    let shadow = i64::from(abi.shadow_space);
    let rab = i64::from(abi.return_address_bytes);
    let escaped = !scan.escapes.is_empty();
    for site in &scan.sites {
        let tail = match site.kind {
            SiteKind::Call { .. } => false,
            // A jump made at the entry stack pointer: the callee's stack arguments are this
            // function's own incoming slots, as if a call were made one return address up.
            SiteKind::TailCall if site.sp.exact() == Some(0) => true,
            _ => continue,
        };
        let call = site.inst;
        let sp = if tail { Some(rab) } else { site.sp.exact() };
        // (No slot is live after a tail call: the area is bounded by the argument positions.)
        let area_end = if tail { rab + shadow + 8 * 32 } else { live.area_end(call).unwrap_or(0) };
        let first = out.stack_args.len() as u32;
        if let Some(sp) = sp {
            let start = sp + shadow;
            scratch.positions.clear();
            let mut cursor = func.prev_inst(call);
            while let Some(inst) = cursor {
                cursor = func.prev_inst(inst);
                match func.op(inst) {
                    Op::Call | Op::Unknown => break,
                    Op::Store => match scan.access(inst) {
                        Some(a) if a.base == 0 && a.size <= 8 && a.lo >= start && a.lo < area_end => {
                            if !scratch.positions.iter().any(|p| p.0 == a.lo) {
                                scratch.positions.push((a.lo, a.size, func.args(inst)[1], inst));
                            }
                        }
                        Some(_) => {}
                        // A store through another pointer may write an escaped slot.
                        None if escaped && !matches!(class(vals, func.args(inst)[0]), Val::Frame { .. }) => {
                            break;
                        }
                        None => {}
                    },
                    _ => {}
                }
            }
            if tail {
                // Every position written: one the function left alone still holds its own
                // incoming argument, so a gap does not end the list.
                scratch.positions.retain(|p| (p.0 - start) % 8 == 0);
                scratch.positions.sort_unstable_by_key(|p| p.0);
                for &(lo, size, value, store) in &scratch.positions {
                    out.stack_args.push(StackArg { offset: lo, size, value, store });
                }
            } else {
                let mut offset = start;
                while let Some(&(lo, size, value, store)) = scratch.positions.iter().find(|p| p.0 == offset) {
                    out.stack_args.push(StackArg { offset: lo, size, value, store });
                    offset += 8;
                }
            }
        }
        let count = out.stack_args.len() as u32 - first;
        let frame = CallFrame { inst: call, sp, args: (first, count), area_end };
        if tail {
            out.tail_calls.push(frame);
        } else {
            out.calls.push(frame);
        }
    }
}
