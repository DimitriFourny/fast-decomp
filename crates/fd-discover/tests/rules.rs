//! The rules of discovery on hand-assembled code: every block end, the function-boundary
//! rules, every jump-table shape and the noreturn situations. Each test builds a tiny static ELF
//! (code, read-only data, writable data) and checks the graphs against what the code does.

mod support;

use fd_core::{BlockEnd, DiagCode, EdgeKind, EntryEncoding, Va};
use fd_discover::{Confidence, Source};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use support::{
    DATA, RODATA, TEXT, asm, check_graphs, ends, graph_at, lea_rip, mini_elf, run_entries, run_setup,
};

type R = Result<Vec<CodeLabel>, IcedError>;

fn le32(values: &[u64], base: u64) -> Vec<u8> {
    values.iter().flat_map(|v| (v.wrapping_sub(base) as u32).to_le_bytes()).collect()
}

fn le64(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

// ---- block ends ----------------------------------------------------------------------------

#[test]
fn every_block_end_kind() {
    let (text, at) = asm(|a| -> R {
        let mut labels: Vec<CodeLabel> = (0..14).map(|_| a.create_label()).collect();
        // 0: return
        a.set_label(&mut labels[0])?;
        a.ret()?;
        // 1: jump inside the function, to a block of its own
        a.set_label(&mut labels[1])?;
        let mut over = a.create_label();
        a.jmp(over)?;
        a.int3()?;
        a.set_label(&mut over)?;
        a.ret()?;
        // 2: conditional jump; the skipped instruction falls through into the target block
        a.set_label(&mut labels[2])?;
        let mut join = a.create_label();
        a.test(edi, edi)?;
        a.je(join)?;
        a.inc(eax)?;
        a.set_label(&mut join)?;
        a.ret()?;
        // 3: tail call; 4: conditional tail call
        a.set_label(&mut labels[3])?;
        a.jmp(labels[0])?;
        a.set_label(&mut labels[4])?;
        a.test(edi, edi)?;
        a.je(labels[0])?;
        a.ret()?;
        // 5: unresolved indirect jump (with a register pushed: no tail call)
        a.set_label(&mut labels[5])?;
        a.push(rbx)?;
        a.jmp(rax)?;
        // 6: ud2; 7: int3
        a.set_label(&mut labels[6])?;
        a.ud2()?;
        a.set_label(&mut labels[7])?;
        a.int3()?;
        // 8: bytes that do not decode after one instruction
        a.set_label(&mut labels[8])?;
        a.nop()?;
        a.db(&[0x06])?;
        // 9: jump out of executable memory
        a.set_label(&mut labels[9])?;
        a.jmp(DATA)?;
        // 10: call of a function that never returns (6 is `ud2`); what follows is not code
        a.set_label(&mut labels[10])?;
        a.call(labels[6])?;
        a.db(&[0x06, 0x06])?;
        // 11: runs into the next function
        a.set_label(&mut labels[11])?;
        a.inc(eax)?;
        // 12: two returning calls do not end a block
        a.set_label(&mut labels[12])?;
        a.call(labels[0])?;
        a.call(rax)?;
        a.ret()?;
        // 13: far return
        a.set_label(&mut labels[13])?;
        a.retf()?;
        Ok(labels)
    });
    let image = mini_elf(&text, &[], &[0; 16], at[0]);
    let program = run_entries(&image, &at);
    check_graphs(&image, &program);
    let kinds = |i: usize| ends(&graph_at(&program, at[i])).into_iter().map(|e| e.1).collect::<Vec<_>>();
    assert_eq!(kinds(0), [BlockEnd::Return]);
    assert_eq!(kinds(1), [BlockEnd::Jump, BlockEnd::Return]);
    assert_eq!(kinds(2), [BlockEnd::CondJump, BlockEnd::Fallthrough, BlockEnd::Return]);
    assert_eq!(kinds(3), [BlockEnd::TailCall { target: Some(Va(at[0])) }]);
    assert_eq!(kinds(4), [BlockEnd::CondTailCall { target: Va(at[0]) }, BlockEnd::Return]);
    assert_eq!(kinds(5), [BlockEnd::IndirectJump]);
    assert_eq!(kinds(6), [BlockEnd::Trap]);
    assert_eq!(kinds(7), [BlockEnd::Trap]);
    assert_eq!(kinds(8), [BlockEnd::Invalid]);
    assert_eq!(kinds(9), [BlockEnd::Unknown]);
    assert_eq!(kinds(10), [BlockEnd::NoReturnCall]);
    assert_eq!(kinds(11), [BlockEnd::FallOut { target: Va(at[12]) }]);
    assert_eq!(kinds(12), [BlockEnd::Return]);
    assert_eq!(kinds(13), [BlockEnd::Unknown]);

    // Edges of the conditional function: taken, not taken, fallthrough.
    let cond = graph_at(&program, at[2]);
    let head = cond.entry_block().unwrap();
    let edge_kinds: Vec<_> = cond.succs(head).iter().map(|e| e.kind).collect();
    assert_eq!(edge_kinds, [EdgeKind::CondTaken, EdgeKind::CondNotTaken]);
    assert_eq!(cond.succs(head)[0].target.index(), 2);
    assert_eq!(cond.succs(head)[1].target.index(), 1);

    // The `Invalid` block ends where the undecodable byte is.
    let invalid = graph_at(&program, at[8]);
    assert_eq!(invalid.blocks().as_slice()[0].end.0, at[8] + 1);

    // Call sites: the noreturn one is flagged, direct targets are recorded.
    let caller = graph_at(&program, at[10]);
    let site = caller.all_calls()[0];
    assert!(site.noreturn && site.target == Some(Va(at[6])) && site.va.0 == at[10]);
    let two = graph_at(&program, at[12]);
    let targets: Vec<_> = two.all_calls().iter().map(|c| (c.target, c.noreturn)).collect();
    assert_eq!(targets, [(Some(Va(at[0])), false), (None, false)]);

    // noreturn: `ud2` and its caller; not `int3`, not the others.
    let noreturn = |i: usize| program.function(program.function_at(Va(at[i])).unwrap()).is_noreturn();
    assert!(noreturn(6) && noreturn(10));
    assert!(!noreturn(7) && !noreturn(0) && !noreturn(5) && !noreturn(8) && !noreturn(9));

    let codes: Vec<_> = program.diagnostics().iter().map(|d| (d.va.unwrap().0, d.code)).collect();
    assert!(codes.contains(&(at[8] + 1, DiagCode::InvalidInstruction)));
    assert!(codes.contains(&(at[9], DiagCode::FunctionBoundary)));
    let stats = program.stats();
    assert_eq!((stats.invalid_blocks, stats.unknown_blocks, stats.unresolved_other), (1, 2, 1));
}

// ---- function boundaries --------------------------------------------------------------------

#[test]
fn code_jumped_to_from_one_function_belongs_to_it() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut tail) = (a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.inc(eax)?;
        a.jmp(tail)?;
        a.int3()?;
        a.int3()?;
        a.set_label(&mut tail)?;
        a.add(eax, 5)?;
        a.ret()?;
        Ok(vec![f, tail])
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = run_entries(&image, &at[..1]);
    assert_eq!(program.num_functions(), 1);
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::Jump), (at[1], BlockEnd::Return)]);
}

