//! Return demand never deletes computation (INTERFACE.md section 5): in a whole-program run, a
//! `double` result whose only caller passes it to `printf` is the result (the callers read
//! `xmm0`), and a sum no caller reads stays a result (a `likely` void would hide the loop that
//! computes it). Skipped with a notice without a host `cc`.

use fd_pipeline::{MemorySink, Options, RunOptions, Selector};

#[test]
fn results_read_by_a_variadic_call_or_computed_stay() {
    if !fd_testkit::cc::cc_available() {
        println!("no host cc: skipping");
        return;
    }
    let path =
        fd_testkit::cc::compile_c(include_str!("fixtures/result_demand.c"), &["-O2", "-fno-pie", "-no-pie"])
            .expect("compile the fixture");
    let session = fd_pipeline::open(path, &Options { jobs: 2, ..Options::default() }).expect("open");
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = |name: &str| {
        let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        sink.text(id).expect("a text").to_string()
    };
    let clamp = text("clamp_sum");
    assert!(clamp.contains("double clamp_sum("), "{clamp}");
    assert!(clamp.contains(" + "), "the sum is printed: {clamp}");
    let odd = text("count_odd");
    assert!(!odd.contains("void count_odd("), "{odd}");
    assert!(odd.contains("& 1"), "{odd}");
}
