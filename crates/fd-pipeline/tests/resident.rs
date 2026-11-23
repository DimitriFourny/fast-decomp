//! The identity guarantee of a resident session (`docs/reference/SERVE.md`): for every function, the text
//! the session prints equals the text a full export writes, byte for byte, for the same project
//! state; and again after the project changes, against a fresh export with the changed project.
//! On the fixtures built by the host compilers, and with `FD_CORPUS` on the corpus binaries.

use std::path::{Path, PathBuf};

use fd_pipeline::{MemorySink, Options, Resident, RunOptions, TextOptions};

/// The export's text of every function (a directory export writes exactly these).
fn export(path: &Path, options: &Options) -> (fd_pipeline::Session, MemorySink) {
    let session = fd_pipeline::open(path, options).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut sink = MemorySink::default();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    (session, sink)
}

/// Every function's text from `resident` against `sink`'s; returns how many were compared.
fn assert_identical(name: &str, resident: &Resident, sink: &MemorySink) -> usize {
    let mut worker = resident.session().new_worker();
    let mut differ = Vec::new();
    let mut count = 0;
    for f in resident.session().functions() {
        let expected = sink.text(f.id).unwrap_or_else(|| panic!("{name}: no export text for {}", f.entry));
        let rendered = resident.render(f.id, &mut worker, TextOptions::default());
        count += 1;
        if rendered.text != expected {
            differ.push(f.entry);
            if differ.len() == 1 {
                let (a, b) = (expected.lines(), rendered.text.lines());
                for (k, (x, y)) in a.zip(b).enumerate() {
                    if x != y {
                        eprintln!("{name}: {} line {}:\n  export:  {x}\n  session: {y}", f.entry, k + 1);
                        break;
                    }
                }
            }
        }
    }
    assert!(
        differ.is_empty(),
        "{name}: {} of {count} texts differ from the export: {differ:x?}",
        differ.len()
    );
    count
}

/// Opens `path` both ways with `options` and compares every function.
fn check(name: &str, path: &Path, options: &Options) -> usize {
    let (_, sink) = export(path, options);
    let resident = Resident::open(path, options).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_identical(name, &resident, &sink)
}

fn c_fixture(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    Some(fd_testkit::cc::compile_c(include_str!("fixture.c"), flags).expect("compile the fixture"))
}

#[test]
fn session_texts_equal_the_export_on_the_c_fixture() {
    for flags in [&["-O2"][..], &["-O0"], &["-O2", "-g"]] {
        let Some(path) = c_fixture(flags) else { return };
        for jobs in [1, 3] {
            let n = check(&format!("fixture {flags:?}"), &path, &Options { jobs, ..Options::default() });
            assert!(n > 10);
        }
    }
}

#[test]
fn session_texts_equal_the_export_on_the_cxx_fixtures() {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return;
    }
    for (source, flags) in [
        (
            include_str!("classflow_fixture.cpp"),
            &["-O2", "-fno-devirtualize", "-fno-devirtualize-speculatively"][..],
        ),
        (include_str!("classes_fixture.cpp"), &["-O2"][..]),
    ] {
        let path = fd_testkit::cc::compile_cxx(source, flags).expect("compile");
        check("c++ fixture", &path, &Options { jobs: 2, ..Options::default() });
    }
}

#[test]
fn session_texts_equal_the_export_on_the_corpus() {
    let dir = fd_testkit::skip_without_corpus!();
    let names = [
        "small/m-gcc-O2",
        "small/m-gcc-O0",
        "small/m-gcc-O2-stripped",
        "small/m-clang-O2",
        "small/m-pe-O2.exe",
        "small/cpp-gcc-O2",
        "bin/sqlite-gcc-O2",
        "bin/sqlite-pe-O2.exe",
        "bin/lua-gcc-O2",
    ];
    for name in names {
        let n = check(name, &dir.join(name), &Options { jobs: 0, ..Options::default() });
        eprintln!("{name}: {n} functions identical");
    }
}

// ---- the identity after project changes ----

use std::sync::Arc;

use fd_pipeline::fd_project::{self, Meta, Project};
use fd_pipeline::{FuncId, Selector};

