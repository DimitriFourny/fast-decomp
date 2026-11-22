//! What a call site is known to call: the facts the lifter gets through `fd_x86::CallResolver`
//! and the interface stage through `fd_analysis::interface::CalleeFacts`, from one source so that
//! the two agree (INTERFACE.md section 4).
//!
//! - an import (a call through its slot, of its stub or thunk) with a prototype bound by the
//!   import's identity: the ABI locations of its parameters, its result register, `noreturn`;
//! - a few runtime helpers with their own conventions, by import name (an assumption, marked);
//! - a function of the image whose summary is published and that is not in the caller's own
//!   call-graph cycle: its summary;
//! - anything else: nothing (the ABI's defaults).

use fd_analysis::interface::{
    Callee, CalleeFacts, Evidence, Loc, Proto, ProtoParam, Summary, ValueClass, VarRule,
};
use fd_analysis::types::{CType, Kind, ProtoTypes, Record, RecordField, Records, TypeFacts};
use std::cell::RefCell;

use fd_core::{BlockEnd, FuncGraph, Va};
use fd_discover::{FuncId, Program};
use fd_image::Image;
use fd_ir::{AbiDesc, RegId, RegSet};
use fd_libdata::{ArgRuleKind, Library, Prototype, Scalar, Type, TypeId, TypeTable};
use fd_x86::regs::{R10, R11, RAX, RCX, STATUS_FLAG_SET};
use fd_x86::{CallResolver, CallSpec};
use rustc_hash::FxHashMap;

use crate::worker::Callees;

/// One import's call facts.
#[derive(Clone, Copy, Debug)]
struct ImportSpec {
    name: &'static str,
    /// `ImportSpecs::params[params.0 .. params.0 + params.1]`.
    params: (u32, u32),
    /// `ImportSpecs::reads[...]`: the call's read list (without the stack pointer).
    reads: (u32, u32),
    read_set: RegSet,
    writes: RegSet,
    clobbers: RegSet,
    noreturn: bool,
    variadic: bool,
    rule: Option<VarRule>,
    result: Option<(RegId, u16, ValueClass)>,
    /// Proven when bound by identity (a library or symbol version says which library it is);
    /// name evidence otherwise.
    evidence: Evidence,
    /// The lifter uses these sets: an identity-bound prototype, or a runtime helper (an assumption
    /// by name, recorded as such). A name-only prototype serves the presentation only.
    lift: bool,
    /// `ImportSpecs::ctypes[..]`: the C types of the parameters, as the type stage reads them.
    ctypes: (u32, u32),
    ret_ctype: Option<CType>,
}

/// The call facts of every import of the image, built once per session.
#[derive(Default)]
pub struct ImportSpecs {
    specs: Vec<Option<ImportSpec>>,
    own: Vec<ImportSpec>,
    /// Functions of the image recognised as runtime helpers, sorted by function.
    helpers: Vec<(FuncId, ImportSpec)>,
    params: Vec<ProtoParam>,
    reads: Vec<RegId>,
    ctypes: Vec<CType>,
    /// The library records the prototypes' pointers reach, copied (`TYPES.md`).
    records: Records,
}

/// Runtime helpers with their own register conventions, by import name: (name, reads, clobbers
/// besides the status flags, noreturn). Everything else is preserved and nothing is written.
const HELPERS: &[(&str, &[RegId], &[RegId], bool)] = &[
    // Stack probes: the size in `rax`; MSVC's uses `r10` and `r11`, mingw's saves what it uses.
    ("__chkstk", &[RAX], &[R10, R11], false),
    ("___chkstk_ms", &[RAX], &[R10, R11], false),
    ("__chkstk_ms", &[RAX], &[R10, R11], false),
    ("_alloca_probe", &[RAX], &[R10, R11], false),
    ("__alloca_probe", &[RAX], &[R10, R11], false),
    // MSVC's cookie check: the cookie in `rcx`, which it rotates; it fails into a noreturn report.
    ("__security_check_cookie", &[RCX], &[RCX], false),
    ("__stack_chk_fail", &[], &[], true),
];

