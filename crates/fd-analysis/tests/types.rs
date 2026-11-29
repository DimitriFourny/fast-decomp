//! Rules of the type stage (TYPES.md) on functions in the IR text form, System V registers: the
//! kinds of values, parameters and results, the structure views and their fields, the tags
//! callers adopt and the merges they record, and the whole-program merge. Every case also runs
//! the stack and interface stages before it (`fd_analysis::analyze`), as the pipeline does.

mod support;

use fd_analysis::interface::{
    Callee, CalleeFacts, Evidence, InterfaceContext, Loc, Proto, ProtoParam, Summary, ValueClass,
};
use fd_analysis::stack::StackContext;
use fd_analysis::types::unify::{TypeRecord, unify};
use fd_analysis::types::{
    CType, Kind, ObjectKey, ObjectPass, ProtoTypes, Record, RecordField, Records, Tag, TypeContext,
    TypeFacts, TypeShape, Types, ValueType,
};
use fd_analysis::{AnalysisScratch, Context, Facts, analyze};
use fd_ir::{Inst, RegId, RegSet, Va, verify};
use fd_x86::regs::*;
use support::{SYSV, canonical, function};

/// A prototype: target, placed parameters, result, the parameters' and the result's C types.
type TestProto = (u64, Vec<ProtoParam>, Option<(RegId, u16, ValueClass)>, Vec<CType>, Option<CType>);

/// A test view: its tag and its fields (offset, width, kind, pointee).
type TestView<'a> = (Tag, &'a [(u32, u16, Kind, Tag)]);

/// What the tests' callees are, by static target.
#[derive(Default)]
struct Callees {
    summaries: Vec<(u64, Summary)>,
    protos: Vec<TestProto>,
}

impl CalleeFacts for Callees {
    fn callee(&self, _site: Va, target: Option<Va>, _tail: bool) -> Callee<'_> {
        let Some(t) = target else { return Callee::Unknown };
        if let Some((_, s)) = self.summaries.iter().find(|(a, _)| *a == t.0) {
            return Callee::Summary(s, Evidence::Proven);
        }
        if let Some((_, params, result, _, _)) = self.protos.iter().find(|p| p.0 == t.0) {
            let reads = RegSet::from_regs(&SYSV.int_args[..params.len()]);
            let writes = result.map_or(RegSet::EMPTY, |r| RegSet::from_regs(&[r.0]));
            let proto = Proto {
                name: "proto",
                params,
                variadic: false,
                rule: None,
                result: *result,
                noreturn: false,
                lifted: true,
                reads,
                writes,
                clobbers: SYSV.call_clobbers.difference(writes),
            };
            return Callee::Proto(proto, Evidence::Proven);
        }
        Callee::Unknown
    }
}

impl TypeFacts for Callees {
    fn call_types(&self, _site: Va, target: Option<Va>) -> Option<ProtoTypes<'_>> {
        let t = target?;
        let (_, _, _, params, result) = self.protos.iter().find(|p| p.0 == t.0)?;
        Some(ProtoTypes { params, result: *result })
    }
}

/// A prototype on System V whose parameters are 64-bit values of the given classes in the
/// integer registers.
fn proto(
    callees: &mut Callees,
    at: u64,
    params: &[(ValueClass, CType)],
    result: Option<(ValueClass, CType)>,
) {
    let placed = params
        .iter()
        .enumerate()
        .map(|(i, &(class, _))| ProtoParam { loc: Loc::Reg(SYSV.int_args[i]), bits: 64, class, name: "p" })
        .collect();
    let ctypes = params.iter().map(|p| p.1).collect();
    callees.protos.push((at, placed, result.map(|(c, _)| (RAX, 64, c)), ctypes, result.map(|r| r.1)));
}

struct Run {
    facts: Facts,
    text: String,
    body: String,
}

/// The instruction id the parser gives the value written `v<n>` in `body`: ids follow the text
/// order of instruction lines and block parameters.
fn id_of(body: &str, n: u32) -> Inst {
    let mut next = 0u32;
    let want = format!("v{n}");
    for line in body.trim().lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('b') && line.ends_with(':') {
            if let (Some(open), Some(close)) = (line.find('('), line.rfind(')')) {
                for param in line[open + 1..close].split(',') {
                    if param.trim().split(':').next() == Some(want.as_str()) {
                        return Inst::from_u32(next);
                    }
                    next += 1;
                }
            }
            continue;
        }
        let name = line.split([':', ' ']).next().unwrap_or("");
        if name == want {
            return Inst::from_u32(next);
        }
        next += 1;
    }
    panic!("v{n} is not defined");
}

fn run_full(body: &str, callees: &Callees, records: Option<&Records>) -> Run {
    run_with_address(body, callees, records, None)
}

