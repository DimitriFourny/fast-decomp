#!/usr/bin/env python3
"""Counts readability noise in a fast-decomp export (docs/internals/EMIT.md, "Measured noise").

usage: scripts/noise.py EXPORT [EXPORT...] [--json] [--examples PATTERN]

EXPORT is a single-file export (`fast-decomp export FILE --out F.c --single-file`) or a directory
export (`--out DIR`: every `functions/**/*.c` file and `types.h` are read). Only function bodies
count (the comment header of each function is skipped); `types.h` (or the declarations at the top
of a single file) are counted separately. Prints one line per pattern: occurrences and the number
of functions containing it. `--examples NAME` prints up to 20 matching lines of that pattern.
"""

import argparse
import collections
import glob
import json
import os
import re
import sys

# Patterns over body lines. Each counts matches (not lines).
PATTERNS = [
    # 1. arguments wider than the parameter
    ("clobbered", r"__clobbered_\w+"),
    ("narrow_mask_or", r"& 0xffffffff(?:ffffff00|ffff0000|00000000)\) \|"),
    # 9. likely marks
    ("likely_mark", r"/\* likely \*/"),
    ("likely_result", r"^\w[\w ]*\*? ?/\* likely \*/ \w+\("),
    # 5. structures and fields
    ("field_addr_cast", r"\(void \*\)\(\(uint64_t\)\w+ \+ \d+\)"),
    ("int_ptr_plus", r"\(uint64_t\)a\d+ \+ (?:0x)?[0-9a-f]+"),
    ("field_access", r"->(?:field_0x|f0x)"),
    ("raw_mem_access", r"\*\((?:u?int\d+|double|float)_u \*\)"),
    ("as_bits", r"\bas_(?:u64|u32|f64|f32)\("),
    ("as_roundtrip", r"\bas_(?:u64|u32)\(as_f(?:64|32)\(|\bas_f(?:64|32)\(as_u(?:64|32)\("),
    # 6. casts and literals
    ("cast_u64_u32", r"\(uint64_t\)\(uint32_t\)"),
    ("cast_bool_shift", r"\(uint\d+_t\)\([^()]*(?:==|!=|<|>|<=|>=)[^()]*\) <<"),
    ("null_struct_cast", r"\((?:struct \w+|void) \*\)0\b"),
    ("ptr_cmp_zero", r"\b(?:a|v)\d+ [=!]= 0\b"),
    ("hex64", r"\b0x[0-9a-f]{16}\b"),
    ("hex_neg32", r"\b0xffff[f-f][0-9a-f]{3}\b"),
    ("cast_both_cmp", r"\((u?int\d+_t)\)\w+ (?:==|!=|<|>|<=|>=) \(\1\)\w+"),
    ("cast_any", r"\((?:u?int\d+_t|bool|double|float|void \*|struct \w+ \*)\)"),
    # 7. strings and addresses
    ("g_addr", r"&g_[0-9a-f]+\b"),
    ("u16_literal", r'\bu"'),
    ("str_literal", r'(?<![\w\\])"(?:[^"\\]|\\.)*"'),
    ("numeric_call", r"\(\(fn_t\)(?:0x)?[0-9a-f]+\)"),
    # Virtual calls (CLASSES.md part 2): the raw double load of a slot before the class model,
    # through a class's vtable type, generic, and methods' `this`.
    ("raw_vcall", r"\(\(fn_t\)\*\(uint64_u \*\)\(\*\(uint64_u \*\)"),
    ("vcall_class", r"->vt->\w+\(|_vtbl \*\)\w+\)->\w+\("),
    ("vcall_generic", r"\bVT?CALL\("),
    ("this_param", r"\*this[,)]"),
    ("sub_name", r"\bsub_[0-9a-f]+\("),
    # other markers
    ("unset_arg", r"__unset\("),
    ("tailcall_value", r"__tailcall(?:_value)?\("),
    ("regs_t", r"__regs\("),
    ("undef", r"__undef\d+\(\)"),
    ("goto", r"\bgoto L_"),
    ("unknown", r"__unknown\("),
    ("entry_input", r"// = \w+ at entry"),
]
COMPILED = [(name, re.compile(p, re.M)) for name, p in PATTERNS]

HEADER_START = re.compile(r"^/\* ")
SIG = re.compile(r"^(?!//)(?P<ret>[A-Za-z_][\w ]*?(?: \*)?)(?: /\* likely \*/)? (?P<name>\w+)\((?P<params>.*)\)$")


def functions(text):
    """Yields (name, signature line, body lines) of every function in an export text."""
    lines = text.split("\n")
    i, n = 0, len(lines)
    while i < n:
        line = lines[i]
        if line.startswith("/* ") and " @ 0x" in line:
            name = line[3:].split(" @ ")[0]
            # skip the header comment
            while i < n and not lines[i].rstrip().endswith("*/"):
                i += 1
            i += 1
            # `// 0x.. name (N bytes)`, then the signature, `{`, body, `}`
            body = []
            sig = None
            while i < n and lines[i] != "{":
                if not lines[i].startswith("//") and lines[i].strip() and not lines[i].startswith("struct ") and not lines[i].startswith("    ") and not lines[i].startswith("}") and not lines[i].startswith("_Static_assert") and not lines[i].startswith("#"):
                    sig = lines[i]
                i += 1
            i += 1
            while i < n and lines[i] != "}":
                body.append(lines[i])
                i += 1
            yield name, sig, body
        i += 1


