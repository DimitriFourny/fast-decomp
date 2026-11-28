#!/usr/bin/env python3
"""The hand-check sample of virtual call sites printed through a named slot, on an MSVC input
with its PDB (docs/MSVC-GROUND-TRUTH.md, "Measured against the PDB", measure 4).

usage: vcall_check.py NAME [--tool fd|ghidra] [--count 30] [--seed msvc-vcalls] [--fd-run fd-1]
                      [--ghidra-run ghidra-1] [--out DIR] [--corpus DIR]

Sites: fast-decomp's calls through a class's vtable type (`p->vt->vf12_Name(`,
`((struct C_vtbl *)v)->vf12(`), Ghidra's through a named field of a vtable structure (compare.py's
GH_VCALL_NAMED), in functions of the program's own code (the PDB's class `own`). Drawn by the
smallest SHA-256 of "SEED:caller:n". For each: the printed line; the receiver's class as the text
types it (the receiver's declaration in the function, `this` from the declaration, or a cast);
the slot; the function the PDB names at that slot of that class's primary vftable (the table at
the class's vftable symbol: read from the image, so this is what the slot holds); the
call instructions through that slot's offset in the function and the source line each one has
in the line records, with the source text around it. Whether the source calls that method there
is then read by hand. Prints one block per site and a mechanical summary (the slot exists in the
class's table; the slot's name, when printed, is the method the PDB names there).
"""

import argparse
import bisect
import hashlib
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))
import msvcpe  # noqa: E402
import pdb_lines  # noqa: E402
import msvc_measure as mm  # noqa: E402
from compare import GH_VCALL_NAMED  # noqa: E402

FD_SITE = re.compile(r"(\(\(struct (\w+)_vtbl \*\)[^)]*\)|([\w.\[\]>-]+?)->vt)->vf(\d+)(?:_(\w+))?\(")


def key(seed, *parts):
    return hashlib.sha256(":".join([seed] + [str(p) for p in parts]).encode()).hexdigest()


def primary_tables(truth):
    """class name -> VA of its primary vftable (the symbol without `{for ...}`)."""
    out = {}
    pdb = truth.pdb
    base = truth.pe.image_base

    def add(name, seg, off):
        if name.endswith("::`vftable'"):
            rva = pdb.rva(seg, off)
            if rva is not None:
                out.setdefault(name[:-len("::`vftable'")], base + rva)
    d = pdb.dbi()
    s = pdb.stream(d["symrec_stream"])
    o = 0
    while o + 4 <= len(s):
        ln, kind = msvcpe.u16(s, o), msvcpe.u16(s, o + 2)
        if ln < 2:
            break
        if kind in (0x110C, 0x110D):
            add(msvcpe.cstr(s, o + 14)[0], msvcpe.u16(s, o + 12), msvcpe.u32(s, o + 8))
        o += 2 + ln
    for m in d["modules"]:
        for kind, rec in pdb.module_symbols(m):
            if kind in (0x110C, 0x110D):
                try:
                    add(msvcpe.cstr(rec, 10)[0], msvcpe.u16(rec, 8), msvcpe.u32(rec, 4))
                except msvcpe.FormatError:
                    pass
    return out


