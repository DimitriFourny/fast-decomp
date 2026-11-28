#!/usr/bin/env python3
"""Runs the fast-decomp / Ghidra comparison of docs/BENCHMARK.md: one tool on one input per call.

usage:
  run.py prepare [NAME...]               stripped copies of the ELF inputs, the PE inputs copied
  run.py fd NAME [--run K]               fast-decomp export of the whole input (--jobs 6)
  run.py fd-bench NAME                   fast-decomp bench --json (its phases), and its function list
  run.py fd-first NAME                   one-shot `decompile` of one function, and serve's first text
  run.py fd-latency NAME                 serve: per-function `decompile` on the shared sample
  run.py ghidra NAME [--run K] [--threads N] [--limit-hours H] [--variant V] [--sample-first]
                                         analyzeHeadless import, default auto-analysis, then
                                         decompile every function on N threads (default 6);
                                         --variant paramid: "Decompiler Parameter ID" on (off by
                                         default), written to OUT/NAME/ghidra-paramid-K;
                                         --variant heap2g: Ghidra's default heap for headless
                                         runs (2 GB) instead of --heap
  run.py sample NAME                     the shared sample of entry addresses (for fd-latency)
  run.py ghidra-one NAME ADDRESS         one function's text from Ghidra without auto-analysis
  run.py ghidra-missed NAME              what Ghidra has at the symbol starts it made no function of

NAME is one of the inputs below. Configuration (options before the command or the environment):

  --corpus  FD_CORPUS          the corpus directory (docs/CONTRIBUTING.md)
  --out     FDBENCH_OUT        where inputs, runs and results go (several GB for the large inputs)
  --ghidra  GHIDRA_INSTALL_DIR the Ghidra installation (support/analyzeHeadless)
  --java    JAVA_HOME          a JDK that Ghidra supports
  --fd      FDBENCH_FD         the fast-decomp binary (default target/release/fast-decomp)
  --heap    FDBENCH_HEAP       Ghidra's maximum Java heap (GHIDRA_HEADLESS_MAXMEM; default 5G)
  FDBENCH_WRAP_GHIDRA, FDBENCH_WRAP_FD: a command prefix that runs the measured command in its own
  cgroup with a memory cap (default `systemd-run --user --scope -q -p MemoryMax=8G -p
  MemorySwapMax=0`, 6G for fast-decomp). measure.py reads the time, CPU and memory of that cgroup.

Each run writes RUN_DIR/measure.json (measure.py), RUN_DIR/run.log and the tool's output; RUN_DIR is
OUT/NAME/<tool>-<K>.
"""

import argparse
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))

# name: (corpus path, how the benchmark input is made, wall-clock limit for Ghidra in hours)
INPUTS = {
    "m": ("small/m-gcc-O2", "strip", 1),
    "cpp": ("small/cpp-gcc-O2", "strip", 1),
    "sqlite": ("bin/sqlite-gcc-O2", "strip", 2),
    "lua": ("bin/lua-gcc-O2", "strip", 2),
    "sqlite-pe": ("bin/sqlite-pe-O2.exe", "copy", 2),
    "openttd": ("big/openttd-msvc.exe", "copy", 4),
    "godot": ("big/godot-win64.exe", "copy", 10),
    "node": ("big/node", "strip", 6),
    # MSVC inputs with a PDB (docs/MSVC-GROUND-TRUTH.md): the executable is copied alone, so
    # that neither tool finds the PDB next to it.
    "gzdoom": ("msvc/gzdoom-4.7.1/gzdoom.exe", "copy", 3),
    "openrct2": ("msvc/openrct2-0.5.7/openrct2.exe", "copy", 3),
}
# Labelled variants of the Ghidra lane: one analysis option changed from its default.
# (directory label, analysis option, value, heap)
VARIANTS = {"paramid": ("paramid", "Decompiler Parameter ID", "true", None),
            "heap2g": ("heap2g", None, None, "2G")}
SAMPLE_SIZE = 1000
SAMPLE_SEED = "fdbench-2026-11-24"


