//! A real function lifted by hand, to check that the IR and its documented conventions express
//! compiler output and that the interpreter computes what the machine code computes.
//!
//! The function is `classify` from the test corpus (`corpus/small/m.c`, gcc 14 `-O2`, x86-64):
//!
//! ```c
//! int classify(int c) {
//!     switch (c) {
//!     case 'a': case 'e': case 'i': case 'o': case 'u': return 1;
//!     case ' ': case '\t': case '\n': return 2;
//!     case '0': case '1': case '2': return 3;
//!     default: return 0;
//!     }
//! }
//! ```
//!
//! Each IR instruction carries the address of the machine instruction it stands for; the
//! disassembly (`objdump -d -M intel m-gcc-O2`) is quoted in the comments of the IR text.

use fd_ir::*;

static REGS: &[RegDesc] = &[
    RegDesc::new("rax", 64, RegClass::Gpr),
    RegDesc::new("rdx", 64, RegClass::Gpr),
    RegDesc::new("rdi", 64, RegClass::Gpr),
    RegDesc::new("rsp", 64, RegClass::Gpr),
    RegDesc::new("cf", 1, RegClass::Flag),
    RegDesc::new("zf", 1, RegClass::Flag),
];
const RAX: RegId = RegId(0);
const RDX: RegId = RegId(1);
const RDI: RegId = RegId(2);
const RSP: RegId = RegId(3);

/// What an ISA crate provides: a static register table (and its intrinsics).
static X64_MINI: IsaDesc = IsaDesc { name: "x64mini", ptr_bits: 64, regs: REGS, intrinsics: &[] };

/// Flags are written only where a later instruction reads them, compare-and-branch pairs are a
/// direct comparison, 32-bit register writes zero-extend into the root, 8-bit writes insert.
const CLASSIFY: &str = "\
func @0x15e0 isa=x64mini form=reg {
b0:
  ; 15e0: cmp edi,0x32          15e3: jg 1600
  v0:64 = getreg rdi ; @0x15e0
  v1:32 = trunc v0 ; @0x15e0
  v2:32 = const 0x32 ; @0x15e0
  v3:1 = sgt v1, v2 ; @0x15e3
  branch v3, b4, b1 ; @0x15e3
b1:
  ; 15e5: mov eax,0x3           15ea: cmp edi,0x2f          15ed: jg 161a
  v4:64 = const 3 ; @0x15e5
  setreg rax, v4 ; @0x15e5
  v5:64 = getreg rdi ; @0x15ea
  v6:32 = trunc v5 ; @0x15ea
  v7:32 = const 0x2f ; @0x15ea
  v8:1 = sgt v6, v7 ; @0x15ed
  branch v8, b5, b2 ; @0x15ed
b2:
  ; 15ef: cmp edi,0xa           15f2: jg 1620
  v9:64 = getreg rdi ; @0x15ef
  v10:32 = trunc v9 ; @0x15ef
  v11:32 = const 0xa ; @0x15ef
  v12:1 = sgt v10, v11 ; @0x15f2
  branch v12, b6, b3 ; @0x15f2
b3:
  ; 15f4: xor eax,eax           15f6: cmp edi,0x8           15f9: setg al
  ; 15fc: add eax,eax           15fe: ret
  v13:64 = const 0 ; @0x15f4
  setreg rax, v13 ; @0x15f4
  v14:64 = getreg rdi ; @0x15f6
  v15:32 = trunc v14 ; @0x15f6
  v16:32 = const 8 ; @0x15f6
  v17:1 = sgt v15, v16 ; @0x15f9
  v18:8 = zext v17 ; @0x15f9
  v19:64 = getreg rax ; @0x15f9
  v20:64 = insert v19, v18, 0 ; @0x15f9
  setreg rax, v20 ; @0x15f9
  v21:64 = getreg rax ; @0x15fc
  v22:32 = trunc v21 ; @0x15fc
  v23:32 = add v22, v22 ; @0x15fc
  v24:64 = zext v23 ; @0x15fc
  setreg rax, v24 ; @0x15fc
  v25:64 = getreg rsp ; @0x15fe
  v26:64 = const 8 ; @0x15fe
  v27:64 = add v25, v26 ; @0x15fe
  setreg rsp, v27 ; @0x15fe
  return [rax, rsp] ; @0x15fe
