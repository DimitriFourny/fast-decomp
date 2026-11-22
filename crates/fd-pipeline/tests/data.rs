//! The data stages on small fixtures compiled by the host cc: constant loads folded (and only
//! those), the strings, globals and cross references of the index, and vtables of C++ classes
//! built with and without RTTI, with and without symbols.

use std::path::PathBuf;

use fd_pipeline::fd_data::{DataIndex, Evidence, RefKinds};
use fd_pipeline::{
    FuncOptions, MemorySink, Options, RunOptions, Selector, Session, State, Va, VerifyOptions,
};

/// Weak definitions: the compiler cannot assume their value, so it loads them.
const C_SOURCE: &str = r#"
#include <stdio.h>
__attribute__((weak)) const double scale = 0.5;
int counter = 3;
__attribute__((weak)) const int table[4] = {10, 20, 30, 40};
__attribute__((weak)) const char *const names[3] = {"alpha", "beta", "gamma"};
static int twice(int x) { return 2 * x; }
static int thrice(int x) { return 3 * x; }
__attribute__((weak)) int (*const ops[2])(int) = {twice, thrice};
__attribute__((noinline)) double half(double x) { return x * scale; }
__attribute__((noinline)) int bump(void) { return ++counter; }
__attribute__((noinline)) int third(void) { return table[2]; }
__attribute__((noinline)) const char *second_name(void) { return names[1]; }
__attribute__((noinline)) int apply_second(int x) { return ops[1](x); }
int main(int argc, char **argv) {
    (void)argv;
    printf("%f %d %d %s %d %d\n", half(argc), bump(), third(), second_name(), apply_second(argc), twice(argc));
    return 0;
}
"#;

const CXX_SOURCE: &str = r#"
extern "C" void __cxa_pure_virtual() { for (;;) {} }
struct Shape { virtual int area() const = 0; virtual const char *name() const { return "shape"; } };
struct Rect : Shape {
    int w, h;
    Rect(int a, int b) : w(a), h(b) {}
    int area() const override { return w * h; }
    const char *name() const override { return "rect"; }
};
struct Circle : Shape { int r; Circle(int a) : r(a) {} int area() const override { return 3 * r * r; } };
__attribute__((noinline)) int total(const Shape *s) { return s->area() + s->name()[0]; }
int main(int argc, char **) { Rect r(argc, 2); Circle c(argc); return total(&r) + total(&c); }
"#;

fn compile(source: &str, flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    match fd_testkit::cc::compile_c(source, flags) {
        Ok(path) => Some(path),
        Err(error) => {
            // A host without libstdc++ cannot build the C++ fixtures.
            eprintln!("skipped: {error}");
            None
        }
    }
}

fn open(path: &PathBuf) -> Session {
    fd_pipeline::open(path, &Options { jobs: 2, ..Options::default() }).expect("open")
}

fn text_of(session: &Session, sink: &MemorySink, name: &str) -> String {
    let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    sink.text(id).unwrap_or_else(|| panic!("no text for {name}")).to_string()
}

fn body(text: &str) -> &str {
    &text[text.find("*/").expect("a header") + 2..]
}

