#!/usr/bin/env python3
"""Counts where statements go in a fast-decomp export (docs/internals/STRUCTURE.md, "Measured
shape"), and compares its line counts with Ghidra's texts of the same functions.

usage: scripts/shape.py EXPORT [--ghidra OUTDIR] [--worst N] [--json] [--list-dead N]
       scripts/shape.py --diff OLD_EXPORT NEW_EXPORT [--seed S] [--sample N]

EXPORT is a directory export (`fast-decomp export FILE --out DIR`). OUTDIR is a Ghidra run of the
benchmark (`bench-ghidra/<name>/ghidra-1/out`, read with scripts/bench/compare.py's readers).

Counters over the function bodies (fast-decomp's texts are parsed into statements, blocks and
loops by their layout, which the printer fixes: four spaces per level, one statement per line):

- lines and tokens, as compare.py counts them (declaration and body);
- `goto` statements, labels, functions without a `goto`;
- loops by printed form: `for (;;)`, `for (init; cond; step)`, `while`, `do ... while`;
- unreachable statements: statements C can never reach (after a `return`, `goto`, `break`,
  `continue`, a trap or a call that does not return, or after a loop no `break` leaves), not
  counting the blocks printed under `// not reached from the entry:` (counted apart);
- split steps: a loop whose last statement is `if (c) { x = x + k; } else { break; }` (or the
  arms the other way round), the increment of a bottom-tested loop printed in the test's arms.

With --ghidra: per common function (both texts present) the ratio of fast-decomp's lines to
Ghidra's, its median and 90th percentile, both tools' `goto`s on those functions, and the N
functions with the largest excess of lines (the worst).

--diff lists the functions whose text changed between two exports of the same binary, and
prints a sample of them (old and new text) chosen by a seeded random generator.
"""

import argparse
import json
import os
import random
import re
import statistics
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "bench"))
from compare import count_text, read_fd, ghidra_starts, strip_comments  # noqa: E402

LABEL = re.compile(r"^\s*([A-Za-z_]\w*):$")
CASE = re.compile(r"^\s*(?:case .*|default):$")
ENDS = re.compile(r"^(?:return\b.*;|goto \w+;|break;|continue;|__unreachable\(\);|__trap\(.*\);|"
                  r"__indirect_jump\(.*\);|.*/\* does not return \*/.*)$")
STEP = re.compile(r"^(\w+) = \(?\w+.*[-+] \d+\)?;$")


class Node:
    __slots__ = ("kind", "text", "kids", "arms", "line", "plain_else")

    def __init__(self, kind, text="", line=0):
        self.kind = kind      # stmt, label, case, if, loop, do, switch
        self.text = text
        self.kids = []        # body (loop, do, switch)
        self.arms = []        # if: [then, else-if.., else]
        self.line = line
        self.plain_else = False  # if: the chain ends in a plain `else`


def parse_body(lines):
    """The statements of a function body (the lines between its braces, comments stripped)."""
    root = Node("block")
    stack = [(root, root.kids)]
    for n, raw in enumerate(lines):
        line = raw.strip()
        if not line:
            continue
        if not stack:  # more closing braces than opening ones: a line this parser misread
            stack.append((root, root.kids))
        cur = stack[-1]
        if line.startswith("} else") and not line.endswith("{"):
            # `} else if (c) goto L;`: the chain ends with a one-line arm.
            node, _ = stack.pop()
            if node.kind != "if":
                continue
            node.arms.append([Node("stmt", line[2:], n)])
            continue
        if line.startswith("} else"):
            node, _ = stack.pop()
            if node.kind != "if":
                stack.append((node, node.kids))
                continue
            node.plain_else = line == "} else {"
            arm = []
            node.arms.append(arm)
            stack.append((node, arm))
            continue
        if line.startswith("} while"):
            node, _ = stack.pop()
            node.text = line
            continue
        if line == "}":
            stack.pop()
            continue
        if CASE.match(line):
            cur[1].append(Node("case", line, n))
            continue
        if LABEL.match(line):
            cur[1].append(Node("label", line, n))
            continue
        if line.endswith("{"):
            head = line[:-1].strip()
            if head.startswith("if "):
                node = Node("if", head, n)
                arm = []
                node.arms.append(arm)
                cur[1].append(node)
                stack.append((node, arm))
            elif head == "do":
                node = Node("do", head, n)
                cur[1].append(node)
                stack.append((node, node.kids))
            elif head.startswith("switch "):
                node = Node("switch", head, n)
                cur[1].append(node)
                stack.append((node, node.kids))
            else:  # for, while, or a bare block
                node = Node("loop" if head.startswith(("for ", "while ")) else "block", head, n)
                cur[1].append(node)
                stack.append((node, node.kids))
            continue
        cur[1].append(Node("stmt", line, n))
    return root.kids


