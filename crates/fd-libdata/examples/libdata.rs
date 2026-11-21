//! Inspect the embedded library data.
//!
//!   cargo run --release -p fd-libdata --example libdata -- stats
//!   cargo run --release -p fd-libdata --example libdata -- cold win64
//!   cargo run -p fd-libdata --example libdata -- lookup win64 CreateFileW KERNEL32.dll
//!   cargo run -p fd-libdata --example libdata -- record sysv-amd64 "struct stat"

use std::time::Instant;

use fd_libdata::{Abi, Library, sources};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["stats"] => stats(),
        ["cold", abi_name] => {
            // Run in a fresh process: the first build pays for untouched memory.
            let start = Instant::now();
            let library = Library::build(abi(abi_name), sources());
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            println!("{abi_name}: first index build {elapsed:.2} ms, {} functions", library.function_count());
        }
        ["lookup", abi, name] => lookup(abi, name, None),
        ["lookup", abi, name, library] => lookup(abi, name, Some(library)),
        ["record", abi, name] => record(abi, name),
        _ => eprintln!(
            "usage: libdata stats | cold <abi> | lookup <abi> <import name> [library] | record <abi> <name>"
        ),
    }
}

fn abi(name: &str) -> Abi {
    Abi::from_name(name).unwrap_or_else(|| {
        eprintln!("unknown ABI {name}: expected win64, sysv-amd64 or darwin-arm64");
        std::process::exit(2)
    })
}

/// Table sizes, the time to build each ABI's index from the embedded text, and the time to
/// decode every table of the ABI (lookups decode only the families they touch).
fn stats() {
    let bytes: usize = sources().iter().map(|source| source.text.len()).sum();
    println!("{} data files, {} KiB of text", sources().len(), bytes / 1024);
    for abi in Abi::ALL {
        let median = |mut times: Vec<f64>| {
            times.sort_by(f64::total_cmp);
            (times[times.len() / 2], times[0])
        };
        let mut build = Vec::new();
        let mut decode = Vec::new();
        for _ in 0..21 {
            let start = Instant::now();
            let library = Library::build(abi, sources());
            build.push(start.elapsed().as_secs_f64() * 1e3);
            let start = Instant::now();
            let errors = library.validate();
            decode.push(start.elapsed().as_secs_f64() * 1e3);
            std::hint::black_box((library, errors));
        }
        let library = Library::build(abi, sources());
        let errors = library.validate();
        let (build, build_min) = median(build);
        let (decode, decode_min) = median(decode);
        println!(
            "{:13} index {build:.2} ms (min {build_min:.2}), decode everything {decode:.2} ms (min {decode_min:.2}): \
             {} families, {} prototypes ({} noreturn), {} variables, {} records, {} data errors",
            abi.name(),
            library.families().count(),
            library.prototypes().count(),
            library.prototypes().filter(|prototype| prototype.noreturn).count(),
            library.variables().count(),
            library.records().len(),
            errors.len(),
        );
        for error in errors.iter().take(10) {
            println!("  {}:{}: {}", error.file, error.line, error.message);
        }
    }
}

fn lookup(abi_name: &str, name: &str, library_name: Option<&str>) {
    let library = Library::for_abi(abi(abi_name));
    match library.lookup(name, library_name) {
        Some(prototype) => {
            println!("{};", library.declaration(prototype));
            println!(
                "  family {}, header {}, {}{}{}",
                library.family(prototype),
                library.header(prototype),
                library.provenance(prototype),
                if prototype.noreturn { ", noreturn" } else { "" },
                if prototype.variadic { ", variadic" } else { "" },
            );
            for (index, param) in library.params(prototype).iter().enumerate() {
                if let Some(set) = library.constant_set(prototype.name, index) {
                    let names: Vec<&str> = set.names(64).map(|(name, _)| name).collect();
                    println!("  parameter {} `{}` takes: {}", index, param.name, names.join(" "));
                }
            }
        }
        None => match library.variable(name, library_name) {
            Some(variable) => println!(
                "extern {};  // {} {}",
                library.variable_types(variable).display_named(variable.ty, variable.name),
                library.variable_family(variable),
                library.variable_header(variable)
            ),
            None => println!("no declaration (noreturn: {})", library.is_noreturn(name, library_name)),
        },
    }
}

fn record(abi_name: &str, name: &str) {
    let library = Library::for_abi(abi(abi_name));
    let Some(record) = library.record(name) else {
        println!("no record {name}");
        return;
    };
    println!(
        "{} {{ // {}, size {:?}, align {:?}, {}",
        record.name,
        if record.is_union { "union" } else { "struct" },
        record.size,
        record.align,
        library.record_header(record)
    );
    for field in library.fields(record) {
        println!("  {:#06x} {};", field.offset, library.record_types().display_named(field.ty, field.name));
    }
}
