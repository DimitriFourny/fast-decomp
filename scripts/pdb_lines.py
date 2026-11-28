#!/usr/bin/env python3
"""Source files and lines of an MSVC binary's code, from its PDB's line records.

usage: pdb_lines.py BINARY PDB [--address VA ...]            the file and line of each address
       pdb_lines.py BINARY PDB --all                         every line record: address, file, line
       pdb_lines.py BINARY PDB --summary [--src DIR] [--check N] [--third-party F,...] [--own-libs L,...]

The line records (C13 `DEBUG_S_LINES` of each module, scripts/msvcpe.py) map code addresses to
the line of the source file the compiler was reading: the function's own file for most code,
a header for an out-of-line copy of an inline function or template, line numbers only (no
columns: MSVC writes none). Code the compiler made itself (unwind funclets, deleting destructors,
dynamic initializers' atexit thunks, implicit destructors) and objects without debug records have
none. Inlined code is attributed to the line of the call (the inline-site records, which say
which inlined function each byte came from, are not read).

--address VA: the record at or before VA within its function's records (`-` when none covers it).
--summary: functions with line records by class (pdb_truth.py's classes); with --src DIR (the
source tree at the release's tag, $FD_CORPUS/src-msvc/NAME): how many distinct files of the own
code exist there (matched by the longest path suffix), and for --check N own functions (every
k-th by address; lambdas and compiler-made functions left out) whether the function's unqualified name occurs in the matched file between 30
lines before its first line record and its last one: the evidence that the PDB describes this
source.
"""
import bisect
import collections
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import msvcpe  # noqa: E402


def records(pdb):
    names = pdb.names_buffer()
    out = []
    for m in pdb.dbi()["modules"]:
        try:
            out.extend(msvcpe.line_table(pdb, m, names))
        except msvcpe.FormatError:
            continue
    out.sort()
    return out


class SourceTree:
    """Maps a PDB path (`D:\\a\\proj\\src\\x.cpp`) to a file of a checkout by the longest suffix."""

    def __init__(self, root):
        self.root = root
        self.by_base = collections.defaultdict(list)
        for d, dirs, files in os.walk(root):
            dirs[:] = [x for x in dirs if x != ".git"]
            for f in files:
                self.by_base[f.lower()].append(os.path.relpath(os.path.join(d, f), root))

    def find(self, path):
        parts = [p for p in re.split(r"[\\/]", path.lower()) if p]
        if not parts:
            return None
        best, best_n = None, 0
        for cand in self.by_base.get(parts[-1], []):
            cp = cand.lower().split(os.sep)
            n = 0
            while n < min(len(cp), len(parts)) and cp[-1 - n] == parts[-1 - n]:
                n += 1
            if n > best_n:
                best, best_n = cand, n
        return best


def is_toolset_path(path):
    """Headers of the compiler, the Windows SDK or a package manager, not of the program."""
    low = path.lower()
    return any(k in low for k in ("\\program files", "\\windows kits\\", "\\microsoft visual studio\\",
                                  "vcpkg_installed", "\\vctools\\", "\\.deps\\", "\\lib\\x64\\include\\"))


def unqualified(name):
    """The last component of an undecorated name, without template arguments (`Foo<int>::Bar<T>` -> `Bar`)."""
    depth = 0
    cut = 0
    s = name
    i = 0
    while i < len(s) - 1:
        c = s[i]
        if c == "<":
            depth += 1
        elif c == ">":
            depth -= 1
        elif depth == 0 and s[i:i + 2] == "::":
            cut = i + 2
            i += 1
        i += 1
    last = s[cut:]
    k = last.find("<")
    return last[:k] if k > 0 else last


