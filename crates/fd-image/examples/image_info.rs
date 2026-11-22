//! Prints what `fd-image` finds in a file, and how long loading took.
//!
//! ```sh
//! cargo run --release --example image_info -- FILE [--dump TABLE]... [--repeat N]
//! ```
//! `TABLE` is one of `mappings`, `sections`, `symbols`, `imports`, `stubs`, `exports`, `pointers`,
//! `hints`, `entries`, `data`. `--repeat N` loads the file N times and reports the fastest run.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use fd_image::{HintSource, Image};

fn main() -> ExitCode {
    let mut path = None;
    let mut dumps = Vec::new();
    let mut repeat = 1u32;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dump" => dumps.extend(args.next()),
            "--repeat" => repeat = args.next().and_then(|n| n.parse().ok()).unwrap_or(1).max(1),
            _ => path = Some(arg),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: image_info FILE [--dump TABLE]... [--repeat N]");
        return ExitCode::FAILURE;
    };

    let mut best = Duration::MAX;
    let mut loaded = None;
    for _ in 0..repeat {
        let start = Instant::now();
        let result = Image::open(&path);
        best = best.min(start.elapsed());
        loaded = Some(result);
    }
    let image = match loaded {
        Some(Ok(image)) => image,
        Some(Err(error)) => {
            eprintln!("{path}: {error}");
            return ExitCode::FAILURE;
        }
        None => return ExitCode::FAILURE,
    };
    summary(&path, &image, best);
    for table in &dumps {
        dump(&image, table);
    }
    ExitCode::SUCCESS
}

