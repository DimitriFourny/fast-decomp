//! The rules that rest on the stack depth (docs/internals/DISCOVERY.md, *Stack depth*), on hand-assembled
//! code: indirect tail calls, fall-ins that cannot happen, and code that runs on the frame of the
//! function that jumps to it. Each rule has its negative case and its "depth unknown" case, where
//! discovery does what it did without the depth.

mod support;

use fd_core::{BlockEnd, DiagCode, Va};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use support::{
    DATA, PE_TEXT, RODATA, Unwind, asm, asm_at, check_graphs, ends, graph_at, mini_elf, mini_pe, run,
    run_entries,
};

type R = Result<Vec<CodeLabel>, IcedError>;

fn kinds(program: &fd_discover::Program, entry: u64) -> Vec<BlockEnd> {
    ends(&graph_at(program, entry)).into_iter().map(|e| e.1).collect()
}

fn is_function(program: &fd_discover::Program, va: u64) -> bool {
    program.functions().any(|f| f.entry().0 == va)
}

// ---- indirect tail calls ----------------------------------------------------------------------

#[test]
fn indirect_jumps_through_a_pointer_with_the_frame_released_are_tail_calls() {
    let (text, at) = asm(|a| -> R {
        let mut labels: Vec<CodeLabel> = (0..8).map(|_| a.create_label()).collect();
        // 0: a method pointer of an object, no frame
        a.set_label(&mut labels[0])?;
        a.mov(rax, qword_ptr(rdi + 0x10))?;
        a.jmp(rax)?;
        // 1: a callback field after the frame is released
        a.set_label(&mut labels[1])?;
        a.push(rbx)?;
        a.sub(rsp, 0x20)?;
        a.mov(rbx, rdi)?;
        a.call(labels[0])?;
        a.mov(rdi, rbx)?;
        a.add(rsp, 0x20)?;
        a.pop(rbx)?;
        a.jmp(qword_ptr(rdi + 8))?;
        // 2: a hook in a writable global
        a.set_label(&mut labels[2])?;
        a.jmp(qword_ptr(DATA))?;
        // 3: a register pushed: no tail call
        a.set_label(&mut labels[3])?;
        a.push(rbx)?;
        a.jmp(rax)?;
        // 4: the stack pointer is lost (realigned without a frame pointer): depth unknown
        a.set_label(&mut labels[4])?;
        a.and(rsp, -16)?;
        a.jmp(rax)?;
        // 5: the shape of a switch whose table base is not known: no pointer
        a.set_label(&mut labels[5])?;
        a.movsxd(rax, dword_ptr(rdx + rcx * 4))?;
        a.add(rax, rdx)?;
        a.jmp(rax)?;
        // 6: an array of function pointers
        a.set_label(&mut labels[6])?;
        a.mov(eax, edi)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))?;
        // 7: a frame pointer brings the depth back after a realignment
        a.set_label(&mut labels[7])?;
        a.push(rbp)?;
        a.mov(rbp, rsp)?;
        a.and(rsp, -32)?;
        a.sub(rsp, 0x40)?;
        a.mov(rax, qword_ptr(rdi))?;
        a.leave()?;
        a.jmp(rax)?;
        Ok(labels)
    });
    let rodata: Vec<u8> = [at[0], at[1], 0, 0, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let image = mini_elf(&text, &rodata, &[0; 16], at[0]);
    let program = run_entries(&image, &at);
    check_graphs(&image, &program);
    let tail = BlockEnd::TailCall { target: None };
    assert_eq!(kinds(&program, at[0]), [tail]);
    assert_eq!(kinds(&program, at[1]), [tail]);
    assert_eq!(kinds(&program, at[2]), [tail]);
    assert_eq!(kinds(&program, at[3]), [BlockEnd::IndirectJump]);
    assert_eq!(kinds(&program, at[4]), [BlockEnd::IndirectJump]);
    assert_eq!(kinds(&program, at[5]), [BlockEnd::IndirectJump]);
    assert_eq!(kinds(&program, at[6]), [tail]);
    assert_eq!(kinds(&program, at[7]), [tail]);
    let stats = program.stats();
    assert_eq!((stats.indirect_tail_calls, stats.unresolved_other), (5, 3));
    // A tail call through a pointer is no edge of the call graph and proves nothing about
    // noreturn.
    let f0 = program.function_at(Va(at[0])).unwrap();
    assert!(program.callees(f0).is_empty() && !program.function(f0).is_noreturn());
}

