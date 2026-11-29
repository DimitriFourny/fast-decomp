#!/usr/bin/env python3
"""Measures fast-decomp's and Ghidra's output of an MSVC input against its PDB and source
(docs/MSVC-GROUND-TRUTH.md, "Measured against the PDB"). Both tools ran without the PDB
(run.py: the executable copied alone); the PDB is read here only, by scripts/msvcpe.py.

usage: msvc_measure.py NAME [--out DIR] [--corpus DIR] [--fd-run fd-1] [--ghidra-run ghidra-1]
                       [--extras 12] [--seed msvc-measure]

NAME is openttd, gzdoom or openrct2 (MSVC_INPUTS). Reads OUT/NAME/<fd-run>/export and
OUT/NAME/<ghidra-run>/out (FdBenchDecompile.java; without a finished Ghidra run the Ghidra side
is left out), writes OUT/NAME/msvc-measure.json (the numbers), OUT/NAME/msvc-examples.json
(reproducers: addresses and texts of each kind of miss), OUT/NAME/msvc-functions.tsv (one line
per PDB function with what each tool printed for it) and prints the summary.

Definitions, the same for both tools:

- Classes of functions (pdb_truth.py): own, std (own objects, a name of the C++ standard library
  or a runtime helper), third-party, crt (C runtime), cxx (C++ runtime); import thunks and the
  linker's code are left out. One PDB function per address (identical code folding: an address
  with several names is one function, named by any of them).
- A tool's functions: fast-decomp's index.tsv; Ghidra's functions outside its EXTERNAL block;
  "with text": every fast-decomp function, Ghidra's with status `text`.
- Signatures (own and std functions with a prototype that both printed): the x64 argument
  positions of the prototype (msvcpe.TypeInfo.proto: `this`, a hidden result pointer, the
  parameters; `...` not counted) against the printed declaration's parameters (compare.py's
  parse_decl); void or value (a constructor returns `this`, a hidden result its pointer: value);
  for non-static methods, whether the first parameter's printed type names the class.
- Call sites: every direct call in a printed body whose callee has a PDB prototype and one name
  (a folded callee is left out: its names may have different prototypes), the printed argument
  count against the callee's positions (a variadic callee: at least its fixed positions, counted
  apart). fast-decomp: a call of a function's C name, `/*out r*/`
  arguments not counted; Ghidra: a call of `FUN_<address>` or of a function name that is unique.
- Classes: the PDB's vftables (`X::`vftable'` symbols) and the class records' vtable shapes;
  fast-decomp's classes.tsv (a class "found" when one of its tables is at a PDB vftable's
  address); Ghidra's class namespaces and, where the run wrote it, vftables.tsv. Names compared
  after removing `class`/`struct`/`union`/`enum` and white space.
- Fields: fast-decomp's types.h, class layouts (the FD_FIELDS macro chain and the class's own
  structure) and recovered structures paired with a PDB type through a parameter position of a
  function whose printed parameter count equals the prototype's; Ghidra's structures.tsv where
  written. Against the PDB type's flattened members (msvcpe.TypeInfo.leaves).
- Library names: a function's printed name other than the tool's default (`sub_`, `FUN_`), right
  when it equals one of the PDB's names at the address (base name: the last component without
  template arguments; full: every component without template arguments).
- Text counters: compare.py's count_text, on the functions both printed, by class.
"""

import argparse
import bisect
import collections
import hashlib
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import msvcpe  # noqa: E402
import compare  # noqa: E402

# name: (corpus directory under msvc/, executable, PDB)
MSVC_INPUTS = {
    "openttd": ("openttd-14.1", "openttd.exe", "openttd.pdb"),
    "gzdoom": ("gzdoom-4.7.1", "gzdoom.exe", "gzdoomrd.pdb"),
    "openrct2": ("openrct2-0.5.7", "openrct2.exe", "openrct2-win.pdb"),
}
CATEGORIES = ("own", "std", "third-party", "crt", "cxx")


# ---------------------------------------------------------------------------------------------
# Names


def norm_type(s):
    """A class or type name compared across tools: no class/struct/union/enum keyword, no white
    space or underscore, no calling convention or `__ptr64`, no anonymous namespace (``anonymous
    namespace'`, Ghidra's `_anon_<hex>`), and no quoted scope of a local class (``F'::`2'::`
    before `<lambda_1>`: the PDB names the function, RTTI and Ghidra its whole signature, each
    differently; removing it can make two lambdas of different functions compare equal)."""
    s = s.replace("`anonymous namespace'::", "")
    s = re.sub(r"\b_anon_[0-9A-Fa-f]+::", "", s)
    for _ in range(8):
        t = re.sub(r"`[^`']*'(?:::)?", "", s)
        if t == s:
            break
        s = t
    s = re.sub(r"\b(?:class|struct|union|enum)[\s_]+", "", s)
    # calling conventions and pointer qualifiers that one writer prints and another not;
    # Ghidra writes `_` for a space (`unsigned_int`)
    s = re.sub(r"_*(?:__cdecl|__thiscall|__stdcall|__fastcall|__ptr64)", "", s)
    return re.sub(r"[\s_]+", "", s)


def split_top(name):
    """The `::` components of a name outside template arguments and parentheses."""
    parts, cur, depth = [], "", 0
    i = 0
    while i < len(name):
        c = name[i]
        if c in "<(":
            depth += 1
        elif c in ">)":
            depth -= 1
        if depth == 0 and name.startswith("::", i):
            parts.append(cur)
            cur = ""
            i += 2
            continue
        cur += c
        i += 1
    parts.append(cur)
    return parts


def bare(component):
    """A name component without template arguments, keywords, white space and underscores
    (Ghidra writes `operator_new` for `operator new`)."""
    out, depth = "", 0
    for c in component:
        if c == "<":
            depth += 1
        elif c == ">":
            depth -= 1
        elif depth == 0:
            out += c
    out = re.sub(r"\b(?:class|struct|union|enum)\b", "", out)
    return re.sub(r"[\s_]", "", out)


def name_keys(name):
    """(base, full) comparison keys of a function name; None for an empty one."""
    if not name:
        return None
    name = re.sub(r" \(\d+\)$", "", name.split("(")[0] if not name.startswith("operator") else name)
    parts = split_top(name)
    return bare(parts[-1]), "::".join(bare(p) for p in parts)


def qualifier(name):
    """The class part of `A::B::f` (`A::B`), or None."""
    parts = split_top(re.sub(r" \(\d+\)$", "", name))
    return "::".join(parts[:-1]) if len(parts) > 1 else None


def is_generated(name):
    """pdb_truth.py's rule: compiler-made functions have names with MSVC's quotes."""
    return name.startswith("`") or "::`" in name


def default_fd_name(n):
    return re.match(r"^sub_[0-9a-f]+$", n) is not None


