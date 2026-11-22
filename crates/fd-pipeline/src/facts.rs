//! The analysis's presentation facts as `fd_emit::Facts` (EMIT.md section 6): from the interface
//! stage (`fd_analysis::interface::Interface`, INTERFACE.md section 3) the parameters, the
//! result, every call's arguments and results and the `likely` marks; from the type stage
//! (`fd_analysis::types::Types`, TYPES.md) the types of the parameters, the result and the values
//! the text keeps in variables, and the structures their pointers reach (`p->f0x8_64`).
//!
//! A parameter narrower than its register gets `TypeHint::Int` of its width (fd-emit declares
//! it so when nothing reads more; signed when the type stage says so, else `Bits`), an argument
//! whose location was not found written becomes an `UnsetArg`, a removable prepared
//! stack-argument store a `CallFact::removable_stores` entry, and `Interface::variadic`
//! `Facts::variadic`.
//!
//! What does not map (the header comment's signature line shows it instead):
//! - `CallArgs::variadic_from`: no field;
//! - a 128-bit vector register used as a `double` keeps its vector type;
//! - void because no caller uses the value (`FuncResult::by_demand`) prints like a proven void,
//!   marked `likely`;
//! - the pointee of a pointer that reaches no structure (`uint32_t *`): `TypeHint::Ptr` names a
//!   structure or nothing (`void *`); a structure field's own type (a pointer, a float): fields
//!   print as the unsigned integer of their width, which is what the emitter reads them as.

use std::fmt::Write;

use fd_analysis::interface::{CalleeKind, Evidence, Interface, Loc, ResultKind, ValueClass};
use fd_analysis::types::{Kind, Records, Tag, Types, ValueType, field_name};
use fd_emit::{
    CallFact, Facts, FieldFact, ParamFact, ParamLoc, ResultFact, StructFact, TypeHint, UnsetArg, ValueFact,
};
use fd_ir::{Inst, RegId};

/// Per call: the call, its ranges in `args`, `results`, `unset`, `stores` and `narrow`, likely.
type CallRanges = (Inst, [(u32, u32); 5], bool);

/// Reused buffers of the conversion (one per worker): no allocation in steady state.
#[derive(Default)]
pub(crate) struct FactBuffers {
    params: Vec<ParamFact<'static>>,
    /// Per parameter: the range in `names` of its name from the debug information (empty: none).
    param_names: Vec<(u32, u32)>,
    calls: Vec<CallRanges>,
    args: Vec<Inst>,
    results: Vec<RegId>,
    unset: Vec<UnsetArg>,
    stores: Vec<Inst>,
    narrow: Vec<(RegId, u16)>,
    variadic: bool,
    result: Vec<RegId>,
    result_fact: Option<(bool, Option<TypeHint>, u16)>,
    values: Vec<ValueFact<'static>>,
    /// Per structure: its name's range in `names`, its fields' range in `fields`.
    structs: Vec<((u32, u32), (u32, u32))>,
    /// Per field: offset, width, name range in `names`, a float.
    fields: Vec<(u32, u16, (u32, u32), bool)>,
    names: String,
    /// The allocations of the lists `facts` fills, kept across functions.
    spare: Lists<'static>,
}

/// The lists a `Facts` borrows that borrow the buffers themselves.
#[derive(Default)]
pub(crate) struct Lists<'a> {
    pub params: Vec<ParamFact<'a>>,
    pub calls: Vec<CallFact<'a>>,
    pub fields: Vec<FieldFact<'a>>,
    pub structs: Vec<StructFact<'a>>,
}

fn type_hint(class: ValueClass, bits: u16) -> Option<TypeHint> {
    match class {
        ValueClass::Pointer => Some(TypeHint::Ptr { pointee: None }),
        ValueClass::Float if bits == 32 || bits == 64 => Some(TypeHint::Float),
        _ => None,
    }
}

