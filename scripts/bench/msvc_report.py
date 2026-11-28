#!/usr/bin/env python3
"""The tables of docs/MSVC-GROUND-TRUTH.md, "Measured against the PDB", and the compact results
file docs/msvc-measure-results.json, from OUT/NAME/msvc-measure.json (msvc_measure.py) of the
three inputs and their runs' measure.json.

usage: msvc_report.py [--out DIR] [--json docs/msvc-measure-results.json]

Ghidra's times follow docs/BENCHMARK.md measure 1: from the start of the run to the end of
decompile-all, without the sample timed before it (run.py --sample-first); its CPU time the
same; its peak memory the cgroup's peak when decompile-all ended. fast-decomp: the export's
process. The minimum over the runs that finished (the range in brackets).
"""

import argparse
import json
import os

NAMES = ("openttd", "gzdoom", "openrct2")
# The runs of this measurement (OpenTTD's fd-1 and ghidra-1..3 are docs/BENCHMARK.md's: an
# earlier fast-decomp, and Ghidra runs stopped by the memory cap there).
RUNS = {"openttd": ("fd-2", "ghidra-4"), "gzdoom": ("fd-1", "fd-2", "fd-3", "ghidra-1", "ghidra-2", "ghidra-3"),
        "openrct2": ("fd-1", "fd-2", "fd-3", "ghidra-1", "ghidra-2")}
BEYOND = "no member there: beyond the type's size"
TITLE = {"openttd": "OpenTTD", "gzdoom": "GZDoom", "openrct2": "OpenRCT2"}


def pct(a, b):
    return f"{100 * a / b:.1f} %" if b else "-"


def n(x):
    return f"{x:,}" if isinstance(x, int) else str(x)


def ghidra_run(m, meta):
    """Ghidra's numbers of one finished run: decompile-all's end, the sample timed before it
    left out (run.py --sample-first)."""
    if m.get("exit") != 0 or meta is None:
        return None
    sample_ms = meta["sample_end_ms"] - meta["sample_start_ms"] if meta.get("sample_first") else 0
    return {"wall_s": round((meta["decompile_end_ms"] - m["start_ms"] - sample_ms) / 1e3, 1),
            "import_s": round((meta["import_end_ms"] - m["start_ms"]) / 1e3, 1),
            "analysis_s": round((meta["analysis_end_ms"] - meta["import_end_ms"]) / 1e3, 1),
            "decompile_s": round((meta["decompile_end_ms"] - meta["decompile_start_ms"]) / 1e3, 1),
            "cpu_s": round((meta["decompile_end_cpu_usec"] - (meta["sample_cpu_usec"] if meta.get("sample_first") else 0)) / 1e6, 1),
            "peak_bytes": meta["decompile_end_memory_peak"], "heap_bytes": meta["max_heap_bytes"],
            "functions": meta["functions"], "status": meta["status"]}


def load(out):
    res = {}
    for name in NAMES:
        p = os.path.join(out, name, "msvc-measure.json")
        if os.path.exists(p):
            with open(p) as f:
                res[name] = json.load(f)
            for run, m in res[name]["runs"].items():
                meta = os.path.join(out, name, run, "out", "meta.json")
                if run.startswith("ghidra"):
                    mm = None
                    if os.path.exists(meta):
                        with open(meta) as f:
                            mm = json.load(f)
                    m["ghidra_measured"] = ghidra_run(m, mm)
    return res