impl ImportSpecs {
    pub fn build(image: &Image, library: Option<&'static Library>, abi: &AbiDesc) -> ImportSpecs {
        let mut out = ImportSpecs::default();
        let (dflt_writes, dflt_clobbers) = fd_x86::call_sets(abi);
        for import in image.imports() {
            let name = import.name.strip_prefix("__imp_").unwrap_or(import.name);
            let helper = HELPERS.iter().find(|h| h.0 == name);
            let spec = if let Some(helper) = helper {
                Some(out.helper_spec(helper, abi))
            } else {
                let lib = (!import.library.is_empty()).then_some(import.library);
                let versioned;
                let lookup_name = if import.version.is_empty() {
                    import.name
                } else {
                    versioned = format!("{}@{}", import.name, import.version);
                    versioned.as_str()
                };
                let identity = lib.is_some() || !import.version.is_empty();
                library.and_then(|library| {
                    let proto = library.lookup(lookup_name, lib)?;
                    out.place(library, proto, abi, identity, (dflt_writes, dflt_clobbers))
                })
            };
            out.specs.push(spec);
        }
        out
    }

    /// The call spec of a runtime helper of [`HELPERS`].
    fn helper_spec(
        &mut self,
        helper: &(&'static str, &[RegId], &[RegId], bool),
        abi: &AbiDesc,
    ) -> ImportSpec {
        let &(name, reads, clobbers, noreturn) = helper;
        let start = self.reads.len() as u32;
        self.reads.extend_from_slice(reads);
        let mut clobbers = RegSet::from_regs(clobbers).union(STATUS_FLAG_SET);
        if noreturn {
            clobbers = abi.call_clobbers;
        }
        ImportSpec {
            name,
            params: (self.params.len() as u32, 0),
            reads: (start, reads.len() as u32),
            read_set: RegSet::from_regs(reads),
            writes: RegSet::EMPTY,
            clobbers,
            noreturn,
            variadic: false,
            rule: None,
            result: None,
            // A name (or the code's first instruction) says which helper it is; nothing checks
            // the rest of the code behind it.
            evidence: Evidence::Likely,
            lift: true,
            ctypes: (self.ctypes.len() as u32, 0),
            ret_ctype: None,
        }
    }

    /// Functions of the image recognised as runtime helpers without a name: a statically linked
    /// `__security_check_cookie` (`AnalysisFacts`). A call of one gets the helper's effect
    /// instead of the function's summary: when it returns, the check passed, and its passing path
    /// touches nothing but `rcx` and the flags (the failing one ends in `__report_gsfailure`,
    /// whose `TerminateProcess` of the current process the summary cannot know does not return).
    pub fn recognise_helpers(&mut self, program: &Program, cookie_checks: &[Va], abi: &AbiDesc) {
        let Some(helper) = HELPERS.iter().find(|h| h.0 == "__security_check_cookie") else { return };
        for &va in cookie_checks {
            if let Some(id) = program.function_at(va)
                && program.function(id).thunk_import().is_none()
            {
                let spec = self.helper_spec(helper, abi);
                self.helpers.push((id, spec));
            }
        }
        self.helpers.sort_unstable_by_key(|h| h.0);
    }

    fn helper_of(&self, id: FuncId) -> Option<&ImportSpec> {
        let at = self.helpers.binary_search_by_key(&id, |h| h.0).ok()?;
        Some(&self.helpers[at].1)
    }

    /// Places a prototype on the ABI; `None` when a parameter or the result cannot be classified
    /// simply (records by value, `long double`, an unknown type): the call keeps the defaults.
    fn place(
        &mut self,
        library: &'static Library,
        proto: &'static Prototype,
        abi: &AbiDesc,
        identity: bool,
        dflt: (RegSet, RegSet),
    ) -> Option<ImportSpec> {
        if proto.convention != fd_libdata::CallConv::Default {
            return None;
        }
        let types = library.types(proto);
        let params_start = self.params.len();
        let reads_start = self.reads.len();
        let ctypes_start = self.ctypes.len();
        let rollback = |this: &mut ImportSpecs| {
            this.params.truncate(params_start);
            this.reads.truncate(reads_start);
            this.ctypes.truncate(ctypes_start);
        };
        let rab = i64::from(abi.return_address_bytes);
        let first_stack = rab + i64::from(abi.shadow_space);
        let (mut ints, mut vecs, mut stack) = (0usize, 0usize, 0i64);
        for param in library.params(proto) {
            let Some((class, bits)) = classify(types, library, param.ty, abi) else {
                rollback(self);
                return None;
            };
            let reg = if abi.args_share_positions {
                let pos = ints.max(vecs);
                ints = pos + 1;
                vecs = pos + 1;
                if class == ValueClass::Float { abi.vec_args.get(pos) } else { abi.int_args.get(pos) }
            } else if class == ValueClass::Float {
                vecs += 1;
                abi.vec_args.get(vecs - 1)
            } else {
                ints += 1;
                abi.int_args.get(ints - 1)
            };
            let loc = match reg {
                Some(&reg) => {
                    self.reads.push(reg);
                    Loc::Reg(reg)
                }
                None => {
                    stack += 1;
                    Loc::Stack(first_stack + 8 * (stack - 1))
                }
            };
            self.params.push(ProtoParam { loc, bits, class, name: param.name });
            let ctype = self.ctype(library, types, param.ty);
            self.ctypes.push(ctype);
        }
        if proto.variadic {
            // Every further candidate register may carry an argument; System V passes the number
            // of vector registers used in `al`.
            let int_from = ints.min(abi.int_args.len());
            let vec_from = vecs.min(abi.vec_args.len());
            self.reads.extend_from_slice(&abi.int_args[int_from..]);
            self.reads.extend_from_slice(&abi.vec_args[vec_from..]);
            if !abi.args_share_positions {
                self.reads.push(RAX);
            }
        }
        let result = match types.get(proto.ret) {
            Type::Void => None,
            _ => match classify(types, library, proto.ret, abi) {
                Some((ValueClass::Float, bits)) => Some((*abi.vec_results.first()?, bits, ValueClass::Float)),
                Some((class, bits)) => Some((*abi.int_results.first()?, bits, class)),
                None => {
                    rollback(self);
                    return None;
                }
            },
        };
        let rule = proto.arg_rule.map(|rule| match rule.kind {
            ArgRuleKind::PrintfFormat => VarRule::Printf(rule.param),
            ArgRuleKind::ScanfFormat => VarRule::Scanf(rule.param),
            // `O_CREAT | O_TMPFILE` on Linux; `_O_CREAT` for the Windows CRT.
            ArgRuleKind::OpenFlags => VarRule::OpenFlags(
                rule.param,
                if abi.args_share_positions { 0x100 } else { 0x40 | 0x41_0000 },
            ),
        });
        let ret_ctype = result.map(|_| self.ctype(library, types, proto.ret));
        let reads = &self.reads[reads_start..];
        let read_set = RegSet::from_regs(reads);
        let (writes, clobbers) = if identity {
            let writes = result.map_or(RegSet::EMPTY, |(reg, _, _)| RegSet::from_regs(&[reg]));
            (writes, abi.call_clobbers.difference(writes))
        } else {
            dflt
        };
        Some(ImportSpec {
            name: proto.name,
            params: (params_start as u32, (self.params.len() - params_start) as u32),
            reads: (reads_start as u32, (self.reads.len() - reads_start) as u32),
            read_set,
            writes,
            clobbers,
            noreturn: proto.noreturn,
            variadic: proto.variadic,
            rule,
            result,
            evidence: if identity { Evidence::Proven } else { Evidence::Likely },
            lift: identity,
            ctypes: (ctypes_start as u32, (self.ctypes.len() - ctypes_start) as u32),
            ret_ctype,
        })
    }

    /// A C type as the type stage reads it: its kind, signedness, and the library record a
    /// pointer reaches (copied into `records` on first use).
    fn ctype(&mut self, library: &'static Library, types: &TypeTable, ty: TypeId) -> CType {
        match types.scalar(ty) {
            Some(Scalar::Int { signed, .. }) => CType { kind: Kind::Int, signed, record: None },
            Some(Scalar::Float { .. }) => CType { kind: Kind::Float, signed: false, record: None },
            Some(Scalar::Pointer) => {
                let to = match types.get(types.strip_typedefs(ty)) {
                    Type::Pointer { to, .. } => Some(to),
                    _ => None,
                };
                let record =
                    to.and_then(|to| library.record_of(types, to)).and_then(|r| self.record(library, r));
                CType { kind: Kind::Ptr, signed: false, record }
            }
            None => CType::default(),
        }
    }

    /// The index of `record` in `records`, copying it there first.
    fn record(&mut self, library: &'static Library, record: &fd_libdata::Record) -> Option<u32> {
        if let Some(i) = self.records.records.iter().position(|r| r.name == record.name) {
            return Some(i as u32);
        }
        let size = record.size?;
        let start = self.records.fields.len() as u32;
        let field_types = library.record_types();
        for field in library.fields(record) {
            let bits = match field_types.scalar(field.ty) {
                Some(Scalar::Int { bits, .. } | Scalar::Float { bits }) => bits as u16,
                Some(Scalar::Pointer) => 64,
                None => 0,
            };
            self.records.fields.push(RecordField { name: field.name, offset: field.offset, bits });
        }
        let len = self.records.fields.len() as u32 - start;
        self.records.records.push(Record { name: record.name, size, fields: (start, len) });
        Some(self.records.records.len() as u32 - 1)
    }

    /// The library records the prototypes use.
    pub(crate) fn records(&self) -> &Records {
        &self.records
    }

    fn proto_types(&self, spec: &ImportSpec) -> ProtoTypes<'_> {
        let (start, len) = (spec.ctypes.0 as usize, spec.ctypes.1 as usize);
        ProtoTypes { params: self.ctypes.get(start..start + len).unwrap_or(&[]), result: spec.ret_ctype }
    }