#[test]
fn code_jumped_to_from_two_functions_is_a_function() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut g, mut tail, mut inner) =
            (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.inc(eax)?;
        a.jmp(tail)?;
        a.set_label(&mut g)?;
        a.dec(eax)?;
        a.test(eax, eax)?;
        a.je(inner)?;
        a.jmp(tail)?;
        a.set_label(&mut tail)?;
        a.add(eax, 5)?;
        a.set_label(&mut inner)?;
        a.add(eax, 7)?;
        a.ret()?;
        Ok(vec![f, g, tail, inner])
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = run_entries(&image, &at[..2]);
    check_graphs(&image, &program);
    // `tail` is entered from f and g; `inner` from g and by running on from `tail`.
    let entries: Vec<u64> = program.functions().map(|f| f.entry().0).collect();
    assert_eq!(entries, at);
    let tail = program.function(program.function_at(Va(at[2])).unwrap());
    assert_eq!((tail.source(), tail.confidence()), (Source::SharedTail, Confidence::Medium));
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::TailCall { target: Some(Va(at[2])) })]);
    assert_eq!(
        ends(&graph_at(&program, at[1])).iter().map(|e| e.1).collect::<Vec<_>>(),
        [BlockEnd::CondTailCall { target: Va(at[3]) }, BlockEnd::TailCall { target: Some(Va(at[2])) }]
    );
    // `tail` runs into `inner`, which is another function: an exit, not a fallthrough.
    assert_eq!(ends(&graph_at(&program, at[2])), [(at[2], BlockEnd::FallOut { target: Va(at[3]) })]);
    // The call graph has the tail transfers.
    let callers: Vec<_> = program
        .callers(tail.id())
        .iter()
        .map(|e| (program.function(e.function()).entry().0, e.is_tail()))
        .collect();
    assert_eq!(callers, [(at[0], true), (at[1], true)]);
    let f = program.function_at(Va(at[0])).unwrap();
    assert_eq!(program.callees(f).len(), 1);
    assert!(program.callees(f)[0].is_tail() && program.callees(f)[0].function() == tail.id());
}

#[test]
fn a_call_target_inside_a_function_splits_it() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut middle, mut g) = (a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.inc(eax)?;
        a.set_label(&mut middle)?;
        a.add(eax, 2)?;
        a.ret()?;
        a.set_label(&mut g)?;
        a.call(middle)?;
        a.ret()?;
        Ok(vec![f, middle, g])
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    // f is explored first and runs through `middle`; the call from g then makes it a function.
    let program = run_entries(&image, &[at[0], at[2]]);
    check_graphs(&image, &program);
    assert_eq!(program.num_functions(), 3);
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::FallOut { target: Va(at[1]) })]);
    let middle = program.function(program.function_at(Va(at[1])).unwrap());
    assert_eq!(middle.source(), Source::CallTarget);
    assert!(middle.is_strong());
    let callers: Vec<_> = program.callers(middle.id()).iter().map(|e| e.is_tail()).collect();
    assert_eq!(callers, [true, false]);
}

