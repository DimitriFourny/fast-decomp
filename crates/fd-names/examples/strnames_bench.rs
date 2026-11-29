//! Finds the reporters of an image and what their calls say about the calling functions;
//! prints the reporters, the counters and the timings. With `--eval` (an image with symbols),
//! compares every string-derived name with the function's symbol, by rule.
//!
//! ```sh
//! cargo run --release -p fd-names --example strnames_bench -- FILE [--threads N] [--repeat N]
//!     [--eval] [--show N] [--functions] [--min-calls N]
//! ```

use std::time::Instant;

use fd_discover::Program;
use fd_image::{Abi, Image};
use fd_names::strnames::{Callee, Input, Rule, SYSV, StringNames, WIN64, function_text};

fn rss_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(0, |kb| kb / 1024)
}

fn callee_name(image: &Image, program: &Program, callee: Callee) -> String {
    match callee {
        Callee::Import(i) => {
            image.import_by_index(i).map_or_else(|| format!("import#{i}"), |i| i.name.to_string())
        }
        Callee::Function(id) => {
            let f = program.function(id);
            f.name().map_or_else(|| format!("sub_{:x}", f.entry().0), str::to_string)
        }
    }
}

/// The symbol's name without parameters, clone suffixes and template arguments' detail.
fn symbol_short(d: &mut fd_names::Demangler, raw: &str, format: fd_names::Format) -> String {
    let n = d.demangle(raw, format);
    let short = n.short.to_string();
    // `foo.constprop.0`, `foo [clone .isra.0]`.
    let short = short.split(" [clone").next().unwrap_or(&short).to_string();
    match short.find('.') {
        Some(dot) if !short.contains("::") || dot > short.rfind("::").unwrap_or(0) => {
            short[..dot].to_string()
        }
        _ => short,
    }
}