/// More shapes of a code pointer (MSVC.md): what a call returned (`GetProcAddress`, a lookup of
/// a handler), an entry of an array of function pointers in an object whose index nothing
/// bounds (SDL's `cvt->filters[++cvt->filter_index](cvt, format)`), and a pointer after MSVC's
/// epilogue through `r11` (`lea r11, [rsp+n] … mov rsp, r11`). The same array entry with a
/// bounded index has the shape of a switch whose table base is in a register: no tail call.
#[test]
fn call_results_object_arrays_and_the_r11_epilogue_give_tail_calls() {
    let (text, at) = asm(|a| -> R {
        let mut l: Vec<CodeLabel> = (0..5).map(|_| a.create_label()).collect();
        // 0: a function pointer a call returns
        a.set_label(&mut l[0])?;
        a.sub(rsp, 0x28)?;
        a.call(qword_ptr(DATA))?;
        a.add(rsp, 0x28)?;
        a.jmp(rax)?;
        // 1: entry `++i` of a pointer array in the object
        a.set_label(&mut l[1])?;
        a.push(rbx)?;
        a.movsxd(rax, dword_ptr(rcx + 0x80))?;
        a.lea(edx, dword_ptr(rax + 1))?;
        a.mov(dword_ptr(rcx + 0x80), edx)?;
        a.mov(r8, qword_ptr(rcx + rax * 8 + 0x38))?;
        a.pop(rbx)?;
        a.jmp(r8)?;
        // 2: the same entry with a bound on the index: a switch's shape
        a.set_label(&mut l[2])?;
        a.cmp(rax, 5)?;
        a.ja(l[4])?;
        a.mov(r8, qword_ptr(rcx + rax * 8 + 0x38))?;
        a.jmp(r8)?;
        // 3: MSVC's epilogue through r11
        a.set_label(&mut l[3])?;
        a.push(rdi)?;
        a.sub(rsp, 0x50)?;
        a.mov(rdi, rcx)?;
        a.call(qword_ptr(DATA + 8))?;
        a.mov(rax, qword_ptr(rdi + 8))?;
        a.lea(r11, qword_ptr(rsp + 0x50))?;
        a.mov(rbx, qword_ptr(r11 + 0x10))?;
        a.mov(rsp, r11)?;
        a.pop(rdi)?;
        a.jmp(rax)?;
        a.set_label(&mut l[4])?;
        a.ret()?;
        Ok(l)
    });
    let image = mini_elf(&text, &[0; 16], &[0; 16], at[0]);
    let program = run_entries(&image, &at[..4]);
    check_graphs(&image, &program);
    let tail = BlockEnd::TailCall { target: None };
    assert_eq!(kinds(&program, at[0]).last(), Some(&tail));
    assert_eq!(kinds(&program, at[1]).last(), Some(&tail));
    assert!(kinds(&program, at[2]).contains(&BlockEnd::IndirectJump));
    assert_eq!(kinds(&program, at[3]).last(), Some(&tail));
}

// ---- fall-ins that cannot happen ---------------------------------------------------------------

