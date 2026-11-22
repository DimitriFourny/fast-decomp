//! The function's evidence for the whole-program class flow (CLASSES.md part 2, "The class
//! flow"): which values may hold a C++ object, where their class comes from (a parameter, a
//! callee's result, a field of another object, an object built here) and where it goes (an
//! argument, a field, the result). The pipeline solves the whole program's facts after the
//! bottom-up pass and gives the classes back to a second pass (`TypeContext::flow`).
//!
//! Presentation only, like the rest of the type stage: the facts are recorded from the type
//! stage's own classes of values and its memory accesses, and change nothing.

use fd_core::Va;
use fd_ir::{AbiDesc, Function, Inst, Op};

use super::infer::{FRAME, TypeScratch, call_def, decide, entry_reg, is_const};
use super::shapes::ClassSource;
use super::vcalls::constant_offset;
use super::{FlowFact, FlowKind, FlowLocal, Kind, TypeContext, Types};
use crate::interface::{CalleeKind, Interface, Loc, ParamShape, ResultKind};

/// Offsets at or above this are no fields (as for the structure views).
const MAX_OFFSET: i64 = 1 << 20;

#[derive(Default)]
pub(super) struct FlowScratch {
    /// (value class, class, why) of the class views, sorted.
    classed: Vec<(u32, u32, ClassSource)>,
    /// Per local: it has a source; it is needed.
    sourced: Vec<bool>,
    needed: Vec<bool>,
    /// The frame offsets loaded, stored and passed.
    loads: Vec<i32>,
    stores: Vec<i32>,
    passed: Vec<i32>,
}