/// Whether the string-derived name `text` agrees with the symbol's short name: equal
/// qualified names, or (an unqualified string) equal last components.
fn agrees(text: &str, symbol: &str) -> bool {
    let Some(f) = function_text(text) else { return false };
    let strip = |s: &str| -> String {
        // Template arguments are spelled differently (`<T>` against `<int>`): compare without.
        let mut out = String::new();
        let mut depth = 0;
        for c in s.chars() {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out
    };
    let q = strip(f.qualified);
    let s = strip(symbol);
    if f.scope().is_some() {
        return q == s || s.ends_with(&format!("::{q}"));
    }
    s == q || s.rsplit("::").next() == Some(q.as_str())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: strnames_bench FILE [--threads N] [--repeat N] [--eval] [--show N] [--functions]");
        std::process::exit(2);
    };
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let threads: usize = flag("--threads").and_then(|v| v.parse().ok()).unwrap_or(6);
    let repeat: usize = flag("--repeat").and_then(|v| v.parse().ok()).unwrap_or(1);
    let show: usize = flag("--show").and_then(|v| v.parse().ok()).unwrap_or(10);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("pool");
    let image = Image::open(path).expect("load");
    let program =
        pool.install(|| fd_discover::discover(&image, &fd_discover::Options::default())).expect("discover");
    let view = fd_data::View::of(&image, program.functions().map(|f| f.entry().0));
    let runs = pool.install(|| fd_data::strings::scan(&view));
    let convention = if image.abi() == Abi::Win64 { WIN64 } else { SYSV };
    // As the pipeline does: two calls for a unique name on Microsoft's compiler's code.
    let unique_min_calls = flag("--min-calls")
        .and_then(|v| v.parse().ok())
        .unwrap_or(if image.toolchain().compiler == fd_image::Compiler::Msvc { 2 } else { 1 });
    let before = rss_mb();
    let mut best = f64::MAX;
    let mut names = StringNames::default();
    for _ in 0..repeat {
        let clock = Instant::now();
        names = pool.install(|| {
            StringNames::build(&Input {
                view: &view,
                runs: &runs,
                program: &program,
                convention,
                unique_min_calls,
            })
        });
        best = best.min(clock.elapsed().as_secs_f64());
    }
    let after = rss_mb();
    let s = names.stats;
    println!("{path}: {} functions", program.num_functions());
    println!(
        "path strings {}, candidate functions {}, calls passing a path {}, reporter calls {}",
        s.path_strings, s.candidates, s.path_sites, s.reporter_sites
    );
    println!(
        "functions with a file {}, named {}, with candidates only {}",
        s.functions_with_file, s.functions_named, s.functions_with_candidates
    );
    let mut by_rule = [0u32; Rule::ALL.len()];
    for f in &names.functions {
        if let Some(rule) = f.rule() {
            by_rule[rule as usize] += 1;
        }
    }
    let rules: Vec<String> =
        Rule::ALL.iter().map(|r| format!("{} {}", r.name(), by_rule[*r as usize])).collect();
    println!("named by rule: {}", rules.join(", "));
    println!(
        "time {:.1} ms (best of {repeat}; scan {:.1} ms, rules {:.1} ms), RSS +{} MB, {threads} threads",
        best * 1e3,
        names.scan_time.as_secs_f64() * 1e3,
        names.rules_time.as_secs_f64() * 1e3,
        after.saturating_sub(before)
    );
    println!("\nreporters ({}):", names.reporters.len());
    println!("callee\tcalls\tsites\tcallers\troles (position:role paths/lines/strings/functions/distinct)");
    for r in &names.reporters {
        let mut roles = String::new();
        for (k, role) in r.roles.iter().enumerate() {
            let st = r.stats[k];
            if *role == fd_names::strnames::Role::Other && st.strings == 0 && st.lines == 0 {
                continue;
            }
            roles.push_str(&format!(
                " {k}:{} {}/{}/{}/{}/{}",
                role.name(),
                st.paths,
                st.lines,
                st.strings,
                st.functions,
                st.distinct
            ));
        }
        println!(
            "{}\t{}\t{}\t{}\t{roles}",
            callee_name(&image, &program, r.callee),
            r.calls,
            r.sites,
            r.callers
        );
    }
    if args.iter().any(|a| a == "--functions") {
        println!("\nfunctions:");
        for f in &names.functions {
            let entry = program.function(f.function).entry().0;
            let files: Vec<String> = f
                .files
                .iter()
                .map(|l| format!("{}:{}-{} ({})", names.text(l.file), l.first, l.last, l.sites))
                .collect();
            let cands: Vec<String> = f
                .names
                .iter()
                .map(|n| format!("{} [{}x, users {}]", names.text(n.text), n.sites, n.users))
                .collect();
            println!(
                "{entry:#x}\t{}\t{}\t{}\t{}",
                f.name().map_or("-", |n| names.text(n.text)),
                f.rule().map_or("-", Rule::name),
                files.join(", "),
                cands.join("; ")
            );
        }
    }
    if args.iter().any(|a| a == "--eval") {
        evaluate(&image, &program, &names, show);
    }
    if args.iter().any(|a| a == "--tables") {
        tables(&names, &program, show);
    }
}