b4:
  ; 1600: sub edi,0x61          1603: mov eax,0x104111      1608: bt rax,rdi
  ; 160c: setb dl               160f: xor eax,eax           1611: cmp edi,0x15
  ; 1614: movzx edx,dl          1617: cmovb eax,edx
  v28:64 = getreg rdi ; @0x1600
  v29:32 = trunc v28 ; @0x1600
  v30:32 = const 0x61 ; @0x1600
  v31:32 = sub v29, v30 ; @0x1600
  v32:64 = zext v31 ; @0x1600
  setreg rdi, v32 ; @0x1600
  v33:64 = const 0x104111 ; @0x1603
  setreg rax, v33 ; @0x1603
  v34:64 = getreg rdi ; @0x1608
  v35:64 = const 63 ; @0x1608
  v36:64 = and v34, v35 ; @0x1608
  v37:64 = getreg rax ; @0x1608
  v38:64 = lshr v37, v36 ; @0x1608
  v39:1 = trunc v38 ; @0x1608
  setreg cf, v39 ; @0x1608
  v40:1 = getreg cf ; @0x160c
  v41:8 = zext v40 ; @0x160c
  v42:64 = getreg rdx ; @0x160c
  v43:64 = insert v42, v41, 0 ; @0x160c
  setreg rdx, v43 ; @0x160c
  v44:64 = const 0 ; @0x160f
  setreg rax, v44 ; @0x160f
  v45:64 = getreg rdi ; @0x1611
  v46:32 = trunc v45 ; @0x1611
  v47:32 = const 0x15 ; @0x1611
  v48:1 = ult v46, v47 ; @0x1611
  setreg cf, v48 ; @0x1611
  v49:64 = getreg rdx ; @0x1614
  v50:8 = trunc v49 ; @0x1614
  v51:64 = zext v50 ; @0x1614
  setreg rdx, v51 ; @0x1614
  v52:1 = getreg cf ; @0x1617
  v53:64 = getreg rdx ; @0x1617
  v54:32 = trunc v53 ; @0x1617
  v55:64 = getreg rax ; @0x1617
  v56:32 = trunc v55 ; @0x1617
  v57:32 = select v52, v54, v56 ; @0x1617
  v58:64 = zext v57 ; @0x1617
  setreg rax, v58 ; @0x1617
  jump b5 ; @0x1617
b5:
  ; 161a: ret
  v59:64 = getreg rsp ; @0x161a
  v60:64 = const 8 ; @0x161a
  v61:64 = add v59, v60 ; @0x161a
  setreg rsp, v61 ; @0x161a
  return [rax, rsp] ; @0x161a
b6:
  ; 1620: xor eax,eax           1622: cmp edi,0x20          1625: sete al
  ; 1628: add eax,eax           162a: ret
  v62:64 = const 0 ; @0x1620
  setreg rax, v62 ; @0x1620
  v63:64 = getreg rdi ; @0x1622
  v64:32 = trunc v63 ; @0x1622
  v65:32 = const 0x20 ; @0x1622
  v66:1 = eq v64, v65 ; @0x1625
  v67:8 = zext v66 ; @0x1625
  v68:64 = getreg rax ; @0x1625
  v69:64 = insert v68, v67, 0 ; @0x1625
  setreg rax, v69 ; @0x1625
  v70:64 = getreg rax ; @0x1628
  v71:32 = trunc v70 ; @0x1628
  v72:32 = add v71, v71 ; @0x1628
  v73:64 = zext v72 ; @0x1628
  setreg rax, v73 ; @0x1628
  v74:64 = getreg rsp ; @0x162a
  v75:64 = const 8 ; @0x162a
  v76:64 = add v74, v75 ; @0x162a
  setreg rsp, v76 ; @0x162a
  return [rax, rsp] ; @0x162a
}
";

fn classify(c: i32) -> i32 {
    match u8::try_from(c).map(char::from) {
        Ok('a' | 'e' | 'i' | 'o' | 'u') => 1,
        Ok(' ' | '\t' | '\n') => 2,
        Ok('0' | '1' | '2') => 3,
        _ => 0,
    }
}

#[test]
fn classify_lifted_by_hand_computes_what_the_c_function_computes() {
    let func = parse(CLASSIFY, &X64_MINI).unwrap_or_else(|error| panic!("{error}"));
    verify(&func).unwrap_or_else(|violations| panic!("{violations:?}"));
    assert!(parse(&func.to_string(), &X64_MINI).unwrap().structural_eq(&func));
    assert_eq!(func.num_live_blocks(), 7);

    let mut interp = Interp::new();
    let mut trace = Trace::new();
    let inputs =
        (-300..=300).chain([i32::MIN, i32::MAX, 0x61 + 64, 0x61 + 0x15, 0x61 + 0x14, 0x7fff_ff61u32 as i32]);
    for c in inputs {
        // The upper half of rdi and every other register hold garbage: only edi is an argument.
        let mut regs = RegState::random(&X64_MINI, c as u32 as u64);
        let garbage = regs.get(RDI).low_u64() & 0xffff_ffff_0000_0000;
        regs.set_u64(RDI, garbage | u64::from(c as u32));
        regs.set_u64(RSP, 0x7ffd_0000_1000);
        let mut memory = Memory::new(1);
        let stats = interp.run(&func, &regs, &mut memory, &mut HashOracle::new(1), 1000, &mut trace);
        assert_eq!(trace.events.len(), 1, "no store, no call: only the return");
        let EventKind::Return { snapshot } = trace.events[0].kind else { panic!("{:?}", trace.events) };
        assert_eq!(trace.regs(snapshot), [RAX, RSP]);
        let values = trace.values(snapshot);
        // eax is the result; the 32-bit writes zero the upper half of rax on every path.
        assert_eq!(values[0].low_u64(), u64::from(classify(c) as u32), "classify({c})");
        assert_eq!(values[1].low_u64(), 0x7ffd_0000_1008, "the return pops the return address");
        assert!(stats.steps <= 60);
        let _ = RDX;
    }
}
