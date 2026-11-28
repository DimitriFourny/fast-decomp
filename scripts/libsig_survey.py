#!/usr/bin/env python3
"""How much of each MSVC input is statically linked runtime code, and whether that code is the
same bytes from one executable to the next (the question behind recognising library code by
its bytes).

usage: libsig_survey.py [--objdump OBJDUMP] [--min-size N] [--details DIR] INPUT_DIR [INPUT_DIR ...]

Each INPUT_DIR is a directory of $FD_CORPUS/msvc written by scripts/corpus/fetch_msvc.py (its
input.json names the executables, their PDBs and the pdb_truth options). For every executable:
the functions and bytes of each library class by the PDB (msvcpe.module_class: `crt` the C
runtime, `cxx` the C++ standard library, by the toolset library each object came from); then,
for every pair of executables, the library functions both have under one decorated name, and how
many of them are byte-identical once what the link changes is masked:

  - the rel32 of `call`, `jmp` and `jcc` (other functions' addresses move),
  - every RIP-relative displacement (data and import slots move),
  - the 8 bytes at every DIR64 base relocation (absolute addresses).

Instructions come from `objdump -d -M intel -w` (binutils) over `.text`; a function's bytes are
its procedure record's (PDB size). Jump tables inside a function hold image-relative offsets
and are not masked: such functions differ whenever their code moved. `name-free` counts the
library functions of B (at least --min-size bytes, default 16) whose masked bytes equal some
library function of A, and of those how many have the same name in A (a signature from A names
the function of B correctly). The compiler build of each object (S_COMPILE3) tells whether two
copies come from the same toolset library build.

--details DIR writes one TSV per executable (name, class, size, compiler build, masked hash).
"""
import collections
import hashlib
import json
import os
import re
import struct
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import msvcpe  # noqa: E402

LINE = re.compile(r"^\s*([0-9a-f]+):\t([0-9a-f ]+)\t(.*)$")
RIP = re.compile(r"\[rip([+-]0x[0-9a-f]+)\]")
REL32_OPS = ("call", "jmp", "ja", "jae", "jb", "jbe", "je", "jne", "jg", "jge", "jl", "jle", "jo", "jno", "jp",
             "jnp", "js", "jns", "jrcxz", "jecxz")


class Exe:
    def __init__(self, label, exe, pdb, tp):
        self.label = label
        self.path = exe
        self.pe = msvcpe.PE(open(exe, "rb").read())
        self.pdb = msvcpe.PDB(open(pdb, "rb").read())
        ok, why = msvcpe.match(self.pe, self.pdb)
        if not ok:
            raise SystemExit(f"{pdb} does not match {exe}: {why}")
        self.fns, facts = msvcpe.read_functions(self.pdb)
        mods = self.pdb.dbi()["modules"]
        self.mclass = [msvcpe.module_class(m, tp["third_party"], tp["own_libs"], (f["buildinfo"] or {}).get("source"))
                       for m, f in zip(mods, facts)]
        self.build = [(f["compile"] or {}).get("backend", "?") for f in facts]


def masked_hashes(exe, fns, objdump):
    """{rva: sha1 of the masked bytes} of the given functions."""
    pe = exe.pe
    base = pe.image_base
    text = next(s for s in pe.sections if s.name == ".text")
    want = sorted((f.rva, f.rva + f.size) for f in fns if f.size > 0)
    if not want:
        return {}
    relocs = set(pe.relocations())
    mask = {}  # rva of a function -> bytearray of 0/1 per byte (1 = masked)
    for s, e in want:
        mask[s] = bytearray(e - s)
    starts = [s for s, _ in want]
    import bisect
    proc = subprocess.Popen([objdump, "-d", "-M", "intel", "-w", "-j", ".text", exe.path], stdout=subprocess.PIPE,
                            text=True, bufsize=1 << 20)
    k = 0
    for line in proc.stdout:
        m = LINE.match(line)
        if not m:
            continue
        rva = int(m.group(1), 16) - base
        while k < len(want) and want[k][1] <= rva:
            k += 1
        if k >= len(want):
            continue
        if rva < want[k][0]:
            continue
        s = want[k][0]
        bs = bytes.fromhex(m.group(2).replace(" ", ""))
        ins = m.group(3)
        mnem = ins.split(None, 1)[0] if ins else ""
        if mnem in ("bnd", "notrack", "rex.W", "data16", "cs", "ds") and len(ins.split()) > 1:
            mnem = ins.split()[1]
        off = rva - s
        mk = mask[s]
        n = len(bs)
        if mnem in REL32_OPS and n >= 5 and (bs[-5] in (0xE8, 0xE9) or (n >= 6 and bs[-6] == 0x0F)):
            for j in range(n - 4, n):
                if off + j < len(mk):
                    mk[off + j] = 1
        r = RIP.search(ins)
        if r:
            d = struct.pack("<I", int(r.group(1), 16) & 0xFFFFFFFF)
            j = bs.rfind(d)
            if j >= 0:
                for q in range(j, j + 4):
                    if off + q < len(mk):
                        mk[off + q] = 1
    proc.wait()
    for r in relocs:
        k = bisect.bisect_right(starts, r) - 1
        if k >= 0 and r < want[k][1]:
            mk = mask[want[k][0]]
            for q in range(r - want[k][0], min(r - want[k][0] + 8, len(mk))):
                mk[q] = 1
    out = {}
    for s, e in want:
        try:
            data = bytearray(pe.read(s, e - s))
        except msvcpe.FormatError:
            continue
        mk = mask[s]
        for q in range(len(data)):
            if mk[q]:
                data[q] = 0
        out[s] = hashlib.sha1(bytes(data)).hexdigest()
    return out