#[test]
fn a_conditional_jump_before_another_function() {
    // A checking entry in front of the real one, as hand-written library code has them:
    // `chk` either jumps to its failure path or runs on into `body`.
    let (text, at) = asm(|a| -> R {
        let (mut chk, mut body, mut fail, mut both) =
            (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut fail)?;
        a.ud2()?;
        a.set_label(&mut chk)?;
        let mut bad = a.create_label();
        a.cmp(rdx, rcx)?;
        a.jb(bad)?;
        a.set_label(&mut body)?;
        a.mov(rax, rdi)?;
        a.ret()?;
        a.set_label(&mut bad)?;
        a.jmp(fail)?;
        // Both ways of the conditional jump leave the function: that has no block end.
        a.set_label(&mut both)?;
        a.test(edi, edi)?;
        a.je(body)?;
        Ok(vec![fail, chk, body, bad, both])
    });
    // `bad` is reached from `chk` only; it gets its own entry here to stand right after `both`.
    let image = mini_elf(&text, &[], &[], at[1]);
    let program = run_entries(&image, &[at[0], at[1], at[2], at[4]]);
    check_graphs(&image, &program);
    let chk = graph_at(&program, at[1]);
    assert_eq!(
        ends(&chk),
        [
            (at[1], BlockEnd::CondFallOut { target: Va(at[2]) }),
            (at[3], BlockEnd::TailCall { target: Some(Va(at[0])) })
        ]
    );
    let head = chk.entry_block().unwrap();
    assert_eq!(chk.succs(head).iter().map(|e| e.kind).collect::<Vec<_>>(), [EdgeKind::CondTaken]);
    // The call graph has both exits as tail transfers.
    let id = program.function_at(Va(at[1])).unwrap();
    let callees: Vec<_> =
        program.callees(id).iter().map(|e| (program.function(e.function()).entry().0, e.is_tail())).collect();
    assert_eq!(callees, [(at[0], true), (at[2], true)]);
    assert!(!program.function(id).is_noreturn());
    // `both`: nothing can represent it; the block is `Unknown` and says so.
    assert_eq!(ends(&graph_at(&program, at[4])), [(at[4], BlockEnd::Unknown)]);
}

#[test]
fn a_jump_into_an_instruction_is_an_exit_with_a_diagnostic() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut wide) = (a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.test(edi, edi)?;
        a.je(wide)?; // patched below to land one byte inside the next instruction
        a.set_label(&mut wide)?;
        a.mov(eax, 0x1234_5678)?;
        a.ret()?;
        Ok(vec![f, wide])
    });
    let mut text = text;
    let je = (at[1] - TEXT) as usize - 1; // the rel8 of the `je`
    text[je] = 1;
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = run_entries(&image, &at[..1]);
    check_graphs(&image, &program);
    let f = program.function(program.function_at(Va(at[0])).unwrap());
    assert!(f.has_dangling_exit());
    assert_eq!(
        ends(&graph_at(&program, at[0])),
        [(at[0], BlockEnd::CondTailCall { target: Va(at[1] + 1) }), (at[1], BlockEnd::Return)]
    );
    assert!(program.diagnostics().iter().any(|d| d.code == DiagCode::FunctionBoundary));
}

// ---- jump tables -----------------------------------------------------------------------------

