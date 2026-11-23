//! Builds the class model of an image and prints its counters and timings; with `--eval`, also
//! builds it without RTTI and compares the inferred hierarchy with the RTTI one.
//!
//! ```sh
//! cargo run --release -p fd-classes --example classes_bench -- FILE [--threads N] [--eval]
//!     [--tree NAME] [--class NAME] [--repeat N] [--no-code] [--no-metadata] [--eval-tables]
//! ```
//!
//! `--no-code`: without the code evidence for vtables; `--no-metadata`: the vtables from code
//! alone (no symbols, RTTI or headers); `--eval-tables`: the tables code alone finds against
//! the tables the metadata gives.

use std::time::Instant;

use fd_classes::{BuildOptions, ClassId, ClassIndex, Evaluation, Input, MethodKind, add_code_evidence};
use fd_data::{Evidence, FindOptions, View, Vtables};

fn rss_mb(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find(|l| l.starts_with(field))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(0, |kb| kb / 1024)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!(
            "usage: classes_bench FILE [--threads N] [--eval] [--tree NAME] [--class NAME] [--repeat N]"
        );
        std::process::exit(2);
    };
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let threads: usize = flag("--threads").and_then(|v| v.parse().ok()).unwrap_or(6);
    let repeat: usize = flag("--repeat").and_then(|v| v.parse().ok()).unwrap_or(1);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("pool");
    let image = fd_image::Image::open(path).expect("load");
    let program =
        pool.install(|| fd_discover::discover(&image, &fd_discover::Options::default())).expect("discover");
    let view = View::of(&image, program.functions().map(|f| f.entry().0));
    let metadata = !args.iter().any(|a| a == "--no-metadata");
    let code = !args.iter().any(|a| a == "--no-code");
    let clock = Instant::now();
    let mut vtables = pool.install(|| Vtables::find_with(&view, FindOptions { metadata }));
    let find_ms = clock.elapsed().as_secs_f64() * 1e3;
    let mut code_ms = f64::MAX;
    if code {
        let found = vtables.clone();
        for _ in 0..repeat {
            let clock = Instant::now();
            vtables = found.clone();
            let stats = pool.install(|| add_code_evidence(&view, &program, &image, &mut vtables));
            code_ms = code_ms.min(clock.elapsed().as_secs_f64() * 1e3);
            if code_ms.is_finite() {
                println!("code evidence: {stats:?}");
            }
        }
        println!("vtables: runs {find_ms:.1} ms, code evidence {code_ms:.1} ms (best of {repeat})");
    }
    let mut by_evidence: std::collections::BTreeMap<String, u64> = Default::default();
    for t in vtables.tables.iter().filter(|t| !t.evidence.is_empty()) {
        *by_evidence.entry(format!("{:?}", t.evidence)).or_default() += 1;
    }
    println!("tables by evidence: {by_evidence:?}");
    if args.iter().any(|a| a == "--list") {
        let only: Vec<String> = vtables
            .tables
            .iter()
            .filter(|t| t.evidence == Evidence::CODE)
            .take(24)
            .map(|t| format!("{:#x} ({} slots)", t.va, t.len))
            .collect();
        println!("  code evidence only: {}", only.join(", "));
    }
    let before = rss_mb("VmRSS:");
    let build = |use_rtti: bool| {
        let input = Input {
            view: &view,
            vtables: &vtables,
            program: &program,
            image: &image,
            options: BuildOptions { use_rtti },
        };
        pool.install(|| ClassIndex::build(&input))
    };
    fd_core::prof::set_enabled(args.iter().any(|a| a == "--profile"));
    let mut best = f64::MAX;
    let mut index = ClassIndex::default();
    for _ in 0..repeat {
        let clock = Instant::now();
        index = build(true);
        best = best.min(clock.elapsed().as_secs_f64());
    }
    let after = rss_mb("VmRSS:");
    for p in fd_core::prof::report() {
        println!(
            "  phase {:24} {:8.1} ms (own {:8.1} ms) x{}",
            p.name,
            p.total.as_secs_f64() * 1e3 / repeat as f64,
            p.own.as_secs_f64() * 1e3 / repeat as f64,
            p.count
        );
    }
    fd_core::prof::set_enabled(false);
    let s = index.stats();
    println!("{path}");
    println!(
        "build {:.1} ms ({threads} threads, best of {repeat}); RSS {before} -> {after} MB, peak {} MB",
        best * 1e3,
        rss_mb("VmHWM:")
    );
    println!(
        "classes {} ({} with rtti, {} only as bases), tables {} (left out: {} construction, {} duplicate)",
        s.classes, s.with_rtti, s.rtti_only, s.tables, s.construction_tables, s.duplicate_tables
    );
    println!(
        "edges rtti {} likely {}; cycles broken {}; rtti records rejected {}",
        s.edges_rtti, s.edges_likely, s.cycles_broken, s.rtti_rejected
    );
    let kinds = ["introduced", "override", "inherited", "pure", "destructor", "deleting", "thunk", "unknown"];
    let methods: Vec<String> = kinds.iter().zip(s.methods).map(|(k, n)| format!("{k} {n}")).collect();
    println!("slots: {}; folded {}", methods.join(", "), s.folded_slots);
    println!(
        "constructors {} destructors {}; sizes {}; walked {} (skipped {}); derived names {}",
        s.constructors,
        s.destructors,
        s.sizes,
        s.walked,
        s.walk_skipped,
        index.derived_names().len()
    );
    if args.iter().any(|a| a == "--eval") {
        let clock = Instant::now();
        let without = build(false);
        let ms = clock.elapsed().as_secs_f64() * 1e3;
        let e = Evaluation::compare(&index, &without);
        println!(
            "eval ({ms:.0} ms): RTTI: {} direct non-virtual edges from classes with tables ({} to a base with a table); {} edges in all; visible hierarchy {} edges",
            e.truth, e.truth_direct_visible, e.truth_all, e.visible
        );
        println!(
            "  inferred {}: correct {} ({:.1} % precision; {} of them direct RTTI edges), another ancestor {}, wrong {}; recall {:.1} % of the visible edges",
            e.inferred,
            e.correct,
            100.0 * e.precision(),
            e.strict,
            e.ancestor,
            e.wrong,
            100.0 * e.recall()
        );
        for (k, &(_, name)) in fd_classes::EdgeEvidence::NAMES.iter().enumerate() {
            let (ok, all) = e.by_evidence[k];
            println!("  {name}: {ok} / {all}");
        }
        // Edges by their exact evidence set: direct (an RTTI edge), another ancestor, wrong.
        let mut by_set: std::collections::BTreeMap<String, (u64, u64, u64)> = Default::default();
        for c in without.ids() {
            if index.class(c).hierarchy != fd_classes::Hierarchy::Rtti {
                continue;
            }
            for b in without.bases(c).iter().filter(|b| b.status == fd_classes::Status::Likely) {
                let key = b.evidence.names().collect::<Vec<_>>().join(",");
                let e = by_set.entry(key).or_default();
                if index.bases(c).iter().any(|t| t.class == b.class && t.offset == b.offset) {
                    e.0 += 1;
                } else if index.base_offset(c, b.class).is_some() {
                    e.1 += 1;
                } else {
                    e.2 += 1;
                }
            }
        }
        for (k, (d, a, w)) in &by_set {
            println!("  exactly [{k}]: direct {d}, ancestor {a}, wrong {w}");
        }
        if args.iter().any(|a| a == "--missed") {
            missed_edges(&view, &program, &image, &pool, &index, &without);
        }
        if args.iter().any(|a| a == "--wrong") {
            for c in without.ids() {
                for b in without.bases(c) {
                    let right = index.bases(c).iter().any(|t| t.class == b.class && t.offset == b.offset);
                    if !right {
                        let anc = index.base_offset(c, b.class).is_some();
                        let truth: Vec<String> = index
                            .bases(c)
                            .iter()
                            .map(|t| format!("{}@{:?}", index.class(t.class).name, t.offset))
                            .collect();
                        println!(
                            "    {} {} -> {} @{:?} [{}] truth: {}",
                            if anc { "ANC" } else { "BAD" },
                            index.class(c).name,
                            index.class(b.class).name,
                            b.offset,
                            b.evidence.names().collect::<Vec<_>>().join(","),
                            truth.join(", ")
                        );
                    }
                }
            }
        }
    }
    if args.iter().any(|a| a == "--fingerprint") {
        // The whole model and the vtables, hashed through their Debug forms (for comparing
        // thread counts).
        struct Hasher(std::collections::hash_map::DefaultHasher);
        impl std::fmt::Write for Hasher {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                std::hash::Hasher::write(&mut self.0, s.as_bytes());
                Ok(())
            }
        }
        let mut h = Hasher(Default::default());
        let _ = std::fmt::Write::write_fmt(
            &mut h,
            format_args!("{index:?}{:?}{:?}", vtables.tables, vtables.entries),
        );
        println!("fingerprint {:016x}", std::hash::Hasher::finish(&h.0));
    }
    if args.iter().any(|a| a == "--eval-tables") {
        eval_tables(&view, &program, &image, &pool, args.iter().any(|a| a == "--list"));
    }
    if args.iter().any(|a| a == "--headers") {
        headers(&view, &vtables);
    }
    if args.iter().any(|a| a == "--single") {
        single_slot(&view, &vtables);
    }
    if args.iter().any(|a| a == "--tableless") {
        let mut n = 0;
        for c in index.ids() {
            for b in index.bases(c) {
                if index.tables(b.class).is_empty() && !index.tables(c).is_empty() && n < 30 {
                    n += 1;
                    let ti = index.class(b.class).type_info;
                    println!(
                        "tableless base: {} -> {} ({}) @{:?} ti {ti:#x}",
                        index.class(c).name,
                        index.class(b.class).name,
                        index.class(b.class).raw,
                        b.offset
                    );
                    for slot in view.pointer_slots().iter().filter(|s| s.target == ti) {
                        let words: Vec<String> =
                            (0..4u64).map(|k| format!("{:?}", view.word(slot.slot + 8 * k))).collect();
                        let t = vtables.tables.iter().find(|t| t.va.abs_diff(slot.slot) < 64);
                        println!(
                            "   referenced from {:#x}: {} table {:?}",
                            slot.slot,
                            words.join(" "),
                            t.map(|t| (t.va, t.len, t.evidence))
                        );
                    }
                }
            }
        }
    }
    if args.iter().any(|a| a == "--folded") {
        let mut by_fn: std::collections::BTreeMap<u64, Vec<String>> = Default::default();
        for c in index.ids() {
            for t in index.tables(c) {
                for (s, slot) in index.slots(t).iter().enumerate() {
                    if slot.folded {
                        let owner = slot.owner.map_or("-".to_string(), |o| index.class(o).name.to_string());
                        by_fn.entry(slot.function).or_default().push(format!(
                            "{}@{}#{s} owner {owner}",
                            index.class(c).name,
                            t.offset
                        ));
                    }
                }
            }
        }
        println!("{} folded functions", by_fn.len());
        for (f, uses) in by_fn.iter().take(400).step_by(20) {
            let size = program.function_at(fd_core::Va(*f)).map_or(0, |id| program.function(id).code_size());
            println!(
                "  {f:#x} ({size} bytes, {} uses): {}",
                uses.len(),
                uses.iter().take(6).cloned().collect::<Vec<_>>().join("; ")
            );
        }
    }
    if let Some(at) = flag("--table").and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
        for t in vtables.tables.iter().filter(|t| t.va.abs_diff(at) < 0x200) {
            println!(
                "table {:#x} len {} ott {} ti {:#x} evidence {:?} class {:?}",
                t.va, t.len, t.offset_to_top, t.typeinfo, t.evidence, t.class
            );
        }
        for k in 0..6u64 {
            println!("  word {:#x}: {:?}", at - 16 + 8 * k, view.word(at - 16 + 8 * k));
        }
        if let Some(fd_data::Word::Slot(ti)) = view.word(at - 8) {
            println!("  typeinfo {ti:#x}: {:?} {:?}", view.word(ti), view.word(ti + 8));
            if let Some(fd_data::Word::Slot(name)) = view.word(ti + 8) {
                let bytes = view.bytes_from(name);
                println!(
                    "  name {:?} len {:?}",
                    String::from_utf8_lossy(&bytes[..bytes.len().min(40)]),
                    fd_data::vtables::type_name_len(bytes)
                );
            }
        }
    }
    if args.iter().any(|a| a == "--truth") {
        truth(&index, &program);
    }
    if let Some(name) = flag("--tree") {
        for id in index.find(&name) {
            let mut up = Vec::new();
            let mut at = id;
            while let Some(b) = index.bases(at).first() {
                up.push(b.class);
                at = b.class;
                if up.len() > 32 {
                    break;
                }
            }
            for (depth, &c) in up.iter().rev().enumerate() {
                println!("{}{} [{} slots]", "  ".repeat(depth), index.class(c).name, slots(&index, c));
            }
            tree(&index, id, up.len(), 3);
        }
    }
    if let Some(name) = flag("--class") {
        for id in index.find(&name) {
            dump(&index, id);
        }
    }
}

