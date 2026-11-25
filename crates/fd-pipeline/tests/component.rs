//! Calls inside a call-graph component (INTERFACE.md section 3, "Calls inside a component"):
//! lifted with the ABI's defaults, printed with the callee's parameters once its summary is
//! known, the same text for any number of threads; an entry value one member hands on unchanged
//! to another's parameter is a parameter of it too. Skipped with a notice without a host `cc`.

use fd_pipeline::{FuncOptions, MemorySink, Options, RunOptions, Selector};

fn texts(jobs: usize) -> Option<(String, String)> {
    if !fd_testkit::cc::cc_available() {
        println!("no host cc: skipping");
        return None;
    }
    let path = fd_testkit::cc::compile_c(include_str!("fixtures/component.c"), &["-O2"])
        .expect("compile the fixture");
    let session = fd_pipeline::open(path, &Options { jobs, ..Options::default() }).expect("open");
    let id = |name: &str| session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    Some((
        sink.text(id("even")).expect("a text").to_string(),
        sink.text(id("odd")).expect("a text").to_string(),
    ))
}

#[test]
fn calls_inside_a_component_print_their_callees_parameters() {
    let Some((even, odd)) = texts(2) else { return };
    let signature =
        |text: &str| text.lines().find(|l| l.contains("signature:")).expect("a signature").to_string();
    // `odd` hands its third argument on to `even`, which reads it: a parameter of `odd` too.
    assert!(signature(&odd).contains("a2@rdx"), "{}", signature(&odd));
    // Each call prints the three arguments of its callee.
    let call = |text: &str, callee: &str| {
        text.lines()
            .find(|l| l.contains(&format!("{callee}(")) && !l.contains("signature"))
            .map(str::to_string)
    };
    let in_odd = call(&odd, "even").expect("odd calls even");
    let in_even = call(&even, "odd").expect("even calls odd");
    for line in [&in_odd, &in_even] {
        let args =
            line.split_once('(').and_then(|(_, rest)| rest.split_once(')')).map(|(a, _)| a).unwrap_or("");
        assert_eq!(args.split(',').count(), 3, "{line}");
    }
    // The same texts for any number of threads.
    let Some(one) = texts(1) else { return };
    let Some(six) = texts(6) else { return };
    assert_eq!(one, (even.clone(), odd.clone()));
    assert_eq!(six, (even, odd));
}

/// Without the second pass (one function, or a run without return demand) such a call prints
/// the prepared-register guess, which still passes the callee's arguments here.
#[test]
fn a_single_function_guesses() {
    if !fd_testkit::cc::cc_available() {
        println!("no host cc: skipping");
        return;
    }
    let path = fd_testkit::cc::compile_c(include_str!("fixtures/component.c"), &["-O2"])
        .expect("compile the fixture");
    let session = fd_pipeline::open(path, &Options { jobs: 2, ..Options::default() }).expect("open");
    let id = session.select(Selector::Name("odd")).expect("odd");
    let mut worker = session.new_worker();
    let text = session.decompile_one(id, &mut worker, &FuncOptions::default()).text.to_string();
    assert!(text.contains("/* likely */"), "{text}");
}
