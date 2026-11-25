#!/usr/bin/env python3
"""Compares the outputs of one input's runs (run.py): function discovery against the unstripped
twin's symbol table, signatures against the C source, text counters, and the C++ counts.

usage: compare.py NAME [--out DIR] [--corpus DIR] [--examples N] [--ghidra-run DIR]

Reads OUT/NAME/fd-1/export (fast-decomp's export) and OUT/NAME/ghidra-1/out (FdBenchDecompile.java;
--ghidra-run names another run, e.g. the variant ghidra-paramid-1), writes OUT/NAME/compare.json
(compare-ghidra-paramid-1.json for a variant) and prints a summary. The definitions, applied to both tools:

- A tool's function starts: fast-decomp's `index.tsv`; Ghidra's functions outside its EXTERNAL
  block (where it places imported symbols: not code of the file). Addresses are the file's virtual
  addresses (Ghidra's rebase of position-independent ELF images undone).
- Ground truth (ELF inputs made by `strip`): the FUNC symbols of the unstripped file (`readelf -sW`),
  one start per address. Starts in a `.plt*` section are import stubs, which `strip` leaves without a
  symbol: they are counted apart and not as errors.
- Signatures: the method of scripts/sig.py (source definitions defined once, local clones such as
  `.isra.0` skipped), on every function with a symbol start that both tools printed. The printed
  signature is the declaration line of each text: parameter count (`void` and empty lists 0, `...`
  not counted) and whether the result is `void`.
- Text counters: over the functions both tools printed, each function's declaration and body
  (fast-decomp's comment header and the structure declarations before the function are not
  counted, nor Ghidra's comment lines before its declaration, except as warnings).
"""

import argparse
import collections
import json
import os
import random
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import sig  # noqa: E402  scripts/sig.py: the source definitions

sys.path.insert(0, HERE)
from run import INPUTS  # noqa: E402

SOURCES = {"sqlite": "src/sqlite-amalgamation-3540100/sqlite3.c", "lua": "src/lua", "m": "small/m.c"}


def source_path(out, corpus, name):
    """The source of an input for scripts/sig.py's definition patterns: m.c without its
    `__attribute__((noinline))` prefixes (a copy under OUT/NAME), the others as they are."""
    path = os.path.join(corpus, SOURCES[name])
    if name != "m":
        return path
    clean = os.path.join(out, name, "m-source.c")
    with open(path) as f, open(clean, "w") as g:
        g.write(f.read().replace("__attribute__((noinline)) ", ""))
    return clean

# ---------------------------------------------------------------------------------------------
# Reading the outputs


def read_fd(export):
    """address -> {name, state, sig, text, demangled}: text is the declaration and the body."""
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
    return out


def read_ghidra(outdir):
    """address -> {name, namespace, kind, thunk, block, status, ms, sig, text, warnings_before}."""
    out = {}
    with open(os.path.join(outdir, "functions.tsv")) as f:
        header = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(header)}
        for line in f:
            r = line.rstrip("\n").split("\t")
            out[int(r[0], 16)] = {"name": r[col["name"]], "namespace": r[col["namespace"]],
                                  "kind": r[col["namespace_kind"]], "thunk": r[col["thunk"]] == "1",
                                  "block": r[col["block"]], "status": r[col["status"]], "ms": float(r[col["ms"]]),
                                  "message": r[col["message"]]}
    with open(os.path.join(outdir, "ghidra.c"), encoding="utf8", errors="replace") as f:
        chunks = re.split(r"^//@@FDBENCH (0x[0-9a-f]+)\n", f.read(), flags=re.M)
    for i in range(1, len(chunks), 2):
        addr = int(chunks[i], 16)
        text = chunks[i + 1]
        lines = text.split("\n")
        try:
            brace = lines.index("{")
        except ValueError:
            continue
        # The declaration: the lines before `{` (and the blank line Ghidra prints before it), up
        # to the last comment or blank line.
        end = brace
        while end > 0 and not lines[end - 1].strip():
            end -= 1
        j = end
        while j > 0 and lines[j - 1].strip() and not lines[j - 1].rstrip().endswith("*/"):
            j -= 1
        pre = "\n".join(lines[:j])
        rec = out.setdefault(addr, {})
        rec["sig"] = " ".join(l.strip() for l in lines[j:end])
        rec["text"] = "\n".join(lines[j:]).rstrip("\n")
        rec["warnings_before"] = len(re.findall(r"/\* WARNING", pre))
    return out


