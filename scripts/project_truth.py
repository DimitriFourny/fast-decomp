#!/usr/bin/env python3
"""What a project made from the DWARF of a -g build does to the export of its stripped copy
(docs/reference/PROJECT.md, "Measured").

    gcc -O2 -g -o prog-g ... && strip -o prog prog-g
    fast-decomp project init prog
    cargo run --release -p fd-pipeline --example dwarf_project -- prog-g prog.fdproj
    fast-decomp export prog --out EXPORT
    scripts/project_truth.py prog.fdproj EXPORT

Counts: functions whose printed signature equals the `sig` the project gives (parameter count,
names, and kinds: pointer, integer, float; the result's kind), and why the others differ;
accesses printed through the project's members against those printed raw (overlapping a member
without being it); the findings of the headers (two anchors on one structure, parameters a
signature leaves out).
"""

import json
import os
import re
import sys
from collections import Counter


def kind(decl):
    decl = re.sub(r"/\*.*?\*/", "", decl).strip()
    if decl in ("void", ""):
        return "void"
    if "*" in decl or "[" in decl or re.search(r"\bfn_t\b", decl):
        return "pointer"
    if re.search(r"\b(float|double)\b", decl):
        return "float"
    return "int"


def split_params(text):
    depth, cur, out = 0, "", []
    for c in text:
        if c in "([":
            depth += 1
        elif c in ")]":
            depth -= 1
        if c == "," and depth == 0:
            out.append(cur.strip())
            cur = ""
        else:
            cur += c
    if cur.strip():
        out.append(cur.strip())
    return out


def parse_prototype(line):
    """(result declaration, [(type, name)], variadic) of a C prototype line."""
    line = re.sub(r"/\*.*?\*/", "", line).strip().rstrip(";")
    m = re.match(r"^(.*?)([A-Za-z_][A-Za-z0-9_:~]*)\s*\((.*)\)\s*$", line, re.S)
    if not m:
        return None
    result, _, params = m.groups()
    out, variadic = [], False
    for p in split_params(params):
        if p in ("void", ""):
            continue
        if p == "...":
            variadic = True
            continue
        n = re.search(r"([A-Za-z_][A-Za-z0-9_]*)\s*(\[[^\]]*\])*\s*$", p)
        name = n.group(1) if n else ""
        ty = p[: n.start(1)] if n else p
        if re.fullmatch(r"(const\s+)?(unsigned|signed|int|long|short|char|float|double|bool|void|struct\s+\w+|union\s+\w+|enum\s+\w+)", p.strip()):
            name, ty = "", p
        if "(*" in p:
            name = re.search(r"\(\*\s*([A-Za-z_][A-Za-z0-9_]*)", p)
            name = name.group(1) if name else ""
            ty = "fnptr *"
        out.append((ty.strip(), name))
    return result.strip(), out, variadic


def main():
    project, export = sys.argv[1], sys.argv[2]
    sigs = {}
    for line in open(os.path.join(project, "annotations.jsonl")):
        line = line.strip()
        if not line:
            continue
        r = json.loads(line)
        if "func" in r and "sig" in r:
            sigs[int(r["func"], 16)] = r["sig"]
    files = {}
    with open(os.path.join(export, "index.tsv")) as f:
        header = f.readline().rstrip("\n").split("\t")
        for row in f:
            cols = dict(zip(header, row.rstrip("\n").split("\t")))
            files[int(cols["address"], 16)] = cols["file"]
    equal, why, compared = 0, Counter(), 0
    examples = {}
    accesses, raw, conflicts, short, notes = 0, 0, 0, 0, Counter()
    for address, path in files.items():
        text = open(os.path.join(export, path), errors="replace").read()
        head = text.split(" */", 1)[0]
        for m in re.finditer(r"^ \* asserted \(project\): .*?(\d+) access", head, re.M):
            accesses += int(m.group(1))
        for m in re.finditer(r"^ \* project: (.*)$", head, re.M):
            note = m.group(1)
            if note.startswith("printed raw"):
                items = note.split(": ", 1)[1]
                more = re.search(r", and (\d+) more$", items)
                raw += items.count(";") + 1 + (int(more.group(1)) if more else 0)
            elif note.startswith("two anchors"):
                conflicts += 1
            elif "leaves out a parameter" in note:
                short += 1
            notes[re.sub(r"[`(].*", "", note)[:50]] += 1
        if address not in sigs:
            continue
        lines = text.splitlines()
        try:
            at = next(i for i, l in enumerate(lines) if l.startswith("// 0x"))
        except StopIteration:
            continue
        printed = next((l for l in lines[at + 1 :] if not l.startswith("//")), "")
        want, got = parse_prototype(sigs[address]), parse_prototype(printed)
        if not want or not got:
            why["unparsed"] += 1
            continue
        compared += 1
        reasons = []
        if len(want[1]) != len(got[1]):
            reasons.append("parameter count")
        else:
            for (wt, wn), (gt, gn) in zip(want[1], got[1]):
                if wn and wn != gn:
                    reasons.append("parameter name")
                if kind(wt) != kind(gt):
                    reasons.append("parameter kind")
        if kind(want[0]) != kind(got[0]):
            reasons.append("result kind")
        if want[2] != got[2]:
            reasons.append("variadic")
        if not reasons:
            equal += 1
        for r in sorted(set(reasons)):
            why[r] += 1
            examples.setdefault(r, []).append((hex(address), sigs[address], printed))
    print(f"signatures: {compared} compared, {equal} printed as the project's ({100 * equal / max(compared, 1):.1f} %)")
    for r, n in why.most_common():
        print(f"  differ by {r}: {n}")
        for a, s, p in examples.get(r, [])[:3]:
            print(f"    {a}: sig    {s}\n    {' ' * len(a)}  printed {p}")
    total = accesses + raw
    print(f"accesses of the project's structures: {accesses} through members, {raw} raw ({100 * accesses / max(total, 1):.1f} % named)")
    print(f"two anchors on one structure: {conflicts} functions; signatures shorter than the code's parameters: {short}")
    for n, c in notes.most_common(8):
        print(f"  note {c:5d}  {n}")


if __name__ == "__main__":
    main()