fn run_with_address(
    body: &str,
    callees: &Callees,
    records: Option<&Records>,
    address: Option<&dyn Fn(Va, u64) -> bool>,
) -> Run {
    let before = function(body);
    if let Err(v) = verify(&before) {
        panic!("input does not verify: {}\n{}", v[0], canonical(&before));
    }
    let mut work = before.clone();
    let mut facts = Facts::default();
    let mut scratch = AnalysisScratch::new();
    let ctx = Context {
        stack: StackContext::default(),
        interface: InterfaceContext {
            callees: Some(callees),
            unknown_call: Some(fd_x86::call_sets(&SYSV)),
            ..InterfaceContext::default()
        },
        types: TypeContext { facts: Some(callees), records, address, ..TypeContext::default() },
    };
    analyze(&mut work, &SYSV, &ctx, &mut facts, &mut scratch);
    Run { text: canonical(&work), facts, body: body.to_string() }
}

fn run(body: &str) -> Run {
    run_full(body, &Callees::default(), None)
}

impl Run {
    fn types(&self) -> &Types {
        &self.facts.types
    }

    /// The type of the value `v<n>` (unknown when not listed).
    fn value(&self, n: u32) -> ValueType {
        self.types().value(id_of(&self.body, n)).unwrap_or(ValueType::UNKNOWN)
    }

    fn param(&self, reg: RegId) -> ValueType {
        let i = self.facts.interface.params.iter().position(|p| p.loc == Loc::Reg(reg));
        i.and_then(|i| self.types().params.get(i).copied()).unwrap_or(ValueType::UNKNOWN)
    }

    /// (offset, bits) of the fields of view `view`.
    fn fields(&self, view: u32) -> Vec<(u32, u16)> {
        let t = self.types();
        t.views
            .get(view as usize)
            .map_or(Vec::new(), |v| t.view_fields(v).iter().map(|f| (f.offset, f.bits)).collect())
    }

    fn shape(&self) -> TypeShape {
        self.facts.summary.types
    }

    #[track_caller]
    fn view_of_param(&self, reg: RegId) -> u32 {
        self.param(reg)
            .pointee
            .unwrap_or_else(|| panic!("no structure for {reg:?}: {:#?}\n{}", self.types(), self.text))
    }
}

// ---------------------------------------------------------------------------------------------
// Kinds.

/// A parameter read through at two offsets is a pointer to a structure with two fields; the
/// loaded integer it adds is not.
#[test]
fn loads_make_a_structure_pointer() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:32 = load v0
          v3:64 = const 0x10
          v4:64 = add v0, v3
          v5:64 = load v4
          v6:64 = zext v2
          v7:64 = add v5, v6
          v8:64 = const 8
          v9:64 = add v1, v8
          return [rax=v7, rsp=v9]
        ");
    let p = r.param(RDI);
    assert_eq!((p.kind, p.evidence), (Kind::Ptr, Evidence::Proven));
    let view = r.view_of_param(RDI);
    assert_eq!(r.fields(view), vec![(0, 32), (0x10, 64)]);
    assert_eq!(r.types().views[view as usize].tag, Tag::new(Va(0x1000), 0).unwrap());
    assert_eq!(r.value(5).kind, Kind::Unknown);
    let shape = r.shape();
    assert_eq!(shape.kind(0), Kind::Ptr);
    assert_eq!(shape.tag(0), Tag::new(Va(0x1000), 0).unwrap());
}

/// One access at offset 0 makes a pointer, not a structure; a store through `p + 8` alone does.
#[test]
fn a_single_access_at_zero_is_no_structure() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:32 = load v0
          v4:64 = const 8
          v5:64 = add v2, v4
          store v5, v3
          v9:64 = add v1, v4
          return [rsp=v9]
        ");
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
    assert_eq!(r.param(RDI).pointee, None);
    let view = r.view_of_param(RSI);
    assert_eq!(r.fields(view), vec![(8, 32)]);
    assert!(r.types().view_fields(&r.types().views[view as usize])[0].written);
}

/// Float operations make floats; signed comparisons make signed integers; an unsigned
/// comparison on the same value makes it plain.
#[test]
fn float_and_signed_kinds() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = load v0
          v4:64 = fadd v3, v3
          v5:32 = trunc v2
          v6:32 = const 5
          v7:1 = slt v5, v6
          v8:64 = select v7, v4, v3
          v10:1 = ult v2, v2
          v11:64 = zext v10
          store v0, v11
          store v0, v8
          v12:64 = const 8
          v13:64 = add v1, v12
          return [rsp=v13]
        ");
    assert_eq!(r.value(4).kind, Kind::Float);
    assert_eq!(r.value(8).kind, Kind::Float);
    let t = r.value(5);
    assert_eq!((t.kind, t.signed), (Kind::Int, true));
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
}