class Reach:
    """C's reachability over the parsed statements; labels and cases are entered from elsewhere."""

    def __init__(self):
        self.dead = 0
        self.dead_lines = []
        self.stack = []  # [node, broken, continued]

    def body(self, stmts, live):
        for s in stmts:
            if s.kind in ("label", "case"):
                live = True
                continue
            if not live:
                self.count_dead(s)
            live = self.stmt(s, live)
        return live

    def jump(self, kind):
        for frame in reversed(self.stack):
            if kind == "break" and frame[0].kind in ("loop", "do", "switch"):
                frame[1] = True
                return
            if kind == "continue" and frame[0].kind in ("loop", "do"):
                frame[2] = True
                return

    def count_dead(self, s):
        if s.kind == "stmt":
            self.dead += 1
            self.dead_lines.append(s.line)

    def stmt(self, s, live):
        if s.kind == "stmt":
            if not live:
                return False
            jump = re.match(r"^(?:(?:\} )?else )?if \(.*\) (break|continue);$", s.text)
            if jump:
                self.jump(jump.group(1))
                return True
            if s.text == "break;":
                for frame in reversed(self.stack):
                    if frame[0].kind in ("loop", "do", "switch"):
                        frame[1] = True
                        break
                return False
            if s.text == "continue;":
                for frame in reversed(self.stack):
                    if frame[0].kind in ("loop", "do"):
                        frame[2] = True
                        break
                return False
            return not ENDS.match(s.text)
        if s.kind == "if":
            if not live:
                self.count_dead(Node("stmt", s.text, s.line))
            outs = [self.body(arm, live) for arm in s.arms]
            return any(outs) or (not s.plain_else and live)
        if s.kind in ("loop", "do", "switch"):
            frame = [s, False, False]
            self.stack.append(frame)
            end = self.body(s.kids, live)
            self.stack.pop()
            if s.kind == "switch":
                has_default = any(k.kind == "case" and k.text.startswith("default") for k in s.kids)
                return frame[1] or end or (live and not has_default)
            if s.kind == "do":
                return frame[1] or ((end or frame[2]) and not s.text.startswith("} while (1)"))
            endless = s.text in ("for (;;)", "while (1)", "while (true)")
            return frame[1] or (live and not endless) or (not endless and (end or frame[2]))
        return self.body(s.kids, live)




def loops_by_form(stmts, out):
    for s in stmts:
        if s.kind == "loop":
            if s.text == "for (;;)":
                out["for_endless"] += 1
            elif s.text.startswith("for "):
                out["for"] += 1
            else:
                out["while"] += 1
            body = s.kids
            if body and body[-1].kind == "if" and split_step(body[-1]):
                out["split_step"] += 1
        elif s.kind == "do":
            out["do_while"] += 1
        for arm in s.arms:
            loops_by_form(arm, out)
        loops_by_form(s.kids, out)


