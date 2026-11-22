//! The interface stage's presentation (`fd_analysis::interface::Interface`, INTERFACE.md section
//! 3) as `fd_emit::Facts` (EMIT.md section 6): parameters, the result, every call's arguments and
//! results, the `likely` marks.
//!
//! A parameter narrower than its register gets `TypeHint::Int` of its width (fd-emit declares
//! it so when nothing reads more), an argument whose location was not found written becomes an
//! `UnsetArg`, a removable prepared stack-argument store a `CallFact::removable_stores` entry,
//! and `Interface::variadic` `Facts::variadic`.
//!
//! What does not map (the header comment's signature line shows it instead):
//! - `CallArgs::variadic_from`: no field;
//! - void because no caller uses the value (`FuncResult::by_demand`) prints like a proven void,
//!   marked `likely`.

use fd_analysis::interface::{CalleeKind, Evidence, Interface, Loc, ResultKind, ValueClass};
use fd_emit::{CallFact, Facts, ParamFact, ParamLoc, ResultFact, TypeHint, UnsetArg};
use fd_ir::{Inst, RegId};

/// Per call: the call, its ranges in `args`, `results`, `unset` and `stores`, likely.
type CallRanges = (Inst, [(u32, u32); 4], bool);

/// Reused buffers of the conversion (one per worker): no allocation in steady state.
#[derive(Default)]
pub(crate) struct FactBuffers {
    params: Vec<ParamFact<'static>>,
    calls: Vec<CallRanges>,
    args: Vec<Inst>,
    results: Vec<RegId>,
    unset: Vec<UnsetArg>,
    stores: Vec<Inst>,
    variadic: bool,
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
            // An integer narrower than the 64-bit register: its own width.
            let ty = match (p.class, p.loc) {
                (ValueClass::Int, Loc::Reg(_)) if matches!(p.bits, 8 | 16 | 32) => {
                    Some(TypeHint::Bits(p.bits))
                }
                _ => type_hint(p.class, p.bits),
            };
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
        self.variadic = interface.variadic;
        self.args.clear();
        self.results.clear();
        self.unset.clear();
        self.stores.clear();
        self.calls.clear();
        for call in &interface.calls {
            let args = interface.call_args(call);
            let starts = [self.args.len(), self.results.len(), self.unset.len(), self.stores.len()];
            for arg in args {
                match arg.value {
                    Some(value) => self.args.push(value),
                    None => {
                        let loc = match arg.loc {
                            Loc::Reg(reg) => ParamLoc::Reg(reg),
                            Loc::Stack(off) => ParamLoc::Stack(off),
                        };
                        let position = (self.args.len() - starts[0]) as u32;
                        self.unset.push(UnsetArg { position, loc });
                    }
                }
                if let (true, Some(store)) = (arg.store_removable, arg.store) {
                    self.stores.push(store);
                }
            }
            self.results.extend(call.results.iter().flatten());
            let likely = call.evidence == Evidence::Likely || call.callee == CalleeKind::Unknown;
            let ends = [self.args.len(), self.results.len(), self.unset.len(), self.stores.len()];
            let ranges = core::array::from_fn(|k| (starts[k] as u32, (ends[k] - starts[k]) as u32));
            self.calls.push((call.call, ranges, likely));
        }
        self.calls.sort_unstable_by_key(|c| c.0);
    }

    /// The facts last filled, with `calls` (a list from [`take_calls`](Self::take_calls)) filled
    /// in; `size` is the function's size in bytes.
    pub(crate) fn facts<'a: 'b, 'b>(&'a self, calls: &'b mut Vec<CallFact<'a>>, size: u64) -> Facts<'b> {
        calls.clear();
        fn range<T>(list: &[T], (start, len): (u32, u32)) -> &[T] {
            list.get(start as usize..(start + len) as usize).unwrap_or(&[])
        }
        for &(call, [args, results, unset, stores], likely) in &self.calls {
            calls.push(CallFact {
                call,
                args: range(&self.args, args),
                results: range(&self.results, results),
                likely,
                unset: range(&self.unset, unset),
                removable_stores: range(&self.stores, stores),
            });
        }
        Facts {
            params: Some(&self.params),
            result: self.result_fact.map(|(likely, ty)| ResultFact { regs: &self.result, ty, likely }),
            calls,
            size: Some(size),
            variadic: self.variadic,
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
