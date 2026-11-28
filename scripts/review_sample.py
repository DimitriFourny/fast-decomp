#!/usr/bin/env python3
"""Draws functions for an independent review of two decompilers' texts and writes one neutral
file per function (docs/BENCHMARK.md, "Independent reviews"; docs/MSVC-GROUND-TRUTH.md).

usage: review_sample.py NAME COUNT --dir REVIEW_DIR --key KEY_TSV [--seed SEED]
                        [--min-lines 15] [--max-lines 120] [--min-methods N] [--min-vcalls N]
                        [--exclude KEY_TSV ...] [--fd-run fd-1] [--ghidra-run ghidra-1]
                        [--out FDBENCH_OUT] [--corpus FD_CORPUS]

NAME is an input of scripts/bench/run.py with a ground truth:
- ELF with a symbol table and C source (sqlite, lua): the unstripped twin's symbols, the
  definition in the source (scripts/sig.py's rule: defined once);
- PE with a PDB and C++ source (openttd, gzdoom, openrct2: scripts/bench/msvc_measure.py's
  MSVC_INPUTS): the PDB's functions of the program's own code (pdb_truth.py's class `own`, not
  a standard-library name, not compiler-made, not folded), their source file and lines from the
  line records (scripts/pdb_lines.py), the checkout in $FD_CORPUS/src-msvc/.

Candidates: functions both tools printed (fast-decomp's export OUT/NAME/<fd-run>/export, Ghidra's
OUT/NAME/<ghidra-run>/out) whose source definition has MIN to MAX lines, not in an --exclude
key. They are drawn in the order of SHA-256("SEED:name"); with --min-methods / --min-vcalls (PE
only) a candidate is skipped while the slots left would not hold the methods (a non-static
member function by its PDB prototype) or the functions with a virtual call (approximated by the
machine code: a call through a slot of a table whose address was loaded from an object's first
word, `mov rax, QWORD PTR [rcx]` ... `call QWORD PTR [rax+0x18]`) still needed. Each tool is decompiler A in half of the functions: the drawn functions sorted by
SHA-256("SEED:order:name"), alternately.

Each file REVIEW_DIR/NN_<name>.txt: a first line saying which compiler and options built the
function, the source (and for a method the declaration of its class from the checkout), the two
texts under the labels "decompiler A" and "decompiler B" (each from its declaration: no tool's
comment header), and the machine code (`objdump -d -M intel` of the function's range). No tool
is named in the file (checked: the script stops if a text names one). The key (NN, name, address,
input, A=tool, B=tool, method, vcall) goes to KEY_TSV, which must be outside REVIEW_DIR.
"""

import argparse
import hashlib
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "bench"))
import msvcpe  # noqa: E402
import pdb_lines  # noqa: E402
import sig  # noqa: E402
import compare  # noqa: E402
from run import INPUTS  # noqa: E402
from wrong_sample import definition  # noqa: E402
import msvc_measure  # noqa: E402

TOOL_NAMES = re.compile(r"ghidra|fast-decomp|fast_decomp|fd_prelude|fdbench", re.I)
FLAG_RE = re.compile(r"(?<![\w-])[-/](O[12xsd]|Ob\d|GL|GR-?|EH[asc]+|MTd?|MDd?|std:\S+|arch:\S+|guard:cf|Gy-?|Gw)(?=\s|$)")


def h(seed, s):
    return hashlib.sha256(f"{seed}:{s}".encode()).hexdigest()


def objdump(binary, lo, hi):
    out = subprocess.run(["objdump", "-d", "-M", "intel", "--no-show-raw-insn", f"--start-address={lo:#x}",
                          f"--stop-address={hi:#x}", binary], capture_output=True, text=True).stdout
    lines = out.splitlines()
    k = next((i for i, l in enumerate(lines) if l.startswith("Disassembly of section")), 0)
    return "\n".join(l for l in lines[k + 1:] if l.strip())


def excluded(paths):
    out = set()
    for p in paths or []:
        with open(p) as f:
            for line in f:
                parts = line.rstrip("\n").split("\t")
                if len(parts) > 2:
                    out.add(parts[2])  # the address
    return out


# ---------------------------------------------------------------------------------------------
# ELF inputs with C source


