//! Demangles every name of a file (one per line) and prints `raw`, `full`, `short`,
//! `identifier`, `scheme`, `kind`, tab-separated; with `--full`, only the full form (to compare
//! with `c++filt`); with `--time`, the time per name.
//!
//! `cargo run --release -p fd-names --example demangle -- NAMES [--full] [--time] [--format elf|pe|macho]`

use std::time::Instant;

use fd_names::{Demangler, Format, split_version};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: demangle NAMES [--full] [--time] [--format elf|pe|macho]");
        std::process::exit(2);
    };
    let format =
        match args.iter().position(|a| a == "--format").and_then(|i| args.get(i + 1)).map(String::as_str) {
            Some("pe") => Format::Pe,
            Some("macho") => Format::MachO,
            _ => Format::Elf,
        };
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(2);
    });
    let names: Vec<&str> = text.lines().collect();
    let mut d = Demangler::new();
    if args.iter().any(|a| a == "--time") {
        for round in 0..3 {
            let clock = Instant::now();
            let mut bytes = 0;
            for name in &names {
                let n = d.demangle(name, format);
                bytes += n.full.len() + n.short.len() + n.ident.len();
            }
            let t = clock.elapsed();
            eprintln!(
                "round {round}: {} names in {:.1} ms ({:.2} us/name), {bytes} bytes",
                names.len(),
                t.as_secs_f64() * 1e3,
                t.as_secs_f64() * 1e6 / names.len().max(1) as f64
            );
        }
        return;
    }
    if args.iter().any(|a| a == "--why") {
        for name in &names {
            if let Some(why) = d.itanium_failure(split_version(name).0) {
                println!("{name}\t{why}");
            }
        }
        return;
    }
    let full_only = args.iter().any(|a| a == "--full");
    let mut out = String::new();
    for name in &names {
        let n = d.demangle(name, format);
        if full_only {
            out.push_str(n.full);
        } else {
            let kinds: Vec<&str> = n.kind.names().collect();
            out.push_str(&format!(
                "{name}\t{}\t{}\t{}\t{}\t{}\t{}",
                n.full,
                n.short,
                n.ident,
                n.params,
                n.scheme.name(),
                kinds.join(",")
            ));
        }
        out.push('\n');
    }
    print!("{out}");
}
