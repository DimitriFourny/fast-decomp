//! The driver on a small ELF fixture compiled by the host cc: scheduling, determinism across
//! thread counts, sinks, verify mode, names, cut-off.

use std::collections::BTreeSet;
use std::path::PathBuf;

use fd_pipeline::{
    DirSink, FileSink, FuncId, FuncOptions, MemorySink, Options, RunOptions, Schedule, Selector, Session,
    State, VerifyOptions,
};

fn fixture(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    Some(fd_testkit::cc::compile_c(include_str!("fixture.c"), flags).expect("compile the fixture"))
}

fn open(path: &PathBuf, jobs: usize) -> Session {
    fd_pipeline::open(path, &Options { jobs, ..Options::default() }).expect("open")
}

fn id(session: &Session, name: &str) -> FuncId {
    session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

fn run_text(session: &Session, options: &RunOptions) -> (String, fd_pipeline::RunStats) {
    let mut sink = MemorySink::default();
    let stats = session.run(options, &mut sink).expect("run");
    (sink.concatenated(), stats)
}

#[test]
fn the_fixture_functions_are_found() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 2);
    for name in
        ["main", "fact", "is_even", "is_odd", "ring_a", "classify", "checksum", "die", "apply", "sum_matrix"]
    {
        id(&session, name);
    }
    assert!(session.flags(id(&session, "die")).any(|f| f == "noreturn"));
    let abort = session.functions().find(|f| f.name.to_string() == "abort").expect("the abort stub");
    assert!(session.flags(abort.id).any(|f| f == "import-thunk"));
}

/// Every callee outside a function's component is in a component numbered (hence scheduled)
/// earlier, and the members of a component reach each other.
fn check_schedule(session: &Session, schedule: &Schedule) {
    let program = session.program();
    for f in program.functions() {
        let Some(c) = schedule.component_of(f.id()) else { continue };
        for edge in program.callees(f.id()) {
            let d = schedule.component_of(edge.function()).expect("the schedule is callee-closed");
            assert!(
                d <= c,
                "{} calls {} of a later component",
                f.entry(),
                program.function(edge.function()).entry()
            );
        }
    }
    for c in 0..schedule.num_components() as u32 {
        let members = schedule.members(c);
        assert!(members.windows(2).all(|w| w[0] < w[1]), "members in address order");
        if members.len() < 2 {
            continue;
        }
        let set: BTreeSet<FuncId> = members.iter().copied().collect();
        // From the first member every member is reachable inside the component, and back.
        let mut seen = BTreeSet::from([members[0]]);
        let mut stack = vec![members[0]];
        while let Some(f) = stack.pop() {
            for edge in program.callees(f) {
                let g = edge.function();
                if set.contains(&g) && seen.insert(g) {
                    stack.push(g);
                }
            }
        }
        assert_eq!(seen, set, "component {c} is not strongly connected");
    }
}

#[test]
fn cycles_form_one_component_and_callees_come_first() {
    for flags in [["-O0"], ["-O2"]] {
        let Some(path) = fixture(&flags) else { return };
        let session = open(&path, 2);
        let schedule = Schedule::all(session.program());
        assert_eq!(schedule.num_functions(), session.program().num_functions());
        check_schedule(&session, &schedule);
        let component = |name| schedule.component_of(id(&session, name)).expect("scheduled");
        assert_eq!(component("is_even"), component("is_odd"), "{flags:?}");
        assert_eq!(component("ring_a"), component("ring_b"), "{flags:?}");
        assert_eq!(component("ring_b"), component("ring_c"), "{flags:?}");
        assert_ne!(component("ring_a"), component("is_even"));
        assert!(component("classify") < component("main") && component("apply") < component("main"));
        // The closure of `apply` is `apply` and what it calls, no more.
        let closure = Schedule::closure(session.program(), &[id(&session, "apply")]);
        check_schedule(&session, &closure);
        assert!(closure.component_of(id(&session, "main")).is_none());
        assert!(closure.component_of(id(&session, "apply")).is_some());
    }
}