fn slots(index: &ClassIndex, c: ClassId) -> u32 {
    index.primary(c).map_or(0, |t| t.len)
}

fn tree(index: &ClassIndex, c: ClassId, depth: usize, max: usize) {
    let class = index.class(c);
    let size = class.size.map_or(String::new(), |s| format!(", {s} bytes"));
    println!("{}{} [{} slots{size}]", "  ".repeat(depth), class.name, slots(index, c));
    if max == 0 {
        if !index.derived(c).is_empty() {
            println!("{}… {} derived", "  ".repeat(depth + 1), index.derived(c).len());
        }
        return;
    }
    for &d in index.derived(c).iter().take(12) {
        tree(index, d, depth + 1, max - 1);
    }
    if index.derived(c).len() > 12 {
        println!("{}… {} more", "  ".repeat(depth + 1), index.derived(c).len() - 12);
    }
}

fn dump(index: &ClassIndex, c: ClassId) {
    let class = index.class(c);
    println!(
        "class {} #{} ({}; hierarchy {}; size {:?}; ti {:#x})",
        class.name,
        c.0,
        class.raw,
        class.hierarchy.name(),
        class.size,
        class.type_info
    );
    for b in index.bases(c) {
        println!(
            "  base {} @{:?} virtual={} {}",
            index.class(b.class).name,
            b.offset,
            b.is_virtual,
            b.status.name()
        );
    }
    for t in index.tables(c) {
        println!("  table {:#x} offset {}", t.address, t.offset);
        for (s, slot) in index.slots(t).iter().enumerate() {
            let owner = slot.owner.map_or("-".to_string(), |o| index.class(o).name.to_string());
            let extra = if slot.kind == MethodKind::Thunk {
                format!(" -> {:#x} {:+}", slot.target, slot.adjust)
            } else {
                String::new()
            };
            println!(
                "    {s:3} {:#x} {} owner {owner}{}{extra} {:?}",
                slot.function,
                slot.kind.name(),
                if slot.folded { " folded" } else { "" },
                index.derived_name(slot.function)
            );
        }
    }
    for s in index.structors(c) {
        println!(
            "  {} {:#x} #{} [{}]",
            s.kind.name(),
            s.function,
            s.number,
            s.evidence.names().collect::<Vec<_>>().join(",")
        );
    }
}