def ghidra_starts(gh):
    return {a for a, r in gh.items() if r.get("block") != "EXTERNAL"}


# ---------------------------------------------------------------------------------------------
# Ground truth from the unstripped twin


def elf_symbols(path):
    """address -> (size, [names]) of the defined FUNC symbols."""
    out = {}
    txt = subprocess.run(["readelf", "-sW", path], capture_output=True, text=True, check=True).stdout
    in_symtab = False
    for line in txt.split("\n"):
        if line.startswith("Symbol table"):
            in_symtab = "'.symtab'" in line
            continue
        if not in_symtab:
            continue
        p = line.split()
        if len(p) < 8 or p[3] != "FUNC" or p[6] == "UND":
            continue
        addr = int(p[1], 16)
        size = int(p[2], 0) if not p[2].startswith("0x") else int(p[2], 16)
        if addr == 0:
            continue
        name = p[7].split("@")[0]
        s, names = out.get(addr, (0, []))
        out[addr] = (max(s, size), names + [name])
    return out


def elf_sections(path):
    """[(name, start, end, executable)]"""
    txt = subprocess.run(["readelf", "-SW", path], capture_output=True, text=True, check=True).stdout
    out = []
    for m in re.finditer(r"\]\s+(\S+)\s+\S+\s+([0-9a-f]{16})\s+[0-9a-f]+\s+([0-9a-f]+)\s+\S+\s+(\S*)", txt):
        name, addr, size, flags = m.group(1), int(m.group(2), 16), int(m.group(3), 16), m.group(4)
        if addr:
            out.append((name, addr, addr + size, "X" in flags))
    return out


def section_of(sections, a):
    for name, lo, hi, _ in sections:
        if lo <= a < hi:
            return name
    return None


def references(path):
    """(addresses stored in data as R_X86_64_RELATIVE relocations, targets of direct calls and
    jumps in the code): how a missed function start can be reached."""
    rel = set()
    txt = subprocess.run(["readelf", "-rW", path], capture_output=True, text=True, check=True).stdout
    for m in re.finditer(r"R_X86_64_RELATIVE\s+([0-9a-f]+)", txt):
        rel.add(int(m.group(1), 16))
    calls = set()
    dis = subprocess.run(["objdump", "-d", "--no-show-raw-insn", path], capture_output=True, text=True, check=True).stdout
    for m in re.finditer(r"\t(?:call|jmp)\s+([0-9a-f]+) <", dis):
        calls.add(int(m.group(1), 16))
    return rel, calls


def discovery(truth, sections, starts):
    """Found, missed and extra starts of one tool against the symbol starts; extras classified by
    where they are."""
    plt = {a for a in starts if (section_of(sections, a) or "").startswith(".plt")}
    tool = starts - plt
    t = set(truth)
    found = tool & t
    missed = t - tool
    extra = sorted(tool - t)
    ranges = sorted((a, a + s, n[0]) for a, (s, n) in truth.items())
    where = collections.Counter()
    detail = []
    import bisect
    los = [r[0] for r in ranges]
    for a in extra:
        i = bisect.bisect_right(los, a) - 1
        if i >= 0 and ranges[i][0] <= a < ranges[i][1]:
            kind = "inside-symbol"
            ctx = f"{ranges[i][2]}+{a - ranges[i][0]:#x}"
        else:
            kind = "outside-symbols"
            ctx = section_of(sections, a) or "-"
        where[kind] += 1
        detail.append((a, kind, ctx))
    missed_detail = []
    for a in sorted(missed):
        missed_detail.append((a, truth[a][1][0], truth[a][0]))
    return {"truth": len(t), "found": len(found), "missed": len(missed), "extra": len(extra),
            "plt_stubs": len(plt), "extra_where": dict(where)}, detail, missed_detail