#[test]
fn output_is_identical_for_any_thread_count() {
    for flags in [["-O0"], ["-O2"]] {
        let Some(path) = fixture(&flags) else { return };
        let mut reference: Option<(String, u64)> = None;
        for jobs in [1, 2, 6] {
            let session = open(&path, jobs);
            assert_eq!(session.threads(), jobs);
            let (text, stats) = run_text(&session, &RunOptions::default());
            assert_eq!(stats.functions as usize, session.program().num_functions());
            assert_eq!(stats.internal_errors(), 0);
            assert_eq!(stats.summaries_missing, 0, "a function ran before its callees");
            assert!(stats.summaries_seen > 0);
            match &reference {
                None => reference = Some((text, stats.machine_insts)),
                Some((first, insts)) => {
                    assert!(*first == text, "{flags:?}: output with {jobs} threads differs from 1 thread");
                    assert_eq!(*insts, stats.machine_insts);
                }
            }
        }
    }
}

/// A single function's text is the whole run's, return demand aside (it needs every caller).
#[test]
fn decompile_one_gives_the_text_of_the_whole_run() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 3);
    let mut sink = MemorySink::default();
    session.run(&RunOptions { no_demand: true, ..RunOptions::default() }, &mut sink).expect("run");
    let mut worker = session.new_worker();
    for (id, text) in sink.texts() {
        let output = session.decompile_one(id, &mut worker, &FuncOptions::default());
        assert_eq!(output.state, State::Ok);
        assert_eq!(output.text, text, "{}", session.program().function(id).entry());
    }
}

#[test]
fn the_text_has_a_header_and_the_c_function() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 2);
    let mut worker = session.new_worker();
    let main = id(&session, "main");
    let output = session.decompile_one(main, &mut worker, &FuncOptions::default());
    let text = output.text.to_string();
    assert!(text.starts_with("/* main @ "), "{text}");
    assert!(text.contains(" printf (import)"), "{text}");
    assert!(text.contains(" fact\n"), "{text}");
    // The header comment is closed exactly once, at its end; the C function follows.
    let (header, body) = text.split_once("\n */\n").expect("the header");
    assert!(!header.contains("*/"), "{header}");
    // The structures the function uses are declared before it (TYPES.md).
    let body = match body.rfind("\");\n\n// 0x") {
        Some(at) => &body[at + 5..],
        None => body,
    };
    assert!(body.starts_with("// 0x") && body.contains(" main("), "{body}");
    assert!(body.contains("printf(") && body.contains("fact(") && body.contains("return "), "{body}");
    assert!(body.contains("\"hello pipeline fixture\""), "the string literal: {body}");
    assert!(body.ends_with("}\n"), "{body}");
    assert!(!body.contains("; // 0x"), "addresses are off by default");
    let with = FuncOptions { text: fd_pipeline::TextOptions { addresses: true }, ..FuncOptions::default() };
    assert!(session.decompile_one(main, &mut worker, &with).text.contains("; // 0x"));
}

#[test]
fn verify_mode_passes_and_changes_nothing() {
    for flags in [["-O0"], ["-O2"]] {
        let Some(path) = fixture(&flags) else { return };
        let session = open(&path, 2);
        let (plain, _) = run_text(&session, &RunOptions::default());
        let verify = RunOptions {
            func: FuncOptions {
                verify: Some(VerifyOptions { equiv_runs: 8, ..VerifyOptions::default() }),
                ..Default::default()
            },
            ..Default::default()
        };
        let (checked, stats) = run_text(&session, &verify);
        assert_eq!(stats.verify_failures(), 0);
        assert_eq!(stats.internal_errors(), 0);
        assert!(stats.stage_nanos[fd_pipeline::Stage::Verify as usize] > 0);
        assert!(plain == checked, "verify mode changed the output");
    }
}

#[test]
fn a_selection_outputs_only_the_selected_functions() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 2);
    let wanted = vec![id(&session, "checksum"), id(&session, "main")];
    let mut sink = MemorySink::default();
    let stats = session
        .run(&RunOptions { select: Some(wanted.clone()), ..Default::default() }, &mut sink)
        .expect("run");
    assert_eq!(stats.functions, 2);
    let got: Vec<FuncId> = sink.texts().map(|(id, _)| id).collect();
    let mut expected = wanted;
    expected.sort();
    assert_eq!(got, expected);
}

#[test]
fn the_size_cutoff_is_explicit() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session =
        fd_pipeline::open(&path, &Options { jobs: 1, max_function_insts: Some(3), ..Options::default() })
            .expect("open");
    let (text, stats) = run_text(&session, &RunOptions::default());
    assert!(stats.states[State::SizeCutoff as usize] > 0);
    assert!(stats.states[State::Ok as usize] > 0, "small stubs stay under the cut-off");
    assert!(text.contains("state size-cutoff"));
    assert!(text.contains("size-cutoff"));
    assert!(text.contains("more than the cut-off of 3"));
}

