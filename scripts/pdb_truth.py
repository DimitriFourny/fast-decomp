#!/usr/bin/env python3
"""Ground truth of an MSVC-built PE from its PDB: one line per function, or a summary.

usage: pdb_truth.py BINARY PDB [--third-party FRAG,...] [--own-libs NAME,...]
                    [--fast-decomp FAST_DECOMP] [--summary] [--json] [--no-lines]

BINARY and PDB must match (GUID and age; checked, exit 2 otherwise). Prints a TSV, by address:

  address   VA of the entry (image base + RVA)
  size      bytes of the procedure record (for a public without a procedure: to the next
            function or the end of its section contribution)
  kind      proc-global, proc-local (a static function), public (a code public symbol without a
            procedure record: assembly, objects without debug records)
  class     own, third-party, crt (C runtime), cxx (C++ standard library), import (an import
            thunk), linker: by the library of the object the function came from (msvcpe.module_class)
  std       yes when the undecorated name is the C++ standard library's or a runtime helper's
            (`std::`, `stdext::`, `Concurrency::`, `__std_`, `__crt_`, ...; msvcpe.STD_PREFIXES):
            the standard library code compiled into the program's own objects
  name      the procedure's undecorated name as the compiler recorded it (`Window::OnPaint`)
  mangled   the decorated public name at the address (`?OnPaint@Window@@UEAAXXZ`; `-` for a
            static function, which has no public); `+N` when N more publics share the address
            (identical code folding)
  demangled fast-decomp's demangled form of its name at that address (with --fast-decomp, else -)
  prototype from the type record (`void __cdecl Window::OnPaint(Window*)`: this pointer as written
            in the record's argument list; MSVC records no parameter names in the type)
  file      the source file of the function's first line record (- without line information)
  lines     first-last line in that file
  module    the object file (and library) it came from
  fd        with --fast-decomp: `entry` when fast-decomp's `functions` has a function starting at
            the address, `inside` when the address is inside one, `missed` otherwise

--third-party: path fragments (of the object or its source file, from the build information
record) that make an own object third-party (`\\3rdparty\\`); --own-libs: base names of static
libraries the program builds from its own source (`libopenrct2`). The corpus README of each input
gives the values used for it. --summary prints the counts instead (classes, bytes, identical
code folding: addresses with several distinct names, the `??_E`/`??_G` deleting destructor alias
of one class counted once, classes with vftables, RTTI, exception model, compiler versions and flags,
coverage of prototypes and lines, and fast-decomp's discovery against the PDB with
--fast-decomp); --json prints the summary as JSON.

What comes from where: fast-decomp's CLI (`functions --json --pdb`) gives, for the functions it
discovers, the name it took from the PDB and its demangled form; it does not give the PDB's
function sizes, static functions it did not discover, the module or library of a function, line
information or prototypes in bulk (its PDB reader reads parameters, not line records), so those
come from msvcpe.py, this repository's own reader (scripts/msvcpe.py).
"""
import bisect
import collections
import json
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import msvcpe  # noqa: E402

FLAG_RE = re.compile(r"(?<![\w-])[-/](GR-?|MTd?|MDd?|EH[asc]+|EHs|EHc|GL|O[12xd]|Ob\d|d2FH4-?|guard:cf|Gy-?|Gw|"
                     r"std:\S+|arch:\S+|Zi|Z7|ZI)(?=\s|$)")


def parse_args(argv):
    opts = {"third_party": [], "own_libs": [], "fast_decomp": None, "summary": False, "json": False,
            "lines": True}
    pos = []
    it = iter(argv)
    for a in it:
        if a == "--third-party":
            opts["third_party"] = [x for x in next(it).split(",") if x]
        elif a == "--own-libs":
            opts["own_libs"] = [x for x in next(it).split(",") if x]
        elif a == "--fast-decomp":
            opts["fast_decomp"] = next(it)
        elif a == "--summary":
            opts["summary"] = True
        elif a == "--json":
            opts["summary"] = opts["json"] = True
        elif a == "--no-lines":
            opts["lines"] = False
        elif a.startswith("-"):
            raise SystemExit(f"unknown option {a}\n{__doc__}")
        else:
            pos.append(a)
    if len(pos) != 2:
        raise SystemExit(__doc__)
    return pos, opts