def default_gh_name(n):
    return re.match(r"^(?:thunk_)?FUN_[0-9a-f]+$", n) is not None or n.startswith(("Unwind@", "Catch@", "LAB_"))


# ---------------------------------------------------------------------------------------------
# Ground truth


class Truth:
    def __init__(self, corpus, name):
        d, exe, pdbname = MSVC_INPUTS[name]
        base = os.path.join(corpus, "msvc", d)
        with open(os.path.join(base, "input.json")) as f:
            meta = json.load(f)["pdb_truth"]
        self.exe = os.path.join(base, exe)
        self.pe = msvcpe.PE(open(self.exe, "rb").read())
        pdb = msvcpe.PDB(open(os.path.join(base, pdbname), "rb").read())
        ok, why = msvcpe.match(self.pe, pdb)
        if not ok:
            sys.exit(f"msvc_measure: the PDB does not match: {why}")
        self.pdb = pdb
        fns, facts = msvcpe.read_functions(pdb, lines=True, prototypes=True)
        self.facts = facts
        mods = pdb.dbi()["modules"]
        sources = [(f["buildinfo"] or {}).get("source") for f in facts]
        mclass = [msvcpe.module_class(m, meta["third_party"], meta["own_libs"], sources[i]) for i, m in enumerate(mods)]
        self.types = msvcpe.TypeInfo(msvcpe.TypeStream(pdb.stream(2)))
        base_va = self.pe.image_base
        # Procedures of assembly objects have no real prototype (`void __cdecl memset(void)`).
        self.asm_module = [bool(x["compile"]) and x["compile"]["language"] == "MASM" for x in facts]
        self.fn = {}
        for f in fns:
            cls = mclass[f.module]
            if cls in ("own", "third-party") and msvcpe.is_std_name(f.name):
                cls = "std" if cls == "own" else "third-party"
            self.fn[base_va + f.rva] = (f, cls)
        self.starts = sorted(self.fn)
        self.vftables = {base_va + rva: c for rva, c in msvcpe.vftables(pdb).items()}
        self.mclass, self.mods = mclass, mods
        self.contrib = sorted((base_va + pdb.rva(sec, off), size, mod) for sec, off, size, ch, mod in pdb.dbi()["contributions"]
                              if ch & 0x20 and size > 0 and pdb.rva(sec, off) is not None)
        self._cstarts = [c[0] for c in self.contrib]
        self._proto = {}
        self._bases = {}

    def primary_tables(self):
        """class name -> VA of its primary vftable (the `X::`vftable'` data symbol without
        `{for ...}`)."""
        out = {}
        pdb = self.pdb

        def add(name, seg, off):
            if name.endswith("::`vftable'"):
                rva = pdb.rva(seg, off)
                if rva is not None:
                    out.setdefault(name[:-len("::`vftable'")], self.pe.image_base + rva)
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

    def table_entries(self, va):
        """Entries of the table at va: 8-byte words pointing into an executable section, up to the
        next symbol of the PDB (any public, a vftable) or the first word that does not."""
        if not hasattr(self, "_symbols"):
            base = self.pe.image_base
            self._symbols = sorted({base + rva for _n, rva, _f in self.pdb.publics()} | set(self.vftables))
        k = bisect.bisect_right(self._symbols, va)
        end = self._symbols[k] if k < len(self._symbols) else va + 8 * 4096
        n = 0
        while va + 8 * n < end:
            try:
                p = msvcpe.u64(self.pe.read(va + 8 * n - self.pe.image_base, 8), 0)
            except msvcpe.FormatError:
                break
            sec = self.pe.section_of(p - self.pe.image_base) if p > self.pe.image_base else None
            if sec is None or not sec.executable:
                break
            n += 1
        return n

    def contribution(self, va):
        """(class, object file) of the code contribution holding va, or None."""
        k = bisect.bisect_right(self._cstarts, va) - 1
        if k >= 0 and va < self.contrib[k][0] + self.contrib[k][1]:
            m = self.mods[self.contrib[k][2]]
            return self.mclass[self.contrib[k][2]], m["module"].replace("\\", "/").rsplit("/", 1)[-1]
        return None

    def category(self, va):
        return self.fn[va][1] if va in self.fn else None

    def containing(self, va):
        """(start, function) of the PDB function whose range holds va, or None."""
        k = bisect.bisect_right(self.starts, va) - 1
        if k >= 0:
            s = self.starts[k]
            f = self.fn[s][0]
            if s <= va < s + max(f.size, 1):
                return s, f
        return None

    def names(self, va):
        f = self.fn[va][0]
        return sorted(f.procnames | set(f.publics) | {f.name})

    def folded(self, va):
        f = self.fn[va][0]
        pubs = {("??_G" + p[4:]) if p.startswith("??_E") else p for p in f.publics}
        return max(len(pubs), len(f.procnames)) > 1

    def proto(self, va):
        if va not in self._proto:
            f = self.fn[va][0]
            p = self.types.proto(f.ptype) if f.ptype and not self.asm_module[f.module] else None
            if p is not None:
                # A constructor returns `this` (MSVC); the record says void.
                n = f.name
                q = qualifier(n)
                last = split_top(n)[-1]
                if p["ctor"] or (q and bare(split_top(q)[-1]) == bare(last) and not last.startswith("~")):
                    p = dict(p, ret_void=False, ctor=True)
                if p["hidden_ret"]:
                    p = dict(p, ret_void=False)
            self._proto[va] = p
        return self._proto[va]

    def sig_scope(self, va):
        """own (functions of the source), own compiler-made (``dynamic initializer for ...'`,
        funclets, deleting destructors: names with MSVC's quotes), std, or None."""
        cat = self.category(va)
        if cat == "own":
            return "own compiler-made" if is_generated(self.fn[va][0].name) else "own"
        return cat if cat == "std" else None

    def bases(self, cls):
        """Normalized names of every base class of a class (transitively), from its record."""
        if cls in self._bases:
            return self._bases[cls]
        out, todo = set(), [cls]
        while todo:
            c = todo.pop()
            ti = self.types.by_name.get(c)
            u = self.types.udt(ti) if ti else None
            for _off, b, _n, _k in (u["bases"] if u else []):
                n = self.types.name(b)
                if norm_type(n) not in out:
                    out.add(norm_type(n))
                    todo.append(n)
        self._bases[cls] = out
        return out

    def method_class(self, va):
        """The class the PDB gives the function: a member function's class (static ones too), or the class of a
        compiler-made member (`X::`scalar deleting destructor'`); None for a free function."""
        f = self.fn[va][0]
        p = self.proto(va)
        if p and p["cls"]:
            return p["cls"]  # a member function, static or not
        if "::`" in f.name and not f.name.startswith("`"):
            return f.name.split("::`", 1)[0]
        return None


# ---------------------------------------------------------------------------------------------
# The tools' outputs