# ---------------------------------------------------------------------------------------------
# Signatures


def strip_comments(s):
    s = re.sub(r"/\*.*?\*/", " ", s, flags=re.S)
    return re.sub(r"//[^\n]*", " ", s)


def parse_decl(decl):
    """(returns void, parameter count, variadic) of a printed declaration, or None."""
    d = strip_comments(decl).strip()
    if not d.endswith(")"):
        return None
    depth = 0
    for i in range(len(d) - 1, -1, -1):
        if d[i] == ")":
            depth += 1
        elif d[i] == "(":
            depth -= 1
            if depth == 0:
                head, params = d[:i].strip(), d[i + 1:-1].strip()
                break
    else:
        return None
    # The name is the last token of the head (it may contain `::` and template arguments).
    m = re.match(r"^(.*?)\s*([\w:~<>,\[\]]+|operator\S+)$", head)
    ret = m.group(1) if m else head
    ret = re.sub(r"\b(__thiscall|__fastcall|__stdcall|__cdecl|__vectorcall|static|inline|__noreturn)\b", "", ret).strip()
    parts, cur, dep = [], "", 0
    for ch in params:
        if ch in "(<[":
            dep += 1
        elif ch in ")>]":
            dep -= 1
        if ch == "," and dep == 0:
            parts.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur.strip())
    variadic = "..." in parts
    n = 0 if parts in ([], ["void"]) else len([p for p in parts if p != "..."])
    return ret == "void", n, variadic


# ---------------------------------------------------------------------------------------------
# Text counters

TOKEN = re.compile(r'[A-Za-z_]\w*|0[xX][0-9a-fA-F]+|\d+(?:\.\d+)?(?:[eE][-+]?\d+)?[uUlLfF]*|"(?:\\.|[^"\\])*"|'
                   r"'(?:\\.|[^'\\])*'|->|\+\+|--|<<=|>>=|<<|>>|<=|>=|==|!=|&&|\|\||[-+*/%&|^]=|::|\S")
# A cast: a parenthesised type (a C or tool type name, a struct, or anything with a `*`) before
# an operand.
TYPE_WORDS = (r"(?:u?int(?:8|16|32|64|128)_[tu]|bool|_Bool|char|uchar|short|ushort|int|uint|long|ulong|longlong|"
              r"ulonglong|float|double|float10|void|byte|sbyte|word|dword|qword|undefined\d*|code|v128_t|v256_t|"
              r"double_u|float_u|size_t|ssize_t|wchar_t|wchar16|wchar32|char16_t|char32_t)")
CAST = re.compile(r"(?<![\w)\]])\(\s*(?:(?:const|volatile|unsigned|signed)\s+)*(?:"
                  r"(?:struct|union|enum|class)\s+[\w:]+\s*\**|" + TYPE_WORDS + r"\s*\**|[A-Za-z_][\w:<>]*\s*\*+)\s*\)"
                  r"\s*(?=[\w(*&~!\-\"'])")
KEYWORD_BEFORE = re.compile(r"\b(?:if|while|for|switch|return|sizeof)\s*$")