/// The class part of a demangled short name (`a::B<c::D>::f` → `a::B<c::D>`).
fn class_part(short: &str) -> Option<&str> {
    let bytes = short.as_bytes();
    let mut depth = 0i32;
    let mut cut = None;
    let mut i = 0;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'<' | b'(' => depth += 1,
            b'>' | b')' => depth -= 1,
            b':' if bytes[i + 1] == b':' && depth == 0 => {
                cut = Some(i);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    cut.map(|c| &short[..c])
}

/// Method ownership against the symbols: per primary-table slot whose function has a C++
/// symbol, is the class in the symbol the slot's owner?
fn truth(index: &ClassIndex, program: &fd_discover::Program) {
    let mut d = fd_names::Demangler::new();
    let mut counts: std::collections::BTreeMap<&'static str, u64> = Default::default();
    let mut samples: std::collections::BTreeMap<&'static str, Vec<String>> = Default::default();
    for c in index.ids() {
        let Some(t) = index.primary(c) else { continue };
        for (s, slot) in index.slots(t).iter().enumerate() {
            if matches!(slot.kind, MethodKind::Pure | MethodKind::Thunk) {
                continue;
            }
            let Some(id) = program.function_at(fd_core::Va(slot.function)) else { continue };
            let Some(name) = program.function(id).name() else { continue };
            let n = d.demangle(name, fd_image::Format::Elf);
            if n.scheme != fd_names::Scheme::Itanium || n.kind.contains(fd_names::Kind::THUNK) {
                continue;
            }
            let Some(sym_class) = class_part(n.short).map(str::to_string) else { continue };
            let owner = slot.owner.map(|o| index.class(o).name.to_string()).unwrap_or_default();
            // The symbol's short form abbreviates long template arguments and lambdas: when
            // the name does not match exactly, the names without template arguments do.
            let sym_ids: Vec<ClassId> = {
                let exact = index.find(&sym_class);
                if exact.is_empty() {
                    let key = skeleton(&sym_class);
                    index.ids().filter(|&k| skeleton(&index.class(k).name) == key).collect()
                } else {
                    exact
                }
            };
            let same = owner == sym_class
                || (index.find(&sym_class).is_empty() && skeleton(&owner) == skeleton(&sym_class));
            let ancestor = |x: ClassId| index.base_offset(c, x).is_some() && x != c;
            let verdict: &'static str = if same {
                "agree"
            } else if sym_ids.is_empty() {
                "symbol's class not in the model"
            } else if sym_ids
                .iter()
                .any(|&sc| slot.owner.is_some_and(|o| index.base_offset(sc, o).is_some() && sc != o))
            {
                "owner is a base of the symbol's class (owner too high)"
            } else if sym_ids.iter().any(|&sc| ancestor(sc)) {
                "symbol's class is an ancestor, owner below it (a slot match missed)"
            } else if slot.folded {
                "symbol's class unrelated, function folded (identical code, or a missing edge)"
            } else {
                "symbol's class unrelated, not folded (a missing base edge)"
            };
            *counts.entry(verdict).or_default() += 1;
            let list = samples.entry(verdict).or_default();
            if list.len() < 6 {
                list.push(format!("{}#{s} owner {owner} symbol {}", index.class(c).name, n.short));
            }
        }
    }
    for (k, v) in &counts {
        println!("truth: {k}: {v}");
        if *k != "agree" {
            for sample in &samples[k] {
                println!("    {sample}");
            }
        }
    }
}