def read_fd(export):
    """compare.read_fd, plus the header's signature evidence (`result likely`, ...)."""
    out = {}
    with open(os.path.join(export, "index.tsv")) as f:
        header = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(header)}
        rows = [l.rstrip("\n").split("\t") for l in f]
    for r in rows:
        addr = int(r[col["address"]], 16)
        rec = out[addr] = {"name": r[col["name"]], "demangled": r[col["demangled"]], "state": r[col["state"]],
                           "source": r[col["source"]]}
        with open(os.path.join(export, r[col["file"]]), encoding="utf8", errors="replace") as f:
            lines = f.read().split("\n")
        try:
            brace = lines.index("{")
        except ValueError:
            continue
        j = brace - 1
        while j > 0 and lines[j].startswith("//"):
            j -= 1
        rec["sig"] = lines[j]
        rec["text"] = "\n".join(lines[j:]).rstrip("\n")
        for line in lines[:j]:
            if line.startswith(" *   signature: "):
                m = re.search(r"\[(.*)\]\s*$", line)
                ev = m.group(1) if m else ""
                m = re.search(r"result (likely, forwarded from a callee|likely|proven|undecided)", ev)
                rec["result_evidence"] = m.group(1) if m else "-"
                break
    return out


def load_fd(export):
    fd = read_fd(export)
    classes = []
    with open(os.path.join(export, "classes.tsv")) as f:
        hdr = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(hdr)}
        for line in f:
            r = line.rstrip("\n").split("\t")
            tables = []
            if r[col["tables"]] != "-":
                for t in r[col["tables"]].split(","):
                    a, _, off = t.partition("@")
                    tables.append((int(a, 16), int(off, 16)))
            classes.append({"name": r[col["name"]], "source": r[col["name_source"]], "c_name": r[col["c_name"]],
                            "tables": tables, "slots": int(r[col["slots"]]) if r[col["slots"]].isdigit() else 0})
    cname = {}
    with open(os.path.join(export, "index.tsv")) as f:
        hdr = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(hdr)}
        for line in f:
            r = line.rstrip("\n").split("\t")
            a = int(r[col["address"]], 16)
            cname[r[col["c_name"]]] = a
            fd[a]["c_name"] = r[col["c_name"]]
            fd[a]["size"] = int(r[col["size"]])
    return fd, classes, cname


def load_ghidra(outdir):
    gh = compare.read_ghidra(outdir)
    with open(os.path.join(outdir, "ghidra.c"), encoding="utf8", errors="replace") as f:
        chunks = re.split(r"^//@@FDBENCH (0x[0-9a-f]+)\n", f.read(), flags=re.M)
    for i in range(1, len(chunks), 2):
        a = int(chunks[i], 16)
        if a in gh:
            gh[a]["library_comment"] = "Library Function" in chunks[i + 1].split("{", 1)[0]
    names = {}
    path = os.path.join(outdir, "names.tsv")
    if os.path.exists(path):
        with open(path) as f:
            next(f)
            for line in f:
                a, n, src = line.rstrip("\n").split("\t")
                names[int(a, 16)] = (n, src)
    for a, r in gh.items():
        full = (r["namespace"] + "::" + r["name"]) if r.get("namespace") else r.get("name", "")
        r["full_name"], r["name_source"] = names.get(a, (full, None))
    vft = None
    path = os.path.join(outdir, "vftables.tsv")
    if os.path.exists(path):
        vft = []
        with open(path) as f:
            next(f)
            for line in f:
                a, ns, n, k = line.rstrip("\n").split("\t")
                vft.append((int(a, 16), ns, n, int(k)))
    classes = []
    with open(os.path.join(outdir, "classes.tsv")) as f:
        next(f)
        for line in f:
            n = line.split("\t")[0]
            if not n.startswith("<EXTERNAL>"):
                classes.append(n)
    structs = None
    path = os.path.join(outdir, "structures.tsv")
    if os.path.exists(path):
        structs = collections.defaultdict(lambda: {"length": 0, "fields": []})
        with open(path) as f:
            next(f)
            for line in f:
                s, ln, off, fl, fname, typ = line.rstrip("\n").split("\t")
                structs[s]["length"] = int(ln)
                if off:
                    structs[s]["fields"].append((int(off), int(fl), fname, typ))
    return gh, classes, vft, structs


# ---------------------------------------------------------------------------------------------
# Measure 1: functions


def m_functions(truth, fd, gh, gh_starts, n_extras, seed):
    res = {}
    ex = {}
    tool_sets = {"fd": set(fd)}
    if gh is not None:
        tool_sets["ghidra"] = gh_starts
    for tool, starts in tool_sets.items():
        sorted_starts = sorted(starts)
        c = collections.Counter()

        def inside(va):
            k = bisect.bisect_right(sorted_starts, va) - 1
            if k < 0:
                return False
            s = sorted_starts[k]
            size = fd[s]["size"] if tool == "fd" else 0
            if tool == "ghidra":
                return False  # Ghidra's body extents are not in its output: only entries compared
            return va < s + max(size, 1)
        missed = collections.defaultdict(list)
        for va, (f, cat) in truth.fn.items():
            if cat not in CATEGORIES:
                continue
            c[cat + " pdb"] += 1
            text = va in starts and (tool == "fd" or gh[va].get("status") == "text")
            if text:
                c[cat + " text"] += 1
            elif va in starts:
                c[cat + " no text"] += 1
            else:
                c[cat + " missed"] += 1
                if tool == "fd" and inside(va):
                    c[cat + " missed inside another"] += 1
                missed[cat].append(va)
        extra = sorted(a for a in starts if a not in truth.fn)
        where = collections.Counter()
        for a in extra:
            cont = truth.containing(a)
            ob = truth.contribution(a)
            if ob:
                where[f"in an object of class {ob[0]}"] += 1
            if cont:
                where["inside a PDB function"] += 1
            elif truth.pe.section_of(a - truth.pe.image_base) is None:
                where["outside the sections"] += 1
            else:
                where["no PDB function there"] += 1
        c["extra"] = len(extra)
        if tool == "fd":
            for st, k in collections.Counter(fd[a]["state"] for a in fd).items():
                c[f"state {st}"] = k
        res[tool] = dict(sorted(c.items()))
        res[tool]["extra_where"] = dict(where)
        pick = sorted(extra, key=lambda a: hashlib.sha256(f"{seed}:{tool}:{a:#x}".encode()).hexdigest())[:n_extras]
        rows = []
        for a in pick:
            cont = truth.containing(a)
            rows.append({"address": f"{a:#x}", "inside": (f"{cont[1].name} +{a - cont[0]:#x} ({truth.fn[cont[0]][1]})"
                                                           if cont else None), "object": truth.contribution(a)})
        ex[f"{tool}_extras_sample"] = rows
        ex[f"{tool}_missed_own"] = [f"{a:#x} {truth.fn[a][0].name}" for a in
                                    sorted(missed["own"], key=lambda a: hashlib.sha256(f"{seed}:m:{a:#x}".encode()).hexdigest())[:12]]
    return res, ex


