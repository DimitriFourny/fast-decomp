//! Shapes of MSVC-compiled code (docs/internals/MSVC.md), on hand-assembled PE images.

mod support;

use fd_core::{BlockEnd, Va};
use iced_x86::code_asm::*;
use iced_x86::{IcedError, Register};
use support::{
    PE_TEXT, Unwind, asm_at, check_graphs, ends, graph_at, lea_rip, mini_pe_chained, mini_pe_eh, pe_rdata,
    run,
};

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

/// The code of [`a_two_level_switch_dispatched_from_two_guarded_ways`], with its tables in `.text` right behind it.
fn two_level(tables: Option<(&[u64], &[u8])>) -> (Vec<u8>, Vec<u64>) {
    let base = PE_TEXT - 0x1000;
    asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..11).map(|_| a.create_label()).collect();
        // 0: f(p): c = *p; if (c == 10) { ++p[2]; k = 11 } else if (c + 1 > 6) default; switch
        a.set_label(&mut l[0])?;
        a.mov(edx, dword_ptr(rcx))?;
        a.lea(eax, dword_ptr(rdx + 1))?;
        lea_rip(a, Register::R8, base)?;
        a.cmp(edx, 10)?;
        a.jne(l[1])?;
        a.inc(qword_ptr(rcx + 8))?;
        a.jmp(l[2])?;
        a.set_label(&mut l[1])?;
        a.cmp(eax, 6)?;
        a.ja(l[7])?;
        // 2: the dispatch block, reached from both guarded ways
        a.set_label(&mut l[2])?;
        a.cdqe()?;
        a.movzx(eax, byte_ptr(r8 + rax + 0x7fff_0000))?;
        a.mov(ecx, dword_ptr(r8 + rax * 4 + 0x7fff_0000))?;
        a.add(rcx, r8)?;
        a.jmp(rcx)?;
        // 3..6: cases; 7: default
        for (k, case) in l[3..8].iter_mut().enumerate() {
            a.set_label(case)?;
            a.mov(eax, k as u32)?;
            a.ret()?;
        }
        // 8: the target table, 9: the index table; then a leaf function without a record
        a.set_label(&mut l[8])?;
        match tables {
            Some((targets, index)) => {
                for &t in targets {
                    a.dd(&[(t - base) as u32])?;
                }
                a.db(index)?;
            }
            None => a.db(&[0; 4 * 4 + 12])?,
        }
        a.set_label(&mut l[9])?;
        a.db(&[0xcc; 4])?;
        a.set_label(&mut l[10])?;
        a.mov(eax, 1)?;
        a.ret()?;
        Ok(l)
    })
}

