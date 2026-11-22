//! Shapes of MSVC-compiled code (docs/MSVC.md), on hand-assembled PE images.

mod support;

use fd_core::{BlockEnd, Va};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use support::{PE_TEXT, Unwind, asm_at, check_graphs, ends, graph_at, mini_pe_chained, run};

type R = Result<Vec<CodeLabel>, IcedError>;

fn is_function(program: &fd_discover::Program, va: u64) -> bool {
    program.function_at(Va(va)).is_some()
}

/// `UNWIND_INFO` code slots: `offset | op << 8 | info << 12`.
const fn code(offset: u8, op: u16, info: u16) -> u16 {
    offset as u16 | op << 8 | info << 12
}
/// The prologue `push rbx; sub rsp, 0x20` (5 bytes).
const PROLOGUE: [u16; 2] = [code(5, 2, 3), code(1, 0, 3)];

/// MSVC splits a function into parts with chained unwind records (shrink-wrapped saves, cold
/// blocks). A conditional jump into one part whose other way runs into another part leaves the
/// function both ways; both parts are reached from the parent alone, so both are merged into it.
#[test]
fn a_conditional_jump_between_two_chained_parts_merges_both() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..4).map(|_| a.create_label()).collect();
        // 0: the parent; its last instruction is `ja` into part 2, and it runs into part 1
        a.set_label(&mut l[0])?;
        a.push(rbx)?;
        a.sub(rsp, 0x20)?;
        a.mov(rbx, rcx)?;
        a.cmp(rbx, 7)?;
        a.ja(l[2])?;
        // 1: shrink-wrapped part: saves one more register where the parent's frame exists
        a.set_label(&mut l[1])?;
        a.mov(qword_ptr(rsp + 0x30), rdi)?;
        a.lea(rdi, qword_ptr(rbx + 1))?;
        a.mov(rax, rdi)?;
        a.mov(rdi, qword_ptr(rsp + 0x30))?;
        a.add(rsp, 0x20)?;
        a.pop(rbx)?;
        a.ret()?;
        a.int3()?;
        // 2: cold part: a call that does not return
        a.set_label(&mut l[2])?;
        a.call(l[3])?;
        a.int3()?;
        // 3: a function that never returns
        a.set_label(&mut l[3])?;
        a.ud2()?;
        Ok(l)
    });
    let records = [Unwind { start: at[0], end: at[1], prolog: 5, codes: &PROLOGUE }];
    let chained = [(at[1], at[2], 0), (at[2], at[3], 0)];
    let image = mini_pe_chained(&text, &records, &chained, at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[1]) && !is_function(&program, at[2]));
    let parent = graph_at(&program, at[0]);
    assert!(parent.block_at(Va(at[1])).is_some() && parent.block_at(Va(at[2])).is_some());
    assert!(!ends(&parent).iter().any(|e| e.1 == BlockEnd::Unknown));
    assert_eq!(program.stats().unknown_blocks, 0);
}
