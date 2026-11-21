//! Discovery on code a compiler produced: a C fixture built with the host `cc` (ELF x86-64, with
//! and without symbols, with and without a PLT) and a committed PE image built with zig. Also the
//! thread-count determinism and the corrupted-input robustness tests.

mod support;

use std::time::{Duration, Instant};

use fd_core::{BlockEnd, FuncGraph, FuncGraphBuilder, Va};
use fd_discover::{Function, Program, Source};
use fd_image::Image;
use fd_testkit::Rng;
use fd_testkit::cc::{cc_available, compile_c};
use support::{check_graphs, graph_at};

const GUARDED: &str = include_str!("fixtures/guarded.c");
const THUNKS_EXE: &[u8] = include_bytes!("fixtures/thunks.exe");

/// Builds the C fixture, or prints why not.
fn guarded(flags: &[&str]) -> Option<Image> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) || !cc_available() {
        eprintln!("skipped: needs an x86-64 Linux host with cc");
        return None;
    }
    let path = compile_c(GUARDED, flags).expect("the fixture compiles");
    Some(Image::open(path).expect("the fixture loads"))
}

fn named<'p>(program: &'p Program, name: &str) -> Function<'p> {
    program.functions().find(|f| f.name() == Some(name)).unwrap_or_else(|| panic!("no function named {name}"))
}

fn import_name(image: &Image, index: u32) -> String {
    image.imports().nth(index as usize).map(|i| i.name.to_string()).unwrap_or_default()
}

fn block_kinds(program: &Program, function: &Function<'_>) -> Vec<BlockEnd> {
    graph_at(program, function.entry().0).blocks().iter().map(|b| b.end_kind).collect()
}

#[test]
fn noreturn_through_an_import_stub() {
    let Some(image) = guarded(&["-O2", "-fno-pie", "-no-pie"]) else { return };
    let program = support::run(&image);
    check_graphs(&image, &program);
    // `abort@plt` is a thunk of a noreturn import; `die` ends in a call to it.
    let stub = program
        .functions()
        .find(|f| f.thunk_import().is_some_and(|i| import_name(&image, i) == "abort"))
        .expect("abort has a stub");
    assert!(stub.is_noreturn() && stub.source() == Source::ImportStub);
    let die = named(&program, "die");
    assert!(die.is_noreturn());
    assert_eq!(block_kinds(&program, &die).last(), Some(&BlockEnd::NoReturnCall));
    // `checked` calls `die` on one path and returns on the other.
    let checked = named(&program, "checked");
    assert!(!checked.is_noreturn());
    let kinds = block_kinds(&program, &checked);
    assert!(kinds.contains(&BlockEnd::NoReturnCall) && kinds.contains(&BlockEnd::Return), "{kinds:?}");
    // The call sites of stubs are known as import sites.
    let graph = graph_at(&program, die.entry().0);
    let imports: Vec<String> = graph
        .all_calls()
        .iter()
        .map(|site| program.import_at(site.va).map(|i| import_name(&image, i)).unwrap_or_default())
        .collect();
    assert!(
        imports.contains(&"abort".to_string())
            && imports.iter().any(|n| n.starts_with("fputs") || n == "fwrite"),
        "{imports:?}"
    );
    // The call graph: checked -> die -> abort stub.
    assert!(program.callees(checked.id()).iter().any(|e| e.function() == die.id() && !e.is_tail()));
    assert!(program.callers(stub.id()).iter().any(|e| e.function() == die.id()));
    assert!(main_is_found(&program));
}

fn main_is_found(program: &Program) -> bool {
    let main = named(program, "main");
    !main.is_noreturn() && main.num_blocks() >= 1
}

#[test]
fn calls_through_the_got_without_a_plt() {
    let Some(image) = guarded(&["-O2", "-fno-plt", "-fpie", "-pie"]) else { return };
    let program = support::run(&image);
    check_graphs(&image, &program);
    let die = named(&program, "die");
    assert!(die.is_noreturn(), "abort is called through its GOT slot");
    let graph = graph_at(&program, die.entry().0);
    let last = graph.all_calls().last().expect("die calls");
    assert!(last.noreturn && last.target.is_none());
    assert_eq!(program.import_at(last.va).map(|i| import_name(&image, i)), Some("abort".to_string()));
}