fn summary(path: &str, image: &Image, load: Duration) {
    let size = image.data().len();
    println!("{path}");
    println!("  format      {:?} {:?} {:?}, {} bytes", image.format(), image.arch(), image.abi(), size);
    println!(
        "  load time   {:.3} ms ({:.0} MB/s)",
        load.as_secs_f64() * 1e3,
        size as f64 / 1e6 / load.as_secs_f64()
    );
    println!("  image base  {:#x}", image.image_base());
    match image.entry() {
        Some(entry) => {
            println!("  entry       {entry:#x} (+{} other entry points)", image.entry_points().len() - 1)
        }
        None => println!("  entry       none ({} entry points)", image.entry_points().len()),
    }
    let exec: u64 = image.executable_ranges().map(|r| r.bytes.len() as u64).sum();
    println!("  mappings    {} ({} executable bytes)", image.mappings().len(), exec);
    println!("  sections    {}", image.sections().len());
    println!("  symbols     {} (+{} thread-local)", image.symbols().len(), image.tls_symbols().len());
    let stubs = image.import_stubs().count();
    println!(
        "  imports     {} from {} libraries, {} stubs",
        image.imports().len(),
        image.libraries().len(),
        stubs
    );
    println!("  exports     {}", image.exports().len());
    println!(
        "  pointers    {} rebased slots, {} ifunc slots",
        image.pointer_slots().len(),
        image.ifunc_slots().len()
    );
    let hints = image.function_hints();
    let count = |source| hints.iter().filter(|h| h.source == source).count();
    println!(
        "  hints       {} (pdata {}, eh_frame {}, function starts {}, cf guard {}, symbols {}, ifunc {})",
        hints.len(),
        count(HintSource::Pdata),
        count(HintSource::EhFrame),
        count(HintSource::FunctionStarts),
        count(HintSource::CfGuard),
        count(HintSource::Symbol),
        count(HintSource::IfuncResolver),
    );
    println!("  data ranges {}", image.data_ranges().len());
    if let Some(tls) = image.tls() {
        println!(
            "  tls         template {:#x}+{:#x}, block {:#x} bytes",
            tls.template_va, tls.template_size, tls.mem_size
        );
    }
    let debug = image.debug_info();
    if let Some(cv) = debug.codeview {
        println!("  pdb         {} (guid {}, age {})", cv.pdb_path, hex(&cv.guid), cv.age);
    }
    if let Some(id) = debug.build_id {
        println!("  build id    {}", hex(id));
    }
    if let Some(link) = debug.debuglink {
        println!("  debuglink   {} (crc {:#010x})", link.file, link.crc32);
    }
    if let Some(uuid) = debug.uuid {
        println!("  uuid        {}", hex(&uuid));
    }
    if debug.has_dwarf {
        println!("  dwarf       present");
    }
    for warning in image.warnings() {
        println!("  warning     {warning}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn dump(image: &Image, table: &str) {
    println!("{table}:");
    match table {
        "mappings" => {
            for m in image.mappings() {
                println!(
                    "  {:#014x} {:#10x} file {:#10x}+{:#x} {}",
                    m.va, m.mem_size, m.file_off, m.file_size, m.perm
                );
            }
        }
        "sections" => {
            for s in image.sections() {
                let name = if s.segment.is_empty() {
                    s.name.to_string()
                } else {
                    format!("{},{}", s.segment, s.name)
                };
                println!("  {:#014x} {:#10x} {} {:?} {name}", s.va, s.size, s.perm, s.kind);
            }
        }
        "symbols" => {
            for s in image.symbols() {
                println!(
                    "  {:#014x} {:#8x} {:?} {:?} {:?} {}",
                    s.va, s.size, s.kind, s.binding, s.source, s.name
                );
            }
        }
        "imports" => {
            for i in image.imports() {
                let name = match i.ordinal {
                    Some(ordinal) => format!("#{ordinal}"),
                    None => i.name.to_string(),
                };
                let stub = i.stub.map_or_else(|| "-".to_string(), |s| format!("{s:#x}"));
                let mut notes = String::new();
                for (flag, text) in [(i.weak, " weak"), (i.delay, " delay"), (i.data_copy, " copy")] {
                    if flag {
                        notes.push_str(text);
                    }
                }
                if let Some(va) = i.defined_at {
                    notes.push_str(&format!(" defined@{va:#x}"));
                }
                if i.addend != 0 {
                    notes.push_str(&format!(" addend {}", i.addend));
                }
                println!(
                    "  slot {:#014x} stub {stub:>14} {name} [{} {}]{notes}",
                    i.slot, i.library, i.version
                );
            }
        }
        "stubs" => {
            for (stub, import) in image.import_stubs() {
                println!("  {stub:#014x} {} (slot {:#x})", import.name, import.slot);
            }
        }
        "exports" => {
            for e in image.exports() {
                let va = e.va.map_or_else(|| "-".to_string(), |va| format!("{va:#x}"));
                let ordinal = e.ordinal.map_or_else(String::new, |o| format!(" #{o}"));
                let forwarder = e.forwarder.map_or_else(String::new, |f| format!(" -> {f}"));
                println!("  {va:>14} {:?}{ordinal} {}{forwarder}", e.kind, e.name);
            }
        }
        "pointers" => {
            for p in image.pointer_slots() {
                println!("  {:#014x} -> {:#x}", p.slot, p.target);
            }
            for p in image.ifunc_slots() {
                println!("  {:#014x} ifunc resolver {:#x}", p.slot, p.target);
            }
        }
        "eh" => {
            for h in image.exception_handlers() {
                println!("  handler {:#014x} {:?} for {} functions", h.va, h.kind, h.functions);
            }
            for f in image.funclets() {
                println!("  funclet {:#014x} {:?} of {:#x}", f.start, f.kind, f.parent);
            }
        }
        "hints" => {
            for h in image.function_hints() {
                let end = h.end().map_or_else(|| "-".to_string(), |e| format!("{e:#x}"));
                print!("  {:#014x} {end:>14} {:?} {:?}", h.start, h.source, h.flags);
                if let Some(u) = image.unwind_info(h) {
                    print!(" unwind {:#x}", u.record);
                    if u.handler != 0 {
                        print!(" handler {:#x}", u.handler);
                    }
                    if u.lsda != 0 {
                        print!(" lsda {:#x}", u.lsda);
                    }
                    if u.chain_root != 0 {
                        print!(" chain root {:#x}", u.chain_root);
                    }
                    if u.version != 0 {
                        print!(" prolog {} frame reg {:?}+{}", u.prolog_size, u.frame_reg, u.frame_offset);
                    }
                }
                println!();
            }
        }
        "entries" => {
            for e in image.entry_points() {
                println!("  {:#014x} {:?}", e.va, e.kind);
            }
        }
        "data" => {
            for r in image.data_ranges() {
                println!("  {:#014x} {:#8x} {:?}", r.va, r.size, r.kind);
            }
        }
        other => println!("  unknown table {other}"),
    }
}