/// A 32-bit result returned zero-extended in `rax` has the sign of the narrow value: here one
/// compared signed. A returned value without sign evidence does not cancel it.
#[test]
fn a_narrow_result_has_the_sign_of_the_narrow_value() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:32 = trunc v0
          v3:32 = const 0
          v4:1 = slt v2, v3
          branch v4, b1, b2
        b1:
          v5:64 = zext v2
          v6:64 = const 8
          v7:64 = add v1, v6
          return [rax=v5, rsp=v7]
        b2:
          v8:32 = load v0
          v9:64 = zext v8
          v10:64 = const 8
          v11:64 = add v1, v10
          return [rax=v9, rsp=v11]
        ");
    // The second exit's value has no evidence at all: the kinds do not agree, the sign does.
    assert_eq!(r.types().result_sign, Some(true), "{}", r.text);
}

/// A cursor that starts at an address of the image (a `rep stos` after `lea rdi, [table]`) and
/// steps by a constant is a pointer, not a counter.
#[test]
fn a_cursor_from_an_image_address_is_a_pointer() {
    let body = "
        b0:
          v0:64 = entryreg rsp
          v1:64 = const 0x140010000
          v2:64 = const 0
          jump b1(v1, v2)
        b1(v3:64, v4:64):
          v5:8 = const 0
          store v3, v5
          v6:64 = const 1
          v7:64 = add v3, v6
          v8:64 = add v4, v6
          v9:64 = const 16
          v10:1 = ult v8, v9
          branch v10, b1(v7, v8), b2
        b2:
          v11:64 = const 8
          v12:64 = add v0, v11
          return [rsp=v12]
        ";
    let image = |_: Va, value: u64| value == 0x1_4001_0000;
    let r = run_with_address(body, &Callees::default(), None, Some(&image));
    assert_eq!(r.value(3).kind, Kind::Ptr, "{}", r.text);
    // Without the image's word it looks like a counter that starts at a constant.
    let r = run(body);
    assert_ne!(r.value(3).kind, Kind::Ptr, "{}", r.text);
}

/// A value used both as an address and as a float operand is an integer (a conflict, counted).
#[test]
fn conflicting_evidence_is_an_integer() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = load v0
          v3:64 = fadd v0, v2
          store v0, v3
          v12:64 = const 8
          v13:64 = add v1, v12
          return [rsp=v13]
        ");
    assert_eq!(r.param(RDI).kind, Kind::Int);
    assert!(r.types().stats.conflicts >= 1);
}

/// `p + 8` of a pointer is a pointer; `p - q` of two pointers is an integer; a value compared
/// for equality with a pointer is a pointer.
#[test]
fn pointer_arithmetic() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = entryreg rdx
          v4:8 = load v0
          v5:8 = load v2
          v6:64 = sub v2, v0
          v7:64 = const 8
          v8:64 = add v0, v7
          store v8, v6
          v9:1 = eq v3, v0
          v10:64 = zext v9
          v13:64 = add v1, v7
          return [rax=v10, rsp=v13]
        ");
    assert_eq!(r.value(8).kind, Kind::Ptr);
    assert_ne!(r.value(6).kind, Kind::Ptr);
    assert_eq!(r.param(RDX).kind, Kind::Ptr);
}

/// A value derived from the stack pointer is the emitter's frame address: no type.
#[test]
fn frame_addresses_are_not_typed() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0xffffffffffffffe0
          v3:64 = add v1, v2
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 [rdi=v3, rsp=v3] -> {rax} clobbers {rcx, zf}
          v6:64 = load v3
          store v0, v6
          v7:64 = const 8
          v8:64 = add v1, v7
          return [rsp=v8]
        ");
    assert_eq!(r.value(3).kind, Kind::Unknown);
    assert!(
        r.types().views.iter().all(|v| v.tag != Tag::new(Va(0x1000), 32).unwrap())
            || r.types().views.len() <= 1
    );
}

// ---------------------------------------------------------------------------------------------
// Structures.

/// Gaps between fields, overlapping accesses of different widths at one offset, a negative
/// offset (not a field) and an indexed access (an array, not a field).
#[test]
fn fields_gaps_overlaps_negative_and_arrays() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = const 0x8
          v4:64 = add v0, v3
          v5:64 = load v4
          v6:32 = load v4
          v7:64 = const 0xc
          v8:64 = add v0, v7
          v9:32 = load v8
          v10:64 = const 0x30
          v11:64 = add v0, v10
          v12:16 = load v11
          v13:64 = const 0xfffffffffffffff8
          v14:64 = add v0, v13
          v15:64 = load v14
          v16:64 = const 2
          v17:64 = shl v2, v16
          v18:64 = add v0, v17
          v19:64 = const 0x40
          v20:64 = add v18, v19
          v21:32 = load v20
          v22:64 = zext v6
          v23:64 = zext v9
          v24:64 = zext v12
          v25:64 = zext v21
          v26:64 = add v5, v22
          v27:64 = add v26, v23
          v28:64 = add v27, v24
          v29:64 = add v28, v15
          v30:64 = add v29, v25
          v31:64 = add v1, v3
          return [rax=v30, rsp=v31]
        ");
    let view = r.view_of_param(RDI);
    assert_eq!(r.fields(view), vec![(8, 32), (8, 64), (0xc, 32), (0x30, 16)]);
    let t = r.types();
    let arrays = t.view_arrays(&t.views[view as usize]);
    assert_eq!(arrays.len(), 1);
    assert_eq!((arrays[0].offset, arrays[0].stride, arrays[0].bits), (0x40, 4, 32));
}