/// MSVC's two-level switch (a byte table of case numbers, then a table of image-relative
/// targets, both in `.text` behind the function) whose dispatch block two guarded ways reach:
/// each way bounds the selector on its own (11 on one, 6 on the other). And the bytes the
/// tables occupy are what the index and the selector read, not one entry per selector value
/// of the second table: the leaf function behind them is found.
#[test]
fn a_two_level_switch_dispatched_from_two_guarded_ways() {
    let (_, at) = two_level(None);
    let index = [0u8, 1, 1, 3, 2, 0, 3, 0, 0, 0, 0, 2];
    let (text, at2) = two_level(Some((&at[3..7], &index)));
    assert_eq!(at, at2);
    // Patch the two displacements now that the tables' addresses are known.
    let base = PE_TEXT - 0x1000;
    let mut text = text;
    let patch = |text: &mut Vec<u8>, from: usize, value: u64| {
        let at = text.windows(4).skip(from).position(|w| w == 0x7fff_0000u32.to_le_bytes()).unwrap() + from;
        text[at..at + 4].copy_from_slice(&((value - base) as u32).to_le_bytes());
        at + 4
    };
    let next = patch(&mut text, 0, at[8] + 16);
    patch(&mut text, next, at[8]);
    let records = [Unwind { start: at[0], end: at[8], prolog: 0, codes: &[] }];
    let image = mini_pe_chained(&text, &records, &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    let targets: Vec<u64> = graph.table_targets(id).iter().map(|t| t.0).collect();
    assert_eq!(targets, index.iter().map(|&i| at[3 + usize::from(i)]).collect::<Vec<_>>());
    assert!(graph.table(id).bound_proven);
    assert!(is_function(&program, at[10]), "the leaf behind the tables: {:?}", program.diagnostics());
}

/// Code outside every `.pdata` range of a PE image is unwound as a leaf (the return address at
/// `[rsp]`), so a function found there by the gap scan is entered at depth 0, and its jump
/// through a method pointer is a tail call (MSVC's vcall thunk `mov rax, [rcx]; jmp [rax+8]`).
/// Without `.pdata` nothing is known about that depth and the jump stays unresolved.
#[test]
fn code_outside_every_unwind_range_is_entered_at_depth_zero() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..2).map(|_| a.create_label()).collect();
        a.set_label(&mut l[0])?;
        a.push(rbx)?;
        a.sub(rsp, 0x20)?;
        a.call(qword_ptr(rcx))?;
        a.add(rsp, 0x20)?;
        a.pop(rbx)?;
        a.ret()?;
        a.int3()?;
        a.int3()?;
        // 1: reached by nothing but the gap scan
        a.set_label(&mut l[1])?;
        a.mov(rax, qword_ptr(rcx))?;
        a.jmp(qword_ptr(rax + 8))?;
        Ok(l)
    });
    let records = [Unwind { start: at[0], end: at[1] - 2, prolog: 5, codes: &PROLOGUE }];
    for (records, tail) in [(&records[..], true), (&[][..], false)] {
        let image = mini_pe_chained(&text, records, &[], at[0]);
        let program = run(&image);
        check_graphs(&image, &program);
        let thunk = ends(&graph_at(&program, at[1]));
        let expected = if tail { BlockEnd::TailCall { target: None } } else { BlockEnd::IndirectJump };
        assert_eq!(thunk, [(at[1], expected)], "with .pdata: {tail}");
    }
}

/// `cmp ecx, 2; ja default; movsxd rax, ecx`: the guard bounds the sign-extended index too, so
/// the table is proven, and a case that MSVC placed in a chained part of the function (an entry
/// of weak evidence, which a table without a proven bound may not lead to) is merged into it.
#[test]
fn a_guard_bounds_the_extended_index_and_a_case_in_a_chained_part_merges() {
    let base = PE_TEXT - 0x1000;
    let build = |table: u64, cases: &[u64]| {
        asm_at(PE_TEXT, |a| -> R {
            let mut l: Vec<CodeLabel> = (0..7).map(|_| a.create_label()).collect();
            a.set_label(&mut l[0])?;
            a.push(rbx)?;
            a.sub(rsp, 0x20)?;
            lea_rip(a, Register::R8, base)?;
            a.dec(ecx)?;
            a.cmp(ecx, 2)?;
            a.ja(l[3])?;
            a.movsxd(rax, ecx)?;
            a.mov(ecx, dword_ptr(r8 + rax * 4 + (table - base) as u32))?;
            a.add(rcx, r8)?;
            a.jmp(rcx)?;
            let exit = l[4];
            for (k, case) in l[1..3].iter_mut().enumerate() {
                a.set_label(case)?;
                a.mov(eax, k as u32 + 1)?;
                a.jmp(exit)?;
            }
            a.set_label(&mut l[3])?;
            a.xor(eax, eax)?;
            a.set_label(&mut l[4])?;
            a.add(rsp, 0x20)?;
            a.pop(rbx)?;
            a.ret()?;
            a.int3()?;
            // 5: the third case, in a part with a chained record; 6: the table
            a.set_label(&mut l[5])?;
            a.mov(eax, 3)?;
            a.jmp(l[4])?;
            a.set_label(&mut l[6])?;
            for &c in cases {
                a.dd(&[(c - base) as u32])?;
            }
            Ok(l)
        })
    };
    let (_, at) = build(PE_TEXT, &[PE_TEXT; 3]);
    let cases = [at[1], at[2], at[5]];
    let (text, at2) = build(at[6], &cases);
    assert_eq!(at, at2);
    let records = [Unwind { start: at[0], end: at[5] - 1, prolog: 5, codes: &PROLOGUE }];
    let image = mini_pe_chained(&text, &records, &[(at[5], at[6], 0)], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[5]));
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), cases);
    assert!(graph.table(id).bound_proven);
}

