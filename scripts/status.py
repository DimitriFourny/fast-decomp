#!/usr/bin/env python3
"""Regenerates the measured part of docs/STATUS.md.

usage: scripts/status.py [--write docs/STATUS.md] [--jobs N] [--heavy HEAVY] [--capped CAPPED] FILE...

Builds `fast-decomp` (`cargo build --release -p fd-cli`), runs `fast-decomp bench --json --jobs
N FILE` for every FILE and prints the dashboard tables as Markdown. Every run has a memory cap:
files under a `big/` directory run with HEAVY in front (default:
`/home/debian/fd-work/tools/heavy -m 6G`), the others with CAPPED (default:
`/home/debian/fd-work/tools/capped`); an empty string runs the binary directly. With --write, the tables replace what stands between the
`<!-- status:begin -->` and `<!-- status:end -->` markers of that file; the rest (the known
problems) is kept as written.
"""

import argparse
import json
import os
import shlex
import subprocess
import sys

BEGIN = "<!-- status:begin -->"
END = "<!-- status:end -->"


BINARY = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "fast-decomp")


def bench(path, jobs, heavy, capped):
    command = [BINARY, "bench", "--json", "--jobs", str(jobs), path]
    command = shlex.split(heavy if "/big/" in path else capped) + command
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode not in (0, 1):
        sys.stderr.write(f"{path}: exit {result.returncode}\n{result.stderr}\n")
        return None
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        sys.stderr.write(f"{path}: no JSON on standard output\n{result.stdout[:500]}\n{result.stderr[-2000:]}\n")
        return None


def ms(seconds):
    return f"{seconds * 1e3:,.0f}" if seconds >= 1 else f"{seconds * 1e3:.1f}"


