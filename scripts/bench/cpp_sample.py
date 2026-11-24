#!/usr/bin/env python3
"""Draws the hand-check sample of measure 6 (C++, docs/BENCHMARK.md) from one tool's output.

usage: cpp_sample.py NAME fd|ghidra [--count N] [--seed S] [--out DIR]

fd: N functions attributed to a class by a name the tool printed (`Class::method`; for
fast-decomp only names whose source is the program's strings, `string` in index.tsv, since slot
names such as `Class::vf12` cannot be checked against the source without symbols), then N virtual
call sites printed through a named slot of a class (`->vt->vf90_name(`) inside such functions,
so that the caller is known. ghidra: N functions in a class namespace (not EXTERNAL), then N call
sites through a named vtable field, when there are any. Selection: the smallest SHA-256 of
"<seed>:<address>" (sites: "<seed>:<address>:<n>"). Prints one block per item: the function, its
source file when the tool names one, and for a site the line.
"""

import argparse
import hashlib
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from compare import GH_VCALL_NAMED, read_fd, read_ghidra  # noqa: E402

FD_SITE = re.compile(r"->vt->vf\d+_\w+\(")


def key(seed, *parts):
    return hashlib.sha256(":".join([seed] + [str(p) for p in parts]).encode()).hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("name")
    ap.add_argument("tool", choices=["fd", "ghidra"])
    ap.add_argument("--count", type=int, default=15)
    ap.add_argument("--seed", default="fdbench-cpp")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    args = ap.parse_args()
    base = os.path.join(args.out, args.name)
    if args.tool == "fd":
        export = os.path.join(base, "fd-1", "export")
        fd = read_fd(export)
        files = {}
        with open(os.path.join(export, "index.tsv")) as f:
            header = f.readline().rstrip("\n").split("\t")
            col = {h: i for i, h in enumerate(header)}
            for line in f:
                r = line.rstrip("\n").split("\t")
                files[int(r[0], 16)] = (r[col["source_file"]], r[col["source_lines"]])
        named = [a for a, r in fd.items() if r["source"] == "string" and "::" in r["name"] and "text" in r]
        funcs = sorted(named, key=lambda a: key(args.seed, hex(a)))[:args.count]
        sites = []
        for a in named:
            for i, line in enumerate(l for l in fd[a]["text"].split("\n") if FD_SITE.search(l)):
                sites.append((key(args.seed, hex(a), i), a, line.strip()))
        sites.sort()
        print(f"{len(named)} functions named from strings with a class; {len(sites)} named slot call sites in them\n")
        for a in funcs:
            print(f"FUNC {a:#x} {fd[a]['name']}  [{files[a][0]}:{files[a][1]}]")
        print()
        for _k, a, line in sites[:args.count]:
            print(f"SITE {a:#x} {fd[a]['name']}  [{files[a][0]}:{files[a][1]}]\n     {line}")
    else:
        run = next(f"ghidra-{k}" for k in range(1, 10) if os.path.exists(os.path.join(base, f"ghidra-{k}", "out", "meta.json")))
        gh = read_ghidra(os.path.join(base, run, "out"))
        named = [a for a, r in gh.items() if r.get("kind") == "class" and not r["namespace"].startswith("<EXTERNAL>")]
        funcs = sorted(named, key=lambda a: key(args.seed, hex(a)))[:args.count]
        sites = []
        for a, r in gh.items():
            for i, line in enumerate(l for l in r.get("text", "").split("\n") if GH_VCALL_NAMED.search(l)):
                sites.append((key(args.seed, hex(a), i), a, line.strip()))
        sites.sort()
        print(f"{len(named)} functions in a class namespace; {len(sites)} call sites through a named vtable field\n")
        for a in funcs:
            print(f"FUNC {a:#x} {gh[a]['namespace']}::{gh[a]['name']}  thunk={gh[a]['thunk']}")
        print()
        for _k, a, line in sites[:args.count]:
            print(f"SITE {a:#x} {gh[a].get('namespace')}::{gh[a]['name']}\n     {line}")


if __name__ == "__main__":
    main()
