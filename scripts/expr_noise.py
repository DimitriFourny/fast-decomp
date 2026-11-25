#!/usr/bin/env python3
"""Counts the expression, variable and type noise of a fast-decomp export (docs/internals/EMIT.md,
"Readability noise"): casts by class, vector helpers, 128-bit variables, float bit conversions,
image addresses printed as decimal numbers, `(void)` statements, declared variables, lines and
C tokens.

usage: scripts/expr_noise.py BINARY EXPORT.c [--json] [--examples CLASS] [--functions]

EXPORT.c is a single-file export of BINARY (`fast-decomp export BINARY --out EXPORT.c
--single-file`); BINARY gives the section addresses (`objdump -h`). Prints, per counter, the
total over the export and the per-function median. Casts are classified from the declarations
of the function the cast is in:

  access      the type of a memory access, `*(uint32_u *)p`
  same        the operand's declared type: the cast changes nothing
  sign        an integer of the same width, other signedness
  width       an integer of another width
  ptr-int     a pointer to an integer or back (a string literal, `&x`, a pointer variable)
  ptr-ptr     one pointer type to another (`(struct s *)v`, `(char *)p`, `(void *)p`)
  float       to or from `float`/`double`
  expr        the operand is an expression whose type the text does not declare
"""

import argparse
import bisect
import collections
import json
import os
import re
import statistics
import subprocess
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench"))
from compare import CAST, KEYWORD_BEFORE, TOKEN, strip_comments  # noqa: E402

INT = re.compile(r"^(u?)int(8|16|32|64|128)_t$")
DECL = re.compile(r"^    (?P<ty>(?:const )?(?:struct \w+|[A-Za-z_]\w*))(?P<rest> .*);(?:\s*//.*)?$")
VECTOR_HELPER = re.compile(r"\bv_\w+\(")
SHUFFLE = re.compile(r"\bv_shuffle\w*\(")
AS_BITS = re.compile(r"\bas_(?:u64|u32|f64|f32)\(")
VOID_STMT = re.compile(r"^\s*\(void\)", re.M)
DECIMAL = re.compile(r"(?<![\w.])(\d{3,})(?![\w.])")
HEX = re.compile(r"(?<![\w.])0x([0-9a-f]{3,})(?![\w.])")
DATA_SECTIONS = re.compile(r"^\.(?:rodata|rdata|data|bss|data\.rel\.ro|tbss|tdata)")
CODE_SECTIONS = re.compile(r"^\.text")


def sections(binary):
    """(start, end, kind) of the code and data sections, sorted."""
    out = []
    text = subprocess.run(["objdump", "-h", binary], capture_output=True, text=True, check=True).stdout
    for line in text.splitlines():
        f = line.split()
        if len(f) < 4 or not f[0].isdigit():
            continue
        name, size, vma = f[1], int(f[2], 16), int(f[3], 16)
        kind = "data" if DATA_SECTIONS.match(name) else "code" if CODE_SECTIONS.match(name) else None
        if kind and size:
            out.append((vma, vma + size, kind))
    out.sort()
    return out


def section_kind(secs, starts, v):
    i = bisect.bisect_right(starts, v) - 1
    if i >= 0 and secs[i][0] <= v < secs[i][1]:
        return secs[i][2]
    return None


def functions(text):
    """(name, signature, declaration lines, body lines) of each function of a single-file export."""
    lines = text.split("\n")
    i, n = 0, len(lines)
    while i < n:
        line = lines[i]
        if line.startswith("/* ") and " @ 0x" in line:
            name = line[3:].split(" @ ")[0]
            while i < n and not lines[i].rstrip().endswith("*/"):
                i += 1
            i += 1
            sig = None
            while i < n and lines[i] != "{":
                l = lines[i]
                if l and not l.startswith(("//", " ", "}", "struct ", "_Static_assert", "#", "union ")):
                    sig = l
                i += 1
            i += 1
            decls, body = [], []
            while i < n and lines[i] != "":
                if lines[i] == "}":
                    break
                decls.append(lines[i])
                i += 1
            while i < n and lines[i] != "}":
                body.append(lines[i])
                i += 1
            yield name, sig, decls, body
        i += 1


def split_names(rest):
    """`*v1, v2, local_40[64]` -> [(name, pointer, array)]."""
    out = []
    for part in rest.split(","):
        part = part.strip()
        m = re.match(r"^(\**)\s*(\w+)(\[\d*\])?", part)
        if m:
            out.append((m.group(2), bool(m.group(1)), bool(m.group(3))))
    return out


def declared_types(sig, decls):
    """name -> C type of the parameters and locals."""
    types = {}
    if sig and "(" in sig:
        params = sig[sig.index("(") + 1: sig.rindex(")")]
        for p in params.split(","):
            p = p.strip()
            m = re.match(r"^(.*?)(\w+)$", p)
            if m and m.group(2) not in ("void",):
                types[m.group(2)] = m.group(1).strip()
    for d in decls:
        m = DECL.match(d)
        if not m:
            continue
        for name, ptr, arr in split_names(m.group("rest")):
            types[name] = m.group("ty") + (" *" if ptr else "") + ("[]" if arr else "")
    return types


