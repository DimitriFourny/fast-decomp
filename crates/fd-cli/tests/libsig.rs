//! `fast-decomp libsig build | merge | info | match` on the pipeline's fixture: a file from the
//! program with its symbols, matched in the same program stripped.

use std::path::PathBuf;
use std::process::{Command, Output};

fn fast_decomp(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fast-decomp")).args(args).output().expect("run fast-decomp")
}

fn ok(args: &[&str]) -> String {
    let output = fast_decomp(args);
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

#[test]
fn build_merge_info_match() {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return;
    }
    let source = include_str!("../../fd-pipeline/tests/fixture.c");
    let with = fd_testkit::cc::compile_c(source, &["-O2"]).expect("compile");
    let stripped = fd_testkit::cc::compile_c(source, &["-O2", "-s"]).expect("compile");
    let dir: PathBuf = fd_testkit::cc::scratch_dir().join("fd-cli").join("libsig");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    let one = dir.join("one.libsig");
    let all = dir.join("all.libsig");
    let p = |p: &PathBuf| p.to_str().expect("UTF-8 path").to_string();
    let built = ok(&["libsig", "build", &p(&with), "--all-symbols", "--library", "fixture", "-o", &p(&one)]);
    assert!(built.contains("library entries"), "{built}");
    let merged = ok(&["libsig", "merge", "-o", &p(&all), &p(&one), &p(&one)]);
    assert!(merged.contains("equal ones kept once"), "{merged}");
    assert_eq!(std::fs::read(&one).expect("read"), std::fs::read(&all).expect("read"));
    let info = ok(&["libsig", "info", &p(&all)]);
    assert!(info.contains("family gnu") && info.contains("library fixture:"), "{info}");
    let matched = ok(&["libsig", "match", &p(&stripped), "--sig", &p(&all), "--only"]);
    assert!(matched.contains("functions named"), "{matched}");
    // Named functions are listed with their library; the fixture's `sum_matrix` has a body
    // long enough to be told apart.
    assert!(matched.lines().any(|l| l.contains("\tsum_matrix\tfixture\t")), "{matched}");
    // The name reaches the text, and `--no-libsig` takes it away.
    let text = ok(&["decompile", &p(&stripped), "--function", "sum_matrix", "--libsig", &p(&all), "--local"]);
    assert!(text.contains("(library signature, likely"), "{text}");
    let off =
        fast_decomp(&["decompile", &p(&stripped), "--function", "sum_matrix", "--no-libsig", "--local"]);
    assert!(!off.status.success(), "without the file nothing is called sum_matrix");
    // Usage errors.
    assert_eq!(fast_decomp(&["libsig"]).status.code(), Some(2));
    assert_eq!(fast_decomp(&["libsig", "build", &p(&with)]).status.code(), Some(2));
    assert_eq!(fast_decomp(&["libsig", "info", &p(&with)]).status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}
