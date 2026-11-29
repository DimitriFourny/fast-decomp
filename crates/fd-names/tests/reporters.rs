//! Reporters and string-derived names of `tests/reporters.cpp`, compiled with the host `c++`
//! (`-O2`, with and without symbols): what the scan, the roles and the rules must say, written
//! out here and checked against the symbols.

use std::path::PathBuf;

use fd_discover::Program;
use fd_image::Image;
use fd_names::strnames::{Callee, Input, Role, Rule, SYSV, StringNames, function_text};

const FIXTURE: &str = include_str!("reporters.cpp");

fn compile(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return None;
    }
    match fd_testkit::cc::compile_cxx(FIXTURE, flags) {
        Ok(path) => Some(path),
        Err(e) => panic!("the fixture does not compile: {e}"),
    }
}

fn build(image: &Image, threads: usize) -> (Program, StringNames) {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("a pool");
    let program =
        pool.install(|| fd_discover::discover(image, &fd_discover::Options::default())).expect("discover");
    let view = fd_data::View::of(image, program.functions().map(|f| f.entry().0));
    let runs = pool.install(|| fd_data::strings::scan(&view));
    let names = pool.install(|| {
        StringNames::build(&Input {
            view: &view,
            runs: &runs,
            program: &program,
            convention: SYSV,
            unique_min_calls: 1,
        })
    });
    (program, names)
}

/// The function with symbol `name`.
fn by_symbol(program: &Program, name: &str) -> fd_discover::FuncId {
    program
        .functions()
        .find(|f| f.name() == Some(name))
        .map(|f| f.id())
        .unwrap_or_else(|| panic!("no {name}"))
}

/// The qualified name the rules give the function with symbol `symbol`.
fn chosen<'a>(program: &Program, names: &'a StringNames, symbol: &str) -> Option<&'a str> {
    let facts = names.of(by_symbol(program, symbol))?;
    let name = facts.name()?;
    function_text(names.text(name.text)).map(|f| f.qualified)
}

#[test]
fn reporters_and_their_roles() {
    let Some(path) = compile(&["-O2"]) else { return };
    let image = Image::open(&path).expect("load");
    let (program, names) = build(&image, 2);
    let callee = |r: &fd_names::strnames::Reporter| match r.callee {
        Callee::Function(f) => program.function(f).name().unwrap_or("").to_string(),
        Callee::Import(_) => "(import)".to_string(),
    };
    let mut found: Vec<(String, [Role; 4])> = names
        .reporters
        .iter()
        .map(|r| (callee(r), [r.roles[0], r.roles[1], r.roles[2], r.roles[3]]))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        found,
        [
            ("check_failed".to_string(), [Role::Message, Role::File, Role::Line, Role::Function]),
            ("report_error".to_string(), [Role::Function, Role::File, Role::Line, Role::Message]),
        ],
        "fprintf, which some calls give a file, is no reporter: most of its calls do not"
    );
}

#[test]
fn names_files_and_lines() {
    let Some(path) = compile(&["-O2"]) else { return };
    let image = Image::open(&path).expect("load");
    let (program, names) = build(&image, 2);
    // One name, carried by no other function.
    assert_eq!(chosen(&program, &names, "_Z12parse_numberPKc"), Some("parse_number"));
    assert_eq!(chosen(&program, &names, "_ZN5Label8set_textEPKc"), Some("set_text"));
    // __PRETTY_FUNCTION__: the qualified name, and the signature kept as written.
    assert_eq!(chosen(&program, &names, "_ZNK6Widget4areaEv"), Some("Widget::area"));
    let area = names.of(by_symbol(&program, "_ZNK6Widget4areaEv")).and_then(|f| f.name()).expect("named");
    assert_eq!(names.text(area.text), "virtual int Widget::area() const");
    // Two `"resize"` of one file, told apart by their lines.
    assert_eq!(chosen(&program, &names, "_ZN6Widget6resizeEii"), Some("resize"));
    assert_eq!(chosen(&program, &names, "_ZN5Label6resizeEii"), Some("resize"));
    // A static helper inlined into two callers names neither; each keeps its own name.
    let first = names.of(by_symbol(&program, "_Z10pick_firstPKiii")).expect("facts");
    assert_eq!(first.rule(), Some(Rule::UniqueAmong));
    assert_eq!(chosen(&program, &names, "_Z10pick_firstPKiii"), Some("pick_first"));
    assert_eq!(chosen(&program, &names, "_Z9pick_lastPKiii"), Some("pick_last"));
    let helper = first.names.iter().find(|n| names.text(n.text) == "clamp_index").expect("the helper");
    assert_eq!(helper.users, 2);
    // A lambda inlined into its function: its name names nothing.
    assert_eq!(chosen(&program, &names, "_Z17count_if_positivePKii"), None);
    // The template's code from a "header" names nothing (inline code), but its file is listed
    // after the implementation file, with its lines.
    let resize = names.of(by_symbol(&program, "_ZN6Widget6resizeEii")).expect("facts");
    let files: Vec<(&str, u32, u32)> =
        resize.files.iter().map(|f| (names.text(f.file), f.first, f.last)).collect();
    assert_eq!(files, [("engine/widget.cpp", 49, 50), ("engine/container.h", 6, 10)]);
    let main = names.of(by_symbol(&program, "main")).expect("facts");
    assert_eq!(main.name(), None);
    assert_eq!(names.text(main.files[0].file), "engine/container.h");
    // Every name the rules give agrees with the symbol.
    let mut d = fd_names::Demangler::new();
    for f in &names.functions {
        let Some(name) = f.name() else { continue };
        let raw = program.function(f.function).name().expect("a symbol");
        let symbol = d.demangle(raw, image.format()).short.to_string();
        let qualified = function_text(names.text(name.text)).expect("a name").qualified;
        assert!(
            symbol == qualified || symbol.ends_with(&format!("::{qualified}")),
            "{qualified} for {symbol}"
        );
    }
}