/// Fills `out.flow_locals` and `out.flow` (after the views and the virtual calls are built).
pub(super) fn record(
    func: &Function,
    abi: &AbiDesc,
    ctx: &TypeContext,
    interface: &Interface,
    s: &mut TypeScratch,
    out: &mut Types,
) {
    out.flow.clear();
    out.flow_locals.clear();
    let Some(classes) = ctx.classes else { return };
    let mut fs = core::mem::take(&mut s.flow);
    let facts = &mut out.flow;

    // Sources: the parameters, the results of direct calls, objects built by a constructor.
    for (k, reg) in abi.int_args.iter().enumerate().take(6) {
        if ParamShape::slot_of(abi, *reg) == Some(k)
            && let Some(v) = entry_reg(s, reg.0)
            && let Some(local) = candidate(func, s, v)
        {
            facts.push(FlowFact { value: local, kind: FlowKind::Param(k as u8) });
        }
    }
    let returns_value = interface.result.shape.kind == ResultKind::Value;
    for call in &interface.calls {
        let Some(target) = call.target else { continue };
        if call.callee == CalleeKind::Proto {
            continue;
        }
        if call.tail {
            if returns_value {
                facts.push(FlowFact { value: call.call, kind: FlowKind::Forward(target) });
            }
        } else if let Some(v) = call.results[0].and_then(|reg| call_def(func, call.call, reg))
            && let Some(local) = candidate(func, s, v)
        {
            facts.push(FlowFact { value: local, kind: FlowKind::Result(target) });
        }
        let built = classes.constructs(target);
        for arg in interface.call_args(call) {
            let (Loc::Reg(reg), Some(value)) = (arg.loc, arg.value) else { continue };
            let Some(slot) = ParamShape::slot_of(abi, reg).filter(|&k| k < 6) else { continue };
            let slot = slot as u8;
            // `object + c`: the address of a field (`&this->member`).
            if let Some((base, offset)) = constant_offset(func, value)
                && offset != 0
                && (1..MAX_OFFSET).contains(&offset)
                && !is_frame(func, abi, base)
                && let Some(local) = candidate(func, s, base)
            {
                let kind = FlowKind::ArgField { callee: target, slot, offset: offset as u32 };
                facts.push(FlowFact { value: local, kind });
                continue;
            }
            if let Some(local) = candidate(func, s, value) {
                facts.push(FlowFact { value: local, kind: FlowKind::Arg { callee: target, slot } });
                if let (Some(class), 0) = (built, slot) {
                    facts.push(FlowFact { value: local, kind: FlowKind::Built(class) });
                }
                continue;
            }
            // The address of a cell: a field, a frame slot, a global.
            if let Some(address) = func.const_u64(value) {
                let materialised = ctx.address.is_some_and(|is| is(func.inst_va(value), address));
                if materialised && func.ty(value).bits() == 64 {
                    let kind = FlowKind::ArgGlobal { callee: target, slot, address: Va(address) };
                    facts.push(FlowFact { value: call.call, kind });
                }
                continue;
            }
            let Some((base, offset)) = constant_offset(func, value) else { continue };
            if is_frame(func, abi, base) {
                if let Ok(offset) = i32::try_from(offset) {
                    facts.push(FlowFact {
                        value: call.call,
                        kind: FlowKind::ArgFrame { callee: target, slot, offset },
                    });
                }
            }
        }
    }
    // Frame slots and globals: 64-bit loads and stores at constant addresses.
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            let (addr, value, write) = match func.op(inst) {
                Op::Load => (func.args(inst)[0], inst, false),
                Op::Store => (func.args(inst)[0], func.args(inst)[1], true),
                _ => continue,
            };
            if func.ty(value).bits() != 64 || (write && is_const(func, value)) {
                continue;
            }
            let cell = if let Some(address) = func.const_u64(addr) {
                if write { FlowKind::GlobalStore(Va(address)) } else { FlowKind::GlobalLoad(Va(address)) }
            } else {
                match constant_offset(func, addr) {
                    Some((base, offset)) if is_frame(func, abi, base) => match i32::try_from(offset) {
                        Ok(o) if write => FlowKind::FrameStore(o),
                        Ok(o) => FlowKind::FrameLoad(o),
                        Err(_) => continue,
                    },
                    _ => continue,
                }
            };
            if let Some(local) = candidate(func, s, value) {
                facts.push(FlowFact { value: local, kind: cell });
            }
        }
    }
    // Fields: 64-bit loads and stores at constant offsets (the accesses are sorted by base class
    // now, their roots filled).
    for i in 0..s.accesses.len() {
        let a = s.accesses[i];
        if a.stride != 0 || a.bits != 64 || !(0..MAX_OFFSET).contains(&a.offset) {
            continue;
        }
        let base = Inst::from_u32(a.root);
        if candidate(func, s, base).is_none() || (a.write && is_const(func, a.value)) {
            continue;
        }
        let Some(local) = candidate(func, s, a.value) else { continue };
        let offset = a.offset as u32;
        let kind = if a.write { FlowKind::Store { base, offset } } else { FlowKind::Load { base, offset } };
        facts.push(FlowFact { value: local, kind });
    }
    for i in 0..s.returned.len() {
        if let Some(local) = candidate(func, s, s.returned[i]) {
            facts.push(FlowFact { value: local, kind: FlowKind::Return });
        }
    }
    fs.classed.clear();
    fs.classed.extend_from_slice(&s.shapes.classed);
    fs.classed.sort_unstable_by_key(|c| c.0);
    for &(root, class, why) in &fs.classed {
        if why == ClassSource::Built {
            facts.push(FlowFact { value: Inst::from_u32(root), kind: FlowKind::Built(class) });
        }
    }
    facts.sort_unstable();
    facts.dedup();
    prune_frame(facts, &mut fs);

    // The locals: every value and base the facts name, and `this`.
    let this = s.this_value.map(|(v, _)| s.find(v));
    let locals = &mut out.flow_locals;
    for f in facts.iter() {
        if !f.kind.without_local() {
            locals.push(local(f.value));
        }
        if let FlowKind::Load { base, .. } | FlowKind::Store { base, .. } = f.kind {
            locals.push(local(base));
        }
    }
    locals.extend(this.map(|t| local(Inst::from_u32(t))));
    locals.sort_unstable_by_key(|l| l.value);
    locals.dedup_by_key(|l| l.value);
    for l in locals.iter_mut() {
        let root = l.value.as_u32();
        if let Ok(at) = fs.classed.binary_search_by_key(&root, |c| c.0) {
            l.class = Some(fs.classed[at].1);
        }
        l.this = this == Some(root);
        l.printed = s.shapes.view_of(root).is_some();
        let start = s.accesses.partition_point(|a| a.root < root);
        for a in s.accesses[start..].iter().take_while(|a| a.root == root) {
            if a.stride == 0 && (0..MAX_OFFSET).contains(&a.offset) {
                l.extent = l.extent.max(a.offset as u32 + u32::from(a.bits / 8));
            }
        }
    }
    for v in &out.vcalls {
        let root = s.find(v.object);
        if let Ok(at) = locals.binary_search_by_key(&Inst::from_u32(root), |l| l.value) {
            locals[at].printed = true;
            locals[at].vcalls += 1;
            if v.offset == 0 {
                locals[at].slots = locals[at].slots.max(v.slot + 1);
            }
        }
    }
    let at = |locals: &[FlowLocal], v: Inst| locals.binary_search_by_key(&v, |l| l.value).ok();
    for f in facts.iter() {
        if matches!(f.kind, FlowKind::Param(_) | FlowKind::Return)
            && let Some(i) = at(locals, f.value)
        {
            locals[i].printed = true;
            locals[i].signature = true;
        }
    }

    // What can matter: a local with a source of its class, needed when it has a sink, is
    // printed, or is the object of another needed local's field.
    fs.sourced.clear();
    fs.sourced.extend(locals.iter().map(|l| l.this || l.class.is_some()));
    for f in facts.iter() {
        let source = matches!(
            f.kind,
            FlowKind::Param(_)
                | FlowKind::Result(_)
                | FlowKind::Load { .. }
                | FlowKind::FrameLoad(_)
                | FlowKind::GlobalLoad(_)
                | FlowKind::Built(_)
        );
        if source && let Some(i) = at(locals, f.value) {
            fs.sourced[i] = true;
        }
    }
    let sourced =
        |fs: &FlowScratch, locals: &[FlowLocal], v: Inst| at(locals, v).is_some_and(|i| fs.sourced[i]);
    // A local that is a parameter's entry value matters as an object even without a class:
    // what it points to is a cell (the callers' frame slot, field or global).
    for f in facts.iter() {
        if let FlowKind::Param(_) = f.kind
            && let Some(i) = at(locals, f.value)
        {
            fs.sourced[i] = true;
        }
    }
    facts.retain(|f| {
        // Facts about cells hold whatever the local's class turns out to be: a store into a
        // frame slot, a global or a field, and an address argument, need the stored value's
        // source; the cells themselves need none.
        let value = f.kind.without_local() || sourced(&fs, locals, f.value);
        let base = match f.kind {
            FlowKind::Load { base, .. } | FlowKind::Store { base, .. } => sourced(&fs, locals, base),
            _ => true,
        };
        value && base
    });
    fs.needed.clear();
    // (`this` keeps its class whatever flows: it matters only as an object or a source.)
    fs.needed.extend(locals.iter().enumerate().map(|(i, l)| fs.sourced[i] && l.printed && !l.this));
    for f in facts.iter() {
        let sink = matches!(
            f.kind,
            FlowKind::Arg { .. }
                | FlowKind::ArgField { .. }
                | FlowKind::Store { .. }
                | FlowKind::FrameStore(_)
                | FlowKind::GlobalStore(_)
                | FlowKind::Return
        );
        if sink && let Some(i) = at(locals, f.value) {
            fs.needed[i] = true;
        }
        if let FlowKind::Load { base, .. } | FlowKind::Store { base, .. } = f.kind
            && let Some(i) = at(locals, base)
        {
            fs.needed[i] = true;
        }
    }
    facts.retain(|f| f.kind.without_local() || at(locals, f.value).is_some_and(|i| fs.needed[i]));
    let mut i = 0;
    locals.retain(|_| {
        i += 1;
        fs.needed[i - 1]
    });
    s.flow = fs;
}

