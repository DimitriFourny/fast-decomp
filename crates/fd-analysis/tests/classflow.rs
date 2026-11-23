//! The type stage's evidence for the whole-program class flow (CLASSES.md section 14a): which
//! values may hold an object and where their class comes from and goes to (`Types::flow`), the
//! classes a second pass gives them (`TypeContext::flow`), and `dynamic_cast` results.

mod support;

use fd_analysis::interface::InterfaceContext;
use fd_analysis::stack::StackContext;
use fd_analysis::types::{ClassFacts, FlowKind, Tag, TypeContext, Types};
use fd_analysis::{AnalysisScratch, Context, Facts, analyze};
use fd_core::Va;
use fd_ir::{Inst, verify};
use support::{SYSV, canonical, function};

/// Class 1 derives from class 0; class 2 is unrelated. Vtables at 0x9000, 0x9100, 0x9200;
/// RTTI records at 0xa000, 0xa100, 0xa200; the function at 0x3000 constructs class 2.
struct Model;

impl ClassFacts for Model {
    fn vtable_class(&self, address: u64) -> Option<u32> {
        match address {
            0x9000 => Some(0),
            0x9100 => Some(1),
            0x9200 => Some(2),
            _ => None,
        }
    }

    fn derives(&self, derived: u32, base: u32) -> bool {
        derived == base || (derived == 1 && base == 0)
    }

    fn size(&self, class: u32) -> Option<u32> {
        [Some(16), Some(32), Some(24)].get(class as usize).copied().flatten()
    }

    fn constructs(&self, entry: Va) -> Option<u32> {
        (entry == Va(0x3000)).then_some(2)
    }

    fn type_info_class(&self, address: u64) -> Option<u32> {
        match address {
            0xa000 => Some(0),
            0xa100 => Some(1),
            0xa200 => Some(2),
            _ => None,
        }
    }
}

fn run(body: &str, this_class: Option<u32>, flow: &[(Inst, u32)]) -> Types {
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
            unknown_call: Some(fd_x86::call_sets(&SYSV)),
            ..InterfaceContext::default()
        },
        types: TypeContext { this_class, classes: Some(&Model), flow, ..TypeContext::default() },
    };
    analyze(&mut work, &SYSV, &ctx, &mut facts, &mut scratch);
    facts.types
}

/// The local of the fact of this kind (the first).
fn local_of(t: &Types, kind: impl Fn(FlowKind) -> bool) -> Option<Inst> {
    t.flow.iter().find(|f| kind(f.kind)).map(|f| f.value)
}

fn has(t: &Types, value: Option<Inst>, kind: FlowKind) -> bool {
    t.flow.iter().any(|f| Some(f.value) == value && f.kind == kind)
}

/// A method of class 0 storing its second parameter into `this->f16`, reading `this->f8` and
/// calling slot 3 of that object, and passing its second parameter to the function at 0x5000.
const SETTER: &str = "
    b0:
      v0:64 = entryreg rdi
      v1:64 = entryreg rsi
      v2:64 = entryreg rsp
      v3:64 = const 16
      v4:64 = add v0, v3
      store v4, v1
      v5:64 = const 8
      v6:64 = add v0, v5
      v7:64 = load v6
      v8:64 = load v7
      v9:64 = const 24
      v10:64 = add v8, v9
      v11:64 = load v10
      v12 = call v11 [rdi=v7, rsp=v2] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v13:64 = const 0x5000
      v14 = call v13 direct=0x5000 [rdi=v1, rsp=v2] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v15:64 = add v2, v5
      return [rsp=v15]
    ";

#[test]
fn stores_loads_parameters_and_arguments_are_flow_facts() {
    let t = run(SETTER, Some(0), &[]);
    let this = local_of(&t, |k| k == FlowKind::Param(0)).expect("this");
    let value = local_of(&t, |k| k == FlowKind::Param(1));
    // The parameter flows into a field of `this` and to the callee's first parameter.
    assert!(has(&t, value, FlowKind::Store { base: this, offset: 16 }), "{:?}", t.flow);
    assert!(t.flow.iter().any(|f| Some(f.value) == value && matches!(f.kind, FlowKind::Arg { callee: Va(0x5000), slot: 0, .. })), "{:?}", t.flow);
    // The loaded object is a virtual call's object, printed; `this` keeps its class.
    let object = local_of(&t, |k| k == FlowKind::Load { base: this, offset: 8 }).expect("the object");
    let object = t.flow_locals.iter().find(|l| l.value == object).expect("its local");
    assert!(
        object.printed && object.vcalls == 1 && object.slots == 4 && object.class.is_none(),
        "{object:?}"
    );
    let this = t.flow_locals.iter().find(|l| l.value == this).expect("this");
    assert!(this.this && this.class == Some(0));
}

#[test]
fn a_class_from_the_flow_gives_the_object_its_layout_and_the_call_its_class() {
    let first = run(SETTER, Some(0), &[]);
    let this = local_of(&first, |k| k == FlowKind::Param(0)).expect("this");
    let object = local_of(&first, |k| k == FlowKind::Load { base: this, offset: 8 }).expect("the object");
    let t = run(SETTER, Some(0), &[(object, 1)]);
    assert!(t.views.iter().any(|v| v.tag == Tag::class(1)), "{:?}", t.views);
    assert_eq!(t.vcalls.len(), 1);
    assert_eq!(t.vcalls[0].class, Some(1));
    assert_eq!(t.stats.flow_views, 1);
}