#[test]
fn a_fall_in_with_a_frame_on_the_stack_ends_at_the_last_call() {
    let (text, at) = asm(|a| -> R {
        let mut labels: Vec<CodeLabel> = (0..7).map(|_| a.create_label()).collect();
        // 0: a callee whose noreturn cannot be proven (it tail-calls through a pointer)
        a.set_label(&mut labels[0])?;
        a.jmp(qword_ptr(rdi))?;
        // 1: frame, call, gcc's `nop` marker and padding, then the next function (2)
        a.set_label(&mut labels[1])?;
        a.push(rbx)?;
        a.sub(rsp, 0x20)?;
        a.call(labels[0])?;
        a.nop()?;
        a.nop()?;
        a.set_label(&mut labels[2])?;
        a.xor(eax, eax)?;
        a.ret()?;
        // 3: no frame: the fall-in stays
        a.set_label(&mut labels[3])?;
        a.call(labels[0])?;
        a.nop()?;
        a.set_label(&mut labels[4])?;
        a.xor(eax, eax)?;
        a.ret()?;
        // 5: a frame, but code after the call: the fall-in stays
        a.set_label(&mut labels[5])?;
        a.push(rbx)?;
        a.call(labels[0])?;
        a.mov(eax, 1)?;
        a.set_label(&mut labels[6])?;
        a.xor(eax, eax)?;
        a.ret()?;
        Ok(labels)
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = run_entries(&image, &at);
    check_graphs(&image, &program);
    let p = graph_at(&program, at[1]);
    assert_eq!(ends(&p), [(at[1], BlockEnd::NoReturnCall)]);
    assert!(p.all_calls()[0].noreturn);
    assert_eq!(p.blocks().as_slice()[0].end.0, at[2] - 2, "the block ends after the call");
    assert!(
        program.diagnostics().iter().any(|d| d.code == DiagCode::Heuristic && d.va == Some(Va(at[1] + 5)))
    );
    let callers = |va: u64| program.callers(program.function_at(Va(va)).unwrap()).len();
    assert_eq!(callers(at[2]), 0);
    assert!(program.function(program.function_at(Va(at[1])).unwrap()).is_noreturn());
    assert_eq!(kinds(&program, at[3]), [BlockEnd::FallOut { target: Va(at[4]) }]);
    assert_eq!(kinds(&program, at[5]), [BlockEnd::FallOut { target: Va(at[6]) }]);
    assert_eq!((callers(at[4]), callers(at[6])), (1, 1));
}

// ---- code on the frame of the function that jumps to it (PE unwind records) -------------------

/// `UNWIND_INFO` code slots: `offset | op << 8 | info << 12`.
const fn code(offset: u8, op: u16, info: u16) -> u16 {
    offset as u16 | op << 8 | info << 12
}
const RBX: u16 = 3;
const PUSH_NONVOL: u16 = 0;
const ALLOC_SMALL: u16 = 2;
const SET_FPREG: u16 = 3;
const SAVE_NONVOL: u16 = 4;
/// The prologue `push rbx; sub rsp, 0x20` (5 bytes).
const PROLOGUE: [u16; 2] = [code(5, ALLOC_SMALL, 3), code(1, PUSH_NONVOL, RBX)];
/// What gcc writes for a part split off a function with that prologue: rbx saved at
/// `[rsp+0x20]`, 0x28 bytes on the stack, before the first instruction.
const COLD: [u16; 3] = [code(0, SAVE_NONVOL, RBX), 0x20 / 8, code(0, ALLOC_SMALL, 4)];

/// `push rbx; sub rsp, 0x20`.
fn prologue(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.push(rbx)?;
    a.sub(rsp, 0x20)
}

/// `add rsp, 0x20; pop rbx`.
fn epilogue(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.add(rsp, 0x20)?;
    a.pop(rbx)
}

#[test]
fn code_entered_with_a_frame_on_the_stack_is_part_of_its_one_jumper() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..10).map(|_| a.create_label()).collect();
        // 0: p jumps to 1 with its frame on the stack; 1 has an ordinary record
        a.set_label(&mut l[0])?;
        prologue(a)?;
        a.test(ecx, ecx)?;
        a.jne(l[1])?;
        epilogue(a)?;
        a.ret()?;
        a.set_label(&mut l[1])?;
        a.mov(ecx, 1)?;
        a.call(l[9])?;
        epilogue(a)?;
        a.ret()?;
        // 2: a real tail call of 3 (frame released)
        a.set_label(&mut l[2])?;
        prologue(a)?;
        a.call(l[9])?;
        epilogue(a)?;
        a.jmp(l[3])?;
        a.set_label(&mut l[3])?;
        a.xor(eax, eax)?;
        a.ret()?;
        // 4: depth lost before the jump to 5 (and 5 releases nothing): as without the depth
        a.set_label(&mut l[4])?;
        a.and(rsp, -16)?;
        a.test(ecx, ecx)?;
        a.jne(l[5])?;
        a.ret()?;
        a.set_label(&mut l[5])?;
        a.xor(eax, eax)?;
        a.ret()?;
        // 6: depth lost before the jump to 7, but 7 releases a frame it did not allocate
        a.set_label(&mut l[6])?;
        prologue(a)?;
        a.and(rsp, -16)?;
        a.test(ecx, ecx)?;
        a.jne(l[7])?;
        a.ret()?;
        a.set_label(&mut l[7])?;
        epilogue(a)?;
        a.ret()?;
        // 8: unused; 9: a leaf
        a.set_label(&mut l[8])?;
        a.int3()?;
        a.set_label(&mut l[9])?;
        a.ret()?;
        Ok(l)
    });
    let leaf = |start: u64, end: u64| Unwind { start, end, prolog: 0, codes: &[] };
    let framed = |start: u64, end: u64| Unwind { start, end, prolog: 5, codes: &PROLOGUE };
    let records = [
        framed(at[0], at[1]),
        leaf(at[1], at[2]),
        framed(at[2], at[3]),
        leaf(at[3], at[4]),
        leaf(at[4], at[5]),
        leaf(at[5], at[6]),
        framed(at[6], at[7]),
        leaf(at[7], at[8]),
        leaf(at[9], at[9] + 1),
    ];
    let image = mini_pe(&text, &records, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    // 1 is part of 0; 3, 5 stay functions; 7 is part of 6.
    assert!(!is_function(&program, at[1]) && !is_function(&program, at[7]));
    assert!(is_function(&program, at[3]) && is_function(&program, at[5]));
    let p = graph_at(&program, at[0]);
    assert!(p.block_at(Va(at[1])).is_some());
    assert!(kinds(&program, at[2]).contains(&BlockEnd::TailCall { target: Some(Va(at[3])) }));
    assert!(kinds(&program, at[4]).contains(&BlockEnd::CondTailCall { target: Va(at[5]) }));
    assert!(graph_at(&program, at[6]).block_at(Va(at[7])).is_some());
    assert_eq!(program.stats().merged_fragments, 2);
}

