//! With `FD_CORPUS`: what the pipeline makes of MSVC-compiled code, on `big/openttd-msvc.exe`
//! (docs/MSVC.md). Each case is one function whose disassembly was read by hand.

use fd_core::Va;
use fd_pipeline::{FuncOptions, Options, Selector, Session};

fn text(session: &Session, va: u64) -> String {
    let id = session.select(Selector::Address(Va(va))).expect("function");
    let mut worker = session.new_worker();
    session.decompile_one(id, &mut worker, &FuncOptions::default()).text.to_string()
}

#[test]
fn msvc_shapes_in_openttd() {
    let dir = fd_testkit::skip_without_corpus!();
    let path = dir.join("big/openttd-msvc.exe");
    if !path.exists() {
        eprintln!("skipped: {} not found", path.display());
        return;
    }
    let session = fd_pipeline::open(&path, &Options::default()).expect("open");
    // `mov rax, [__security_cookie]; xor rax, rsp; ...; xor rcx, rsp; call
    // __security_check_cookie` (statically linked, recognised by its `cmp rcx, [cookie]`).
    let protected = text(&session, 0x1400e35d0);
    assert!(protected.contains("P9 stack protector removed"), "{protected}");
    assert!(!protected.lines().any(|l| !l.starts_with(" *") && l.contains("sub_140a13580(")), "{protected}");
    // A catch funclet of sub_14024cee0 (FH4 handler data).
    let funclet = text(&session, 0x140aadb30);
    assert!(funclet.contains(" * funclet: catch block of sub_14024cee0;"), "{funclet}");
    // `add rcx, 0x50; jmp sub_1400f31d0`: an adjustor thunk, which returns what its target does
    // (nothing: the target leaves only leftovers in rax).
    let thunk = text(&session, 0x140142b80);
    assert!(thunk.contains(" * thunk to sub_1400f31d0, this-adjust +0x50"), "{thunk}");
    assert!(thunk.contains("void sub_140142b80("), "{thunk}");
    assert!(thunk.contains("sub_1400f31d0((char *)a1 + 80, a2); return;"), "{thunk}");
    // `call [__guard_dispatch_icall_fptr]` with the method in rax: a virtual call.
    let dispatch = text(&session, 0x1409e3e84);
    assert!(dispatch.contains("((fn_t)*(uint64_u *)(*(uint64_u *)v1 + 16))(v1)"), "{dispatch}");
    assert!(!dispatch.contains("sub_140a9a940("), "{dispatch}");
}