/// Two chained parts of one function: the default and epilogue part `B`, which the parent and
/// the other part both reach, and a part `A` that only a case of the switch runs into. `B`
/// blocks the switch, the switch hides `A`, and `A` makes `B` look shared: each waits for the
/// other. The chained records name the same parent, so `A`'s references count as the parent's,
/// and everything merges.
#[test]
fn the_chained_parts_of_one_function_refer_to_each_other_on_its_behalf() {
    let base = PE_TEXT - 0x1000;
    let build = |table: u64, cases: &[u64]| {
        asm_at(PE_TEXT, |a| -> R {
            let mut l: Vec<CodeLabel> = (0..5).map(|_| a.create_label()).collect();
            // 0: the parent
            a.set_label(&mut l[0])?;
            a.push(rbx)?;
            a.sub(rsp, 0x20)?;
            a.cmp(ecx, 2)?;
            a.ja(l[3])?;
            lea_rip(a, Register::RDX, base)?;
            a.movsxd(rax, ecx)?;
            a.mov(ecx, dword_ptr(rdx + rax * 4 + (table - base) as u32))?;
            a.add(rcx, rdx)?;
            a.jmp(rcx)?;
            // 1: case 0, which runs into the part A
            a.set_label(&mut l[1])?;
            a.mov(eax, 7)?;
            // 2: A: saves one more register (shrink-wrapping), then joins B
            a.set_label(&mut l[2])?;
            a.mov(qword_ptr(rsp + 0x38), rsi)?;
            a.lea(esi, dword_ptr(rax + 1))?;
            a.mov(eax, esi)?;
            a.mov(rsi, qword_ptr(rsp + 0x38))?;
            // 3: B: the default and the epilogue
            a.set_label(&mut l[3])?;
            a.add(rsp, 0x20)?;
            a.pop(rbx)?;
            a.ret()?;
            a.int3()?;
            // 4: the table: case 0, and cases 1 and 2 go to B
            a.set_label(&mut l[4])?;
            for &c in cases {
                a.dd(&[(c - base) as u32])?;
            }
            Ok(l)
        })
    };
    let (_, at) = build(PE_TEXT, &[PE_TEXT; 3]);
    let cases = [at[1], at[3], at[3]];
    let (text, at2) = build(at[4], &cases);
    assert_eq!(at, at2);
    let records = [Unwind { start: at[0], end: at[2], prolog: 5, codes: &PROLOGUE }];
    let image = mini_pe_chained(&text, &records, &[(at[2], at[3], 0), (at[3], at[4] - 1, 0)], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[2]) && !is_function(&program, at[3]), "{:?}", program.diagnostics());
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), cases);
}

/// `movsxd r10, r8d; cmp r10d, 3; ja default`: the guard compares the low half of the
/// sign-extended index, which is the source itself, so it bounds the index.
#[test]
fn a_guard_on_the_low_half_of_a_sign_extended_index_bounds_it() {
    let base = PE_TEXT - 0x1000;
    let build = |table: u64, cases: &[u64]| {
        asm_at(PE_TEXT, |a| -> R {
            let mut l: Vec<CodeLabel> = (0..7).map(|_| a.create_label()).collect();
            a.set_label(&mut l[0])?;
            a.movsxd(r10, r8d)?;
            a.cmp(r10d, 3)?;
            a.ja(l[5])?;
            lea_rip(a, Register::RDX, base)?;
            a.mov(r9d, dword_ptr(rdx + r10 * 4 + (table - base) as u32))?;
            a.add(r9, rdx)?;
            a.jmp(r9)?;
            for (k, case) in l[1..6].iter_mut().enumerate() {
                a.set_label(case)?;
                a.mov(eax, k as u32)?;
                a.ret()?;
            }
            a.set_label(&mut l[6])?;
            for &c in cases {
                a.dd(&[(c - base) as u32])?;
            }
            Ok(l)
        })
    };
    let (_, at) = build(PE_TEXT, &[PE_TEXT; 4]);
    let (text, at2) = build(at[6], &at[1..5]);
    assert_eq!(at, at2);
    let records = [Unwind { start: at[0], end: at[6], prolog: 0, codes: &[] }];
    let image = mini_pe_chained(&text, &records, &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), &at[1..5]);
    assert!(graph.table(id).bound_proven);
}

