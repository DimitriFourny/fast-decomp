//! A parameter only passed on to an indirect call (INTERFACE.md section 3, "The status of the
//! list" and "Passed-on parameters"): its function's list is "at least these" and says which
//! registers the indirect call may also read, never "proven"; with every direct caller setting
//! the register for the call, a whole-program run makes it a `likely` parameter, which the
//! function's indirect call and every caller print. Skipped with a notice without a host `cc`.
//!
//! The callers compute what they pass (`argc > 2`, `r & 1`). A constant counts as set for the
//! call only when a call changing the register lies between the constant's definition and the
//! call (`set_again` in `interface/present.rs`): the IR places a shared constant at its first
//! use, so a caller's `xor ecx, ecx` before its first call, or after a call when the same
//! constant is used before it, looks like a constant left by `rep stos`, and such a caller is not
//! evidence (INTERFACE.md section 8).

use fd_pipeline::{FuncOptions, MemorySink, Options, RunOptions, Selector};

#[test]
fn a_parameter_passed_on_to_an_indirect_call() {
    if !fd_testkit::cc::cc_available() {
        println!("no host cc: skipping");
        return;
    }
    let path =
        fd_testkit::cc::compile_c(include_str!("fixtures/passed_on.c"), &["-O2", "-fno-pie", "-no-pie"])
            .expect("compile the fixture");
    let session = fd_pipeline::open(path, &Options { jobs: 2, ..Options::default() }).expect("open");
    let id = |name: &str| session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    // The function alone (no callers seen): the list is incomplete, and says so.
    let mut worker = session.new_worker();
    let local = session.decompile_one(id("get_page"), &mut worker, &FuncOptions::default()).text.to_string();
    let signature = local.lines().find(|l| l.contains("signature:")).expect("a signature line");
    assert!(
        signature.contains("[parameters at least these (an indirect call may also read rcx"),
        "{signature}"
    );
    assert!(!signature.contains("parameters proven"), "{signature}");
    // The whole program: both calls set `ecx` for the call.
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = sink.text(id("get_page")).expect("a text").to_string();
    let signature = text.lines().find(|l| l.contains("signature:")).expect("a signature line");
    assert!(signature.contains("a3@rcx (likely)"), "{signature}");
    assert!(text.contains(", a4) /* likely */"), "the indirect call passes it on: {text}");
    let main = sink.text(id("main")).expect("a text").to_string();
    assert!(main.contains(", a1 > 2) /* likely */") && main.contains(", v1 & 1) /* likely */"), "{main}");
}