def elf_candidates(args):
    binary = os.path.join(args.corpus, INPUTS[args.name][0])
    truth = compare.elf_symbols(binary)
    src = compare.source_path(args.out, args.corpus, args.name)
    defs, dup = sig.source_defs(src)
    files = [src] if os.path.isfile(src) else sorted(
        os.path.join(dp, f) for dp, _, fs in os.walk(src) for f in fs if f.endswith(".c"))
    texts = {f: open(f, encoding="utf8", errors="replace").read() for f in files}
    out = []
    for a, (size, names) in truth.items():
        nm = next((x for x in names if x in defs and x not in dup), None)
        if nm is None:
            continue
        for f, t in texts.items():
            d = definition(t, nm)
            if d:
                first, last, body = d
                out.append({"name": nm, "address": a, "size": size, "lines": last - first + 1,
                            "source": f"{body}", "where": f"{os.path.basename(f)} lines {first}-{last}",
                            "header": "", "method": False, "vcall": False,
                            "built": "compiled with gcc -O2 for x86-64 Linux; the decompilers were given the stripped file"})
                break
    return binary, out


# ---------------------------------------------------------------------------------------------
# PE inputs with a PDB and C++ source


class Checkout:
    def __init__(self, root):
        self.root = root
        self.tree = pdb_lines.SourceTree(root)
        self.cache = {}
        self.class_cache = {}

    def lines(self, rel):
        if rel not in self.cache:
            with open(os.path.join(self.root, rel), encoding="utf8", errors="replace") as f:
                self.cache[rel] = f.read().split("\n")
        return self.cache[rel]

    def definition(self, rel, name, first, last):
        """(start, end, text) of the definition the line records first..last cover: from the
        nearest line at or above `first` that names the function (and a `template` line before
        it) to the brace that closes the body."""
        text = self.lines(rel)
        word = pdb_lines.unqualified(name).lstrip("~")
        if word.startswith("operator"):
            word = "operator"
        start = None
        for i in range(first - 1, max(-1, first - 14), -1):
            if 0 <= i < len(text) and word in text[i]:
                start = i
                break
        if start is None:
            return None
        if start > 0 and text[start - 1].lstrip().startswith("template"):
            start -= 1
        depth, opened = 0, False
        for i in range(start, min(len(text), last + 6)):
            line = re.sub(r"//.*", "", text[i])
            line = re.sub(r"\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'", "", line)
            for c in line:
                if c == "{":
                    depth += 1
                    opened = True
                elif c == "}":
                    depth -= 1
            if opened and depth <= 0:
                return start + 1, i + 1, "\n".join(text[start:i + 1])
        return None

    def class_decl(self, cls, limit=160):
        """(file, first line, text) of the declaration of a class in the checkout, or None."""
        base = pdb_lines.unqualified(cls)
        if cls in self.class_cache:
            return self.class_cache[cls]
        pat = re.compile(r"^\s*(?:template\s*<[^>]*>\s*)?(?:class|struct)\s+(?:[A-Z_][A-Z_0-9]*\s+)*" + re.escape(base)
                         + r"\b(?!\s*;)[^;{]*(\{|$)")
        found = None
        try:
            hits = subprocess.run(["grep", "-rnE", "--include=*.h", "--include=*.hpp", "--include=*.cpp", "--include=*.hh",
                                   r"(class|struct)\s+.*\b" + re.escape(base) + r"\b", self.root],
                                  capture_output=True, text=True).stdout.splitlines()
        except OSError:
            hits = []
        for hit in sorted(hits, key=lambda x: (not x.split(":", 1)[0].endswith((".h", ".hpp", ".hh")), x)):
            path, _, rest = hit.partition(":")
            ln, _, line = rest.partition(":")
            if not pat.match(line):
                continue
            rel = os.path.relpath(path, self.root)
            text = self.lines(rel)
            i0 = int(ln) - 1
            if i0 > 0 and text[i0 - 1].lstrip().startswith("template"):
                i0 -= 1
            depth, opened, end = 0, False, None
            for i in range(i0, min(len(text), i0 + 4000)):
                line2 = re.sub(r"//.*", "", text[i])
                for c in line2:
                    if c == "{":
                        depth += 1
                        opened = True
                    elif c == "}":
                        depth -= 1
                if opened and depth <= 0:
                    end = i
                    break
                if not opened and ";" in line2 and i > i0 + 2:
                    break
            if end is None:
                continue
            body = text[i0:end + 1]
            note = ""
            if len(body) > limit:
                note = f"\n// ... ({len(body) - limit} more lines of the declaration not shown)"
                body = body[:limit]
            found = (rel, i0 + 1, "\n".join(body) + note)
            break
        self.class_cache[cls] = found
        return found