/// Builds `head` (which ends with `ja default`, the index in `index`), the image-relative
/// dispatch through a table of four cases behind the function, the cases and the default, in a
/// PE image whose one record covers the function; returns the image and `[f, case0..case3]`.
fn guarded_switch(
    head: impl Fn(&mut CodeAssembler, CodeLabel) -> Result<(), IcedError>,
    index: AsmRegister64,
) -> (fd_image::Image, Vec<u64>) {
    guarded_switch_with(head, index, false)
}

/// [`guarded_switch`]; with `chained_table`, a chained unwind record also starts on the table
/// (returned as the sixth address).
fn guarded_switch_with(
    head: impl Fn(&mut CodeAssembler, CodeLabel) -> Result<(), IcedError>,
    index: AsmRegister64,
    chained_table: bool,
) -> (fd_image::Image, Vec<u64>) {
    let base = PE_TEXT - 0x1000;
    let build = |table: u64, cases: &[u64]| {
        asm_at(PE_TEXT, |a| -> R {
            let mut l: Vec<CodeLabel> = (0..7).map(|_| a.create_label()).collect();
            a.set_label(&mut l[0])?;
            head(a, l[5])?;
            lea_rip(a, Register::RDX, base)?;
            a.mov(ecx, dword_ptr(rdx + index * 4 + (table - base) as u32))?;
            a.add(rcx, rdx)?;
            a.jmp(rcx)?;
            for (k, case) in l[1..6].iter_mut().enumerate() {
                a.set_label(case)?;
                a.mov(eax, k as u32)?;
                a.ret()?;
            }
            a.set_label(&mut l[6])?;
            for &c in cases {
                a.dd(&[(c - base) as u32])?;
            }
            Ok(l)
        })
    };
    let (_, at) = build(PE_TEXT, &[PE_TEXT; 4]);
    let (text, at2) = build(at[6], &at[1..5]);
    assert_eq!(at, at2);
    let records = [Unwind { start: at[0], end: at[6], prolog: 0, codes: &[] }];
    let chained: &[(u64, u64, usize)] = if chained_table { &[(at[6], at[6] + 16, 0)] } else { &[] };
    let mut addresses = at[..5].to_vec();
    addresses.push(at[6]);
    (mini_pe_chained(&text, &records, chained, at[0]), addresses)
}

fn assert_proven_switch(image: &fd_image::Image, at: &[u64]) {
    let program = run(image);
    check_graphs(image, &program);
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), &at[1..5]);
    assert!(graph.table(id).bound_proven, "{:?}", program.diagnostics());
}

/// The guard checks `edi`, the table is indexed by `rdi`: the upper half is zero because every
/// way to the guard comes from `mov edi, ecx`, which the forward analysis of the function says
/// (five ways meet before the guard, too many to prove one by one).
#[test]
fn a_bound_on_the_low_half_holds_where_the_upper_half_is_known_zero() {
    let (image, at) = guarded_switch(
        |a, default| {
            let mut join = a.create_label();
            a.mov(edi, ecx)?;
            for bit in [1, 2, 4, 8] {
                a.test(edx, bit)?;
                a.jne(join)?;
            }
            a.set_label(&mut join)?;
            a.cmp(edi, 3)?;
            a.ja(default)
        },
        rdi,
    );
    assert_proven_switch(&image, &at);
}
/// `movsx r14, byte [rcx]; cmp r14d, 3; ja default`: the low half is at most 3, so it is not
/// negative and the sign-extended register has the same value.
#[test]
fn a_bound_on_the_low_half_of_a_sign_extended_byte_bounds_it() {
    let (image, at) = guarded_switch(
        |a, default| {
            a.movsx(r14, byte_ptr(rcx))?;
            a.cmp(r14d, 3)?;
            a.ja(default)
        },
        r14,
    );
    assert_proven_switch(&image, &at);
}