def split_step(node):
    """`if (c) { x = x + k; } else { break; }` or the arms the other way round."""
    if len(node.arms) != 2 or not node.plain_else:
        return False
    a, b = node.arms
    def is_break(arm):
        return len(arm) == 1 and arm[0].kind == "stmt" and arm[0].text == "break;"
    def is_step(arm):
        return 1 <= len(arm) <= 3 and all(x.kind == "stmt" and STEP.match(x.text) for x in arm)
    return (is_break(a) and is_step(b)) or (is_break(b) and is_step(a))


def function_body(text):
    """The body lines of a function text (declaration first), and those of its blocks the entry
    does not reach."""
    lines = text.split("\n")
    try:
        start = lines.index("{")
        end = len(lines) - 1 - lines[::-1].index("}")
    except ValueError:
        return [], []
    body = lines[start + 1:end]
    # Strip comments (the printer puts them at line ends or alone on a line).
    body = [re.sub(r"\s*//.*$", "", l) for l in body]
    unreachable = []
    marker = next((i for i, l in enumerate(lines[start + 1:end]) if "// not reached from the entry:" in l), None)
    if marker is not None:
        unreachable = body[marker + 1:]
        body = body[:marker]
    # The declarations: lines before the first blank line.
    try:
        blank = body.index("")
        body = body[blank + 1:]
    except ValueError:
        pass
    return body, unreachable


def analyse_function(text):
    c = {}
    body, unreachable = function_body(text)
    stmts = parse_body(body)
    r = Reach()
    r.body(stmts, True)
    c["unreachable_stmts"] = r.dead
    c["not_reached_blocks_lines"] = sum(1 for l in unreachable if l.strip())
    loops = {"for_endless": 0, "for": 0, "while": 0, "do_while": 0, "split_step": 0}
    loops_by_form(stmts, loops)
    c.update(loops)
    plain = strip_comments("\n".join(body))
    c["labels"] = sum(1 for l in body if LABEL.match(l) and not CASE.match(l))
    c["gotos_body"] = len(re.findall(r"\bgoto\b", plain))
    return c, r.dead_lines, body


def read_ghidra(outdir):
    """compare.py's reader, tolerating a cut-off `functions.tsv` (a run stopped while writing):
    address -> {status, thunk, block, text}."""
    out = {}
    with open(os.path.join(outdir, "functions.tsv")) as f:
        col = {h: i for i, h in enumerate(f.readline().rstrip("\n").split("\t"))}
        for line in f:
            r = line.rstrip("\n").split("\t")
            if len(r) < len(col):
                continue
            out[int(r[0], 16)] = {"status": r[col["status"]], "thunk": r[col["thunk"]] == "1",
                                  "block": r[col["block"]]}
    with open(os.path.join(outdir, "ghidra.c"), encoding="utf8", errors="replace") as f:
        chunks = re.split(r"^//@@FDBENCH (0x[0-9a-f]+)\n", f.read(), flags=re.M)
    for i in range(1, len(chunks), 2):
        addr = int(chunks[i], 16)
        lines = chunks[i + 1].split("\n")
        if addr not in out or "{" not in lines:
            continue
        brace = lines.index("{")
        end = brace
        while end > 0 and not lines[end - 1].strip():
            end -= 1
        j = end
        while j > 0 and lines[j - 1].strip() and not lines[j - 1].rstrip().endswith("*/"):
            j -= 1
        out[addr]["text"] = "\n".join(lines[j:]).rstrip("\n")
    return out


