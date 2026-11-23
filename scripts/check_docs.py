#!/usr/bin/env python3
"""Runs the examples of the README and the guide, and checks the outputs they show.

usage: python3 scripts/check_docs.py [--big] [--keep] [PAGE...]

Pages default to README.md, docs/guide/*.md and docs/reference/CLI.md. Each page runs in a new
scratch directory that holds a link to the repository's `crates/` (so `cc ... crates/...` works
as written), with `target/release` first in PATH (built first with `cargo build --release -p
fd-cli`). The fenced blocks of a page are handled in order:

- `sh`: run with `bash -e -o pipefail`, after dropping the lines `cargo build --release` and
  `export PATH=...` (done already). `0x12c0`, the address of `list_sum` in the demo program with
  the compiler the docs were written with, is replaced by its address in the demo built here.
- `json`: parsed as one JSON value; `jsonl`: every non-empty line parsed.
- any block right after `<!-- output: COMMAND -->`: COMMAND is run (bash, in the page's
  directory; `$PREV` names a file holding the previous block) and the block must appear in its
  output: its lines consecutively (indentation aside), a line `...` standing for any number of
  lines, `...` inside a line for any text, and a line `$ command` (the command shown above its
  output) for a gap as well.
- `<!-- run: COMMAND -->` runs COMMAND (setup the page does not show); `<!-- skip: why -->`
  before a block skips it.

A block or comment that uses `$FD_CORPUS`, or whose directive ends in `-corpus` (`output-corpus`,
`run-corpus`, `corpus` before a block), is skipped when FD_CORPUS is not set; `output-big` only
runs with --big. Prints one line per block; exit status 1 on any failure.
"""

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
FENCE = re.compile(r"^```(\S*)\s*$")
COMMENT = re.compile(r"^<!--\s*(output-corpus|output-big|output|run-corpus|run|corpus|skip):?\s*(.*?)\s*-->\s*$")


def blocks(path):
    """(line number, language, text, directive) for every fenced block and lone directive."""
    lines = open(path, encoding="utf-8").read().split("\n")
    pending = None
    i = 0
    while i < len(lines):
        m = COMMENT.match(lines[i])
        if m:
            kind, arg = m.groups()
            if kind in ("run", "run-corpus"):
                yield i + 1, None, None, (kind, arg)
            else:
                pending = (kind, arg)
            i += 1
            continue
        m = FENCE.match(lines[i])
        if m:
            start, lang = i, m.group(1)
            i += 1
            body = []
            while i < len(lines) and not lines[i].startswith("```"):
                body.append(lines[i])
                i += 1
            yield start + 1, lang, "\n".join(body), pending
            pending = None
        elif lines[i].strip():
            pending = None
        i += 1


def line_pattern(line):
    # Indentation is not compared: a quoted line may come from a nested block.
    parts = [re.escape(p) for p in line.strip().split("...")]
    return re.compile(r"\s*" + ".*?".join(parts) + r"\s*$")


def appears(block, output):
    want = [l for l in block.split("\n")]
    while want and not want[-1].strip():
        want.pop()
    have = output.split("\n")
    # `$ command` lines show the command that printed the output: they stand for a gap too.
    pats = [None if w.strip() == "..." or w.startswith("$ ") else line_pattern(w) for w in want]
    memo = {}

    def match(p, o):
        key = (p, o)
        if key in memo:
            return memo[key]
        if p == len(pats):
            ok = True
        elif pats[p] is None:
            ok = any(match(p + 1, k) for k in range(o, len(have) + 1))
        else:
            ok = o < len(have) and pats[p].match(have[o]) is not None and match(p + 1, o + 1)
        memo[key] = ok
        return ok

    return any(match(0, start) for start in range(len(have)))


def needs(text, args, kind=""):
    if kind.endswith("big") and not args.big:
        return "needs --big"
    if kind.endswith("corpus") or kind.endswith("big"):
        text += " $FD_CORPUS"
    if "$FD_CORPUS" not in text:
        return None
    if not os.environ.get("FD_CORPUS"):
        return "FD_CORPUS is not set"
    if "$FD_CORPUS/big/" in text and not args.big:
        return "needs --big"
    return None


