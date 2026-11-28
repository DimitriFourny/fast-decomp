//! Stack protectors, realigned and dynamic frames, unknown effects, escapes, exits: the rules and
//! refusals of STACK.md sections 1, 3, 4 and 7. Every case is verified and checked against its
//! input with the frame-aware checker (support).

mod support;

use fd_analysis::stack::{Balance, Base, CanaryFacts, CanarySource, MemoryReason, SlotKind, StackContext};
use fd_x86::regs::{FS_BASE, RAX, RBP, RBX, RDX};
use support::*;

const TLS: [CanarySource; 1] = [CanarySource::Tls { base: FS_BASE, offset: 0x28 }];

fn protected<'a>(sources: &'a [CanarySource], check: &'a dyn Fn(fd_ir::Va) -> bool) -> StackContext<'a> {
    StackContext { canary: CanaryFacts { sources, is_check: Some(check) }, ..StackContext::default() }
}

/// gcc 14: `mov rax, fs:0x28; mov [rsp+K], rax … mov rdx, [rsp+K]; sub rdx, fs:0x28; jne fail`, with
/// the difference left in `rdx` at the return. The check, the store and the loads go, `rdx` is 0.
#[test]
fn gcc_canary() {
    let check = target_is(0x3000);
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg fs_base
          v2:64 = entryreg rdi
          v3:64 = const 0x28
          v4:64 = add v1, v3
          v5:64 = load v4
          v6:64 = const 0xfffffffffffffff0
          v7:64 = add v0, v6
          store v7, v5
          v8:64 = const 0xffffffffffffffc8
          v9:64 = add v0, v8
          v10:64 = const 0xffffffffffffffd0
          v11:64 = add v0, v10
          v12:64 = const 0x2000
          v13 = call v12 direct=0x2000 [rdi=v11, rsp=v9] -> {rax}
          v14:64 = calldef v13, rax
          v15:64 = load v7
          v16:64 = load v4
          v17:64 = sub v15, v16
          v18:1 = ne v15, v16
          branch v18, b2, b1
        b1:
          v19:64 = const 8
          v20:64 = add v0, v19
          return [rax=v14, rdx=v17, rsp=v20]
        b2:
          v21:64 = const 0x3000
          v22 = call v21 direct=0x3000 noreturn [rdi=v2, rsp=v9] -> {rax}
          unreachable
        ",
        &SYSV,
        &protected(&TLS, &check),
    );
    run.expect(
        "
        b0:
          v0:64 = entryreg rsp
          v8:64 = const 0xffffffffffffffc8
          v9:64 = add v0, v8
          v10:64 = const 0xffffffffffffffd0
          v11:64 = add v0, v10
          v12:64 = const 0x2000
          v13 = call v12 direct=0x2000 [rdi=v11, rsp=v9] -> {rax}
          v14:64 = calldef v13, rax
          v17:64 = const 0
          return [rax=v14, rdx=v17]
        ",
    );
    let canary = run.frame.canary.expect("canary");
    assert_eq!((canary.offset, canary.checks, canary.mask), (-16, 1, None));
    assert_eq!(run.slot(-16).kind, SlotKind::Canary);
    assert!(run.frame.premises.protector);
}

/// clang: `cmp rax, [rsp+K]` with the canary loaded first, an `eq` test and the failing call in a
/// block reached when the comparison is false.
#[test]
fn clang_canary() {
    let check = target_is(0x3000);
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg fs_base
          v3:64 = const 0x28
          v4:64 = add v1, v3
          v5:64 = load v4
          v6:64 = const 0xfffffffffffffff0
          v7:64 = add v0, v6
          store v7, v5
          v16:64 = load v4
          v15:64 = load v7
          v18:1 = eq v16, v15
          branch v18, b1, b2
        b1:
          v19:64 = const 8
          v20:64 = add v0, v19
          return [rsp=v20]
        b2:
          v21:64 = const 0x3000
          v22 = call v21 direct=0x3000 noreturn [rsp=v7] -> {rax}
          unreachable
        ",
        &SYSV,
        &protected(&TLS, &check),
    );
    run.expect("b0:\n return []");
    assert!(run.frame.canary.is_some());
}

