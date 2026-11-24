#!/usr/bin/env python3
"""Draws the sample of measure 7 (wrong statements, docs/BENCHMARK.md) and writes, for each
function, one review file with the source, fast-decomp's text and Ghidra's text side by side.

usage: wrong_sample.py NAME COUNT [--min-lines 10] [--max-lines 150] [--seed S] [--out DIR] [--corpus DIR]

Candidates: functions with a unique definition in the source (scripts/sig.py's rule), whose
unstripped symbol is at an address where both tools printed a text, and whose definition spans
MIN to MAX source lines (from the line of its name to its closing brace). The sample is the COUNT
candidates with the smallest SHA-256 of "<seed>:<name>". Review files go to OUT/NAME/review/.
"""

import argparse
import hashlib
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import sig  # noqa: E402
from compare import elf_symbols, read_fd, read_ghidra, source_path  # noqa: E402
from run import INPUTS  # noqa: E402


def definition(text, name):
    """(first line, last line, source text) of the definition of `name`, or None."""
    for m in re.finditer(r"^[A-Za-z_][^;{}()=\n]*\b" + re.escape(name) + r"\s*\(([^{};]*?)\)\s*\{", text, re.M | re.S):
        start = text.rfind("\n", 0, m.start()) + 1
        i, depth = m.end() - 1, 0
        n = len(text)
        while i < n:
            c = text[i]
            if text.startswith("/*", i):
                i = text.find("*/", i + 2)
                if i < 0:
                    return None
                i += 2
                continue
            if text.startswith("//", i):
                i = text.find("\n", i)
                continue
            if c in "\"'":
                j = i + 1
                while j < n and text[j] != c:
                    j += 2 if text[j] == "\\" else 1
                i = j + 1
                continue
            if c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
                if depth == 0:
                    first = text.count("\n", 0, start) + 1
                    last = text.count("\n", 0, i) + 1
                    return first, last, text[start:i + 1]
            i += 1
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("name")
    ap.add_argument("count", type=int)
    ap.add_argument("--min-lines", type=int, default=10)
    ap.add_argument("--max-lines", type=int, default=150)
    ap.add_argument("--seed", default="fdbench-wrong-statements")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    args = ap.parse_args()
    base = os.path.join(args.out, args.name)
    fd = read_fd(os.path.join(base, "fd-1", "export"))
    gh = read_ghidra(os.path.join(base, "ghidra-1", "out"))
    truth = elf_symbols(os.path.join(args.corpus, INPUTS[args.name][0]))
    src_path = source_path(args.out, args.corpus, args.name)
    defs, dup = sig.source_defs(src_path)
    files = [src_path] if os.path.isfile(src_path) else sorted(
        os.path.join(dp, f) for dp, _, fs in os.walk(src_path) for f in fs if f.endswith(".c"))
    texts = {f: open(f, encoding="utf8", errors="replace").read() for f in files}
    cands = []
    for a, (_size, names) in truth.items():
        if "text" not in fd.get(a, {}) or gh.get(a, {}).get("status") != "text" or "text" not in gh.get(a, {}):
            continue
        name = next((n for n in names if n in defs and n not in dup), None)
        if name is None:
            continue
        for f, t in texts.items():
            d = definition(t, name)
            if d:
                first, last, body = d
                lines = last - first + 1
                if args.min_lines <= lines <= args.max_lines:
                    cands.append((hashlib.sha256(f"{args.seed}:{name}".encode()).hexdigest(), name, a, f, first, last, body))
                break
    cands.sort()
    picked = cands[:args.count]
    review = os.path.join(base, "review")
    os.makedirs(review, exist_ok=True)
    print(f"{len(cands)} candidates; sample of {len(picked)} (seed {args.seed!r}):")
    for k, (_h, name, a, f, first, last, body) in enumerate(picked, 1):
        print(f"{k:2} {a:#x} {name} ({os.path.basename(f)}:{first}-{last}, {last - first + 1} lines)")
        with open(os.path.join(review, f"{k:02}_{name}.txt"), "w") as out:
            out.write(f"== {name} @ {a:#x}  {os.path.basename(f)}:{first}-{last}\n\n== source\n{body}\n\n")
            out.write(f"== fast-decomp\n{fd[a]['text']}\n\n== ghidra\n{gh[a]['text']}\n")


if __name__ == "__main__":
    main()