COMMON = {
    "goto": r"\bgoto\b",
}
GHIDRA_ARTIFACTS = {
    "undefined_types": r"\bundefined\d*\b",
    "CONCAT": r"\bCONCAT\d+\(",
    "SUB": r"\bSUB\d+\(",
    "ZEXT": r"\bZEXT\d+\(",
    "SEXT": r"\bSEXT\d+\(",
    "carry_borrow_ops": r"\b(?:CARRY|SCARRY|SBORROW)\d+\(",
    "extraout_vars": r"\bextraout_\w+",
    "unaff_vars": r"\bunaff_\w+",
    "in_vars": r"\bin_\w+",
    "halt_baddata": r"\bhalt_baddata\(",
    "warning_comments": r"/\* WARNING",
    # Indirect calls: through an address computed in the text (a cast of pointer arithmetic or
    # of a load), or through a named value or field.
    "raw_pointer_calls": r"\(\*+\(code \*+\)",
    "named_pointer_calls": r"\(\*[A-Za-z_][\w.\[\]]*(?:->[A-Za-z_][\w.\[\]]*)*\)\(",
}
FD_ARTIFACTS = {
    "unknown": r"__unknown\(",
    "clobbered": r"__clobbered_\w+",
    "vcall_generic": r"\bVT?CALL\(",
    "vcall_class": r"->vt->\w+\(",
    "indirect_jump": r"__indirect_jump\(",
    "undef": r"__undef\d+\(\)",
    "unset": r"__unset\(",
    "noarg": r"\b__noarg\b",
    "likely_marks": r"/\* likely \*/",
    "raw_pointer_calls": r"\(\(fn_t\)\*\(",
    "named_pointer_calls": r"\(\(fn_t\)[A-Za-z_]",
}


def count_text(text, patterns):
    c = collections.Counter()
    body = strip_comments(text)
    c["lines"] = sum(1 for l in text.split("\n") if l.strip())
    c["tokens"] = len(TOKEN.findall(body))
    c["goto"] = len(re.findall(COMMON["goto"], body))
    n = 0
    for m in CAST.finditer(body):
        if KEYWORD_BEFORE.search(body[:m.start()][-12:]):
            continue
        n += 1
    c["casts"] = n
    for k, p in patterns.items():
        src = text if k in ("warning_comments", "likely_marks") else body
        c[k] = len(re.findall(p, src))
    return c


# ---------------------------------------------------------------------------------------------
# C++ (measure 6)

CPP_INPUTS = ("cpp", "openttd", "godot", "node")
# A virtual call site, by the shape both tools print: a call through a slot of the table whose
# address is an object's first word. fast-decomp: through a class's vtable type (`->vt->slot(`)
# or generically (`VCALL(p, k)`, `VTCALL(t, k)`); Ghidra: through raw pointer arithmetic on the
# loaded table (`(**(code **)(*p + 0x18))(`, `(**(code **)*p)(`), or through a named field of a
# vtable structure (`->vftable->`, `->_vptr`, `->__vftable`).
FD_VCALL_NAMED = re.compile(r"->vt->\w+\(")
FD_VCALL_SLOT = re.compile(r"\bVT?CALL\(")
GH_VCALL_RAW = re.compile(r"\(\*\*\(code \*\*\)\(?\*")
GH_VCALL_NAMED = re.compile(r"(?:vftable|_vptr|__vftable|vfptr|vtable)\w*->\w+\)?\(")