def table(rows):
    out = ["| " + " | ".join(rows[0]) + " |", "| --- |" + " ---: |" * (len(rows[0]) - 1)]
    out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows[1:]]
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--json")
    args = ap.parse_args()
    R = load(args.out)
    names = [x for x in NAMES if x in R]
    compact = {}
    md = []

    # 1. functions
    rows = [["Class: PDB functions", *[TITLE[x] for x in names]]]
    for cat in ("own", "std", "third-party", "crt", "cxx"):
        r = [cat]
        for x in names:
            fd, gh = R[x]["functions"]["fd"], R[x]["functions"]["ghidra"]
            tot = fd[f"{cat} pdb"]
            r.append(f"{n(tot)}: fd {n(fd.get(cat + ' text', 0))} ({pct(fd.get(cat + ' text', 0), tot)}), "
                     f"Ghidra {n(gh.get(cat + ' text', 0))} ({pct(gh.get(cat + ' text', 0), tot)})")
        rows.append(r)
    rows.append(["starts that are no PDB function", *[f"fd {n(R[x]['functions']['fd']['extra'])}, Ghidra {n(R[x]['functions']['ghidra']['extra'])}" for x in names]])
    md.append("### Functions\n\n" + table(rows))
    compact["functions"] = {x: R[x]["functions"] for x in names}

    # 2. signatures
    rows = [["Own functions of the source, both printed", *[TITLE[x] for x in names]]]
    s = {x: R[x]["signatures"]["own"] for x in names}
    rows.append(["compared (of which methods)", *[f"{n(s[x]['compared'])} ({n(s[x]['methods'])})" for x in names]])
    for label, key in (("parameter positions exact", "params exact"), ("fewer", "params fewer"), ("more", "params more"),
                       ("methods: positions exact", "method params exact"), ("void or value right", "void right"),
                       ("a value for `void`", "value for void"), ("`void` for a value", "void for value")):
        rows.append([label, *[f"fd {n(s[x].get('fd ' + key, 0))}, Ghidra {n(s[x].get('ghidra ' + key, 0))}" for x in names]])
    rows.append(["methods: `this` of the right class / a base / other / untyped",
                 *[f"fd {n(s[x].get('fd this right class', 0))} / {n(s[x].get('fd this a base class', 0))} / {n(s[x].get('fd this other class', 0))} / {n(s[x].get('fd this untyped', 0))}; "
                   f"Ghidra {n(s[x].get('ghidra this right class', 0))} / {n(s[x].get('ghidra this a base class', 0))} / {n(s[x].get('ghidra this other class', 0))} / {n(s[x].get('ghidra this untyped', 0))}" for x in names]])
    rows.append(["variadic (printed `...`)", *[f"{s[x]['variadic']}: fd {s[x].get('fd variadic printed', 0)}, Ghidra {s[x].get('ghidra variadic printed', 0)}" for x in names]])
    md.append("### Signatures\n\n" + table(rows))
    compact["signatures"] = {x: R[x]["signatures"] for x in names}

    # 3. call sites
    rows = [["Direct calls in functions both printed", *[TITLE[x] for x in names]]]
    for tool, label in (("fd", "fast-decomp"), ("ghidra", "Ghidra")):
        for k in ("exact", "too few", "too many"):
            rows.append([f"{label}: {k}", *[n(R[x]["callsites"][tool].get(f"callers both printed {k}", 0)) for x in names]])
        rows.append([f"{label}: variadic callee, at least the fixed / fewer", *[
            f"{n(R[x]['callsites'][tool].get('callers both printed variadic callee at least the fixed', 0))} / "
            f"{n(R[x]['callsites'][tool].get('callers both printed variadic callee fewer than the fixed', 0))}" for x in names]])
        rows.append([f"{label}: own functions with a site too few / too many", *[
            f"{n(R[x]['callsites'][tool].get('own callers both printed with a site too few', 0))} / "
            f"{n(R[x]['callsites'][tool].get('own callers both printed with a site too many', 0))}" for x in names]])
    md.append("### Call sites\n\n" + table(rows))
    compact["callsites"] = {x: R[x]["callsites"] for x in names}

    # 4. classes
    rows = [["Classes with vftables (PDB)", *[f"{TITLE[x]}: {n(R[x]['classes']['pdb']['classes with vftables'])}" for x in names]]]
    for tool, label in (("fd", "fast-decomp"), ("ghidra", "Ghidra")):
        rows.append([f"{label}: found / named right / slots right", *[
            f"{n(R[x]['classes'][tool].get('found', '-'))} / {n(R[x]['classes'][tool].get('named right', R[x]['classes'][tool].get('named (by name)', '-')))} / {n(R[x]['classes'][tool].get('slots right', '-'))}"
            for x in names]])
    for tool, label in (("fd", "fast-decomp"), ("ghidra", "Ghidra")):
        rows.append([f"{label}: own methods: right class / a base / wrong / none", *[
            f"{n(R[x]['classes']['attribution'][tool].get('own right class', 0))} / {n(R[x]['classes']['attribution'][tool].get('own a base class', 0))} / "
            f"{n(R[x]['classes']['attribution'][tool].get('own wrong class', 0))} / {n(R[x]['classes']['attribution'][tool].get('own no class', 0) + R[x]['classes']['attribution'][tool].get('own not printed', 0))}"
            for x in names]])
        rows.append([f"{label}: own free functions put in a class", *[
            n(R[x]["classes"]["attribution"][tool].get("own free function attributed to a class", 0)) for x in names]])
    for tool, label, a, b in (("fd", "fast-decomp", "named", "slot"), ("ghidra", "Ghidra", "named", "raw")):
        rows.append([f"{label}: virtual calls in own code, through a named class / a slot number or pointer arithmetic", *[
            f"{n(R[x]['classes']['vcalls'][tool].get(a + ' own', 0))} / {n(R[x]['classes']['vcalls'][tool].get(b + ' own', 0))}" for x in names]])
    md.append("### Classes\n\n" + table(rows))
    compact["classes"] = {x: R[x]["classes"] for x in names}

    # 5. fields
    rows = [["Fields", *[TITLE[x] for x in names]]]
    for key, label in (("fd class layouts", "fast-decomp class layouts"), ("fd recovered structures", "fast-decomp recovered structures (paired by parameter)"),
                       ("ghidra structures", "Ghidra structures named after a PDB type")):
        rows.append([f"{label}: fields; exact / part of a member / wider / no member (beyond the size)", *[
            (lambda f: f"{n(f.get('fields', 0))}; {n(f.get('exact', 0))} / {n(f.get('part of a member', 0))} / {n(f.get('at a member, wider', 0))} / "
             f"{n(f.get('no member there', 0))} ({n(f.get(BEYOND, 0))})" if f else "not written")(R[x]["fields"].get(key, {})) for x in names]])
        rows.append([f"{label}: members of those types covered exactly", *[
            (lambda f: f"{n(f.get('members covered exactly', 0))} of {n(f.get('members', 0))}" if f else "not written")(R[x]["fields"].get(key, {})) for x in names]])
    md.append("### Fields\n\n" + table(rows))
    compact["fields"] = {x: R[x]["fields"] for x in names}

    # 6. library
    rows = [["Runtime functions (PDB): named / name right", *[TITLE[x] for x in names]]]
    for cat in ("crt", "cxx", "std", "own"):
        rows.append([cat, *[
            f"{n(R[x]['library']['fd'].get(cat + ' functions', 0))}: fd {n(R[x]['library']['fd'].get(cat + ' named', 0))} / {n(R[x]['library']['fd'].get(cat + ' base name right', 0))}; "
            f"Ghidra {n(R[x]['library']['ghidra'].get(cat + ' named', 0))} / {n(R[x]['library']['ghidra'].get(cat + ' base name right', 0))} "
            f"(Function ID {n(R[x]['library']['ghidra'].get(cat + ' named by function-id', 0))} / {n(R[x]['library']['ghidra'].get(cat + ' function-id base name right', 0))})"
            for x in names]])
    md.append("### Library names\n\n" + table(rows))
    compact["library"] = {x: R[x]["library"] for x in names}

    # 7. counters
    rows = [["Text counters (fd / Ghidra)", *[TITLE[x] for x in names]]]
    for scope in ("own", "std", "third-party", "runtime"):
        rows.append([f"{scope}: functions", *[n(R[x]["counters"][scope]["functions"]) for x in names]])
        for k in ("lines", "tokens", "goto", "casts"):
            rows.append([f"{scope}: {k}", *[f"{n(R[x]['counters'][scope]['fd'].get(k, 0))} / {n(R[x]['counters'][scope]['ghidra'].get(k, 0))}" for x in names]])
        rows.append([f"{scope}: without a goto", *[f"{n(R[x]['counters'][scope]['fd_functions_with'].get('no goto', 0))} / {n(R[x]['counters'][scope]['ghidra_functions_with'].get('no goto', 0))}" for x in names]])
    md.append("### Text counters\n\n" + table(rows))
    compact["counters"] = {x: R[x]["counters"] for x in names}

    # 8. runs
    rows = [["Run", "Heap", "Wall (s): import, analysis, decompile", "CPU (s)", "Peak memory", "Functions: text / failed / timed out", "Load at start"]]
    runs = {}
    for x in names:
        runs[x] = {}
        for run, m in sorted(R[x]["runs"].items()):
            if run not in RUNS[x]:
                continue
            g = m.get("ghidra_measured")
            if run.startswith("ghidra"):
                if g:
                    st = g["status"]
                    rows.append([f"{TITLE[x]} {run}", f"{g['heap_bytes'] >> 30} GB", f"{g['wall_s']}: {g['import_s']}, {g['analysis_s']}, {g['decompile_s']}",
                                 g["cpu_s"], f"{g['peak_bytes'] / 2**30:.2f} GB", f"{n(st.get('text', 0))} / {st.get('failed', 0)} / {st.get('timeout', 0)}",
                                 " ".join(m["loadavg"])])
                    runs[x][run] = g
                else:
                    rows.append([f"{TITLE[x]} {run}", "-", f"{m['wall_s']} (stopped: exit {m['exit']})", m["cpu_s"],
                                 f"{m['memory_peak_bytes'] / 2**30:.2f} GB", "-", " ".join(m["loadavg"])])
                    runs[x][run] = {"stopped": True, "wall_s": m["wall_s"], "exit": m["exit"]}
            else:
                rows.append([f"{TITLE[x]} {run}", "-", m["wall_s"], m["cpu_s"], f"{m['memory_peak_bytes'] / 2**20:.0f} MB "
                             f"({m['anon_peak_bytes'] / 2**20:.0f} MB anonymous)", "-", " ".join(m["loadavg"])])
                runs[x][run] = {k: m[k] for k in ("wall_s", "cpu_s", "memory_peak_bytes", "anon_peak_bytes")}
    md.append("### Runs\n\n" + table(rows))
    compact["runs"] = runs
    compact["inputs"] = {x: {"fd_run": R[x]["fd_run"], "ghidra_run": R[x]["ghidra_run"], "printed_both": R[x]["printed_both"],
                             "printed_both_by_class": R[x]["printed_both_by_class"]} for x in names}
    print("\n\n".join(md))
    if args.json:
        with open(args.json, "w") as f:
            json.dump(compact, f, indent=1, sort_keys=True)
            f.write("\n")


if __name__ == "__main__":
    main()