    /// The C types of the function's own prototype (see [`own_prototypes`](Self::own_prototypes)).
    pub(crate) fn own_types(&self, index: u32) -> Option<ProtoTypes<'_>> {
        self.own.get(index as usize).map(|spec| self.proto_types(spec))
    }

    fn proto(&self, spec: &ImportSpec) -> Proto<'_> {
        let (start, len) = (spec.params.0 as usize, spec.params.1 as usize);
        Proto {
            name: spec.name,
            params: self.params.get(start..start + len).unwrap_or(&[]),
            variadic: spec.variadic,
            rule: spec.rule,
            result: spec.result,
            noreturn: spec.noreturn,
            lifted: spec.lift,
            reads: spec.read_set,
            writes: spec.writes,
            clobbers: spec.clobbers,
        }
    }

    fn reads(&self, spec: &ImportSpec) -> &[RegId] {
        let (start, len) = (spec.reads.0 as usize, spec.reads.1 as usize);
        self.reads.get(start..start + len).unwrap_or(&[])
    }

    fn get(&self, import: u32) -> Option<&ImportSpec> {
        self.specs.get(import as usize)?.as_ref()
    }

    /// The prototypes of the image's own functions whose symbol name a library declares (name
    /// evidence only: statically linked C runtime functions), sorted by function.
    pub fn own_prototypes(
        &mut self,
        program: &Program,
        image: &Image,
        library: Option<&'static Library>,
        abi: &AbiDesc,
    ) -> Vec<(FuncId, u32)> {
        let Some(library) = library else { return Vec::new() };
        let mut out = Vec::new();
        let dflt = fd_x86::call_sets(abi);
        let mut exports: Vec<u64> = image.exports().filter_map(|e| e.va).collect();
        exports.sort_unstable();
        for f in program.functions() {
            if f.thunk_import().is_some() {
                continue;
            }
            let Some(name) = f.name() else { continue };
            let Some(proto) = library.lookup_c_name(name) else { continue };
            // A file-local symbol is the program's own function whatever its name.
            let global = exports.binary_search(&f.entry().0).is_ok()
                || image
                    .symbols_at(f.entry().0)
                    .any(|s| s.name == name && s.binding != fd_image::Binding::Local);
            if !global {
                continue;
            }
            if let Some(spec) = self.place(library, proto, abi, false, dflt) {
                out.push((f.id(), self.own.len() as u32));
                self.own.push(spec);
            }
        }
        out
    }

    /// The function's own prototype (see [`own_prototypes`](Self::own_prototypes)).
    pub(crate) fn own(&self, index: u32) -> Option<Proto<'_>> {
        self.own.get(index as usize).map(|spec| self.proto(spec))
    }
}