# ---------------------------------------------------------------------------------------------
# Measure 2: signatures


def first_param_type(decl):
    """The printed type of the first parameter of a declaration, or None."""
    d = compare.strip_comments(decl).strip()
    if "(" not in d:
        return None
    inner = d[d.index("(") + 1:]
    depth, cur = 0, ""
    for ch in inner:
        if ch in "(<[":
            depth += 1
        elif ch in ")>]":
            if depth == 0:
                break
            depth -= 1
        if ch == "," and depth == 0:
            break
        cur += ch
    cur = cur.strip()
    m = re.match(r"^(.*?)\s*\b(\w+)$", cur)
    return m.group(1).strip() if m else cur


def class_of_param(t, tool, fd_cname_to_class):
    """The class a printed pointer parameter type names, normalized, or None."""
    if not t:
        return None
    if tool == "fd":
        m = re.match(r"^struct (\w+) \*$", t)
        if not m:
            return None
        return fd_cname_to_class.get(m.group(1))
    m = re.match(r"^(?:const )?([\w:<>, *&]+?) \*$", t)
    if not m or m.group(1).startswith("undefined") or m.group(1) in ("void", "longlong", "ulonglong", "int", "uint",
                                                                       "char", "byte", "code", "ushort", "short"):
        return None
    return m.group(1)


def m_signatures(truth, fd, gh, printed, fd_cname_to_class):
    res = {}
    ex = collections.defaultdict(list)
    for scope in ("own", "own compiler-made", "std"):
        s = collections.Counter()
        for a in printed:
            if truth.sig_scope(a) != scope or truth.folded(a):
                continue
            p = truth.proto(a)
            if p is None:
                continue
            tools = {"fd": compare.parse_decl(fd[a]["sig"])}
            if gh is not None:
                tools["ghidra"] = compare.parse_decl(gh[a]["sig"])
            if any(v is None for v in tools.values()):
                s["unparsed"] += 1
                continue
            s["compared"] += 1
            s["methods"] += p["member"]
            s["variadic"] += p["variadic"]
            for tool, (void, n, var) in tools.items():
                want = p["positions"]
                k = "exact" if n == want else ("fewer" if n < want else "more")
                s[f"{tool} params {k}"] += 1
                if p["member"]:
                    s[f"{tool} method params {k}"] += 1
                if void == p["ret_void"]:
                    s[f"{tool} void right"] += 1
                elif p["ret_void"]:
                    s[f"{tool} value for void"] += 1
                    if tool == "fd":
                        s[f"fd value for void, result {fd[a].get('result_evidence', '?')}"] += 1
                else:
                    s[f"{tool} void for value"] += 1
                if p["variadic"] and var:
                    s[f"{tool} variadic printed"] += 1
                if p["member"]:
                    rec = fd[a] if tool == "fd" else gh[a]
                    t = first_param_type(rec["sig"])
                    got = class_of_param(t, tool, fd_cname_to_class)
                    want_cls = norm_type(p["cls"])
                    if got is None:
                        s[f"{tool} this untyped"] += 1
                    elif norm_type(got) == want_cls or (tool == "ghidra" and norm_type(got) == norm_type(split_top(p["cls"])[-1])):
                        s[f"{tool} this right class"] += 1
                    elif norm_type(got) in truth.bases(p["cls"]):
                        s[f"{tool} this a base class"] += 1
                    else:
                        s[f"{tool} this other class"] += 1
                        if len(ex[f"{scope}_{tool}_this_other"]) < 30:
                            ex[f"{scope}_{tool}_this_other"].append(f"{a:#x} {truth.fn[a][0].name}: printed {t}")
                if n != want and len(ex[f"{scope}_{tool}_params_{k}"]) < 60:
                    ex[f"{scope}_{tool}_params_{k}"].append(
                        f"{a:#x} {truth.fn[a][0].prototype} (positions {want}): {rec_sig(fd, gh, a, tool)}")
                if void != p["ret_void"] and len(ex[f"{scope}_{tool}_void_wrong"]) < 60:
                    ex[f"{scope}_{tool}_void_wrong"].append(f"{a:#x} {truth.fn[a][0].prototype}: {rec_sig(fd, gh, a, tool)}")
            if gh is not None:
                fx = tools["fd"][1] == p["positions"]
                gx = tools["ghidra"][1] == p["positions"]
                s["params both exact"] += fx and gx
                s["params fd only exact"] += fx and not gx
                s["params ghidra only exact"] += gx and not fx
        res[scope] = dict(sorted(s.items()))
    return res, dict(ex)


def rec_sig(fd, gh, a, tool):
    return (fd[a] if tool == "fd" else gh[a])["sig"][:200]


# ---------------------------------------------------------------------------------------------
# Measure 3: call sites

FD_CALL = re.compile(r"\b([A-Za-z_]\w*)\(")
GH_CALL = re.compile(r"(?<![\w>.])((?:[A-Za-z_]\w*::)*~?[A-Za-z_]\w*)\(")


def args_of(clean, raw, open_paren):
    """The printed arguments of the call whose `(` is at open_paren (in the comment-free text
    `clean`, and the same position of `raw`), `/*out r*/` arguments dropped."""
    args, end = split_args(clean, open_paren)
    if args is None:
        return None, end
    raw_args, _ = split_args(raw, open_paren)
    n = 0
    for x in raw_args or []:
        if "/*out" in x or not x.strip():
            continue
        n += 1
    return n, end


def split_args(s, i):
    depth, start, args, j = 0, i + 1, [], i
    in_str = None
    while j < len(s):
        c = s[j]
        if in_str:
            if c == "\\":
                j += 2
                continue
            if c == in_str:
                in_str = None
        elif c in "\"'":
            in_str = c
        elif c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
            if depth == 0:
                args.append(s[start:j])
                return args, j + 1
        elif c == "," and depth == 1:
            args.append(s[start:j])
            start = j + 1
        j += 1
    return None, j


def blank_comments(text):
    t = re.sub(r"/\*.*?\*/", lambda m: " " * len(m.group(0)), text, flags=re.S)
    return re.sub(r"//[^\n]*", lambda m: " " * len(m.group(0)), t)


STRING_LITERAL = re.compile(r'"(?:[^"\\\n]|\\.)*"')


def blank_strings(text):
    """`text` with the contents of its string literals replaced by `_` (same length, the quotes
    kept): a literal such as "fread() failed" is no call of `fread`, and a comma or parenthesis
    inside one is no argument separator."""
    return STRING_LITERAL.sub(lambda m: '"' + "_" * (len(m.group(0)) - 2) + '"', text)