/// The exception-handling data names the funclets of a function, which discovery marks with
/// their parent (and seeds: an unwind funclet without a record of its own is still entered by
/// the runtime); jump, adjustor and `vcall` thunks are marked with what they forward to.
#[test]
fn funclets_and_thunks_are_marked() {
    let (text, at) = asm_at(PE_TEXT, |a| -> R {
        let mut l: Vec<CodeLabel> = (0..8).map(|_| a.create_label()).collect();
        let pad = |a: &mut CodeAssembler| -> Result<(), IcedError> {
            a.int3()?;
            a.int3()
        };
        // 0: the parent
        a.set_label(&mut l[0])?;
        a.push(rbx)?;
        a.sub(rsp, 0x20)?;
        a.call(qword_ptr(rcx))?;
        a.add(rsp, 0x20)?;
        a.pop(rbx)?;
        a.ret()?;
        pad(a)?;
        // 1: its catch funclet: returns where the parent continues
        a.set_label(&mut l[1])?;
        a.mov(qword_ptr(rsp + 0x10), rdx)?;
        a.push(rbp)?;
        a.sub(rsp, 0x20)?;
        a.mov(rbp, rdx)?;
        a.lea(rax, qword_ptr(rbp + 0x30))?;
        a.add(rsp, 0x20)?;
        a.pop(rbp)?;
        a.ret()?;
        pad(a)?;
        // 2: its unwind funclet: destroys an object of the parent's frame
        a.set_label(&mut l[2])?;
        a.lea(rcx, qword_ptr(rdx + 0x20))?;
        a.jmp(l[3])?;
        pad(a)?;
        // 3: the destructor; 4: the frame handler
        a.set_label(&mut l[3])?;
        a.ret()?;
        pad(a)?;
        a.set_label(&mut l[4])?;
        a.mov(eax, 1)?;
        a.ret()?;
        pad(a)?;
        // 5, 6, 7: a jump thunk, an adjustor thunk, a vcall thunk
        a.set_label(&mut l[5])?;
        a.jmp(l[0])?;
        pad(a)?;
        a.set_label(&mut l[6])?;
        a.sub(rcx, 16)?;
        a.jmp(l[0])?;
        pad(a)?;
        a.set_label(&mut l[7])?;
        a.mov(rax, qword_ptr(rcx))?;
        a.jmp(qword_ptr(rax + 0x18))?;
        Ok(l)
    });
    let base = PE_TEXT - 0x1000;
    let tables = pe_rdata(text.len()) - base;
    let rva = |va: u64| ((va - base) as u32).to_le_bytes();
    let mut t = Vec::new();
    // 0x00: FuncInfo4 of the parent: unwind map at 0x20, try-block map at 0x30, IP map at 0x50.
    t.push(0x18);
    for at in [0x20, 0x30, 0x50] {
        t.extend_from_slice(&((tables + at) as u32).to_le_bytes());
    }
    // 0x10: FuncInfo4 of the catch funclet (isCatch): IP map at 0x50, frame offset 0x20.
    t.resize(0x10, 0);
    t.push(0x01);
    t.extend_from_slice(&((tables + 0x50) as u32).to_le_bytes());
    t.push(0x20 << 1);
    // 0x20: unwind map: one entry of type "RVA": the unwind funclet.
    t.resize(0x20, 0);
    t.extend_from_slice(&[1 << 1, 3 << 1]);
    t.extend_from_slice(&rva(at[2]));
    // 0x30: try-block map: one entry (0, 0, 1) with its handlers at 0x40; one handler.
    t.resize(0x30, 0);
    t.extend_from_slice(&[1 << 1, 0, 0, 1 << 1]);
    t.extend_from_slice(&((tables + 0x40) as u32).to_le_bytes());
    t.resize(0x40, 0);
    t.extend_from_slice(&[1 << 1, 0]);
    t.extend_from_slice(&rva(at[1]));
    // 0x50: an empty IP-to-state map.
    t.resize(0x50, 0);
    t.push(0);
    let records = [
        Unwind { start: at[0], end: at[1] - 4, prolog: 5, codes: &PROLOGUE },
        Unwind { start: at[1], end: at[2] - 4, prolog: 0, codes: &[] },
        Unwind { start: at[4], end: at[5] - 4, prolog: 0, codes: &[] },
    ];
    let handlers = [(0, at[4], tables as u32), (1, at[4], (tables + 0x10) as u32)];
    let image = mini_pe_eh(&text, &records, &[], &t, &handlers, at[0]);
    assert_eq!(image.exception_handlers().len(), 1, "{:?}", image.exception_handlers());
    let program = run(&image);
    check_graphs(&image, &program);
    let function =
        |va: u64| program.function(program.function_at(Va(va)).unwrap_or_else(|| panic!("{va:#x}")));
    let parent = program.function_at(Va(at[0])).unwrap();
    assert_eq!(function(at[1]).funclet(), Some((parent, fd_image::FuncletKind::Catch)));
    assert_eq!(function(at[2]).funclet(), Some((parent, fd_image::FuncletKind::Unwind)));
    assert!(function(at[2]).is_strong(), "seeded from the handler data");
    assert_eq!(function(at[0]).funclet(), None);
    use fd_discover::Thunk;
    assert_eq!(function(at[5]).thunk(), Some(Thunk::Jump { target: Va(at[0]) }));
    assert_eq!(function(at[6]).thunk(), Some(Thunk::ThisAdjust { target: Va(at[0]), delta: -16 }));
    assert_eq!(function(at[7]).thunk(), Some(Thunk::VirtualCall { offset: 0x18 }));
    assert_eq!(function(at[2]).thunk(), None, "rdx is no `this`");
}