def pe_candidates(args):
    d, exe, _pdb = msvc_measure.MSVC_INPUTS[args.name]
    truth = msvc_measure.Truth(args.corpus, args.name)
    checkout = Checkout(os.path.join(args.corpus, "src-msvc", d))
    facts_built = module_build(truth)
    out = []
    found_file = {}
    for va, (f, cat) in truth.fn.items():
        if cat != "own" or not f.file or msvc_measure.is_generated(f.name) or truth.folded(va):
            continue
        if f.first_line is None or f.last_line is None:
            continue
        if f.file not in found_file:
            found_file[f.file] = None if pdb_lines.is_toolset_path(f.file) else checkout.tree.find(f.file)
        rel = found_file[f.file]
        if rel is None:
            continue
        span = f.last_line - f.first_line + 1
        if span < args.min_lines - 14 or span > args.max_lines + 14:
            continue
        p = truth.proto(va)
        out.append({"name": f.name, "address": va, "size": f.size, "rel": rel, "first": f.first_line,
                    "last": f.last_line, "method": bool(p and p["member"]), "cls": p["cls"] if p and p["member"] else None,
                    "built": facts_built.get(f.module, "compiled with MSVC for x64"), "_checkout": checkout})
    return truth.exe, out


def module_build(truth):
    """module index -> the first line's description of how the object was compiled."""
    out = {}
    for i, x in enumerate(truth.facts):
        c = x["compile"]
        bi = x["buildinfo"] or {}
        flags = sorted(set(FLAG_RE.findall(bi.get("args") or "")))
        ver = c["backend"] if c else "?"
        out[i] = (f"compiled with MSVC cl {ver} for x64 Windows (arguments in rcx, rdx, r8, r9, then the stack; "
                  f"xmm0-xmm3 for floating point)" + (f", options {' '.join('/' + f for f in flags)}" if flags else "")
                  + ("; link-time code generation" if c and c["ltcg"] else "")
                  + "; the decompilers were given the executable without its PDB")
    return out


def complete_pe(c, binary):
    """Fills a PE candidate's source, lines and virtual-call flag; False when the source is not found."""
    co = c["_checkout"]
    d = co.definition(c["rel"], c["name"], c["first"], c["last"])
    if d is None:
        return False
    start, end, body = d
    c["lines"] = end - start + 1
    c["source"] = body
    c["where"] = f"{c['rel']} lines {start}-{end}"
    c["header"] = ""
    if c["method"]:
        decl = co.class_decl(c["cls"])
        if decl:
            c["header"] = f"== declaration of the class {c['cls']} ({decl[0]} line {decl[1]})\n{decl[2]}\n\n"
        else:
            c["header"] = f"== declaration of the class {c['cls']}: not found in the source tree\n\n"
    c["asm"] = objdump(binary, c["address"], c["address"] + max(c["size"], 1))
    c["vcall"] = has_vcall(c["asm"])
    return True


def has_vcall(asm):
    """A virtual call in the machine code: a call through a slot of a table whose address was
    loaded from an object's first word (`mov rax, QWORD PTR [rcx]` ... `call QWORD PTR [rax+0x18]`)."""
    vptr = set()
    for line in asm.split("\n"):
        m = re.search(r"\bmov\s+(r\w+),QWORD PTR \[(r\w+)\]$", line.strip())
        if m:
            vptr.add(m.group(1))
            continue
        m = re.search(r"\b(?:call|jmp)\s+QWORD PTR \[(r\w+)(?:\+0x[0-9a-f]+)?\]", line)
        if m and m.group(1) in vptr:
            return True
        m = re.search(r"\b(?:mov|lea|add|sub|xor|movzx|movsxd|pop|imul|and|or)\s+(r\w+),", line)
        if m:
            vptr.discard(m.group(1))
    return False


