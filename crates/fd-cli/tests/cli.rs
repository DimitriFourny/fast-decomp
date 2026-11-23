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
fn version() {
    let expected = format!("fast-decomp {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(ok(&["--version"]), expected);
    assert_eq!(ok(&["-V"]), expected);
    assert!(ok(&["--help"]).contains("--version"));
}

#[test]
fn help_and_usage_errors() {
    let help = ok(&["--help"]);
    for command in
        ["info", "functions", "disasm", "ir", "decompile", "export", "classes", "class", "bench", "selfcheck"]
    {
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

/// fd-names' fixture of reporter calls, stripped (`docs/internals/NAMES.md`, "Names from strings").
fn reporters_fixture() -> Option<PathBuf> {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return None;
    }
    let source = include_str!("../../fd-names/tests/reporters.cpp");
    Some(fd_testkit::cc::compile_cxx(source, &["-O2", "-s"]).expect("compile the fixture"))
}

#[test]
fn functions_by_source_file_and_reporters() {
    let Some(file) = reporters_fixture() else { return };
    let list = ok(&["functions", s(&file), "--source", "widget.CPP"]);
    let rows: Vec<Vec<&str>> = list.lines().skip(1).map(|l| l.split('\t').collect()).collect();
    assert!(rows.len() >= 8, "{list}");
    assert!(rows.iter().all(|r| r[8].starts_with("engine/widget.cpp")), "{list}");
    let area = rows.iter().find(|r| r[3] == "Widget::area").expect("Widget::area");
    assert_eq!((area[5], area[7], area[8]), ("Widget__area", "string", "engine/widget.cpp:57-58"));
    let header = ok(&["functions", s(&file), "--source", "container.h"]);
    assert!(header.lines().count() >= 3, "{header}");
    let none = ok(&["functions", s(&file), "--source", "no-such-file.cpp"]);
    assert_eq!(none.lines().count(), 1);
    let reporters = ok(&["functions", s(&file), "--reporters"]);
    assert!(reporters.starts_with("# 2 reporters;"), "{reporters}");
    assert!(
        reporters.contains("\nreporter\taddress\tcalls\tfile_calls\tcallers\tfile\tline\tfunction\troles\n")
    );
    let decompiled = ok(&["decompile", s(&file), "--function", "Label::resize"]);
    assert!(
        decompiled.contains(" * name: Label::resize (string, likely); C name Label__resize\n"),
        "{decompiled}"
    );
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
    assert_eq!(
        lines.next(),
        Some("address\tsize\tinstructions\tname\tflags\tc_name\tdemangled\tsource\tsource_file")
    );
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split('\t').collect()).collect();
    assert!(rows.iter().all(|r| r.len() == 9));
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

/// A small C++ program: a chain `Shape` → `Rect` → `Square` and a class with two bases.
const CXX: &str = r#"
#include <cstdio>
struct Shape { int id; Shape(); virtual ~Shape(); virtual int area(); virtual int sides(); };
__attribute__((noinline)) Shape::Shape() : id(1) {}
Shape::~Shape() { std::puts("~Shape"); }
int Shape::area() { return id * 3; }
int Shape::sides() { return id * 5 + 1; }
struct Rect : Shape { int w; Rect(); ~Rect() override; int area() override; virtual int width(); };
__attribute__((noinline)) Rect::Rect() : w(2) { std::puts("Rect"); }
Rect::~Rect() { std::puts("~Rect"); }
int Rect::area() { return w * 7 + 2; }
int Rect::width() { return w * 9 + 3; }
struct Named { virtual ~Named() {} virtual const char *name() { return "named"; } };
struct Square : Rect, Named { const char *name() override { return "square"; } };
__attribute__((noinline)) Shape *make(int i) { if (i == 1) return new Rect; if (i == 2) return new Square; return new Shape; }
int main(int argc, char **) { Shape *s = make(argc); int r = s->area() + s->sides(); delete s; std::printf("%d\n", r); }
"#;

fn cxx_fixture(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return None;
    }
    Some(fd_testkit::cc::compile_cxx(CXX, flags).expect("compile the C++ fixture"))
}

#[test]
fn classes_class_and_their_names() {
    let (Some(full), Some(stripped)) = (cxx_fixture(&["-O2"]), cxx_fixture(&["-O2", "-s"])) else { return };
    let tree = ok(&["classes", s(&full), "--tree"]);
    assert!(tree.contains("Shape [4 slots"), "{tree}");
    assert!(tree.contains("\n  Rect [5 slots"), "{tree}");
    // Itanium repeats the override of `Named::name` in Square's primary table: 6 slots.
    assert!(tree.contains("\n    Square [6 slots, 24 bytes] (also derives from Named)"), "{tree}");
    let rows = ok(&["classes", s(&full), "--name", "rect"]);
    assert!(rows.starts_with("id\tname\tname_source\thierarchy\tbases"), "{rows}");
    assert_eq!(rows.lines().count(), 2, "{rows}");
    let page = ok(&["class", s(&full), "--name", "Square"]);
    assert!(page.contains("  Rect at +0x0 [rtti]") && page.contains("  Named at +0x10 [rtti]"), "{page}");
    assert!(page.contains("for the subobject at +0x10"), "{page}");
    let missing = fast_decomp(&["class", s(&full), "--name", "Squar"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("Square (id"));
    // Stripped: the functions only the vtables know get the model's names, which select them.
    let functions = ok(&["functions", s(&stripped), "--name", "Rect::"]);
    assert!(functions.lines().any(|l| l.contains("\tRect__vf4\tRect::vf4\tvtable")), "{functions}");
    let text = ok(&["decompile", s(&stripped), "--function", "Rect::vf4"]);
    assert!(text.starts_with("/* Rect::vf4 @ "), "{text}");
    assert!(text.contains(" * name: Rect::vf4 (vtable); C name Rect__vf4"), "{text}");
    assert!(text.contains(" * class: Rect (slot 4, introduced; also inherited by 1 class)"), "{text}");
    let dtor = ok(&["decompile", s(&stripped), "--function", "Rect__deleting_dtor"]);
    assert!(dtor.contains(" * destructor of Rect (deleting) [likely:"), "{dtor}");
    // A class's cross references: who installs its vtables, who calls its constructor.
    let xrefs = ok(&["xrefs", s(&stripped), "--class", "Rect"]);
    assert!(xrefs.lines().any(|l| l.starts_with("from\t") && l.contains("Rect__ctor")), "{xrefs}");
}