/// A chained unwind record that starts on a jump table the parent proves (MSVC places the
/// table right after the code it belongs to) describes no function.
#[test]
fn an_unwind_record_on_a_proven_jump_table_is_no_function() {
    let (image, at) = guarded_switch_with(
        |a, default| {
            a.cmp(ecx, 3)?;
            a.ja(default)?;
            a.mov(eax, ecx)
        },
        rax,
        true,
    );
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[5]), "{:?}", program.diagnostics());
    assert_proven_switch(&image, &at[..5]);
}

/// Assembles `build(a, fill)` at [`PE_TEXT`] twice: first with no fill, to find where the code
/// before label `aligned` ends, then with `fill` the number of `int3` bytes that put that label
/// at the next 16-byte boundary (at least one).
fn asm_with_fill(aligned: usize, build: impl Fn(&mut CodeAssembler, usize) -> R) -> (Vec<u8>, Vec<u64>) {
    let (_, at) = asm_at(PE_TEXT, |a| build(a, 0));
    let fill = 16 - (at[aligned] % 16) as usize;
    let (text, at) = asm_at(PE_TEXT, |a| build(a, fill));
    assert_eq!(at[aligned] % 16, 0);
    (text, at)
}

/// The parent of the tail-jump tests: `push rbx; sub rsp, 0x20; call [rcx]; add rsp, 0x20; pop rbx`
/// and then `jmp` (at depth 0) or `jne` (before the epilogue, on the frame) to label 1, behind
/// `fill` bytes of `int3` (or `nop` with `nops`); label 1 is a leaf without an unwind record.
fn tail_jump(a: &mut CodeAssembler, fill: usize, on_frame: bool, nops: bool) -> R {
    let mut l: Vec<CodeLabel> = (0..2).map(|_| a.create_label()).collect();
    a.set_label(&mut l[0])?;
    a.push(rbx)?;
    a.sub(rsp, 0x20)?;
    a.call(qword_ptr(rcx))?;
    if on_frame {
        a.test(eax, eax)?;
        a.jne(l[1])?;
    }
    a.add(rsp, 0x20)?;
    a.pop(rbx)?;
    if on_frame {
        a.ret()?;
    } else {
        a.jmp(l[1])?;
    }
    for _ in 0..fill {
        if nops { a.nop()? } else { a.int3()? }
    }
    a.set_label(&mut l[1])?;
    a.mov(eax, dword_ptr(rcx))?;
    a.ret()?;
    Ok(l)
}