def classify_result(sig, body):
    """`void`/`value` of the signature, and what the returns say: whether every exit returns no
    value (`return;` or falls off) or some `return x;` exists."""
    if sig is None:
        return None
    m = SIG.match(sig)
    if not m:
        return None
    ret = m.group("ret").strip()
    sig_void = ret == "void"
    value_returns = 0
    void_returns = 0
    for line in body:
        s = line.strip()
        if s == "return;" or s.startswith("return; "):
            void_returns += 1
        elif s.startswith("return ") or s.startswith("return("):
            value_returns += 1
    return sig_void, value_returns, void_returns


def count_text(text, counts, funcs, examples, want):
    nfunc = 0
    for name, sig, body in functions(text):
        nfunc += 1
        seen = set()
        joined = "\n".join(body)
        for key, rx in COMPILED:
            k = len(rx.findall(joined))
            if k:
                counts[key] += k
                seen.add(key)
                if want == key and len(examples) < 20:
                    examples.extend(f"{name}: {line.strip()}" for line in body if rx.search(line))
                    del examples[20:]
        if sig:
            for key, rx in COMPILED:
                if key.startswith("likely") and rx.search(sig):
                    counts[key] += len(rx.findall(sig))
                    seen.add(key)
        r = classify_result(sig, body)
        if r is not None:
            sig_void, value_returns, void_returns = r
            if not sig_void and value_returns == 0 and void_returns > 0:
                counts["value_sig_void_body"] += 1
                seen.add("value_sig_void_body")
                if want == "value_sig_void_body" and len(examples) < 20:
                    examples.append(f"{name}: {sig}")
            if not sig_void and void_returns > 0:
                counts["value_sig_some_void_return"] += 1
                seen.add("value_sig_some_void_return")
                if want == "value_sig_some_void_return" and len(examples) < 20:
                    examples.append(f"{name}: {sig}")
            if sig_void and value_returns > 0:
                counts["void_sig_value_body"] += 1
                seen.add("void_sig_value_body")
                if want == "void_sig_value_body" and len(examples) < 20:
                    examples.append(f"{name}: {sig}")
        counts["lines"] += len(body)
        for key in seen:
            funcs[key] += 1
    return nfunc


def count_types(text, counts):
    """Structure declarations: total, empty ones, padding lines, bytes."""
    counts["types_bytes"] += len(text.encode())
    counts["structs"] += len(re.findall(r"^struct \w+ \{", text, re.M))
    counts["structs_empty"] += len(re.findall(r"== 0, \"", text))
    counts["pad_lines"] += len(re.findall(r"^\s+uint8_t _pad_0x", text, re.M))
    counts["field_lines"] += len(re.findall(r"^\s+u?int\d+_t (?:field_|f0x)", text, re.M))
    counts["aliases"] += len(re.findall(r"^#define s_", text, re.M))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("exports", nargs="+")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--examples")
    args = ap.parse_args()
    results = {}
    for export in args.exports:
        counts, funcs = collections.Counter(), collections.Counter()
        examples = []
        nfunc = 0
        if os.path.isdir(export):
            for path in sorted(glob.glob(os.path.join(export, "functions", "**", "*.c"), recursive=True)):
                nfunc += count_text(open(path, encoding="utf8", errors="replace").read(), counts, funcs, examples, args.examples)
            types = os.path.join(export, "types.h")
            if os.path.exists(types):
                count_types(open(types, encoding="utf8", errors="replace").read(), counts)
        else:
            text = open(export, encoding="utf8", errors="replace").read()
            m = re.search(r"^/\* \S+ @ 0x", text, re.M)
            if m:
                count_types(text[: m.start()], counts)
            nfunc = count_text(text, counts, funcs, examples, args.examples)
        counts["functions"] = nfunc
        results[export] = (counts, funcs)
        if examples:
            print(f"== examples of {args.examples} in {export}")
            for e in examples:
                print("  " + e)
    if args.json:
        json.dump({k: {"counts": c, "functions": f} for k, (c, f) in results.items()}, sys.stdout, indent=1)
        return
    keys = [k for k, _ in PATTERNS] + ["value_sig_void_body", "value_sig_some_void_return", "void_sig_value_body", "lines", "functions",
                                        "types_bytes", "structs", "structs_empty", "pad_lines", "field_lines", "aliases"]
    names = [os.path.basename(e.rstrip("/")) for e in args.exports]
    print("| pattern | " + " | ".join(names) + " |")
    print("| --- |" + " ---: |" * len(names))
    for k in keys:
        cells = []
        for e in args.exports:
            c, f = results[e]
            cells.append(f"{c[k]:,} ({f[k]:,})" if f[k] else f"{c[k]:,}")
        print(f"| {k} | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    main()
