//! Names and source files from reporter calls in the pipeline (`docs/internals/NAMES.md`, "Names from
//! strings"): fd-names' C++ fixture compiled stripped, so that only its strings and its vtables
//! name its functions.

use std::path::PathBuf;

use fd_pipeline::{DirSink, MemorySink, NameSource, Options, RunOptions, Selector, Session};

const FIXTURE: &str = include_str!("../../fd-names/tests/reporters.cpp");

fn compile(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return None;
    }
    Some(fd_testkit::cc::compile_cxx(FIXTURE, flags).expect("the fixture compiles"))
}

fn open(path: &PathBuf, jobs: usize) -> Session {
    fd_pipeline::open(path, &Options { jobs, ..Options::default() }).expect("open")
}

fn text_of(session: &Session, sink: &MemorySink, name: &str) -> String {
    let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    sink.text(id).unwrap_or_else(|| panic!("no text for {name}")).to_string()
}

#[test]
fn string_names_in_the_text() {
    let Some(path) = compile(&["-O2", "-s"]) else { return };
    let session = open(&path, 2);
    let names = session.names();
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    // A virtual method: the string gives the method, the vtable the class.
    for (name, ident) in [("Widget::resize", "Widget__resize"), ("Label::resize", "Label__resize")] {
        let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let n = names.function_name(id);
        assert_eq!(n.source, Some(NameSource::String));
        assert_eq!(n.forms.map(|f| f.ident), Some(ident));
        let text = sink.text(id).expect("text");
        assert!(text.contains(&format!(" * name: {name} (string, likely); C name {ident}\n")), "{text}");
        assert!(text.contains("; class "), "{text}");
    }
    // `__PRETTY_FUNCTION__` gives the class itself, and the signature is shown.
    let area = text_of(&session, &sink, "Widget::area");
    assert!(area.contains(" * source (likely, from 2 reporter calls): engine/widget.cpp:57-58\n"), "{area}");
    assert!(area.contains(" * signature (string, likely): virtual int Widget::area() const\n"), "{area}");
    // A plain function, selected by its new name; its callers print it.
    let pick = text_of(&session, &sink, "pick_first");
    assert!(
        pick.contains(" * name from strings (likely, unique-among): \"pick_first\" in engine/widget.cpp:"),
        "{pick}"
    );
    assert!(
        pick.contains(
            " * also contains code of (likely, inlined): clamp_index (engine/widget.cpp:82, in 2 functions)\n"
        ),
        "{pick}"
    );
    let main_like: Vec<String> = session
        .functions()
        .filter_map(|f| sink.text(f.id))
        .filter(|t| t.contains("pick_first(") && t.contains("pick_last("))
        .map(str::to_string)
        .collect();
    assert!(!main_like.is_empty(), "a caller prints the new names");
    // The template's function: a file from the header, no name.
    let push = session
        .functions()
        .filter(|f| matches!(f.name, fd_pipeline::FuncName::Sub(_)))
        .filter_map(|f| sink.text(f.id))
        .find(|t| t.contains(" * contains code of (likely; no name: none is this function's alone): push (engine/container.h"));
    assert!(push.is_some(), "the template's out-of-line copy");
    // Selection by source file.
    let from_widget = fd_pipeline::functions_from_source(&session, "WIDGET.cpp");
    assert!(from_widget.len() >= 8, "{from_widget:?}");
    let area_id = session.select(Selector::Name("Widget::area")).expect("area");
    assert!(from_widget.contains(&area_id));
    assert_eq!(fd_pipeline::source_of(&session, area_id).as_deref(), Some("engine/widget.cpp:57-58"));
    // The reporters' report.
    let mut report = String::new();
    fd_pipeline::write_reporters(&session, &mut report);
    assert!(report.contains("\t1\t2\t0\t0:function(0/0/"), "{report}");
    assert!(report.contains("\t1\t2\t3\t0:message(0/0/"), "{report}");
}

