//! Inspect the embedded library data.
//!
//!   cargo run --release -p fd-libdata --example libdata -- stats
//!   cargo run -p fd-libdata --example libdata -- lookup win64 CreateFileW KERNEL32.dll
//!   cargo run -p fd-libdata --example libdata -- record sysv-amd64 "struct stat"

use std::time::Instant;

use fd_libdata::{Abi, Library, sources};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["stats"] => stats(),
        ["lookup", abi, name] => lookup(abi, name, None),
        ["lookup", abi, name, library] => lookup(abi, name, Some(library)),
        ["record", abi, name] => record(abi, name),
        _ => eprintln!("usage: libdata stats | lookup <abi> <import name> [library] | record <abi> <name>"),
    }
}

fn abi(name: &str) -> Abi {
    Abi::from_name(name).unwrap_or_else(|| {
        eprintln!("unknown ABI {name}: expected win64, sysv-amd64 or darwin-arm64");
        std::process::exit(2)
    })
}

/// Table sizes and the time to build each ABI's library from the embedded text.
fn stats() {
    let bytes: usize = sources().iter().map(|source| source.text.len()).sum();
    println!("{} data files, {} KiB of text", sources().len(), bytes / 1024);
    for abi in Abi::ALL {
        let mut times: Vec<f64> = (0..21)
            .map(|_| {
                let start = Instant::now();
                let library = Library::build(abi, sources());
                let elapsed = start.elapsed().as_secs_f64() * 1e3;
                std::hint::black_box(library);
                elapsed
            })
            .collect();
        times.sort_by(f64::total_cmp);
        let library = Library::build(abi, sources());
        let noreturn = library.prototypes().iter().filter(|prototype| prototype.noreturn).count();
        println!(
            "{:13} build {:.2} ms (median of 21, min {:.2}): {} prototypes ({} noreturn), {} variables, \
             {} records, {} types, {} data errors",
            abi.name(),
            times[times.len() / 2],
            times[0],
            library.prototypes().len(),
            noreturn,
            library.variables().len(),
            library.records().len(),
            library.types().len(),
            library.data_errors().len(),
        );
        for error in library.data_errors().iter().take(10) {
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
                library.types().display_named(variable.ty, variable.name),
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
        "{} {} // size {:?}, align {:?}, {}",
        if record.is_union { "union" } else { "struct" },
        record.name,
        record.size,
        record.align,
        library.record_header(record)
    );
    for field in library.fields(record) {
        println!("  {:#06x} {};", field.offset, library.types().display_named(field.ty, field.name));
    }
}
