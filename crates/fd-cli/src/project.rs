//! The project commands (`docs/PROJECT.md`, `docs/CLI.md`): `project init | check | status |
//! compact` and `annotate`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use fd_pipeline::fd_project::{self, Level, Meta, Problem, Project, Prop, Record, Subject, record};
use fd_pipeline::{FuncId, JsonWriter, Options, Session, Va};

use crate::{Args, EXIT_FAILURES, Failure, out, parse_number, usage_error};

/// The version string the projects this tool creates record.
fn tool_version() -> String {
    format!("fast-decomp {}", env!("CARGO_PKG_VERSION"))
}

fn failure(message: impl Into<String>) -> Failure {
    Failure { message: message.into(), code: EXIT_FAILURES }
}

/// The project directory of a command that needs one.
fn need_project(args: &Args) -> Result<PathBuf, Failure> {
    args.project_dir()?.ok_or_else(|| {
        usage_error(format!(
            "{}: no project ({} does not exist): create it with `fast-decomp project init {}`",
            args.file,
            fd_project::default_dir(Path::new(&args.file)).display(),
            args.file
        ))
    })
}

/// A session on FILE without a project (discovery only), and the image's ABI.
fn bare_session(args: &Args) -> Result<Session, Failure> {
    let options = Options { project_dir: None, project: None, ..args.options()? };
    fd_pipeline::open(&args.file, &options).map_err(|e| usage_error(format!("{}: {e}", args.file)))
}

/// Reads the project in `dir` for `session`'s binary; refuses another binary unless `--force`
/// (then the project applies unverified).
fn read_project(args: &Args, session: &Session, dir: &Path) -> Result<(Project, bool), Failure> {
    let abi = fd_pipeline::abi_of(session.image());
    let project = Project::load(dir, abi).map_err(|e| usage_error(e.to_string()))?;
    let data = session.image().data();
    let same =
        data.len() as u64 == project.meta.size && fd_project::quick_hash(data) == project.meta.quick_hash;
    if !same && !args.has("--force") {
        return Err(usage_error(format!(
            "the project in {} describes another binary ({}, {} bytes): pass --force to use it anyway (by address, unverified)",
            dir.display(),
            project.meta.binary,
            project.meta.size
        )));
    }
    Ok((project, !same))
}

// ---- init ----

pub(crate) fn cmd_init(args: &Args) -> Result<ExitCode, Failure> {
    let file = Path::new(&args.file);
    let dir = match args.value("--dir") {
        Some(d) => PathBuf::from(d),
        None => fd_project::default_dir(file),
    };
    if dir.join(fd_project::META_FILE).exists() {
        return Err(usage_error(format!(
            "{} already holds a project: `fast-decomp project check {}` validates it",
            dir.display(),
            args.file
        )));
    }
    let image = fd_pipeline::load_image(file).map_err(|e| usage_error(format!("{}: {e}", args.file)))?;
    let data = image.data();
    let meta = Meta {
        format: fd_project::FORMAT,
        binary: file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        size: data.len() as u64,
        sha256: fd_project::sha256::hex(data),
        quick_hash: fd_project::quick_hash(data),
        created_by: tool_version(),
    };
    drop(image);
    Project::create(&dir, &meta).map_err(|e| failure(format!("cannot create {}: {e}", dir.display())))?;
    let options = Options { project_dir: Some(dir.clone()), ..args.options()? };
    let session =
        fd_pipeline::open(&args.file, &options).map_err(|e| usage_error(format!("{}: {e}", args.file)))?;
    let agents = crate::agents::generate(&session, &args.file);
    std::fs::write(dir.join(fd_project::AGENTS_FILE), agents)
        .map_err(|e| failure(format!("cannot write {}: {e}", dir.join(fd_project::AGENTS_FILE).display())))?;
    out(&format!(
        "created {}: project.toml (binary {}, {} bytes, SHA-256 {}), annotations.jsonl, types.h, AGENTS.md\nread {} first: it explains the format and the commands with examples from this binary\n",
        dir.display(),
        meta.binary,
        meta.size,
        meta.sha256,
        dir.join(fd_project::AGENTS_FILE).display()
    ))?;
    Ok(ExitCode::SUCCESS)
}

// ---- check ----