def config(args):
    def pick(value, env, default=None):
        v = value or os.environ.get(env) or default
        if v is None:
            sys.exit(f"run.py: set --{env.lower()} or {env}")
        return v

    args.corpus = pick(args.corpus, "FD_CORPUS")
    args.out = pick(args.out, "FDBENCH_OUT")
    args.fd = pick(args.fd, "FDBENCH_FD", os.path.join(REPO, "target", "release", "fast-decomp"))
    args.heap = pick(args.heap, "FDBENCH_HEAP", "5G")
    args.wrap_ghidra = shlex.split(os.environ.get(
        "FDBENCH_WRAP_GHIDRA", "systemd-run --user --scope -q -p MemoryMax=8G -p MemorySwapMax=0"))
    args.wrap_fd = shlex.split(os.environ.get(
        "FDBENCH_WRAP_FD", "systemd-run --user --scope -q -p MemoryMax=6G -p MemorySwapMax=0"))


def input_path(args, name):
    return os.path.join(args.out, "inputs", os.path.basename(INPUTS[name][0]) + ("-stripped" if INPUTS[name][1] == "strip" else ""))


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def warm(path):
    """Reads the input once so that both tools start with it in the page cache."""
    with open(path, "rb") as f:
        while f.read(1 << 20):
            pass


def run_dir(args, name, tool, k):
    d = os.path.join(args.out, name, f"{tool}-{k}")
    if os.path.exists(d):
        shutil.rmtree(d)
    os.makedirs(d)
    return d


def measured(wrap, d, cmd, limit=0, env=None):
    full = wrap + [sys.executable, os.path.join(HERE, "measure.py"), "--json", os.path.join(d, "measure.json"),
                   "--log", os.path.join(d, "run.log")]
    if limit:
        full += ["--limit", str(limit)]
    full += ["--"] + cmd
    print("+", " ".join(shlex.quote(c) for c in full), flush=True)
    subprocess.run(full, env=env)
    with open(os.path.join(d, "measure.json")) as f:
        m = json.load(f)
    print(json.dumps({k: m[k] for k in ("wall_s", "cpu_s", "memory_peak_bytes", "anon_peak_bytes", "exit", "timed_out", "loadavg")}))
    return m


def cmd_prepare(args):
    d = os.path.join(args.out, "inputs")
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, "manifest.json")
    manifest = {}
    if args.names and os.path.exists(path):
        with open(path) as f:
            manifest = json.load(f)
    for name, (rel, how, _) in INPUTS.items():
        if args.names and name not in args.names:
            continue
        src = os.path.join(args.corpus, rel)
        if not os.path.exists(src):
            print(f"skipped {name}: {src} missing")
            continue
        dst = input_path(args, name)
        if not os.path.exists(dst):
            if how == "strip":
                subprocess.run(["strip", "-o", dst, src], check=True)
            else:
                shutil.copyfile(src, dst)
        manifest[name] = {"source": rel, "how": how, "file": os.path.basename(dst), "sha256": sha256(dst),
                          "bytes": os.path.getsize(dst)}
        print(name, manifest[name])
    with open(path, "w") as f:
        json.dump(manifest, f, indent=1)


def cmd_fd(args):
    binary = input_path(args, args.name)
    d = run_dir(args, args.name, "fd", args.run)
    warm(binary)
    measured(args.wrap_fd, d, [args.fd, "export", binary, "--out", os.path.join(d, "export"), "--jobs", "6", "--no-project"])


def cmd_fd_bench(args):
    binary = input_path(args, args.name)
    d = os.path.join(args.out, args.name, "fd-info")
    os.makedirs(d, exist_ok=True)
    warm(binary)
    with open(os.path.join(d, "bench.json"), "w") as f:
        subprocess.run(args.wrap_fd + [args.fd, "bench", binary, "--jobs", "6", "--json", "--no-project"], stdout=f, check=True)
    with open(os.path.join(d, "functions.json"), "w") as f:
        subprocess.run(args.wrap_fd + [args.fd, "functions", binary, "--json", "--no-project"], stdout=f, check=True)
    with open(os.path.join(d, "functions.json")) as f:
        fns = json.load(f)
    with open(os.path.join(d, "entries.txt"), "w") as f:
        for fn in fns:
            f.write(fn["address"] + "\n")
    print(f"{len(fns)} functions")


def ghidra_done(args, name):
    """The first Ghidra run of NAME that finished decompile-all (its meta.json exists)."""
    for k in range(1, 10):
        d = os.path.join(args.out, name, f"ghidra-{k}")
        if os.path.exists(os.path.join(d, "out", "meta.json")):
            return d
    sys.exit(f"run.py: no finished Ghidra run of {name}")


