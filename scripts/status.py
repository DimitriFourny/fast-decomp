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
        "| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |"
    )
    out.append("| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |")
    for name, r in rows:
        w = r["wall_seconds"]
        t = r["thread_seconds"]
        rss = r["peak_rss_bytes"]
        stages = " / ".join(ms(t.get(s, 0.0)) for s in ("lift", "optimize", "analyze", "structure", "emit"))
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
