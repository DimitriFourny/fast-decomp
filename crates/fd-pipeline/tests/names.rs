//! Names in the pipeline: demangled C++ names in headers, identifiers in the text, selection by
//! any form, functions of two files with one name, names and parameters from DWARF.

use std::path::PathBuf;
use std::process::Command;

use fd_pipeline::{MemorySink, NameSource, Options, RunOptions, SelectError, Selector, Session};

const CXX: &str = r#"
#include <cstdio>
struct Shape { virtual double area() const = 0; virtual ~Shape() {} };
struct Rect : Shape {
    double w, h;
    Rect(double a, double b) : w(a), h(b) {}
    double area() const override { return w * h; }
    double area(double scale) const { return w * h * scale; }
};
namespace geo { __attribute__((noinline)) double twice(const Shape &s) { return 2 * s.area(); } }
int main(int argc, char **) {
    Rect r(argc, 2);
    std::printf("%f %f\n", geo::twice(r), r.area(3.0));
    return 0;
}
"#;

const FIRST: &str = r#"
static int __attribute__((noinline)) helper(int x) { return x * 3; }
int first(int x) { return helper(x) + 1; }
int second(int x);
int main(int argc, char **argv) { return first(argc) + second(argc); }
"#;

const SECOND: &str = r#"
static int __attribute__((noinline)) helper(int x) { return x * 5; }
int second(int x) { return helper(x) - 1; }
"#;