#[test]
fn constant_loads_fold_and_writable_data_does_not() {
    let Some(path) = compile(C_SOURCE, &["-O2"]) else { return };
    let session = open(&path);
    let mut sink = MemorySink::default();
    let stats = session.run(&RunOptions::default(), &mut sink).expect("run");
    assert_eq!(stats.internal_errors(), 0);
    let half = text_of(&session, &sink, "half");
    assert!(body(&half).contains("0.5"), "a double from .rodata prints as a literal:\n{half}");
    let third = text_of(&session, &sink, "third");
    assert!(body(&third).contains("30"), "{third}");
    let second = text_of(&session, &sink, "second_name");
    assert!(body(&second).contains("\"beta\""), "a pointer slot in .data.rel.ro (RELRO) folds:\n{second}");
    let apply = text_of(&session, &sink, "apply_second");
    assert!(
        body(&apply).contains("thrice(a1)"),
        "the tail call through the constant table is direct:\n{apply}"
    );
    let bump = text_of(&session, &sink, "bump");
    assert!(body(&bump).contains("&counter"), "writable data is read, not folded:\n{bump}");
    assert!(stats.loads_folded >= 4, "{}", stats.loads_folded);
    assert!(half.contains("P5 1 loads from read-only memory folded"), "{half}");
    // Discovery already made `jmp [rip+slot]` direct (a constant, non-writable pointer slot):
    // the fold only gives its target operand the value.

    // The index: the strings, the writable global and who uses them.
    let index = session.data_index().expect("index");
    let names = session.names();
    let user = |index: &DataIndex, va: u64| -> Vec<String> {
        index
            .uses_at(va)
            .map(|x| names.function(fd_pipeline::FuncId::from_u32(x.function)).to_string())
            .collect()
    };
    let beta = index.strings.iter().find(|s| bytes(&session, s.va, s.len) == b"beta").expect("beta");
    assert!(beta.referenced);
    assert_eq!(user(index, beta.va), vec!["second_name"]);
    let format =
        index.strings.iter().find(|s| bytes(&session, s.va, s.len).starts_with(b"%f %d")).expect("format");
    assert_eq!(user(index, format.va), vec!["main"]);
    let counter = session.image().symbols().find(|s| s.name == "counter").expect("counter").va;
    let global = index.global(counter).expect("counter is a global");
    assert!(global.written() && global.read());
    assert_eq!(global.widths, 4);
    assert_eq!(user(index, counter), vec!["bump"]);
}

fn bytes(session: &Session, va: u64, len: u32) -> Vec<u8> {
    session.image().bytes_from(va).map(|b| b[..len as usize].to_vec()).unwrap_or_default()
}

#[test]
fn verify_checks_the_folds() {
    let Some(path) = compile(C_SOURCE, &["-O2"]) else { return };
    let session = open(&path);
    let options = RunOptions {
        func: FuncOptions { verify: Some(VerifyOptions::default()), ..FuncOptions::default() },
        ..RunOptions::default()
    };
    let stats = session.run(&options, &mut MemorySink::default()).expect("run");
    assert_eq!(stats.states[State::Ok as usize], stats.functions, "every function passes the checkers");
    assert!(stats.loads_folded > 0);
}

