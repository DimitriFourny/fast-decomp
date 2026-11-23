#!/usr/bin/env python3
"""The identity guarantee on a large binary (docs/reference/SERVE.md): every function's text from a
`fast-decomp serve` session (or a deterministic sample) against the files of a full export of
the same binary and project.

usage: serve_identity.py FAST_DECOMP BINARY [--project DIR] [--sample N] [--annotate] [--jobs N]

With --annotate, the session first records a name, a structure, a signature using it and a
comment on a function with a structure parameter (as an agent would), and the export is made
after that, from the project directory the session wrote. The export goes to BINARY.identity/
(deleted at the end).
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

args = sys.argv[1:]
exe, binary = args[0], args[1]


def opt(name, default=None):
    return args[args.index(name) + 1] if name in args else default


project = opt("--project")
sample = int(opt("--sample", "0"))
jobs = opt("--jobs", "6")
cmd = [exe, "serve", binary, "--jobs", jobs] + (["--project", project] if project else [])
p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
n = 0


def call(op, **params):
    global n
    n += 1
    p.stdin.write(json.dumps(dict(id=n, op=op, **params)) + "\n")
    p.stdin.flush()
    reply = json.loads(p.stdout.readline())
    if not reply["ok"]:
        raise SystemExit(f"{op}: {reply['error']}")
    return reply["result"]


t = time.perf_counter()
call("info")
print(f"session open in {time.perf_counter() - t:.1f} s", flush=True)
if "--annotate" in args:
    functions = call("functions", limit=5000)["functions"]
    for f in functions:
        if f["callers"] < 2 or "import-thunk" in f["flags"]:
            continue
        text = call("decompile", address=f["address"], facts=False)["text"]
        m = re.search(r"\ba1->f0x([0-9a-f]+)_(32|64)\b", text)
        decl = next((l for l in text.splitlines() if not l.startswith("//") and "(struct s_" in l and " a1" in l), None)
        if m and decl:
            off, bits = int(m.group(1), 16), int(m.group(2))
            ty = "int32_t" if bits == 32 else "uint64_t"
            ret = "void" if decl.startswith("void ") else "int64_t"
            call("annotate", record={"func": f["address"], "name": "identity_walk", "note": "identity test"})
            call("annotate", types=f"struct IdentityNode {{ {ty} first @ {off:#x}; }};")
            call("annotate", record={"func": f["address"], "sig": f"{ret} identity_walk(struct IdentityNode *node)"})
            call("annotate", record={"func": f["address"], "comment": "annotated through the session"})
            print(f"annotated {f['address']} (struct field at {off:#x}, {bits} bits)", flush=True)
            break
out = binary + ".identity"
shutil.rmtree(out, ignore_errors=True)
t = time.perf_counter()
export = [exe, "export", binary, "--out", out, "--jobs", jobs] + (["--project", project] if project else [])
subprocess.run(export, check=True, stderr=subprocess.DEVNULL)
print(f"export in {time.perf_counter() - t:.1f} s", flush=True)
rows = [l.split("\t") for l in open(os.path.join(out, "index.tsv")).read().splitlines()[1:]]
if sample:
    rows.sort(key=lambda r: hashlib.sha1(r[0].encode()).hexdigest())
    rows = sorted(rows[:sample], key=lambda r: int(r[0], 16))
t = time.perf_counter()
differ = []
for k in range(0, len(rows), 64):
    chunk = rows[k:k + 64]
    responses = call("batch", requests=[dict(op="decompile", address=r[0], facts=False, max_bytes=2000000) for r in chunk])["responses"]
    for r, resp in zip(chunk, responses):
        text = resp["result"]["text"]
        if resp["result"]["truncated"]:
            off = resp["result"]["next_offset"]
            while off is not None:
                more = call("decompile", address=r[0], facts=False, max_bytes=2000000, offset=off)
                text += more["text"]
                off = more["next_offset"]
        with open(os.path.join(out, r[4]), encoding="utf-8", newline="") as f:
            if f.read() != text:
                differ.append(r[0])
print(f"{len(rows)} functions compared in {time.perf_counter() - t:.1f} s: {len(differ)} differ {differ[:10]}")
p.stdin.close()
p.wait()
shutil.rmtree(out, ignore_errors=True)
sys.exit(1 if differ else 0)