fn compile(source: &str, flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    match fd_testkit::cc::compile_c(source, flags) {
        Ok(path) => Some(path),
        Err(error) => {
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

#[test]
fn cpp_names_in_headers_and_text() {
    let flags = ["-x", "c++", "-O2", "-fno-exceptions", "-Wl,--no-as-needed", "-lstdc++"];
    let Some(path) = compile(CXX, &flags) else { return };
    let session = open(&path);
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    // Every form selects the function: raw, demangled, short, identifier.
    let id = session.select(Selector::Name("_ZN3geo5twiceERK5Shape")).expect("raw");
    for name in ["geo::twice(Shape const&)", "geo::twice", "geo__twice"] {
        assert_eq!(session.select(Selector::Name(name)), Ok(id), "{name}");
    }
    let names = session.names().function_name(id);
    let forms = names.forms.expect("a name");
    assert_eq!(
        (forms.full, forms.short, forms.ident),
        ("geo::twice(Shape const&)", "geo::twice", "geo__twice")
    );
    assert_eq!(names.source, Some(NameSource::Symbol));
    let twice = text_of(&session, &sink, "geo::twice");
    assert!(twice.starts_with("/* geo::twice(Shape const&) @ 0x"), "{twice}");
    assert!(twice.contains(" * name: _ZN3geo5twiceERK5Shape (symbol); C name geo__twice\n"), "{twice}");
    assert!(twice.contains("geo__twice("), "{twice}");
    let body = &twice[twice.find("*/").expect("a header")..];
    assert!(!body.contains("_ZN3geo"), "the C text uses the identifier:\n{twice}");
    // Overloads: when both are in the image, the short name is ambiguous and the identifiers
    // carry the parameters; alone, an overload keeps the bare identifier.
    let both = matches!(session.select(Selector::Name("Rect::area")), Err(SelectError::Ambiguous(_)));
    let id = session.select(Selector::Name("Rect::area() const")).expect("the virtual one exists");
    let forms = session.names().function_name(id).forms.expect("a name");
    assert_eq!(forms.ident, if both { "Rect__area_void_const" } else { "Rect__area" });
    // The vtable is named after the demangled class in the text of main (the constructor is
    // inlined there).
    let main = text_of(&session, &sink, "main");
    assert!(main.contains("&vtable_Rect"), "{main}");
}

#[test]
fn functions_of_two_files_with_one_name() {
    let dir = fd_testkit::cc::scratch_dir().join(format!("names-second-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let second = dir.join("second.c");
    std::fs::write(&second, SECOND).expect("write");
    let second = second.to_string_lossy().into_owned();
    let Some(path) = compile(FIRST, &["-O1", &second]) else { return };
    let _ = std::fs::remove_dir_all(&dir);
    let session = open(&path);
    let helpers: Vec<_> = session.functions().filter(|f| f.name.to_string() == "helper").collect();
    assert_eq!(helpers.len(), 2, "two static helpers");
    // By address: the first keeps the identifier, the second is numbered.
    let idents: Vec<&str> =
        helpers.iter().map(|f| session.names().function_name(f.id).forms.expect("named").ident).collect();
    assert_eq!(idents, ["helper", "helper_2"]);
    assert!(
        matches!(session.select(Selector::Name("helper")), Err(SelectError::Ambiguous(ids)) if ids.len() == 2)
    );
    assert_eq!(session.select(Selector::Name("helper_2")), Ok(helpers[1].id));
    // Each caller calls its own, by its identifier.
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    for caller in ["first", "second"] {
        let id = session.select(Selector::Name(caller)).expect("caller");
        let callee = session
            .program()
            .callees(id)
            .iter()
            .map(|e| e.function())
            .find(|&c| helpers.iter().any(|h| h.id == c));
        let callee = callee.expect("calls a helper");
        let ident = session.names().function_name(callee).forms.expect("named").ident;
        let text = text_of(&session, &sink, caller);
        assert!(text.contains(&format!("{ident}(")), "{text}");
    }
}

#[test]
fn names_and_parameters_from_dwarf() {
    let source = "static int __attribute__((noinline)) scale(int value, int factor) { return value * factor; }\n\
                  int main(int argc, char **argv) { return scale(argc, 7) + (argv[0] != 0); }\n";
    let Some(path) = compile(source, &["-g", "-O1"]) else { return };
    // Without the symbol table, the names come from DWARF.
    let stripped = path.with_extension("stripped");
    let status = Command::new("objcopy").arg("--strip-symbol=scale").arg(&path).arg(&stripped).status();
    let session = open(&path);
    let scale = session.select(Selector::Name("scale")).expect("scale");
    assert_eq!(session.param_name(scale, 0), Some("value"));
    assert_eq!(session.param_name(scale, 1), Some("factor"));
    assert_eq!(session.param_name(scale, 2), None);
    // By argument register: System V's first and second integer registers.
    let abi = session.abi();
    assert_eq!(session.param_name_in(scale, abi.int_args[0]), Some("value"));
    assert_eq!(session.param_name_in(scale, abi.int_args[1]), Some("factor"));
    assert_eq!(session.param_name_in(scale, abi.vec_args[0]), None);
    assert_eq!(session.names().function_name(scale).source, Some(NameSource::Symbol));
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("skipped the stripped part: no objcopy");
        return;
    }
    let session = open(&stripped);
    let scale = session.select(Selector::Name("scale")).expect("scale from DWARF");
    assert_eq!(session.names().function_name(scale).source, Some(NameSource::Dwarf));
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = text_of(&session, &sink, "scale");
    assert!(text.contains(" * name: scale (dwarf)\n"), "{text}");
    assert!(text.contains(" * debug info (dwarf): int scale(int value, int factor)\n"), "{text}");
    // The parameters carry their debug names in the C text.
    assert!(
        text.contains("scale(uint32_t value, uint32_t factor)")
            || text.contains("scale(int32_t value, int32_t factor)"),
        "{text}"
    );
    let _ = std::fs::remove_file(&stripped);
}

/// A debug name that is one of the emitter's own (`v1`, a register) goes through the spelling
/// rules of every name: it gets a trailing `_`.
#[test]
fn debug_parameter_names_follow_the_spelling_rules() {
    let source = "__attribute__((noinline)) long add2(long v1, long rdx) { return v1 * 3 + rdx; }\n\
                  int main(int argc, char **argv) { return (int)add2(argc, (long)argv[0][0]); }\n";
    let Some(path) = compile(source, &["-g", "-O1"]) else { return };
    let session = open(&path);
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let text = text_of(&session, &sink, "add2");
    assert!(text.contains("add2(uint64_t v1_, uint64_t rdx_)"), "{text}");
}

#[test]
fn ignoring_debug_information() {
    let Some(path) = compile("int main(void) { return 0; }\n", &["-g", "-O1"]) else { return };
    let with = open(&path);
    assert!(with.debug_info().is_some());
    let without = fd_pipeline::open(&path, &Options { no_debug: true, ..Options::default() }).expect("open");
    assert!(without.debug_info().is_none());
    // A PDB belongs to a PE image.
    let pdb = Options { pdb: Some(path.clone()), ..Options::default() };
    assert!(matches!(fd_pipeline::open(&path, &pdb), Err(fd_pipeline::Error::Debug(_))));
}