/// Whether `function` has a block inside the range of `symbol`.
fn reaches_into(function: &Function<'_>, symbol: &fd_image::Symbol<'_>) -> bool {
    function.block_ranges().any(|(start, _)| start.0 >= symbol.va && start.0 < symbol.va + symbol.size.max(1))
}

#[test]
fn switch_and_cold_parts() {
    let Some(image) = guarded(&["-O2", "-fno-pie", "-no-pie"]) else { return };
    let program = support::run(&image);
    let pick = named(&program, "pick");
    assert_eq!(pick.num_jump_tables(), 1);
    let graph = graph_at(&program, pick.entry().0);
    let table = graph.tables().ids().next().unwrap();
    assert_eq!(graph.table_targets(table).len(), 6);
    assert!(!pick.has_unresolved_jump());

    // gcc splits cold parts off `pick` (frameless: the default case, which the guard jumps to)
    // and off `sum` (entered with sum's frame, ending in a call that does not return). Each has
    // its own symbol and FDE, and each must be part of its function.
    let mut split = 0;
    for (parent, name) in [("pick", "pick.cold"), ("sum", "sum.cold")] {
        let Some(cold) = image.symbols().find(|s| s.name == name) else {
            eprintln!("notice: this compiler did not split {name}; nothing to check");
            continue;
        };
        split += 1;
        assert!(program.function_at(Va(cold.va)).is_none(), "{name} is a function of its own");
        let parent = named(&program, parent);
        assert!(reaches_into(&parent, &cold), "{} has no block in {name}", parent.name().unwrap());
        assert!(parent.block_ranges().any(|(start, _)| start == parent.entry()));
    }
    assert!(program.stats().merged_fragments >= split);
    // `sum` returns, but the path through its cold part ends in `report`, which does not.
    let sum = named(&program, "sum");
    assert!(named(&program, "report").is_noreturn() && !sum.is_noreturn());
    if image.symbols().any(|s| s.name == "sum.cold") {
        assert!(block_kinds(&program, &sum).contains(&BlockEnd::NoReturnCall));
    }
}

#[test]
fn stripped_and_code_only_find_the_same_code() {
    let Some(with_symbols) = guarded(&["-O2", "-fno-pie", "-no-pie"]) else { return };
    let Some(stripped) = guarded(&["-O2", "-fno-pie", "-no-pie", "-s"]) else { return };
    let reference = support::run(&with_symbols);
    let entries = |program: &Program| -> Vec<u64> { program.functions().map(|f| f.entry().0).collect() };
    let names = ["main", "die", "checked", "pick", "sum", "by_pointer", "report", "consume"];
    let user = names.map(|n| named(&reference, n).entry().0);
    let cold: Vec<u64> = with_symbols.symbols().filter(|s| s.name.ends_with(".cold")).map(|s| s.va).collect();
    let size_of =
        |program: &Program, va: u64| program.function(program.function_at(Va(va)).unwrap()).code_size();

    // Stripped: the FDEs give the same functions. A cold part whose FDE describes a frame that
    // exists at its first instruction (`sum.cold`) is still merged. One that starts with the
    // frame of a function entry (`pick.cold`: two instructions, reached by one conditional
    // jump) cannot be told from a function that is tail-called once, and stays one.
    let program = support::run(&stripped);
    check_graphs(&stripped, &program);
    let found = entries(&program);
    assert!(user.iter().all(|va| found.contains(va)), "{user:x?} not all in {found:x?}");
    let mut separate = Vec::new();
    for &va in &cold {
        let framed = stripped
            .function_hints_in(va..va + 1)
            .iter()
            .any(|h| h.flags.contains(fd_image::HintFlags::FRAME_AT_START));
        assert_eq!(found.contains(&va), !framed, "cold part {va:#x}, frame at start: {framed}");
        if !framed {
            separate.push(va);
        }
    }
    for (name, va) in names.iter().zip(user) {
        let lost_part = separate.iter().any(|&part| {
            let parent = named(&reference, name);
            parent.block_ranges().any(|(start, _)| start.0 == part)
        });
        if !lost_part {
            assert_eq!(size_of(&reference, va), size_of(&program, va), "{name} differs when stripped");
        }
    }

    // Code only: no symbols, no unwind records. `by_pointer` is only reachable through data.
    let setup = support::Setup { hints: false, ..Default::default() };
    let program = support::run_setup(&stripped, setup);
    check_graphs(&stripped, &program);
    let found = entries(&program);
    assert!(user.iter().all(|va| found.contains(va)), "{user:x?} not all in {found:x?}");
    assert!(cold.iter().all(|va| !found.contains(va)));
    let by_pointer = program.function(program.function_at(Va(user[5])).unwrap());
    assert_eq!(by_pointer.source(), Source::Pointer);
    assert!(program.function(program.function_at(Va(user[1])).unwrap()).is_noreturn());
    for va in user {
        assert_eq!(
            size_of(&reference, va),
            size_of(&program, va),
            "function {va:#x} differs from code alone"
        );
    }
}

