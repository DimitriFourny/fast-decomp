//! The class model in the type stage (CLASSES.md part 2): `this` of a method has its class's
//! layout, an object whose vtable pointer the function installs is of that class, virtual calls
//! are recognised (with their receiver's class and, when the vtable pointer was stored just
//! before, a proven receiver), and the whole-program merge never makes two classes one.

mod support;

use fd_analysis::interface::InterfaceContext;
use fd_analysis::stack::StackContext;
use fd_analysis::types::unify::{TypeRecord, unify};
use fd_analysis::types::{ClassFacts, Kind, Tag, TypeContext, Types};
use fd_analysis::{AnalysisScratch, Context, Facts, analyze};
use fd_ir::verify;
use support::{SYSV, canonical, function};

/// Class 1 derives from class 0 (at offset 0); class 2 is unrelated. Vtables: 0x9000 is class
/// 0's, 0x9100 class 1's, 0x9200 class 2's.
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
        [Some(16), Some(32), None].get(class as usize).copied().flatten()
    }
}

fn run(body: &str, this_class: Option<u32>) -> Types {
    run_abi(body, this_class, false)
}

fn run_abi(body: &str, this_class: Option<u32>, return_slot_first: bool) -> Types {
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
        types: TypeContext { this_class, classes: Some(&Model), return_slot_first, ..TypeContext::default() },
    };
    analyze(&mut work, &SYSV, &ctx, &mut facts, &mut scratch);
    facts.types
}

/// A method reading two fields and calling slot 3 of `this`'s own vtable.
const METHOD: &str = "
    b0:
      v0:64 = entryreg rdi
      v1:64 = entryreg rsp
      v2:64 = const 8
      v3:64 = add v0, v2
      v4:64 = load v3
      v5:64 = load v0
      v6:64 = const 24
      v7:64 = add v5, v6
      v8:64 = load v7
      v9 = call v8 [rdi=v0, rsi=v4, rsp=v1] -> {rax} clobbers {rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}
      v10:64 = calldef v9, rax
      v11:64 = const 16
      v12:64 = add v0, v11
      v13:32 = load v12
      v14:64 = zext v13
      v15:64 = add v10, v14
      v16:64 = add v1, v2
      return [rax=v15, rsp=v16]
    ";

#[test]
fn this_of_a_method_has_its_class_layout() {
    let t = run(METHOD, Some(1));
    let class = t.views.iter().find(|v| v.tag == Tag::class(1)).expect("the class view");
    let fields: Vec<(u32, u16)> = t.view_fields(class).iter().map(|f| (f.offset, f.bits)).collect();
    assert!(fields.contains(&(8, 64)) && fields.contains(&(16, 32)), "{fields:?}");
    assert_eq!(t.params.first().map(|p| p.kind), Some(Kind::Ptr));
    assert_eq!(t.stats.this_typed, 1);
    // The vtable pointer's slot loads are no structure of their own.
    assert_eq!(t.views.len(), 1, "{:?}", t.views);
    // The call through slot 3 of the vtable at offset 0, on `this`, whose class is known.
    assert_eq!(t.vcalls.len(), 1);
    let v = t.vcalls[0];
    assert_eq!((v.offset, v.slot, v.class, v.exact), (0, 3, Some(1), None));
}

#[test]
fn without_a_role_the_call_is_virtual_but_of_no_class() {
    let t = run(METHOD, None);
    assert!(t.views.iter().all(|v| v.tag.class_id().is_none()));
    assert_eq!(t.vcalls.len(), 1);
    assert_eq!(t.vcalls[0].class, None);
}

#[test]
fn a_this_used_as_a_float_is_a_conflict() {
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = fadd v0, v0
          v3:64 = const 8
          v4:64 = add v1, v3
          return [rax=v2, rsp=v4]
        ";
    let t = run(body, Some(0));
    assert!(t.views.is_empty());
    assert_eq!(t.params.first().map(|p| p.kind), Some(Kind::Int));
    assert_eq!(t.stats.this_typed, 0);
}

/// An inlined constructor: `new` (an unknown call), the vtable pointer stored, a field written,
/// then a virtual call on the object.
fn constructed(between: &str) -> String {
    format!(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0x2000
          v3 = call v2 [rdi=v1, rsp=v0] -> {{rax}} clobbers {{rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}}
          v4:64 = calldef v3, rax
          v5:64 = const 0x9100
          store v4, v5
          v6:64 = const 8
          v7:64 = add v4, v6
          v8:64 = const 5
          store v7, v8
          {between}
          v20:64 = load v4
          v21:64 = const 16
          v22:64 = add v20, v21
          v23:64 = load v22
          v24 = call v23 [rdi=v4, rsp=v0] -> {{rax}} clobbers {{rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}}
          v25:64 = calldef v24, rax
          v26:64 = const 8
          v27:64 = add v0, v26
          return [rax=v25, rsp=v27]
        "
    )
}

#[test]
fn an_object_whose_vtable_is_stored_is_of_its_class_and_the_receiver_is_proven() {
    let t = run(&constructed(""), None);
    assert!(t.views.iter().any(|v| v.tag == Tag::class(1)), "{:?}", t.views);
    assert_eq!(t.vcalls.len(), 1);
    let v = t.vcalls[0];
    assert_eq!((v.slot, v.class, v.exact), (2, Some(1), Some(0x9100)));
}