#[test]
fn the_unwind_record_of_a_fragment_gives_its_depth() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..5).map(|_| a.create_label()).collect();
        // 0 and 1 both jump to the fragment 2, which is shared and stays a function. Its
        // record says 0x28 bytes are on the stack: the jump after the epilogue is a tail call.
        for i in 0..2 {
            a.set_label(&mut l[i])?;
            prologue(a)?;
            a.mov(rcx, qword_ptr(rcx))?;
            a.test(rcx, rcx)?;
            a.je(l[2])?;
            a.mov(rcx, qword_ptr(rcx))?;
            a.jmp(l[3])?;
        }
        a.set_label(&mut l[2])?;
        a.mov(rax, qword_ptr(rdx))?;
        epilogue(a)?;
        a.jmp(rax)?;
        // 3: shared too; its record has a frame register: depth unknown, the jump stays
        a.set_label(&mut l[3])?;
        a.mov(rax, qword_ptr(rdx))?;
        epilogue(a)?;
        a.jmp(rax)?;
        a.set_label(&mut l[4])?;
        a.int3()?;
        Ok(l)
    });
    let framed = |start: u64, end: u64| Unwind { start, end, prolog: 5, codes: &PROLOGUE };
    let with_fp: [u16; 4] = [code(0, SET_FPREG, 0), COLD[0], COLD[1], COLD[2]];
    let records = [
        framed(at[0], at[1]),
        framed(at[1], at[2]),
        Unwind { start: at[2], end: at[3], prolog: 0, codes: &COLD },
        Unwind { start: at[3], end: at[4], prolog: 0, codes: &with_fp },
    ];
    let image = mini_pe(&text, &records, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(is_function(&program, at[2]) && is_function(&program, at[3]));
    assert_eq!(kinds(&program, at[2]), [BlockEnd::TailCall { target: None }]);
    assert_eq!(kinds(&program, at[3]), [BlockEnd::IndirectJump]);
}

