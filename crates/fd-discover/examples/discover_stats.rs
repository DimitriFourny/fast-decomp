//! Runs discovery on one file and prints its counters and timings.
//!
//! ```text
//! cargo run --release -p fd-discover --example discover_stats -- FILE [--threads N] [--repeat N]
//!     [--no-hints] [--no-pointers] [--no-gaps] [--proven-tables-only] [--functions] [--diagnostics] [--unresolved]
//! ```

use std::time::Instant;

use fd_discover::{Options, Program, Source, Timings, discover_timed};
use fd_image::Image;

fn usage() -> ! {
    eprintln!(
        "usage: discover_stats FILE [--threads N] [--repeat N] [--no-hints] [--no-pointers] [--no-gaps] \
         [--functions] [--diagnostics] [--unresolved]"
    );
    std::process::exit(2)
}

/// User and system CPU seconds of this process.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // Fields 14 and 15 (after the parenthesised command name) are utime and stime in ticks.
    let after = stat.rsplit(')').next().unwrap_or("");
    let fields: Vec<&str> = after.split_whitespace().collect();
    let ticks = |i: usize| fields.get(i).and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}

fn peak_rss_mb() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap_or("");
    line.split_whitespace().nth(1).and_then(|kb| kb.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut file = None;
    let (mut threads, mut repeat) = (None, 1usize);
    let (mut hints, mut pointers, mut gaps, mut unproven) = (true, true, true, true);
    let (mut list, mut diagnostics, mut unresolved) = (false, false, false);
    while let Some(arg) = args.next() {
        let mut number = || args.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or_else(|| usage());
        match arg.as_str() {
            "--threads" => threads = Some(number()),
            "--repeat" => repeat = number().max(1),
            "--no-hints" => hints = false,
            "--no-pointers" => pointers = false,
            "--no-gaps" => gaps = false,
            "--proven-tables-only" => unproven = false,
            "--functions" => list = true,
            "--diagnostics" => diagnostics = true,
            "--unresolved" => unresolved = true,
            _ if file.is_none() && !arg.starts_with("--") => file = Some(arg),
            _ => usage(),
        }
    }
    let Some(file) = file else { usage() };
    let load_start = Instant::now();
    let image = match Image::open(&file) {
        Ok(image) => image,
        Err(error) => {
            eprintln!("{file}: {error}");
            std::process::exit(1);
        }
    };
    let load = load_start.elapsed();
    let abi = match image.abi() {
        fd_image::Abi::Win64 => fd_libdata::Abi::Win64,
        fd_image::Abi::SysV => fd_libdata::Abi::SysV,
        fd_image::Abi::Darwin => fd_libdata::Abi::DarwinArm64,
    };
    let library = fd_libdata::Library::for_abi(abi);
    let noreturn_import = |name: &str, lib: Option<&str>| library.is_noreturn(name, lib);
    let noreturn_symbol = |name: &str| library.is_noreturn_symbol(name);
    let options = Options {
        noreturn_import: &noreturn_import,
        noreturn_symbol: Some(&noreturn_symbol),
        use_hints: hints,
        unproven_tables: unproven,
        pointer_scan: pointers,
        gap_scan: gaps,
        ..Options::default()
    };
    let pool =
        rayon::ThreadPoolBuilder::new().num_threads(threads.unwrap_or(0)).build().expect("thread pool");
    let mut best = f64::INFINITY;
    let mut cpu = 0.0;
    let mut program = None;
    for _ in 0..repeat {
        let (cpu_before, start) = (cpu_seconds(), Instant::now());
        let result = pool.install(|| discover_timed(&image, &options));
        let wall = start.elapsed().as_secs_f64();
        if wall < best {
            best = wall;
            cpu = cpu_seconds() - cpu_before;
        }
        match result {
            Ok(found) => program = Some(found),
            Err(error) => {
                eprintln!("{file}: {error}");
                std::process::exit(1);
            }
        }
    }
    let (program, timings) = program.expect("at least one run");
    report(&file, &program, pool.current_num_threads(), load.as_secs_f64(), best, cpu);
    phases(&timings);
    if list {
        for f in program.functions() {
            println!(
                "{:#x} {:>7} {:>5} {:<11} {}{}{}",
                f.entry().0,
                f.code_size(),
                f.num_blocks(),
                f.source().name(),
                f.name().unwrap_or("-"),
                if f.is_noreturn() { " noreturn" } else { "" },
                if f.thunk_import().is_some() { " thunk" } else { "" },
            );
        }
    }
    if diagnostics || unresolved {
        for d in program.diagnostics() {
            if diagnostics || d.code == fd_core::DiagCode::UnresolvedIndirectJump {
                println!("{:#x} {} {}", d.va.map_or(0, |va| va.0), d.code.name(), d.message);
            }
        }
    }
}