/// A leaf that only a tail jump reaches, at an aligned address behind the `int3` fill between
/// functions, is a function (MSVC: `GroundVehicle::DoUpdateSpeed`, jumped to by
/// `RoadVehicle::UpdateSpeed` only, was blocks of it; the destructors that unwind funclets jump
/// to). Behind `nop` padding, or reached with the jumper's frame on the stack, it stays a part
/// of the jumper.
#[test]
fn a_leaf_only_tail_jumped_to_behind_function_fill_is_a_function() {
    for (on_frame, nops, function) in [(false, false, true), (false, true, false), (true, false, false)] {
        let (text, at) = asm_with_fill(1, |a, fill| tail_jump(a, fill, on_frame, nops));
        let records = [Unwind { start: at[0], end: at[1], prolog: 5, codes: &PROLOGUE }];
        let image = mini_pe_chained(&text, &records, &[], at[0]);
        let program = run(&image);
        check_graphs(&image, &program);
        assert_eq!(is_function(&program, at[1]), function, "on frame {on_frame}, nops {nops}");
        if function {
            let leaf = program.function(program.function_at(Va(at[1])).expect("the leaf"));
            assert_eq!(leaf.source(), fd_discover::Source::TailTarget);
            let parent = ends(&graph_at(&program, at[0]));
            assert_eq!(parent.last().map(|e| e.1), Some(BlockEnd::TailCall { target: Some(Va(at[1])) }));
        }
    }
}