/// A directory with a copy of the binary and an empty project for it.
fn project_dir(name: &str, binary: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let dir = fd_testkit::cc::scratch_dir().join("fd-pipeline-resident").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let bin = dir.join("prog");
    std::fs::copy(binary, &bin).expect("copy the binary");
    let data = std::fs::read(&bin).expect("read the binary");
    let meta = Meta {
        format: fd_project::FORMAT,
        binary: "prog".into(),
        size: data.len() as u64,
        sha256: fd_project::sha256::hex(&data),
        quick_hash: fd_project::quick_hash(&data),
        created_by: "test".into(),
    };
    let proj = dir.join("prog.fdproj");
    Project::create(&proj, &meta).expect("create the project");
    (dir, bin, proj)
}

fn append(proj: &Path, file: &str, text: &str) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().append(true).open(proj.join(file)).expect("open");
    f.write_all(text.as_bytes()).expect("append");
}

/// One step of the script: the project files are already changed; the session takes the new
/// project, and every text equals a fresh export's; the changes it reports are exactly the
/// texts that changed.
fn step(label: &str, resident: &mut Resident, bin: &Path, proj: &Path, before: &mut MemorySink) {
    let abi = fd_pipeline::abi_of(resident.session().image());
    let project = Project::load(proj, abi).expect("load the project");
    let token = resident.generation();
    let update = resident.set_project(Some(Arc::new(project)), false);
    let options = Options { jobs: 2, project_dir: Some(proj.to_path_buf()), ..Options::default() };
    let (_, after) = export(bin, &options);
    let changed: Vec<FuncId> = resident.changes_since(token);
    assert_identical(label, resident, &after);
    assert_eq!(resident.missed(), 0, "{label}: a text changed that no rule invalidated");
    let truly: Vec<FuncId> = resident
        .session()
        .functions()
        .filter(|f| before.text(f.id) != after.text(f.id))
        .map(|f| f.id)
        .collect();
    assert_eq!(changed, truly, "{label}: the changes the session reports");
    eprintln!(
        "{label}: {} texts changed, {} affected, {:?} ({:?})",
        truly.len(),
        update.affected,
        update.time,
        update.recomputed
    );
    *before = after;
}

