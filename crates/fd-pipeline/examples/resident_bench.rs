//! What a resident session costs (`docs/reference/SERVE.md`): `cargo run --release -p fd-pipeline --example
//! resident_bench -- BINARY [--project DIR] [--sample N] [--jobs N] [--view-only]`. Opens the session (the
//! whole program once), prints its resident memory, prints a deterministic sample of functions
//! one by one (median, p99, max), and with a project times a name, a comment and a signature
//! with a structure from the change to the correct text of the function and of a caller.
//! The project's files are changed (records appended to `annotations.jsonl`, a structure to
//! `types.h`): use a scratch copy. `--view-only` times building the data view (`Session::view`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fd_pipeline::fd_project::Project;
use fd_pipeline::{FuncId, Options, Resident, TextOptions};

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

fn rss() -> String {
    fd_pipeline::rss_now()
        .map_or("unknown".into(), |(anon, file)| format!("{:.0} MB anon + {:.0} MB file", mb(anon), mb(file)))
}

fn percentiles(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |p: f64| times[((times.len() - 1) as f64 * p) as usize];
    format!(
        "median {:.2} ms, p99 {:.2} ms, max {:.2} ms ({} functions)",
        at(0.5).as_secs_f64() * 1e3,
        at(0.99).as_secs_f64() * 1e3,
        at(1.0).as_secs_f64() * 1e3,
        times.len()
    )
}

fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x
}

fn append(dir: &std::path::Path, file: &str, text: &str) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().append(true).open(dir.join(file)).expect("open");
    f.write_all(text.as_bytes()).expect("append");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let binary = PathBuf::from(args.first().expect("BINARY"));
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let project = flag("--project").map(PathBuf::from);
    let sample: usize = flag("--sample").and_then(|s| s.parse().ok()).unwrap_or(2000);
    let jobs: usize = flag("--jobs").and_then(|s| s.parse().ok()).unwrap_or(0);
    println!("before opening: {}", rss());
    if args.iter().any(|a| a == "--view-only") {
        let session = fd_pipeline::open(&binary, &Options { jobs, ..Options::default() }).expect("open");
        for _ in 0..3 {
            let t = Instant::now();
            let view = session.view();
            println!(
                "view: {:.2} ms ({} symbols)",
                t.elapsed().as_secs_f64() * 1e3,
                session.image().symbols().count()
            );
            drop(view);
        }
        let t = Instant::now();
        let n = session.image().symbols().count();
        println!("symbols(): {:.2} ms for {n}", t.elapsed().as_secs_f64() * 1e3);
        return;
    }
    let clock = Instant::now();
    let options = Options { jobs, project_dir: project.clone(), ..Options::default() };
    let mut resident = Resident::open(&binary, &options).expect("open");
    let stats = resident.open_stats();
    println!(
        "open: {:.2} s (run {:.2} s, anchors solved in {:.1} ms; anchor records {:.1} MB); run peak RSS {:.0} MB",
        clock.elapsed().as_secs_f64(),
        stats.run.total().as_secs_f64(),
        stats.anchors.as_secs_f64() * 1e3,
        mb(stats.record_bytes),
        mb(stats.run.peak_rss.unwrap_or(0))
    );
    fd_pipeline::release_free_memory();
    println!("after opening: {}", rss());
    let n = resident.session().program().num_functions();
    let mut ids: Vec<(u64, FuncId)> =
        (0..n as u32).map(|f| (mix(u64::from(f) + 1), FuncId::from_u32(f))).collect();
    ids.sort_unstable();
    ids.truncate(sample);
    let mut times = Vec::with_capacity(ids.len());
    let mut structured = None;
    {
        let mut worker = resident.session().new_worker();
        for &(_, id) in &ids {
            let t = Instant::now();
            let text = resident.render(id, &mut worker, TextOptions::default()).text;
            times.push(t.elapsed());
            if structured.is_none()
                && text.lines().any(|l| !l.starts_with("//") && l.contains("(struct s_") && l.contains("a1"))
                && !resident.session().program().callers(id).is_empty()
            {
                structured = Some(id);
            }
        }
    }
    println!("render: {}", percentiles(times));
    println!("after rendering: {}", rss());
    let Some(dir) = project else { return };
    let Some(id) = structured else { return };
    let abi = fd_pipeline::abi_of(resident.session().image());
    let entry = resident.session().program().function(id).entry();
    let caller = resident.session().program().callers(id)[0].function();
    let step = |label: &str, resident: &mut Resident| {
        let t = Instant::now();
        let project = Project::load(&dir, abi).expect("load");
        let loaded = t.elapsed();
        let update = resident.set_project(Some(Arc::new(project)), false);
        let mut worker = resident.session().new_worker();
        let text = resident.render(id, &mut worker, TextOptions::default()).text;
        let first = t.elapsed();
        resident.render(caller, &mut worker, TextOptions::default());
        println!(
            "{label}: {:.1} ms to the function's new text, {:.1} ms with a caller's (load {:.1} ms, update {:.1} ms {:?}, {} affected; {} bytes)",
            first.as_secs_f64() * 1e3,
            t.elapsed().as_secs_f64() * 1e3,
            loaded.as_secs_f64() * 1e3,
            update.time.as_secs_f64() * 1e3,
            update.recomputed,
            update.affected,
            text.len()
        );
        let t = Instant::now();
        let changed = resident.changes_since(update.generation - 1);
        println!(
            "  changes_since: {} texts changed, confirmed in {:.1} ms",
            changed.len(),
            t.elapsed().as_secs_f64() * 1e3
        );
    };
    append(&dir, "annotations.jsonl", &format!("{{\"func\":\"{entry}\",\"name\":\"bench_walk\"}}\n"));
    step("a name", &mut resident);
    append(&dir, "annotations.jsonl", &format!("{{\"func\":\"{entry}\",\"comment\":\"benchmark\"}}\n"));
    step("a comment", &mut resident);
    append(&dir, "types.h", "struct BenchItem { uint64_t first @ 0x8; };\n");
    append(
        &dir,
        "annotations.jsonl",
        &format!("{{\"func\":\"{entry}\",\"sig\":\"int64_t bench_walk(struct BenchItem *item)\"}}\n"),
    );
    step("a signature with a structure", &mut resident);
    println!("at the end: {}", rss());
}