/// The emitter's hint for a type of the type stage, on a value of `bits` bits.
fn value_hint(vt: &ValueType, bits: u32) -> Option<TypeHint> {
    match vt.kind {
        Kind::Ptr if bits == 64 => Some(TypeHint::Ptr { pointee: vt.pointee }),
        Kind::Float if matches!(bits, 32 | 64) => Some(TypeHint::Float),
        Kind::Int if vt.signed && matches!(bits, 8 | 16 | 32 | 64) => {
            Some(TypeHint::Int { bits: bits as u16, signed: true })
        }
        _ => None,
    }
}

impl FactBuffers {
    /// Converts `interface` and `types` (instruction ids of the analysed function `func`);
    /// `debug_name` gives the name the debug information has for the parameter in an argument
    /// register (a prototype's name wins). `copies` are the blocks copied after the analysis
    /// (`fd_opt::UnthreadScratch::copies`): what is known of an instruction holds for its copy.
    pub(crate) fn fill<'d>(
        &mut self,
        func: &fd_ir::Function,
        interface: &Interface,
        types: &Types,
        records: &Records,
        debug_name: impl Fn(RegId) -> Option<&'d str>,
        copies: (&[(Inst, Inst)], &[(u32, u32)]),
    ) {
        self.names.clear();
        self.params.clear();
        self.param_names.clear();
        for (i, p) in interface.params.iter().enumerate() {
            let loc = match p.loc {
                Loc::Reg(reg) => ParamLoc::Reg(reg),
                Loc::Stack(off) => ParamLoc::Stack(off),
            };
            let bits = match p.loc {
                Loc::Reg(reg) => func.isa().reg(reg).map_or(64, |d| u32::from(d.bits)),
                Loc::Stack(_) => u32::from(p.bits),
            };
            let vt = types.params.get(i);
            let ty = match (p.class, p.loc) {
                // An integer narrower than the 64-bit register: its own width.
                (ValueClass::Int, Loc::Reg(_)) if matches!(p.bits, 8 | 16 | 32) => match vt {
                    Some(vt) if vt.kind == Kind::Int && vt.signed => {
                        Some(TypeHint::Int { bits: p.bits, signed: true })
                    }
                    _ => Some(TypeHint::Bits(p.bits)),
                },
                _ => vt.and_then(|vt| value_hint(vt, bits)).or_else(|| type_hint(p.class, p.bits)),
            };
            let likely = p.evidence == Evidence::Likely;
            self.params.push(ParamFact { loc, ty, name: p.name, likely });
            let debug = match (p.name, p.loc) {
                (None, Loc::Reg(reg)) => debug_name(reg),
                _ => None,
            };
            let range = match debug {
                Some(name) => self.push_name(|out| out.push_str(name)),
                None => (0, 0),
            };
            self.param_names.push(range);
        }
        let shape = interface.result.shape;
        self.result.clear();
        self.result_fact = match (shape.kind, shape.reg) {
            (ResultKind::Value, Some(reg)) => {
                self.result.push(reg);
                let reg_bits = func.isa().reg(reg).map_or(64, |d| u32::from(d.bits));
                let ty = if reg_is_vector(reg) {
                    let class = if shape.bits == 32 || shape.bits == 64 {
                        ValueClass::Float
                    } else {
                        ValueClass::Int
                    };
                    type_hint(class, shape.bits)
                } else if matches!(shape.bits, 8 | 16 | 32) && u32::from(shape.bits) < reg_bits {
                    // An integer narrower than the register: its own width.
                    let signed = types.result.kind == Kind::Int && types.result.signed;
                    Some(if signed {
                        TypeHint::Int { bits: shape.bits, signed }
                    } else {
                        TypeHint::Bits(shape.bits)
                    })
                } else {
                    value_hint(&types.result, reg_bits)
                };
                // A float in a vector register: its own width.
                let bits = if reg_is_vector(reg) && matches!(shape.bits, 32 | 64) { shape.bits } else { 0 };
                Some((shape.evidence == Evidence::Likely, ty, bits))
            }
            (ResultKind::Void, _) => Some((shape.evidence == Evidence::Likely, None, 0)),
            _ => None,
        };
        self.variadic = interface.variadic;
        self.args.clear();
        self.results.clear();
        self.unset.clear();
        self.stores.clear();
        self.narrow.clear();
        self.calls.clear();
        for call in &interface.calls {
            let args = interface.call_args(call);
            let starts =
                [self.args.len(), self.results.len(), self.unset.len(), self.stores.len(), self.narrow.len()];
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
                if let (Loc::Reg(reg), 8 | 16 | 32 | 64) = (arg.loc, arg.bits) {
                    self.narrow.push((reg, arg.bits));
                }
            }
            self.results.extend(call.results.iter().flatten());
            let likely = call.evidence == Evidence::Likely || call.callee == CalleeKind::Unknown;
            let ends =
                [self.args.len(), self.results.len(), self.unset.len(), self.stores.len(), self.narrow.len()];
            let ranges = core::array::from_fn(|k| (starts[k] as u32, (ends[k] - starts[k]) as u32));
            self.calls.push((call.call, ranges, likely));
        }
        self.copy_calls(copies);
        self.calls.sort_unstable_by_key(|c| c.0);

        self.values.clear();
        for &(value, vt) in &types.values {
            let Some(ty) = value_hint(&vt, func.ty(value).bits()) else { continue };
            self.values.push(ValueFact {
                value,
                ty: Some(ty),
                name: None,
                likely: vt.evidence == Evidence::Likely,
            });
        }
        let originals = self.values.len();
        for &(start, len) in copies.1 {
            let map = copies.0.get(start as usize..(start + len) as usize).unwrap_or(&[]);
            for i in 0..originals {
                let fact = self.values[i];
                if let Some(&(_, copy)) = map.iter().find(|&&(old, _)| old == fact.value) {
                    self.values.push(ValueFact { value: copy, ..fact });
                }
            }
        }
        if self.values.len() > originals {
            self.values.sort_unstable_by_key(|fact| fact.value);
        }
        self.structs.clear();
        self.fields.clear();
        for view in &types.views {
            let library = view.tag.record().and_then(|r| records.get(r)).map(|r| r.name);
            let name = self.push_name(|out| struct_name(out, view.tag, library));
            let f0 = self.fields.len() as u32;
            for field in types.view_fields(view) {
                let name = self.push_name(|out| match field.name {
                    Some(name) => out.push_str(name),
                    None => field_name(out, field.offset, field.bits),
                });
                let float =
                    field.kind == Kind::Float && field.name.is_none() && matches!(field.bits, 32 | 64);
                self.fields.push((field.offset, field.bits, name, float));
            }
            self.structs.push((name, (f0, self.fields.len() as u32 - f0)));
        }
    }

    /// One more call fact per copied call, its values those of the copy.
    fn copy_calls(&mut self, (copied, ranges): (&[(Inst, Inst)], &[(u32, u32)])) {
        let originals = self.calls.len();
        for &(start, len) in ranges {
            let map = copied.get(start as usize..(start + len) as usize).unwrap_or(&[]);
            let remap = |value: Inst| map.iter().find(|&&(old, _)| old == value).map_or(value, |&(_, new)| new);
            for c in 0..originals {
                let (call, [args, results, unset, stores, narrow], likely) = self.calls[c];
                let Some(&(_, copy)) = map.iter().find(|&&(old, _)| old == call) else { continue };
                let copied_range = |list: &mut Vec<Inst>, (from, n): (u32, u32)| {
                    let begin = list.len() as u32;
                    for i in from..from + n {
                        let value = remap(list[i as usize]);
                        list.push(value);
                    }
                    (begin, n)
                };
                let args = copied_range(&mut self.args, args);
                let stores = copied_range(&mut self.stores, stores);
                self.calls.push((copy, [args, results, unset, stores, narrow], likely));
            }
        }
    }

    fn push_name(&mut self, write: impl FnOnce(&mut String)) -> (u32, u32) {
        let start = self.names.len();
        write(&mut self.names);
        (start as u32, (self.names.len() - start) as u32)
    }

    fn name(&self, range: (u32, u32)) -> &str {
        self.names.get(range.0 as usize..(range.0 + range.1) as usize).unwrap_or("")
    }

    /// The field facts of the structures last filled, into `fields` (which [`facts`](Self::facts)
    /// then borrows).
    pub(crate) fn fill_fields<'a>(&'a self, fields: &mut Vec<FieldFact<'a>>) {
        fields.clear();
        for &(offset, bits, name, float) in &self.fields {
            fields.push(FieldFact { offset, bits, name: Some(self.name(name)), float });
        }
    }

    /// The facts last filled; `calls` and `structs` are filled with the lists they borrow,
    /// `fields` must come from [`fill_fields`](Self::fill_fields); `size` is the function's size in
    /// bytes.
    pub(crate) fn facts<'a: 'c, 'c: 'b, 'b>(
        &'a self,
        params: &'b mut Vec<ParamFact<'a>>,
        calls: &'b mut Vec<CallFact<'a>>,
        fields: &'c [FieldFact<'a>],
        structs: &'b mut Vec<StructFact<'c>>,
        size: u64,
    ) -> Facts<'b> {
        params.clear();
        for (p, &name) in self.params.iter().zip(&self.param_names) {
            let debug = (name.1 != 0).then(|| self.name(name));
            params.push(ParamFact { name: p.name.or(debug), ..*p });
        }
        calls.clear();
        fn range<T>(list: &[T], (start, len): (u32, u32)) -> &[T] {
            list.get(start as usize..(start + len) as usize).unwrap_or(&[])
        }
        for &(call, [args, results, unset, stores, narrow], likely) in &self.calls {
            calls.push(CallFact {
                call,
                args: range(&self.args, args),
                results: range(&self.results, results),
                likely,
                unset: range(&self.unset, unset),
                removable_stores: range(&self.stores, stores),
                narrow: range(&self.narrow, narrow),
            });
        }
        structs.clear();
        for &(name, (f, n)) in &self.structs {
            let fields = fields.get(f as usize..(f + n) as usize).unwrap_or(&[]);
            structs.push(StructFact { name: self.name(name), fields });
        }
        Facts {
            params: Some(params),
            result: self.result_fact.map(|(likely, ty, bits)| ResultFact {
                regs: &self.result,
                ty,
                bits,
                likely,
            }),
            calls,
            values: &self.values,
            structs,
            size: Some(size),
            variadic: self.variadic,
            ..Facts::default()
        }
    }

    /// Empty lists on the kept allocations (give them back through [`return_lists`]).
    pub(crate) fn take_lists(&mut self) -> Lists<'static> {
        std::mem::take(&mut self.spare)
    }

    /// Keeps the allocations of the lists.
    pub(crate) fn return_lists(&mut self, lists: Lists<'static>) {
        self.spare = lists;
    }
}

/// Empties a list and detaches it from what it borrowed. The element types differ only in their
/// lifetimes, so collecting into the other one reuses the allocation.
macro_rules! detach {
    ($name:ident, $ty:ident) => {
        pub(crate) fn $name(mut list: Vec<$ty<'_>>) -> Vec<$ty<'static>> {
            list.clear();
            list.into_iter().map(|_| unreachable!("the list is empty")).collect()
        }
    };
}
detach!(detach_params, ParamFact);
detach!(detach_calls, CallFact);
detach!(detach_fields, FieldFact);
detach!(detach_structs, StructFact);

/// The C name of a structure: `s_<owner hex>_<index>`, or the library record's name.
pub(crate) fn struct_name(out: &mut String, tag: Tag, library: Option<&str>) {
    match library {
        Some(name) => out.push_str(name.strip_prefix("struct ").unwrap_or(name)),
        None => {
            let _ = write!(out, "s_{:x}_{}", tag.owner().0, tag.index());
        }
    }
}

fn reg_is_vector(reg: RegId) -> bool {
    fd_x86::ISA.reg(reg).is_some_and(|d| d.bits > 64)
}