#[test]
fn index_columns_and_threads() {
    let Some(path) = compile(&["-O2", "-s"]) else { return };
    let dir = fd_testkit::cc::scratch_dir().join(format!("strnames-index-{}", std::process::id()));
    let mut indexes = Vec::new();
    for jobs in [1, 3] {
        let _ = std::fs::remove_dir_all(&dir);
        let session = open(&path, jobs);
        let mut sink = DirSink::new(&dir);
        session.run(&RunOptions::default(), &mut sink).expect("run");
        indexes.push(std::fs::read_to_string(dir.join("index.tsv")).expect("index"));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(indexes[0], indexes[1]);
    let index = &indexes[0];
    assert!(index.starts_with(
        "address\tsize\tname\tstate\tfile\tc_name\tdemangled\tshort\tsource\tsource_file\tsource_lines\tother_files\n"
    ));
    let resize = index.lines().find(|l| l.contains("\tWidget__resize\t")).expect("Widget::resize");
    assert!(resize.ends_with("\tstring\tengine/widget.cpp\t49-50\tengine/container.h:6-10"), "{resize}");
    let plain = index.lines().find(|l| l.contains("\t_init\t") || l.ends_with("\t-\t-\t-"));
    assert!(plain.is_some());
}

const TABLE: &str = r#"
#include <stdio.h>
typedef int (*handler)(int);
struct reg { const char *name; handler fn; };
static int __attribute__((noinline)) do_print(int x) { printf("p%d\n", x); return x; }
static int __attribute__((noinline)) do_pairs(int x) { printf("a%d\n", x * 3); return x + 1; }
static int __attribute__((noinline)) do_next(int x) { printf("n%d\n", x * 7); return x + 2; }
static int __attribute__((noinline)) do_close(int x) { printf("c%d\n", x * 9); return x + 3; }
static int __attribute__((noinline)) file_close(int x) { printf("f%d\n", x * 11); return x + 4; }
static const struct reg base[] = { {"print", do_print}, {"pairs", do_pairs}, {"next", do_next}, {"close", do_close}, {0, 0} };
static const struct reg file[] = { {"close", file_close}, {"next2", do_next}, {"print2", do_print}, {0, 0} };
int main(int argc, char **argv) {
    int r = 0;
    for (const struct reg *t = argc > 1 ? file : base; t->name; t++) r += t->fn(argc);
    return r;
}
"#;

#[test]
fn registration_tables_name_functions() {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return;
    }
    let path = fd_testkit::cc::compile_c(TABLE, &["-O2", "-s"]).expect("compile");
    let session = open(&path, 2);
    let names = session.names();
    let mut by_source: Vec<(String, String)> = session
        .functions()
        .filter(|f| names.function_name(f.id).source == Some(NameSource::Table))
        .map(|f| (f.name.to_string(), names.function_name(f.id).forms.map_or("", |n| n.ident).to_string()))
        .collect();
    by_source.sort();
    // `close` is registered for two functions, `do_next` and `do_print` under two names each:
    // only `pairs` names its function alone.
    assert_eq!(by_source, [("pairs".to_string(), "pairs".to_string())]);
    let id = session.select(Selector::Name("pairs")).expect("pairs");
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = sink.text(id).expect("text");
    assert!(text.contains(" * name: pairs (registration table, likely)\n"), "{text}");
    assert!(text.contains(" * registered (likely) as \"pairs\" in the table at 0x"), "{text}");
    let print = session.functions().find(|f| {
        sink.text(f.id).is_some_and(|t| {
            t.contains(" * registered (likely) as \"")
                && t.contains("\"print\" in the table at 0x")
                && t.contains("\"print2\" in the table at 0x")
        })
    });
    assert!(print.is_some(), "a function registered under two names lists both");
}

const NO_RTTI: &str = r#"
#include <cstdio>
extern "C" __attribute__((noinline)) void report(const char *f, const char *file, int line) { std::printf("%s %s %d\n", f, file, line); }
#define CHECK(c) do { if (__builtin_expect(!(c), 0)) report(__PRETTY_FUNCTION__, __FILE__, __LINE__); } while (0)
struct Engine {
    int speed = 0;
    virtual ~Engine() {}
    virtual int start(int x);
    virtual int stop(int x);
    virtual int brake(int x);
    virtual int shift(int x);
    virtual int honk(int x);
};
__attribute__((noinline)) int Engine::start(int x) { CHECK(x > 0); CHECK(x < 100); speed = x; return speed; }
__attribute__((noinline)) int Engine::stop(int x) { CHECK(x >= 0); speed = 0; return x; }
__attribute__((noinline)) int Engine::brake(int x) { CHECK(x != 3); speed -= x; return speed; }
__attribute__((noinline)) int Engine::shift(int x) { CHECK(x != 5); speed *= x; return speed; }
__attribute__((noinline)) int Engine::honk(int x) { CHECK(x != 7); return speed + x; }
int main(int argc, char **) {
    Engine *e = new Engine;
    int r = e->start(argc) + e->stop(argc) + e->brake(argc) + e->shift(argc) + e->honk(argc);
    delete e;
    return r;
}
"#;

/// Without RTTI the class model names its classes `class_<hex>`: an unqualified method name is
/// not combined with such a class, and `__PRETTY_FUNCTION__`s name the class (a hint).
#[test]
fn synthetic_classes_and_their_hints() {
    let Some(path) = compile(&["-O2", "-s", "-fno-rtti"]) else { return };
    let session = open(&path, 2);
    let names = session.names();
    let resize: Vec<String> = session
        .functions()
        .filter(|f| names.function_name(f.id).source == Some(NameSource::String))
        .map(|f| f.name.to_string())
        .filter(|n| n.ends_with("resize"))
        .collect();
    assert_eq!(resize, ["resize", "resize"], "no class_<hex>::resize");
    let path = fd_testkit::cc::compile_cxx(NO_RTTI, &["-O2", "-s", "-fno-rtti"]).expect("compile");
    let session = open(&path, 2);
    let hints = session.class_hints();
    assert_eq!(hints.len(), 1, "{hints:?}");
    assert_eq!((hints[0].1.as_str(), hints[0].2, hints[0].3), ("Engine", 5, 5));
    let start = session.select(Selector::Name("Engine::start")).expect("Engine::start");
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = sink.text(start).expect("text");
    assert!(
        text.contains(" * class hint (strings, likely): class_")
            && text.contains(" is Engine (5 of 5 methods' strings)\n"),
        "{text}"
    );
    let mut report = String::new();
    fd_pipeline::write_reporters(&session, &mut report);
    assert!(report.contains("# synthetic classes named by their methods' strings (likely): 1\n"), "{report}");
}