def cpp_counts(export, ghout, fd, gh, fd_starts, gh_starts):
    """Classes named, functions attributed to a class, virtual call sites, `this` typed with a
    class: the same definitions for both tools as far as their outputs allow."""
    out = {"fd": {}, "ghidra": {}}
    # Imports (fast-decomp's import thunks, Ghidra's thunks to its EXTERNAL namespace) are not
    # the program's code.
    fd_starts = {a for a in fd_starts if fd[a]["source"] != "import"}
    gh_starts = {a for a in gh_starts if not gh[a].get("namespace", "").startswith("<EXTERNAL>")}
    names, c_names = set(), set()
    with open(os.path.join(export, "classes.tsv")) as f:
        header = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(header)}
        rows = [l.rstrip("\n").split("\t") for l in f]
    for r in rows:
        if r[col["name_source"]] != "address":
            names.add(r[col["name"]])
        c_names.add(r[col["c_name"]])
    out["fd"]["classes_named"] = len(names)
    out["fd"]["classes_total"] = len(rows)
    attributed = 0
    for a in fd_starts:
        d = fd[a]["demangled"] if fd[a]["demangled"] != "-" else fd[a]["name"]
        d = re.sub(r" \(\d+\)$", "", d)
        q = d.split("(")[0].rsplit("::", 1)[0] if "::" in d.split("(")[0] else None
        if q and q in names:
            attributed += 1
    out["fd"]["functions_in_class"] = attributed
    gh_classes = []
    with open(os.path.join(ghout, "classes.tsv")) as f:
        next(f)
        for line in f:
            name = line.split("\t")[0]
            if not name.startswith("<EXTERNAL>"):
                gh_classes.append(name)
    out["ghidra"]["classes_named"] = len(gh_classes)
    out["ghidra"]["functions_in_class"] = sum(1 for a in gh_starts if gh[a].get("kind") == "class")
    this_fd = this_gh = 0
    for a in fd_starts:
        sg = fd[a].get("sig", "")
        m = re.search(r"struct (\w+) \*this\b", sg)
        if m and m.group(1) in c_names:
            this_fd += 1
    for a in gh_starts:
        sg = gh[a].get("sig", "")
        m = re.search(r"([\w:<>]+) \*this\b", sg)
        if m and not m.group(1).startswith("undefined") and m.group(1) not in ("void", "long", "ulong", "int", "uint"):
            this_gh += 1
    out["fd"]["this_typed"] = this_fd
    out["ghidra"]["this_typed"] = this_gh
    vf = collections.Counter()
    vg = collections.Counter()
    for a in fd_starts:
        t = strip_comments(fd[a].get("text", ""))
        vf["named"] += len(FD_VCALL_NAMED.findall(t))
        vf["slot"] += len(FD_VCALL_SLOT.findall(t))
    for a in gh_starts:
        t = strip_comments(gh[a].get("text", ""))
        vg["raw"] += len(GH_VCALL_RAW.findall(t))
        vg["named"] += len(GH_VCALL_NAMED.findall(t))
    out["fd"]["vcalls"] = dict(vf)
    out["ghidra"]["vcalls"] = dict(vg)
    return out