/// The registration tables found, and the registered names against the symbols.
fn tables(names: &StringNames, program: &Program, show: usize) {
    let r = &names.registrations;
    let mut tables: Vec<u64> = r.iter().map(|x| x.table).collect();
    tables.sort_unstable();
    tables.dedup();
    let (mut named, mut with_symbol, mut contains) = (0, 0, 0);
    let mut functions: Vec<u64> = r.iter().map(|x| x.function).collect();
    functions.dedup();
    let mut wrong = Vec::new();
    for &f in &functions {
        let Some(name) = names.registered_name(f) else { continue };
        named += 1;
        let Some(sym) = program.function_at(fd_core::Va(f)).and_then(|id| program.function(id).name()) else {
            continue;
        };
        with_symbol += 1;
        if sym.to_ascii_lowercase().contains(&name.to_ascii_lowercase()) {
            contains += 1;
        } else if wrong.len() < show {
            wrong.push(format!("{name}={sym}"));
        }
    }
    println!(
        "\nregistration tables: {} with {} entries, {} functions, {} named by them; of those with a symbol {}, the symbol contains the name {}",
        tables.len(),
        r.len(),
        functions.len(),
        named,
        with_symbol,
        contains
    );
    println!("  not contained: {}", wrong.join(" "));
}
fn evaluate(image: &Image, program: &Program, names: &StringNames, show: usize) {
    let format = image.format();
    let mut d = fd_names::Demangler::new();
    // Per rule: named with a symbol, agreeing, disagreeing.
    let mut counts = [[0u32; 3]; Rule::ALL.len()];
    let mut wrong: Vec<(Rule, u64, String, String)> = Vec::new();
    let mut no_symbol = 0u32;
    // Recall: functions with a symbol whose own name is among the candidates.
    let mut with_names = 0u32;
    let mut own_among = 0u32;
    let mut own_among_named = 0u32;
    let mut missed: Vec<(u64, String, String)> = Vec::new();
    // By the chosen name's file: implementation file, header; agree, disagree.
    let mut by_file = [[0u32; 2]; 2];
    for f in &names.functions {
        let function = program.function(f.function);
        let Some(raw) = function.name() else {
            if f.chosen.is_some() {
                no_symbol += 1;
            }
            continue;
        };
        let symbol = symbol_short(&mut d, raw, format);
        if !f.names.is_empty() {
            with_names += 1;
            if f.names.iter().any(|n| agrees(names.text(n.text), &symbol)) {
                own_among += 1;
                if f.chosen.is_some() {
                    own_among_named += 1;
                } else if missed.len() < show {
                    let c: Vec<&str> = f.names.iter().map(|n| names.text(n.text)).collect();
                    missed.push((function.entry().0, symbol.clone(), c.join(", ")));
                }
            }
        }
        let Some(name) = f.name() else { continue };
        let rule = f.rule().unwrap_or(Rule::Unique) as usize;
        counts[rule][0] += 1;
        let text = names.text(name.text);
        let header =
            fd_names::strnames::source_path(names.text(name.file)).is_some_and(|p| !p.implementation);
        by_file[usize::from(header)][usize::from(!agrees(text, &symbol))] += 1;
        if agrees(text, &symbol) {
            counts[rule][1] += 1;
        } else {
            counts[rule][2] += 1;
            wrong.push((f.rule().unwrap_or(Rule::Unique), function.entry().0, text.to_string(), symbol));
        }
    }
    println!("\nevaluation against the symbols (named functions with a symbol: agree / disagree):");
    for (rule, c) in Rule::ALL.iter().zip(counts) {
        let precision = if c[0] == 0 { 0.0 } else { 100.0 * f64::from(c[1]) / f64::from(c[0]) };
        println!(
            "  {:<13} {} named, {} agree, {} disagree ({precision:.1} %)",
            rule.name(),
            c[0],
            c[1],
            c[2]
        );
    }
    println!("  named without a symbol: {no_symbol}");
    println!(
        "  by the name's file: implementation {} agree / {} disagree, header {} agree / {} disagree",
        by_file[0][0], by_file[0][1], by_file[1][0], by_file[1][1]
    );
    println!(
        "functions with a symbol whose calls carry names: {with_names}; own name among them {own_among}; of those named {own_among_named}"
    );
    println!("disagreements (first {show} of {}):", wrong.len());
    for (rule, va, text, symbol) in wrong.iter().take(show) {
        println!("  {va:#x} {}: string {text:?}, symbol {symbol:?}", rule.name());
    }
    println!("own name among the candidates but unnamed (first {show}):");
    for (va, symbol, cands) in &missed {
        println!("  {va:#x} {symbol}: {cands}");
    }
}