def tables(rows, jobs):
    out = []
    out.append(f"Speed (`fast-decomp bench --json --jobs {jobs}`, one run each; times in ms, wall unless noted):\n")
    out.append(
        "| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / types / data / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |"
    )
    out.append("| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |")
    for name, r in rows:
        w = r["wall_seconds"]
        t = r["thread_seconds"]
        rss = r["peak_rss_bytes"]
        stages = " / ".join(ms(t.get(s, 0.0)) for s in ("lift", "optimize", "analyze", "types", "data", "structure", "emit"))
        out.append(
            f"| `{name}` | {r['functions']:,} | {r['machine_insts']:,} | {ms(w['load'])} | {ms(w['discover'])} | "
            f"{ms(w['functions'])} | {ms(w['total'])} | {stages} | {ms(t['driver'])} | "
            f"{r['functions_per_second']:,.0f} | {r['insts_per_second'] / 1e6:.2f} | "
            f"{'?' if rss is None else f'{rss / 1e6:,.0f} MB'} |"
        )
    out.append("\nNot understood (counts over all functions):\n")
    out.append(
        "| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |"
    )
    out.append("| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for name, r in rows:
        n = r["not_understood"]
        top = ", ".join(f"{m} {c}" for m, c in list(n["unlifted_by_mnemonic"].items())[:5]) or "-"
        out.append(
            f"| `{name}` | {n['unlifted_insts']:,} | {top} | {n['unresolved_jumps']:,} | {n['unknown_block_ends']:,} | "
            f"{n['unproven_tables']:,} | {n['c_gotos']:,} | {n['labels']:,} | {n['internal_errors']} |"
        )
    out.append("\nInterfaces (`fd-analysis` interface stage; IR sizes per machine instruction):\n")
    out.append(
        "| Binary | IR optimized / analyzed | calldef / param share | Snapshot registers per call / per return | Calls: summary / prototype / unknown | Argument lists proven | Parameters proven / likely | Results void / value proven / likely / undecided | Variadic | Frame fully proven | Demand reruns |"
    )
    out.append("| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: |")
    for name, r in rows:
        i = r.get("interface")
        if not i:
            continue
        insts = max(r["machine_insts"], 1)
        analyzed = max(r.get("analyzed_insts", 0), 1)
        calls = max(i["calls"], 1)
        pct = lambda n, d: f"{100.0 * n / max(d, 1):.1f} %"
        out.append(
            f"| `{name}` | {r['opt_insts'] / insts:.2f} / {r.get('analyzed_insts', 0) / insts:.2f} | "
            f"{pct(i['calldefs'], analyzed)} / {pct(i['params'], analyzed)} | "
            f"{i['call_operands'] / calls:.2f} / {i['return_operands'] / max(i['returns'], 1):.2f} | "
            f"{pct(i['calls_summary'], calls)} / {pct(i['calls_proto'], calls)} / {pct(i['calls_unknown'], calls)} | "
            f"{i['calls_proven_args']:,} | {i['params_proven']:,} / {i['params_likely']:,} | "
            f"{i['result_void']:,} / {i['result_value_proven']:,} / {i['result_value_likely']:,} / {i['result_unknown']:,} | "
            f"{i['variadic']:,} | {i['frame_proven']:,} | {i.get('demand_reruns', 0):,} |"
        )
    out.append("\nTypes (`fd-analysis` type stage and the whole-program structure merge, TYPES.md):\n")
    out.append(
        "| Binary | Pointer / float / signed values | Conflicts | Structure views (adopted / library) | View fields | Tags → structures | Merged fields | Merges refused | Merge (ms) |"
    )
    out.append("| --- | --- | ---: | --- | ---: | --- | ---: | ---: | ---: |")
    for name, r in rows:
        t = r.get("types")
        if not t:
            continue
        out.append(
            f"| `{name}` | {t['pointer_values']:,} / {t['float_values']:,} / {t['signed_values']:,} | {t['conflicts']:,} | "
            f"{t['views']:,} ({t['adopted']:,} / {t['library_views']:,}) | {t['fields']:,} | "
            f"{t['tags']:,} → {t['structs']:,} | {t['merged_fields']:,} | {t['merges_refused']:,} | {ms(t['merge_seconds'])} |"
        )
    out.append("\nData (`fd-data`: constant memory folded by the simplifier, the program's data index, DATA.md):\n")
    out.append(
        "| Binary | Loads folded | Calls made direct | Strings referenced / scanned | Globals | Vtables (RTTI / installed) | Vtable entries | Xrefs | Index (ms) |"
    )
    out.append("| --- | ---: | ---: | --- | ---: | --- | ---: | ---: | ---: |")
    for name, r in rows:
        d = r.get("data")
        if not d:
            continue
        if "strings_referenced" not in d:
            out.append(f"| `{name}` | {d['loads_folded']:,} | {d['calls_made_direct']:,} | - | - | - | - | - | - |")
            continue
        out.append(
            f"| `{name}` | {d['loads_folded']:,} | {d['calls_made_direct']:,} | "
            f"{d['strings_referenced']:,} / {d['strings_scanned']:,} | {d['globals']:,} | "
            f"{d['vtables']:,} ({d['vtables_rtti']:,} / {d['vtables_stored']:,}) | {d['vtable_entries']:,} | "
            f"{d['xrefs']:,} | {ms(d['index_seconds'])} |"
        )
    out.append("\nClasses (`fd-classes`: the class model, built before the function phase, CLASSES.md):\n")
    out.append(
        "| Binary | Classes (RTTI / only bases) | Vtables | Base edges rtti / likely | Slots: introduced / override / inherited / pure / destructor / deleting / thunk / unknown | Folded | Constructor / destructor candidates | Sizes | Functions named | Build (ms) |"
    )
    out.append("| --- | --- | ---: | --- | --- | ---: | --- | ---: | ---: | ---: |")
    for name, r in rows:
        c = r.get("classes")
        if not c or "classes" not in c:
            continue
        slots = " / ".join(f"{c[k]:,}" for k in ("introduced", "override", "inherited", "pure", "destructor", "deleting_destructor", "thunk", "unknown"))
        out.append(
            f"| `{name}` | {c['classes']:,} ({c['with_rtti']:,} / {c['rtti_only']:,}) | {c['tables']:,} | "
            f"{c['edges_rtti']:,} / {c['edges_likely']:,} | {slots} | {c['folded']:,} | "
            f"{c['constructors']:,} / {c['destructors']:,} | {c['sizes']:,} | {c['derived_names']:,} | {ms(c['seconds'])} |"
        )
    out.append("\nNames from strings (`fd-names` strnames, NAMES.md sections 5 and 6, `likely`, built beside the class model):\n")
    out.append(
        "| Binary | Reporters | Reporter calls | Functions with a source file | Named (had no name / had the class model's) | Candidates only | Registration tables / entries / named | Without a name after | Build (ms) |"
    )
    out.append("| --- | ---: | ---: | ---: | --- | ---: | --- | ---: | ---: |")
    for name, r in rows:
        c = r.get("strings")
        if not c or "reporters" not in c:
            continue
        out.append(
            f"| `{name}` | {c['reporters']:,} | {c['reporter_calls']:,} | {c['functions_with_file']:,} | "
            f"{c['named']:,} ({c['named_from_sub']:,} / {c['named_from_vtable']:,}) | {c['candidates_only']:,} | "
            f"{c['tables']:,} / {c['registrations']:,} / {c['named_from_tables']:,} | {c['unnamed']:,} | {ms(c['seconds'])} |"
        )
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--write")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--heavy", default="/home/debian/fd-work/tools/heavy -m 6G")
    parser.add_argument("--capped", default="/home/debian/fd-work/tools/capped")
    parser.add_argument("files", nargs="+")
    args = parser.parse_args()
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    subprocess.run(["cargo", "build", "--release", "-q", "-p", "fd-cli"], cwd=root, check=True)
    rows = []
    for path in args.files:
        result = bench(path, args.jobs, args.heavy, args.capped)
        if result is not None:
            parent = os.path.basename(os.path.dirname(os.path.abspath(path)))
            rows.append((f"{parent}/{os.path.basename(path)}", result))
    text = tables(rows, args.jobs)
    if not args.write:
        sys.stdout.write(text)
        return
    with open(args.write) as f:
        page = f.read()
    if BEGIN not in page or END not in page:
        sys.exit(f"{args.write}: no {BEGIN} ... {END} markers")
    head, rest = page.split(BEGIN, 1)
    _, tail = rest.split(END, 1)
    with open(args.write, "w") as f:
        f.write(head + BEGIN + "\n" + text + END + tail)


if __name__ == "__main__":
    main()