#[test]
fn a_fragment_ending_in_a_call_does_not_run_into_the_next_fragment() {
    // gcc's cold sections: the fragments of different functions follow each other, each ends
    // with a call that does not return (unproven here) and a `nop`.
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..8).map(|_| a.create_label()).collect();
        // 0 and 1 each jump to their fragment, 2 and 3
        for (i, fragment) in [(0, 2), (1, 3)] {
            a.set_label(&mut l[i])?;
            prologue(a)?;
            a.test(ecx, ecx)?;
            a.jne(l[fragment])?;
            epilogue(a)?;
            a.ret()?;
        }
        a.set_label(&mut l[2])?;
        a.mov(ecx, 1)?;
        a.call(l[6])?;
        a.nop()?;
        a.set_label(&mut l[3])?;
        a.mov(ecx, 2)?;
        a.call(l[6])?;
        a.nop()?;
        // 4: the function that follows them
        a.set_label(&mut l[4])?;
        a.xor(eax, eax)?;
        a.ret()?;
        a.set_label(&mut l[5])?;
        a.int3()?;
        // 6: may return as far as discovery can tell
        a.set_label(&mut l[6])?;
        a.jmp(qword_ptr(rcx))?;
        a.set_label(&mut l[7])?;
        a.int3()?;
        Ok(l)
    });
    let framed = |start: u64, end: u64| Unwind { start, end, prolog: 5, codes: &PROLOGUE };
    let cold = |start: u64, end: u64| Unwind { start, end, prolog: 0, codes: &COLD };
    let records = [
        framed(at[0], at[1]),
        framed(at[1], at[2]),
        cold(at[2], at[3]),
        cold(at[3], at[4]),
        Unwind { start: at[4], end: at[5], prolog: 0, codes: &[] },
        Unwind { start: at[6], end: at[7], prolog: 0, codes: &[] },
    ];
    let image = mini_pe(&text, &records, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[2]) && !is_function(&program, at[3]));
    for (parent, fragment) in [(0, 2), (1, 3)] {
        let graph = graph_at(&program, at[parent]);
        let block = graph.block_at(Va(at[fragment])).expect("the fragment is a block of its parent");
        assert_eq!(graph.block(block).end_kind, BlockEnd::NoReturnCall);
    }
    assert_eq!(program.stats().merged_fragments, 2);
    let next = program.function_at(Va(at[4])).expect("the next function stays");
    assert!(program.callers(next).is_empty());
}