#[test]
fn stripped_and_threads_give_the_same_facts() {
    let (Some(plain), Some(stripped)) = (compile(&["-O2"]), compile(&["-O2", "-s"])) else { return };
    let image = Image::open(&plain).expect("load");
    let (program, one) = build(&image, 1);
    let (_, four) = build(&image, 4);
    assert_eq!(one.functions, four.functions);
    assert_eq!(one.reporters, four.reporters);
    let stripped_image = Image::open(&stripped).expect("load");
    let (stripped_program, s) = build(&stripped_image, 3);
    let summary = |p: &Program, n: &StringNames| -> Vec<(u64, Option<String>, Vec<String>)> {
        n.functions
            .iter()
            .map(|f| {
                (
                    p.function(f.function).entry().0,
                    f.name().map(|x| n.text(x.text).to_string()),
                    f.files.iter().map(|l| format!("{}:{}-{}", n.text(l.file), l.first, l.last)).collect(),
                )
            })
            .collect()
    };
    assert_eq!(summary(&program, &one), summary(&stripped_program, &s));
    assert_eq!(s.stats.functions_named, one.stats.functions_named);
}

/// `tests/fixtures/reporters_pe.c` built for Windows (the command is in the source): a reporter
/// whose function name is a stack argument, calls that share one `call` the failing paths jump
/// to, and the CRT's `_wassert` with UTF-16 strings.
#[test]
fn win64_stack_arguments_shared_calls_and_wide_strings() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reporters_pe.exe");
    let image = Image::open(&path).expect("load");
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().expect("a pool");
    let program =
        pool.install(|| fd_discover::discover(&image, &fd_discover::Options::default())).expect("discover");
    let view = fd_data::View::of(&image, program.functions().map(|f| f.entry().0));
    let runs = pool.install(|| fd_data::strings::scan(&view));
    let input = Input {
        view: &view,
        runs: &runs,
        program: &program,
        convention: fd_names::strnames::WIN64,
        unique_min_calls: 1,
    };
    let names = pool.install(|| StringNames::build(&input));
    // (import name, file, line, function positions).
    type Roles = (Option<String>, usize, Option<usize>, Option<usize>);
    let mut reporters: Vec<Roles> = names
        .reporters
        .iter()
        .map(|r| {
            let callee = match r.callee {
                Callee::Import(i) => image.import_by_index(i).map(|i| i.name.to_string()),
                Callee::Function(_) => None,
            };
            (callee, r.file, r.line, r.function)
        })
        .collect();
    reporters.sort();
    // `log_failure(level, code, file, line, flags, function, message)`; `_wassert(msg, file, line)`.
    assert_eq!(reporters, [(None, 2, Some(3), Some(5)), (Some("_wassert".to_string()), 1, Some(2), None)]);
    let mut named: Vec<&str> =
        names.functions.iter().filter_map(|f| f.name()).map(|n| names.text(n.text)).collect();
    named.sort_unstable();
    assert_eq!(named, ["checked_div", "clamp_value", "parse_digit", "table_sum"]);
    // `table_get` asserts only: a file and lines, no name.
    let lines: Vec<(&str, u32, u32)> = names
        .functions
        .iter()
        .filter(|f| f.name().is_none())
        .flat_map(|f| f.files.iter().map(|l| (names.text(l.file), l.first, l.last)))
        .collect();
    assert_eq!(lines, [("reporters_pe.c", 40, 41)]);
    // The shared call of `parse_digit`'s two failures is two sites, with their lines.
    let parse =
        names.functions.iter().find(|f| f.name().is_some_and(|n| names.text(n.text) == "parse_digit"));
    let parse = parse.expect("parse_digit");
    assert_eq!((parse.sites, parse.files[0].first, parse.files[0].last), (2, 28, 29));
}

/// Mutants of the Win64 fixture (bytes of the file replaced at random, 300 mutants of 64 bytes
/// each): the scan and the rules never panic.
#[test]
fn mutants_do_not_panic() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reporters_pe.exe");
    let bytes = std::fs::read(&path).expect("read");
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().expect("a pool");
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut built = 0;
    for _ in 0..300 {
        let mut copy = bytes.clone();
        // Past the headers, so that most mutants still load.
        for _ in 0..64 {
            let at = 0x400 + (next() as usize) % (copy.len() - 0x400);
            copy[at] = next() as u8;
        }
        let Ok(image) = Image::parse(copy) else { continue };
        let Ok(program) = pool.install(|| fd_discover::discover(&image, &fd_discover::Options::default()))
        else {
            continue;
        };
        let view = fd_data::View::of(&image, program.functions().map(|f| f.entry().0));
        let runs = pool.install(|| fd_data::strings::scan(&view));
        let input = Input {
            view: &view,
            runs: &runs,
            program: &program,
            convention: fd_names::strnames::WIN64,
            unique_min_calls: 1,
        };
        let names = pool.install(|| StringNames::build(&input));
        built += 1;
        assert!(names.functions.windows(2).all(|w| w[0].function < w[1].function));
    }
    assert!(built > 100, "{built} mutants built");
}