/// A name without its template arguments (`a::B<x>::C<y, z>` → `a::B::C`).
fn skeleton(name: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for ch in name.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// The tables code evidence alone finds (`--no-metadata`) against those the metadata gives (the
/// model built from them: its tables after joining, without duplicates and construction tables).
fn eval_tables(
    view: &View<'_>,
    program: &fd_discover::Program,
    image: &fd_image::Image,
    pool: &rayon::ThreadPool,
    list: bool,
) {
    // The truth: the model of the metadata's tables alone.
    let with_metadata = &pool.install(|| Vtables::find(view));
    let input = Input { view, vtables: with_metadata, program, image, options: BuildOptions::default() };
    let truth = &pool.install(|| ClassIndex::build(&input));
    let mut code = pool.install(|| Vtables::find_with(view, FindOptions { metadata: false }));
    pool.install(|| add_code_evidence(view, program, image, &mut code));
    let input = Input { view, vtables: &code, program, image, options: BuildOptions { use_rtti: false } };
    let model = pool.install(|| ClassIndex::build(&input));
    let truth_tables: std::collections::BTreeMap<u64, u32> =
        truth.all_tables().iter().map(|t| (t.address, t.len)).collect();
    let metadata: std::collections::BTreeSet<u64> = with_metadata
        .tables
        .iter()
        .filter(|t| t.evidence.intersects(Evidence::METADATA))
        .map(|t| t.va)
        .collect();
    let found = model.all_tables();
    let (mut exact, mut shorter, mut longer, mut other_meta, mut false_pos) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut later_meta, mut later_samples) = (0u64, Vec::new());
    let mut secondary = (0u64, 0u64);
    let mut false_samples = Vec::new();
    let mut length_samples = Vec::new();
    let mut found_at: std::collections::BTreeSet<u64> = Default::default();
    for t in found {
        found_at.insert(t.address);
        match truth_tables.get(&t.address) {
            Some(&len) => {
                match t.len.cmp(&len) {
                    std::cmp::Ordering::Equal => exact += 1,
                    std::cmp::Ordering::Less => shorter += 1,
                    std::cmp::Ordering::Greater => longer += 1,
                }
                if t.len != len && length_samples.len() < 12 {
                    length_samples.push(format!("{:#x}: {} for {}", t.address, t.len, len));
                }
            }
            None if metadata.contains(&t.address) => other_meta += 1,
            None if metadata.contains(&(t.address + 8)) || metadata.contains(&(t.address + 16)) => {
                later_meta += 1;
                if later_samples.len() < 8 {
                    later_samples.push(format!("{:#x}", t.address));
                }
            }
            None => {
                false_pos += 1;
                if false_samples.len() < 12 {
                    false_samples.push(format!("{:#x} ({} slots)", t.address, t.len));
                }
            }
        }
        if t.offset != 0 {
            secondary.0 += 1;
            let primary = model.primary(t.class).map(|p| p.address);
            let right = truth.table_at(t.address).is_some_and(|(c, tt)| {
                tt.offset == t.offset && truth.primary(c).map(|p| p.address) == primary
            });
            secondary.1 += u64::from(right);
        }
    }
    let matched = exact + shorter + longer;
    let missed: Vec<u64> = truth_tables.keys().copied().filter(|va| !found_at.contains(va)).collect();
    let pct = |a: u64, b: u64| if b == 0 { 0.0 } else { 100.0 * a as f64 / b as f64 };
    println!(
        "tables from code alone: {} found; metadata tables {} (model {}); found and in the model {matched} (exact length {exact}, shorter {shorter}, longer {longer}), another metadata table {other_meta}, a metadata table starts 1 or 2 words later {later_meta} ({}), no metadata table {false_pos}",
        found.len(),
        metadata.len(),
        truth_tables.len(),
        later_samples.join(" ")
    );
    println!(
        "  precision {:.1} %, recall {:.1} % of the model's tables, length exact {:.1} %; secondaries {} ({} right; the model has {}); classes {} (the model {})",
        pct(matched + other_meta, found.len() as u64),
        pct(matched, truth_tables.len() as u64),
        pct(exact, matched),
        secondary.0,
        secondary.1,
        truth.all_tables().iter().filter(|t| t.offset != 0).count(),
        model.classes().len(),
        truth.ids().filter(|&c| !truth.tables(c).is_empty()).count()
    );
    // In an MSVC image with RTTI the locator word ends every table; without RTTI the tables
    // follow each other, and a table whose successor the code does not refer to would run on.
    let mut run_on = 0u64;
    for t in found.iter().filter(|t| truth_tables.contains_key(&t.address)) {
        let end = t.address + 8 * u64::from(t.len);
        let Some(fd_data::Word::Slot(col)) = view.word(end) else { continue };
        if view.read_u32(col) != Some(1) {
            continue;
        }
        let next = end + 8;
        let referenced = code.tables.iter().any(|n| n.va == next && n.evidence.contains(Evidence::CODE));
        if !referenced && code.at(next).is_some() {
            run_on += 1;
        }
    }
    println!(
        "  without the locators (/GR-): {run_on} of the found tables would run into an unreferenced next table"
    );
    println!("  missed: {}", missed.len());
    if list {
        for s in &false_samples {
            println!("    no metadata: {s}");
        }
        for s in &length_samples {
            println!("    length: {s}");
        }
        for va in missed.iter().take(12) {
            println!("    missed: {va:#x} ({} slots)", truth_tables[va]);
        }
    }
    let _ = program;
}