# ---------------------------------------------------------------------------------------------


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("name")
    ap.add_argument("count", type=int)
    ap.add_argument("--dir", required=True)
    ap.add_argument("--key", required=True)
    ap.add_argument("--seed", default="fd-review-msvc")
    ap.add_argument("--min-lines", type=int, default=15)
    ap.add_argument("--max-lines", type=int, default=120)
    ap.add_argument("--min-methods", type=int, default=0)
    ap.add_argument("--min-vcalls", type=int, default=0)
    ap.add_argument("--exclude", action="append")
    ap.add_argument("--fd-run", default="fd-1")
    ap.add_argument("--ghidra-run", default="ghidra-1")
    ap.add_argument("--out", default=os.environ.get("FDBENCH_OUT"))
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    args = ap.parse_args()
    if not args.out or not args.corpus:
        sys.exit("review_sample: set --out/FDBENCH_OUT and --corpus/FD_CORPUS")
    rdir, key = os.path.abspath(args.dir), os.path.abspath(args.key)
    if key.startswith(rdir + os.sep):
        sys.exit("review_sample: the key must be outside the review directory")
    base = os.path.join(args.out, args.name)
    fd = compare.read_fd(os.path.join(base, args.fd_run, "export"))
    gh = compare.read_ghidra(os.path.join(base, args.ghidra_run, "out"))
    pe = args.name in msvc_measure.MSVC_INPUTS
    binary, cands = pe_candidates(args) if pe else elf_candidates(args)
    skip = excluded(args.exclude)
    cands = [c for c in cands if "text" in fd.get(c["address"], {}) and gh.get(c["address"], {}).get("status") == "text"
             and "text" in gh[c["address"]] and not gh[c["address"]].get("thunk") and f"{c['address']:#x}" not in skip]
    cands.sort(key=lambda c: h(args.seed, c["name"] + f"@{c['address']:#x}"))
    picked = []
    methods = vcalls = 0
    considered = 0
    for c in cands:
        if len(picked) == args.count:
            break
        if pe:
            if not complete_pe(c, binary):
                continue
            if not args.min_lines <= c["lines"] <= args.max_lines:
                continue
        elif not args.min_lines <= c["lines"] <= args.max_lines:
            continue
        considered += 1
        left = args.count - len(picked) - 1
        need_m = max(0, args.min_methods - methods - c["method"])
        need_v = max(0, args.min_vcalls - vcalls - c["vcall"])
        if left < max(need_m, need_v):
            continue
        picked.append(c)
        methods += c["method"]
        vcalls += c["vcall"]
    if len(picked) < args.count:
        print(f"review_sample: only {len(picked)} functions qualify", file=sys.stderr)
    order = {c["address"]: i % 2 for i, c in enumerate(sorted(picked, key=lambda c: h(args.seed, "order:" + c["name"] + f"@{c['address']:#x}")))}
    os.makedirs(rdir, exist_ok=True)
    os.makedirs(os.path.dirname(key), exist_ok=True)
    with open(key, "w") as k:
        k.write("n\tname\taddress\tinput\tA\tB\tmethod\tvcall\tsource\n")
        for n, c in enumerate(picked, 1):
            a = c["address"]
            a_tool, b_tool = ("fast-decomp", "ghidra") if order[a] == 0 else ("ghidra", "fast-decomp")
            texts = {"fast-decomp": fd[a]["text"].strip(), "ghidra": gh[a]["text"].strip()}
            for t in texts.values():
                if TOOL_NAMES.search(t):
                    sys.exit(f"review_sample: a text of {a:#x} names a tool: {TOOL_NAMES.search(t).group(0)}")
            asm = c.get("asm") or objdump(binary, a, a + max(c["size"], 1))
            safe = re.sub(r"[^\w]+", "_", pdb_lines.unqualified(c["name"]) if pe else c["name"]).strip("_")[:60]
            cls = re.sub(r"[^\w]+", "_", pdb_lines.unqualified(c["cls"]))[:40] + "_" if c.get("cls") else ""
            path = os.path.join(rdir, f"{n:02}_{cls}{safe}.txt")
            doc = (f"== function {n:02}: {c['name']}  ({c['where']}; {c['built']}; machine code at {a:#x})\n\n"
                   f"== original source\n{c['source']}\n\n" + c["header"] +
                   f"== decompiler A\n{texts[a_tool]}\n\n== decompiler B\n{texts[b_tool]}\n\n"
                   f"== machine code (objdump -d -M intel of the function's range)\n{asm}\n")
            if TOOL_NAMES.search(doc):
                sys.exit(f"review_sample: the file of {a:#x} names a tool: {TOOL_NAMES.search(doc).group(0)}")
            with open(path, "w") as o:
                o.write(doc)
            k.write(f"{n:02}\t{c['name']}\t{a:#x}\t{args.name}\tA={a_tool}\tB={b_tool}\t{int(c['method'])}\t{int(c['vcall'])}\t{c['where']}\n")
            print(f"{n:02} {a:#x} {c['name'][:90]} ({c['lines']} lines, method {int(c['method'])}, vcall {int(c['vcall'])})")
    print(f"{len(cands)} candidates; {considered} with a source definition of {args.min_lines}-{args.max_lines} lines examined; "
          f"{len(picked)} drawn: {methods} methods, {vcalls} with a virtual call")


if __name__ == "__main__":
    main()