/// A function of the binary whose text shows a recovered structure through its first
/// parameter, with the first two fields it accesses: (address, [(offset, bits)]).
fn structured_function(resident: &Resident) -> (u64, String, Vec<(u32, u32)>) {
    let mut worker = resident.session().new_worker();
    for f in resident.session().functions() {
        let text = resident.render(f.id, &mut worker, TextOptions::default()).text;
        let Some(decl) = text.lines().find(|l| l.contains("(struct s_") && !l.starts_with("//")) else {
            continue;
        };
        if !decl.contains("(struct s_") {
            continue;
        }
        let fields: Vec<(u32, u32)> = text
            .lines()
            .filter(|l| l.contains("a1->f0x"))
            .filter_map(|l| {
                let at = l.find("a1->f0x")?;
                let name: String =
                    l[at + 7..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                let (off, bits) = name.split_once('_')?;
                Some((u32::from_str_radix(off, 16).ok()?, bits.parse().ok()?))
            })
            .filter(|f| f.1 == 32 || f.1 == 64)
            .collect();
        if fields.len() >= 2 && fields.iter().any(|g| g.0 != fields[0].0) {
            let void = decl.starts_with("void ");
            return (f.entry.0, if void { "void".into() } else { "int64_t".into() }, fields);
        }
    }
    panic!("no function with a structure parameter of two fields");
}

/// The scripted annotations of every kind, each checked against a fresh export.
fn annotate_script(name: &str, binary: &Path) {
    let (_, bin, proj) = project_dir(name, binary);
    let options = Options { jobs: 3, project_dir: Some(proj.clone()), ..Options::default() };
    let mut resident = Resident::open(&bin, &options).expect("open");
    let (_, mut before) = export(&bin, &options);
    assert_identical(name, &resident, &before);
    let (addr, ret, fields) = structured_function(&resident);
    let (off, bits) = fields[0];
    let second = fields.iter().find(|f| f.0 >= off + bits / 8 || f.0 + f.1 / 8 <= off).copied();
    let session = resident.session();
    let id = session.select(Selector::Address(fd_pipeline::Va(addr))).expect("the function");
    let caller =
        session.program().callers(id).first().map(|e| session.program().function(e.function()).entry().0);
    let global = session.data_index().ok().and_then(|i| {
        i.globals
            .iter()
            .find(|g| g.kinds.contains(fd_pipeline::fd_data::RefKinds::READ) && g.size == 0)
            .map(|g| g.va)
    });
    let a = format!("{addr:#x}");
    let label = |s: &str| format!("{name}: {s}");
    append(&proj, "annotations.jsonl", &format!("{{\"func\":\"{a}\",\"name\":\"walk_items\"}}\n"));
    step(&label("a name"), &mut resident, &bin, &proj, &mut before);
    let ty = if bits == 32 { "int32_t" } else { "uint64_t" };
    append(&proj, "types.h", &format!("struct Item {{ {ty} first @ {off:#x}; }};\n"));
    step(&label("a structure in types.h"), &mut resident, &bin, &proj, &mut before);
    append(
        &proj,
        "annotations.jsonl",
        &format!("{{\"func\":\"{a}\",\"sig\":\"{ret} walk_items(struct Item *item)\"}}\n"),
    );
    step(&label("a signature with the structure"), &mut resident, &bin, &proj, &mut before);
    if let Some((o2, b2)) = second {
        let t2 = if b2 == 32 { "uint32_t" } else { "uint64_t" };
        append(
            &proj,
            "annotations.jsonl",
            &format!(
                "{{\"field\":{{\"struct\":\"Item\",\"offset\":\"{o2:#x}\"}},\"name\":\"second\",\"type\":\"{t2}\"}}\n"
            ),
        );
        step(&label("a field record"), &mut resident, &bin, &proj, &mut before);
    }
    append(&proj, "annotations.jsonl", &format!("{{\"func\":\"{a}\",\"comment\":\"the walk\"}}\n"));
    append(&proj, "annotations.jsonl", &format!("{{\"line\":\"{a}\",\"comment\":\"first instruction\"}}\n"));
    step(&label("comments"), &mut resident, &bin, &proj, &mut before);
    if let Some(caller) = caller {
        append(
            &proj,
            "annotations.jsonl",
            &format!("{{\"local\":{{\"func\":\"{caller:#x}\",\"param\":1}},\"name\":\"head\"}}\n"),
        );
        append(
            &proj,
            "annotations.jsonl",
            &format!("{{\"func\":\"{caller:#x}\",\"name\":\"caller_of_walk\"}}\n"),
        );
        step(&label("a caller's name and parameter"), &mut resident, &bin, &proj, &mut before);
    }
    if let Some(g) = global {
        append(
            &proj,
            "annotations.jsonl",
            &format!("{{\"global\":\"{g:#x}\",\"name\":\"the_global\",\"type\":\"struct Item *\"}}\n"),
        );
        step(&label("a global's name and type"), &mut resident, &bin, &proj, &mut before);
    }
    append(&proj, "annotations.jsonl", &format!("{{\"func\":\"{a}\",\"comment\":\"x\",\"delete\":true}}\n"));
    step(&label("a retraction"), &mut resident, &bin, &proj, &mut before);
    // types.h edited behind the session's back: the member renamed.
    let header = std::fs::read_to_string(proj.join("types.h")).expect("types.h");
    std::fs::write(proj.join("types.h"), header.replace(" first @", " head_value @")).expect("write");
    step(&label("types.h edited"), &mut resident, &bin, &proj, &mut before);
    append(&proj, "annotations.jsonl", &format!("{{\"func\":\"{a}\",\"name\":\"walk_items2\"}}\n"));
    step(&label("a rename"), &mut resident, &bin, &proj, &mut before);
    append(&proj, "annotations.jsonl", &format!("{{\"func\":\"{a}\",\"delete\":true}}\n"));
    step(&label("every property of the function retracted"), &mut resident, &bin, &proj, &mut before);
    std::fs::write(proj.join("types.h"), "").expect("write");
    step(&label("types.h emptied"), &mut resident, &bin, &proj, &mut before);
}

#[test]
fn session_texts_equal_the_export_after_annotations_on_the_fixture() {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return;
    }
    let built = fd_testkit::cc::compile_c(include_str!("../../fd-cli/tests/project_fixture.c"), &["-O2"])
        .expect("compile the fixture");
    annotate_script("fixture", &built);
}

#[test]
fn session_texts_equal_the_export_after_annotations_on_the_corpus() {
    let dir = fd_testkit::skip_without_corpus!();
    for name in ["small/cpp-gcc-O2", "bin/sqlite-gcc-O2-stripped", "bin/lua-gcc-O2", "bin/sqlite-pe-O2.exe"] {
        annotate_script(&name.replace('/', "-"), &dir.join(name));
    }
}