fn report(file: &str, program: &Program, threads: usize, load: f64, wall: f64, cpu: f64) {
    let s = program.stats();
    println!("file                     {file}");
    println!("threads                  {threads}");
    println!("load                     {:.3} ms", load * 1e3);
    println!("discover wall            {:.3} ms (best run)", wall * 1e3);
    println!("discover cpu             {:.3} ms", cpu * 1e3);
    println!("peak rss                 {:.1} MB", peak_rss_mb());
    println!("fingerprint              {:016x}", program.fingerprint());
    println!("functions                {}", s.functions);
    for source in Source::ALL {
        let n = s.by_source[source as usize];
        if n > 0 {
            println!("  {:<22} {n}", source.name());
        }
    }
    println!("  noreturn               {}", s.noreturn_functions);
    println!("  import thunks          {}", s.import_thunks);
    println!("blocks                   {}", s.blocks);
    println!("instructions             {}", s.instructions);
    println!(
        "instructions decoded     {} ({:.2}x)",
        s.instructions_decoded,
        ratio(s.instructions_decoded, s.instructions)
    );
    println!("  per second (wall)      {:.1} M", s.instructions_decoded as f64 / wall / 1e6);
    println!("  per cpu second         {:.1} M", s.instructions_decoded as f64 / cpu.max(1e-9) / 1e6);
    println!("explorations             {}", s.explorations);
    println!("call sites               {}", s.call_sites);
    println!("import sites             {}", s.import_sites);
    println!("code bytes               {}", s.code_bytes);
    let percent = |n: u64| 100.0 * ratio(n, s.code_bytes);
    println!("  in functions           {} ({:.2}%)", s.bytes_in_functions, percent(s.bytes_in_functions));
    println!("  padding                {} ({:.2}%)", s.bytes_padding, percent(s.bytes_padding));
    println!("  data                   {} ({:.2}%)", s.bytes_data, percent(s.bytes_data));
    println!("  unreached in functions {} ({:.2}%)", s.bytes_unreached, percent(s.bytes_unreached));
    println!("  after noreturn calls   {} ({:.2}%)", s.bytes_unreachable, percent(s.bytes_unreachable));
    println!("  linker stubs           {} ({:.2}%)", s.bytes_linker_stubs, percent(s.bytes_linker_stubs));
    println!("  unexplained            {} ({:.2}%)", s.bytes_unexplained, percent(s.bytes_unexplained));
    println!("jump tables              {} ({} with unproven bound)", s.jump_tables, s.jump_tables_unproven);
    println!("unresolved indirect jmp  {} table-like, {} other", s.unresolved_table_like, s.unresolved_other);
    println!("import tail jumps        {}", s.import_tail_jumps);
    println!("invalid blocks           {}", s.invalid_blocks);
    println!("unknown-flow blocks      {}", s.unknown_blocks);
    println!("merged fragments         {}", s.merged_fragments);
    println!("interior calls           {}", s.interior_calls);
    println!("rejected candidates      {}", s.rejected_candidates);
    println!("diagnostics              {}", program.diagnostics().len());
}

fn phases(timings: &Timings) {
    println!("phases (last run)");
    for (name, seconds, runs) in &timings.phases {
        println!("  {name:<22} {:>9.3} ms in {runs} runs", seconds * 1e3);
    }
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}