def call_sites(text, resolve, pattern):
    """(callee address, printed argument count, text) of the direct calls of a body."""
    k = text.find("\n{")
    if k < 0:
        return
    body = text[k:]
    clean = blank_strings(blank_comments(body))
    for m in pattern.finditer(clean):
        callee = resolve(m.group(1))
        if callee is None:
            continue
        n, end = args_of(clean, body, m.end() - 1)
        if n is None:
            continue
        yield callee, n, re.sub(r"\s+", " ", body[m.start():end])[:200]


def m_callsites(truth, fd, gh, cname, printed):
    gh_by_name = collections.defaultdict(set)
    if gh is not None:
        for a, r in gh.items():
            if r.get("block") == "EXTERNAL":
                continue
            gh_by_name[r.get("name", "")].add(a)
            if r.get("full_name"):
                gh_by_name[r["full_name"]].add(a)

    def fd_resolve(n):
        return cname.get(n)

    def gh_resolve(n):
        m = re.match(r"^FUN_([0-9a-f]+)$", n)
        if m:
            return int(m.group(1), 16)
        s = gh_by_name.get(n) or gh_by_name.get(n.rsplit("::", 1)[-1])
        return next(iter(s)) if s and len(s) == 1 else None

    res = {}
    ex = collections.defaultdict(list)
    both = set(printed)
    tools = [("fd", fd, fd_resolve, FD_CALL)]
    if gh is not None:
        tools.append(("ghidra", gh, gh_resolve, GH_CALL))
    for tool, out, resolve, pattern in tools:
        c = collections.Counter()
        by_callee = collections.defaultdict(collections.Counter)
        callers = collections.defaultdict(set)
        snippets = collections.defaultdict(list)
        for caller, rec in out.items():
            text = rec.get("text")
            if not text or (tool == "ghidra" and rec.get("status") != "text"):
                continue
            scope = "callers both printed" if caller in both else "other callers"
            for callee, n, snippet in call_sites(text, resolve, pattern):
                if callee not in truth.fn:
                    continue
                cat = truth.category(callee)
                if cat not in CATEGORIES:
                    continue
                if truth.folded(callee):
                    c[f"{scope} folded callee"] += 1
                    continue
                p = truth.proto(callee)
                if p is None:
                    continue
                want = p["positions"]
                if p["variadic"]:
                    # the arguments after the fixed ones are not in the prototype: at least the fixed
                    c[f"{scope} variadic callee {'fewer than the fixed' if n < want else 'at least the fixed'}"] += 1
                    if n > want:
                        c[f"{scope} variadic callee more than the fixed"] += 1
                    continue
                k = "exact" if n == want else ("too few" if n < want else "too many")
                c[f"{scope} {k}"] += 1
                c[f"{scope} callee {cat} {k}"] += 1
                if caller in both and truth.category(caller) == "own" and k != "exact":
                    by_callee[k][callee] += 1
                    callers[k].add(caller)
                    callers[(k, callee)].add(caller)
                    if len(snippets[(k, callee)]) < 3:
                        snippets[(k, callee)].append(f"{caller:#x}: {snippet}")
        for k in ("too few", "too many"):
            c[f"own callers both printed with a site {k}"] = len(callers[k])
            c[f"own callers both printed: callees {k}"] = len(by_callee[k])
            ex[f"{tool}_{k}"] = [{"callee": f"{a:#x}", "prototype": truth.fn[a][0].prototype,
                                  "positions": truth.proto(a)["positions"], "sites": n,
                                  "own callers": len(callers[(k, a)]), "examples": snippets[(k, a)]}
                                 for a, n in by_callee[k].most_common(40)]
        res[tool] = dict(sorted(c.items()))
    return res, dict(ex)


# ---------------------------------------------------------------------------------------------
# Measure 4: classes