/// A pointer loaded from a field and read through: the field points to the second structure.
#[test]
fn nested_pointer_fields() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0x8
          v3:64 = add v0, v2
          v4:64 = load v3
          v5:64 = const 0x4
          v6:64 = add v4, v5
          v7:32 = load v6
          v8:64 = const 0x18
          v9:64 = add v4, v8
          v10:32 = load v9
          v11:32 = add v7, v10
          v12:64 = zext v11
          v13:64 = add v1, v2
          return [rax=v12, rsp=v13]
        ");
    let outer = r.view_of_param(RDI);
    let inner = r.value(4).pointee.expect("the loaded pointer has a structure");
    assert_ne!(outer, inner);
    let t = r.types();
    let field = t.view_fields(&t.views[outer as usize])[0];
    assert_eq!((field.offset, field.bits, field.pointee, field.kind), (8, 64, Some(inner), Kind::Ptr));
    assert_eq!(r.fields(inner), vec![(4, 32), (0x18, 32)]);
}

/// `p = p->next` through a loop parameter: the parameter, its initial value and the loaded
/// value are one class, and the field points to its own structure.
#[test]
fn linked_list_through_a_block_parameter() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0
          v3:32 = const 0
          jump b1(v0, v3)
        b1(v4:64, v5:32):
          v6:1 = eq v4, v2
          branch v6, b3, b2
        b2:
          v7:32 = load v4
          v8:32 = add v5, v7
          v9:64 = const 8
          v10:64 = add v4, v9
          v11:64 = load v10
          jump b1(v11, v8)
        b3:
          v12:64 = zext v5
          v13:64 = const 8
          v14:64 = add v1, v13
          return [rax=v12, rsp=v14]
        ");
    let view = r.view_of_param(RDI);
    assert_eq!(r.fields(view), vec![(0, 32), (8, 64)]);
    let t = r.types();
    assert_eq!(t.view_fields(&t.views[view as usize])[1].pointee, Some(view), "{t:#?}\n{}", r.text);
    // The parameter, the block parameter and the loaded value.
    assert!(t.values.iter().filter(|v| v.1.pointee == Some(view)).count() >= 3, "{t:#?}");
}

/// A cursor that steps through an array of one element type (an unrolled loop reading `v[0]`
/// and `v[1]` per step of 16) is a pointer, not a structure.
#[test]
fn an_array_cursor_is_no_structure() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          jump b1(v0)
        b1(v3:64):
          v4:64 = load v3
          v5:64 = const 8
          v6:64 = add v3, v5
          v7:64 = load v6
          v8:64 = fadd v4, v7
          store v2, v8
          v9:64 = const 16
          v10:64 = add v3, v9
          v11:1 = ult v10, v2
          branch v11, b1(v10), b2
        b2:
          v12:64 = add v1, v5
          return [rsp=v12]
        ");
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
    assert_eq!(r.param(RDI).pointee, None);
}

/// `argv[1]` next to `argv[i]`: a base read at a constant multiple of the stride it is also
/// indexed with is an array, not a structure.
#[test]
fn an_indexed_base_with_element_reads_is_an_array() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = const 8
          v4:64 = add v0, v3
          v5:64 = load v4
          v6:64 = const 3
          v7:64 = shl v2, v6
          v8:64 = add v0, v7
          v9:64 = load v8
          v10:8 = load v5
          v11:8 = load v9
          v12:8 = add v10, v11
          v13:64 = zext v12
          v14:64 = add v1, v3
          return [rax=v13, rsp=v14]
        ");
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
    assert_eq!(r.param(RDI).pointee, None, "{:#?}", r.types());
}

/// A register merged at a join and only returned (unrelated values left in `rax`) joins
/// nothing: the size parameter stays an integer although a pointer reaches the same merge.
#[test]
fn a_merge_that_is_only_returned_joins_nothing() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = const 0x40
          v4:1 = ult v2, v3
          branch v4, b1, b2
        b1:
          v5:64 = const 8
          v6:64 = add v0, v5
          store v6, v2
          jump b3(v6)
        b2:
          jump b3(v2)
        b3(v7:64):
          v8:64 = const 8
          v9:64 = add v1, v8
          return [rax=v7, rsp=v9]
        ");
    assert_ne!(r.param(RSI).kind, Kind::Ptr);
    assert_eq!(r.types().result.kind, Kind::Unknown);
}