/// Why the visible edges the inference misses are missed: what the code around the derived
/// class's primary table does (`--missed`).
fn missed_edges(
    view: &View<'_>,
    program: &fd_discover::Program,
    image: &fd_image::Image,
    pool: &rayon::ThreadPool,
    truth: &ClassIndex,
    inferred: &ClassIndex,
) {
    use fd_classes::code::{self, Base, Callee, Event, Val};
    let aps: Vec<u64> = {
        let mut v: Vec<u64> = truth.all_tables().iter().map(|t| t.address).collect();
        v.sort_unstable();
        v
    };
    let conv = if image.format() == fd_image::Format::Pe { code::WIN64 } else { code::SYSV };
    let class_of = |k: u32| truth.table_at(aps[k as usize]).map(|(c, t)| (c, t.offset));
    let mut counts: std::collections::BTreeMap<&'static str, u64> = Default::default();
    let mut samples: std::collections::BTreeMap<&'static str, Vec<String>> = Default::default();
    for c in truth.ids() {
        let Some(dp) = truth.primary(c) else { continue };
        for b in truth.bases(c) {
            if b.is_virtual || b.offset != Some(0) || truth.primary(b.class).is_none() {
                continue;
            }
            if inferred.bases(c).iter().any(|x| x.class == b.class && x.offset == Some(0)) {
                continue;
            }
            let found_other = inferred.bases(c).iter().any(|x| x.offset == Some(0));
            let refs: Vec<fd_discover::FuncId> =
                truth.references(dp).filter_map(|f| program.function_at(fd_core::Va(f))).collect();
            let facts = pool.install(|| code::walk(view, program, &aps, conv, &refs));
            let bp = truth.primary(b.class).map(|t| t.address);
            let mut verdict: &'static str = "no function stores the table into an object";
            for &(_, first, len) in &facts.functions {
                let events = &facts.events[first as usize..(first + len) as usize];
                let stores_d = events.iter().any(|e| matches!(e, Event::Store { table, .. } if class_of(*table).is_some_and(|x| x.0 == c && x.1 == 0)));
                if !stores_d {
                    continue;
                }
                let stores_b = events
                    .iter()
                    .any(|e| matches!(e, Event::Store { table, .. } if Some(aps[*table as usize]) == bp));
                let calls_this = events.iter().any(|e| {
                    matches!(
                        e,
                        Event::Call {
                            target: Callee::Function(_),
                            arg0: Val::This(0) | Val::New { offset: 0, .. },
                            ..
                        }
                    )
                });
                let calls_new = events.iter().any(|e| {
                    matches!(
                        e,
                        Event::Call { target: Callee::Function(_), arg0: Val::New { offset: 0, .. }, .. }
                    )
                });
                let new_store = events.iter().any(|e| matches!(e, Event::Store { base: Base::New(_), table, .. } if class_of(*table).is_some_and(|x| x.0 == c)));
                let v = if stores_b {
                    "stores the base's table too (another block or base register)"
                } else if calls_new && new_store {
                    "allocation site: calls something on the new object, stores the table"
                } else if calls_this {
                    "calls a function on this, which installs nothing known"
                } else {
                    "stores the table, calls nothing on the object"
                };
                if verdict == "no function stores the table into an object" || v < verdict {
                    verdict = v;
                }
            }
            let verdict = if found_other { "an edge to another class at 0 was inferred" } else { verdict };
            *counts.entry(verdict).or_default() += 1;
            let list = samples.entry(verdict).or_default();
            if list.len() < 5 {
                list.push(format!(
                    "{} -> {} ({:#x})",
                    truth.class(c).name,
                    truth.class(b.class).name,
                    dp.address
                ));
            }
        }
    }
    for (k, v) in &counts {
        println!("missed: {k}: {v}");
        for s in &samples[k] {
            println!("    {s}");
        }
    }
}