/// A switch with four cases and a default behind `dispatch`, which emits the guard and the
/// indirect jump. Returns `[function, case0..case3, default, jump instruction]`.
fn switch(
    dispatch: impl FnOnce(&mut CodeAssembler, CodeLabel, &mut CodeLabel) -> Result<(), IcedError>,
) -> (Vec<u8>, Vec<u64>) {
    asm(|a| -> R {
        let mut f = a.create_label();
        let mut cases: Vec<CodeLabel> = (0..4).map(|_| a.create_label()).collect();
        let (mut default, mut jump) = (a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        dispatch(a, default, &mut jump)?;
        for (value, case) in cases.iter_mut().enumerate() {
            a.set_label(case)?;
            a.mov(eax, value as u32 + 10)?;
            a.ret()?;
        }
        a.set_label(&mut default)?;
        a.xor(eax, eax)?;
        a.ret()?;
        let mut labels = vec![f];
        labels.extend(cases);
        labels.extend([default, jump]);
        Ok(labels)
    })
}

/// Asserts that the function at `at[0]` ends its dispatch block in a switch over `targets`.
fn assert_switch(image: &fd_image::Image, at: &[u64], targets: &[u64], table_va: u64, entry: EntryEncoding) {
    let program = run_entries(image, &at[..1]);
    check_graphs(image, &program);
    let graph = graph_at(&program, at[0]);
    assert_eq!(graph.tables().len(), 1, "one table: {:?}", program.diagnostics());
    let id = graph.tables().ids().next().unwrap();
    let found: Vec<u64> = graph.table_targets(id).iter().map(|t| t.0).collect();
    assert_eq!(found, targets);
    let table = graph.table(id);
    assert_eq!((table.table_va, table.entry), (Va(table_va), entry));
    let block = graph.block_containing(Va(at[6])).expect("the jump is in a block");
    assert_eq!(graph.block(block).end_kind, BlockEnd::Switch { table: id });
    let edges: Vec<_> = graph.succs(block).iter().map(|e| e.kind).collect();
    assert_eq!(edges, (0..targets.len() as u32).map(EdgeKind::SwitchCase).collect::<Vec<_>>());
    assert!(table.load_va.0 >= at[0] && table.load_va.0 <= at[6]);
    let stats = program.stats();
    assert_eq!((stats.jump_tables, stats.unresolved_table_like, stats.unresolved_other), (1, 0, 0));
    assert!(!program.function(program.function_at(Va(at[0])).unwrap()).has_unresolved_jump());
}

/// Asserts that the dispatch of the function at `at[0]` stays an unresolved indirect jump when
/// only proven tables are wanted. Returns the result with the heuristic for unproven tables on.
fn assert_unresolved(image: &fd_image::Image, at: &[u64]) -> fd_discover::Program {
    let proven_only = support::Setup {
        entries: &at[..1],
        pointers: false,
        gaps: false,
        unproven_tables: false,
        ..Default::default()
    };
    let program = run_setup(image, proven_only);
    check_graphs(image, &program);
    let graph = graph_at(&program, at[0]);
    assert!(graph.tables().is_empty());
    let block = graph.block_containing(Va(at[6])).expect("the jump is in a block");
    assert_eq!(graph.block(block).end_kind, BlockEnd::IndirectJump);
    assert_eq!(program.stats().unresolved_table_like, 1);
    assert!(program.diagnostics().iter().any(|d| d.code == DiagCode::UnresolvedIndirectJump));
    let program = run_entries(image, &at[..1]);
    check_graphs(image, &program);
    program
}

/// Asserts that `program` recovered the table of the function at `at[0]` with these targets,
/// marked as having no proven bound.
fn assert_unproven(program: &fd_discover::Program, at: &[u64], targets: &[u64]) {
    let graph = graph_at(program, at[0]);
    let id = graph.tables().ids().next().unwrap_or_else(|| panic!("no table: {:?}", program.diagnostics()));
    assert_eq!(graph.table_targets(id).iter().map(|t| t.0).collect::<Vec<_>>(), targets);
    assert!(!graph.table(id).bound_proven);
    let f = program.function(program.function_at(Va(at[0])).unwrap());
    assert!(f.has_unproven_table() && !f.has_unresolved_jump());
    assert_eq!(program.stats().jump_tables_unproven, 1);
    assert!(program.diagnostics().iter().any(|d| d.code == DiagCode::Heuristic && d.va == Some(Va(at[6]))));
}

/// gcc / clang position-independent code: 4-byte offsets from the table.
fn pic_dispatch(a: &mut CodeAssembler, default: CodeLabel, jump: &mut CodeLabel) -> Result<(), IcedError> {
    a.cmp(edi, 3)?;
    a.ja(default)?;
    a.mov(eax, edi)?;
    lea_rip(a, iced_x86::Register::RDX, RODATA)?;
    a.movsxd(rax, dword_ptr(rdx + rax * 4))?;
    a.add(rax, rdx)?;
    a.set_label(jump)?;
    a.jmp(rax)
}

#[test]
fn table_of_offsets_from_the_table() {
    let (text, at) = switch(pic_dispatch);
    let image = mini_elf(&text, &le32(&at[1..5], RODATA), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::relative(4, Va(RODATA)));
}

#[test]
fn table_of_absolute_pointers() {
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 3)?;
        a.ja(default)?;
        a.mov(eax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let image = mini_elf(&text, &le64(&at[1..5]), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::absolute(8));
}

#[test]
fn table_relative_to_the_image_base_in_a_register() {
    // MSVC: the image base in a register, 32-bit offsets from it, zero-extended.
    let base = TEXT - 0x1000;
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 3)?;
        a.ja(default)?;
        a.mov(eax, edi)?;
        lea_rip(a, iced_x86::Register::R8, base)?;
        a.mov(ecx, dword_ptr(r8 + rax * 4 + (RODATA - base) as u32))?;
        a.add(rcx, r8)?;
        a.set_label(jump)?;
        a.jmp(rcx)
    });
    let image = mini_elf(&text, &le32(&at[1..5], base), &[], at[0]);
    let encoding = EntryEncoding { size: 4, signed: false, shift: 0, base: Va(base) };
    assert_switch(&image, &at, &at[1..5], RODATA, encoding);
}