fn scratch(name: &str) -> PathBuf {
    let dir = fd_testkit::cc::scratch_dir().join("fd-pipeline").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_directory_sink_writes_one_file_per_function_and_the_indexes() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 4);
    let dir = scratch("dir-sink");
    let stats = session.run(&RunOptions::default(), &mut DirSink::new(&dir)).expect("export");
    let index = std::fs::read_to_string(dir.join("index.tsv")).expect("index.tsv");
    let rows: Vec<&str> = index.lines().collect();
    assert_eq!(
        rows[0],
        "address\tsize\tname\tstate\tfile\tc_name\tdemangled\tshort\tsource\tsource_file\tsource_lines\tother_files"
    );
    assert_eq!(rows.len() - 1, session.program().num_functions());
    let mut total = 0;
    let mut last = 0u64;
    for row in &rows[1..] {
        let fields: Vec<&str> = row.split('\t').collect();
        assert_eq!(fields.len(), 12, "{row}");
        let address = u64::from_str_radix(fields[0].trim_start_matches("0x"), 16).expect("address");
        assert!(address > last || last == 0, "rows in address order");
        last = address;
        assert_eq!(fields[3], "ok");
        let text = std::fs::read_to_string(dir.join(fields[4])).expect("function file");
        // The title shows the demangled name (a C program's names are their own).
        assert!(text.starts_with(&format!("/* {} @ {}", fields[6], fields[0])), "{}", fields[4]);
        if fields[6] != "-" {
            assert_eq!(fields[2], fields[6], "{row}");
        }
        total += text.len() as u64;
    }
    // The data index's files and `types.h` count as output too.
    for file in
        ["strings.tsv", "globals.tsv", "xrefs.tsv", "vtables.tsv", "classes.tsv", "methods.tsv", "globals.h"]
    {
        total += std::fs::metadata(dir.join(file)).expect(file).len();
    }
    total += std::fs::metadata(dir.join(fd_pipeline::TYPES_FILE)).map_or(0, |m| m.len());
    assert_eq!(total, stats.output_bytes);
    assert!(dir.join(fd_pipeline::PRELUDE_FILE).is_file());
    let diagnostics = std::fs::read_to_string(dir.join("diagnostics.tsv")).expect("diagnostics.tsv");
    assert!(diagnostics.starts_with("function\taddress\tseverity\tcode\tmessage\n"));
}

#[test]
fn the_single_file_sink_writes_every_function_in_address_order() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 4);
    let dir = scratch("file-sink");
    let file = dir.join("out.c");
    session.run(&RunOptions::default(), &mut FileSink::new(&file)).expect("export");
    let text = std::fs::read_to_string(&file).expect("out.c");
    let mut memory = MemorySink::like_single_file();
    session.run(&RunOptions::default(), &mut memory).expect("run");
    // The file is a header line, the includes of the prelude and of the globals, the structure
    // declarations, then each function's text followed by an empty line.
    let mut expected = memory.declarations().to_string();
    expected.extend(memory.texts().map(|(_, t)| format!("{t}\n")));
    let includes = "*/\n#include \"fd_prelude.h\"\n#include \"globals.h\"\n\n";
    let body = text.split_once(includes).map(|(_, rest)| rest).expect("file header");
    assert!(body == expected, "the single file is not the functions in address order");
    let prelude = std::fs::read_to_string(dir.join(fd_pipeline::PRELUDE_FILE)).expect("the prelude");
    assert!(prelude.contains("#ifndef FD_PRELUDE_H"));
    let globals = std::fs::read_to_string(dir.join(fd_pipeline::GLOBALS_FILE)).expect("globals.h");
    assert!(globals.contains("extern "), "{globals}");
    let files = std::fs::read_dir(&dir).expect("dir").count();
    assert_eq!(files, 3, "the output, the prelude and globals.h; the spool files are removed");
}