def receiver_class(text, recv, sig, cname_to_class):
    """The class the text gives the receiver expression, or None."""
    if recv == "this":
        m = re.search(r"struct (\w+) \*this\b", sig)
        return cname_to_class.get(m.group(1)) if m else None
    if re.match(r"^\w+$", recv):
        for m in re.finditer(r"^\s+struct (\w+) \*([^;]*);", text, re.M):
            names = [x.strip().lstrip("*") for x in m.group(2).split(",")]
            if recv in names:
                return cname_to_class.get(m.group(1))
        m = re.search(r"struct (\w+) \*" + re.escape(recv) + r"\b", sig)
        if m:
            return cname_to_class.get(m.group(1))
    return None


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("name", choices=sorted(mm.MSVC_INPUTS))
    ap.add_argument("--tool", choices=["fd", "ghidra"], default="fd")
    ap.add_argument("--count", type=int, default=30)
    ap.add_argument("--seed", default="msvc-vcalls")
    ap.add_argument("--fd-run", default="fd-1")
    ap.add_argument("--ghidra-run", default="ghidra-1")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    args = ap.parse_args()
    base = os.path.join(args.out, args.name)
    truth = mm.Truth(args.corpus, args.name)
    d = mm.MSVC_INPUTS[args.name][0]
    tree = pdb_lines.SourceTree(os.path.join(args.corpus, "src-msvc", d))
    recs = pdb_lines.records(truth.pdb)
    rkeys = [r[0] for r in recs]
    tables = primary_tables(truth)
    if args.tool == "fd":
        out, classes, _ = mm.load_fd(os.path.join(base, args.fd_run, "export"))
        cname_to_class = {c["c_name"]: c["name"] for c in classes}
    else:
        out = mm.load_ghidra(os.path.join(base, args.ghidra_run, "out"))[0]
    sites = []
    for a, r in out.items():
        if truth.category(a) != "own" or "text" not in r:
            continue
        text = r["text"]
        lines = [l for l in mm.blank_comments(text).split("\n")]
        n = 0
        for line in lines:
            pat = FD_SITE if args.tool == "fd" else GH_VCALL_NAMED
            for m in pat.finditer(line):
                sites.append((key(args.seed, hex(a), n), a, m, re.sub(r"\s+", " ", line).strip()))
                n += 1
    sites.sort(key=lambda x: x[0])
    print(f"{len(sites)} named-slot call sites in own functions\n")
    summary = {"sites": 0, "class known": 0, "slot in the table": 0, "slot named": 0, "slot name is the PDB's method": 0}
    files = {}
    for _k, a, m, line in sites[:args.count]:
        summary["sites"] += 1
        f = truth.fn[a][0]
        print(f"=== {a:#x} {f.name}")
        print(f"    printed: {line[:240]}")
        if args.tool != "fd":
            continue
        cls = m.group(2) and cname_to_class.get(m.group(2)) or receiver_class(out[a]["text"], m.group(3) or "", out[a]["sig"], cname_to_class)
        slot, sname = int(m.group(4)), m.group(5)
        target = None
        if cls:
            summary["class known"] += 1
            t = tables.get(cls) or tables.get(next((k for k in tables if mm.norm_type(k) == mm.norm_type(cls)), None))
            if t:
                try:
                    target = msvcpe.u64(truth.pe.read(t + 8 * slot - truth.pe.image_base, 8), 0)
                except msvcpe.FormatError:
                    target = None
        tname = truth.fn[target][0].name if target in truth.fn else None
        if tname and truth.folded(target):
            tname += f" (folded: {len(truth.names(target))} names)"
        if tname:
            summary["slot in the table"] += 1
        if sname:
            summary["slot named"] += 1
            names = truth.names(target) if target in truth.fn else []
            if any(mm.bare(mm.split_top(n)[-1]) == mm.bare(sname) or (sname in ("dtor", "deleting_dtor") and "destructor" in n)
                   for n in names):
                summary["slot name is the PDB's method"] += 1
        print(f"    receiver class (text): {cls}; slot {slot} ({sname}); the PDB's function at that slot: "
              f"{target and hex(target)} {tname}")
        asm = subprocess.run(["objdump", "-d", "-M", "intel", "--no-show-raw-insn", f"--start-address={a:#x}",
                              f"--stop-address={a + max(f.size, 1):#x}", truth.exe], capture_output=True, text=True).stdout
        disp = f"+0x{8 * slot:x}]" if slot else "]"
        calls = [int(l.split(":")[0], 16) for l in asm.splitlines()
                 if re.search(r"\b(?:call|jmp)\s+QWORD PTR \[r\w+" + re.escape(disp), l)]
        for c in calls[:4]:
            k = bisect.bisect_right(rkeys, c - truth.pe.image_base) - 1
            if k < 0:
                continue
            path, ln = recs[k][1], recs[k][2]
            rel = files.setdefault(path, tree.find(path))
            src = ""
            if rel:
                with open(os.path.join(args.corpus, "src-msvc", d, rel), encoding="utf8", errors="replace") as fh:
                    tl = fh.read().split("\n")
                src = " | ".join(x.strip() for x in tl[max(0, ln - 2):ln + 1])
            print(f"    call {c:#x}: {rel or path}:{ln}: {src[:300]}")
        print()
    print(summary)


if __name__ == "__main__":
    main()