#[test]
fn the_export_has_the_data_files() {
    let Some(path) = compile(C_SOURCE, &["-O2"]) else { return };
    let session = open(&path);
    let dir = fd_testkit::cc::scratch_dir().join(format!("data-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    session.run(&RunOptions::default(), &mut fd_pipeline::DirSink::new(&dir)).expect("export");
    for (file, header) in [
        ("strings.tsv", "address\tencoding\tlength\treferenced\tsection\ttext\tfunctions"),
        ("globals.tsv", "address\tname\tsection\tsize\twidths\taccess\tfunctions\tdemangled"),
        ("xrefs.tsv", "function\tname\taddress\tkind\twidths\ttarget"),
        (
            "vtables.tsv",
            "table\tclass\tevidence\tslot\tfunction\tname\tinstallers\tclass_raw\tc_name\tclass_id",
        ),
        (
            "classes.tsv",
            "id\tname\tname_source\thierarchy\tbases\ttables\tslots\tsize\tconstructors\tdestructors\tabstract\traw\tc_name",
        ),
        (
            "methods.tsv",
            "class_id\tclass\ttable\toffset\tslot\tfunction\tname\towner\tkind\tstatus\tfolded\ttarget",
        ),
    ] {
        let text = std::fs::read_to_string(dir.join(file)).expect(file);
        assert_eq!(text.lines().next(), Some(header), "{file}");
        // Every row has the header's number of fields.
        let fields = header.split('\t').count();
        for line in text.lines() {
            assert_eq!(line.split('\t').count(), fields, "{file}: {line}");
        }
    }
    let strings = std::fs::read_to_string(dir.join("strings.tsv")).expect("strings");
    assert!(
        strings.lines().any(|l| l.contains("\"%f %d %d %s %d %d\\n\"") && l.ends_with("\tmain")),
        "{strings}"
    );
    let globals_h = std::fs::read_to_string(dir.join("globals.h")).expect("globals.h");
    assert!(globals_h.contains("extern uint32_t counter;"), "{globals_h}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// (address point, class, evidence names, entry function names) of every listed table.
fn tables(session: &Session) -> Vec<(u64, String, Vec<&'static str>, Vec<String>)> {
    let index = session.data_index().expect("index");
    let view = session.view();
    index
        .listed_vtables()
        .map(|t| {
            let class = fd_pipeline::fd_data::vtables::class_name(&view, t.class)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let entries = index
                .vtables
                .entries_of(t)
                .iter()
                .map(|e| match session.names().function_at(Va(e.function)) {
                    Some(name) => name.to_string(),
                    None => format!("{:#x}", e.function),
                })
                .collect();
            (t.va, class, t.evidence.names().collect(), entries)
        })
        .collect()
}

#[test]
fn vtables_with_rtti_and_symbols() {
    let flags = ["-x", "c++", "-O2", "-fno-exceptions", "-Wl,--no-as-needed", "-lstdc++"];
    let Some(path) = compile(CXX_SOURCE, &flags) else { return };
    let session = open(&path);
    let found = tables(&session);
    let classes: Vec<&str> = found.iter().map(|t| t.1.as_str()).collect();
    assert_eq!(classes, vec!["4Rect", "6Circle"], "{found:?}");
    for (va, _, evidence, entries) in &found {
        assert_eq!(evidence, &vec!["symbol", "rtti", "stored"], "{va:#x}");
        assert_eq!(entries.len(), 2);
    }
    assert_eq!(found[0].3, vec!["_ZNK4Rect4areaEv", "_ZNK4Rect4nameEv"]);
    assert_eq!(found[1].3, vec!["_ZNK6Circle4areaEv", "_ZNK5Shape4nameEv"]);
    // The installers are the constructors (inlined into main here).
    let index = session.data_index().expect("index");
    let main = session.select(Selector::Name("main")).expect("main");
    assert!(index.installers(found[0].0).any(|f| f == main.index() as u32));
    // Stripped: the RTTI still names the classes.
    let mut stripped_flags = flags.to_vec();
    stripped_flags.push("-s");
    let Some(path) = compile(CXX_SOURCE, &stripped_flags) else { return };
    let stripped = tables(&open(&path));
    let classes: Vec<(&str, Vec<&str>)> = stripped.iter().map(|t| (t.1.as_str(), t.2.clone())).collect();
    assert_eq!(classes, vec![("4Rect", vec!["rtti", "stored"]), ("6Circle", vec!["rtti", "stored"])]);
}

#[test]
fn vtables_without_rtti() {
    let flags = ["-x", "c++", "-O2", "-fno-exceptions", "-fno-rtti"];
    let Some(path) = compile(CXX_SOURCE, &flags) else { return };
    let session = open(&path);
    let found = tables(&session);
    let shapes: Vec<(String, Vec<&str>, usize)> =
        found.iter().map(|t| (t.1.clone(), t.2.clone(), t.3.len())).collect();
    assert_eq!(
        shapes,
        vec![
            ("4Rect".to_string(), vec!["symbol", "layout", "stored"], 2),
            ("6Circle".to_string(), vec!["symbol", "layout", "stored"], 2)
        ]
    );
    // A virtual function's header says where it is.
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let area = text_of(&session, &sink, "_ZNK4Rect4areaEv");
    // The class is demangled; the C text uses the identifier.
    assert!(area.contains("slot 0 of") && area.contains(" Rect [symbol,layout"), "{area}");
    assert!(area.starts_with("/* Rect::area() const @ ") && area.contains("Rect__area("), "{area}");
    // Stripped and without RTTI nothing shows C++ (the image defines its own
    // `__cxa_pure_virtual`): the layout is no evidence there, the stores are.
    let mut stripped_flags = flags.to_vec();
    stripped_flags.push("-s");
    let Some(path) = compile(CXX_SOURCE, &stripped_flags) else { return };
    let stripped = tables(&open(&path));
    let shapes: Vec<(String, Vec<&str>)> = stripped.iter().map(|t| (t.1.clone(), t.2.clone())).collect();
    assert_eq!(shapes, vec![(String::new(), vec!["stored"]), (String::new(), vec!["stored"])]);
}

#[test]
fn a_c_program_has_no_vtables() {
    let Some(path) = compile(C_SOURCE, &["-O2"]) else { return };
    let session = open(&path);
    assert!(tables(&session).is_empty());
    let index = session.data_index().expect("index");
    assert!(index.vtables.tables.iter().all(|t| !t.evidence.contains(Evidence::LAYOUT)));
    assert!(index.xrefs.iter().all(|x| !x.kinds.is_empty()));
    let _ = RefKinds::READ;
}