def shared_sample(args, name):
    """The sample both tools time: SAMPLE_SIZE entries both found, the smallest SHA-256 of
    "<seed>:<address>" (FdBenchDecompile.java draws the same)."""
    with open(os.path.join(args.out, name, "fd-info", "entries.txt")) as f:
        fd = {int(l, 16) for l in f if l.strip()}
    gh = set()
    with open(os.path.join(ghidra_done(args, name), "out", "functions.tsv")) as f:
        next(f)
        for line in f:
            gh.add(int(line.split("\t")[0], 16))
    common = sorted(fd & gh, key=lambda a: hashlib.sha256(f"{SAMPLE_SEED}:{a:#x}".encode()).hexdigest())
    return common[:SAMPLE_SIZE]


def ghidra_sample(args, name):
    """The addresses Ghidra timed (sample.tsv of the first run that has one), or None."""
    for k in range(1, 10):
        path = os.path.join(args.out, name, f"ghidra-{k}", "out", "sample.tsv")
        if os.path.exists(path):
            with open(path) as f:
                next(f, None)
                rows = [int(l.split("\t")[0], 16) for l in f if l.strip()]
            if rows:
                return rows
    return None


def fd_only_sample(args, name):
    """The same draw among fast-decomp's entries alone, for an input where no Ghidra run finished."""
    with open(os.path.join(args.out, name, "fd-info", "entries.txt")) as f:
        fd = {int(l, 16) for l in f if l.strip()}
    return sorted(fd, key=lambda a: hashlib.sha256(f"{SAMPLE_SEED}:{a:#x}".encode()).hexdigest())[:SAMPLE_SIZE]


def cmd_sample(args):
    s = ghidra_sample(args, args.name)
    if s is None:
        try:
            s = shared_sample(args, args.name)
        except (SystemExit, StopIteration):
            print(f"no finished Ghidra run of {args.name}: the sample is drawn from fast-decomp's entries alone")
            s = fd_only_sample(args, args.name)
    path = os.path.join(args.out, args.name, "sample.txt")
    with open(path, "w") as f:
        for a in s:
            f.write(f"{a:#x}\n")
    print(f"{len(s)} addresses in {path}")


def serve_session(args, binary):
    return subprocess.Popen(args.wrap_fd + [args.fd, "serve", binary, "--jobs", "6", "--no-project"], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)


def ask(p, request):
    p.stdin.write(json.dumps(request) + "\n")
    p.stdin.flush()
    reply = json.loads(p.stdout.readline())
    if not reply.get("ok"):
        raise RuntimeError(f"{request}: {reply}")
    return reply["result"]


def cmd_fd_first(args):
    """Time to the first function's text: a one-shot `decompile` (exact on images of at most 25,000
    functions, local above), and a session's start plus its first `decompile`; both timed inside
    the cgroup wrapper, so that its start-up is not counted."""
    binary = input_path(args, args.name)
    with open(os.path.join(args.out, args.name, "sample.txt")) as f:
        first = f.readline().strip()
    d = run_dir(args, args.name, "fd-first", 1)
    warm(binary)
    m = measured(args.wrap_fd, d, [args.fd, "decompile", binary, "--address", first, "--json", "--no-project", "--jobs", "6"])
    with open(os.path.join(d, "run.log")) as f:
        exact = json.loads(f.read()).get("exact")
    warm(binary)
    subprocess.run(args.wrap_fd + [sys.executable, os.path.abspath(__file__), "--fd", args.fd, "--out", args.out,
                                   "--corpus", args.corpus, "serve-first", args.name], check=True)
    with open(os.path.join(d, "serve-first.json")) as f:
        serve = json.load(f)
    out = {"address": first, "oneshot_s": m["wall_s"], "oneshot_exact": exact, "serve_first_s": serve["serve_first_s"]}
    with open(os.path.join(args.out, args.name, "fd-first.json"), "w") as f:
        json.dump(out, f, indent=1)
    print(out)