def kind_of(ty):
    """('int', bits, signed) / ('ptr',) / ('float', bits) / None."""
    ty = ty.strip()
    if ty.endswith("[]") or ty.endswith("*"):
        return ("ptr",)
    m = INT.match(ty)
    if m:
        return ("int", int(m.group(2)), m.group(1) == "")
    if ty in ("float", "double"):
        return ("float", 32 if ty == "float" else 64)
    if ty == "bool":
        return ("int", 1, False)
    if ty == "v128_t":
        return ("int", 128, False)
    return None


def operand_type(after, types):
    """The declared type of the operand that starts `after`, when the text says it."""
    if after.startswith('"') or after.startswith("u\""):
        return "char *"
    m = re.match(r"&?(\w+)", after)
    if not m:
        return None
    name = m.group(1)
    rest = after[m.end():]
    if after.startswith("&"):
        if rest.startswith("->") or rest.startswith("["):
            return None
        return "& *"
    # a bare variable: the next character must end the operand
    if rest[:2] in ("->",) or rest[:1] in ("[", "("):
        return None
    return types.get(name)


def classify(cast, after, before, types):
    if before.endswith("*"):
        return "access"
    target = re.sub(r"\s+", " ", cast.strip()[1:-1].strip())
    src = operand_type(after, types)
    if src is None:
        return "expr"
    if src == target:
        return "same"
    a, b = kind_of(target), kind_of(src)
    if a is None or b is None:
        return "ptr-ptr" if target.endswith("*") and src.endswith("*") else "expr"
    if a[0] == "ptr" and b[0] == "ptr":
        return "ptr-ptr"
    if a[0] == "ptr" or b[0] == "ptr":
        return "ptr-int"
    if a[0] == "float" or b[0] == "float":
        return "float"
    if a[1] == b[1]:
        return "sign"
    return "width"


def count(binary, export, want_examples=None):
    secs = sections(binary)
    starts = [s[0] for s in secs]
    text = open(export, encoding="utf8", errors="replace").read()
    totals = collections.Counter()
    per_fn = collections.defaultdict(list)
    examples = []
    for name, sig, decls, body in functions(text):
        c = collections.Counter()
        types = declared_types(sig, decls)
        joined = strip_comments("\n".join(body))
        c["lines"] = sum(1 for l in body if l.strip()) + len(decls) + 1
        c["tokens"] = len(TOKEN.findall(joined)) + len(TOKEN.findall(strip_comments("\n".join(decls))))
        c["vars_declared"] = len(types) - (len(declared_types(sig, [])) if sig else 0)
        for d in decls:
            m = DECL.match(d)
            if m and m.group("ty") in ("uint128_t", "int128_t", "v128_t"):
                c["u128_vars"] += len(split_names(m.group("rest")))
        if sig:
            c["u128_params"] = len(re.findall(r"\b(?:u?int128_t|v128_t) \w+[,)]", sig))
        c["vector_helpers"] = len(VECTOR_HELPER.findall(joined))
        c["shuffles"] = len(SHUFFLE.findall(joined))
        c["as_bits"] = len(AS_BITS.findall(joined))
        c["void_stmts"] = len(VOID_STMT.findall(joined))
        for m in DECIMAL.finditer(joined):
            k = section_kind(secs, starts, int(m.group(1)))
            if k:
                c["decimal_in_" + k] += 1
                if want_examples == "decimal" and len(examples) < 30:
                    examples.append(f"{name}: {m.group(1)} = {int(m.group(1)):#x}")
        for m in HEX.finditer(joined):
            k = section_kind(secs, starts, int(m.group(1), 16))
            if k:
                c["hex_in_" + k] += 1
                if want_examples == "hex" and k == "data" and len(examples) < 60:
                    ls = joined.rfind("\n", 0, m.start()) + 1
                    examples.append(f"{name}: {joined[ls:joined.find(chr(10), m.end())].strip()[:160]}")
        for m in CAST.finditer(joined):
            if KEYWORD_BEFORE.search(joined[:m.start()][-12:]):
                continue
            k = classify(m.group(0), joined[m.end():m.end() + 64].lstrip(), joined[max(0, m.start() - 2):m.start()], types)
            c["casts"] += 1
            if k != "access":
                c["casts_no_access"] += 1
            c["cast_" + k] += 1
            if want_examples == k and len(examples) < 40:
                ls = joined.rfind("\n", 0, m.start()) + 1
                le = joined.find("\n", m.end())
                examples.append(f"{name}: {joined[ls:le].strip()}")
        for k, v in c.items():
            totals[k] += v
        totals["functions"] += 1
        for k in KEYS:
            per_fn[k].append(c.get(k, 0))
    medians = {k: statistics.median(v) if v else 0 for k, v in per_fn.items()}
    return totals, medians, examples


KEYS = ["lines", "tokens", "vars_declared", "casts", "casts_no_access", "cast_access", "cast_same", "cast_sign",
        "cast_width", "cast_ptr-int", "cast_ptr-ptr", "cast_float", "cast_expr", "vector_helpers", "shuffles",
        "u128_vars", "u128_params", "as_bits", "decimal_in_data", "decimal_in_code", "hex_in_data", "hex_in_code", "void_stmts"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("export")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--examples")
    args = ap.parse_args()
    totals, medians, examples = count(args.binary, args.export, args.examples)
    if args.json:
        print(json.dumps({"totals": totals, "medians": medians}))
        return
    print(f"{args.export}: {totals['functions']} functions")
    for k in KEYS:
        print(f"  {k:18} {totals.get(k, 0):>10,}  median {medians.get(k, 0)}")
    for e in examples:
        print("   ", e)


if __name__ == "__main__":
    main()