/// The register class and width of a C type passed in one register; `None` for what does not
/// fit simply (records and arrays by value, `long double`, anything wider).
fn classify(types: &TypeTable, _library: &Library, ty: TypeId, _abi: &AbiDesc) -> Option<(ValueClass, u16)> {
    match types.scalar(ty)? {
        Scalar::Int { bits, .. } if bits <= 64 => Some((ValueClass::Int, bits as u16)),
        Scalar::Float { bits } if bits == 32 || bits == 64 => Some((ValueClass::Float, bits as u16)),
        Scalar::Pointer => Some((ValueClass::Pointer, 64)),
        _ => None,
    }
}

/// Per-worker state of the resolver: the read lists of the direct callees of the function being
/// lifted.
#[derive(Default)]
pub(crate) struct ResolverBuffers {
    /// (callee, start and length in `pool`), sorted by callee.
    direct: Vec<(FuncId, u32, u32)>,
    pool: Vec<RegId>,
    /// What each (site, target) the stages asked about calls: the lifter and the analysis ask
    /// about every site about a dozen times, and the answer takes two searches of program-wide
    /// tables. Valid for the function `prepare` ran for (its callees' summaries do not change
    /// while it is processed: they are complete or, inside its component, unknown).
    memo: RefCell<FxHashMap<(u64, u64), Memo>>,
}