def key(f):
    return f.publics[0] if f.publics else f.name


def main(argv):
    objdump, min_size, details, dirs = "objdump", 16, None, []
    it = iter(argv)
    for a in it:
        if a == "--objdump":
            objdump = next(it)
        elif a == "--min-size":
            min_size = int(next(it))
        elif a == "--details":
            details = next(it)
        elif a.startswith("-"):
            raise SystemExit(__doc__)
        else:
            dirs.append(a)
    if not dirs:
        raise SystemExit(__doc__)
    exes = []
    for d in dirs:
        meta = json.load(open(os.path.join(d, "input.json")))
        for exe, fx in meta["executables"].items():
            exes.append(Exe(f"{meta['name']}/{exe}", os.path.join(d, exe), os.path.join(d, fx["pdb"]),
                            meta["pdb_truth"]))
    print("Library code by the PDB (functions / bytes; `own std` = standard-library names compiled into "
          "the program's own objects):\n")
    print("| Executable | .text bytes | crt | cxx | own std | third-party | own | crt+cxx share of bytes |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for x in exes:
        n, b = collections.Counter(), collections.Counter()
        for f in x.fns:
            c = x.mclass[f.module]
            if c == "own" and msvcpe.is_std_name(f.name):
                c = "own std"
            n[c] += 1
            b[c] += f.size
        text = next(s for s in x.pe.sections if s.name == ".text").vsize
        cell = lambda c: f"{n[c]:,} / {b[c]:,}"  # noqa: E731
        print(f"| {x.label} | {text:,} | {cell('crt')} | {cell('cxx')} | {cell('own std')} | {cell('third-party')} | "
              f"{cell('own')} | {100 * (b['crt'] + b['cxx']) / max(text, 1):.1f} % |")
    lib = {}
    for x in exes:
        fns = [f for f in x.fns if x.mclass[f.module] in ("crt", "cxx")]
        h = masked_hashes(x, fns, objdump)
        names = collections.Counter(key(f) for f in fns)
        lib[x.label] = {key(f): (f, h.get(f.rva), x.build[f.module], x.mclass[f.module]) for f in fns
                        if names[key(f)] == 1 and f.rva in h}
        if details:
            os.makedirs(details, exist_ok=True)
            with open(os.path.join(details, x.label.replace("/", "_") + ".tsv"), "w") as out:
                out.write("name\tclass\tsize\tbuild\tmasked_sha1\n")
                for name, (f, hh, bld, cls) in sorted(lib[x.label].items()):
                    out.write(f"{name}\t{cls}\t{f.size}\t{bld}\t{hh}\n")
    print("\nPairs: library functions (crt and cxx) under the same decorated name in both; identical after "
          "masking; of them, from the same compiler build in both; name-free recognition of B's "
          f"functions of {min_size} bytes or more by A's masked hashes:\n")
    print("| A | B | same name | identical | same build: identical / pairs | other builds: identical / pairs | "
          "name-free: B's functions matched / of | matched with A's name |")
    print("| --- | --- | ---: | ---: | --- | --- | --- | ---: |")
    labels = [x.label for x in exes]
    for i, a in enumerate(labels):
        for b in labels[i + 1:]:
            A, B = lib[a], lib[b]
            common = [k for k in A if k in B]
            ident = [k for k in common if A[k][1] == B[k][1]]
            same = [k for k in common if A[k][2] == B[k][2]]
            same_id = [k for k in same if A[k][1] == B[k][1]]
            other = [k for k in common if A[k][2] != B[k][2]]
            other_id = [k for k in other if A[k][1] == B[k][1]]
            by_hash = collections.defaultdict(set)
            for k, v in A.items():
                if v[0].size >= min_size:
                    by_hash[v[1]].add(k)
            cand = [k for k, v in B.items() if v[0].size >= min_size]
            hit = [k for k in cand if B[k][1] in by_hash]
            named = [k for k in hit if k in by_hash[B[k][1]]]
            print(f"| {a} | {b} | {len(common):,} | {len(ident):,} | {len(same_id):,} / {len(same):,} | "
                  f"{len(other_id):,} / {len(other):,} | {len(hit):,} / {len(cand):,} | {len(named):,} |")
    builds = collections.Counter()
    for x in exes:
        for f in x.fns:
            if x.mclass[f.module] in ("crt", "cxx"):
                builds[(x.label, x.mclass[f.module], x.build[f.module])] += 1
    print("\nCompiler builds of the runtime objects (functions):\n")
    for (lbl, cls, bld), n in sorted(builds.items()):
        print(f"  {lbl}  {cls}  cl {bld}: {n:,}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