/// mingw-clang: the guard through `.refptr.__stack_chk_guard`, xored with the frame pointer.
#[test]
fn mingw_canary_through_refptr_with_mask() {
    let check = target_is(0x3000);
    let sources = [CanarySource::Indirect(0x5000)];
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = const 0x5000
          v2:64 = load v1
          v3:64 = load v2
          v4:64 = const 0xffffffffffffffe0
          v5:64 = add v0, v4
          v6:64 = xor v3, v5
          v7:64 = const 0xffffffffffffffd8
          v8:64 = add v0, v7
          store v8, v6
          v9:64 = load v8
          v10:64 = xor v9, v5
          v11:64 = load v2
          v12:1 = ne v11, v10
          branch v12, b2, b1
        b1:
          v19:64 = const 8
          v20:64 = add v0, v19
          return [rsp=v20]
        b2:
          v21:64 = const 0x3000
          v22 = call v21 direct=0x3000 noreturn [rsp=v5] -> {rax}
          unreachable
        ",
        &WIN64,
        &protected(&sources, &check),
    );
    run.expect("b0:\n return []");
    assert_eq!(run.frame.canary.map(|c| c.mask), Some(Some(-32)));
    // The xor with the frame pointer is not an escape.
    assert!(!run.frame.escaped);
}

/// MSVC: `__security_check_cookie(cookie ^ rsp)`, a call that returns; removed when its results are
/// unused.
#[test]
fn msvc_cookie_check_call() {
    let check = target_is(0x3000);
    let sources = [CanarySource::Global(0x5000)];
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = const 0x5000
          v3:64 = load v1
          v4:64 = const 0xffffffffffffffc8
          v5:64 = add v0, v4
          v6:64 = xor v3, v5
          v7:64 = const 0xfffffffffffffff0
          v8:64 = add v0, v7
          store v8, v6
          v9:64 = load v8
          v10:64 = xor v9, v5
          v21:64 = const 0x3000
          v22 = call v21 direct=0x3000 [rcx=v10, rsp=v5] -> {rax}
          v19:64 = const 8
          v20:64 = add v0, v19
          return [rsp=v20]
        ",
        &WIN64,
        &protected(&sources, &check),
    );
    run.expect("b0:\n return []");
}

/// The same check whose call result is read afterwards stays entirely (the call cannot go).
#[test]
fn msvc_cookie_check_with_used_result_stays() {
    let check = target_is(0x3000);
    let sources = [CanarySource::Global(0x5000)];
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = const 0x5000
          v3:64 = load v1
          v7:64 = const 0xfffffffffffffff0
          v8:64 = add v0, v7
          store v8, v3
          v9:64 = load v8
          v21:64 = const 0x3000
          v22 = call v21 direct=0x3000 [rcx=v9, rsp=v8] -> {rax}
          v23:64 = calldef v22, rax
          v19:64 = const 8
          v20:64 = add v0, v19
          return [rax=v23, rsp=v20]
        ",
        &WIN64,
        &protected(&sources, &check),
    );
    // Not a canary; the slot is then an ordinary promoted local: the call stays with the value.
    assert!(run.frame.canary.is_none());
    assert_eq!(run.slot(-16).kind, SlotKind::Promoted);
    assert_eq!(
        run.after
            .blocks()
            .flat_map(|b| run.after.block_insts(b))
            .filter(|&i| run.after.op(i) == fd_ir::Op::Call)
            .count(),
        1
    );
}

const GCC_CANARY: &str = "
    b0:
      v0:64 = entryreg rsp
      v1:64 = entryreg fs_base
      v3:64 = const 0x28
      v4:64 = add v1, v3
      v5:64 = load v4
      v6:64 = const 0xfffffffffffffff0
      v7:64 = add v0, v6
      store v7, v5
      v15:64 = load v7
      v16:64 = load v4
      v18:1 = ne v15, v16
      branch v18, b2, b1
    b1:
      v19:64 = const 8
      v20:64 = add v0, v19
      return [rsp=v20]
    b2:
      v21:64 = const 0x3000
      v22 = call v21 direct=0x3000 noreturn [rsp=v7] -> {rax}
      unreachable
    ";