#[test]
fn two_level_table() {
    // A byte table maps seven selector values to four targets.
    let base = TEXT - 0x1000;
    let index = [0u8, 1, 1, 3, 2, 0, 3];
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 6)?;
        a.ja(default)?;
        a.mov(eax, edi)?;
        lea_rip(a, iced_x86::Register::R8, base)?;
        a.movzx(eax, byte_ptr(r8 + rax + (RODATA + 0x40 - base) as u32))?;
        a.mov(ecx, dword_ptr(r8 + rax * 4 + (RODATA - base) as u32))?;
        a.add(rcx, r8)?;
        a.set_label(jump)?;
        a.jmp(rcx)
    });
    let mut rodata = le32(&at[1..5], base);
    rodata.resize(0x40, 0);
    rodata.extend_from_slice(&index);
    let image = mini_elf(&text, &rodata, &[], at[0]);
    let targets: Vec<u64> = index.iter().map(|&i| at[1 + i as usize]).collect();
    let encoding = EntryEncoding { size: 4, signed: false, shift: 0, base: Va(base) };
    assert_switch(&image, &at, &targets, RODATA, encoding);
    // The selector is the index operand of the instruction that reads the byte table.
    let graph = graph_at(&run_entries(&image, &at[..1]), at[0]);
    let table = graph.table(graph.tables().ids().next().unwrap());
    let bytes = image.bytes_at(table.load_va.0, 2);
    assert!(matches!(bytes, fd_image::Bytes::Mapped([0x41, 0x0F])), "movzx with a REX.B prefix: {bytes:?}");
}

#[test]
fn a_guarded_index_read_from_a_byte_array_is_one_level() {
    // `switch (class_of[c])`: the class is read from a byte array and checked; values above
    // the guard exist in the array and go to the default.
    let (text, at) = switch(|a, default, jump| {
        a.movzx(eax, dil)?;
        lea_rip(a, iced_x86::Register::RCX, RODATA + 0x100)?;
        a.cmp(byte_ptr(rcx + rax), 3)?;
        a.ja(default)?;
        a.movzx(eax, byte_ptr(rcx + rax))?;
        lea_rip(a, iced_x86::Register::R8, RODATA)?;
        a.movsxd(rax, dword_ptr(r8 + rax * 4))?;
        a.add(rax, r8)?;
        a.set_label(jump)?;
        a.jmp(rax)
    });
    let mut rodata = le32(&at[1..5], RODATA);
    rodata.resize(0x100, 0);
    rodata.extend((0..=255u8).map(|c| c % 7));
    let image = mini_elf(&text, &rodata, &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::relative(4, Va(RODATA)));
}

