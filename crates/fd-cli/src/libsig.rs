//! `fast-decomp libsig build | merge | info | match`: library signature files
//! (docs/internals/LIBID.md, docs/reference/CLI.md).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use fd_pipeline::fd_libid::file::{SigFile, merge};
use fd_pipeline::libsig::{LibsigOptions, Recognition};
use fd_pipeline::{Options, Session};

pub const USAGE: &str = "\
usage: fast-decomp libsig build FILE --pdb PDB [--whole LIBRARY] [--own-std] -o OUT [--origin TEXT] [--jobs N]
       fast-decomp libsig build FILE (--archive LIB.a ... | --all-symbols) --library NAME -o OUT [--origin TEXT]
       fast-decomp libsig merge -o OUT [--library LIB,...] IN.libsig ...
       fast-decomp libsig info IN.libsig ...
       fast-decomp libsig match FILE [--sig IN.libsig ...] [--only] [--truth PDB] [--wrong] [--list] [--jobs N]

build   writes a signature file from a program with names: a PE and its PDB (library code is
        what the PDB's modules say came from the toolset's runtime libraries; --whole makes every
        function library code of that name, for a runtime DLL's own PDB; --own-std adds the
        standard library's template instances compiled into the program's own objects, as
        library `std`, for measurements), or an image with
        symbols and the static archives that define the library functions (--archive, any
        number; --all-symbols: every named function).
merge   combines files; equal entries are kept once, entries of several names for one signature
        stay as a group that names nothing, own-code entries no library entry resembles go;
        --library keeps the entries of these libraries only (`libucrt` for a UCRT file).
info    describes files: toolsets, builds, origin, entries, names, libraries, size.
match   lists what the signature files recognise in FILE (its debug information ignored): the
        files found as a run finds them, or --sig files too (--only: those alone); --truth PDB
        prints the precision and recall against that PDB instead, --wrong the wrong names.
";

struct Args {
    positionals: Vec<String>,
    flags: Vec<(String, String)>,
}

impl Args {
    fn value(&self, flag: &str) -> Option<&str> {
        self.flags.iter().find(|f| f.0 == flag).map(|f| f.1.as_str())
    }

    fn values(&self, flag: &str) -> Vec<&str> {
        self.flags.iter().filter(|f| f.0 == flag).map(|f| f.1.as_str()).collect()
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f.0 == flag)
    }
}

const VALUE_FLAGS: &[&str] =
    &["--pdb", "--whole", "-o", "--origin", "--jobs", "--archive", "--library", "--sig", "--truth"];
const BOOL_FLAGS: &[&str] = &["--all-symbols", "--only", "--wrong", "--list", "--own-std"];

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut args = Args { positionals: Vec::new(), flags: Vec::new() };
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        if VALUE_FLAGS.contains(&a.as_str()) {
            let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
            args.flags.push((a.clone(), v.clone()));
        } else if BOOL_FLAGS.contains(&a.as_str()) {
            args.flags.push((a.clone(), String::new()));
        } else if a.starts_with('-') {
            return Err(format!("unknown option `{a}`"));
        } else {
            args.positionals.push(a.clone());
        }
    }
    Ok(args)
}

/// Runs `libsig ...` (`argv` after `libsig`): exit code, or the message of a usage error.
/// Writes to standard output; a closed pipe (`| head`) ends the program quietly.
fn print(text: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    if let Err(e) = stdout.write_all(text.as_bytes()).and_then(|_| stdout.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        eprintln!("fast-decomp: cannot write the output: {e}");
        std::process::exit(1);
    }
}

pub fn main(argv: &[String]) -> Result<ExitCode, (String, u8)> {
    let usage = |m: String| (format!("{m}\n\n{USAGE}"), 2u8);
    let Some(sub) = argv.first() else { return Err(usage("libsig: give a subcommand".to_string())) };
    if matches!(sub.as_str(), "--help" | "-h" | "help") || argv.iter().any(|a| a == "--help" || a == "-h") {
        print(USAGE);
        return Ok(ExitCode::SUCCESS);
    }
    let args = parse(&argv[1..]).map_err(|m| usage(format!("libsig {sub}: {m}")))?;
    let fail = |m: String| (m, 2u8);
    match sub.as_str() {
        "build" => build(&args).map_err(fail),
        "merge" => merge_cmd(&args).map_err(fail),
        "info" => info(&args).map_err(fail),
        "match" => match_cmd(&args).map_err(fail),
        other => Err(usage(format!("libsig: unknown subcommand `{other}`"))),
    }
}