def m_classes(truth, fd, fd_classes, gh, gh_classes, gh_vft):
    res = {}
    ex = collections.defaultdict(list)
    T = truth.types
    # The PDB's classes with vftables: by class, its tables; the primary table's slot count: its
    # entries up to the next symbol of the PDB, while they point into code, and at most the class
    # record's vtable shape (which can count a slot the table does not have; the symbols miss a
    # static array of function pointers right after a table). A class whose PDB name is still
    # decorated (a template known only from a public `??_7?$...`) is not compared by name.
    pdb_classes = collections.defaultdict(list)
    for va, c in truth.vftables.items():
        pdb_classes[c].append(va)
    primary = truth.primary_tables()
    slots = {}
    for c, tables in pdb_classes.items():
        t = primary.get(c) or (tables[0] if len(tables) == 1 else None)
        if t is not None:
            n = truth.table_entries(t)
            ti = T.by_name.get(c)
            u = T.udt(ti) if ti else None
            if u and u["slots"]:
                n = min(n, u["slots"])
            slots[c] = (t, n)
    res["pdb"] = {"classes with vftables": len(pdb_classes), "vftables": len(truth.vftables),
                  "primary tables": len(slots)}
    # fast-decomp
    by_table = {}
    for k, c in enumerate(fd_classes):
        for t, off in c["tables"]:
            by_table[t] = (k, off)
    f = collections.Counter()
    for c, tables in pdb_classes.items():
        hits = [by_table[t] for t in tables if t in by_table]
        if not hits:
            f["missed"] += 1
            continue
        f["found"] += 1
        k = hits[0][0]
        if "?" in c:
            f["PDB name decorated, not compared"] += 1
        elif norm_type(fd_classes[k]["name"]) == norm_type(c):
            f["named right"] += 1
        else:
            f["named other"] += 1
            if len(ex["fd_class_named_other"]) < 30:
                ex["fd_class_named_other"].append(f"{c}: {fd_classes[k]['name']} ({fd_classes[k]['source']})")
        if c in slots and slots[c][0] in by_table and by_table[slots[c][0]][1] != 0:
            # the class's only table is a virtual base's: fast-decomp's slot count is the class's
            # table at offset 0, which it does not have
            f["table of a virtual base, slots not compared"] += 1
        elif c in slots and slots[c][0] in by_table:
            kk = by_table[slots[c][0]][0]
            n = slots[c][1]
            got = fd_classes[kk]["slots"]
            f["slots right" if got == n else ("slots more" if got > n else "slots fewer")] += 1
            if got != n and len(ex["fd_class_slots_other"]) < 30:
                ex["fd_class_slots_other"].append(f"{c} ({slots[c][0]:#x}): PDB {n}, fast-decomp {got}")
    f["classes in the model"] = len(fd_classes)
    f["classes in the model at no PDB vftable"] = sum(1 for c in fd_classes if c["tables"] and not any(t in truth.vftables for t, _ in c["tables"]))
    res["fd"] = dict(f)
    # Ghidra
    if gh is not None:
        g = collections.Counter()
        gnames = {norm_type(n) for n in gh_classes}
        g["class namespaces"] = len(gh_classes)
        for c, tables in pdb_classes.items():
            g["named (by name)"] += norm_type(c) in gnames
        if gh_vft is not None:
            at = {a: (ns, k) for a, ns, _n, k in gh_vft}
            for c, tables in pdb_classes.items():
                hits = [at[t] for t in tables if t in at]
                if not hits:
                    g["missed"] += 1
                    continue
                g["found"] += 1
                ns, k = hits[0]
                if "?" in c:
                    g["PDB name decorated, not compared"] += 1
                else:
                    g["named right" if norm_type(ns) == norm_type(c) else "named other"] += 1
                if "?" not in c and norm_type(ns) != norm_type(c) and len(ex["ghidra_class_named_other"]) < 30:
                    ex["ghidra_class_named_other"].append(f"{c}: {ns}")
                if c in slots and slots[c][0] in at:
                    got, n = at[slots[c][0]][1], slots[c][1]
                    g["slots right" if got == n else ("slots more" if got > n else "slots fewer")] += 1
                    if got != n and len(ex["ghidra_class_slots_other"]) < 30:
                        ex["ghidra_class_slots_other"].append(f"{c} ({slots[c][0]:#x}): PDB {n}, Ghidra {got}")
        res["ghidra"] = dict(g)
    # Functions attributed to a class, against the PDB's class of the function.
    fd_class_names = {c["name"] for c in fd_classes if c["source"] != "address"}
    fd_cname_to_class = {c["c_name"]: c["name"] for c in fd_classes}
    att = {}
    for tool in ("fd", "ghidra") if gh is not None else ("fd",):
        a_c = collections.Counter()
        for va, (fn, cat) in truth.fn.items():
            if cat not in CATEGORIES:
                continue
            want = truth.method_class(va)
            rec = (fd if tool == "fd" else gh).get(va)
            got = None
            if rec is not None:
                if tool == "fd":
                    d = rec["demangled"] if rec["demangled"] != "-" else rec["name"]
                    q = qualifier(d.split("(")[0] if "(" in d and not d.startswith("operator") else d)
                    got = q if q in fd_class_names else None
                elif rec.get("kind") == "class":
                    got = rec.get("namespace")
            key = cat if cat in ("own", "std") else "library"
            if want is None and fn.name.startswith("?"):
                # a public without a procedure record (a thunk): its class is in its decorated
                # name only, not compared
                a_c[f"{key} decorated public, not compared"] += 1
                continue
            if want is None:
                if got is not None:
                    a_c[f"{key} free function attributed to a class"] += 1
                    if key == "own" and len(ex[f"{tool}_free_function_in_class"]) < 40:
                        ex[f"{tool}_free_function_in_class"].append(f"{va:#x} {fn.name}: printed in {got}")
                continue
            a_c[f"{key} methods"] += 1
            if rec is None:
                a_c[f"{key} not printed"] += 1
            elif got is None:
                a_c[f"{key} no class"] += 1
            else:
                alts = {norm_type(want)} | {norm_type(qualifier(n)) for n in fn.procnames if qualifier(n)}
                if norm_type(got) in alts:
                    a_c[f"{key} right class"] += 1
                elif norm_type(got) in truth.bases(want):
                    a_c[f"{key} a base class"] += 1
                else:
                    a_c[f"{key} wrong class"] += 1
                    if key == "own" and len(ex[f"{tool}_wrong_class"]) < 60:
                        ex[f"{tool}_wrong_class"].append(f"{va:#x} {fn.name}: {got}")
        att[tool] = dict(sorted(a_c.items()))
    res["attribution"] = att
    # `this` typed with the right class: in m_signatures (methods printed by both); here over
    # every printed method of the program's own code.
    th = {}
    for tool in ("fd", "ghidra") if gh is not None else ("fd",):
        t_c = collections.Counter()
        out = fd if tool == "fd" else gh
        for va, (fn, cat) in truth.fn.items():
            if cat != "own" or va not in out or "sig" not in out[va]:
                continue
            p = truth.proto(va)
            if not p or not p["member"]:
                continue
            t_c["methods printed"] += 1
            t = first_param_type(out[va]["sig"])
            got = class_of_param(t, tool, fd_cname_to_class)
            if got is None:
                t_c["first parameter not a class"] += 1
            elif norm_type(got) == norm_type(p["cls"]) or (tool == "ghidra" and norm_type(got) == norm_type(split_top(p["cls"])[-1])):
                t_c["right class"] += 1
            elif norm_type(got) in truth.bases(p["cls"]):
                t_c["a base class"] += 1
            else:
                t_c["other class"] += 1
        th[tool] = dict(t_c)
    res["this"] = th
    # Virtual call sites, by how they are printed (compare.py's patterns), over all texts.
    v = {"fd": collections.Counter()}
    for a, r in fd.items():
        t = compare.strip_comments(r.get("text", ""))
        cat = truth.category(a) or "no PDB function"
        v["fd"][f"named {cat}"] += len(compare.FD_VCALL_NAMED.findall(t))
        v["fd"][f"slot {cat}"] += len(compare.FD_VCALL_SLOT.findall(t))
    if gh is not None:
        v["ghidra"] = collections.Counter()
        for a, r in gh.items():
            t = compare.strip_comments(r.get("text", ""))
            cat = truth.category(a) or "no PDB function"
            v["ghidra"][f"raw {cat}"] += len(compare.GH_VCALL_RAW.findall(t))
            v["ghidra"][f"named {cat}"] += len(compare.GH_VCALL_NAMED.findall(t))
    res["vcalls"] = {k: dict(sorted(c.items())) for k, c in v.items()}
    return res, dict(ex), fd_cname_to_class


# ---------------------------------------------------------------------------------------------
# Measure 5: fields

FIELD = re.compile(r"\bf0x([0-9a-f]+)_f?(\d+)\b")