#[test]
fn names_resolve_functions_imports_and_string_literals() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 2);
    let names = session.names();
    let image = session.image();
    let needle = b"hello pipeline fixture\0";
    let offset = image.data().windows(needle.len()).position(|w| w == needle).expect("the literal") as u64;
    let va = image.file_offset_to_va(offset).expect("mapped");
    assert_eq!(names.string_literal(fd_pipeline::Va(va)), Some(&needle[..needle.len() - 1]));
    // In the middle it is still a string (a suffix), but not past its end.
    assert!(names.string_literal(fd_pipeline::Va(va + 6)).is_some());
    assert_eq!(names.string_literal(fd_pipeline::Va(va + needle.len() as u64 - 3)), None, "too short");
    assert_eq!(names.data(fd_pipeline::Va(va)), Some("banner"));
    let main = id(&session, "main");
    assert_eq!(
        names.function_at(session.program().function(main).entry()).map(|n| n.to_string()),
        Some("main".into())
    );
    let printf_sites = session
        .program()
        .function(main)
        .call_sites()
        .filter(|&(site, _)| names.import_at(site).is_some_and(|i| i.name == "printf"))
        .count();
    assert!(printf_sites >= 1);
}

#[test]
fn selection_by_address_and_ambiguity() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 1);
    let fact = id(&session, "fact");
    let entry = session.program().function(fact).entry();
    assert_eq!(session.select(Selector::Address(entry)), Ok(fact));
    assert_eq!(
        session.select(Selector::Address(fd_pipeline::Va(entry.0 + 1))),
        Ok(fact),
        "inside the function"
    );
    assert_eq!(session.select(Selector::Name("no_such_function")), Err(fd_pipeline::SelectError::NotFound));
    let sub = format!("sub_{:x}", entry.0);
    assert_eq!(
        session.select(Selector::Name(&sub)),
        Err(fd_pipeline::SelectError::NotFound),
        "fact has a name"
    );
}

#[test]
fn bad_input_is_refused_with_what_was_found() {
    let dir = scratch("bad-input");
    std::fs::create_dir_all(&dir).expect("dir");
    let text = dir.join("notes.txt");
    std::fs::write(&text, "this is not an executable\n").expect("write");
    let error = fd_pipeline::open(&text, &Options::default()).err().expect("refused").to_string();
    assert!(error.contains("unsupported") || error.contains("malformed"), "{error}");
    let empty = dir.join("empty");
    std::fs::write(&empty, "").expect("write");
    assert!(fd_pipeline::open(&empty, &Options::default()).is_err());
    let missing =
        fd_pipeline::open(dir.join("missing"), &Options::default()).err().expect("refused").to_string();
    assert!(missing.contains("cannot read"), "{missing}");
}

#[test]
fn ir_and_disassembly_of_one_function() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 1);
    let classify = id(&session, "classify");
    let mut worker = session.new_worker();
    for stage in [
        fd_pipeline::IrStage::Lifted,
        fd_pipeline::IrStage::Ssa,
        fd_pipeline::IrStage::Optimized,
        fd_pipeline::IrStage::Analyzed,
    ] {
        let mut text = String::new();
        session.ir_text(classify, stage, Default::default(), &mut worker, &mut text).expect("ir");
        let form = if stage == fd_pipeline::IrStage::Lifted { "form=reg" } else { "form=ssa" };
        assert!(text.starts_with("func @") && text.contains(form), "{stage:?}: {text}");
    }
    let mut text = String::new();
    session.disassemble(classify, &mut text).expect("disasm");
    assert!(text.starts_with("; classify @ "));
    assert!(text.contains("\nblock "));
    assert!(text.contains("end: "));
}

/// Return demand: `die` (void, ends in a noreturn call) and a function whose callers ignore a
/// value it leaves in `rax` print as `void`; texts with and without demand differ only for those,
/// and the run is deterministic with it.
#[test]
fn return_demand_reruns_only_what_it_changes() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 3);
    let (without, plain) = run_text(&session, &RunOptions { no_demand: true, ..RunOptions::default() });
    let (with, stats) = run_text(&session, &RunOptions::default());
    assert_eq!(plain.demand_reruns, 0);
    assert!(stats.interface.result_void >= plain.interface.result_void);
    if stats.demand_reruns == 0 {
        assert_eq!(with, without);
    }
    let (again, _) = run_text(&open(&path, 1), &RunOptions::default());
    assert_eq!(with, again, "return demand depends on the thread count");
}

/// An import thunk (a PLT stub) is listed with its import's declaration, not decompiled.
#[test]
fn import_thunks_are_listed() {
    let Some(path) = fixture(&["-O2"]) else { return };
    let session = open(&path, 2);
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    let thunk = session.program().functions().find(|f| f.thunk_import().is_some()).expect("a PLT stub");
    let text = sink.text(thunk.id()).expect("its text");
    assert!(text.contains(" * import thunk: jumps to "), "{text}");
    assert!(!text.contains('{'), "no body: {text}");
}