#[test]
fn only_direct_stores_keep_the_receiver_proven() {
    // A store to the object's other bytes changes nothing.
    let disjoint = "v30:64 = const 24\nv31:64 = add v4, v30\nstore v31, v8";
    assert_eq!(run(&constructed(disjoint), None).vcalls[0].exact, Some(0x9100));
    // A store through another pointer may be to the vtable pointer.
    let other = "store v1, v8";
    assert_eq!(run(&constructed(other), None).vcalls[0].exact, None);
    // A call (a constructor, say) may install another table.
    let call =
        "v30 = call v2 [rdi=v4, rsp=v0] -> {} clobbers {rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11, zf, cf}";
    assert_eq!(run(&constructed(call), None).vcalls[0].exact, None);
}

#[test]
fn the_merge_never_makes_two_classes_one() {
    let field = |offset| fd_analysis::types::unify::RecordedField {
        offset,
        bits: 64,
        kind: Kind::Int,
        pointee: Tag::NONE,
        name: None,
    };
    let local = Tag::new(fd_ir::Va(0x5000), 0).unwrap();
    let a = TypeRecord {
        views: vec![(Tag::class(0), 1), (local, 1)],
        fields: vec![field(8), field(8)],
        merges: vec![(Tag::class(0), Tag::class(1)), (local, Tag::class(1))],
        ..TypeRecord::default()
    };
    let b = TypeRecord { views: vec![(Tag::class(1), 1)], fields: vec![field(8)], ..TypeRecord::default() };
    let table = unify([&a, &b], |_| None);
    assert_eq!(table.stats.refused_classes, 1);
    // The local structure joins class 1, which names the component.
    let one = table.structs.iter().find(|s| s.tag == Tag::class(1)).expect("class 1");
    assert_eq!(table.struct_aliases(one), [local]);
    assert!(table.structs.iter().any(|s| s.tag == Tag::class(0)));
}

#[test]
fn a_method_returning_its_hidden_result_has_this_in_the_second_argument() {
    // `String Node::get_name()` (Itanium, mingw): the result's address first, returned.
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsi
          v2:64 = entryreg rsp
          v3:64 = const 8
          v4:64 = add v1, v3
          v5:64 = load v4
          store v0, v5
          v6:64 = const 8
          v7:64 = add v2, v6
          return [rax=v0, rsp=v7]
        ";
    let t = run_abi(body, Some(0), true);
    assert_eq!(t.this_reg, Some(fd_x86::regs::RSI));
    let class = t.views.iter().find(|v| v.tag == Tag::class(0)).expect("the class view");
    assert_eq!(t.view_fields(class).iter().map(|f| f.offset).collect::<Vec<_>>(), [8]);
    // MSVC passes `this` first.
    assert_eq!(run_abi(body, Some(0), false).this_reg, Some(fd_x86::regs::RDI));
}

/// A class's layout ends at its known size (CLASSES.md section 13): what a method reads beyond
/// it through `this` is no field of the class (the object is of a derived class there).
#[test]
fn a_class_view_has_no_field_beyond_the_known_size() {
    // Class 0 is 16 bytes.
    let body = "
        b0:
          v0:64 = entryreg rdi
          v1:64 = entryreg rsp
          v2:64 = const 8
          v3:64 = add v0, v2
          v4:64 = load v3
          v5:64 = const 24
          v6:64 = add v0, v5
          v7:64 = load v6
          v8:64 = add v4, v7
          v9:64 = const 8
          v10:64 = add v1, v9
          return [rax=v8, rsp=v10]
        ";
    let t = run(body, Some(0));
    let class = t.views.iter().find(|v| v.tag == Tag::class(0)).expect("the class view");
    assert_eq!(t.view_fields(class).iter().map(|f| f.offset).collect::<Vec<_>>(), [8]);
    // A class of unknown size (class 2) keeps what the method shows.
    let t = run(body, Some(2));
    let class = t.views.iter().find(|v| v.tag == Tag::class(2)).expect("the class view");
    assert_eq!(t.view_fields(class).iter().map(|f| f.offset).collect::<Vec<_>>(), [8, 24]);
}

/// A structure that reaches beyond a class's layout does not join the class's component
/// (TYPES.md section 3): its known size, or for a class of unknown size the end of its own
/// views' fields.
#[test]
fn the_merge_keeps_structures_reaching_beyond_a_class_apart() {
    let field = |offset| fd_analysis::types::unify::RecordedField {
        offset,
        bits: 64,
        kind: Kind::Int,
        pointee: Tag::NONE,
        name: None,
    };
    let inside = Tag::new(fd_ir::Va(0x5000), 0).unwrap();
    let beyond = Tag::new(fd_ir::Va(0x6000), 0).unwrap();
    let record = TypeRecord {
        views: vec![(Tag::class(0), 1), (inside, 1), (beyond, 2)],
        fields: vec![field(8), field(8), field(8), field(64)],
        merges: vec![(inside, Tag::class(0)), (beyond, Tag::class(0))],
        ..TypeRecord::default()
    };
    // Known size 16: the structure with a field at 64 stays its own.
    let sized = fd_analysis::types::unify::unify_classes([&record], |_| None, |_| Some(16));
    let class = sized.structs.iter().find(|s| s.tag == Tag::class(0)).expect("the class");
    assert_eq!(sized.struct_aliases(class), [inside]);
    assert!(sized.structs.iter().any(|s| s.tag == beyond));
    // Unknown size: the class's own fields end at 16.
    let unsized_ = unify([&record], |_| None);
    let class = unsized_.structs.iter().find(|s| s.tag == Tag::class(0)).expect("the class");
    assert_eq!(unsized_.struct_aliases(class), [inside]);
    // A known size of 72 holds both.
    let large = fd_analysis::types::unify::unify_classes([&record], |_| None, |_| Some(72));
    let class = large.structs.iter().find(|s| s.tag == Tag::class(0)).expect("the class");
    assert_eq!(large.struct_aliases(class).len(), 2);
}
