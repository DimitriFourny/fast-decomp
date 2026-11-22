//! Builds a session's name table and prints its wall and CPU time (all threads of the process)
//! and the name counts: what demangling every name of an image costs.
//!
//! `cargo run --release -p fd-pipeline --example names_bench -- FILE [--jobs N] [--pdb PATH]`

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: names_bench FILE [--jobs N] [--pdb PATH]");
        std::process::exit(2);
    };
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    let jobs = value("--jobs").and_then(|v| v.parse().ok()).unwrap_or(0);
    let options = fd_pipeline::Options { jobs, pdb: value("--pdb").map(Into::into), ..Default::default() };
    let session = fd_pipeline::open(path, &options).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(2);
    });
    let cpu = fd_pipeline::process_cpu_nanos();
    let clock = Instant::now();
    let names = session.names();
    let wall = clock.elapsed();
    let cpu = fd_pipeline::process_cpu_nanos().zip(cpu).map(|(after, before)| after.saturating_sub(before));
    let mut named = 0;
    let mut mangled = 0;
    for f in session.functions() {
        if let Some(forms) = names.function_name(f.id).forms {
            named += 1;
            mangled += usize::from(forms.scheme != fd_pipeline::fd_names::Scheme::Plain);
        }
    }
    println!(
        "{path}: {} functions, {named} named ({mangled} demangled); name table {:.1} ms wall, {} CPU on {} threads; debug read at open {:.1} ms",
        session.functions().len(),
        wall.as_secs_f64() * 1e3,
        cpu.map_or_else(|| "unknown".to_string(), |ns| format!("{:.1} ms", ns as f64 / 1e6)),
        session.threads(),
        session.debug_time().as_secs_f64() * 1e3
    );
}