def main(argv):
    pos, addrs, opts = [], [], {"all": False, "summary": False, "src": None, "check": 200, "third_party": [],
                                 "own_libs": []}
    it = iter(argv)
    for a in it:
        if a == "--address":
            addrs.append(int(next(it), 0))
        elif a == "--all":
            opts["all"] = True
        elif a == "--summary":
            opts["summary"] = True
        elif a == "--src":
            opts["src"] = next(it)
        elif a == "--check":
            opts["check"] = int(next(it))
        elif a == "--third-party":
            opts["third_party"] = [x for x in next(it).split(",") if x]
        elif a == "--own-libs":
            opts["own_libs"] = [x for x in next(it).split(",") if x]
        elif a.startswith("-"):
            raise SystemExit(__doc__)
        else:
            pos.append(a)
    if len(pos) != 2 or not (addrs or opts["all"] or opts["summary"]):
        raise SystemExit(__doc__)
    pe = msvcpe.PE(open(pos[0], "rb").read())
    pdb = msvcpe.PDB(open(pos[1], "rb").read())
    ok, why = msvcpe.match(pe, pdb)
    if not ok:
        print(f"pdb_lines: {pos[1]} is not the PDB of {pos[0]}: {why}", file=sys.stderr)
        return 2
    base = pe.image_base
    if opts["all"] or addrs:
        recs = records(pdb)
        if opts["all"]:
            print("address\tfile\tline")
            for rva, f, line in recs:
                print(f"{base + rva:#x}\t{f}\t{line}")
            return 0
        fns, _ = msvcpe.read_functions(pdb)
        starts = [f.rva for f in fns]
        keys = [r[0] for r in recs]
        for va in addrs:
            rva = va - base
            k = bisect.bisect_right(keys, rva) - 1
            j = bisect.bisect_right(starts, rva) - 1
            fn = fns[j] if j >= 0 and rva < fns[j].rva + max(fns[j].size, 1) else None
            if k >= 0 and fn is not None and recs[k][0] >= fn.rva:
                print(f"{va:#x}\t{recs[k][1]}\t{recs[k][2]}\t{fn.name}")
            else:
                print(f"{va:#x}\t-\t-\t{fn.name if fn else '-'}")
        return 0
    fns, facts = msvcpe.read_functions(pdb, lines=True)
    mods = pdb.dbi()["modules"]
    cls = [msvcpe.module_class(m, opts["third_party"], opts["own_libs"], (f["buildinfo"] or {}).get("source"))
           for m, f in zip(mods, facts)]
    total, lined = collections.Counter(), collections.Counter()
    for f in fns:
        c = cls[f.module] + ("/std" if msvcpe.is_std_name(f.name) else "")
        total[c] += 1
        lined[c] += f.file is not None
    print("functions with line records, by class:")
    for c in sorted(total):
        print(f"  {c}: {lined[c]} of {total[c]} ({100 * lined[c] / total[c]:.1f} %)")
    own = [f for f in fns if cls[f.module] == "own" and not msvcpe.is_std_name(f.name) and f.file]
    files = sorted({f.file for f in own if not is_toolset_path(f.file)})
    print(f"own functions with lines: {len(own)}, in {len(files)} distinct files of the program "
          f"(and {len({f.file for f in own if is_toolset_path(f.file)})} headers of the toolset, SDK or packages)")
    if opts["src"]:
        tree = SourceTree(opts["src"])
        found = {p: tree.find(p) for p in files}
        print(f"files found in {opts['src']}: {sum(1 for v in found.values() if v)} of {len(files)}")
        missing = [p for p, v in found.items() if not v]
        generated = [p for p in missing if re.search(r"[\\/](build[^\\/]*|generated|out|obj)[\\/]", p.lower())]
        print(f"  not found: {len(missing)}, of them {len(generated)} under a build directory (generated at build time)")
        for p in [p for p in missing if p not in generated][:10]:
            print(f"  not found: {p}")
        named = [f for f in own if not f.name.startswith("`") and "::`" not in f.name and "<lambda" not in f.name
                 and found.get(f.file)]
        step = max(1, len(named) // max(opts["check"], 1))
        sample = named[::step][:opts["check"]]
        hits = 0
        misses = []
        cache = {}
        for f in sample:
            path = os.path.join(opts["src"], found[f.file])
            if path not in cache:
                cache[path] = open(path, encoding="utf-8", errors="replace").read().splitlines()
            text = cache[path]
            word = unqualified(f.name)
            if word.startswith("~"):
                word = word[1:]
            if word.startswith("operator"):
                word = "operator"
            lo = max(0, f.first_line - 31)
            hi = min(len(text), f.last_line)
            if any(word in line for line in text[lo:hi]):
                hits += 1
            else:
                misses.append(f)
        print(f"name check: {hits} of {len(sample)} sampled own functions have their name in the matched file "
              f"between 30 lines before their first line record and their last")
        def macro_named(f):
            word = unqualified(f.name)
            text = cache[os.path.join(opts["src"], found[f.file])][max(0, f.first_line - 31):f.last_line]
            return "_" in word and any(word.split("_", 1)[1] in line for line in text)
        other = [f for f in misses if not macro_named(f)]
        print(f"  of the {len(misses)} others, {len(misses) - len(other)} have the part of the name after its "
              f"first `_` there (a name a macro builds: CCMD(x) -> Cmd_x)")
        for f in other[:10]:
            print(f"  not found: {f.name} {found[f.file]}:{f.first_line}-{f.last_line}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
