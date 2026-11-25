#!/usr/bin/env python3
"""Collects the raw results of run.py and compare.py into one small results file and prints the
tables of docs/BENCHMARK.md from it.

usage: report.py [--out DIR] [--results FILE] [NAME...]

Reads, for each input NAME (default: every input with results under OUT): the runs
OUT/NAME/{fd,ghidra}-K/measure.json, Ghidra's OUT/NAME/ghidra-K/out/meta.json, fast-decomp's
OUT/NAME/fd-info/bench.json, OUT/NAME/fd-first.json, the two latency files and compare.json.
Writes FILE (default docs/benchmark-results.json) and prints Markdown tables.
"""

import argparse
import glob
import json
import os
import statistics
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
from run import INPUTS  # noqa: E402

LABELS = {
    "m": "m.c test program (gcc -O2, ELF, stripped)",
    "cpp": "C++ test program (g++ -O2, ELF, stripped)",
    "sqlite": "SQLite 3.54.1 (gcc -O2, ELF, stripped)",
    "lua": "Lua 5.4.7 (gcc -O2, ELF, stripped)",
    "sqlite-pe": "SQLite 3.54.1 (mingw -O2, PE, PDB withheld)",
    "openttd": "OpenTTD 14.1 (MSVC, PE, no PDB)",
    "godot": "Godot 4.3 editor (mingw, PE, no PDB)",
    "node": "node 24.22 (ELF, stripped)",
}