# ---------------------------------------------------------------------------------------------


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("name")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    ap.add_argument("--examples", type=int, default=12)
    ap.add_argument("--seed", default="fdbench-classify")
    ap.add_argument("--ghidra-run", help="the Ghidra run to compare (default: the first that finished; a variant: ghidra-paramid-1)")
    args = ap.parse_args()
    base = os.path.join(args.out, args.name)
    fd = read_fd(os.path.join(base, "fd-1", "export"))
    suffix = "-" + args.ghidra_run if args.ghidra_run else ""
    if not args.ghidra_run:
        args.ghidra_run = next(f"ghidra-{k}" for k in range(1, 10)
                               if os.path.exists(os.path.join(base, f"ghidra-{k}", "out", "meta.json")))
    gh = read_ghidra(os.path.join(base, args.ghidra_run, "out"))
    fd_starts = set(fd)
    gh_starts = ghidra_starts(gh)
    res = {"name": args.name}
    res["functions"] = {
        "fd": len(fd_starts), "ghidra": len(gh_starts),
        "ghidra_external_block": len(set(gh) - gh_starts),
        "fd_text": sum(1 for r in fd.values() if "text" in r),
        "fd_states": dict(collections.Counter(r["state"] for r in fd.values())),
        "ghidra_status": dict(collections.Counter(gh[a]["status"] for a in gh_starts)),
        "ghidra_thunks": sum(1 for a in gh_starts if gh[a]["thunk"]),
        "both": len(fd_starts & gh_starts),
        "fd_only": len(fd_starts - gh_starts),
        "ghidra_only": len(gh_starts - fd_starts),
    }
    rng = random.Random(args.seed)
    rel, how, _ = INPUTS[args.name]
    examples = {}
    truth = None
    if how == "strip":
        unstripped = os.path.join(args.corpus, rel)
        truth = elf_symbols(unstripped)
        sections = elf_sections(unstripped)
        rel, calls = references(unstripped)
        res["discovery"] = {}
        for tool, starts in (("fd", fd_starts), ("ghidra", gh_starts)):
            summary, extra, missed = discovery(truth, sections, starts)
            res["discovery"][tool] = summary
            examples[f"{tool}_extra"] = [(f"{a:#x}", k, c) for a, k, c in rng.sample(extra, min(args.examples, len(extra)))]
            examples[f"{tool}_missed"] = [(f"{a:#x}", n, s) for a, n, s in rng.sample(missed, min(args.examples, len(missed)))]
            examples[f"{tool}_missed_all"] = [(f"{a:#x}", n, s) for a, n, s in missed][:400]
            if tool == "ghidra":
                # Every missed start outside the `.cold` parts, for FdBenchMissed.java.
                with open(os.path.join(base, "ghidra-missed.txt"), "w") as f:
                    for a, n, _s in missed:
                        if ".cold" not in n:
                            f.write(f"{a:#x}\n")
            how_missed = collections.Counter()
            for a, name, _s in missed:
                if ".cold" in name:
                    continue
                how_missed["called or jumped to directly" if a in calls else
                           "address stored in data (pointer table)" if a in rel else "neither"] += 1
            summary["missed_how_reached"] = dict(how_missed)
            # `.cold` parts: code gcc split off a function; a tool may print it inside its parent.
            cold = {a for a, (_s, names) in truth.items() if all(".cold" in n for n in names)}
            summary["truth_cold"] = len(cold)
            summary["found_without_cold"] = len((set(truth) - cold) & starts)
            summary["missed_without_cold"] = len(set(truth) - cold - starts)
        t = set(truth)
        res["discovery"]["both_found"] = len(t & fd_starts & gh_starts)
        res["discovery"]["fd_only_found"] = len((t & fd_starts) - gh_starts)
        res["discovery"]["ghidra_only_found"] = len((t & gh_starts) - fd_starts)
    else:
        only_fd = sorted(fd_starts - gh_starts)
        only_gh = sorted(gh_starts - fd_starts)
        examples["fd_only"] = [f"{a:#x}" for a in rng.sample(only_fd, min(args.examples, len(only_fd)))]
        examples["ghidra_only"] = [f"{a:#x}" for a in rng.sample(only_gh, min(args.examples, len(only_gh)))]

    printed = sorted(a for a in fd_starts & gh_starts if "text" in fd[a] and "text" in gh.get(a, {})
                     and gh[a]["status"] == "text" and not gh[a]["thunk"]
                     and fd[a]["source"] != "import")
    res["printed_both"] = len(printed)

    # Signatures against the source.
    if truth is not None and args.name in SOURCES:
        defs, dup = sig.source_defs(source_path(args.out, args.corpus, args.name))
        s = collections.Counter()
        sig_examples = collections.defaultdict(list)
        for a in printed:
            if a not in truth:
                continue
            names = truth[a][1]
            name = next((n for n in names if n in defs and n not in dup), None)
            if name is None:
                continue
            rt, n_src, var_src = defs[name]
            src_void = sig.kind(rt) == "void"
            pf, pg = parse_decl(fd[a]["sig"]), parse_decl(gh[a]["sig"])
            if pf is None or pg is None:
                s["unparsed"] += 1
                continue
            s["compared"] += 1
            for tool, (void, n, var) in (("fd", pf), ("ghidra", pg)):
                if n == n_src:
                    s[f"{tool}_params_exact"] += 1
                elif n < n_src:
                    s[f"{tool}_params_fewer"] += 1
                else:
                    s[f"{tool}_params_more"] += 1
                if void == src_void:
                    s[f"{tool}_void_right"] += 1
                elif src_void:
                    s[f"{tool}_value_for_void"] += 1
                else:
                    s[f"{tool}_void_for_value"] += 1
                if var_src:
                    s["variadic_in_source"] += 1 if tool == "fd" else 0
                    s[f"{tool}_variadic_printed"] += 1 if var else 0
            fx, gx = pf[1] == n_src, pg[1] == n_src
            s["params_both_exact"] += fx and gx
            s["params_fd_only_exact"] += fx and not gx
            s["params_ghidra_only_exact"] += gx and not fx
            fv, gv = pf[0] == src_void, pg[0] == src_void
            s["void_both_right"] += fv and gv
            s["void_fd_only_right"] += fv and not gv
            s["void_ghidra_only_right"] += gv and not fv
            if gx and not fx and len(sig_examples["params_ghidra_only"]) < 40:
                sig_examples["params_ghidra_only"].append(f"{a:#x} {name}: src {n_src}, fd {pf[1]}, ghidra {pg[1]}")
            if fx and not gx and len(sig_examples["params_fd_only"]) < 40:
                sig_examples["params_fd_only"].append(f"{a:#x} {name}: src {n_src}, fd {pf[1]}, ghidra {pg[1]}")
            if gv and not fv and len(sig_examples["void_ghidra_only"]) < 40:
                sig_examples["void_ghidra_only"].append(f"{a:#x} {name}: src {'void' if src_void else 'value'}")
            if fv and not gv and len(sig_examples["void_fd_only"]) < 40:
                sig_examples["void_fd_only"].append(f"{a:#x} {name}: src {'void' if src_void else 'value'}")
        res["signatures"] = dict(s)
        examples["signatures"] = dict(sig_examples)

    # Text counters on the functions both printed.
    cf, cg = collections.Counter(), collections.Counter()
    no_goto = {"fd": 0, "ghidra": 0}
    with_artifact = {"fd": collections.Counter(), "ghidra": collections.Counter()}
    for a in printed:
        x = count_text(fd[a]["text"], FD_ARTIFACTS)
        y = count_text(gh[a]["text"], GHIDRA_ARTIFACTS)
        y["warning_comments"] += gh[a].get("warnings_before", 0)
        cf.update(x)
        cg.update(y)
        no_goto["fd"] += x["goto"] == 0
        no_goto["ghidra"] += y["goto"] == 0
        for k, v in x.items():
            if v:
                with_artifact["fd"][k] += 1
        for k, v in y.items():
            if v:
                with_artifact["ghidra"][k] += 1
    res["counters"] = {"functions": len(printed), "fd": dict(cf), "ghidra": dict(cg),
                       "fd_functions_with": dict(with_artifact["fd"]), "ghidra_functions_with": dict(with_artifact["ghidra"]),
                       "no_goto": no_goto}
    if os.path.exists(os.path.join(base, "fd-1", "export", "classes.tsv")) and args.name in CPP_INPUTS:
        res["cpp"] = cpp_counts(os.path.join(base, "fd-1", "export"), os.path.join(base, args.ghidra_run, "out"), fd, gh, fd_starts, gh_starts)
    fd_flat = sum(1 for a in printed if fd[a]["state"] == "internal-error")
    res["counters"]["fd_internal_error_functions"] = fd_flat
    with open(os.path.join(base, f"compare{suffix}.json"), "w") as f:
        json.dump(res, f, indent=1)
    with open(os.path.join(base, f"compare-examples{suffix}.json"), "w") as f:
        json.dump(examples, f, indent=1)
    print(json.dumps(res, indent=1))


if __name__ == "__main__":
    main()
