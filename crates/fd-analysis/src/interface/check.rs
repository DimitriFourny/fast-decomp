//! A direct structural check of a summary against the function's IR, independent of how the
//! summary was computed (INTERFACE.md section 6): what the IR plainly reads must be in `reads`,
//! and a register an exit plainly changes must not be called preserved.

use fd_ir::{AbiDesc, Function, Op, RegClass, RegSet, UndefReason};

use super::reads::tail_callee_sets;
use super::{InterfaceContext, Summary};
use crate::stack::FrameInfo;

/// Checks `summary` against `func` as the interface stage sees it before it narrows the `Return`
/// snapshots (see `InterfaceContext::verify`). Returns the first violation.
pub fn check_summary(
    func: &Function,
    abi: &AbiDesc,
    ctx: &InterfaceContext,
    frame: &FrameInfo,
    summary: &Summary,
) -> Result<(), String> {
    if !summary.known {
        return Ok(());
    }
    let flag = |reg| func.isa().reg(reg).is_some_and(|d| d.class == RegClass::Flag);
    let name = |reg| func.isa().reg(reg).map_or("?", |d| d.name);
    let tracked = abi.call_clobbers.union(abi.callee_saved);
    let preserved = summary.preserved(tracked);
    // Result registers: a value at a return is a result, never a clobber. (Other volatile
    // registers are clobbered whatever they hold: premise P1, as for any callee.)
    let results = super::exits::unknown_sets(abi, ctx).0;
    let mut has_ijump = false;
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            let op = func.op(inst);
            let args = func.args(inst);
            let site_regs = if op.has_site() { func.site_reads(func.inst(inst).site()) } else { &[] };
            let head = args.len() - site_regs.len();
            // What the code an exit leads to may read: a tail callee its reads (a callee
            // without a summary: everything, `opaque_summary`), an unresolved jump's
            // continuation every register its snapshot lists.
            let continuation_reads = match op {
                Op::TailCall => tail_callee_sets(func, abi, ctx, inst).0,
                Op::IndirectJump => RegSet::from_regs(site_regs),
                _ => RegSet::EMPTY,
            };
            for (i, &arg) in args.iter().enumerate() {
                let data = func.inst(arg);
                if data.op != Op::EntryReg || data.reg() == abi.sp || flag(data.reg()) {
                    continue;
                }
                let slot = i.checked_sub(head).and_then(|k| site_regs.get(k)).copied();
                if let Some(reg) = slot
                    && continuation_reads.contains(reg)
                {
                    if !summary.reads.contains(data.reg()) {
                        return Err(format!(
                            "{} hands entry {} to code that may read {} (at {}) but the summary does not read it",
                            op.name(),
                            name(data.reg()),
                            name(reg),
                            func.inst_va(inst)
                        ));
                    }
                    continue;
                }
                // An exit passing a register's own entry value on is the preservation question.
                if matches!(op, Op::Return | Op::TailCall) && slot == Some(data.reg()) {
                    continue;
                }
                // The base of a partial register write: whether its remaining bits are used is a
                // bit-level question the marking answers and this check does not.
                if op == Op::Insert && i == 0 {
                    continue;
                }
                if !summary.reads.contains(data.reg()) {
                    return Err(format!(
                        "{} reads entry {} (at {}) but the summary does not",
                        op.name(),
                        name(data.reg()),
                        func.inst_va(inst)
                    ));
                }
            }
            match op {
                Op::IndirectJump => has_ijump = true,
                Op::Return => {
                    let exit_frame = frame.exits.iter().find(|e| e.inst == inst);
                    let stack_preserved = exit_frame.map_or(RegSet::EMPTY, |e| e.preserved);
                    // Premises P1 and P8(b), not a proof: a reload from the register's own
                    // saved-register slot (the stack stage's `ExitFrame::restored`).
                    let stack_restored = exit_frame.map_or(RegSet::EMPTY, |e| e.restored);
                    for reg in preserved.iter() {
                        if stack_preserved.contains(reg) || stack_restored.contains(reg) {
                            continue;
                        }
                        let Some(i) = site_regs.iter().position(|&r| r == reg) else {
                            let unwritten = ctx.written.is_some_and(|w| !w.contains(reg));
                            if !abi.callee_saved.contains(reg) && !flag(reg) && !unwritten {
                                return Err(format!(
                                    "{} called preserved but not visible at the return at {}",
                                    name(reg),
                                    func.inst_va(inst)
                                ));
                            }
                            continue;
                        };
                        let value = func.inst(args[head + i]);
                        let plainly_other = match value.op {
                            Op::EntryReg => value.reg() != reg,
                            Op::Param => false,
                            _ => true,
                        };
                        if plainly_other {
                            return Err(format!(
                                "{} called preserved but changed at the return at {}",
                                name(reg),
                                func.inst_va(inst)
                            ));
                        }
                    }
                    for (i, &reg) in site_regs.iter().enumerate() {
                        let value = func.inst(args[head + i]);
                        let meaningful = !matches!(value.op, Op::EntryReg | Op::Param | Op::Undef)
                            || (value.op == Op::Undef && value.undef_reason() != UndefReason::Clobber)
                            || (value.op == Op::EntryReg && value.reg() != reg);
                        if reg != abi.sp
                            && meaningful
                            && summary.clobbers.contains(reg)
                            && results.contains(reg)
                        {
                            return Err(format!(
                                "{} called clobbered but returned with a value at {}",
                                name(reg),
                                func.inst_va(inst)
                            ));
                        }
                    }
                }
                Op::TailCall => {
                    // The stack stage removed the callee-saved registers that hold their entry
                    // value here from the snapshot: the tail callee still gets them.
                    let unchanged =
                        frame.exits.iter().find(|e| e.inst == inst).map_or(RegSet::EMPTY, |e| e.preserved);
                    if let Some(reg) =
                        unchanged.intersection(continuation_reads).difference(summary.reads).iter().next()
                    {
                        return Err(format!(
                            "tailcall hands entry {} on unchanged to code that may read it (at {}) but the summary does not read it",
                            name(reg),
                            func.inst_va(inst)
                        ));
                    }
                    let (_, callee_preserves, returns) = tail_callee_sets(func, abi, ctx, inst);
                    if let Some(reg) =
                        preserved.difference(callee_preserves).iter().next().filter(|_| returns)
                    {
                        return Err(format!(
                            "{} called preserved but the tail callee at {} changes it",
                            name(reg),
                            func.inst_va(inst)
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    if has_ijump && let Some(reg) = preserved.intersection(abi.call_clobbers).iter().next() {
        return Err(format!("{} called preserved in a function with an unresolved jump", name(reg)));
    }
    Ok(())
}
