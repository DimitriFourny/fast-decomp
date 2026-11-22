//! Names and source files from reporter calls in the pipeline (`docs/NAMES.md`, "Names from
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