/// Tables of one slot whose only evidence is the layout, with the symbol around them
/// (`--single`).
fn single_slot(view: &View<'_>, vtables: &Vtables) {
    for t in vtables.tables.iter().filter(|t| {
        t.len == 1 && t.evidence.contains(Evidence::LAYOUT) && !t.evidence.contains(Evidence::SYMBOL)
    }) {
        let around = view.symbol_containing(t.va).map(|s| (s.name, s.va, s.size));
        println!("single {:#x} {:?} -> {:?} in {:?}", t.va, t.evidence, vtables.entries_of(t), around);
    }
}

/// The words in front of the tables with only code evidence (`--headers`): Itanium's
/// offset-to-top and typeinfo look like `[0 or negative][0]`.
fn headers(view: &View<'_>, vtables: &Vtables) {
    let mut counts: std::collections::BTreeMap<&'static str, u64> = Default::default();
    for t in vtables.tables.iter().filter(|t| t.evidence == Evidence::CODE) {
        let w = |va: u64| view.word(va);
        let kind = match (t.va.checked_sub(16).and_then(w), t.va.checked_sub(8).and_then(w)) {
            (_, Some(fd_data::Word::Raw(0))) if t.primary != 0 => "secondary, zero word in front",
            (Some(fd_data::Word::Raw(o)), Some(fd_data::Word::Raw(0))) if (o as i64) <= 0 => {
                "an Itanium header in front"
            }
            (_, Some(fd_data::Word::Raw(0))) => "a zero word in front",
            _ => "other",
        };
        *counts.entry(kind).or_default() += 1;
    }
    println!("code-only tables by what is in front: {counts:?}");
}