/// Every finding about the project bound to `session`: the files', the binding's, the names',
/// the structures nothing anchors.
fn findings(session: &Session) -> Vec<Problem> {
    let Some(bound) = session.project() else { return Vec::new() };
    let mut all = bound.project.problems.clone();
    all.extend(bound.problems.iter().cloned());
    for (line, message) in session.name_issues() {
        all.push(Problem {
            level: Level::Warning,
            file: fd_project::ANNOTATIONS_FILE,
            line: *line,
            column: 0,
            code: "name-taken",
            message: message.clone(),
        });
    }
    for (record, why) in fd_pipeline::unanchored_records(session) {
        all.push(Problem {
            level: Level::Warning,
            file: fd_project::TYPES_FILE,
            line: why.0,
            column: 0,
            code: "no-anchor",
            message: format!(
                "struct {record} is anchored nowhere: no `sig` parameter or result, global, parameter or member is a `struct {record} *` and no class has its name, so nothing prints it{}",
                why.1
            ),
        });
    }
    all.sort_by(|a, b| {
        (a.file, a.line, a.column, a.level, &a.message).cmp(&(b.file, b.line, b.column, b.level, &b.message))
    });
    all.dedup();
    all
}

fn write_problems_json(j: &mut JsonWriter, problems: &[Problem]) {
    j.array_field("problems");
    for p in problems {
        j.begin_object();
        j.str_field("level", p.level.name());
        j.str_field("file", p.file);
        j.u64_field("line", u64::from(p.line));
        j.u64_field("column", u64::from(p.column));
        j.str_field("code", p.code);
        j.str_field("message", &p.message);
        j.end_object();
    }
    j.end_array();
}

pub(crate) fn cmd_check(args: &Args) -> Result<ExitCode, Failure> {
    let dir = need_project(args)?;
    let mut session = bare_session(args)?;
    let (project, unverified) = read_project(args, &session, &dir)?;
    let mut problems = Vec::new();
    // The identity the project records, in full (every other command compares the quick hash).
    let sha = fd_project::sha256::hex(session.image().data());
    if sha != project.meta.sha256 {
        problems.push(Problem {
            level: if args.has("--force") { Level::Warning } else { Level::Error },
            file: fd_project::META_FILE,
            line: 0,
            column: 0,
            code: "binary",
            message: format!(
                "the binary's SHA-256 is {sha}, the project's {}: another binary",
                project.meta.sha256
            ),
        });
    }
    let records = project.records;
    let subjects = project.state.keys().map(|k| &k.0).collect::<std::collections::BTreeSet<_>>().len();
    session.set_project(Some(Arc::new(project)), unverified);
    problems.extend(findings(&session));
    let errors = problems.iter().filter(|p| p.level == Level::Error).count();
    let warnings = problems.iter().filter(|p| p.level == Level::Warning).count();
    let notes = problems.len() - errors - warnings;
    if args.has("--json") {
        let mut j = JsonWriter::new();
        j.begin_object();
        j.bool_field("ok", errors == 0);
        j.u64_field("errors", errors as u64);
        j.u64_field("warnings", warnings as u64);
        j.u64_field("notes", notes as u64);
        j.u64_field("records", u64::from(records));
        j.u64_field("subjects", subjects as u64);
        j.bool_field(
            "verified",
            !unverified && sha == session.project().map_or(String::new(), |b| b.project.meta.sha256.clone()),
        );
        write_problems_json(&mut j, &problems);
        j.end_object();
        out(&j.finish())?;
    } else {
        let mut text = String::new();
        for p in &problems {
            let _ = writeln!(text, "{p}");
        }
        let _ = writeln!(
            text,
            "{}: {records} records on {subjects} subjects; {errors} errors, {warnings} warnings, {notes} notes{}",
            dir.display(),
            if unverified { "; applied to another binary (unverified)" } else { "" }
        );
        out(&text)?;
    }
    Ok(if errors == 0 { ExitCode::SUCCESS } else { ExitCode::from(EXIT_FAILURES) })
}

// ---- status ----