/// A [`Target`] without its references.
#[derive(Clone, Copy)]
enum Memo {
    Import(u32),
    Helper(FuncId),
    Function(FuncId),
    Unknown,
}

/// The facts of one function's call sites.
pub(crate) struct Resolver<'a> {
    program: &'a Program,
    abi: &'static AbiDesc,
    imports: &'a ImportSpecs,
    callees: Option<Callees<'a>>,
    /// The function's own call-graph component: its members' summaries are unknown by design.
    component: Option<u32>,
    buffers: &'a ResolverBuffers,
}

/// What a site calls, before it is turned into one of the two answers.
enum Target<'a> {
    Import(&'a ImportSpec),
    Function(FuncId, &'a Summary),
    Unknown,
}

impl ResolverBuffers {
    /// Prepares the read lists of the direct callees of `graph` that have a known summary.
    pub(crate) fn prepare(
        &mut self,
        graph: &FuncGraph,
        program: &Program,
        abi: &AbiDesc,
        callees: Option<Callees<'_>>,
        component: Option<u32>,
    ) {
        self.direct.clear();
        self.pool.clear();
        self.memo.get_mut().clear();
        let Some(callees) = callees else { return };
        let add = |target: Va, this: &mut ResolverBuffers| {
            let Some(id) = program.function_at(target) else { return };
            if callees.schedule.component_of(id) == component
                || this.direct.iter().any(|d| d.0 == id)
                || program.function(id).thunk_import().is_some()
            {
                return;
            }
            let Some(summary) = callees.summaries[id.index()].get().filter(|s| s.known) else { return };
            let start = this.pool.len() as u32;
            ordered_reads(abi, summary.reads, &mut this.pool);
            this.direct.push((id, start, this.pool.len() as u32 - start));
        };
        for call in graph.all_calls() {
            if let Some(target) = call.target {
                add(target, self);
            }
        }
        for block in graph.blocks().iter() {
            match block.end_kind {
                BlockEnd::TailCall { target: Some(target) }
                | BlockEnd::CondTailCall { target }
                | BlockEnd::FallOut { target }
                | BlockEnd::CondFallOut { target } => add(target, self),
                _ => {}
            }
        }
        self.direct.sort_unstable_by_key(|d| d.0);
    }
}

/// `reads` as a snapshot list: integer argument registers in order, vector argument registers in
/// order, then the rest by increasing id.
fn ordered_reads(abi: &AbiDesc, reads: RegSet, out: &mut Vec<RegId>) {
    let mut rest = reads;
    for &reg in abi.int_args.iter().chain(abi.vec_args) {
        if rest.remove(reg) {
            out.push(reg);
        }
    }
    out.extend(rest.iter());
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(
        program: &'a Program,
        abi: &'static AbiDesc,
        imports: &'a ImportSpecs,
        callees: Option<Callees<'a>>,
        component: Option<u32>,
        buffers: &'a ResolverBuffers,
    ) -> Self {
        Resolver { program, abi, imports, callees, component, buffers }
    }

    fn target(&self, site: Va, target: Option<Va>) -> Target<'a> {
        // `u64::MAX` is no code address: it stands for "no static target".
        let key = (site.0, target.map_or(u64::MAX, |t| t.0));
        let memo = self.buffers.memo.borrow().get(&key).copied();
        let memo = memo.unwrap_or_else(|| {
            let memo = self.classify(site, target);
            self.buffers.memo.borrow_mut().insert(key, memo);
            memo
        });
        match memo {
            Memo::Import(import) => self.imports.get(import).map_or(Target::Unknown, Target::Import),
            Memo::Helper(id) => self.imports.helper_of(id).map_or(Target::Unknown, Target::Import),
            Memo::Function(id) => match self.callees.and_then(|c| c.summaries[id.index()].get()) {
                Some(summary) => Target::Function(id, summary),
                None => Target::Unknown,
            },
            Memo::Unknown => Target::Unknown,
        }
    }

    fn classify(&self, site: Va, target: Option<Va>) -> Memo {
        if let Some(import) = self.program.import_at(site) {
            return Memo::Import(import);
        }
        let Some(id) = target.and_then(|t| self.program.function_at(t)) else { return Memo::Unknown };
        if let Some(import) = self.program.function(id).thunk_import() {
            return Memo::Import(import);
        }
        if self.imports.helper_of(id).is_some() {
            return Memo::Helper(id);
        }
        let Some(callees) = self.callees else { return Memo::Unknown };
        if callees.schedule.component_of(id) == self.component {
            return Memo::Unknown;
        }
        match callees.summaries[id.index()].get() {
            Some(summary) if summary.known => Memo::Function(id),
            _ => Memo::Unknown,
        }
    }
}

