//! The identity guarantee of a resident session (`docs/SERVE.md`): for every function, the text
//! the session prints equals the text a full export writes, byte for byte, for the same project
//! state; and again after the project changes, against a fresh export with the changed project.
//! On the fixtures built by the host compilers, and with `FD_CORPUS` on the corpus binaries.

use std::path::{Path, PathBuf};

use fd_pipeline::{MemorySink, Options, Resident, RunOptions, TextOptions};

/// The export's text of every function (a directory export writes exactly these).
fn export(path: &Path, options: &Options) -> (fd_pipeline::Session, MemorySink) {
    let session = fd_pipeline::open(path, options).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    (session, sink)
}

/// Every function's text from `resident` against `sink`'s; returns how many were compared.
fn assert_identical(name: &str, resident: &Resident, sink: &MemorySink) -> usize {
    let mut worker = resident.session().new_worker();
    let mut differ = Vec::new();
    let mut count = 0;
    for f in resident.session().functions() {
        let expected = sink.text(f.id).unwrap_or_else(|| panic!("{name}: no export text for {}", f.entry));
        let rendered = resident.render(f.id, &mut worker, TextOptions::default());
        count += 1;
        if rendered.text != expected {
            differ.push(f.entry);
            if differ.len() == 1 {
                let (a, b) = (expected.lines(), rendered.text.lines());
                for (k, (x, y)) in a.zip(b).enumerate() {
                    if x != y {
                        eprintln!("{name}: {} line {}:\n  export:  {x}\n  session: {y}", f.entry, k + 1);
                        break;
                    }
                }
            }
        }
    }
    assert!(differ.is_empty(), "{name}: {} of {count} texts differ from the export: {differ:x?}", differ.len());
    count
}

/// Opens `path` both ways with `options` and compares every function.
fn check(name: &str, path: &Path, options: &Options) -> usize {
    let (_, sink) = export(path, options);
    let resident = Resident::open(path, options).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_identical(name, &resident, &sink)
}

fn c_fixture(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    Some(fd_testkit::cc::compile_c(include_str!("fixture.c"), flags).expect("compile the fixture"))
}

#[test]
fn session_texts_equal_the_export_on_the_c_fixture() {
    for flags in [&["-O2"][..], &["-O0"], &["-O2", "-g"]] {
        let Some(path) = c_fixture(flags) else { return };
        for jobs in [1, 3] {
            let n = check(&format!("fixture {flags:?}"), &path, &Options { jobs, ..Options::default() });
            assert!(n > 10);
        }
    }
}

#[test]
fn session_texts_equal_the_export_on_the_cxx_fixtures() {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return;
    }
    for (source, flags) in [
        (include_str!("classflow_fixture.cpp"), &["-O2", "-fno-devirtualize", "-fno-devirtualize-speculatively"][..]),
        (include_str!("classes_fixture.cpp"), &["-O2"][..]),
    ] {
        let path = fd_testkit::cc::compile_cxx(source, flags).expect("compile");
        check("c++ fixture", &path, &Options { jobs: 2, ..Options::default() });
    }
}

#[test]
fn session_texts_equal_the_export_on_the_corpus() {
    let dir = fd_testkit::skip_without_corpus!();
    let names = [
        "small/m-gcc-O2",
        "small/m-gcc-O0",
        "small/m-gcc-O2-stripped",
        "small/m-clang-O2",
        "small/m-pe-O2.exe",
        "small/cpp-gcc-O2",
        "bin/sqlite-gcc-O2",
        "bin/sqlite-pe-O2.exe",
        "bin/lua-gcc-O2",
    ];
    for name in names {
        let n = check(name, &dir.join(name), &Options { jobs: 0, ..Options::default() });
        eprintln!("{name}: {n} functions identical");
    }
}
