#!/usr/bin/env python3
"""Checks every relative link of the repository's Markdown files, and every docs path
cited as `docs/<page>.md` in code, comments and scripts.

usage: python3 scripts/check_links.py

A Markdown link `[text](path#anchor)` must name a file or directory that exists (relative to the
page) and, when it has an anchor into a Markdown page, a heading of that page (GitHub's anchor
rule: lower case, punctuation removed, spaces as `-`). Links with a scheme (`https:`, `mailto:`)
are not fetched. Code blocks are skipped. Exit status 1 when anything does not resolve.
"""

import os
import re
import subprocess
import sys

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LINK = re.compile(r"(?<!\!)\[(?:[^\]\[]|\[[^\]]*\])*\]\(([^()\s]+)\)")
IMAGE = re.compile(r"\!\[[^\]]*\]\(([^()\s]+)\)")
DOC_PATH = re.compile(r"\bdocs/[A-Za-z0-9_/.-]+\.md")


def tracked_files():
    out = subprocess.run(["git", "ls-files"], cwd=ROOT, capture_output=True, text=True, check=True).stdout
    return [f for f in out.split("\n") if f]


def anchors(path, cache={}):
    if path not in cache:
        found = set()
        counts = {}
        fence = False
        with open(path, encoding="utf-8") as f:
            for line in f:
                if line.lstrip().startswith("```"):
                    fence = not fence
                    continue
                m = None if fence else re.match(r"#{1,6}\s+(.*?)\s*#*\s*$", line)
                if not m:
                    continue
                slug = re.sub(r"[^\w\- ]", "", m.group(1).strip().lower()).replace(" ", "-")
                n = counts.get(slug, 0)
                counts[slug] = n + 1
                found.add(slug if n == 0 else f"{slug}-{n}")
        cache[path] = found
    return cache[path]


def markdown_links(path):
    fence = False
    with open(path, encoding="utf-8") as f:
        for number, line in enumerate(f, 1):
            if line.lstrip().startswith("```"):
                fence = not fence
                continue
            if fence:
                continue
            text = re.sub(r"`[^`]*`", "", line)
            for m in list(LINK.finditer(text)) + list(IMAGE.finditer(text)):
                yield number, m.group(1)


def main():
    problems = []
    checked = 0
    for rel in tracked_files():
        path = os.path.join(ROOT, rel)
        if not os.path.isfile(path):
            continue
        if rel.endswith(".md"):
            for number, target in markdown_links(path):
                if re.match(r"^[a-z][a-z0-9+.-]*:", target):
                    continue
                checked += 1
                file_part, _, anchor = target.partition("#")
                dest = os.path.normpath(os.path.join(os.path.dirname(path), file_part)) if file_part else path
                if not os.path.exists(dest):
                    problems.append(f"{rel}:{number}: {target}: no such file")
                elif anchor and dest.endswith(".md") and anchor not in anchors(dest):
                    problems.append(f"{rel}:{number}: {target}: no heading `{anchor}` in {os.path.relpath(dest, ROOT)}")
        try:
            with open(path, encoding="utf-8") as f:
                lines = f.readlines()
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(lines, 1):
            for m in DOC_PATH.finditer(line):
                checked += 1
                if not os.path.exists(os.path.join(ROOT, m.group(0))):
                    problems.append(f"{rel}:{number}: {m.group(0)}: no such file")
    for p in problems:
        print(p)
    print(f"{checked} links and paths checked, {len(problems)} broken")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