/// Without the context facts nothing is removed; with a check function that is not the one
/// called, neither.
#[test]
fn canary_needs_the_context() {
    let run = analyze_sysv(GCC_CANARY);
    assert!(run.frame.canary.is_none());
    let check = target_is(0x3001);
    let run = analyze_with(GCC_CANARY, &SYSV, &protected(&TLS, &check));
    assert!(run.frame.canary.is_none());
}

/// A canary slot that is also read elsewhere is not a canary: nothing is removed.
#[test]
fn canary_slot_read_elsewhere_stays() {
    let check = target_is(0x3000);
    let body = GCC_CANARY
        .replace("return [rsp=v20]", "v30:64 = load v7\n v31:64 = add v0, v19\n return [rax=v30, rsp=v31]");
    let run = analyze_with(&body, &SYSV, &protected(&TLS, &check));
    assert!(run.frame.canary.is_none());
}

/// gcc's realigned frame (`and rsp, -32`): accesses on the aligned base are classified but stay
/// memory; the saved frame pointer is promoted and the exit through it is balanced.
#[test]
fn realigned_frame() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbp
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:64 = const 0xffffffffffffffe0
          v6:64 = and v4, v5
          v7:64 = const 0xffffffffffffffc0
          v8:64 = add v6, v7
          store v8, v2
          v9:64 = load v8
          v10:64 = load v4
          v11:64 = const 8
          v12:64 = add v0, v11
          return [rax=v9, rbp=v10, rsp=v12]
        ",
    );
    assert_eq!(run.frame.aligned_bases.len(), 1);
    assert_eq!((run.frame.aligned_bases[0].lo, run.frame.aligned_bases[0].hi), (-39, -8));
    let aligned = run.frame.slots.iter().find(|s| s.base == Base::Aligned(0)).expect("aligned slot");
    assert_eq!((aligned.offset, aligned.kind), (-64, SlotKind::Memory(MemoryReason::Aligned)));
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBP));
    assert!(run.frame.balanced);
}

/// Dynamic allocation with a frame pointer (`sub rsp, rax` after the saves; `leave`): the stack
/// pointer at the call is only known to be below the fixed frame, accesses through it are
/// unclassified, the saves stay promoted but their stores are kept, and the exit is balanced
/// through `rbp`.
#[test]
fn dynamic_allocation() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbp
          v2:64 = entryreg rbx
          v3:64 = entryreg rdi
          v4:64 = const 0xfffffffffffffff8
          v5:64 = add v0, v4
          store v5, v1
          v6:64 = const 0xfffffffffffffff0
          v7:64 = add v0, v6
          store v7, v2
          v8:64 = sub v7, v3
          v9:64 = const 0xfffffffffffffff0
          v10:64 = and v8, v9
          store v10, v3
          v11:64 = const 0x2000
          v12 = call v11 direct=0x2000 [rdi=v10, rsp=v10] -> {rax}
          v13:64 = calldef v12, rax
          v14:64 = load v7
          v15:64 = load v5
          v16:64 = const 8
          v17:64 = add v0, v16
          return [rax=v13, rbx=v14, rbp=v15, rsp=v17]
        ",
    );
    assert!(run.frame.dynamic);
    assert_eq!(run.frame.unclassified_accesses, 1);
    assert_eq!(run.slot(-16).kind, SlotKind::Saved(RBX));
    assert!(run.frame.preserved.contains(RBX) && run.frame.preserved.contains(RBP));
    assert_eq!(run.stats.stack.stores_kept, 2);
    assert!(run.frame.balanced);
    assert_eq!(run.frame.calls[0].sp, None);
}