def run(command, cwd, env):
    return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", command], cwd=cwd, env=env,
                          capture_output=True, text=True)


def check_page(page, args, env):
    failures = 0
    work = tempfile.mkdtemp(prefix="fd-docs.")
    os.symlink(os.path.join(ROOT, "crates"), os.path.join(work, "crates"))
    prev = os.path.join(work, ".prev-block")
    open(prev, "w").close()
    env = dict(env, PREV=prev)
    address = None
    rel = os.path.relpath(page, ROOT)
    for number, lang, text, directive in blocks(page):
        where = f"{rel}:{number}"
        if lang is None:  # a lone <!-- run: -->
            kind, command = directive
            why = needs(command, args, kind)
            if why:
                print(f"skip {where}: {why}")
                continue
            r = run(command, work, env)
            if r.returncode != 0:
                failures += 1
                print(f"FAIL {where}: setup `{command}` exited {r.returncode}\n{r.stderr[-2000:]}")
            continue
        if directive and directive[0] == "skip":
            print(f"skip {where}: {directive[1]}")
        elif directive and directive[0].startswith("output"):
            command = directive[1]
            why = needs(command, args, directive[0])
            if why:
                print(f"skip {where}: {why}")
            else:
                r = run(command, work, env)
                output = r.stdout + r.stderr
                if appears(text, output):
                    print(f"ok   {where}: output of `{command}`")
                else:
                    failures += 1
                    print(f"FAIL {where}: the block is not in the output of `{command}`:\n{output[-3000:]}")
        elif lang == "sh":
            why = needs(text, args, directive[0] if directive else "")
            if why:
                print(f"skip {where}: {why}")
            else:
                script = "\n".join(
                    l for l in text.split("\n")
                    if not re.match(r"\s*(cargo build --release\b|export PATH=)", l)
                )
                if "0x12c0" in script:
                    if address is None and os.path.exists(os.path.join(work, "demo")):
                        r = run("fast-decomp functions demo --name list_sum | awk 'NR == 2 { print $1 }'", work, env)
                        address = r.stdout.strip() or None
                    if address:
                        script = script.replace("0x12c0", address)
                r = run(script, work, env)
                if r.returncode == 0:
                    print(f"ok   {where}: sh ({len(script.splitlines())} lines)")
                else:
                    failures += 1
                    print(f"FAIL {where}: exit {r.returncode}\n{r.stdout[-1500:]}\n{r.stderr[-1500:]}")
        elif lang == "json":
            try:
                json.loads(text)
                print(f"ok   {where}: json")
            except json.JSONDecodeError as e:
                failures += 1
                print(f"FAIL {where}: json: {e}")
        elif lang == "jsonl":
            bad = []
            for k, l in enumerate(text.split("\n")):
                if l.strip():
                    try:
                        json.loads(l)
                    except json.JSONDecodeError as e:
                        bad.append(f"line {k + 1}: {e}")
            if bad:
                failures += 1
                print(f"FAIL {where}: jsonl: {'; '.join(bad)}")
            else:
                print(f"ok   {where}: jsonl")
        with open(prev, "w") as f:
            f.write(text + "\n")
    if args.keep:
        print(f"     {rel}: scratch directory kept: {work}")
    else:
        shutil.rmtree(work, ignore_errors=True)
    return failures


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--big", action="store_true", help="also run the examples on the corpus's big/ inputs")
    parser.add_argument("--keep", action="store_true", help="keep the scratch directories")
    parser.add_argument("pages", nargs="*")
    args = parser.parse_args()
    pages = args.pages or (
        [os.path.join(ROOT, "README.md")]
        + sorted(glob.glob(os.path.join(ROOT, "docs/guide/*.md")))
        + [os.path.join(ROOT, "docs/reference/CLI.md")]
    )
    subprocess.run(["cargo", "build", "--release", "-q", "-p", "fd-cli"], cwd=ROOT, check=True)
    env = dict(os.environ)
    env["PATH"] = os.path.join(ROOT, "target", "release") + os.pathsep + env.get("PATH", "")
    failures = sum(check_page(os.path.abspath(p), args, env) for p in pages)
    print(f"{failures} failures")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
