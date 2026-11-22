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
use fd_classes::{ClassId, ClassIndex};
use fd_emit::{
    CallFact, Facts, FieldFact, ParamFact, ParamLoc, ResultFact, StructFact, TypeHint, UnsetArg, ValueFact,
    VcallFact, VptrFact,
};

use crate::classtypes::ClassTypes;
use fd_ir::{Inst, RegId};

/// Per call: the call, its ranges in `args`, `results`, `unset`, `stores` and `narrow`, likely,
/// and what it is as a virtual call.
type CallRanges = (Inst, [(u32, u32); 5], bool, Option<VcallFact>, Option<u32>);

/// Per structure: its name's range in `names`, its fields' range in `fields`, its class.
type StructEntry = ((u32, u32), (u32, u32), Option<ClassId>);

/// What the class model adds to the facts (CLASSES.md part 2).
#[derive(Clone, Copy)]
pub(crate) struct ClassCtx<'a> {
    pub index: &'a ClassIndex,
    pub types: &'a ClassTypes,
}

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
    /// Per structure: its name's range in `names`, its fields' range in `fields`, its class.
    structs: Vec<StructEntry>,
    /// (call, virtual call) of the function's virtual calls, sorted.
    vcalls: Vec<(Inst, VcallFact)>,
    /// (call, its receiver: the object passed as the first argument), sorted.
    receivers: Vec<(Inst, Inst)>,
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
    pub vptrs: Vec<VptrFact<'a>>,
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill<'d>(
        &mut self,
        func: &fd_ir::Function,
        abi: &fd_ir::AbiDesc,
        interface: &Interface,
        types: &Types,
        records: &Records,
        classes: Option<ClassCtx<'_>>,
        debug_name: impl Fn(RegId) -> Option<&'d str>,
        copies: fd_opt::Copies<'_>,
    ) {
        self.names.clear();
        self.vcalls.clear();
        self.receivers.clear();
        for v in &types.vcalls {
            // A proven receiver: the function its table's slot holds (the IR calls exactly that
            // slot's value, read-only memory: premise P5).
            let (resolved, table) = classes
                .map(|cx| crate::classtypes::ClassModel { index: cx.index, types: cx.types }.resolve(v))
                .unwrap_or((None, None));
            let (resolved, table) = (resolved.map(fd_core::Va), table.map(|t| t.0));
            self.vcalls.push((v.call, VcallFact { slot: v.slot, resolved, table }));
            self.receivers.push((v.call, v.receiver));
        }
        self.receivers.sort_unstable_by_key(|v| v.0);
        self.vcalls.sort_unstable_by_key(|v| v.0);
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
            // The object a method works on (its class by its roles in the class model): `this`.
            // (A value only passed to a constructor, the return slot of a method returning a
            // class by value, has a class too but is no `this`.)
            let this = types.this_reg.is_some_and(|r| p.loc == Loc::Reg(r))
                && classes.is_some_and(|cx| cx.types.this_class(cx.index, func.va.0).is_some())
                && matches!(ty, Some(TypeHint::Ptr { pointee: Some(view) })
                    if types.views.get(view as usize).is_some_and(|v| v.tag.class_id().is_some()));
            let name = if this { Some("this") } else { p.name };
            self.params.push(ParamFact { loc, ty, name, likely });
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
                    // An integer narrower than the register: its own width; without sign
                    // evidence, signed like C's `int`.
                    let signed = matches!(types.result.kind, Kind::Int | Kind::Unknown)
                        && types.result_sign.unwrap_or(true);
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
        let first_reg = abi.int_args.first().copied();
        for call in &interface.calls {
            let args = interface.call_args(call);
            let starts =
                [self.args.len(), self.results.len(), self.unset.len(), self.stores.len(), self.narrow.len()];
            // A virtual call passes its receiver (the analysis found the object in the first
            // argument register): when the prepared-register guess left it out (it holds the
            // caller's own parameter, passed on), it is the first argument.
            if let Ok(i) = self.receivers.binary_search_by_key(&call.call, |r| r.0)
                && !args.iter().any(|a| matches!(a.loc, Loc::Reg(r) if Some(r) == first_reg))
            {
                self.args.push(self.receivers[i].1);
            }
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
            let vcall = self.vcalls.binary_search_by_key(&call.call, |v| v.0).ok().map(|i| self.vcalls[i].1);
            // A method or structor of a class: its first argument is its object.
            let this_cast = match (call.target, classes) {
                (Some(target), Some(cx)) => cx.types.this_class(cx.index, target.0).map(|c| c.0),
                _ => None,
            };
            self.calls.push((call.call, ranges, likely, vcall, this_cast));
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
        for map in copies.blocks() {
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
            let class = view.tag.class_id().map(ClassId).filter(|_| classes.is_some());
            let class_name = class.zip(classes).map(|(c, cx)| cx.types.tag(c));
            let name = self.push_name(|out| struct_name(out, view.tag, library.or(class_name)));
            let f0 = self.fields.len() as u32;
            for field in types.view_fields(view) {
                // The vtable pointer of a class layout is no integer field (the text reads and
                // writes it through `p->vt`); narrower accesses there print raw.
                if let (Some(c), Some(cx)) = (class, classes)
                    && cx.types.overlaps_vptr(c, field.offset, field.bits)
                {
                    continue;
                }
                let name = self.push_name(|out| match field.name {
                    Some(name) => out.push_str(name),
                    None => field_name(out, field.offset, field.bits),
                });
                let float =
                    field.kind == Kind::Float && field.name.is_none() && matches!(field.bits, 32 | 64);
                self.fields.push((field.offset, field.bits, name, float));
            }
            self.structs.push((name, (f0, self.fields.len() as u32 - f0), class));
        }
    }

    /// One more call fact per copied call, its values those of the copy.
    fn copy_calls(&mut self, copies: fd_opt::Copies<'_>) {
        let originals = self.calls.len();
        for map in copies.blocks() {
            let remap =
                |value: Inst| map.iter().find(|&&(old, _)| old == value).map_or(value, |&(_, new)| new);
            for c in 0..originals {
                let (call, [args, results, unset, stores, narrow], likely, vcall, this_cast) = self.calls[c];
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
                self.calls.push((copy, [args, results, unset, stores, narrow], likely, vcall, this_cast));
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

    /// The vtable pointers of the class layouts last filled, into `vptrs` (which
    /// [`facts`](Self::facts) then borrows), in structure order.
    pub(crate) fn fill_vptrs<'a>(&self, classes: Option<&'a ClassTypes>, vptrs: &mut Vec<VptrFact<'a>>) {
        vptrs.clear();
        let Some(types) = classes else { return };
        for &(_, _, class) in &self.structs {
            if let Some(c) = class {
                types.vptr_facts(c, vptrs);
            }
        }
    }

    /// The facts last filled; `calls` and `structs` are filled with the lists they borrow,
    /// `fields` must come from [`fill_fields`](Self::fill_fields) and `vptrs` from
    /// [`fill_vptrs`](Self::fill_vptrs); `size` is the function's size in bytes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn facts<'a: 'c, 'c: 'b, 'b>(
        &'a self,
        params: &'b mut Vec<ParamFact<'a>>,
        calls: &'b mut Vec<CallFact<'a>>,
        fields: &'c [FieldFact<'a>],
        vptrs: &'c [VptrFact<'c>],
        classes: Option<&ClassTypes>,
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
        for &(call, [args, results, unset, stores, narrow], likely, vcall, this_cast) in &self.calls {
            calls.push(CallFact {
                call,
                args: range(&self.args, args),
                results: range(&self.results, results),
                likely,
                unset: range(&self.unset, unset),
                removable_stores: range(&self.stores, stores),
                narrow: range(&self.narrow, narrow),
                vcall,
                this_cast,
            });
        }
        structs.clear();
        let mut at = 0usize;
        for &(name, (f, n), class) in &self.structs {
            let fields = fields.get(f as usize..(f + n) as usize).unwrap_or(&[]);
            let count = match (class, classes) {
                (Some(c), Some(types)) => types.vptr_count(c),
                _ => 0,
            };
            let own = vptrs.get(at..at + count).unwrap_or(&[]);
            at += count;
            structs.push(StructFact { name: self.name(name), fields, vptrs: own });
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
detach!(detach_vptrs, VptrFact);

/// The C name of a structure: `s_<owner hex>_<index>`, or the library record's name.
pub(crate) fn struct_name(out: &mut String, tag: Tag, library: Option<&str>) {
    match library {
        Some(name) => {
            out.push_str(name.strip_prefix("struct ").or_else(|| name.strip_prefix("union ")).unwrap_or(name))
        }
        None if tag.class_id().is_some() => {
            let _ = write!(out, "class_{}", tag.class_id().unwrap_or(0));
        }
        None => {
            let _ = write!(out, "s_{:x}_{}", tag.owner().0, tag.index());
        }
    }
}

fn reg_is_vector(reg: RegId) -> bool {
    fd_x86::ISA.reg(reg).is_some_and(|d| d.bits > 64)
}