def cmd_serve_first(args):
    """(Inside the wrapper) a session's start until its first `decompile` answer."""
    binary = input_path(args, args.name)
    with open(os.path.join(args.out, args.name, "sample.txt")) as f:
        first = f.readline().strip()
    t = time.perf_counter()
    p = subprocess.Popen([args.fd, "serve", binary, "--jobs", "6", "--no-project"], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    ask(p, {"id": 1, "op": "decompile", "address": first, "facts": False})
    dt = time.perf_counter() - t
    p.stdin.close()
    p.wait()
    with open(os.path.join(args.out, args.name, "fd-first-1", "serve-first.json"), "w") as f:
        json.dump({"serve_first_s": round(dt, 3)}, f)


def cmd_fd_latency(args):
    binary = input_path(args, args.name)
    with open(os.path.join(args.out, args.name, "sample.txt")) as f:
        sample = [l.strip() for l in f if l.strip()]
    warm(binary)
    p = serve_session(args, binary)
    ask(p, {"id": 0, "op": "info"})
    rows = []
    for i, a in enumerate(sample):
        t = time.perf_counter()
        ask(p, {"id": i + 1, "op": "decompile", "address": a, "facts": False})
        rows.append((a, (time.perf_counter() - t) * 1e3))
    p.stdin.close()
    p.wait()
    with open(os.path.join(args.out, args.name, "fd-latency.tsv"), "w") as f:
        f.write("address\tms\n")
        for a, ms in rows:
            f.write(f"{a}\t{ms:.3f}\n")
    ms = sorted(r[1] for r in rows)
    print(f"{len(ms)} decompiles: median {ms[len(ms) // 2]:.2f} ms, max {ms[-1]:.1f} ms")


def cmd_ghidra(args):
    ghidra = args.ghidra or os.environ.get("GHIDRA_INSTALL_DIR")
    java = args.java or os.environ.get("JAVA_HOME")
    if not ghidra or not java:
        sys.exit("run.py ghidra: set --ghidra/GHIDRA_INSTALL_DIR and --java/JAVA_HOME")
    binary = input_path(args, args.name)
    tool = "ghidra" if not args.variant else "ghidra-" + VARIANTS[args.variant][0]
    d = run_dir(args, args.name, tool, args.run)
    project = os.path.join(d, "project")
    tmp = os.path.join(d, "tmp")
    out = os.path.join(d, "out")
    os.makedirs(project)
    os.makedirs(tmp)
    os.makedirs(out)
    mark = os.path.join(d, "mark.txt")
    entries = os.path.join(args.out, args.name, "fd-info", "entries.txt")
    candidates = entries if os.path.exists(entries) else "-"
    env = dict(os.environ)
    env["JAVA_HOME"] = java
    env["GHIDRA_HEADLESS_MAXMEM"] = (args.variant and VARIANTS[args.variant][3]) or args.heap
    # The JVM's temporary files beside the run instead of /tmp; no effect on the analysis.
    env["GHIDRA_HEADLESS_JAVA_OPTIONS"] = f"-Djava.io.tmpdir={tmp}"
    cmd = [os.path.join(ghidra, "support", "analyzeHeadless"), project, "fdbench",
           "-import", binary,
           "-scriptPath", os.path.join(HERE, "ghidra")]
    if args.variant and VARIANTS[args.variant][1]:
        _, option, value, _ = VARIANTS[args.variant]
        cmd += ["-preScript", "FdBenchOption.java", option, value]
    cmd += ["-preScript", "FdBenchMark.java", mark,
           "-postScript", "FdBenchDecompile.java", out, mark, str(args.threads), candidates, str(SAMPLE_SIZE), SAMPLE_SEED,
            "sample-first" if args.sample_first else "sample-after",
           "-deleteProject"]
    limit = (args.limit_hours or INPUTS[args.name][2]) * 3600
    with open(os.path.join(d, "options.json"), "w") as f:
        json.dump({"heap": env["GHIDRA_HEADLESS_MAXMEM"], "threads": args.threads, "limit_s": limit, "command": cmd,
                   "env": {k: env[k] for k in ("GHIDRA_HEADLESS_MAXMEM", "GHIDRA_HEADLESS_JAVA_OPTIONS")}}, f, indent=1)
    warm(binary)
    measured(args.wrap_ghidra, d, cmd, limit=limit, env=env)
    shutil.rmtree(project, ignore_errors=True)
    shutil.rmtree(tmp, ignore_errors=True)


def cmd_ghidra_one(args):
    """One function's text from Ghidra without auto-analysis (`-noanalysis`): for an input whose
    analysis did not complete. Written to OUT/NAME/ghidra-one-ADDRESS.c."""
    ghidra = args.ghidra or os.environ.get("GHIDRA_INSTALL_DIR")
    java = args.java or os.environ.get("JAVA_HOME")
    binary = input_path(args, args.name)
    d = run_dir(args, args.name, "ghidra-one", args.address)
    os.makedirs(os.path.join(d, "project"))
    env = dict(os.environ, JAVA_HOME=java, GHIDRA_HEADLESS_MAXMEM=args.heap,
               GHIDRA_HEADLESS_JAVA_OPTIONS=f"-Djava.io.tmpdir={d}")
    out = os.path.join(args.out, args.name, f"ghidra-one-{args.address}.c")
    cmd = [os.path.join(ghidra, "support", "analyzeHeadless"), os.path.join(d, "project"), "fdbench",
           "-import", binary, "-noanalysis", "-scriptPath", os.path.join(HERE, "ghidra"),
           "-postScript", "FdBenchOne.java", args.address, out, "-deleteProject"]
    measured(args.wrap_ghidra, d, cmd, env=env)
    print(open(out).read())


def cmd_ghidra_missed(args):
    """Ghidra's default analysis again, then FdBenchMissed.java on the symbol starts it made no
    function of (OUT/NAME/ghidra-missed.txt, written by compare.py): instruction there or not,
    function containing it or not. Writes OUT/NAME/ghidra-missed.tsv."""
    ghidra = args.ghidra or os.environ.get("GHIDRA_INSTALL_DIR")
    java = args.java or os.environ.get("JAVA_HOME")
    binary = input_path(args, args.name)
    d = run_dir(args, args.name, "ghidra-missed", 1)
    os.makedirs(os.path.join(d, "project"))
    env = dict(os.environ, JAVA_HOME=java, GHIDRA_HEADLESS_MAXMEM=args.heap,
               GHIDRA_HEADLESS_JAVA_OPTIONS=f"-Djava.io.tmpdir={d}")
    starts = os.path.join(args.out, args.name, "ghidra-missed.txt")
    out = os.path.join(args.out, args.name, "ghidra-missed.tsv")
    cmd = [os.path.join(ghidra, "support", "analyzeHeadless"), os.path.join(d, "project"), "fdbench",
           "-import", binary, "-scriptPath", os.path.join(HERE, "ghidra"),
           "-postScript", "FdBenchMissed.java", starts, out, "-deleteProject"]
    warm(binary)
    measured(args.wrap_ghidra, d, cmd, env=env)
    with open(out) as f:
        rows = [l.rstrip("\n").split("\t") for l in f][1:]
    print(f"{len(rows)} starts: instruction and no function {sum(1 for r in rows if r[1] == '1' and r[2] == '-')}, "
          f"instruction inside a function {sum(1 for r in rows if r[1] == '1' and r[2] != '-')}, "
          f"no instruction {sum(1 for r in rows if r[1] == '0')}, with references {sum(1 for r in rows if r[3] != '0')}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--corpus")
    ap.add_argument("--out")
    ap.add_argument("--ghidra")
    ap.add_argument("--java")
    ap.add_argument("--fd")
    ap.add_argument("--heap")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("prepare")
    p.add_argument("names", nargs="*", help="only these inputs (default: all)")
    p = sub.add_parser("ghidra-missed")
    p.add_argument("name", choices=sorted(INPUTS))
    p = sub.add_parser("ghidra-one")
    p.add_argument("name", choices=sorted(INPUTS))
    p.add_argument("address")
    for c in ("fd", "fd-bench", "fd-first", "fd-latency", "ghidra", "sample", "serve-first"):
        p = sub.add_parser(c)
        p.add_argument("name", choices=sorted(INPUTS))
        if c in ("fd", "ghidra"):
            p.add_argument("--run", type=int, default=1)
        if c == "ghidra":
            p.add_argument("--threads", type=int, default=6)
            p.add_argument("--limit-hours", type=float)
            p.add_argument("--variant", choices=sorted(VARIANTS))
            p.add_argument("--sample-first", action="store_true",
                           help="time the sample before decompile-all (it then exists even if decompile-all is stopped)")
    args = ap.parse_args()
    config(args)
    {"prepare": cmd_prepare, "fd": cmd_fd, "fd-bench": cmd_fd_bench, "fd-first": cmd_fd_first,
     "fd-latency": cmd_fd_latency, "ghidra": cmd_ghidra, "sample": cmd_sample, "serve-first": cmd_serve_first, "ghidra-one": cmd_ghidra_one, "ghidra-missed": cmd_ghidra_missed}[args.cmd](args)


if __name__ == "__main__":
    main()
