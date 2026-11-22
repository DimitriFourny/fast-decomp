//! Every command of `fast-decomp` on the pipeline's fixture, compiled by the host cc: exit
//! codes, the structure of the output, determinism of `export` across thread counts.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture() -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    let source = include_str!("../../fd-pipeline/tests/fixture.c");
    Some(fd_testkit::cc::compile_c(source, &["-O2"]).expect("compile the fixture"))
}

fn fast_decomp(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fast-decomp")).args(args).output().expect("run fast-decomp")
}

fn ok(args: &[&str]) -> String {
    let output = fast_decomp(args);
    assert!(
        output.status.success(),
        "{args:?} failed with {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn scratch(name: &str) -> PathBuf {
    let dir = fd_testkit::cc::scratch_dir().join("fd-cli").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn s(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

#[test]
fn help_and_usage_errors() {
    let help = ok(&["--help"]);
    for command in ["info", "functions", "disasm", "ir", "decompile", "export", "bench", "selfcheck"] {
        assert!(help.contains(&format!("  {command} FILE")), "{command} missing from the help");
        let text = ok(&[command, "--help"]);
        assert!(text.starts_with(&format!("usage: fast-decomp {command} FILE")), "{text}");
    }
    for args in [
        &[][..],
        &["frobnicate", "x"],
        &["functions"],
        &["functions", "x", "--bogus"],
        &["functions", "a", "b"],
    ] {
        let output = fast_decomp(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn bad_input_says_what_was_found() {
    let dir = scratch("bad");
    std::fs::create_dir_all(&dir).expect("dir");
    let text = dir.join("notes.txt");
    std::fs::write(&text, "plain text\n").expect("write");
    let output = fast_decomp(&["functions", s(&text)]);
    assert_eq!(output.status.code(), Some(2));
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("notes.txt") && (message.contains("unsupported") || message.contains("malformed")),
        "{message}"
    );
    let output = fast_decomp(&["info", s(&dir.join("missing"))]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn info_and_functions() {
    let Some(file) = fixture() else { return };
    let info = ok(&["info", s(&file)]);
    for line in ["format       Elf, X86_64, ABI SysV", "sections (", ".text", "imports ", "functions    "] {
        assert!(info.contains(line), "{line} missing: {info}");
    }
    let list = ok(&["functions", s(&file)]);
    let mut lines = list.lines();
    assert_eq!(lines.next(), Some("address\tsize\tinstructions\tname\tflags\tc_name\tdemangled\tsource"));
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split('\t').collect()).collect();
    assert!(rows.iter().all(|r| r.len() == 8));
    assert!(rows.iter().any(|r| r[3] == "main" && r[5] == "main" && r[6] == "main" && r[7] == "symbol"));
    assert!(rows.iter().any(|r| r[3] == "die" && r[4].contains("noreturn")));
    let filtered = ok(&["functions", s(&file), "--name", "RING"]);
    assert_eq!(filtered.lines().count(), 4, "{filtered}");
    let json = ok(&["functions", s(&file), "--json", "--name", "classify"]);
    assert!(json.starts_with("[\n  {\n    \"address\": \"0x"), "{json}");
    assert!(json.contains("\"name\": \"classify\""));
}

#[test]
fn disasm_ir_and_decompile_one_function() {
    let Some(file) = fixture() else { return };
    let disasm = ok(&["disasm", s(&file), "--function", "classify"]);
    assert!(disasm.starts_with("; classify @ 0x") && disasm.contains("end: "), "{disasm}");
    for stage in ["lifted", "ssa", "opt", "analyzed"] {
        let ir = ok(&["ir", s(&file), "--function", "fact", "--stage", stage]);
        assert!(ir.starts_with("func @"), "{ir}");
    }
    assert_eq!(
        fast_decomp(&["ir", s(&file), "--function", "fact", "--stage", "nope"]).status.code(),
        Some(2)
    );
    let text = ok(&["decompile", s(&file), "--function", "main", "--verify"]);
    assert!(text.starts_with("/* main @ 0x") && text.contains("state ok"), "{text}");
    // Between the header and the function: the declarations of the structures it uses.
    let after_header = text.contains("\n */\n// 0x") || text.contains("\n */\nstruct ");
    assert!(after_header && text.contains(" main(") && text.ends_with("}\n"), "{text}");
    let entry = text.split_whitespace().nth(3).expect("address");
    assert_eq!(
        ok(&["decompile", s(&file), "--address", entry]),
        ok(&["decompile", s(&file), "--function", "main"])
    );
    let missing = fast_decomp(&["decompile", s(&file), "--function", "rin"]);
    assert_eq!(missing.status.code(), Some(2));
    let message = String::from_utf8_lossy(&missing.stderr);
    assert!(message.contains("no function is named `rin`") && message.contains("ring_a"), "{message}");
    assert_eq!(fast_decomp(&["decompile", s(&file)]).status.code(), Some(2), "no selector");
}

#[test]
fn export_is_identical_for_any_thread_count() {
    let Some(file) = fixture() else { return };
    let mut previous: Option<Vec<(PathBuf, Vec<u8>)>> = None;
    for jobs in ["1", "2", "6"] {
        let dir = scratch(&format!("export-{jobs}"));
        let output = fast_decomp(&["export", s(&file), "--out", s(&dir), "--jobs", jobs]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stderr).contains("0 internal errors"));
        let mut files = Vec::new();
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let content = std::fs::read(&path).expect("read");
                    files.push((path.strip_prefix(&dir).expect("prefix").to_path_buf(), content));
                }
            }
        }
        files.sort();
        assert!(files.iter().any(|(p, _)| p == Path::new("index.tsv")));
        assert!(files.iter().any(|(p, _)| p == Path::new("fd_prelude.h")));
        assert!(files.len() > 20);
        if let Some(previous) = &previous {
            assert!(previous == &files, "export with {jobs} jobs differs");
        }
        previous = Some(files);
    }
    // Exporting again over an earlier export works; into a foreign non-empty directory not.
    let dir = scratch("export-1");
    std::fs::create_dir_all(&dir).expect("dir");
    ok(&["export", s(&file), "--out", s(&dir)]);
    ok(&["export", s(&file), "--out", s(&dir), "--name", "ring"]);
    let index = std::fs::read_to_string(dir.join("index.tsv")).expect("index");
    assert_eq!(index.lines().count(), 4);
    let functions = std::fs::read_dir(dir.join("functions")).expect("functions").count();
    assert!(functions >= 1);
    let foreign = scratch("foreign");
    std::fs::create_dir_all(&foreign).expect("dir");
    std::fs::write(foreign.join("keep.txt"), "mine").expect("write");
    assert_eq!(fast_decomp(&["export", s(&file), "--out", s(&foreign)]).status.code(), Some(2));
    assert!(foreign.join("keep.txt").exists());
    let single = scratch("single").join("all.c");
    ok(&["export", s(&file), "--out", s(&single), "--single-file"]);
    let text = std::fs::read_to_string(&single).expect("single file");
    assert!(text.starts_with("/* fast-decomp output: ") && text.contains("/* main @ "));
    assert!(text.contains("\n#include \"fd_prelude.h\"\n"), "{}", &text[..200]);
    assert!(single.with_file_name("fd_prelude.h").is_file());
}

#[test]
fn bench_and_selfcheck() {
    let Some(file) = fixture() else { return };
    let table = ok(&["bench", s(&file), "--jobs", "2", "--repeat", "2"]);
    for part in ["functions ", "stage ", "lift", "optimize", "functions/s", "peak RSS", "not understood:"] {
        assert!(table.contains(part), "{part} missing: {table}");
    }
    let json = ok(&["bench", s(&file), "--json"]);
    for key in [
        "\"functions\":",
        "\"wall_seconds\":",
        "\"thread_seconds\":",
        "\"not_understood\":",
        "\"internal_errors\": 0",
    ] {
        assert!(json.contains(key), "{key} missing: {json}");
    }
    let check = ok(&["selfcheck", s(&file), "--seeds", "2"]);
    assert!(check.ends_with("PASS\n"), "{check}");
    let sample = ok(&["selfcheck", s(&file), "--sample", "5"]);
    assert!(sample.contains(": 5 functions checked"), "{sample}");
}