fn jobs(args: &Args) -> Result<usize, String> {
    args.value("--jobs").map_or(Ok(0), |j| j.parse().map_err(|_| format!("--jobs: not a number: {j}")))
}

fn open(file: &str, args: &Args) -> Result<Session, String> {
    let options = Options {
        jobs: jobs(args)?,
        no_debug: true,
        libsig: LibsigOptions { off: true, ..LibsigOptions::default() },
        ..Options::default()
    };
    fd_pipeline::open(file, &options).map_err(|e| format!("{file}: {e}"))
}

fn read(path: &str) -> Result<SigFile, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    SigFile::parse(std::borrow::Cow::Owned(bytes)).map_err(|e| format!("{path}: {e}"))
}

fn one_file<'a>(args: &'a Args, what: &str) -> Result<&'a str, String> {
    match args.positionals.as_slice() {
        [file] => Ok(file),
        [] => Err(format!("libsig {what}: no FILE given")),
        _ => Err(format!("libsig {what}: one FILE only")),
    }
}

fn build(args: &Args) -> Result<ExitCode, String> {
    let file = one_file(args, "build")?;
    let out = args.value("-o").ok_or("libsig build: -o OUT is required")?;
    let session = open(file, args)?;
    let leaf =
        std::path::Path::new(file).file_name().map_or(file.to_string(), |f| f.to_string_lossy().into_owned());
    let (mut builder, stats) = if let Some(pdb) = args.value("--pdb") {
        let origin = args.value("--origin").map_or_else(|| format!("{leaf} with its PDB"), str::to_string);
        fd_pipeline::libsig::build_from_pdb(
            &session,
            pdb.as_ref(),
            args.value("--whole"),
            args.has("--own-std"),
            &origin,
        )?
    } else {
        let library = args
            .value("--library")
            .ok_or("libsig build: --pdb, or --library with --archive or --all-symbols")?;
        let archives: Vec<PathBuf> = args.values("--archive").into_iter().map(PathBuf::from).collect();
        if archives.is_empty() && !args.has("--all-symbols") {
            return Err(
                "libsig build: --archive LIB or --all-symbols says which functions are the library's".into(),
            );
        }
        let family = fd_pipeline::fd_libid::toolset::identify(session.image()).family;
        let origin =
            args.value("--origin").map_or_else(|| format!("{leaf} with its symbols"), str::to_string);
        fd_pipeline::libsig::build_from_symbols(
            &session,
            &archives,
            args.has("--all-symbols"),
            library,
            family,
            &origin,
        )?
    };
    let bytes = builder.write();
    std::fs::write(out, &bytes).map_err(|e| format!("{out}: {e}"))?;
    print(&format!(
        "{out}: {} library entries, {} own-code entries written ({} entries after merging equal ones, {} bytes)\n",
        stats.library_functions,
        stats.own_entries,
        builder.entries.len(),
        bytes.len()
    ));
    Ok(ExitCode::SUCCESS)
}

fn merge_cmd(args: &Args) -> Result<ExitCode, String> {
    let out = args.value("-o").ok_or("libsig merge: -o OUT is required")?;
    if args.positionals.is_empty() {
        return Err("libsig merge: no input files".into());
    }
    let files = args.positionals.iter().map(|p| read(p)).collect::<Result<Vec<_>, _>>()?;
    let refs: Vec<&SigFile> = files.iter().collect();
    let (mut builder, stats) = merge(&refs);
    if let Some(keep) = args.value("--library") {
        let keep: Vec<&str> = keep.split(',').filter(|l| !l.is_empty()).collect();
        builder.retain_libraries(&keep);
    }
    let bytes = builder.write();
    std::fs::write(out, &bytes).map_err(|e| format!("{out}: {e}"))?;
    print(&format!(
        "{out}: {} entries read, {} equal ones kept once, {} own-code entries dropped, {} signatures with several names; {} entries, {} bytes\n",
        stats.read,
        stats.duplicates,
        stats.own_dropped,
        stats.conflicts,
        builder.entries.len(),
        bytes.len()
    ));
    Ok(ExitCode::SUCCESS)
}