#[test]
fn a_fall_in_at_the_depth_the_next_entry_expects_is_cut_only_after_the_seh_marker() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..12).map(|_| a.create_label()).collect();
        // 0, 1, 2 jump to their fragments 3, 5, 7
        for (i, fragment) in [(0, 3), (1, 5), (2, 7)] {
            a.set_label(&mut l[i])?;
            prologue(a)?;
            a.test(ecx, ecx)?;
            a.jne(l[fragment])?;
            epilogue(a)?;
            a.ret()?;
        }
        // 3 runs into 4 right after a call: 4 expects the same frame, nothing is concluded
        a.set_label(&mut l[3])?;
        a.call(l[10])?;
        a.set_label(&mut l[4])?;
        a.xor(eax, eax)?;
        epilogue(a)?;
        a.ret()?;
        // 5 runs into 6 after a call, whose record has a frame register: depth unknown
        a.set_label(&mut l[5])?;
        a.call(l[10])?;
        a.nop()?;
        a.set_label(&mut l[6])?;
        a.xor(eax, eax)?;
        epilogue(a)?;
        a.ret()?;
        // 7 runs into the function 8 right after a call: 8 expects an empty frame
        a.set_label(&mut l[7])?;
        a.call(l[10])?;
        a.set_label(&mut l[8])?;
        a.xor(eax, eax)?;
        a.ret()?;
        a.set_label(&mut l[9])?;
        a.int3()?;
        // 10: may return as far as discovery can tell
        a.set_label(&mut l[10])?;
        a.jmp(qword_ptr(rcx))?;
        a.set_label(&mut l[11])?;
        a.int3()?;
        Ok(l)
    });
    let framed = |start: u64, end: u64| Unwind { start, end, prolog: 5, codes: &PROLOGUE };
    let cold = |start: u64, end: u64| Unwind { start, end, prolog: 0, codes: &COLD };
    let with_fp: [u16; 4] = [code(0, SET_FPREG, 0), COLD[0], COLD[1], COLD[2]];
    let records = [
        framed(at[0], at[1]),
        framed(at[1], at[2]),
        framed(at[2], at[3]),
        cold(at[3], at[4]),
        cold(at[4], at[5]),
        cold(at[5], at[6]),
        Unwind { start: at[6], end: at[7], prolog: 0, codes: &with_fp },
        cold(at[7], at[8]),
        Unwind { start: at[8], end: at[9], prolog: 0, codes: &[] },
        Unwind { start: at[10], end: at[11], prolog: 0, codes: &[] },
    ];
    let image = mini_pe(&text, &records, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    let end_of = |parent: usize, fragment: usize| {
        let graph = graph_at(&program, at[parent]);
        let block = graph.block_at(Va(at[fragment])).expect("the fragment is part of its parent");
        graph.block(block).end_kind
    };
    // 3 and 5 run on into 4 and 6, which nothing else reaches: the calls are taken to return,
    // and 4 and 6 become parts of 0 and 1 as well. 7's call does not return.
    assert_eq!(end_of(0, 3), BlockEnd::Fallthrough);
    assert_eq!(end_of(0, 4), BlockEnd::Return);
    assert_eq!(end_of(1, 5), BlockEnd::Fallthrough);
    assert_eq!(end_of(1, 6), BlockEnd::Return);
    assert_eq!(end_of(2, 7), BlockEnd::NoReturnCall);
    assert!(program.callers(program.function_at(Va(at[8])).unwrap()).is_empty());
}

#[test]
fn the_unwind_record_gives_the_depth_after_a_stack_probe() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..6).map(|_| a.create_label()).collect();
        // 0 and 2: `push rbx; mov eax, 0x2000; call probe; sub rsp, rax` (the probe preserves
        // rax, which discovery does not assume), then a tail call through a pointer
        for i in [0, 2] {
            a.set_label(&mut l[i])?;
            a.push(rbx)?;
            a.mov(eax, 0x2000)?;
            a.call(l[4])?;
            a.sub(rsp, rax)?;
            a.set_label(&mut l[i + 1])?;
            a.mov(rax, qword_ptr(rcx))?;
            a.add(rsp, 0x2000)?;
            a.pop(rbx)?;
            a.jmp(rax)?;
        }
        // 4: the probe
        a.set_label(&mut l[4])?;
        a.ret()?;
        a.set_label(&mut l[5])?;
        a.int3()?;
        Ok(l)
    });
    const ALLOC_LARGE: u16 = 1;
    let prolog = (at[1] - at[0]) as u8;
    // 0's record: rbx pushed, 0x2000 allocated by the end of the prologue; 2's has a frame
    // register, which says nothing about the stack pointer.
    let codes = [code(prolog, ALLOC_LARGE, 0), 0x2000 / 8, code(1, PUSH_NONVOL, RBX)];
    let with_fp = [code(prolog, SET_FPREG, 0), codes[0], codes[1], codes[2]];
    let records = [
        Unwind { start: at[0], end: at[2], prolog, codes: &codes },
        Unwind { start: at[2], end: at[4], prolog, codes: &with_fp },
        Unwind { start: at[4], end: at[5], prolog: 0, codes: &[] },
    ];
    let image = mini_pe(&text, &records, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert_eq!(kinds(&program, at[0]), [BlockEnd::TailCall { target: None }]);
    assert_eq!(kinds(&program, at[2]), [BlockEnd::IndirectJump]);
}
