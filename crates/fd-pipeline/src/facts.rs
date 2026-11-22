//! The interface stage's presentation (`fd_analysis::interface::Interface`, INTERFACE.md section
//! 3) as `fd_emit::Facts` (EMIT.md section 6): parameters, the result, every call's arguments and
//! results, the `likely` marks.
//!
//! What does not map (the header comment's signature line shows it instead):
//! - a parameter narrower than its register: a `TypeHint::Int` must have the width of the
//!   `EntryReg` it is attached to, so none is given;
//! - an argument whose location was not found written (`Arg::value == None`): `CallFact::args`
//!   holds values only, so such a call keeps its raw snapshot;
//! - `Arg::store_removable` (a prepared stack-argument store the statement list may leave out),
//!   `Interface::variadic` (`...` after the fixed parameters) and `CallArgs::variadic_from`: no
//!   field;
//! - void because no caller uses the value (`FuncResult::by_demand`) prints like a proven void,
//!   marked `likely`.

use fd_analysis::interface::{CalleeKind, Evidence, Interface, Loc, ResultKind, ValueClass};
use fd_emit::{CallFact, Facts, ParamFact, ParamLoc, ResultFact, TypeHint};
use fd_ir::{Inst, RegId};

/// Per call: the call, its argument range in `args`, its result range in `results`, likely.
type CallRanges = (Inst, (u32, u32), (u32, u32), bool);

/// Reused buffers of the conversion (one per worker): no allocation in steady state.
#[derive(Default)]
pub(crate) struct FactBuffers {
    params: Vec<ParamFact<'static>>,
    calls: Vec<CallRanges>,
    args: Vec<Inst>,
    results: Vec<RegId>,
    result: Vec<RegId>,
    result_fact: Option<(bool, Option<TypeHint>)>,
    /// The allocation of the `CallFact` list, kept across functions.
    spare: Vec<CallFact<'static>>,
}

fn type_hint(class: ValueClass, bits: u16) -> Option<TypeHint> {
    match class {
        ValueClass::Pointer => Some(TypeHint::Ptr { pointee: None }),
        ValueClass::Float if bits == 32 || bits == 64 => Some(TypeHint::Float),
        _ => None,
    }
}

impl FactBuffers {
    /// Converts `interface` (instruction ids of the analysed function).
    pub(crate) fn fill(&mut self, interface: &Interface) {
        self.params.clear();
        for p in &interface.params {
            let loc = match p.loc {
                Loc::Reg(reg) => ParamLoc::Reg(reg),
                Loc::Stack(off) => ParamLoc::Stack(off),
            };
            let ty = type_hint(p.class, p.bits);
            self.params.push(ParamFact { loc, ty, name: p.name, likely: p.evidence == Evidence::Likely });
        }
        let shape = interface.result.shape;
        self.result.clear();
        self.result_fact = match (shape.kind, shape.reg) {
            (ResultKind::Value, Some(reg)) => {
                self.result.push(reg);
                let class =
                    if shape.bits == 32 || shape.bits == 64 { ValueClass::Float } else { ValueClass::Int };
                let ty = if reg_is_vector(reg) { type_hint(class, shape.bits) } else { None };
                Some((shape.evidence == Evidence::Likely, ty))
            }
            (ResultKind::Void, _) => Some((shape.evidence == Evidence::Likely, None)),
            _ => None,
        };
        self.args.clear();
        self.results.clear();
        self.calls.clear();
        for call in &interface.calls {
            let args = interface.call_args(call);
            if args.iter().any(|a| a.value.is_none()) {
                continue;
            }
            let a0 = self.args.len() as u32;
            self.args.extend(args.iter().filter_map(|a| a.value));
            let r0 = self.results.len() as u32;
            self.results.extend(call.results.iter().flatten());
            let likely = call.evidence == Evidence::Likely || call.callee == CalleeKind::Unknown;
            let (an, rn) = (self.args.len() as u32 - a0, self.results.len() as u32 - r0);
            self.calls.push((call.call, (a0, an), (r0, rn), likely));
        }
        self.calls.sort_unstable_by_key(|c| c.0);
    }

    /// The facts last filled, with `calls` (a list from [`take_calls`](Self::take_calls)) filled
    /// in; `size` is the function's size in bytes.
    pub(crate) fn facts<'a: 'b, 'b>(&'a self, calls: &'b mut Vec<CallFact<'a>>, size: u64) -> Facts<'b> {
        calls.clear();
        for &(call, (a, an), (r, rn), likely) in &self.calls {
            let args = self.args.get(a as usize..(a + an) as usize).unwrap_or(&[]);
            let results = self.results.get(r as usize..(r + rn) as usize).unwrap_or(&[]);
            calls.push(CallFact { call, args, results, likely });
        }
        Facts {
            params: Some(&self.params),
            result: self.result_fact.map(|(likely, ty)| ResultFact { regs: &self.result, ty, likely }),
            calls,
            size: Some(size),
            ..Facts::default()
        }
    }

    /// An empty `CallFact` list on the kept allocation (give it back through [`recycle`] and
    /// [`return_calls`](Self::return_calls)). The element types differ only in their lifetime, so
    /// collecting into the other one reuses the allocation.
    pub(crate) fn take_calls<'a>(&mut self) -> Vec<CallFact<'a>> {
        std::mem::take(&mut self.spare).into_iter().map(|_| unreachable!("the list is empty")).collect()
    }

    /// Keeps the allocation of a list [`recycle`] emptied.
    pub(crate) fn return_calls(&mut self, calls: Vec<CallFact<'static>>) {
        self.spare = calls;
    }
}

/// Empties a `CallFact` list and detaches it from what it borrowed (same allocation).
pub(crate) fn recycle(mut calls: Vec<CallFact<'_>>) -> Vec<CallFact<'static>> {
    calls.clear();
    calls.into_iter().map(|_| unreachable!("the list is empty")).collect()
}

fn reg_is_vector(reg: RegId) -> bool {
    fd_x86::ISA.reg(reg).is_some_and(|d| d.bits > 64)
}
