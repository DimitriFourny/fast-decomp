//! Times the image-only part of the data index on one binary: building the `View`, the string
//! runs and the vtable runs (function entries from the image's hints, as discovery would mostly
//! find them).
//!
//! `cargo run --release -p fd-data --example data_bench -- FILE [--threads N]`

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: data_bench FILE [--threads N]");
        std::process::exit(2);
    };
    let threads = args
        .iter()
        .position(|a| a == "--threads")
        .and_then(|i| args.get(i + 1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("pool");
    let image = fd_image::Image::open(path).expect("load");
    let clock = Instant::now();
    let starts = image.function_hints().iter().filter(|h| h.is_function_start()).map(|h| h.start);
    let view = fd_data::View::of(&image, starts);
    let view_time = clock.elapsed();
    let clock = Instant::now();
    let runs = pool.install(|| fd_data::strings::scan(&view));
    let strings_time = clock.elapsed();
    let clock = Instant::now();
    let vtables = pool.install(|| fd_data::Vtables::find(&view));
    let vtables_time = clock.elapsed();
    let data_bytes: u64 = view
        .sections()
        .iter()
        .filter(|s| matches!(s.kind, fd_image::SectionKind::ReadOnlyData | fd_image::SectionKind::Data))
        .map(|s| s.size)
        .sum();
    println!(
        "{path}: view {:.1} ms ({} functions, {} symbols); strings {:.1} ms ({} runs in {:.1} MB of data); vtable runs {:.1} ms ({} runs, {} with evidence)",
        view_time.as_secs_f64() * 1e3,
        view.functions().len(),
        view.symbols().len(),
        strings_time.as_secs_f64() * 1e3,
        runs.len(),
        data_bytes as f64 / 1e6,
        vtables_time.as_secs_f64() * 1e3,
        vtables.tables.len(),
        vtables.tables.iter().filter(|t| !t.evidence.is_empty()).count()
    );
}