impl CallResolver for Resolver<'_> {
    fn resolve(&self, site: Va, target: Option<Va>, _tail: bool) -> Option<CallSpec<'_>> {
        match self.target(site, target) {
            Target::Import(spec) if spec.lift => Some(CallSpec {
                reads: self.imports.reads(spec),
                writes: spec.writes,
                clobbers: spec.clobbers,
                noreturn: spec.noreturn,
            }),
            Target::Function(id, summary) => {
                let at = self.buffers.direct.binary_search_by_key(&id, |d| d.0).ok()?;
                let (_, start, len) = self.buffers.direct[at];
                let reads = self.buffers.pool.get(start as usize..(start + len) as usize)?;
                Some(CallSpec {
                    reads,
                    writes: summary.writes,
                    clobbers: summary.clobbers,
                    noreturn: summary.noreturn,
                })
            }
            _ => None,
        }
    }
}

impl TypeFacts for Resolver<'_> {
    fn call_types(&self, site: Va, target: Option<Va>) -> Option<ProtoTypes<'_>> {
        match self.target(site, target) {
            Target::Import(spec) => Some(self.imports.proto_types(spec)),
            _ => None,
        }
    }
}

impl CalleeFacts for Resolver<'_> {
    fn callee(&self, site: Va, target: Option<Va>) -> Callee<'_> {
        match self.target(site, target) {
            Target::Import(spec) => {
                let mut proto = self.imports.proto(spec);
                if !spec.lift {
                    // The call was lifted with the defaults.
                    let (writes, clobbers) = fd_x86::call_sets(self.abi);
                    proto.writes = writes;
                    proto.clobbers = clobbers;
                    proto.reads =
                        RegSet::from_regs(self.abi.int_args).union(RegSet::from_regs(self.abi.vec_args));
                }
                Callee::Proto(proto, spec.evidence)
            }
            Target::Function(id, summary) => {
                // Only a summary the lifter used (see `ResolverBuffers::prepare`).
                if self.buffers.direct.binary_search_by_key(&id, |d| d.0).is_ok() {
                    Callee::Summary(summary, Evidence::Proven)
                } else {
                    Callee::Unknown
                }
            }
            Target::Unknown => Callee::Unknown,
        }
    }
}
