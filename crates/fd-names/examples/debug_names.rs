//! Prints the names a PDB gives: counts, then every function (`--functions`) with its
//! parameters.
//!
//! `cargo run --release -p fd-names --example debug_names -- FILE.pdb [--functions] [--base 0x140000000]`

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: debug_names FILE.pdb [--functions] [--base VA]");
        std::process::exit(2);
    };
    let base = args
        .iter()
        .position(|a| a == "--base")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0x1_4000_0000);
    let data = std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(2);
    });
    let clock = std::time::Instant::now();
    if data.starts_with(b"\x7fELF") {
        match fd_names::dwarf::read(&data) {
            Ok(info) => print(&info, clock, &args),
            Err(e) => {
                eprintln!("{path}: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    match fd_names::pdb::read(&data, base, &[]) {
        Ok((id, info)) => {
            let guid: String = id.guid.iter().map(|b| format!("{b:02x}")).collect();
            println!("guid {guid} age {}", id.age);
            print(&info, clock, &args);
        }
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    }
}

fn print(info: &fd_names::debug::DebugInfo, clock: std::time::Instant, args: &[String]) {
    let with_params =
        info.functions.iter().filter(|f| f.params.as_ref().is_some_and(|p| !p.is_empty())).count();
    println!(
        "{} functions ({with_params} with parameters), {} data, read in {:.2} ms",
        info.functions.len(),
        info.data.len(),
        clock.elapsed().as_secs_f64() * 1e3
    );
    for note in &info.notes {
        println!("note: {note}");
    }
    if args.iter().any(|a| a == "--functions") {
        for f in &info.functions {
            let params: Vec<String> =
                f.params.iter().flatten().map(|p| format!("{} {} [{:?}]", p.ty, p.name, p.class)).collect();
            println!(
                "{:#x}\t{}\t{}\t({}{})",
                f.va,
                f.name,
                f.ret,
                params.join(", "),
                if f.variadic { ", ..." } else { "" }
            );
        }
    }
    if args.iter().any(|a| a == "--data") {
        for d in &info.data {
            println!("{:#x}\t{}", d.va, d.name);
        }
    }
}