/// Bytes after a frame address passed to a callee that the callee's accesses through it are
/// taken to reach (a structure returned through a hidden slot, an object filled in).
const FRAME_SPAN: i32 = 256;

/// Drops the frame facts that can say nothing: a load from a slot nothing stores to (no store
/// of the function there, no callee given an address before it), an address passed whose
/// slots the function neither reads, writes nor passes again, a store to a slot nothing reads.
fn prune_frame(facts: &mut Vec<FlowFact>, fs: &mut FlowScratch) {
    fs.loads.clear();
    fs.stores.clear();
    fs.passed.clear();
    for f in facts.iter() {
        match f.kind {
            FlowKind::FrameLoad(o) => fs.loads.push(o),
            FlowKind::FrameStore(o) => fs.stores.push(o),
            FlowKind::ArgFrame { offset, .. } => fs.passed.push(offset),
            _ => {}
        }
    }
    if fs.loads.is_empty() && fs.stores.is_empty() && fs.passed.is_empty() {
        return;
    }
    fs.loads.sort_unstable();
    fs.stores.sort_unstable();
    fs.passed.sort_unstable();
    let any_in = |list: &[i32], from: i32, to: i32| {
        let at = list.partition_point(|&o| o < from);
        list.get(at).is_some_and(|&o| o < to)
    };
    // An address passed at or below `o` within the span.
    let covered =
        |passed: &[i32], o: i32| any_in(passed, o.saturating_sub(FRAME_SPAN - 1), o.saturating_add(1));
    let twice =
        |passed: &[i32], o: i32| passed.partition_point(|&p| p <= o) - passed.partition_point(|&p| p < o) > 1;
    facts.retain(|f| match f.kind {
        FlowKind::FrameLoad(o) => fs.stores.binary_search(&o).is_ok() || covered(&fs.passed, o),
        FlowKind::FrameStore(o) => fs.loads.binary_search(&o).is_ok() || covered(&fs.passed, o),
        FlowKind::ArgFrame { offset, .. } => {
            let end = offset.saturating_add(FRAME_SPAN);
            any_in(&fs.loads, offset, end) || any_in(&fs.stores, offset, end) || twice(&fs.passed, offset)
        }
        _ => true,
    });
}

/// `v` is the entry stack pointer.
fn is_frame(func: &Function, abi: &AbiDesc, v: Inst) -> bool {
    func.op(v) == Op::EntryReg && func.inst(v).reg() == abi.sp
}

fn local(value: Inst) -> FlowLocal {
    FlowLocal {
        value,
        class: None,
        this: false,
        printed: false,
        signature: false,
        extent: 0,
        slots: 0,
        vcalls: 0,
    }
}

/// The class of `v` when it may hold an object: 64 bits, not a frame address, not decided an
/// integer or a float (a value only passed on has no kind yet).
fn candidate(func: &Function, s: &mut TypeScratch, v: Inst) -> Option<Inst> {
    if v.is_none() || v.index() >= s.parent.len() || is_const(func, v) || func.ty(v).bits() != 64 {
        return None;
    }
    let root = s.find(v);
    let flags = s.flags[root as usize];
    if flags & FRAME != 0 || matches!(decide(flags, 64).0.kind, Kind::Int | Kind::Float) {
        return None;
    }
    Some(Inst::from_u32(root))
}