#[test]
fn bounds_from_a_mask_and_from_other_guards() {
    // `and` with a low mask: no compare at all.
    let (text, at) = switch(|a, _default, jump| {
        a.and(edi, 3)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rdi * 8 + RODATA))
    });
    let image = mini_elf(&text, &le64(&at[1..5]), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::absolute(8));

    // `cmp; jae default`: the bound is exclusive.
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 3)?;
        a.jae(default)?;
        a.mov(eax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let image = mini_elf(&text, &le64(&at[1..5]), &[], at[0]);
    assert_switch(&image, &at, &at[1..4], RODATA, EntryEncoding::absolute(8));

    // `cmp; jbe dispatch`: the taken edge carries the bound; flags survive a `mov`.
    let (text, at) = switch(|a, default, jump| {
        let mut dispatch = a.create_label();
        a.cmp(edi, 2)?;
        a.mov(esi, 1)?;
        a.jbe(dispatch)?;
        a.jmp(default)?;
        a.set_label(&mut dispatch)?;
        a.mov(eax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let image = mini_elf(&text, &le64(&at[1..5]), &[], at[0]);
    assert_switch(&image, &at, &at[1..4], RODATA, EntryEncoding::absolute(8));

    // A rebased selector compared as a byte and used after zero extension.
    let (text, at) = switch(|a, default, jump| {
        a.lea(edx, dword_ptr(rdi - 8))?;
        a.cmp(dl, 3)?;
        a.ja(default)?;
        a.movzx(edx, dl)?;
        lea_rip(a, iced_x86::Register::RSI, RODATA)?;
        a.movsxd(rdx, dword_ptr(rsi + rdx * 4))?;
        a.add(rdx, rsi)?;
        a.set_label(jump)?;
        a.jmp(rdx)
    });
    let image = mini_elf(&text, &le32(&at[1..5], RODATA), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::relative(4, Va(RODATA)));
}

#[test]
fn selector_kept_in_a_stack_slot() {
    // Unoptimised code: compare the slot, store elsewhere in the frame, reload the slot.
    let (text, at) = switch(|a, default, jump| {
        a.push(rbp)?;
        a.mov(rbp, rsp)?;
        a.mov(dword_ptr(rbp - 0x14), edi)?;
        a.cmp(dword_ptr(rbp - 0x14), 3)?;
        a.ja(default)?;
        a.mov(dword_ptr(rbp - 0x20), esi)?;
        a.mov(eax, dword_ptr(rbp - 0x14))?;
        a.lea(rdx, qword_ptr(rax * 4))?;
        lea_rip(a, iced_x86::Register::RAX, RODATA)?;
        a.mov(eax, dword_ptr(rdx + rax))?;
        a.cdqe()?;
        lea_rip(a, iced_x86::Register::RDX, RODATA)?;
        a.add(rax, rdx)?;
        a.set_label(jump)?;
        a.jmp(rax)
    });
    let image = mini_elf(&text, &le32(&at[1..5], RODATA), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::relative(4, Va(RODATA)));

    // A store through an unrelated pointer between compare and reload may change the slot's
    // value as far as discovery can tell... unless the slot is in the frame (premise P6).
    let (text, at) = switch(|a, default, jump| {
        a.cmp(dword_ptr(rsi + 4), 3)?;
        a.ja(default)?;
        a.mov(dword_ptr(rdx), ecx)?;
        a.mov(eax, dword_ptr(rsi + 4))?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let mut rodata = le64(&at[1..5]);
    rodata.extend_from_slice(&[0; 8]);
    let image = mini_elf(&text, &rodata, &[], at[0]);
    assert_unproven(&assert_unresolved(&image, &at), &at, &at[1..5]);
}

#[test]
fn table_base_and_width_from_other_blocks() {
    // The table base is loaded once at the entry; the dispatch block is a loop head with two
    // predecessors; the selector was zero-extended in another block. Both facts come from the
    // whole-function register analysis, and r13 survives the call (callee-saved).
    let (text, at) = asm(|a| -> R {
        let mut f = a.create_label();
        let mut cases: Vec<CodeLabel> = (0..4).map(|_| a.create_label()).collect();
        let (mut default, mut jump, mut head) = (a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        lea_rip(a, iced_x86::Register::R13, RODATA)?;
        a.movzx(ebx, byte_ptr(rdi))?;
        a.set_label(&mut head)?;
        a.call(rsi)?;
        a.cmp(bl, 3)?;
        a.ja(default)?;
        a.set_label(&mut jump)?;
        a.jmp(qword_ptr(r13 + rbx * 8))?;
        for (value, case) in cases.iter_mut().enumerate() {
            a.set_label(case)?;
            a.mov(ebx, value as u32)?;
            a.jmp(head)?;
        }
        a.set_label(&mut default)?;
        a.ret()?;
        let mut labels = vec![f];
        labels.extend(cases);
        labels.extend([default, jump]);
        Ok(labels)
    });
    let image = mini_elf(&text, &le64(&at[1..5]), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::absolute(8));
}

#[test]
fn a_constant_selector_on_the_first_path_does_not_hide_the_table() {
    // A state machine: the first dispatch happens with a constant state, the loop back edge is
    // only found behind it. The first proof (one constant target) must not survive.
    let (text, at) = asm(|a| -> R {
        let mut f = a.create_label();
        let mut cases: Vec<CodeLabel> = (0..4).map(|_| a.create_label()).collect();
        let (mut default, mut jump, mut head) = (a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.xor(edx, edx)?;
        a.set_label(&mut head)?;
        a.cmp(edx, 3)?;
        a.ja(default)?;
        lea_rip(a, iced_x86::Register::RCX, RODATA)?;
        a.movsxd(rax, dword_ptr(rcx + rdx * 4))?;
        a.add(rax, rcx)?;
        a.set_label(&mut jump)?;
        a.jmp(rax)?;
        for (value, case) in cases.iter_mut().enumerate() {
            a.set_label(case)?;
            a.mov(edx, value as u32 + 1)?;
            a.jmp(head)?;
        }
        a.set_label(&mut default)?;
        a.ret()?;
        let mut labels = vec![f];
        labels.extend(cases);
        labels.extend([default, jump]);
        Ok(labels)
    });
    let image = mini_elf(&text, &le32(&at[1..5], RODATA), &[], at[0]);
    assert_switch(&image, &at, &at[1..5], RODATA, EntryEncoding::relative(4, Va(RODATA)));
}

#[test]
fn what_is_not_proven_stays_an_indirect_jump() {
    // The table is in writable memory.
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 3)?;
        a.ja(default)?;
        a.mov(eax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + DATA))
    });
    let image = mini_elf(&text, &[], &le64(&at[1..5]), at[0]);
    let program = assert_unresolved(&image, &at);
    assert!(graph_at(&program, at[0]).tables().is_empty());

    // A guarded table with an entry that is no code address: the code says four entries are
    // used, so our reading of it must be wrong.
    let (text, at) = switch(pic_dispatch);
    let mut entries = at[1..5].to_vec();
    entries[2] = DATA;
    let image = mini_elf(&text, &le32(&entries, RODATA), &[], at[0]);
    let program = assert_unresolved(&image, &at);
    assert!(graph_at(&program, at[0]).tables().is_empty());
}

#[test]
fn tables_the_code_does_not_bound_are_recovered_and_marked() {
    // The guard is skipped by a second path into the dispatch block.
    let (text, at) = switch(|a, default, jump| {
        let mut dispatch = a.create_label();
        a.test(esi, esi)?;
        a.je(dispatch)?;
        a.cmp(edi, 3)?;
        a.ja(default)?;
        a.set_label(&mut dispatch)?;
        a.mov(eax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let mut rodata = le64(&at[1..5]);
    rodata.extend_from_slice(&[0; 16]);
    let image = mini_elf(&text, &rodata, &[], at[0]);
    assert_unproven(&assert_unresolved(&image, &at), &at, &at[1..5]);

    // A signed guard does not bound an index that may be negative.
    let (text, at) = switch(|a, default, jump| {
        a.cmp(edi, 3)?;
        a.jg(default)?;
        a.movsxd(rax, edi)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rax * 8 + RODATA))
    });
    let mut rodata = le64(&at[1..5]);
    rodata.extend_from_slice(&[0; 16]);
    let image = mini_elf(&text, &rodata, &[], at[0]);
    assert_unproven(&assert_unresolved(&image, &at), &at, &at[1..5]);

    // No check at all (the compiler knew the default to be unreachable). The table of offsets
    // is followed by the table of another switch: read with this table's base its entries are
    // addresses near the cases, but not instruction boundaries, and the table ends there.
    let (text, at) = switch(|a, _default, jump| {
        a.mov(eax, edi)?;
        lea_rip(a, iced_x86::Register::RDX, RODATA)?;
        a.movsxd(rax, dword_ptr(rdx + rax * 4))?;
        a.add(rax, rdx)?;
        a.set_label(jump)?;
        a.jmp(rax)
    });
    let mut rodata = le32(&at[1..5], RODATA);
    rodata.extend(le32(&at[1..5], RODATA + 16 - 2));
    let image = mini_elf(&text, &rodata, &[], at[0]);
    assert_unproven(&assert_unresolved(&image, &at), &at, &at[1..5]);

    // Fewer than three plausible entries are not believed.
    let image = mini_elf(&text, &le32(&[at[1], at[2], DATA], RODATA), &[], at[0]);
    let program = assert_unresolved(&image, &at);
    assert!(graph_at(&program, at[0]).tables().is_empty());
}

#[test]
fn a_label_array_indexed_by_a_masked_value_is_cut_at_its_end() {
    // Computed goto: 8 selector values by the mask, 3 labels in the array, then a zero.
    let (text, at) = switch(|a, _default, jump| {
        a.and(edi, 7)?;
        a.set_label(jump)?;
        a.jmp(qword_ptr(rdi * 8 + RODATA))
    });
    let mut rodata = le64(&at[1..4]);
    rodata.extend_from_slice(&[0; 40]);
    let image = mini_elf(&text, &rodata, &[], at[0]);
    let program = run_entries(&image, &at[..1]);
    check_graphs(&image, &program);
    assert_unproven(&program, &at, &at[1..4]);
}

#[test]
fn an_indirect_jump_through_a_constant_pointer_is_a_direct_jump() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut g, mut h) = (a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.jmp(qword_ptr(RODATA))?;
        a.set_label(&mut g)?;
        a.call(qword_ptr(RODATA + 8))?;
        a.ret()?;
        a.set_label(&mut h)?;
        a.ud2()?;
        Ok(vec![f, g, h])
    });
    // Slot 0 points at g, slot 1 at h (which never returns).
    let image = mini_elf(&text, &le64(&[at[1], at[2]]), &[], at[0]);
    let program = run_entries(&image, &at[..2]);
    check_graphs(&image, &program);
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::TailCall { target: Some(Va(at[1])) })]);
    let g = graph_at(&program, at[1]);
    assert_eq!(ends(&g), [(at[1], BlockEnd::NoReturnCall)]);
    assert_eq!(g.all_calls()[0].target, Some(Va(at[2])));
    assert!(program.function_at(Va(at[2])).is_some(), "the callee was discovered");
}