fn info(args: &Args) -> Result<ExitCode, String> {
    if args.positionals.is_empty() {
        return Err("libsig info: no input files".into());
    }
    let mut s = String::new();
    for path in &args.positionals {
        let f = read(path)?;
        let own = f.entries().iter().filter(|e| e.flags & fd_pipeline::fd_libid::file::OWN != 0).count();
        let mut libs: Vec<(String, usize)> = Vec::new();
        for e in f.entries().iter().filter(|e| e.flags & fd_pipeline::fd_libid::file::OWN == 0) {
            let lib = f.library(e.library).to_string();
            match libs.iter_mut().find(|l| l.0 == lib) {
                Some(l) => l.1 += 1,
                None => libs.push((lib, 1)),
            }
        }
        libs.sort();
        let _ = writeln!(s, "{path}: format {}, {} bytes", fd_pipeline::fd_libid::file::VERSION, f.size());
        let m = &f.meta;
        let _ = writeln!(
            s,
            "  family {}, component {}; toolsets {}; builds {}",
            m.family,
            m.component,
            m.toolsets.join(" "),
            m.builds.join(" ")
        );
        let _ = writeln!(
            s,
            "  {} entries: {} library, {} own code; {} names",
            f.entries().len(),
            f.entries().len() - own,
            own,
            f.num_names()
        );
        for (lib, n) in libs {
            let _ = writeln!(s, "  library {}: {n} entries", if lib.is_empty() { "-" } else { &lib });
        }
        for o in &f.meta.origin {
            let _ = writeln!(s, "  origin: {o}");
        }
    }
    print(&s);
    Ok(ExitCode::SUCCESS)
}

fn match_cmd(args: &Args) -> Result<ExitCode, String> {
    let file = one_file(args, "match")?;
    let session = open(file, args)?;
    let options = LibsigOptions {
        off: false,
        files: args.values("--sig").into_iter().map(PathBuf::from).collect(),
        only_files: args.has("--only"),
    };
    let mut messages = Vec::new();
    let recognition = fd_pipeline::libsig::recognize_with(&session, &options, &mut messages);
    for m in &messages {
        eprintln!("fast-decomp: {m}");
    }
    let toolset = fd_pipeline::fd_libid::toolset::identify(session.image());
    let mut s = String::new();
    let _ = writeln!(s, "{file}: {}", toolset.describe());
    let Some(r) = recognition else {
        let _ = writeln!(s, "no signature file applies");
        print(&s);
        return Ok(ExitCode::SUCCESS);
    };
    describe_use(&mut s, &r);
    if let Some(pdb) = args.value("--truth") {
        let truth = fd_pipeline::libsig::truth(&session, pdb.as_ref())?;
        let files = r.used_files();
        let eval = fd_pipeline::fd_libid::truth::evaluate(
            session.program(),
            &files,
            &r.matches,
            &truth,
            r.sigs.as_ref(),
        );
        s.push_str(&eval.table());
        if args.has("--wrong") {
            for (id, given, truth) in &eval.wrong {
                let f = session.program().function(*id);
                let _ = writeln!(s, "wrong {} {} bytes: {given} (PDB: {truth})", f.entry(), f.code_size());
            }
        }
    }
    if args.has("--list") || args.value("--truth").is_none() {
        for f in session.program().functions() {
            if let Some(n) = r.name(f.id()) {
                let _ = writeln!(
                    s,
                    "{}\t{}\t{}\t{}\t{}",
                    f.entry(),
                    f.code_size(),
                    n.name,
                    n.library,
                    fd_pipeline::libsig::evidence_text(n.evidence)
                );
            } else if let Some((cands, own)) = r.candidates(f.id()) {
                let _ = writeln!(
                    s,
                    "{}\t{}\t?\t{}{}",
                    f.entry(),
                    f.code_size(),
                    cands.join(" | "),
                    if own { " | (program code)" } else { "" }
                );
            }
        }
    }
    print(&s);
    Ok(ExitCode::SUCCESS)
}

fn describe_use(s: &mut String, r: &Recognition) {
    let _ = writeln!(s, "files: {} found; used:", r.found.len());
    for &(i, rule) in &r.used {
        let f = &r.found[i];
        let m = &f.file.meta;
        let _ = writeln!(s, "  {} ({} {}; {})", f.origin, m.component, m.toolsets.join(" "), rule.describe());
    }
    let _ = writeln!(
        s,
        "{} functions named, {} with candidates only; {:.1} ms",
        r.matches.named.len(),
        r.matches.ambiguous.len(),
        r.time.as_secs_f64() * 1e3
    );
}