/// A constant address stored into an object (a vtable pointer at offset 0, the address the
/// simplifier folded from a pointer slot) makes that field a pointer field, and does not stop
/// the other fields from making a structure; without address evidence the constant says nothing.
#[test]
fn a_stored_constant_address_is_a_pointer_field() {
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0x5d10 ; @0x1004
          store v0, v2
          v3:64 = const 8
          v4:64 = add v0, v3
          v5:64 = entryreg rsi
          store v4, v5
          v6:64 = add v1, v3
          return [rsp=v6]
        ";
    let field0 = |r: &Run| {
        let t = r.types();
        let view = r.view_of_param(RDI);
        t.view_fields(&t.views[view as usize])[0]
    };
    let address = |at: Va, value: u64| at == Va(0x1004) && value == 0x5d10;
    let r = run_with_address(body, &Callees::default(), None, Some(&address));
    assert_eq!(r.fields(r.view_of_param(RDI)), vec![(0, 64), (8, 64)]);
    assert_eq!(field0(&r).kind, Kind::Ptr);
    let r = run(body);
    assert_eq!(field0(&r).kind, Kind::Unknown);
}

// ---------------------------------------------------------------------------------------------
// Callees, prototypes, the summary.

fn callee_with_pointer_param(tag: Tag) -> Summary {
    let mut types = TypeShape::default();
    types.set_kind(0, Kind::Ptr);
    types.tags[0] = tag;
    types.result = Kind::Ptr;
    types.result_tag = tag;
    Summary {
        known: true,
        reads: RegSet::from_regs(&[RDI]),
        writes: RegSet::from_regs(&[RAX]),
        clobbers: SYSV.call_clobbers.difference(RegSet::from_regs(&[RAX])),
        params: fd_analysis::interface::ParamShape { present: 1, ..Default::default() },
        result: fd_analysis::interface::ResultShape {
            kind: fd_analysis::interface::ResultKind::Value,
            reg: Some(RAX),
            bits: 64,
            ..Default::default()
        },
        types,
        ..Summary::default()
    }
}

/// A value passed to a callee's pointer parameter is a pointer; without fields of its own it
/// prints the callee's structure (and publishes that tag); with fields it has its own tag and
/// records the pair for the whole-program merge. A call result takes the callee's result kind.
#[test]
fn callee_shapes_and_adopted_tags() {
    let callee_tag = Tag::new(Va(0x2000), 0).unwrap();
    let mut callees = Callees::default();
    callees.summaries.push((0x2000, callee_with_pointer_param(callee_tag)));
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v1, v2
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 [rdi=v0, rsp=v3] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
          v6:64 = calldef v5, rax
          v7:64 = const 8
          v8:64 = add v1, v7
          return [rax=v6, rsp=v8]
        ";
    let r = run_full(body, &callees, None);
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
    let view = r.view_of_param(RDI);
    assert_eq!(r.types().views[view as usize].tag, callee_tag);
    assert_eq!(r.shape().tag(0), callee_tag);
    assert_eq!(r.value(6).kind, Kind::Ptr);
    assert_eq!(r.shape().result, Kind::Ptr);

    let with_field = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v1, v2
          v9:64 = const 0x10
          v10:64 = add v0, v9
          v11:32 = load v10
          v12:64 = zext v11
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 [rdi=v0, rsp=v3] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
          v7:64 = const 8
          v8:64 = add v1, v7
          return [rax=v12, rsp=v8]
        ";
    let r = run_full(with_field, &callees, None);
    let view = r.view_of_param(RDI);
    let own = Tag::new(Va(0x1000), 0).unwrap();
    assert_eq!(r.types().views[view as usize].tag, own);
    assert_eq!(r.types().merges, vec![(own, callee_tag)]);
}

/// Prototype parameters: a pointer parameter makes a pointer, a 64-bit integer parameter an
/// integer (`size_t`), and a pointer to a library record gives the record's view and field
/// names.
#[test]
fn prototype_types_and_library_records() {
    let mut callees = Callees::default();
    let record_ptr = CType { kind: Kind::Ptr, signed: false, record: Some(0) };
    let size = CType { kind: Kind::Int, signed: false, record: None };
    proto(&mut callees, 0x3000, &[(ValueClass::Pointer, record_ptr), (ValueClass::Int, size)], None);
    let records = Records {
        records: vec![Record { name: "struct tm", size: 56, fields: (0, 2) }],
        fields: vec![
            RecordField { name: "tm_sec", offset: 0, bits: 32 },
            RecordField { name: "tm_year", offset: 20, bits: 32 },
        ],
    };
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v20:64 = entryreg rsi
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v1, v2
          v4:64 = const 0x3000
          v5 = call v4 direct=0x3000 [rdi=v0, rsi=v20, rsp=v3] -> {} clobbers {rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
          v6:64 = const 20
          v7:64 = add v0, v6
          v8:32 = load v7
          v9:64 = zext v8
          v10:64 = const 8
          v11:64 = add v1, v10
          return [rax=v9, rsp=v11]
        ";
    let r = run_full(body, &callees, Some(&records));
    assert_eq!(r.param(RDI).kind, Kind::Ptr);
    assert_eq!(r.param(RSI).kind, Kind::Int);
    let view = r.view_of_param(RDI);
    let t = r.types();
    assert_eq!(t.views[view as usize].tag, Tag::library(0));
    assert_eq!(t.views[view as usize].size, 56);
    assert_eq!(t.view_fields(&t.views[view as usize])[0].name, Some("tm_year"));
}

/// The function's result: the meet of the returned values (a pointer and a null constant are a
/// pointer), published with its structure's tag.
#[test]
fn pointer_result_and_its_tag() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0
          v3:1 = eq v0, v2
          branch v3, b2, b1
        b1:
          v4:64 = const 8
          v5:64 = add v0, v4
          v6:64 = load v5
          v7:64 = const 0x10
          v8:64 = add v6, v7
          v9:32 = load v8
          store v6, v9
          v10:64 = add v1, v4
          return [rax=v6, rsp=v10]
        b2:
          v11:64 = const 8
          v12:64 = add v1, v11
          return [rax=v2, rsp=v12]
        ");
    assert_eq!(r.types().result.kind, Kind::Ptr);
    let shape = r.shape();
    assert_eq!(shape.result, Kind::Ptr);
    assert!(!shape.result_tag.is_none());
    assert_eq!(Some(shape.result_tag), r.types().result.pointee.map(|v| r.types().views[v as usize].tag));
}

