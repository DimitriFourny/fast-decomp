//! A large synthetic project for scale tests (`docs/reference/PROJECT.md`, "Measured"): names for every
//! function up to a count (their own name where they have one, `fn_<hex>` otherwise), `sig`s of
//! the class model's methods taking `struct <Class> *this`, and structures named like classes
//! with members every 8 bytes.
//!
//! ```sh
//! fast-decomp project init BIN
//! cargo run --release -p fd-pipeline --example synthetic_project -- BIN BIN.fdproj [functions] [sigs] [structs] [fields per struct]
//! ```

use std::fmt::Write as _;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!(
            "usage: synthetic_project BIN PROJECT_DIR [functions 50000] [sigs 5000] [structs 2000] [fields 10]"
        );
        std::process::exit(2);
    }
    let number = |k: usize, default: usize| args.get(k).and_then(|a| a.parse().ok()).unwrap_or(default);
    let (functions, sigs, structs, fields) =
        (number(2, 50_000), number(3, 5_000), number(4, 2_000), number(5, 10));
    let clock = Instant::now();
    let session = fd_pipeline::open(&args[0], &fd_pipeline::Options::default()).expect("open the binary");
    let names = session.names();
    let index = session.class_index();
    eprintln!("opened in {:.2} s", clock.elapsed().as_secs_f64());
    // Structures named like classes whose names are identifiers (qualified ones allowed).
    let mut types = String::from("/* Synthetic project (synthetic_project). */\n\n");
    let mut struct_names = Vec::new();
    for c in index.ids() {
        if struct_names.len() >= structs {
            break;
        }
        let class = index.class(c);
        let name: &str = &class.name;
        if name.is_empty()
            || name.starts_with("class_")
            || !name.split("::").all(|p| {
                p.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            || index.find(name).len() != 1
        {
            continue;
        }
        let size = class.size.map_or(8 + 8 * fields as u32, |s| s.max(8 + 8 * fields as u32));
        let _ = writeln!(types, "struct {name} @size({size:#x}) {{");
        for k in 0..fields {
            let _ = writeln!(types, "    uint64_t m{k} @ {:#x};", 8 + 8 * k);
        }
        types.push_str("};\n\n");
        struct_names.push((c, name.to_string()));
    }
    let mut annotations = String::new();
    let mut sig_count = 0;
    let mut named = 0;
    for f in session.functions() {
        if named >= functions {
            break;
        }
        let program = session.program();
        if program.function(f.id).thunk_import().is_some() {
            continue;
        }
        let display = match names.function(f.id) {
            fd_pipeline::FuncName::Sub(va) => format!("fn_{:x}", va.0),
            n => {
                let text = n.to_string();
                if fd_pipeline::fd_project::record::valid_name(
                    &fd_pipeline::fd_project::Subject::Func(0),
                    &text,
                ) {
                    text
                } else {
                    format!("fn_{:x}", f.entry.0)
                }
            }
        };
        let _ = write!(
            annotations,
            "{{\"func\":\"{:#x}\",\"name\":{}",
            f.entry.0,
            fd_pipeline::fd_project::json::quote(&display)
        );
        if sig_count < sigs {
            let class = index.roles(f.entry.0).find_map(|r| match r {
                fd_classes::Role::Slot { class, .. } => Some(class),
                _ => None,
            });
            if let Some(c) = class
                && let Some((_, cname)) = struct_names.iter().find(|s| s.0 == c)
            {
                let ident = cname.rsplit("::").next().unwrap_or(cname);
                let _ = write!(
                    annotations,
                    ",\"sig\":\"uint64_t {}_m(struct {} *this, int64_t a)\"",
                    ident, cname
                );
                sig_count += 1;
            }
        }
        annotations.push_str(",\"by\":\"synthetic\"}\n");
        named += 1;
    }
    let dir = std::path::Path::new(&args[1]);
    std::fs::write(dir.join("types.h"), &types).expect("write types.h");
    std::fs::write(dir.join("annotations.jsonl"), &annotations).expect("write annotations.jsonl");
    eprintln!(
        "{named} names, {sig_count} signatures, {} structures with {} members; {} + {} bytes",
        struct_names.len(),
        struct_names.len() * fields,
        annotations.len(),
        types.len()
    );
    // Reading it back, alone.
    let abi = fd_pipeline::abi_of(session.image());
    let mut best = f64::MAX;
    for _ in 0..5 {
        let clock = Instant::now();
        let project = fd_pipeline::fd_project::Project::load(dir, abi).expect("read the project");
        best = best.min(clock.elapsed().as_secs_f64());
        assert_eq!(project.errors().count(), 0, "{:?}", project.errors().take(5).collect::<Vec<_>>());
    }
    eprintln!("Project::load: {:.1} ms (best of 5)", best * 1e3);
}