pub(crate) fn cmd_status(args: &Args) -> Result<ExitCode, Failure> {
    need_project(args)?;
    let session = crate::open_session(args)?;
    let Some(bound) = session.project() else { return Err(failure("no project")) };
    let names = session.names();
    let (mut by_user, mut by_image, mut unnamed) = (0u64, 0u64, 0u64);
    for f in session.functions() {
        match names.function_name(f.id).source {
            Some(fd_pipeline::NameSource::User) => by_user += 1,
            Some(_) => by_image += 1,
            None => unnamed += 1,
        }
    }
    let user_globals = bound.globals().filter(|(_, g)| g.name.is_some()).count() as u64;
    let symbols =
        session.image().symbols().filter(|s| s.kind == fd_pipeline::SymbolKind::Object).count() as u64;
    let store = bound.store();
    let records: Vec<_> = store.records.iter().filter(|r| !r.name.is_empty()).collect();
    let members: usize = records.iter().map(|r| r.members.len()).sum();
    let counts = bound.project.counts();
    let errors = findings(&session).iter().filter(|p| p.level == Level::Error).count() as u64;
    if args.has("--json") {
        let mut j = JsonWriter::new();
        j.begin_object();
        j.object_field("records");
        for ((kind, prop), n) in &counts {
            j.u64_field(&format!("{kind}.{prop}"), u64::from(*n));
        }
        j.end_object();
        j.object_field("functions");
        j.u64_field("total", by_user + by_image + unnamed);
        j.u64_field("named_by_project", by_user);
        j.u64_field("named_by_image", by_image);
        j.u64_field("unnamed", unnamed);
        j.end_object();
        j.object_field("globals");
        j.u64_field("named_by_project", user_globals);
        j.u64_field("data_symbols", symbols);
        j.end_object();
        j.object_field("types");
        j.u64_field("structs", records.iter().filter(|r| !r.is_union).count() as u64);
        j.u64_field("unions", records.iter().filter(|r| r.is_union).count() as u64);
        j.u64_field("members", members as u64);
        j.u64_field("enums", store.enums.iter().filter(|e| !e.name.is_empty()).count() as u64);
        j.u64_field("typedefs", store.typedefs.len() as u64);
        j.end_object();
        j.u64_field("errors", errors);
        j.end_object();
        out(&j.finish())?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut text = String::new();
    let total = (by_user + by_image + unnamed).max(1);
    let _ = writeln!(text, "project {}", bound.project.dir.display());
    let _ = writeln!(
        text,
        "functions  {} in all: {by_user} named by the project ({:.1} %), {by_image} by the image or its debug information, {unnamed} unnamed (sub_...)",
        by_user + by_image + unnamed,
        100.0 * by_user as f64 / total as f64
    );
    let _ =
        writeln!(text, "globals    {user_globals} named by the project; {symbols} data symbols in the image");
    let _ = writeln!(
        text,
        "types      {} structs, {} unions, {members} members; {} enums, {} typedefs",
        records.iter().filter(|r| !r.is_union).count(),
        records.iter().filter(|r| r.is_union).count(),
        store.enums.iter().filter(|e| !e.name.is_empty()).count(),
        store.typedefs.len()
    );
    let _ = write!(text, "records   ");
    for ((kind, prop), n) in &counts {
        let _ = write!(text, " {kind}.{prop} {n},");
    }
    text.pop();
    let _ = writeln!(
        text,
        "\n           {} lines read, {} replaced by a later record, {} retracted",
        bound.project.records, bound.project.shadowed, bound.project.retracted
    );
    let _ = writeln!(
        text,
        "problems   {errors} errors (fast-decomp project check {} lists everything)",
        args.file
    );
    out(&text)?;
    Ok(ExitCode::SUCCESS)
}

// ---- compact ----

pub(crate) fn cmd_compact(args: &Args) -> Result<ExitCode, Failure> {
    let dir = need_project(args)?;
    let session = bare_session(args)?;
    let (project, _) = read_project(args, &session, &dir)?;
    let unreadable: Vec<&Problem> = project
        .problems
        .iter()
        .filter(|p| {
            p.file == fd_project::ANNOTATIONS_FILE && p.level == Level::Error && is_line_error(p.code)
        })
        .collect();
    if !unreadable.is_empty() && !args.has("--force") {
        let mut message = format!(
            "{} lines of annotations.jsonl do not read and would be lost: fix them (or pass --force to drop them)",
            unreadable.len()
        );
        for p in unreadable.iter().take(20) {
            let _ = write!(message, "\n  {p}");
        }
        return Err(failure(message));
    }
    let before = std::fs::metadata(dir.join(fd_project::ANNOTATIONS_FILE)).map_or(0, |m| m.len());
    project.compact().map_err(|e| failure(format!("cannot rewrite annotations.jsonl: {e}")))?;
    let after = std::fs::metadata(dir.join(fd_project::ANNOTATIONS_FILE)).map_or(0, |m| m.len());
    let lines = project.compacted().lines().count();
    out(&format!(
        "{}: {} lines read, {lines} written ({} replaced and {} retracted values dropped, {} unreadable lines dropped); {before} -> {after} bytes\n",
        dir.join(fd_project::ANNOTATIONS_FILE).display(),
        project.records,
        project.shadowed,
        project.retracted,
        unreadable.len()
    ))?;
    Ok(ExitCode::SUCCESS)
}

/// The codes of lines that do not read as records (as opposed to records that do not apply).
fn is_line_error(code: &str) -> bool {
    matches!(code, "json" | "schema" | "unknown-key" | "address" | "name" | "not-supported" | "too-long")
}

// ---- annotate ----

/// One input of `annotate`: where it came from (for the result) and the record, or why it is
/// no record.
struct Input {
    label: String,
    record: Result<Record, String>,
}

/// The record the command line describes.
fn record_from_args(args: &Args) -> Result<Record, Failure> {
    let kind = args.rest.first().map(String::as_str).unwrap_or("");
    let target = |k: usize, what: &str| -> Result<&str, Failure> {
        args.rest
            .get(k)
            .map(String::as_str)
            .ok_or_else(|| usage_error(format!("annotate {kind}: give {what}")))
    };
    let address = |k: usize, what: &str| -> Result<u64, Failure> {
        let text = target(k, what)?;
        parse_number(text)
            .ok_or_else(|| usage_error(format!("annotate {kind}: `{text}` is not an address (0x...)")))
    };
    let subject = match kind {
        "func" | "function" => Subject::Func(address(1, "the function's address")?),
        "global" => Subject::Global(address(1, "the global's address")?),
        "line" => Subject::Line(address(1, "the instruction's address")?),
        "field" => {
            let record = target(1, "the structure's name and the offset")?.to_string();
            let offset = address(2, "the offset (0x10)")?;
            Subject::Field { record, offset }
        }
        "param" => {
            let func = address(1, "the function's address and the parameter (2 or a2)")?;
            let text = target(2, "the parameter (2 or a2)")?;
            let index = text
                .strip_prefix('a')
                .unwrap_or(text)
                .parse::<u32>()
                .ok()
                .filter(|i| (1..=64).contains(i))
                .ok_or_else(|| {
                    usage_error(format!(
                        "annotate param: `{text}` is not a parameter (1 or a1 for the first)"
                    ))
                })?;
            Subject::Param { func, index }
        }
        "frame" | "local" => {
            let func = address(1, "the function's address and the frame offset (-0x18 or local_18)")?;
            let text = target(2, "the frame offset (-0x18 or local_18)")?;
            let offset = match text.strip_prefix("local_") {
                Some(hex) => i64::from_str_radix(hex, 16).map(|v| -v).ok(),
                None => match text.strip_prefix('-') {
                    Some(rest) => parse_number(rest).and_then(|v| i64::try_from(v).ok()).map(|v| -v),
                    None => parse_number(text).and_then(|v| i64::try_from(v).ok()),
                },
            }
            .ok_or_else(|| {
                usage_error(format!("annotate frame: `{text}` is not a frame offset (-0x18 or local_18)"))
            })?;
            Subject::Frame { func, offset }
        }
        "" => {
            return Err(usage_error(
                "annotate: say what to annotate: func ADDR, global ADDR, line ADDR, field STRUCT OFFSET, param FUNC N, frame FUNC OFFSET, types; or --batch FILE",
            ));
        }
        other => {
            let known = ["func", "global", "line", "field", "param", "frame", "types"];
            let hint =
                record::suggest(other, known).map(|k| format!(" (did you mean `{k}`?)")).unwrap_or_default();
            return Err(usage_error(format!("annotate: `{other}` is not something to annotate{hint}")));
        }
    };
    let mut props = Vec::new();
    for (prop, flag) in
        [(Prop::Name, "--name"), (Prop::Sig, "--sig"), (Prop::Type, "--type"), (Prop::Comment, "--comment")]
    {
        if let Some(v) = args.value(flag) {
            props.push((prop, v.to_string()));
        }
    }
    Ok(Record {
        subject,
        props,
        delete: args.has("--delete"),
        by: args.value("--by").map(str::to_string),
        note: args.value("--note").map(str::to_string),
        fp: None,
        size: None,
    })
}

/// The JSON line of a record, read back as `annotations.jsonl` would read it (one validation
/// for both ways in).
fn normalized(r: &Record) -> Result<Record, String> {
    let line = record::write_line(r);
    record::parse_line(&line).map_err(|e| format!("[{}] {}", e.code, e.message))
}

/// Why a name in a record cannot be used, with a free alternative.
fn name_problem(session: &Session, r: &Record) -> Option<String> {
    let (_, name) = r.props.iter().find(|p| p.0 == Prop::Name)?;
    if r.delete {
        return None;
    }
    let except = match &r.subject {
        Subject::Func(a) | Subject::Global(a) => Some(Va(*a)),
        Subject::Param { .. } | Subject::Frame { .. } | Subject::Field { .. } | Subject::Line(_) => None,
    };
    let ident = match &r.subject {
        Subject::Func(_) | Subject::Global(_) => session.spell_identifier(name),
        // Members are their own namespace; parameters and locals must not hide a global name.
        Subject::Field { .. } => return None,
        _ => name.clone(),
    };
    if matches!(r.subject, Subject::Param { .. } | Subject::Frame { .. }) && ident == "this" {
        return None;
    }
    let problem = session.identifier_problem(&ident, except)?;
    let base = ident.trim_end_matches('_');
    let suggestion = (2..100)
        .map(|k| format!("{base}_{k}"))
        .find(|c| session.identifier_problem(c, except).is_none())
        .map(|c| format!("; `{c}` is free"))
        .unwrap_or_default();
    Some(format!("{problem}{suggestion}"))
}

pub(crate) fn cmd_annotate(args: &Args) -> Result<ExitCode, Failure> {
    let dir = need_project(args)?;
    if args.rest.first().map(String::as_str) == Some("types") {
        return annotate_types(args, &dir);
    }
    // The inputs.
    let mut inputs: Vec<Input> = Vec::new();
    match args.value("--batch") {
        Some(path) => {
            if !args.rest.is_empty() {
                return Err(usage_error(
                    "annotate --batch takes the records from the file, not from the command line",
                ));
            }
            let text = if path == "-" {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
                    .map_err(|e| failure(format!("cannot read standard input: {e}")))?;
                buf
            } else {
                std::fs::read_to_string(path).map_err(|e| usage_error(format!("cannot read {path}: {e}")))?
            };
            for (i, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("//") {
                    continue;
                }
                let record = record::parse_line(line)
                    .map_err(|e| format!("[{}] column {}: {}", e.code, e.column, e.message));
                inputs.push(Input { label: format!("{path}:{}", i + 1), record });
            }
        }
        None => {
            let r = record_from_args(args)?;
            inputs.push(Input { label: "the command line".to_string(), record: normalized(&r) });
        }
    }
    let mut session = bare_session(args)?;
    let (project, unverified) = read_project(args, &session, &dir)?;
    let annotations_text =
        std::fs::read_to_string(dir.join(fd_project::ANNOTATIONS_FILE)).unwrap_or_default();
    let types_text = std::fs::read_to_string(dir.join(fd_project::TYPES_FILE)).unwrap_or_default();
    let base_lines = annotations_text.lines().count() as u32;
    let separator = if annotations_text.is_empty() || annotations_text.ends_with('\n') { "" } else { "\n" };
    // Validate the records against the binary, together: the project as it would be with them.
    // A refused record is dropped and the rest validated again (one may need another).
    let mut problems: Vec<Vec<String>> =
        inputs.iter().map(|i| i.record.as_ref().err().cloned().into_iter().collect()).collect();
    let abi = fd_pipeline::abi_of(session.image());
    for _round in 0..4 {
        let live: Vec<usize> = (0..inputs.len()).filter(|&k| problems[k].is_empty()).collect();
        let mut candidate = format!("{annotations_text}{separator}");
        for &k in &live {
            if let Ok(r) = &inputs[k].record {
                candidate.push_str(&record::write_line(r));
                candidate.push('\n');
            }
        }
        let project_new =
            Project::from_texts(dir.clone(), project.meta.clone(), abi, &types_text, &candidate);
        session.set_project(Some(Arc::new(project_new)), unverified);
        let mut found = false;
        let bound =
            session.project().map(|b| (b.project.problems.clone(), b.problems.clone())).unwrap_or_default();
        let issues = session.name_issues().to_vec();
        for (slot, &k) in live.iter().enumerate() {
            let line = base_lines + 1 + slot as u32;
            let mut mine: Vec<String> = Vec::new();
            for p in bound.0.iter().chain(&bound.1) {
                if p.file == fd_project::ANNOTATIONS_FILE && p.line == line && p.level == Level::Error {
                    mine.push(format!("[{}] {}", p.code, p.message));
                }
            }
            for (l, message) in &issues {
                if *l == line {
                    mine.push(format!("[name-taken] {message}"));
                }
            }
            if let Ok(r) = &inputs[k].record
                && let Some(p) = name_problem(&session, r)
            {
                let p = format!("[name-taken] {p}");
                if !mine.contains(&p) {
                    mine.push(p);
                }
            }
            if !mine.is_empty() {
                found = true;
                mine.dedup();
                problems[k] = mine;
            }
        }
        if !found {
            break;
        }
    }
    // The fingerprints of the functions the valid records depend on.
    let mut written: Vec<Record> = Vec::new();
    let mut lines: Vec<Option<u32>> = vec![None; inputs.len()];
    for (k, input) in inputs.iter().enumerate() {
        if !problems[k].is_empty() {
            continue;
        }
        let Ok(r) = &input.record else { continue };
        let mut r = r.clone();
        let address = match &r.subject {
            Subject::Line(a) => Some(*a),
            s => s.function(),
        };
        if let Some(id) = address.and_then(|a| function_containing(&session, a))
            && !r.delete
        {
            let (fp, size) = fd_pipeline::fingerprint(session.image(), session.program(), id);
            r.fp = Some(fp);
            r.size = Some(size);
        }
        lines[k] = Some(base_lines + 1 + written.len() as u32);
        written.push(r);
    }
    let dry = args.has("--dry-run");
    if !dry && !written.is_empty() {
        Project::append(&dir, &written)
            .map_err(|e| failure(format!("cannot append to annotations.jsonl: {e}")))?;
    }
    let refused = problems.iter().filter(|p| !p.is_empty()).count();
    // Hints (not errors): a signature whose name is not the function's.
    let mut hints: Vec<Vec<String>> = vec![Vec::new(); inputs.len()];
    for (k, input) in inputs.iter().enumerate() {
        if let Ok(r) = &input.record {
            hints[k] = record_hints(&session, r);
        }
    }
    if args.has("--json") {
        let mut j = JsonWriter::new();
        j.begin_object();
        j.bool_field("dry_run", dry);
        j.u64_field("written", if dry { 0 } else { written.len() as u64 });
        j.u64_field("refused", refused as u64);
        j.array_field("results");
        let mut w = 0;
        for (k, input) in inputs.iter().enumerate() {
            j.begin_object();
            j.str_field("input", &input.label);
            j.bool_field("ok", problems[k].is_empty());
            match (lines[k], dry) {
                (Some(line), false) => j.u64_field("line", u64::from(line)),
                _ => j.null_field("line"),
            }
            if problems[k].is_empty() {
                j.str_field("record", &record::write_line(&written[w]));
                w += 1;
            }
            j.array_field("problems");
            for p in &problems[k] {
                j.str_element(p);
            }
            j.end_array();
            j.array_field("hints");
            for h in &hints[k] {
                j.str_element(h);
            }
            j.end_array();
            j.end_object();
        }
        j.end_array();
        j.end_object();
        out(&j.finish())?;
    } else {
        let mut text = String::new();
        let mut w = 0;
        for (k, input) in inputs.iter().enumerate() {
            if problems[k].is_empty() {
                let at = match (lines[k], dry) {
                    (Some(line), false) => format!("annotations.jsonl:{line}"),
                    _ => "valid (dry run)".to_string(),
                };
                let _ = writeln!(text, "ok      {at}  {}", record::write_line(&written[w]));
                w += 1;
            } else {
                for p in &problems[k] {
                    let _ = writeln!(text, "refused {}: {p}", input.label);
                }
            }
            for h in &hints[k] {
                let _ = writeln!(text, "hint    {}: {h}", input.label);
            }
        }
        let _ = writeln!(
            text,
            "{} written, {refused} refused{}",
            if dry { 0 } else { written.len() },
            if dry { " (dry run: nothing written)" } else { "" }
        );
        out(&text)?;
    }
    Ok(if refused == 0 { ExitCode::SUCCESS } else { ExitCode::from(EXIT_FAILURES) })
}

/// Advice about a valid record: a signature named otherwise than the function.
fn record_hints(session: &Session, r: &Record) -> Vec<String> {
    let mut hints = Vec::new();
    if let (Subject::Func(a), Some((_, sig))) = (&r.subject, r.props.iter().find(|p| p.0 == Prop::Sig)) {
        let named = r.props.iter().any(|p| p.0 == Prop::Name);
        let sig_name = sig
            .split('(')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .last()
            .unwrap_or("")
            .trim_start_matches('*');
        if let Some(id) = session.program().function_at(Va(*a)) {
            let current = session.names().function(id).to_string();
            if !named && !sig_name.is_empty() && sig_name != current {
                hints.push(format!(
                    "the signature names the function `{sig_name}`, its name is `{current}`: a `sig` does not rename; add --name {sig_name}"
                ));
            }
        }
    }
    hints
}

/// The function whose entry is `va`, else the one whose blocks hold it.
fn function_containing(session: &Session, va: u64) -> Option<FuncId> {
    session.select(fd_pipeline::Selector::Address(Va(va))).ok()
}

/// `annotate FILE types --decl "..."`: appends declarations to `types.h` when the result reads
/// without new errors.
fn annotate_types(args: &Args, dir: &Path) -> Result<ExitCode, Failure> {
    let Some(decl) = args.value("--decl") else {
        return Err(usage_error("annotate types: give the declarations with --decl \"struct X { ... };\""));
    };
    let session = bare_session(args)?;
    let (project, _) = read_project(args, &session, dir)?;
    let path = dir.join(fd_project::TYPES_FILE);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let annotations = std::fs::read_to_string(dir.join(fd_project::ANNOTATIONS_FILE)).unwrap_or_default();
    let mut new = old.clone();
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    let first_new_line = new.lines().count() as u32 + 1;
    new.push_str(decl.trim_end());
    new.push('\n');
    let abi = fd_pipeline::abi_of(session.image());
    let before = Project::from_texts(dir.to_path_buf(), project.meta.clone(), abi, &old, &annotations);
    let after = Project::from_texts(dir.to_path_buf(), project.meta.clone(), abi, &new, &annotations);
    let count = |p: &Project| p.problems.iter().filter(|x| x.level == Level::Error).count();
    let fresh: Vec<&Problem> = after
        .problems
        .iter()
        .filter(|p| p.level == Level::Error && (p.file != fd_project::TYPES_FILE || p.line >= first_new_line))
        .collect();
    if count(&after) > count(&before) || !fresh.is_empty() {
        let mut message = String::from("the declarations were not added:");
        for p in &fresh {
            let line = if p.file == fd_project::TYPES_FILE {
                p.line.saturating_sub(first_new_line) + 1
            } else {
                p.line
            };
            let _ = write!(message, "\n  {} (line {line} of --decl): {}", p.code, p.message);
        }
        if fresh.is_empty() {
            message.push_str(
                "\n  they make other records fail: run `fast-decomp project check` after adding them by hand",
            );
        }
        return Err(failure(message));
    }
    let added: Vec<String> = after
        .types
        .user_types()
        .filter(|(n, k)| !project.types.user_types().any(|(m, l)| m == *n && l == *k))
        .map(|(n, k)| format!("{k} {n}"))
        .collect();
    if args.has("--dry-run") {
        out(&format!("valid (dry run): would add {}\n", added.join(", ")))?;
        return Ok(ExitCode::SUCCESS);
    }
    std::fs::write(&path, new).map_err(|e| failure(format!("cannot write {}: {e}", path.display())))?;
    out(&format!(
        "ok      types.h:{first_new_line}  added {}\n",
        if added.is_empty() { "nothing new".to_string() } else { added.join(", ") }
    ))?;
    Ok(ExitCode::SUCCESS)
}
