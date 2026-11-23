#!/usr/bin/env python3
"""Latency and memory of `fast-decomp serve` (docs/reference/SERVE.md), measured as a client sees them.

usage: serve_bench.py FAST_DECOMP BINARY [--project DIR|-] [--jobs N] [--sample N] [--long N]

Starts the session (cold start: until the first answer), then times warm requests by kind
(median and p99 of the round trip), annotations by kind (from the `annotate` request to the
function's new text read back), and with --long N a mixed run of N requests (reads, searches,
annotations every 50 requests) with the server's resident memory before and after. The project
directory gets records appended: use a scratch copy.
"""

import json
import os
import random
import re
import subprocess
import sys
import time


def rss_mb(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1024
    return 0.0


class Session:
    def __init__(self, exe, binary, project, jobs):
        args = [exe, "serve", binary]
        if project == "-":
            args += ["--no-project"]
        elif project:
            args += ["--project", project]
        if jobs:
            args += ["--jobs", str(jobs)]
        self.p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.n = 0

    def call(self, op, **params):
        self.n += 1
        request = dict(id=self.n, op=op, **params)
        t = time.perf_counter()
        self.p.stdin.write(json.dumps(request) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        dt = (time.perf_counter() - t) * 1e3
        reply = json.loads(line)
        assert reply["id"] == self.n, line[:200]
        return reply, dt

    def ok(self, op, **params):
        reply, dt = self.call(op, **params)
        if not reply["ok"]:
            raise RuntimeError(f"{op} {params}: {reply['error']}")
        return reply["result"], dt

    def close(self):
        self.p.stdin.close()
        self.p.wait()


def stats(times):
    times = sorted(times)
    if not times:
        return "-"
    med = times[len(times) // 2]
    p99 = times[min(len(times) - 1, int(len(times) * 0.99))]
    return f"median {med:.2f} ms, p99 {p99:.2f} ms, max {times[-1]:.1f} ms (n={len(times)})"


def main():
    args = sys.argv[1:]
    exe, binary = args[0], args[1]

    def opt(name, default=None):
        return args[args.index(name) + 1] if name in args else default

    project = opt("--project")
    s_project = project
    project = None if project == "-" else project
    jobs = int(opt("--jobs", "0"))
    sample = int(opt("--sample", "300"))
    long_run = int(opt("--long", "0"))
    rng = random.Random(7)
    t = time.perf_counter()
    s = Session(exe, binary, s_project, jobs)
    info, _ = s.ok("info")
    print(f"cold start (until the first answer): {time.perf_counter() - t:.2f} s; {info['functions']} functions; RSS {rss_mb(s.p.pid):.0f} MB")
    # The functions: every page of the listing.
    functions = []
    cursor = None
    while True:
        params = dict(limit=5000)
        if cursor:
            params["cursor"] = cursor
        page, _ = s.ok("functions", **params)
        functions += page["functions"]
        cursor = page["next"]
        if not cursor:
            break
    ordinary = [f for f in functions if "import-thunk" not in f["flags"]]
    picks = rng.sample(ordinary, min(sample, len(ordinary)))
    times = {k: [] for k in ["decompile", "decompile_facts", "disasm", "xrefs_function", "xrefs_address", "functions_name", "strings_grep", "xrefs_string", "callers_2", "common_refs", "classes", "info"]}
    structured = None
    texts = {}
    for f in picks:
        r, dt = s.ok("decompile", address=f["address"], facts=False)
        times["decompile"].append(dt)
        texts[f["address"]] = r["text"]
        if structured is None and f["callers"] > 0:
            m = re.search(r"\ba1->f0x([0-9a-f]+)_(32|64)\b", r["text"])
            decl = next((l for l in r["text"].splitlines() if not l.startswith("//") and "(struct s_" in l and " a1" in l), None)
            if m and decl:
                structured = (f, int(m.group(1), 16), int(m.group(2)), decl)
    for f in picks[:100]:
        times["decompile_facts"].append(s.ok("decompile", address=f["address"])[1])
        times["disasm"].append(s.ok("disasm", address=f["address"])[1])
        times["xrefs_function"].append(s.ok("xrefs", function=f["address"])[1])
        times["xrefs_address"].append(s.ok("xrefs", address=f["address"])[1])
        times["callers_2"].append(s.ok("callers", address=f["address"], depth=2)[1])
        times["info"].append(s.ok("info")[1])
    words = ["init", "get", "set", "update", "error", "free", "alloc", "open", "read", "write"]
    for w in words:
        times["functions_name"].append(s.ok("functions", name=w, limit=20)[1])
        times["strings_grep"].append(s.ok("strings", grep=w, limit=20)[1])
        times["xrefs_string"].append(s.ok("xrefs", string=w, limit=20)[1])
        times["classes"].append(s.ok("classes", name=w, limit=20)[1])
    for a, b in zip(picks[:10], picks[10:20]):
        times["common_refs"].append(s.ok("common_refs", refs=[{"function": a["address"]}, {"function": b["address"]}])[1])
    for k, v in times.items():
        print(f"{k:16} {stats(v)}")
    if project and structured:
        f, off, bits, decl = structured
        addr = f["address"]
        caller = s.ok("callers", address=addr)[0]["callers"][0]["address"]

        def timed(label, request, check):
            token = s.ok("info")[0]["token"]
            t0 = time.perf_counter()
            r, _ = s.ok("annotate", **request)
            text, _ = s.ok("decompile", address=addr, facts=False)
            first = (time.perf_counter() - t0) * 1e3
            s.ok("decompile", address=caller, facts=False)
            both = (time.perf_counter() - t0) * 1e3
            assert check in text["text"], (label, text["text"][:2000])
            t1 = time.perf_counter()
            changed, _ = s.ok("changes_since", token=token)
            confirm = (time.perf_counter() - t1) * 1e3
            print(f"annotate {label:28} {first:7.1f} ms to the function's new text, {both:7.1f} ms with a caller's; changes_since {changed['total']} functions in {confirm:.1f} ms")

        n = rng.randrange(1 << 30)
        timed("name", dict(record={"func": addr, "name": f"bench_fn_{n}"}), f"bench_fn_{n}")
        timed("comment", dict(record={"func": addr, "comment": f"bench comment {n}"}), f"bench comment {n}")
        ty = "int32_t" if bits == 32 else "uint64_t"
        timed("types.h structure", dict(types=f"struct BenchS{n} {{ {ty} m @ {off:#x}; }};"), f"bench_fn_{n}")
        ret = "void" if decl.startswith("void ") else "int64_t"
        timed("sig with that structure", dict(record={"func": addr, "sig": f"{ret} bench_fn_{n}(struct BenchS{n} *p)"}), "p->m")
    if long_run:
        before = rss_mb(s.p.pid)
        t0 = time.perf_counter()
        kinds = ["decompile", "xrefs", "functions", "strings", "callers", "disasm"]
        for i in range(long_run):
            f = rng.choice(ordinary)
            k = kinds[i % len(kinds)]
            if k == "decompile":
                s.ok("decompile", address=f["address"], facts=(i % 3 == 0))
            elif k == "xrefs":
                s.ok("xrefs", function=f["address"])
            elif k == "functions":
                s.ok("functions", name=rng.choice(words), limit=50)
            elif k == "strings":
                s.ok("strings", grep=rng.choice(words), limit=50)
            elif k == "callers":
                s.ok("callers", address=f["address"], depth=2)
            else:
                s.ok("disasm", address=f["address"])
            if project and i % 50 == 49:
                s.ok("annotate", record={"func": f["address"], "comment": f"long run {i}"})
            if i % 1000 == 999:
                s.ok("changes_since", token=0, limit=10)
            if i % 5000 == 4999:
                print(f"  after {i + 1} requests: RSS {rss_mb(s.p.pid):.0f} MB", flush=True)
        print(f"long run: {long_run} requests ({long_run // 50 if project else 0} annotations) in {time.perf_counter() - t0:.1f} s; RSS {before:.0f} MB -> {rss_mb(s.p.pid):.0f} MB")
    print(f"RSS at the end: {rss_mb(s.p.pid):.0f} MB")
    s.close()


if __name__ == "__main__":
    main()
