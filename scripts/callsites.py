#!/usr/bin/env python3
"""Call sites of a fast-decomp export of a stripped build against the source (INTERFACE.md
section 7c).

usage: scripts/callsites.py SOURCE EXPORT UNSTRIPPED_BIN OUT.tsv

Every direct call printed in a function body (`name(`, where `name` is the C name of a function
of the export) is mapped to the unstripped twin's symbol at the callee's address; it counts when
that symbol has a unique, non-variadic definition in the source (scripts/sig.py's rule). Virtual
calls printed generically (`VCALL(p, k)(..)`, `VTCALL(vt, k)(..)`) are recorded with want = -1.

The export must be made with `--addresses` (each statement carries `// 0x...`): a site is keyed by
(caller, statement address, callee, index on the line), so two exports can be compared site by site.

Per site, OUT.tsv: caller address and symbol, callee address and symbol, the source's parameter
count (want; -1 for an indirect call, -2 without a unique definition), the printed count (got,
register outputs not counted), `/* likely */`, tail call, `__unset` arguments, register outputs,
whether the callee is in the caller's call-graph cycle (from xrefs.tsv), the callee's list status
(proven, likely, atleast), whether the caller's text is likely-withdrawn, the site key, the text.
Two such files are compared site by site with scripts/callsites.py --compare OLD.tsv NEW.tsv:
exact / too few / too many, and the true arguments a site prints fewer of (by position: a site
that printed k arguments of a callee with n parameters and prints fewer than min(k, n) lost the
difference).
Prints: exact too_few too_many total (direct sites with a source definition).
"""
import collections
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sig  # noqa: E402  scripts/sig.py: the source definitions


def split_args(s, i):
    depth, start, args, j = 0, i + 1, [], i
    in_str = None
    while j < len(s):
        c = s[j]
        if in_str:
            if c == '\\':
                j += 2
                continue
            if c == in_str:
                in_str = None
        elif c in '"\'':
            in_str = c
        elif c in '([{':
            depth += 1
        elif c in ')]}':
            depth -= 1
            if depth == 0:
                args.append(s[start:j])
                return args, j + 1
        elif c == ',' and depth == 1:
            args.append(s[start:j])
            start = j + 1
        j += 1
    return None, j


def symbols(binary):
    out = {}
    for line in subprocess.run(["nm", "--defined-only", binary], capture_output=True, text=True).stdout.splitlines():
        p = line.split()
        if len(p) == 3 and p[1] in "tTwW":
            a = int(p[0], 16)
            out.setdefault(a, p[2])
    return out


def sccs(nodes, edges):
    index, low, on, st, comp, n = {}, {}, set(), [], {}, [0]
    for root in nodes:
        if root in index:
            continue
        work = [(root, iter(edges.get(root, ())))]
        index[root] = low[root] = n[0]; n[0] += 1; st.append(root); on.add(root)
        while work:
            v, it = work[-1]
            pushed = False
            for w in it:
                if w not in index:
                    index[w] = low[w] = n[0]; n[0] += 1; st.append(w); on.add(w)
                    work.append((w, iter(edges.get(w, ()))))
                    pushed = True
                    break
                elif w in on:
                    low[v] = min(low[v], index[w])
            if pushed:
                continue
            work.pop()
            if work:
                low[work[-1][0]] = min(low[work[-1][0]], low[v])
            if low[v] == index[v]:
                while True:
                    w = st.pop(); on.discard(w); comp[w] = v
                    if w == v:
                        break
    return comp