/// Win64 `__chkstk`/`___chkstk_ms` once the call's register effect is known (it preserves `rax`):
/// `mov eax, SIZE; call __chkstk; sub rsp, rax` is a constant frame like any other.
#[test]
fn stack_probe_with_known_effect() {
    let run = analyze_win64(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v0, v2
          store v3, v1
          v4:64 = const 0x1028
          v5:64 = const 0x4000
          v6 = call v5 direct=0x4000 [rsp=v3] -> {}
          v7:64 = sub v3, v4
          v8:64 = const 0x2000
          v9 = call v8 direct=0x2000 [rsp=v7] -> {rax}
          v10:64 = calldef v9, rax
          v11:64 = load v3
          v12:64 = const 8
          v13:64 = add v0, v12
          return [rax=v10, rbx=v11, rsp=v13]
        ",
    );
    assert!(!run.frame.dynamic);
    assert_eq!(run.frame.calls[1].sp, Some(-0x1030));
    assert_eq!(run.frame.frame_size, 0x1030);
    assert!(run.frame.preserved.contains(RBX));
}

/// An unknown effect that reads the stack pointer (an unlifted x87 store to the stack) is an
/// unbounded escape: locals stay memory, the saved register stays promoted with its store kept.
#[test]
fn unknown_effect_on_the_stack() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:64 = const 0xffffffffffffffe0
          v6:64 = add v0, v5
          store v6, v2
          v7 = unknown unlifted mem=rw [rsp=v6] -> {}
          v8:64 = load v6
          v9:64 = load v4
          v10:64 = const 8
          v11:64 = add v0, v10
          return [rax=v8, rbx=v9, rsp=v11]
        ",
    );
    assert_eq!(run.slot(-32).kind, SlotKind::Memory(MemoryReason::Escaped));
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBX));
    assert_eq!(run.frame.escape_floor, None);
    assert_eq!(run.stats.stack.stores_kept, 1);
}

/// The analysis is flow-insensitive: a local only used before the escaping call still stays memory.
#[test]
fn escape_after_the_accesses() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0xffffffffffffffe0
          v3:64 = add v0, v2
          store v3, v1
          v4:64 = load v3
          v5:64 = const 0xfffffffffffffff0
          v6:64 = add v0, v5
          v7:64 = const 0x2000
          v8 = call v7 direct=0x2000 [rdi=v6, rsi=v4, rsp=v3] -> {rax}
          v10:64 = const 8
          v11:64 = add v0, v10
          return [rsp=v11]
        ",
    );
    assert_eq!(run.slot(-32).kind, SlotKind::Memory(MemoryReason::Escaped));
}

/// An indexed access `rsp + rdi*8 + c` is unclassified; it is an escape (unbounded for a signed
/// index) and the frame's other slots stay memory.
#[test]
fn indexed_local_array() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0xffffffffffffffc0
          v3:64 = add v0, v2
          v4:64 = const 7
          store v3, v4
          v5:8 = const 3
          v6:64 = shl v1, v5
          v7:64 = add v3, v6
          v8:64 = load v7
          v9:64 = load v3
          v10:64 = add v8, v9
          v11:64 = const 8
          v12:64 = add v0, v11
          return [rax=v10, rsp=v12]
        ",
    );
    assert_eq!(run.frame.unclassified_accesses, 1);
    assert_eq!(run.frame.escape_floor, None);
    assert_eq!(run.slot(-64).kind, SlotKind::Memory(MemoryReason::Escaped));
}

/// A zero-extended index keeps the escape bounded at the array's offset.
#[test]
fn indexed_with_a_non_negative_index() {
    let run = analyze_with(
        "
        b0:
          v0:64 = entryreg rsp
          v1:32 = entryreg rdi
          v2:64 = const 0xffffffffffffffc0
          v3:64 = add v0, v2
          v5:64 = zext v1
          v7:64 = add v3, v5
          v8:8 = load v7
          v13:64 = zext v8
          v11:64 = const 8
          v12:64 = add v0, v11
          return [rax=v13, rsp=v12]
        "
        .replace("v1:32 = entryreg rdi", "v14:64 = entryreg rdi\n v1:32 = trunc v14")
        .as_str(),
        &SYSV,
        &floor_rule(),
    );
    assert_eq!(run.frame.escape_floor, Some(-64));
}