def percentile(xs, p):
    xs = sorted(xs)
    if not xs:
        return 0.0
    k = (len(xs) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("export", nargs="?")
    ap.add_argument("--ghidra")
    ap.add_argument("--worst", type=int, default=0)
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--list-dead", type=int, default=0)
    ap.add_argument("--list-split", type=int, default=0)
    ap.add_argument("--diff", nargs=2)
    ap.add_argument("--seed", default="structure-shape")
    ap.add_argument("--sample", type=int, default=10)
    args = ap.parse_args()
    if args.diff:
        return diff(args)
    fd = read_fd(args.export)
    total = {"functions": 0, "lines": 0, "tokens": 0, "goto": 0, "labels": 0, "no_goto": 0,
             "unreachable_stmts": 0, "functions_with_unreachable": 0, "not_reached_blocks_lines": 0,
             "for_endless": 0, "for": 0, "while": 0, "do_while": 0, "split_step": 0}
    per = {}
    dead_examples = []
    for addr, rec in sorted(fd.items()):
        if "text" not in rec or rec.get("source") == "import":
            continue
        c = count_text(rec["text"], {})
        s, dead, body = analyse_function(rec["text"])
        per[addr] = (c, s)
        total["functions"] += 1
        total["lines"] += c["lines"]
        total["tokens"] += c["tokens"]
        total["goto"] += c["goto"]
        total["no_goto"] += c["goto"] == 0
        total["labels"] += s["labels"]
        for k in ("unreachable_stmts", "not_reached_blocks_lines", "for_endless", "for", "while", "do_while",
                  "split_step"):
            total[k] += s[k]
        total["functions_with_unreachable"] += s["unreachable_stmts"] > 0
        if s["unreachable_stmts"] and len(dead_examples) < args.list_dead:
            dead_examples.append((addr, rec["name"], [body[i].strip() for i in dead][:6]))
    result = {"export": total}
    if args.ghidra:
        gh = read_ghidra(args.ghidra)
        starts = ghidra_starts(gh)
        common = [a for a in per if a in starts and "text" in gh.get(a, {}) and gh[a]["status"] == "text"
                  and not gh[a]["thunk"]]
        ratios, rows = [], []
        both = {"functions": len(common), "fd_lines": 0, "ghidra_lines": 0, "fd_goto": 0, "ghidra_goto": 0,
                "fd_no_goto": 0, "ghidra_no_goto": 0}
        for a in common:
            cf = per[a][0]
            cg = count_text(gh[a]["text"], {})
            both["fd_lines"] += cf["lines"]
            both["ghidra_lines"] += cg["lines"]
            both["fd_goto"] += cf["goto"]
            both["ghidra_goto"] += cg["goto"]
            both["fd_no_goto"] += cf["goto"] == 0
            both["ghidra_no_goto"] += cg["goto"] == 0
            ratios.append(cf["lines"] / max(cg["lines"], 1))
            rows.append((cf["lines"] - cg["lines"], a, fd[a]["name"], cf["lines"], cg["lines"], cf["goto"], cg["goto"]))
        both["ratio_median"] = round(statistics.median(ratios), 3) if ratios else 0
        both["ratio_p90"] = round(percentile(ratios, 0.9), 3)
        both["ratio_mean"] = round(sum(ratios) / max(len(ratios), 1), 3)
        result["common"] = both
        if args.worst:
            rows.sort(reverse=True)
            result["worst"] = [{"address": f"{a:#x}", "name": n, "fd": lf, "ghidra": lg, "fd_goto": gf,
                                "ghidra_goto": gg} for _, a, n, lf, lg, gf, gg in rows[:args.worst]]
    if dead_examples:
        result["dead_examples"] = [{"address": f"{a:#x}", "name": n, "lines": l} for a, n, l in dead_examples]
    print(json.dumps(result, indent=1))


def diff(args):
    old, new = read_fd(args.diff[0]), read_fd(args.diff[1])
    changed = sorted(a for a in old if a in new and old[a].get("text") != new[a].get("text"))
    print(f"{len(changed)} of {len(old)} functions changed")
    rng = random.Random(args.seed)
    for a in sorted(rng.sample(changed, min(args.sample, len(changed)))):
        print(f"==== {a:#x} {old[a]['name']}: {len(old[a]['text'].splitlines())} -> {len(new[a]['text'].splitlines())} lines")
        print("---- old")
        print(old[a]["text"])
        print("---- new")
        print(new[a]["text"])


if __name__ == "__main__":
    main()