def main():
    src, export, binary, out_path = sys.argv[1:5]
    defs, dup = sig.source_defs(src)
    want = {n: d[1] for n, d in defs.items() if n not in dup and not d[2]}
    syms = symbols(binary)
    files, cname = {}, {}
    with open(os.path.join(export, "index.tsv")) as f:
        hdr = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(hdr)}
        for l in f:
            r = l.rstrip("\n").split("\t")
            a = int(r[col["address"]], 16)
            files[a] = r[col["file"]]
            cname[r[col["c_name"]]] = a
    edges = collections.defaultdict(set)
    with open(os.path.join(export, "xrefs.tsv")) as f:
        f.readline()
        for l in f:
            r = l.rstrip("\n").split("\t")
            if len(r) < 4 or not ("call" in r[3] or "tail" in r[3]):
                continue
            try:
                a, t = int(r[0], 16), int(r[2], 16)
            except ValueError:
                continue
            if t in files:
                edges[a].add(t)
    comp = sccs(sorted(files), edges)
    status = {}
    texts = {}
    for a, fn in files.items():
        t = open(os.path.join(export, fn), errors="replace").read()
        texts[a] = t
        m = re.search(r"signature: .*\[(parameters [^;\]]*)", t)
        status[a] = "?" if not m else ("atleast" if "at least" in m.group(1) else
                                       ("likely" if "likely" in m.group(1) else "proven"))
    call = re.compile(r'\b([A-Za-z_]\w*)\(')
    counts = [0, 0, 0]
    out = open(out_path, "w")
    for a in sorted(files):
        text = texts[a]
        k = text.find("\n{\n")
        if k < 0:
            continue
        body = text[k:]
        state_withdrawn = "state likely-withdrawn" in text[:k]
        clean = re.sub(r'/\*.*?\*/', lambda m: ' ' * len(m.group(0)), body, flags=re.S)
        clean = re.sub(r'//[^\n]*', lambda m: ' ' * len(m.group(0)), clean)
        # statement address per line
        line_addr = []
        pos = 0
        for line in body.split("\n"):
            m = re.search(r"// (0x[0-9a-f]+)\s*$", line)
            line_addr.append((pos, pos + len(line), m.group(1) if m else "-"))
            pos += len(line) + 1
        per_line = collections.Counter()
        li = 0
        for m in call.finditer(clean):
            name = m.group(1)
            ind = name in ("VCALL", "VTCALL")
            fnt = False
            if name not in cname and not ind:
                continue
            if ind:
                # VCALL(p, k)(args)
                inner, e = split_args(clean, m.end() - 1)
                if inner is None or e >= len(clean) or clean[e] != '(':
                    continue
                args, end = split_args(clean, e)
                callee_addr, callee_sym, w = 0, name, -1
            else:
                args, end = split_args(clean, m.end() - 1)
                callee_addr = cname[name]
                callee_sym = syms.get(callee_addr, "?")
                w = want.get(callee_sym, -2)
            if args is None:
                continue
            while li + 1 < len(line_addr) and line_addr[li][1] < m.start():
                li += 1
            while li > 0 and line_addr[li][0] > m.start():
                li -= 1
            st_addr = line_addr[li][2]
            raw = body[m.start():end]
            outs = len(re.findall(r'/\*out \w+\*/', raw))
            real = [x for x in args if x.strip() != '']
            # drop the out arguments
            raw_args, _ = split_args(body, (m.end() - 1) if not ind else e)
            n = 0
            unset = 0
            for x in (raw_args or []):
                if '/*out' in x:
                    continue
                if x.strip() == '':
                    continue
                n += 1
                if '__unset(' in x:
                    unset += 1
            after = body[end:end + 14]
            likely = after.startswith(" /* likely */")
            pre = body[max(0, m.start() - 8):m.start()]
            tail = "return " in pre
            key = f"{a:#x}|{st_addr}|{callee_sym}|{per_line[(st_addr, callee_sym)]}"
            per_line[(st_addr, callee_sym)] += 1
            same = int(callee_addr in comp and comp.get(callee_addr) == comp.get(a))
            if w >= 0:
                counts[0 if n == w else (1 if n < w else 2)] += 1
            cst = status.get(callee_addr, "-")
            out.write("\t".join(map(str, [f"{a:#x}", syms.get(a, "?"), f"{callee_addr:#x}", callee_sym, w, n,
                                          int(likely), int(tail), unset, outs, same, cst,
                                          int(state_withdrawn), key,
                                          re.sub(r"\s+", " ", raw)[:300]])) + "\n")
    print(*counts, sum(counts))


def compare(old_path, new_path):
    def load(p):
        return {l.split("\t")[13]: l.rstrip("\n").split("\t") for l in open(p)}
    old, new = load(old_path), load(new_path)
    counts, lost, lost_sites = [0, 0, 0], 0, []
    for key, r in new.items():
        w, n = int(r[4]), int(r[5])
        if w < 0:
            continue
        counts[0 if n == w else (1 if n < w else 2)] += 1
        if key in old:
            k = max(0, min(int(old[key][5]), w) - n)
            if k:
                lost += k
                lost_sites.append(f"{r[1]} -> {r[3]}: {old[key][14][:100]} | {r[14][:100]}")
    print("exact", counts[0], "too_few", counts[1], "too_many", counts[2], "arguments lost", lost)
    for s in lost_sites:
        print("  lost:", s)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--compare":
        compare(sys.argv[2], sys.argv[3])
    else:
        main()