/// A store through an index that random inputs drive out of its array, onto the saved register's
/// slot before the register is saved there, and a load through the same index after the save:
/// the original reads the saved value back, the promoted version (no store of the save) what
/// strayed there. Premise P8(b) excludes such a store, so the checker does not compare that run.
/// OpenRCT2's `BrotliBuildCodeLengthsHuffmanTable` failed `verify(stack)` this way: `offsets[]`
/// indexed by random code lengths, `sorted[]` written through the offsets read back.
#[test]
fn a_stray_store_onto_a_saved_slot_is_not_compared() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = entryreg rdi
          v3:64 = entryreg rsi
          v4:64 = entryreg rdx
          v5:64 = const 0xffffffffffffffd0
          v6:64 = add v0, v5
          v7:64 = const 7
          v8:64 = and v2, v7
          v9:8 = const 3
          v10:64 = shl v8, v9
          v11:64 = add v6, v10
          store v11, v3
          v12:64 = const 0xfffffffffffffff8
          v13:64 = add v0, v12
          store v13, v1
          v14:64 = load v11
          store v4, v14
          v15:64 = load v13
          v16:64 = const 8
          v17:64 = add v0, v16
          return [rbx=v15, rsp=v17]
        ",
    );
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBX));
    assert!(run.frame.preserved.contains(RBX));
}

/// A tail call: a store to the incoming argument area reaching it stays (the tail callee's stack
/// argument); the stack pointer at the jump is balanced and removed, preserved registers too.
#[test]
fn tail_call_with_a_stack_argument() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = entryreg rdi
          v3:64 = const 8
          v4:64 = add v0, v3
          store v4, v2
          v5:64 = const 0x2000
          tailcall v5 direct=0x2000 [rdi=v2, rbx=v1, rsp=v0]
        ",
    );
    run.expect(
        "
        b0:
          v0:64 = entryreg rsp
          v2:64 = entryreg rdi
          v3:64 = const 8
          v4:64 = add v0, v3
          store v4, v2
          v5:64 = const 0x2000
          tailcall v5 direct=0x2000 [rdi=v2]
        ",
    );
    assert_eq!(run.frame.exits[0].balance, Balance::Balanced);
    assert!(run.frame.preserved.contains(RBX));
}

/// An unresolved indirect jump may continue in this function: the stores reaching it stay, and no
/// register is claimed preserved.
#[test]
fn indirect_jump_keeps_the_stores() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:64 = const 0xffffffffffffffe0
          v6:64 = add v0, v5
          store v6, v2
          ijump v2 [rbx=v1, rsp=v6]
        ",
    );
    assert_eq!(run.stats.stack.stores_kept, 2);
    assert!(run.frame.preserved.is_empty());
}

/// An entry block with predecessors (no entry values can be merged there): nothing is promoted.
#[test]
fn entry_with_predecessors() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0xfffffffffffffff0
          v3:64 = add v0, v2
          store v3, v1
          v4:64 = load v3
          v5:64 = const 0
          v6:1 = eq v4, v5
          branch v6, b0, b1
        b1:
          v7:64 = const 8
          v8:64 = add v0, v7
          return [rax=v4, rsp=v8]
        ",
    );
    assert_eq!(run.slot(-16).kind, SlotKind::Memory(MemoryReason::EntryLoop));
}

/// A variadic function's register save area: the argument registers are stored, `va_list` takes
/// the area's address; the area stays memory and is not mistaken for saved registers.
#[test]
fn variadic_register_save_area() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rsi
          v2:64 = entryreg rdx
          v3:64 = entryreg rbx
          v10:64 = const 0xfffffffffffffff8
          v11:64 = add v0, v10
          store v11, v3
          v4:64 = const 0xffffffffffffffa8
          v5:64 = add v0, v4
          store v5, v1
          v6:64 = const 0xffffffffffffffb0
          v7:64 = add v0, v6
          store v7, v2
          v8:64 = const 0xffffffffffffffa0
          v9:64 = add v0, v8
          v12:64 = const 0xffffffffffffff80
          v13:64 = add v0, v12
          v14:64 = const 0x2000
          v15 = call v14 direct=0x2000 [rdi=v9, rsp=v13] -> {rax}
          v16:64 = calldef v15, rax
          v17:64 = load v11
          v18:64 = const 8
          v19:64 = add v0, v18
          return [rax=v16, rbx=v17, rsp=v19]
        ",
    );
    assert_eq!(run.slot(-88).kind, SlotKind::Memory(MemoryReason::Escaped));
    assert_eq!(run.slot(-80).kind, SlotKind::Memory(MemoryReason::Escaped));
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBX));
    assert!(run.frame.preserved.contains(RBX));
}

