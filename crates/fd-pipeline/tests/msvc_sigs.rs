//! The interface of functions and calls on the shapes MSVC emits for Windows x64
//! (`fixtures/msvc_sigs.s`, a committed DLL built with zig): a callee-saved register a callee
//! restores is no output of the call, and one it changes is; a callee's result left in `rax`
//! is no result unless a caller reads it, a value set for the caller is one whoever reads it;
//! a variadic prologue's home-area stores are no parameters, and its callers pass what they
//! set; a tail call's stack arguments are the stores into the jumping function's own
//! incoming slots. INTERFACE.md sections 2, 3 and 5, STACK.md sections 3 and 5.

use fd_pipeline::{MemorySink, Options, RunOptions, Selector, Session};

fn run() -> (Session, MemorySink) {
    run_as(None)
}

fn run_as(compiler: Option<fd_pipeline::Compiler>) -> (Session, MemorySink) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/msvc_sigs.dll");
    let session =
        fd_pipeline::open(path, &Options { jobs: 2, compiler, ..Options::default() }).expect("open");
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    (session, sink)
}

fn text(session: &Session, sink: &MemorySink, name: &str) -> String {
    let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    sink.text(id).expect("a text").to_string()
}

#[test]
fn a_restored_callee_saved_register_is_no_output_of_the_call() {
    let (session, sink) = run();
    // `framed` hands its frame pointer, the address of r15's save slot, to a callee that reads
    // rbp, and restores r15: preserved.
    let framed = text(&session, &sink, "framed");
    assert!(framed.contains("preserves {") || !framed.contains("writes {rax, r15"), "{framed}");
    assert!(!framed.contains("r15, xmm0") && !framed.contains("rax, r15"), "r15 is not written: {framed}");
    let keeps = text(&session, &sink, "keeps_r15");
    assert!(!keeps.contains("/*out"), "{keeps}");
    assert!(keeps.contains("a1 * a2"), "the caller's own value is used after the call: {keeps}");
    // A body that returns with rbx changed is proven to write it: the caller sees the output.
    let reads = text(&session, &sink, "reads_changed_rbx");
    assert!(reads.contains("/*out rbx*/"), "{reads}");
}

#[test]
fn a_callee_result_left_in_rax_is_a_result_only_when_a_caller_reads_it() {
    let (session, sink) = run();
    let leaves = text(&session, &sink, "leaves_callee_result");
    assert!(leaves.contains("void leaves_callee_result("), "{leaves}");
    assert!(leaves.contains("value7(a1);"), "the call stays: {leaves}");
    // The same code, read by `uses_passed_result`: both texts show the value.
    let passes = text(&session, &sink, "passes_callee_result");
    assert!(passes.contains("int32_t passes_callee_result("), "{passes}");
    assert!(passes.contains("return value7(a1);"), "{passes}");
    let uses = text(&session, &sink, "uses_passed_result");
    assert!(uses.contains("passes_callee_result(a1) * 5"), "{uses}");
    // Set for the caller: an argument register's entry value, a value moved back after a call.
    let ctor = text(&session, &sink, "ctor");
    assert!(ctor.contains("*ctor(") && ctor.contains("return a1;"), "{ctor}");
    let moved = text(&session, &sink, "moved_back");
    assert!(moved.contains("int32_t moved_back(") && moved.contains("return v1;"), "{moved}");
}

/// The rule for unread results follows the compiler family, not the ABI: the same Win64 code
/// read as gcc's or clang's (mingw) keeps the callee's result of a function whose callers are
/// not known, as on System V.
#[test]
fn the_result_rule_is_keyed_on_the_compiler_family() {
    use fd_pipeline::Compiler;
    let (session, sink) = run();
    // The fixture has no runtime and lld's linker version: Microsoft's family by the last rule.
    assert_eq!(session.toolchain().compiler, Compiler::Msvc, "{:?}", session.toolchain());
    assert!(session.keeps_unread_results());
    assert!(text(&session, &sink, "leaves_callee_result").contains("void leaves_callee_result("));
    let (session, sink) = run_as(Some(Compiler::Gnu));
    assert!(!session.keeps_unread_results());
    let leaves = text(&session, &sink, "leaves_callee_result");
    assert!(!leaves.contains("void leaves_callee_result("), "{leaves}");
    assert!(leaves.contains("return value7(a1);"), "{leaves}");
}

/// What each corpus image says about its compiler (IMAGE.md, "Compiler family").
#[test]
fn corpus_images_name_their_compiler_family() {
    use fd_pipeline::Compiler;
    let Ok(corpus) = std::env::var("FD_CORPUS") else {
        println!("FD_CORPUS is not set: skipped");
        return;
    };
    for (file, family) in [
        ("bin/sqlite-gcc-O2", Compiler::Gnu),
        ("bin/sqlite-pe-O2.exe", Compiler::Gnu),
        ("bin/lua-pe-O2.exe", Compiler::Gnu),
        ("small/m-pe-O2.exe", Compiler::Gnu),
        ("big/ninja-msvc-nortti.exe", Compiler::Msvc),
        ("big/openttd-msvc.exe", Compiler::Msvc),
    ] {
        let path = std::path::Path::new(&corpus).join(file);
        let image = fd_pipeline::Image::open(&path).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        assert_eq!(image.toolchain().compiler, family, "{file}: {:?}", image.toolchain());
    }
}

#[test]
fn an_msvc_variadic_prologue_declares_its_fixed_parameters() {
    let (session, sink) = run();
    let log = text(&session, &sink, "log1");
    assert!(log.contains("log1(uint64_t a1, ...)"), "{log}");
    assert!(log.contains("sub_") || log.contains("takes_va_list(a1, &shadow_1)"), "{log}");
    // The caller sets rcx and rdx; r8 and r9, which it leaves alone, are no parameters of it.
    let calls = text(&session, &sink, "calls_log1");
    assert!(calls.contains("calls_log1(uint64_t a1)"), "{calls}");
    assert!(calls.contains("log1(a1, 5)"), "{calls}");
}

#[test]
fn a_tail_call_prints_the_stack_arguments_it_stores() {
    let (session, sink) = run();
    let jumps = text(&session, &sink, "jumps_to_six");
    assert!(jumps.contains("six(a1, a2, a3, a4, a5 + 1, a6)"), "{jumps}");
    assert!(!jumps.contains("__unset(stack_"), "{jumps}");
    // The sixth argument is the function's own, handed on: a parameter its callers pass.
    assert!(jumps.contains("uint64_t a6)"), "{jumps}");
    assert!(!jumps.contains("a5 = "), "the store is the argument: {jumps}");
}