// ---- noreturn ---------------------------------------------------------------------------------

#[test]
fn noreturn_propagates_and_truncates_callers_explored_earlier() {
    let (text, at) = asm(|a| -> R {
        let mut l: Vec<CodeLabel> = (0..7).map(|_| a.create_label()).collect();
        // 0: calls 1 and is followed by bytes that are not code; explored before 1 is known.
        a.set_label(&mut l[0])?;
        a.call(l[1])?;
        a.db(&[0x06, 0x06, 0x06])?;
        // 1: every path ends in a call of 2
        a.set_label(&mut l[1])?;
        let mut other = a.create_label();
        a.test(edi, edi)?;
        a.je(other)?;
        a.call(l[2])?;
        a.set_label(&mut other)?;
        a.mov(edi, 1)?;
        a.call(l[2])?;
        a.int3()?;
        // 2: traps
        a.set_label(&mut l[2])?;
        a.ud2()?;
        // 3: one path returns
        a.set_label(&mut l[3])?;
        let mut out = a.create_label();
        a.test(edi, edi)?;
        a.je(out)?;
        a.call(l[2])?;
        a.set_label(&mut out)?;
        a.ret()?;
        // 4: calls itself or traps
        a.set_label(&mut l[4])?;
        let mut stop = a.create_label();
        a.dec(edi)?;
        a.je(stop)?;
        a.call(l[4])?;
        a.set_label(&mut stop)?;
        a.ud2()?;
        // 5: an endless loop
        a.set_label(&mut l[5])?;
        a.jmp(l[5])?;
        // 6: tail-calls a noreturn function
        a.set_label(&mut l[6])?;
        a.jmp(l[2])?;
        Ok(l)
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = run_entries(&image, &at);
    check_graphs(&image, &program);
    let noreturn: Vec<bool> =
        at.iter().map(|&va| program.function(program.function_at(Va(va)).unwrap()).is_noreturn()).collect();
    assert_eq!(noreturn, [true, true, true, false, true, true, true]);
    // The caller's graph stops at the call: the undecodable bytes are not part of it.
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::NoReturnCall)]);
    assert_eq!(program.stats().invalid_blocks, 0);
    // Function 1: both calls end their blocks; the `int3` after the second is unreachable.
    let one = graph_at(&program, at[1]);
    let kinds: Vec<_> = ends(&one).into_iter().map(|e| e.1).collect();
    assert_eq!(kinds, [BlockEnd::CondJump, BlockEnd::NoReturnCall, BlockEnd::NoReturnCall]);
    assert!(one.all_calls().iter().all(|c| c.noreturn));
    assert_eq!(program.stats().noreturn_functions, 6);
}