/// A store at the stack pointer of a `noreturn` call stays (it may be an argument; nothing is live
/// after the call to bound the area).
#[test]
fn store_before_a_noreturn_call_stays() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rdi
          v2:64 = const 0xffffffffffffffe0
          v3:64 = add v0, v2
          store v3, v1
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 noreturn [rsp=v3] -> {}
          unreachable
        ",
    );
    assert_eq!(run.slot(-32).kind, SlotKind::Promoted);
    assert_eq!(run.stats.stack.stores_kept, 1);
    assert_eq!(run.frame.call_args(&run.frame.calls[0]).len(), 1);
}

/// Registers left `undef.clobber` by a call at the return are recorded for the interface stage, and
/// stay in the snapshot.
#[test]
fn clobbered_registers_at_the_exit() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = undef.clobber rdx
          v2:64 = const 0xfffffffffffffff8
          v3:64 = add v0, v2
          v4:64 = const 0x2000
          v5 = call v4 direct=0x2000 [rsp=v3] -> {rax} clobbers {rdx}
          v6:64 = calldef v5, rax
          v7:64 = const 8
          v8:64 = add v0, v7
          return [rax=v6, rdx=v1, rsp=v8]
        ",
    );
    let exit = run.frame.exits[0];
    assert!(exit.clobbered.contains(RDX) && !exit.clobbered.contains(RAX));
}

/// gcc's `mov [rbp + rdx*4 - 0x10], ecx` with `rbp` the saved frame pointer's own slot address:
/// the indexed address escapes at its constant part (the array), not inside the save slot, so the
/// save stays promoted.
#[test]
fn indexed_through_the_frame_pointer() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbp
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:8 = const 2
          v6:64 = shl v2, v5
          v7:64 = add v4, v6
          v8:64 = const 0xfffffffffffffff0
          v9:64 = add v7, v8
          v10:32 = trunc v2
          store v9, v10
          v11:64 = load v4
          v12:64 = const 8
          v13:64 = add v0, v12
          return [rbp=v11, rsp=v13]
        ",
    );
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBP));
    assert!(run.frame.preserved.contains(RBP));
    assert_eq!(run.frame.unclassified_accesses, 1);
}

/// A loop bound one past a local array that is the address of the saved `rbp` (gcc's
/// `lea rbp, [rsp+0x200]` in `vdbeSorterSort`): only compared, so the save stays promoted.
#[test]
fn end_pointer_compared_with_a_save_slot_address() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbp
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:1 = eq v2, v4
          v6:64 = zext v5
          v7:64 = load v4
          v8:64 = const 8
          v9:64 = add v0, v8
          return [rax=v6, rbp=v7, rsp=v9]
        ",
    );
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBP));
    assert!(run.frame.escaped);
}

/// An inlined `memcpy` steps a pointer into a local array back by a run-time amount: an unbounded
/// escape, but the stack pointer itself is never lost, so the save's store goes.
#[test]
fn array_pointer_stepped_back() {
    let run = analyze_sysv(
        "
        b0:
          v0:64 = entryreg rsp
          v1:64 = entryreg rbx
          v2:64 = entryreg rdi
          v3:64 = const 0xfffffffffffffff8
          v4:64 = add v0, v3
          store v4, v1
          v5:64 = const 0xffffffffffffffb8
          v6:64 = add v0, v5
          v7:64 = sub v6, v2
          v8:64 = load v7
          v9:64 = load v4
          v10:64 = const 8
          v11:64 = add v0, v10
          return [rax=v8, rbx=v9, rsp=v11]
        ",
    );
    assert_eq!(run.slot(-8).kind, SlotKind::Saved(RBX));
    assert_eq!((run.stats.stack.stores_kept, run.stats.stack.stores_removed), (0, 1));
    assert_eq!(run.frame.escape_floor, None);
}