def parse_types_h(path):
    """(class fields by class C name, structure fields by structure name, aliases): fields as
    {(offset, bytes)}. A class's fields are those of its FD_FIELDS chain and of its own
    structure outside members of other classes (a base at another offset)."""
    macros, own_struct, structs, alias = {}, {}, {}, {}
    with open(path, encoding="utf8", errors="replace") as f:
        lines = f.read().split("\n")
    i = 0
    while i < len(lines):
        line = lines[i]
        m = re.match(r"^#define FD_FIELDS_(\w+)\s*(FD_FIELDS_\w+)?\s*\\?$", line)
        if m:
            fields = set()
            j = i
            while lines[j].rstrip().endswith("\\") and j + 1 < len(lines):
                j += 1
                for o, w in FIELD.findall(lines[j]):
                    fields.add((int(o, 16), int(w) // 8))
            macros[m.group(1)] = (m.group(2)[10:] if m.group(2) else None, fields)
            i = j + 1
            continue
        m = re.match(r"^#define (s_\w+) (\w+)", line)
        if m:
            alias[m.group(1)] = m.group(2)
            i += 1
            continue
        m = re.match(r"^struct (\w+) \{", line)
        if m:
            name = m.group(1)
            j = i
            body = [line]
            while "} __attribute__((packed));" not in lines[j] and j + 1 < len(lines):
                j += 1
                body.append(lines[j])
            text = "\n".join(body)
            # members that are other classes' structures (a base at an offset) are not this class's fields
            text = re.sub(r"struct \w+ \w+_base;", "", text)
            fields = {(int(o, 16), int(w) // 8) for o, w in FIELD.findall(text)}
            if name.startswith("s_"):
                structs[name] = fields
            else:
                own_struct[name] = fields
            i = j + 1
            continue
        i += 1
    classes = {}
    for c in set(macros) | set(own_struct):
        fields = set(own_struct.get(c, set()))
        k, seen = c, set()
        while k and k in macros and k not in seen:
            seen.add(k)
            base, fs = macros[k]
            fields |= fs
            k = base
        classes[c] = fields
    return classes, structs, alias


def judge_fields(fields, leaves, size=None):
    """Counts of printed fields against the flattened members: exact (a member at the offset with
    the width), part (inside one member), wide (at a member's offset, wider: several members),
    none (padding, beyond the type, or across members); and members covered."""
    c = collections.Counter()
    data = [(o, s) for o, s, _p, k in leaves if k == "member"]
    starts = sorted(data)
    exact = set(data)
    los = [o for o, _ in starts]
    covered = set()
    for o, w in fields:
        if (o, w) in exact:
            c["exact"] += 1
            covered.add((o, w))
            continue
        k = bisect.bisect_right(los, o) - 1
        if k >= 0 and starts[k][0] <= o and o + w <= starts[k][0] + starts[k][1]:
            c["part of a member"] += 1
            continue
        if o in set(los):
            c["at a member, wider"] += 1
            continue
        if any(lo <= o < lo + s for lo, s in starts):
            c["across members"] += 1
            continue
        c["no member there"] += 1
        if size is not None and o >= size:
            c["no member there: beyond the type's size"] += 1
    c["fields"] = len(fields)
    c["members"] = len(data)
    c["members covered exactly"] = len(covered)
    c["members at a printed field's offset"] = len({x for x in data if x[0] in {o for o, _ in fields}})
    return c


def m_fields(truth, fd, export, fd_classes, printed, gh_structs):
    T = truth.types
    by_norm = {}
    for n, ti in T.by_name.items():
        by_norm.setdefault(norm_type(n), ti)
    classes, structs, alias = parse_types_h(os.path.join(export, "types.h"))
    res = {}
    ex = collections.defaultdict(list)
    # class layouts: a class fast-decomp names after a PDB class with a definition
    c = collections.Counter()
    n_cls = 0
    for k in fd_classes:
        fields = classes.get(k["c_name"])
        ti = T.by_name.get(k["name"]) or by_norm.get(norm_type(k["name"]))
        if fields is None or not fields or ti is None:
            continue
        n_cls += 1
        j = judge_fields(fields, T.leaves(ti), T.size(ti))
        c.update(j)
        if j["no member there"] + j["across members"] and len(ex["class_fields_wrong"]) < 20:
            ex["class_fields_wrong"].append(f"{k['name']}: {dict(j)}")
    c["classes"] = n_cls
    res["fd class layouts"] = dict(c)
    # recovered structures paired with a PDB type through parameter positions
    pairs = {}
    for a in printed:
        if truth.category(a) not in ("own", "std") or truth.folded(a):
            continue
        p = truth.proto(a)
        if not p:
            continue
        pf = compare.parse_decl(fd[a]["sig"])
        if pf is None or pf[1] != p["positions"]:
            continue
        positions = ([("this", None)] if p["member"] else []) + ([("ret", None)] if p["hidden_ret"] else []) + \
                    [("arg", t) for t in p["args"]]
        params = params_of(fd[a]["sig"])
        for (kind, t), ptext in zip(positions, params):
            m = re.match(r"^struct (s_\w+) \*", ptext)
            if not m or kind != "arg":
                continue
            tt = T.resolve(T.strip(t))
            if T.kind(tt) != "pointer":
                continue
            if tt < 0x1000:
                continue
            _, r = T.tpi.record(tt)
            pointee = T.resolve(T.strip(msvcpe.u32(r, 0)))
            if T.kind(pointee) not in ("class", "union"):
                continue
            s = m.group(1)
            for _ in range(8):
                if s in alias and alias[s].startswith("s_"):
                    s = alias[s]
                else:
                    break
            pairs.setdefault((s, pointee), a)
    c = collections.Counter()
    for (s, ti), a in pairs.items():
        fields = structs.get(s)
        if not fields:
            continue
        c["pairs"] += 1
        j = judge_fields(fields, T.leaves(ti), T.size(ti))
        c.update(j)
        if j["no member there"] + j["across members"] and len(ex["struct_fields_wrong"]) < 20:
            ex["struct_fields_wrong"].append(f"{s} (from {a:#x}) as {T.name(ti)}: {dict(j)}")
    res["fd recovered structures"] = dict(c)
    if gh_structs is not None:
        c = collections.Counter()
        named = 0
        for path, s in gh_structs.items():
            name = path.rsplit("/", 1)[-1]
            ti = T.by_name.get(name) or by_norm.get(norm_type(name))
            if ti is None:
                continue
            named += 1
            if not s["fields"]:
                c["named after a PDB type, no fields"] += 1
                continue
            fields = {(o, ln) for o, ln, _n, _t in s["fields"]}
            c["with fields"] += 1
            c.update(judge_fields(fields, T.leaves(ti), T.size(ti)))
        c["structures"] = len(gh_structs)
        c["named after a PDB type"] = named
        res["ghidra structures"] = dict(c)
    return res, dict(ex)


def params_of(decl):
    d = compare.strip_comments(decl).strip()
    i = d.find("(")
    if i < 0:
        return []
    args, _ = split_args(d, i)
    return [x.strip() for x in args or []]


# ---------------------------------------------------------------------------------------------
# Measure 6: library names


def m_library(truth, fd, gh, gh_starts):
    res = {}
    ex = collections.defaultdict(list)
    tools = [("fd", fd, set(fd))]
    if gh is not None:
        tools.append(("ghidra", gh, gh_starts))
    for tool, out, starts in tools:
        c = collections.Counter()
        for a in starts:
            rec = out[a]
            if tool == "fd":
                name = rec["demangled"] if rec["demangled"] != "-" else rec["name"]
                if default_fd_name(rec["name"]) or rec.get("source") == "import":
                    continue
                how = rec.get("source", "-")
                if re.search(r"::vf\d+(?: \(\d+\))?$", name):
                    how += " slot number"
            else:
                if rec.get("thunk") or default_gh_name(rec.get("name", "")):
                    continue
                name = rec.get("full_name") or rec.get("name")
                how = "function-id" if rec.get("library_comment") else (rec.get("name_source") or "other")
            cat = truth.category(a) or "no PDB function"
            c[f"{cat} named"] += 1
            c[f"{cat} named by {how}"] += 1
            if a not in truth.fn:
                continue
            k = name_keys(name)
            keys = [name_keys(n) for n in truth.names(a)]
            if any(k and x and k[1] == x[1] for x in keys):
                c[f"{cat} full name right"] += 1
                c[f"{cat} {how} full name right"] += 1
            if any(k and x and k[0] == x[0] for x in keys):
                c[f"{cat} base name right"] += 1
                c[f"{cat} {how} base name right"] += 1
            elif len(ex[f"{tool}_{cat}_{how}_wrong"]) < 25:
                ex[f"{tool}_{cat}_{how}_wrong"].append(f"{a:#x} printed {name!r}, PDB {truth.names(a)[:3]}")
        for cat in CATEGORIES:
            c[f"{cat} functions"] = sum(1 for va, (f, k) in truth.fn.items() if k == cat)
        res[tool] = dict(sorted(c.items()))
    return res, dict(ex)


# ---------------------------------------------------------------------------------------------
# Measure 7: text counters


def m_counters(truth, fd, gh, printed):
    res = {}
    for scope in ("own", "std", "third-party", "runtime"):
        cats = ("crt", "cxx") if scope == "runtime" else (scope,)
        fns = [a for a in printed if truth.category(a) in cats]
        cf, cg = collections.Counter(), collections.Counter()
        nf = collections.Counter()
        ng = collections.Counter()
        for a in fns:
            x = compare.count_text(fd[a]["text"], compare.FD_ARTIFACTS)
            y = compare.count_text(gh[a]["text"], compare.GHIDRA_ARTIFACTS)
            y["warning_comments"] += gh[a].get("warnings_before", 0)
            cf.update(x)
            cg.update(y)
            nf.update(k for k, v in x.items() if v)
            ng.update(k for k, v in y.items() if v)
            nf["no goto"] += x["goto"] == 0
            ng["no goto"] += y["goto"] == 0
        res[scope] = {"functions": len(fns), "fd": dict(cf), "ghidra": dict(cg), "fd_functions_with": dict(nf),
                      "ghidra_functions_with": dict(ng)}
    return res


# ---------------------------------------------------------------------------------------------


def runs(base):
    """Every run's measure.json under OUT/NAME (fd-K, ghidra-K)."""
    out = {}
    for d in sorted(os.listdir(base)):
        p = os.path.join(base, d, "measure.json")
        if os.path.exists(p) and re.match(r"^(fd|ghidra)-\d+$", d):
            with open(p) as f:
                m = json.load(f)
            row = {k: m.get(k) for k in ("wall_s", "cpu_s", "memory_peak_bytes", "anon_peak_bytes", "exit", "timed_out",
                                          "loadavg", "oom_kills")}
            meta = os.path.join(base, d, "out", "meta.json")
            if os.path.exists(meta):
                with open(meta) as f:
                    mm = json.load(f)
                row["ghidra"] = {k: mm.get(k) for k in ("import_end_ms", "analysis_end_ms", "decompile_start_ms",
                                                        "decompile_end_ms", "functions", "status", "threads",
                                                        "decompile_end_memory_peak")}
                row["start_ms"] = m.get("start_ms")
            out[d] = row
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("name", choices=sorted(MSVC_INPUTS))
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    ap.add_argument("--fd-run", default="fd-1")
    ap.add_argument("--ghidra-run")
    ap.add_argument("--extras", type=int, default=12)
    ap.add_argument("--seed", default="msvc-measure")
    args = ap.parse_args()
    if not args.out or not args.corpus:
        sys.exit("msvc_measure: set --out/FDBENCH_OUT and --corpus/FD_CORPUS")
    base = os.path.join(args.out, args.name)
    truth = Truth(args.corpus, args.name)
    export = os.path.join(base, args.fd_run, "export")
    fd, fd_classes, cname = load_fd(export)
    if not args.ghidra_run:
        args.ghidra_run = next((f"ghidra-{k}" for k in range(1, 10)
                                if os.path.exists(os.path.join(base, f"ghidra-{k}", "out", "meta.json"))), None)
    gh = gh_classes = gh_vft = gh_structs = None
    gh_starts = set()
    if args.ghidra_run:
        gh, gh_classes, gh_vft, gh_structs = load_ghidra(os.path.join(base, args.ghidra_run, "out"))
        gh_starts = compare.ghidra_starts(gh)
    printed = sorted(a for a in set(fd) & gh_starts if "text" in fd[a] and gh[a].get("status") == "text"
                     and "text" in gh[a] and not gh[a]["thunk"] and fd[a]["source"] != "import")
    res = {"name": args.name, "fd_run": args.fd_run, "ghidra_run": args.ghidra_run, "printed_both": len(printed),
           "printed_both_by_class": dict(collections.Counter(truth.category(a) or "no PDB function" for a in printed))}
    ex = {}
    res["functions"], e = m_functions(truth, fd, gh, gh_starts, args.extras, args.seed)
    ex.update(e)
    res["classes"], e, fd_cname_to_class = m_classes(truth, fd, fd_classes, gh, gh_classes, gh_vft)
    ex.update(e)
    res["signatures"], e = m_signatures(truth, fd, gh, printed, fd_cname_to_class)
    ex.update(e)
    res["callsites"], e = m_callsites(truth, fd, gh, cname, printed)
    ex.update(e)
    res["fields"], e = m_fields(truth, fd, export, fd_classes, printed, gh_structs)
    ex.update(e)
    res["library"], e = m_library(truth, fd, gh, gh_starts)
    ex.update(e)
    if gh is not None:
        res["counters"] = m_counters(truth, fd, gh, printed)
    res["runs"] = runs(base)
    with open(os.path.join(base, "msvc-measure.json"), "w") as f:
        json.dump(res, f, indent=1)
    with open(os.path.join(base, "msvc-examples.json"), "w") as f:
        json.dump(ex, f, indent=1)
    with open(os.path.join(base, "msvc-functions.tsv"), "w") as f:
        f.write("address\tclass\tname\tpositions\tret_void\tfd\tfd_sig\tghidra\tghidra_sig\n")
        for va, (fn, cat) in sorted(truth.fn.items()):
            if cat not in CATEGORIES:
                continue
            p = truth.proto(va)
            g = gh.get(va) if gh is not None else None
            f.write("\t".join([f"{va:#x}", cat, fn.name, str(p["positions"]) if p else "-",
                               ("void" if p["ret_void"] else "value") if p else "-",
                               "text" if va in fd else "-", fd.get(va, {}).get("sig", "-")[:300],
                               (g.get("status", "-") if g else "-"), (g.get("sig", "-")[:300] if g else "-")]) + "\n")
    print(json.dumps(res, indent=1))


if __name__ == "__main__":
    main()