/// `p = new(24)`, constructed by the constructor candidate at 0x3000, stored into a global and
/// into a frame slot whose address goes to the function at 0x5000, then that slot read back.
const ALLOCATED: &str = "
    b0:
      v0:64 = entryreg rsp
      v1:64 = entryreg rdi
      v2:64 = const 0x2000
      v3 = call v2 direct=0x2000 [rdi=v1, rsp=v0] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v4:64 = calldef v3, rax
      v5:64 = const 0x3000
      v6 = call v5 direct=0x3000 [rdi=v4, rsp=v0] -> {} clobbers {rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v7:64 = const 0x7000
      store v7, v4
      v8:64 = const 0xfffffffffffffff0
      v9:64 = add v0, v8
      v10:64 = const 0x5000
      v11 = call v10 direct=0x5000 [rdi=v9, rsp=v0] -> {} clobbers {rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v12:64 = load v9
      v13:64 = load v12
      v14:64 = const 8
      v15:64 = add v13, v14
      v16:64 = load v15
      v17 = call v16 [rdi=v12, rsp=v0] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v18:64 = calldef v17, rax
      v19:64 = add v0, v14
      return [rax=v18, rsp=v19]
    ";

#[test]
fn allocation_sites_globals_and_frame_slots() {
    let t = run(ALLOCATED, None, &[]);
    // The allocation's result is built as class 2 by the constructor candidate it is passed to.
    let object = local_of(&t, |k| matches!(k, FlowKind::Result { callee: Va(0x2000), .. }));
    assert!(has(&t, object, FlowKind::Built(2)), "{:?}", t.flow);
    assert!(has(&t, object, FlowKind::GlobalStore(Va(0x7000))), "{:?}", t.flow);
    // The frame slot's address goes to a callee; the slot read back is an object.
    assert!(
        t.flow
            .iter()
            .any(|f| matches!(f.kind, FlowKind::ArgFrame { callee: Va(0x5000), slot: 0, offset: -16, .. })),
        "{:?}",
        t.flow
    );
    let loaded = local_of(&t, |k| k == FlowKind::FrameLoad(-16));
    // The virtual call's result is a source of its own.
    assert!(
        t.flow
            .iter()
            .any(|f| matches!(f.kind, FlowKind::VResult { object, slot: 1, .. } if Some(object) == loaded)),
        "{:?}",
        t.flow
    );
}

/// `__dynamic_cast(p, &typeid(A), &typeid(B), 0)`, then a virtual call on the result.
fn cast(from: u64, to: u64) -> String {
    format!(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0x6000
          v3:64 = const {from:#x}
          v4:64 = const {to:#x}
          v5:64 = const 0
          v6 = call v2 direct=0x6000 [rdi=v1, rsi=v3, rdx=v4, rcx=v5, rsp=v0] -> {{rax}} clobbers {{rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}}
          v7:64 = calldef v6, rax
          v8:64 = load v7
          v9:64 = const 16
          v10:64 = add v8, v9
          v11:64 = load v10
          v12 = call v11 [rdi=v7, rsp=v0] -> {{rax}} clobbers {{rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}}
          v13:64 = calldef v12, rax
          v14:64 = const 8
          v15:64 = add v0, v14
          return [rax=v13, rsp=v15]
        "
    )
}

#[test]
fn a_dynamic_cast_result_is_of_the_target_class() {
    let t = run(&cast(0xa000, 0xa100), None, &[]);
    assert!(t.views.iter().any(|v| v.tag == Tag::class(1)), "{:?}", t.views);
    assert_eq!(t.vcalls[0].class, Some(1));
    // Not RTTI records: no cast.
    let t = run(&cast(0xb000, 0xa100), None, &[]);
    assert_eq!(t.vcalls[0].class, None);
}

/// The caller's part of the frame (a stack argument, the home area) is no frame cell: what it
/// holds at entry is the caller's, which no store of the function says (OpenTTD's
/// `WindowDesc::WindowDesc` stores `this` into its fifth argument's home slot after reading it).
#[test]
fn the_callers_part_of_the_frame_is_no_cell() {
    let body = "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 40
          v3:64 = add v0, v2
          v4:64 = load v3
          v5:64 = const 16
          v6:64 = add v1, v5
          store v6, v4
          store v3, v1
          v7:64 = const 8
          v8:64 = add v0, v7
          return [rsp=v8]
        ";
    let t = run(body, Some(0), &[]);
    assert!(
        !t.flow.iter().any(|f| matches!(f.kind, FlowKind::FrameLoad(_) | FlowKind::FrameStore(_))),
        "{:?}",
        t.flow
    );
}

/// A value that is one of two loads, one from a global and one from an array element (no cell
/// names it): the second is an unknown source, so the value gets no class from the first
/// (OpenTTD's `GetLogData` picks `Game::instance` or a company's AI instance from a pool).
#[test]
fn a_value_that_may_come_from_elsewhere_has_an_unknown_source() {
    let body = "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = entryreg rsi
          v3:64 = const 0
          v4:1 = icmp.eq v2, v3
          branch v4, b1, b2
        b1:
          v5:64 = const 0x7000
          v6:64 = load v5
          jump b3(v6)
        b2:
          v7:64 = const 8
          v8:64 = mul v2, v7
          v9:64 = add v1, v8
          v10:64 = load v9
          jump b3(v10)
        b3(v11:64):
          v12:64 = load v11
          v13:64 = const 16
          v14:64 = add v12, v13
          v15:64 = load v14
          v16 = call v15 [rdi=v11, rsp=v0] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
          v17:64 = calldef v16, rax
          v18:64 = const 8
          v19:64 = add v0, v18
          return [rax=v17, rsp=v19]
        ";
    let t = run(body, None, &[]);
    let object = local_of(&t, |k| k == FlowKind::GlobalLoad(Va(0x7000)));
    assert!(object.is_some(), "{:?}", t.flow);
    assert!(t.flow.iter().any(|f| Some(f.value) == object && matches!(f.kind, FlowKind::Unknown(_))), "{:?}", t.flow);
}