// ---- lower-confidence stages -----------------------------------------------------------------

#[test]
fn pointers_and_gaps_find_unreferenced_functions() {
    let (text, at) = asm(|a| -> R {
        let mut l: Vec<CodeLabel> = (0..5).map(|_| a.create_label()).collect();
        // 0: the entry point
        a.set_label(&mut l[0])?;
        a.ret()?;
        a.db(&[0xCC; 15])?;
        // 1: only referenced by a pointer in data; calls 2
        a.set_label(&mut l[1])?;
        a.call(l[2])?;
        a.ret()?;
        a.db(&[0xCC; 10])?;
        // 2: only called from 1
        a.set_label(&mut l[2])?;
        a.mov(eax, 2)?;
        a.ret()?;
        a.nop()?;
        a.nop()?;
        // 3: referenced by nothing
        a.set_label(&mut l[3])?;
        a.mov(eax, 3)?;
        a.ret()?;
        // 4: bytes that are not code (port I/O, then undecodable)
        a.set_label(&mut l[4])?;
        a.db(&[0xE4, 0x10, 0x06, 0x06])?;
        Ok(l)
    });
    assert_eq!(at[1] % 16, 0, "the pointer target is aligned like a function");
    let image = mini_elf(&text, &[], &le64(&[at[1], 0x1234]), at[0]);
    let program = support::run(&image);
    check_graphs(&image, &program);
    let found: Vec<(u64, Source, Confidence)> =
        program.functions().map(|f| (f.entry().0, f.source(), f.confidence())).collect();
    assert_eq!(
        found,
        [
            (at[0], Source::EntryPoint, Confidence::High),
            (at[1], Source::Pointer, Confidence::Medium),
            (at[2], Source::CallTarget, Confidence::Medium),
            (at[3], Source::GapScan, Confidence::Low),
        ]
    );
    let stats = program.stats();
    assert_eq!(stats.bytes_padding, 15 + 10 + 2);
    assert_eq!(stats.bytes_unexplained, 4);
    assert_eq!(stats.bytes_in_functions + stats.bytes_padding + stats.bytes_unexplained, text.len() as u64);
    assert!(stats.rejected_candidates >= 1);

    // Without the lower-confidence stages only the entry point is a function.
    let program = run_entries(&image, &[]);
    assert_eq!(program.num_functions(), 1);
    // Without the gap scan the pointer still works.
    let setup = support::Setup { gaps: false, ..Default::default() };
    assert_eq!(run_setup(&image, setup).num_functions(), 3);
}

#[test]
fn candidates_do_not_split_functions_found_earlier() {
    let (text, at) = asm(|a| -> R {
        let (mut f, mut inside, mut g) = (a.create_label(), a.create_label(), a.create_label());
        a.set_label(&mut f)?;
        a.inc(eax)?;
        a.set_label(&mut inside)?;
        a.inc(eax)?;
        a.ret()?;
        a.int3()?;
        // Unreferenced code that jumps into the middle of f.
        a.set_label(&mut g)?;
        a.dec(eax)?;
        a.jmp(inside)?;
        Ok(vec![f, inside, g])
    });
    let image = mini_elf(&text, &[], &[], at[0]);
    let program = support::run(&image);
    check_graphs(&image, &program);
    let entries: Vec<u64> = program.functions().map(|f| f.entry().0).collect();
    assert_eq!(entries, [at[0], at[2]]);
    assert_eq!(ends(&graph_at(&program, at[0])), [(at[0], BlockEnd::Return)]);
    let g = program.function(program.function_at(Va(at[2])).unwrap());
    assert!(g.has_dangling_exit() && g.source() == Source::GapScan);
    assert_eq!(ends(&graph_at(&program, at[2])), [(at[2], BlockEnd::TailCall { target: Some(Va(at[1])) })]);
    // The exit leads to no function: the call graph has no edge for it.
    assert!(program.callees(g.id()).is_empty());
}