#[test]
fn pe_thunks_iat_calls_and_tables() {
    let image = Image::parse(THUNKS_EXE.to_vec()).expect("the PE fixture loads");
    let program = support::run(&image);
    check_graphs(&image, &program);
    let base = image.image_base();
    let at = |rva: u64| {
        program.function(
            program.function_at(Va(base + rva)).unwrap_or_else(|| panic!("no function at +{rva:#x}")),
        )
    };
    let (pick, checked, fail, entry) = (at(0x1000), at(0x1070), at(0x10a0), at(0x10c0));
    // Three `jmp [rip+IAT]` thunks, found as call targets.
    let thunk = |rva: u64| import_name(&image, at(rva).thunk_import().expect("a thunk"));
    assert_eq!(
        (thunk(0x10f0), thunk(0x1100), thunk(0x1110)),
        ("ExitThread".into(), "GetCurrentProcessId".into(), "Sleep".into())
    );
    assert!(at(0x10f0).is_noreturn() && !at(0x1110).is_noreturn());
    // The import library also brought thunks nobody calls; the gap scan finds those.
    assert!(program.stats().import_thunks >= 3);
    // `fail` ends in a call to the ExitThread thunk; the `int3` after it is not its code.
    assert!(fail.is_noreturn());
    assert_eq!(block_kinds(&program, &fail), [BlockEnd::NoReturnCall]);
    assert_eq!(fail.code_size(), 0x10b9 - 0x10a0);
    // `checked` tail-calls `pick` or calls `fail`.
    assert!(!checked.is_noreturn());
    let kinds = block_kinds(&program, &checked);
    assert!(
        kinds.contains(&BlockEnd::TailCall { target: Some(pick.entry()) })
            && kinds.contains(&BlockEnd::NoReturnCall)
    );
    // `pick`: a table of six offsets in .rdata; a call through the IAT and one of a thunk.
    let graph = graph_at(&program, pick.entry().0);
    assert_eq!(graph.table_targets(graph.tables().ids().next().expect("a table")).len(), 6);
    let site = |rva: u64| program.import_at(Va(base + rva)).map(|i| import_name(&image, i));
    assert_eq!(site(0x1025), Some("GetTickCount".into()));
    assert_eq!(site(0x1040), Some("GetCurrentProcessId".into()));
    // The entry point ends in `rex.W jmp [rip+ExitProcess]`: a tail call of a noreturn import.
    assert_eq!(block_kinds(&program, &entry), [BlockEnd::TailCall { target: None }]);
    assert_eq!(site(0x10de), Some("ExitProcess".into()));
    assert!(entry.is_noreturn() && entry.source() == Source::EntryPoint);
    assert_eq!(program.stats().bytes_unexplained, 0);
}