def load(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def quantiles(xs):
    xs = sorted(xs)
    if not xs:
        return None
    q = lambda p: xs[min(len(xs) - 1, int(p * len(xs)))]  # noqa: E731
    return {"n": len(xs), "median": round(statistics.median(xs), 3), "p90": round(q(0.90), 3),
            "p99": round(q(0.99), 3), "max": round(xs[-1], 3)}


def ghidra_run(d):
    m = load(os.path.join(d, "measure.json"))
    meta = load(os.path.join(d, "out", "meta.json"))
    if m is None:
        return None
    r = {"wall_s": m["wall_s"], "exit": m["exit"], "timed_out": m["timed_out"], "loadavg": m["loadavg"],
         "process_cpu_s": m["cpu_s"], "process_memory_peak_mb": round(m["memory_peak_bytes"] / 2**20),
         "anon_peak_mb": round(m["anon_peak_bytes"] / 2**20), "oom_kills": m["oom_kills"]}
    if meta:
        s = m["start_ms"]
        r.update({
            "jvm_import_s": round((meta["import_end_ms"] - s) / 1e3, 2),
            "analysis_s": round((meta["analysis_end_ms"] - meta["import_end_ms"]) / 1e3, 2),
            "decompile_all_s": round((meta["decompile_end_ms"] - meta["decompile_start_ms"]) / 1e3, 2),
            "total_s": round((meta["decompile_end_ms"] - s - (meta["sample_end_ms"] - meta["sample_start_ms"] if meta.get("sample_first") else 0)) / 1e3, 2),
            "first_text_s": round((meta["first_text_ms"] - s) / 1e3, 2),
            "cpu_s": round((meta["decompile_end_cpu_usec"] - meta.get("sample_cpu_usec", 0)) / 1e6, 1),
            "memory_peak_mb": round(meta["decompile_end_memory_peak"] / 2**20),
            "functions": meta["functions"], "status": meta["status"], "threads": meta["threads"],
            "timeout_s": meta["timeout_s"], "max_heap_mb": round(meta["max_heap_bytes"] / 2**20),
        })
    return r


def ghidra_attempt(d):
    """What one Ghidra run did, also when it was stopped by its limits (no meta.json then): its
    options, outcome, analysis time (Ghidra's own total from the log), and the functions it had
    started and finished decompiling."""
    opts = load(os.path.join(d, "options.json")) or {}
    m = load(os.path.join(d, "measure.json"))
    meta = load(os.path.join(d, "out", "meta.json"))
    r = {"run": os.path.basename(d), "heap": opts.get("heap"), "threads": opts.get("threads"),
         "sample_first": "sample-first" in opts.get("command", [])}
    if meta:
        r["outcome"] = "finished"
    elif m is None:
        r["outcome"] = "killed by the 8 GB memory cap (systemd: oom-kill; the whole scope stopped)"
    elif m.get("timed_out"):
        r["outcome"] = "stopped at the wall-clock limit"
    else:
        r["outcome"] = f"exit {m.get('exit')}"
    try:
        log = open(os.path.join(d, "run.log"), errors="replace").read()
        for line in log.split("\n"):
            if line.startswith("ERROR REPORT:"):
                r["outcome"] = "Ghidra reported: " + line[len("ERROR REPORT: "):].split(" (HeadlessAnalyzer)")[0]
                break
    except OSError:
        pass
    try:
        log = open(os.path.join(d, "run.log"), errors="replace").read()
        import re
        t = re.search(r"Total Time\s+(\d+) secs", log)
        r["analysis_s_log"] = int(t.group(1)) if t else None
    except OSError:
        pass
    times = {}
    try:
        for line in open(os.path.join(d, "out", "times.txt")):
            k, v = line.split()
            times[k] = int(v)
    except OSError:
        pass
    try:
        started = [l.split() for l in open(os.path.join(d, "out", "started.txt"))]
        r["decompiles_started"] = len(started)
        if started:
            t0 = times.get("decompile_start_ms", int(started[0][0]))
            r["decompile_seconds_until_stop"] = round((int(started[-1][0]) - t0) / 1e3, 1)
    except OSError:
        pass
    try:
        prog = [l.split() for l in open(os.path.join(d, "out", "progress.txt"))]
        if prog:
            r["decompiled_last_progress"] = int(prog[-1][1])
            r["functions"] = int(prog[-1][2])
    except OSError:
        pass
    if os.path.exists(os.path.join(d, "out", "sample.tsv")):
        with open(os.path.join(d, "out", "sample.tsv")) as f:
            r["sampled"] = sum(1 for _ in f) - 1
    return r


def fd_run(d):
    m = load(os.path.join(d, "measure.json"))
    if m is None:
        return None
    return {"wall_s": m["wall_s"], "exit": m["exit"], "loadavg": m["loadavg"], "cpu_s": m["cpu_s"],
            "memory_peak_mb": round(m["memory_peak_bytes"] / 2**20, 1), "anon_peak_mb": round(m["anon_peak_bytes"] / 2**20, 1)}


def collect(out, name):
    base = os.path.join(out, name)
    res = {"input": LABELS[name], "manifest": (load(os.path.join(out, "inputs", "manifest.json")) or {}).get(name)}
    res["ghidra_runs"] = [r for r in (ghidra_run(d) for d in sorted(glob.glob(os.path.join(base, "ghidra-[0-9]*")))) if r]
    res["ghidra_attempts"] = [ghidra_attempt(d) for d in sorted(glob.glob(os.path.join(base, "ghidra-[0-9]*")))]
    res["fd_runs"] = [r for r in (fd_run(d) for d in sorted(glob.glob(os.path.join(base, "fd-[0-9]*")))) if r]
    bench = load(os.path.join(base, "fd-info", "bench.json"))
    if bench:
        w = bench["wall_seconds"]
        res["fd_phases_s"] = {k: round(v, 3) for k, v in w.items()}
        res["fd_bench"] = {"functions": bench["functions"], "states": bench["states"], "peak_rss_mb": round(bench["peak_rss_bytes"] / 2**20),
                           "cpu_s": round(bench["cpu_seconds"], 2), "c_gotos": bench["not_understood"]["c_gotos"],
                           "class_types": {k: bench["class_types"][k] for k in ("vcalls", "printed_class", "printed_generic", "printed_resolved", "this_typed")},
                           "classes": {k: bench["classes"][k] for k in ("classes", "with_rtti", "derived_names")}}
    res["fd_first"] = load(os.path.join(base, "fd-first.json"))
    lat = os.path.join(base, "fd-latency.tsv")
    if os.path.exists(lat):
        with open(lat) as f:
            next(f)
            res["fd_latency_ms"] = quantiles([float(l.split("\t")[1]) for l in f])
    finished = [d for d in sorted(glob.glob(os.path.join(base, "ghidra-[0-9]*"))) if os.path.exists(os.path.join(d, "out", "meta.json"))]
    sample = os.path.join(finished[0] if finished else os.path.join(base, "ghidra-1"), "out", "sample.tsv")
    if os.path.exists(sample):
        with open(sample) as f:
            next(f)
            rows = [l.rstrip("\n").split("\t") for l in f]
        res["ghidra_latency_ms"] = quantiles([float(r[2]) for r in rows])
        res["ghidra_latency_status"] = {s: sum(1 for r in rows if r[1] == s) for s in {r[1] for r in rows}}
    res["compare"] = load(os.path.join(base, "compare.json"))
    missed = os.path.join(base, "ghidra-missed.tsv")
    if os.path.exists(missed):
        with open(missed) as f:
            rows = [l.rstrip("\n").split("\t") for l in f][1:]
        res["ghidra_missed_starts"] = {
            "starts": len(rows),
            "instruction_no_function": sum(1 for r in rows if r[1] == "1" and r[2] == "-"),
            "instruction_inside_function": sum(1 for r in rows if r[1] == "1" and r[2] != "-"),
            "no_instruction": sum(1 for r in rows if r[1] == "0"),
            "with_references": sum(1 for r in rows if r[3] != "0"),
        }
    res["ghidra_variants"] = {}
    for d in sorted(glob.glob(os.path.join(base, "ghidra-[a-z]*-[0-9]*"))):
        if os.path.basename(d).startswith("ghidra-one-"):
            continue
        label = os.path.basename(d)
        res["ghidra_variants"][label] = {"run": ghidra_run(d), "compare": load(os.path.join(base, f"compare-{label}.json"))}
    return res


def spread(xs):
    xs = [x for x in xs if x is not None]
    if not xs:
        return "-"
    lo, hi = min(xs), max(xs)
    return f"{fmt(lo)}" if len(xs) == 1 else f"{fmt(lo)} ({fmt(lo)}–{fmt(hi)}, n={len(xs)})"


def fmt(x):
    if x is None:
        return "-"
    if isinstance(x, int) or float(x).is_integer() and abs(x) >= 100:
        return f"{int(x):,}"
    if abs(x) >= 100:
        return f"{x:,.0f}"
    if abs(x) >= 10:
        return f"{x:.1f}"
    return f"{x:.2f}"


def tables(results):
    print("## Whole program\n")
    print("| Input | Tool | Functions | With text / failed / timed out | Wall time (min of runs, range) | Phases (s) | CPU (s) | Peak memory (cgroup) |")
    print("| --- | --- | ---: | --- | ---: | --- | ---: | ---: |")
    for name, r in results.items():
        g = [x for x in r["ghidra_runs"] if "total_s" in x and x.get("threads") == 6]
        f = r["fd_runs"]
        c = r.get("compare") or {}
        fn = c.get("functions", {})
        if g:
            st = fn.get("ghidra_status") or g[0]["status"]
            ph = f"import {fmt(min(x['jvm_import_s'] for x in g))}, analysis {fmt(min(x['analysis_s'] for x in g))}, decompile {fmt(min(x['decompile_all_s'] for x in g))}"
            print(f"| {name} | Ghidra | {fn.get('ghidra', g[0]['functions']):,} | {st.get('text', 0):,} / {st.get('failed', 0):,} / {st.get('timeout', 0):,} | "
                  f"{spread([x['total_s'] for x in g])} | {ph} | {fmt(min(x['cpu_s'] for x in g))} | {fmt(min(x['memory_peak_mb'] for x in g))} MB |")
        if f:
            ph = r.get("fd_phases_s", {})
            phs = ", ".join(f"{k} {fmt(ph[k])}" for k in ("discover", "functions", "total") if k in ph)
            states = (r.get("fd_bench") or {}).get("states", {})
            ok = sum(states.values()) if states else fn.get("fd", 0)
            print(f"| {name} | fast-decomp | {fn.get('fd', ok):,} | {ok:,} / {states.get('internal-error', 0)} flat / 0 | "
                  f"{spread([x['wall_s'] for x in f])} | {phs} (bench) | {fmt(min(x['cpu_s'] for x in f))} | {fmt(min(x['memory_peak_mb'] for x in f))} MB |")
    print("\n## Interactive\n")
    print("| Input | Ghidra: first text (s) | fast-decomp: serve first text / one-shot (s) | Ghidra per function, ms (median / p90 / p99 / max) | fast-decomp per function, ms |")
    print("| --- | ---: | ---: | --- | --- |")
    for name, r in results.items():
        g = [x for x in r["ghidra_runs"] if "first_text_s" in x and x.get("threads") == 6]
        ff = r.get("fd_first") or {}
        gl, fl = r.get("ghidra_latency_ms"), r.get("fd_latency_ms")
        q = lambda d: f"{fmt(d['median'])} / {fmt(d['p90'])} / {fmt(d['p99'])} / {fmt(d['max'])} (n={d['n']})" if d else "-"  # noqa: E731
        print(f"| {name} | {fmt(min(x['first_text_s'] for x in g)) if g else '-'} | {fmt(ff.get('serve_first_s'))} / {fmt(ff.get('oneshot_s'))} | {q(gl)} | {q(fl)} |")


def pct(a, b):
    return f"{a:,} ({100.0 * a / b:.1f} %)" if b else f"{a:,}"


def quality_tables(results):
    print("\n## Function discovery (against the symbol table of the unstripped twin)\n")
    print("| Input | Symbol starts (of which .cold) | Tool | Found (without .cold) | Missed (without .cold) | Missed: reached by a direct call / only from data / neither | Not a symbol start | Import stubs |")
    print("| --- | ---: | --- | ---: | ---: | --- | ---: | ---: |")
    for name, r in results.items():
        d = (r.get("compare") or {}).get("discovery")
        if not d:
            continue
        for tool, label in (("fd", "fast-decomp"), ("ghidra", "Ghidra")):
            x = d[tool]
            nc = x["truth"] - x["truth_cold"]
            how = x["missed_how_reached"]
            print(f"| {name} | {x['truth']:,} ({x['truth_cold']}) | {label} | {pct(x['found_without_cold'], nc)} | {x['missed_without_cold']:,} | "
                  f"{how.get('called or jumped to directly', 0)} / {how.get('address stored in data (pointer table)', 0)} / {how.get('neither', 0)} | {x['extra']} | {x['plt_stubs']} |")
    print("\n## Function starts, both tools\n")
    print("| Input | fast-decomp | Ghidra | Both | Only fast-decomp | Only Ghidra |")
    print("| --- | ---: | ---: | ---: | ---: | ---: |")
    for name, r in results.items():
        f = (r.get("compare") or {}).get("functions")
        if f:
            print(f"| {name} | {f['fd']:,} | {f['ghidra']:,} | {f['both']:,} | {f['fd_only']:,} | {f['ghidra_only']:,} |")
    print("\n## Signatures against the source\n")
    print("| Input | Compared | Parameter count exact: fast-decomp / Ghidra | void or value right: fast-decomp / Ghidra | void printed for a value / value for void: fast-decomp | Ghidra |")
    print("| --- | ---: | --- | --- | --- | --- |")
    for name, r in results.items():
        s = (r.get("compare") or {}).get("signatures")
        if not s:
            continue
        n = s["compared"]
        print(f"| {name} | {n:,} | {pct(s.get('fd_params_exact', 0), n)} / {pct(s.get('ghidra_params_exact', 0), n)} | "
              f"{pct(s.get('fd_void_right', 0), n)} / {pct(s.get('ghidra_void_right', 0), n)} | "
              f"{s.get('fd_void_for_value', 0)} / {s.get('fd_value_for_void', 0)} | {s.get('ghidra_void_for_value', 0)} / {s.get('ghidra_value_for_void', 0)} |")
    print("\n## Text counters (functions both printed)\n")
    print("| Input | Functions | Lines fd / Ghidra | C tokens fd / Ghidra | gotos fd / Ghidra | without a goto fd / Ghidra | casts fd / Ghidra |")
    print("| --- | ---: | --- | --- | --- | --- | --- |")
    for name, r in results.items():
        c = (r.get("compare") or {}).get("counters")
        if not c or not c["functions"]:
            continue
        n, f, g = c["functions"], c["fd"], c["ghidra"]
        print(f"| {name} | {n:,} | {f['lines']:,} / {g['lines']:,} | {f['tokens']:,} / {g['tokens']:,} | {f['goto']:,} / {g['goto']:,} | "
              f"{pct(c['no_goto']['fd'], n)} / {pct(c['no_goto']['ghidra'], n)} | {f['casts']:,} / {g['casts']:,} |")
    print("\nArtifacts (occurrences, functions containing them):\n")
    keys_g = ["undefined_types", "CONCAT", "SUB", "ZEXT", "SEXT", "carry_borrow_ops", "extraout_vars", "unaff_vars", "in_vars", "halt_baddata", "warning_comments", "raw_pointer_calls", "named_pointer_calls"]
    keys_f = ["unknown", "clobbered", "unset", "noarg", "undef", "vcall_generic", "vcall_class", "indirect_jump", "likely_marks", "raw_pointer_calls", "named_pointer_calls"]
    names = [n for n, r in results.items() if (r.get("compare") or {}).get("counters", {}).get("functions")]
    print("| Ghidra | " + " | ".join(names) + " |")
    print("| --- |" + " ---: |" * len(names))
    for k in keys_g:
        cells = [f"{results[n]['compare']['counters']['ghidra'].get(k, 0):,} ({results[n]['compare']['counters']['ghidra_functions_with'].get(k, 0):,})" for n in names]
        print(f"| `{k}` | " + " | ".join(cells) + " |")
    print("\n| fast-decomp | " + " | ".join(names) + " |")
    print("| --- |" + " ---: |" * len(names))
    for k in keys_f:
        cells = [f"{results[n]['compare']['counters']['fd'].get(k, 0):,} ({results[n]['compare']['counters']['fd_functions_with'].get(k, 0):,})" for n in names]
        print(f"| `{k}` | " + " | ".join(cells) + " |")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("names", nargs="*")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--results", default=os.path.join(REPO, "docs", "benchmark-results.json"))
    args = ap.parse_args()
    names = args.names or [n for n in INPUTS if os.path.isdir(os.path.join(args.out, n))]
    results = {n: collect(args.out, n) for n in names}
    with open(args.results, "w") as f:
        json.dump(results, f, indent=1, sort_keys=False)
        f.write("\n")
    tables(results)
    quality_tables(results)


if __name__ == "__main__":
    main()
