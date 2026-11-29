//! One answer per virtual slot for results (INTERFACE.md section 5) on `slots_fixture.cpp`
//! built with the host `c++`: under MSVC's rule for unread results, the implementations of a
//! slot whose call site uses the result print their value, those of a slot nobody reads print
//! `void`, although all four are the same shape of code. Skipped with a notice without `c++`.

use fd_pipeline::{Compiler, MemorySink, Options, RunOptions, Selector, Session};

const FLAGS: &[&str] = &["-O2", "-g", "-fno-devirtualize", "-fno-devirtualize-speculatively"];

fn run(compiler: Option<Compiler>) -> Option<(Session, MemorySink)> {
    if !fd_testkit::cc::cxx_available() {
        println!("no c++ compiler: skipped");
        return None;
    }
    let path = fd_testkit::cc::compile_cxx(include_str!("slots_fixture.cpp"), FLAGS).expect("compile");
    let session =
        fd_pipeline::open(&path, &Options { jobs: 2, compiler, ..Options::default() }).expect("open");
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    Some((session, sink))
}

/// The line of the text that declares the function.
fn declaration(session: &Session, sink: &MemorySink, name: &str) -> String {
    let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let text = sink.text(id).expect("a text");
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| *l == "{").expect("a body");
    lines[at - 1].to_string()
}

#[test]
fn the_implementations_of_a_slot_agree_with_its_call_sites() {
    let Some((session, sink)) = run(Some(Compiler::Msvc)) else { return };
    // The site in `twice` multiplies what `read` returns: both implementations print it.
    for name in ["Base::read", "Derived::read"] {
        let line = declaration(&session, &sink, name);
        assert!(!line.starts_with("void "), "{name}: {line}");
    }
    // No site reads what `fire` leaves: a callee's result nobody is known to read.
    for name in ["Base::fire", "Derived::fire"] {
        let line = declaration(&session, &sink, name);
        assert!(line.starts_with("void "), "{name}: {line}");
    }
    // The caller prints the call's value.
    let id = session.select(Selector::Name("Base::twice")).expect("twice");
    let twice = sink.text(id).expect("a text");
    assert!(twice.contains("* 2") || twice.contains("<< 1") || twice.contains("+ v"), "{twice}");
}

/// The same program read as gcc's: a callee's result left in the register is printed when the
/// callers are not all known, for every one of the four.
#[test]
fn gcc_code_prints_the_value_without_asking_the_slot() {
    let Some((session, sink)) = run(None) else { return };
    assert_eq!(session.toolchain().compiler, Compiler::Gnu);
    for name in ["Base::read", "Derived::read", "Base::fire", "Derived::fire"] {
        let line = declaration(&session, &sink, name);
        assert!(!line.starts_with("void "), "{name}: {line}");
    }
}