/// Requirement: the same `Program` whatever the number of threads.
#[test]
fn deterministic_for_any_thread_count() {
    let mut images = vec![Image::parse(THUNKS_EXE.to_vec()).expect("PE fixture")];
    images.extend(guarded(&["-O2", "-fno-pie", "-no-pie"]));
    for image in &images {
        for hints in [true, false] {
            let setup = support::Setup { hints, ..Default::default() };
            let run = |threads: usize| {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("pool");
                pool.install(|| support::run_setup(image, setup))
            };
            let one = run(1);
            for threads in [2, 3, 8] {
                let many = run(threads);
                assert!(one == many, "the result depends on the thread count ({threads})");
                assert_eq!(one.fingerprint(), many.fingerprint());
            }
        }
    }
}

/// Requirement: corrupted code never makes discovery panic or run away, and what it reports is
/// still true of the (corrupted) bytes.
#[test]
fn corrupted_code_is_survived() {
    let mut files = vec![THUNKS_EXE.to_vec()];
    if let Some(image) = guarded(&["-O2", "-fno-pie", "-no-pie"]) {
        files.push(image.data().to_vec());
    }
    let mut rng = Rng::new(0x5eed_d15c);
    let mut mutants = 0;
    for file in &files {
        let image = Image::parse(file.clone()).expect("loads");
        let code: Vec<(usize, usize)> = image
            .executable_ranges()
            .filter_map(|range| Some((image.va_to_file_offset(range.va)? as usize, range.bytes.len())))
            .collect();
        for round in 0..400 {
            let mut bytes = file.clone();
            for &(offset, len) in &code {
                match round % 4 {
                    // A few random bytes.
                    0 => {
                        for _ in 0..1 + rng.below(8) {
                            bytes[offset + rng.below(len as u64) as usize] = rng.next_u64() as u8;
                        }
                    }
                    // A run of random bytes.
                    1 => {
                        let start = rng.below(len as u64) as usize;
                        let run = (rng.below(200) as usize).min(len - start);
                        bytes[offset + start..offset + start + run]
                            .iter_mut()
                            .for_each(|b| *b = rng.next_u64() as u8);
                    }
                    // All of the code random.
                    2 => bytes[offset..offset + len].iter_mut().for_each(|b| *b = rng.next_u64() as u8),
                    // A run of one byte value (zeros, 0xff, a prefix, a jump opcode...).
                    _ => {
                        let fill = [0x00, 0xFF, 0x66, 0xEB, 0xE8, 0xF0][rng.below(6) as usize];
                        let start = rng.below(len as u64) as usize;
                        bytes[offset + start..offset + len].fill(fill);
                    }
                }
            }
            survive(bytes);
            mutants += 1;
        }
        // Truncated files: the code is cut somewhere.
        for _ in 0..100 {
            let &(offset, len) = &code[0];
            let cut = offset + rng.below(len as u64) as usize;
            survive(file[..cut].to_vec());
            mutants += 1;
        }
    }
    println!("{mutants} corrupted images survived");
}

fn survive(bytes: Vec<u8>) {
    // The loader may reject a truncated file; that is its business.
    let Ok(image) = Image::parse(bytes) else { return };
    let start = Instant::now();
    for hints in [true, false] {
        let program = support::run_setup(&image, support::Setup { hints, ..Default::default() });
        check_graphs(&image, &program);
        let stats = program.stats();
        assert!(stats.bytes_in_functions <= stats.code_bytes);
        let mut builder = FuncGraphBuilder::new();
        let mut graph = FuncGraph::new();
        for function in program.functions() {
            function.graph(&mut builder, &mut graph).expect("valid graph");
            for edge in program.callees(function.id()) {
                assert!(edge.function().index() < program.num_functions());
            }
        }
    }
    assert!(start.elapsed() < Duration::from_secs(20), "discovery ran away on a corrupted image");
}