/// A function MSVC compiled for hot patching starts with the two-byte `66 90`; behind function
/// fill at an aligned address that is its first instruction, not padding: the gap scan starts
/// it there (it started two bytes late: OpenTTD's `Train::GetNextUnit`).
#[test]
fn a_hot_patch_nop_behind_function_fill_starts_the_function() {
    let (text, at) = asm_with_fill(1, |a, fill| -> R {
        let mut l: Vec<CodeLabel> = (0..2).map(|_| a.create_label()).collect();
        a.set_label(&mut l[0])?;
        a.xor(eax, eax)?;
        a.ret()?;
        for _ in 0..fill {
            a.int3()?;
        }
        a.set_label(&mut l[1])?;
        a.db(&[0x66, 0x90])?;
        a.mov(eax, dword_ptr(rcx + 8))?;
        a.ret()?;
        Ok(l)
    });
    let image = mini_pe_chained(&text, &[], &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(is_function(&program, at[1]));
    assert!(!is_function(&program, at[1] + 2));
}

/// The functions of a matching PDB are seeds as strong as symbols: a leaf reached only by a
/// tail jump behind `nop` padding (which the code alone leaves a part of its jumper) is a
/// function with them.
#[test]
fn debug_information_functions_are_seeds() {
    let (text, at) = asm_with_fill(1, |a, fill| tail_jump(a, fill, false, true));
    let records = [Unwind { start: at[0], end: at[1], prolog: 5, codes: &PROLOGUE }];
    let image = mini_pe_chained(&text, &records, &[], at[0]);
    assert!(!is_function(&run(&image), at[1]));
    let program = support::run_setup(&image, support::Setup { debug: &[at[1]], ..Default::default() });
    let leaf = program.function(program.function_at(Va(at[1])).expect("the leaf"));
    assert_eq!(leaf.source(), fd_discover::Source::Debug);
}

/// `int3` that the function itself executes is no function fill: V8's `cmp; jb ok; int3; int3;
/// ok:` (node) leaves `ok`, aligned behind the traps, a block of the function.
#[test]
fn a_trap_the_function_decodes_is_no_function_fill() {
    let (text, at) = asm_with_fill(1, |a, fill| -> R {
        let mut l: Vec<CodeLabel> = (0..2).map(|_| a.create_label()).collect();
        a.set_label(&mut l[0])?;
        a.cmp(rcx, 5)?;
        a.jb(l[1])?;
        for _ in 0..fill {
            a.int3()?;
        }
        a.set_label(&mut l[1])?;
        a.mov(eax, 1)?;
        a.ret()?;
        Ok(l)
    });
    let image = mini_pe_chained(&text, &[], &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(!is_function(&program, at[1]));
}

/// MSVC's image-relative switch whose image base register the forward analysis loses (obs64:
/// `lea r9, [__ImageBase]` before a loop whose cases reach the dispatch again; here a spill and
/// a reload on one of the two ways in): with the register taken to hold the image base, every
/// entry is a case of the function, so the table is accepted, marked as a heuristic (no proven
/// bound).
#[test]
fn an_image_relative_switch_whose_base_register_is_unknown_is_a_heuristic_table() {
    let base = PE_TEXT - 0x1000;
    let build = |table: u64, cases: &[u64]| {
        asm_at(PE_TEXT, |a| -> R {
            let mut l: Vec<CodeLabel> = (0..8).map(|_| a.create_label()).collect();
            a.set_label(&mut l[0])?;
            a.sub(rsp, 0x28)?;
            lea_rip(a, Register::R9, base)?;
            a.mov(qword_ptr(rsp + 0x20), r9)?;
            a.test(edx, edx)?;
            a.je(l[7])?;
            a.call(qword_ptr(rcx))?;
            a.mov(r9, qword_ptr(rsp + 0x20))?;
            a.set_label(&mut l[7])?;
            a.mov(eax, r8d)?;
            a.cmp(eax, 3)?;
            a.ja(l[5])?;
            a.mov(ecx, dword_ptr(r9 + rax * 4 + (table - base) as u32))?;
            a.add(rcx, r9)?;
            a.jmp(rcx)?;
            for (k, case) in l[1..6].iter_mut().enumerate() {
                a.set_label(case)?;
                a.mov(eax, k as u32)?;
                a.add(rsp, 0x28)?;
                a.ret()?;
            }
            a.set_label(&mut l[6])?;
            for &c in cases {
                a.dd(&[(c - base) as u32])?;
            }
            Ok(l)
        })
    };
    let (_, at) = build(PE_TEXT, &[PE_TEXT; 4]);
    let (text, at2) = build(at[6], &at[1..5]);
    assert_eq!(at, at2);
    let records = [Unwind { start: at[0], end: at[6], prolog: 0, codes: &[] }];
    let image = mini_pe_chained(&text, &records, &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    let graph = graph_at(&program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), &at[1..5]);
    assert!(!graph.table(id).bound_proven);
}

/// A leaf that only the gap scan finds and whose loop has `add [rdx], al` (`00 02`, what small
/// data decodes to too): behind function fill at an aligned address it is accepted, so its
/// first part is printed (libpng's `png_do_read_intrapixel` in OpenTTD was rejected, and only
/// its `ret` and its second part became functions).
#[test]
fn a_byte_add_behind_function_fill_does_not_reject_the_candidate() {
    let (text, at) = asm_with_fill(1, |a, fill| -> R {
        let mut l: Vec<CodeLabel> = (0..2).map(|_| a.create_label()).collect();
        a.set_label(&mut l[0])?;
        a.xor(eax, eax)?;
        a.ret()?;
        for _ in 0..fill {
            a.int3()?;
        }
        a.set_label(&mut l[1])?;
        a.movzx(eax, byte_ptr(rdx + 1))?;
        a.db(&[0x00, 0x02])?; // add [rdx], al
        a.add(rdx, 3)?;
        a.sub(rcx, 1)?;
        a.jne(l[1])?;
        a.ret()?;
        Ok(l)
    });
    let image = mini_pe_chained(&text, &[], &[], at[0]);
    let program = run(&image);
    check_graphs(&image, &program);
    assert!(is_function(&program, at[1]));
}