/// A call inside the function's own cycle (no summary) is a link the whole-program pass
/// resolves.
#[test]
fn calls_without_facts_are_links() {
    let r = run("
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v1, v2
          v9:64 = const 0x10
          v10:64 = add v0, v9
          v11:64 = load v10
          v12:64 = const 0x4
          v13:64 = add v11, v12
          v14:32 = load v13
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 [rdi=v11, rsp=v3] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
          v7:64 = const 8
          v8:64 = add v1, v7
          v15:64 = zext v14
          return [rax=v15, rsp=v8]
        ");
    let links = &r.types().links;
    assert_eq!(links.len(), 1, "{links:?}");
    let view =
        (0..r.types().views.len() as u32).find(|&v| r.fields(v) == vec![(4, 32)]).expect("a structure");
    assert_eq!(
        (links[0].callee, links[0].slot, links[0].tag),
        (Va(0x2000), 0, r.types().views[view as usize].tag)
    );
}

// ---------------------------------------------------------------------------------------------
// The whole-program merge.

fn record(views: &[TestView], merges: &[(Tag, Tag)]) -> TypeRecord {
    let mut r = TypeRecord { merges: merges.to_vec(), ..TypeRecord::default() };
    for &(tag, fields) in views {
        r.views.push((tag, fields.len() as u32));
        for &(offset, bits, kind, pointee) in fields {
            r.fields.push(fd_analysis::types::unify::RecordedField {
                offset,
                bits,
                kind,
                pointee,
                name: None,
            });
        }
    }
    r
}

fn t(owner: u64, index: u16) -> Tag {
    Tag::new(Va(owner), index).unwrap()
}

/// Compatible layouts merge (a byte read inside a wider integer field is compatible) and their
/// fields add up under the smallest tag; a partial overlap, a pointer against an integer at the
/// same place, a byte inside a pointer field, or no field in common refuses the merge.
#[test]
fn the_merge_checks_layouts() {
    let a = record(&[(t(0x1000, 0), &[(0, 32, Kind::Int, Tag::NONE), (8, 64, Kind::Ptr, Tag::NONE)])], &[]);
    let b = record(
        &[(
            t(0x2000, 0),
            &[
                (0, 32, Kind::Int, Tag::NONE),
                (1, 8, Kind::Unknown, Tag::NONE),
                (16, 32, Kind::Int, Tag::NONE),
            ],
        )],
        &[(t(0x2000, 0), t(0x1000, 0))],
    );
    // Partial overlap with a's field at 8: refused.
    let c = record(&[(t(0x3000, 0), &[(4, 64, Kind::Int, Tag::NONE)])], &[(t(0x3000, 0), t(0x1000, 0))]);
    // An integer where a has a pointer: refused.
    let d = record(&[(t(0x4000, 0), &[(8, 64, Kind::Int, Tag::NONE)])], &[(t(0x4000, 0), t(0x1000, 0))]);
    // A byte inside a's pointer field: another structure.
    let f = record(
        &[(t(0x6000, 0), &[(0, 32, Kind::Int, Tag::NONE), (9, 8, Kind::Int, Tag::NONE)])],
        &[(t(0x6000, 0), t(0x1000, 0))],
    );
    // Compatible but no field in common: refused (two structures a polymorphic parameter joins).
    let e = record(&[(t(0x5000, 0), &[(0x40, 32, Kind::Int, Tag::NONE)])], &[(t(0x5000, 0), t(0x1000, 0))]);
    let table = unify([&a, &b, &c, &d, &e, &f], |_| None);
    assert_eq!(table.stats.structs, 5);
    assert_eq!(table.stats.refused, 4);
    let merged = table.structs.iter().find(|s| s.tag == t(0x1000, 0)).unwrap();
    assert_eq!(table.struct_aliases(merged), &[t(0x2000, 0)]);
    let fields: Vec<(u32, u16)> = table.struct_fields(merged).iter().map(|f| (f.offset, f.bits)).collect();
    assert_eq!(fields, vec![(0, 32), (1, 8), (8, 64), (16, 32)]);
}

/// Merging two structures merges what their common pointer field points to (Steensgaard), and
/// a link resolves against the callee's published shape. The result does not depend on the
/// order of the records.
#[test]
fn the_merge_follows_pointer_fields_and_links() {
    let a = record(
        &[
            (t(0x1000, 0), &[(8, 64, Kind::Ptr, t(0x1000, 32))]),
            (t(0x1000, 32), &[(4, 32, Kind::Int, Tag::NONE)]),
        ],
        &[],
    );
    let b = record(
        &[
            (t(0x2000, 0), &[(8, 64, Kind::Ptr, t(0x2000, 32))]),
            (t(0x2000, 32), &[(12, 32, Kind::Int, Tag::NONE)]),
        ],
        &[],
    );
    let mut c = record(&[(t(0x3000, 1), &[(0, 64, Kind::Unknown, Tag::NONE)])], &[]);
    c.links.push(fd_analysis::types::Link { tag: t(0x1000, 0), callee: Va(0x2000), slot: 0 });
    let shape_of = |va: Va| {
        let mut s = TypeShape::default();
        if va == Va(0x2000) {
            s.tags[0] = t(0x2000, 0);
        }
        Some(s)
    };
    let one = unify([&a, &b, &c], shape_of);
    let two = unify([&c, &b, &a], shape_of);
    assert_eq!(one.structs, two.structs);
    assert_eq!(one.fields, two.fields);
    assert_eq!(one.stats.structs, 3);
    let inner = one.structs.iter().find(|s| s.tag == t(0x1000, 32)).unwrap();
    assert_eq!(one.struct_aliases(inner), &[t(0x2000, 32)]);
    let fields: Vec<u32> = one.struct_fields(inner).iter().map(|f| f.offset).collect();
    assert_eq!(fields, vec![4, 12]);
}

/// Field names depend on the offset and the width only.
#[test]
fn field_names() {
    let name = |offset, bits| {
        let mut s = String::new();
        fd_analysis::types::field_name(&mut s, offset, bits);
        s
    };
    assert_eq!(name(8, 64), "f0x8_64");
    assert_eq!(name(8, 32), "f0x8_32");
    assert_eq!(name(0xc, 32), "f0xc_32");
    assert_eq!(name(0, 64), "f0x0_64");
    assert_eq!(name(3, 8), "f0x3_8");
    assert_eq!(name(0x2e, 16), "f0x2e_16");
}

/// Kind demand: `return p->db` is a pointer only for the callers (`sqlite3_db_handle`); with the
/// callers' demand the returned value and the parameter they pass pointers in are `likely`
/// pointers, and the calls this function makes report what it passes and uses.
#[test]
fn kind_demand_makes_likely_pointers() {
    const BODY: &str = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = entryreg rsi
          v3:64 = load v0
          v4:64 = const 8
          v5:64 = add v1, v4
          return [rax=v3, rsp=v5]
        ";
    let without = run(BODY);
    assert_ne!(without.types().result.kind, Kind::Ptr);
    let before = function(BODY);
    let mut work = before.clone();
    let mut facts = Facts::default();
    let mut scratch = AnalysisScratch::new();
    let callees = Callees::default();
    let ctx = Context {
        stack: StackContext::default(),
        interface: InterfaceContext {
            callees: Some(&callees),
            unknown_call: Some(fd_x86::call_sets(&SYSV)),
            ..InterfaceContext::default()
        },
        types: TypeContext {
            facts: Some(&callees),
            demand: fd_analysis::types::KindDemand { result_ptr: true, param_ptr: 1 << 1 },
            ..TypeContext::default()
        },
    };
    analyze(&mut work, &SYSV, &ctx, &mut facts, &mut scratch);
    let result = facts.types.result;
    assert_eq!((result.kind, result.evidence), (Kind::Ptr, Evidence::Likely));
    // rsi (slot 1) is no parameter of the function (unread): nothing to type.
    assert_eq!(facts.types.params.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Objects passed as first arguments, groups (TYPES.md section 3b).

fn shape_with(tag: Tag) -> TypeShape {
    let mut shape = TypeShape::default();
    shape.tags[0] = tag;
    shape
}

fn pass(key: ObjectKey, callee: u64) -> ObjectPass {
    ObjectPass { key, callee: Va(callee) }
}

/// Two callees that receive one member object (or one global object) as their first argument
/// are one structure and one group, with no field in common; a third callee without a
/// structure of its own is in the group by its callers; two callees of one frame slot need a
/// field in common (a slot holds different temporaries over time).
#[test]
fn callees_of_one_object_are_one_structure() {
    let owner = t(0x9000, 0);
    let (f, h, m) = (t(0x1000, 0), t(0x2000, 0), t(0x3000, 0));
    let int = |offset| (offset, 64, Kind::Int, Tag::NONE);
    let member = ObjectKey::Member { tag: owner, offset: 24 };
    let mut caller = record(&[(owner, &[int(0), int(8)])], &[]);
    caller.passes = vec![pass(member, 0x1000), pass(member, 0x2000), pass(member, 0x4000)];
    let mut other = record(&[], &[]);
    other.passes = vec![pass(ObjectKey::Frame(-48), 0x1000), pass(ObjectKey::Frame(-48), 0x3000)];
    let records = [
        caller,
        other,
        record(&[(f, &[int(0)])], &[]),
        record(&[(h, &[int(8)])], &[]),
        record(&[(m, &[int(16)])], &[]),
    ];
    let shape_of = |va: Va| match va.0 {
        0x1000 => Some(shape_with(f)),
        0x2000 => Some(shape_with(h)),
        0x3000 => Some(shape_with(m)),
        0x4000 => Some(TypeShape::default()),
        _ => None,
    };
    let table = unify(&records, shape_of);
    let merged = table.structs.iter().find(|s| s.tag == f).unwrap();
    assert_eq!(table.struct_aliases(merged), &[h], "f and h receive one member object");
    assert_eq!(table.group(h), f);
    assert_eq!(table.group(m), m, "one frame slot, no field in common: not merged");
    assert_eq!(table.by_callers, vec![(Va(0x4000), f)]);
    assert_eq!(table.stats.object_pairs, 1);

    // One global object; and a function that receives objects of two groups is in none.
    let mut globals = record(&[], &[]);
    globals.passes = vec![
        pass(ObjectKey::Global(Va(0x8000)), 0x1000),
        pass(ObjectKey::Global(Va(0x8000)), 0x3000),
        pass(ObjectKey::Struct(f), 0x4000),
        pass(ObjectKey::Struct(h), 0x4000),
    ];
    let records = [
        globals,
        record(&[(f, &[int(0)])], &[]),
        record(&[(h, &[int(8)])], &[]),
        record(&[(m, &[int(16)])], &[]),
    ];
    let table = unify(&records, shape_of);
    assert_eq!(table.group(m), f, "f and m receive one global object");
    assert_eq!(table.group(h), h);
    assert!(table.by_callers.is_empty(), "0x4000 receives two structures");
}

/// A merge through the structure of a local value makes one layout but no group: only
/// structures of parameters name an object type directly.
#[test]
fn a_local_value_joins_layouts_not_groups() {
    let (f, h, local) = (t(0x1000, 0), t(0x2000, 0), t(0x5000, 32));
    let int = |offset| (offset, 64, Kind::Int, Tag::NONE);
    let records = [
        record(&[(f, &[int(0)])], &[]),
        record(&[(h, &[int(0)])], &[]),
        record(&[(local, &[int(0)])], &[(local, f), (local, h)]),
    ];
    let table = unify(&records, |_| None);
    let merged = table.structs.iter().find(|s| s.tag == f).unwrap();
    assert_eq!(table.struct_aliases(merged), &[h, local]);
    assert_eq!((table.group(h), table.group(local)), (h, local));
    // Passed on from parameter to parameter: one group.
    let records = [record(&[(f, &[int(0)])], &[]), record(&[(h, &[int(0)])], &[(h, f)])];
    let table = unify(&records, |_| None);
    assert_eq!(table.group(h), f);
}

/// A structure whose candidate partners conflict four times takes unrelated structures (a
/// `memset`): none of its pairs merges, the compatible ones included.
#[test]
fn a_structure_that_takes_unrelated_ones_merges_nothing() {
    let hub = t(0x1000, 0);
    let mut records = vec![record(&[(hub, &[(0, 64, Kind::Int, Tag::NONE)])], &[])];
    // Five callers whose structures have a pointer where the hub has an integer, one that fits.
    for k in 0..5u64 {
        let own = t(0x2000 + 0x100 * k, 0);
        records.push(record(&[(own, &[(0, 64, Kind::Ptr, Tag::NONE)])], &[(own, hub)]));
    }
    let fits = t(0x4000, 0);
    records.push(record(&[(fits, &[(0, 64, Kind::Int, Tag::NONE)])], &[(fits, hub)]));
    let table = unify(&records, |_| None);
    assert_eq!(table.stats.polymorphic, 1);
    assert_eq!(table.stats.polymorphic_pairs, 6);
    assert_eq!(table.stats.structs, 7);
    // With three conflicts the one that fits still merges.
    records.drain(4..6);
    let table = unify(&records, |_| None);
    assert_eq!((table.stats.polymorphic, table.stats.structs, table.stats.refused), (0, 4, 3));
}