def fast_decomp_functions(fd, binary, pdb):
    """fast-decomp's functions (JSON) with this PDB: {va: entry}."""
    out = subprocess.run([fd, "functions", binary, "--pdb", pdb, "--json", "--no-project"], capture_output=True,
                         check=True).stdout
    return {int(f["address"], 16): f for f in json.loads(out)}


def tpi_virtual_classes(pdb):
    """Distinct names of the class and structure records (definitions) that have a vftable shape."""
    tpi = msvcpe.TypeStream(pdb.stream(2))
    names = set()
    for k in range(len(tpi.offsets)):
        kind, r = tpi.record(tpi.first + k)
        if kind not in (0x1504, 0x1505) or len(r) < 18:
            continue
        prop, vshape = msvcpe.u16(r, 2), msvcpe.u32(r, 12)
        if prop & 0x80 or not vshape:  # forward reference, or no vftable
            continue
        try:
            _, o = msvcpe.numeric_leaf(r, 16)
            names.add(msvcpe.cstr(r, o)[0])
        except msvcpe.FormatError:
            pass
    return names


def main(argv):
    (binary, pdbpath), opts = parse_args(argv)
    pe = msvcpe.PE(open(binary, "rb").read())
    pdb = msvcpe.PDB(open(pdbpath, "rb").read())
    ok, why = msvcpe.match(pe, pdb)
    if not ok:
        print(f"pdb_truth: {pdbpath} is not the PDB of {binary}: {why}", file=sys.stderr)
        return 2
    fns, facts = msvcpe.read_functions(pdb, lines=opts["lines"], prototypes=True)
    mods = pdb.dbi()["modules"]
    sources = [(f["buildinfo"] or {}).get("source") for f in facts]
    mclass = [msvcpe.module_class(m, opts["third_party"], opts["own_libs"], sources[i]) for i, m in enumerate(mods)]
    base = pe.image_base
    fd = None
    if opts["fast_decomp"]:
        fd = fast_decomp_functions(opts["fast_decomp"], binary, pdbpath)
        fd_starts = sorted(fd)
    rows = []
    for f in fns:
        va = base + f.rva
        cls = mclass[f.module]
        std = msvcpe.is_std_name(f.name)
        found = "-"
        demangled = "-"
        if fd is not None:
            e = fd.get(va)
            if e is not None:
                found = "entry"
                demangled = e.get("demangled") or "-"
            else:
                k = bisect.bisect_right(fd_starts, va) - 1
                found = "inside" if k >= 0 and va < fd_starts[k] + max(fd[fd_starts[k]]["size"], 1) else "missed"
        rows.append((f, va, cls, std, found, demangled))
    if opts["summary"]:
        s = summary(pe, pdb, rows, facts, mclass, fd)
        if opts["json"]:
            print(json.dumps(s, indent=1))
        else:
            print_summary(s)
        return 0
    print("address\tsize\tkind\tclass\tstd\tname\tmangled\tdemangled\tprototype\tfile\tlines\tmodule\tfd")
    for f, va, cls, std, found, dem in rows:
        pubs = sorted(set(f.publics))
        mangled = (pubs[0] + (f" +{len(pubs) - 1}" if len(pubs) > 1 else "")) if pubs else "-"
        lines = f"{f.first_line}-{f.last_line}" if f.first_line is not None else "-"
        m = mods[f.module]
        module = m["module"] if m["obj"] in ("", m["module"]) else f"{m['module']} ({m['obj']})"
        cells = [f"{va:#x}", str(f.size), f.kind, cls, "yes" if std else "no", f.name, mangled, dem,
                 f.prototype or "-", f.file or "-", lines, module, found]
        print("\t".join(c.replace("\t", " ").replace("\n", " ") for c in cells))
    return 0


def summary(pe, pdb, rows, facts, mclass, fd):
    s = {"pe": {k: v for k, v in pe.facts().items() if k not in ("sections", "rich")}}
    s["pdb"] = pdb.identity()
    s["pdb"]["dbi_build"] = pdb.dbi()["build"]
    s["pdb"]["modules"] = len(mclass)
    s["modules_by_class"] = dict(collections.Counter(mclass))
    by = collections.Counter()
    size = collections.Counter()
    for f, va, cls, std, _, _ in rows:
        key = cls + ("/std" if std and cls in ("own", "third-party") else "")
        by[key] += 1
        size[key] += f.size
    s["functions"] = len(rows)
    s["functions_by_class"] = dict(sorted(by.items()))
    s["bytes_by_class"] = dict(sorted(size.items()))
    s["kinds"] = dict(collections.Counter(f.kind for f, *_ in rows))
    # code the PDB has no function record for: objects compiled without debug information keep
    # only the publics of their external functions, their static functions have no record
    contrib = sorted((pdb.rva(sec, off), size, mod) for sec, off, size, ch, mod in pdb.dbi()["contributions"]
                     if ch & 0x20 and size > 0 and pdb.rva(sec, off) is not None)
    cstarts = [c[0] for c in contrib]
    covered = [0] * len(contrib)
    for f, *_ in rows:
        k = bisect.bisect_right(cstarts, f.rva) - 1
        if k >= 0 and f.rva < contrib[k][0] + contrib[k][1]:
            covered[k] += min(f.size, contrib[k][0] + contrib[k][1] - f.rva)
    unc = collections.Counter()
    for (rva, size, mod), cov in zip(contrib, covered):
        if size - cov >= 16:
            unc[mclass[mod]] += size - cov
    s["code_without_function_records"] = dict(unc)

    def contrib_class(va):
        k = bisect.bisect_right(cstarts, va - pe.image_base) - 1
        if k >= 0 and va - pe.image_base < contrib[k][0] + contrib[k][1]:
            return mclass[contrib[k][2]]
        return "outside contributions"
    # identical code folding: several distinct function names at one address
    # (the vector deleting destructor `??_E` is an alias of the scalar one `??_G` of the same class
    # when no array delete needs it: one function, not a fold)
    def names_at(f):
        return max(len({("??_G" + p[4:]) if p.startswith("??_E") else p for p in f.publics}), len(f.procnames))
    folded = [f for f, *_ in rows if names_at(f) > 1]
    s["icf"] = {"addresses_with_several_names": len(folded), "names_at_them": sum(names_at(f) for f in folded),
                "deleting_destructor_aliases": sum(1 for f, *_ in rows
                                                   if any(p.startswith("??_E") for p in f.publics)
                                                   and any(p.startswith("??_G") for p in f.publics))}
    pubs = pdb.publics()
    vt = msvcpe.vftables(pdb)
    # a vftable with RTTI has a complete object locator pointer in the word before it: a record
    # {signature 1, offset, cd offset, type descriptor, hierarchy, self} whose self is its own RVA
    no_rtti = set()
    locators = set()
    for rva, cls in vt.items():
        try:
            col = msvcpe.u64(pe.read(rva - 8, 8), 0) - pe.image_base
            rec = pe.read(col, 24) if 0 < col < 1 << 32 else b""
            if len(rec) == 24 and msvcpe.u32(rec, 0) == 1 and msvcpe.u32(rec, 20) == col:
                locators.add(col)
                continue
        except msvcpe.FormatError:
            pass
        no_rtti.add(cls)
    s["classes"] = {"vftables": len(vt), "vftable_classes": len(set(vt.values())),
                    "vftable_classes_without_rtti": len(no_rtti),
                    "rtti_locators": len(locators), "rtti_type_descriptors": sum(1 for n, *_ in pubs if n.startswith("??_R0")),
                    "tpi_classes_with_vfptr": len(tpi_virtual_classes(pdb))}
    names = {n for n, *_ in pubs}
    imports = {n for d in pe.imports().values() for n in d}
    s["exception_handlers"] = sorted(h for h in ("__CxxFrameHandler4", "__CxxFrameHandler3", "__C_specific_handler",
                                                 "__GSHandlerCheck_EH4", "__GSHandlerCheck_EH")
                                     if h in names or h in imports)
    # the exception model in use: the language-specific handler of each .pdata record's unwind
    # information (EHANDLER/UHANDLER flags; chained records have none), named by the PDB's publics
    by_rva = {}
    for n, rva, _ in pubs:
        by_rva.setdefault(rva, n)
    used = collections.Counter()
    for begin, end, unwind in pe.pdata():
        try:
            head = pe.read(unwind, 4)
            flags, codes = head[0] >> 3, head[2]
            if flags & 3 and not flags & 4:
                h = msvcpe.u32(pe.read(unwind + 4 + 2 * ((codes + 1) & ~1), 4), 0)
                used[by_rva.get(h, f"{h + pe.image_base:#x}")] += 1
        except msvcpe.FormatError:
            used["unreadable"] += 1
    s["handlers_used"] = dict(used.most_common())
    s["compiler_generated"] = sum(1 for f, *_ in rows if is_generated(f.name))
    s["prototypes"] = sum(1 for f, *_ in rows if f.prototype)
    s["with_lines"] = sum(1 for f, *_ in rows if f.file)
    own = [f for f, va, cls, std, *_ in rows if cls == "own" and not std]
    s["own_with_lines"] = sum(1 for f in own if f.file)
    s["own_functions"] = len(own)
    comp = collections.Counter()
    for x, cls in zip(facts, mclass):
        c = x["compile"]
        if c:
            comp[f"{cls} {c['version']} {c['backend']}{' ltcg' if c['ltcg'] else ''}"] += 1
    s["compilers"] = dict(comp.most_common())
    flags = collections.Counter()
    nbi = 0
    for x in facts:
        bi = x["buildinfo"]
        if bi and bi.get("args"):
            nbi += 1
            for t in set(FLAG_RE.findall(bi["args"])):
                flags[t] += 1
    s["build_info_modules"] = nbi
    cmd = msvcpe.link_command(pdb) or ""
    s["link_options"] = sorted({o.upper() for o in re.findall(
        r"(?i)(?<![\w-])[-/](OPT:\S+|LTCG\S*|DEBUG\S*|INCREMENTAL\S*|GUARD:\S+|PROFILE|EMITTOOLVERSIONINFO\S*|"
        r"Brepro|NODEFAULTLIB\S*)", cmd) if not o.upper().startswith("LTCGOUT")})
    s["flags"] = dict(flags.most_common())
    if fd is not None:
        real = [r for r in rows if r[2] != "import"]
        found = collections.Counter(r[4] for r in real)
        pdb_starts = {r[1] for r in rows}
        s["fast_decomp"] = {"functions": len(fd), "pdb_functions_not_import": len(real),
                            "pdb_found_at_entry": found["entry"], "pdb_inside_another": found["inside"],
                            "pdb_missed": found["missed"],
                            "fd_not_a_pdb_entry": sum(1 for va in fd if va not in pdb_starts),
                            "fd_not_a_pdb_entry_by_class": dict(collections.Counter(
                                contrib_class(va) for va in fd if va not in pdb_starts)),
                            "fd_named_from_pdb": sum(1 for e in fd.values() if e.get("source") == "pdb"),
                            "missed_by_class": dict(collections.Counter(r[2] for r in real if r[4] == "missed"))}
    return s


def is_generated(name):
    """Functions the compiler makes itself: unwind and catch funclets, dynamic initializers and atexit
    destructors, deleting destructors, vector constructor iterators (names with MSVC's `...' quotes)."""
    return name.startswith("`") or "::`" in name


def print_summary(s):
    for k, v in s.items():
        if isinstance(v, dict):
            print(f"{k}:")
            for a, b in v.items():
                print(f"  {a}: {b}")
        else:
            print(f"{k}: {v}")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
