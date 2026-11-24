#!/usr/bin/env python3
"""Runs one command and measures it the same way for both tools: wall time, the CPU time and the
peak memory of the whole process tree, read from the cgroup the command runs in.

usage: measure.py --json OUT.json [--log LOG] [--limit SECONDS] -- COMMAND...

Run it inside its own cgroup (`systemd-run --user --scope`, which `fd-work/tools/heavy` does), so
that the cgroup holds this script and the command's tree only. It records:

- `start_ms`, `end_ms` (ms since the epoch), `wall_s`, `exit` (the exit code, or `-SIGNAL`),
  `timed_out` (the wall-clock limit was reached: the process group got SIGTERM, then SIGKILL);
- `loadavg` at the start (/proc/loadavg);
- `cpu_s`: the cgroup's `cpu.stat` usage over the run (user + system of every process in it);
- `memory_peak_bytes`: the cgroup's `memory.peak` (anonymous memory and the page cache of the files
  the tree wrote or read during the run, as the kernel charges them);
- `anon_peak_bytes`: the largest `anon` of `memory.stat` seen by sampling every 50 ms (the tree's
  anonymous memory: heaps and stacks, without page cache);
- `oom_kills`: the `oom_kill` count of `memory.events` (the cap killed something).

Every 2 s it also appends to OUT-memory.tsv the cgroup's anonymous and file memory and the four
largest processes of the run by resident memory: when the cap kills the run (systemd stops the
whole scope, this script included), that file is what remains.

The command's standard output and error go to LOG (default: OUT.json with `.log`).
"""

import argparse
import json
import os
import signal
import subprocess
import sys
import threading
import time


def cgroup_dir():
    with open("/proc/self/cgroup") as f:
        line = f.readline().strip()
    return "/sys/fs/cgroup" + line.split(":", 2)[2]


def read_kv(path):
    out = {}
    try:
        with open(path) as f:
            for line in f:
                k, _, v = line.partition(" ")
                out[k] = int(v)
    except OSError:
        pass
    return out


def read_int(path):
    try:
        with open(path) as f:
            return int(f.read().strip())
    except (OSError, ValueError):
        return -1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json", required=True)
    ap.add_argument("--log")
    ap.add_argument("--limit", type=float, default=0)
    ap.add_argument("command", nargs=argparse.REMAINDER)
    args = ap.parse_args()
    cmd = args.command[1:] if args.command[:1] == ["--"] else args.command
    log = args.log or os.path.splitext(args.json)[0] + ".log"
    cg = cgroup_dir()
    with open("/proc/loadavg") as f:
        loadavg = f.read().split()[:3]
    cpu0 = read_kv(os.path.join(cg, "cpu.stat")).get("usage_usec", -1)
    anon_peak = [0]
    stop = threading.Event()

    timeline = open(os.path.splitext(args.json)[0] + "-memory.tsv", "w", buffering=1)
    timeline.write("seconds\tanon_mb\tfile_mb\tlargest processes (pid comm rss_mb)\n")

    def largest():
        procs = []
        for pid in open(os.path.join(cg, "cgroup.procs")).read().split():
            try:
                with open(f"/proc/{pid}/status") as f:
                    st = dict(l.split(":", 1) for l in f if ":" in l)
                procs.append((int(st.get("VmRSS", "0 kB").split()[0]) // 1024, pid, st["Name"].strip()))
            except (OSError, KeyError, ValueError):
                pass
        return " ".join(f"{p}:{n}:{r}" for r, p, n in sorted(procs, reverse=True)[:4])

    def sample():
        # The memory timeline survives the run being killed with its cgroup (written line by line).
        last = -10.0
        while not stop.is_set():
            ms = read_kv(os.path.join(cg, "memory.stat"))
            anon = ms.get("anon", 0)
            if anon > anon_peak[0]:
                anon_peak[0] = anon
            now = time.perf_counter() - t_start
            if now - last >= 2.0:
                last = now
                try:
                    timeline.write(f"{now:.0f}\t{anon >> 20}\t{ms.get('file', 0) >> 20}\t{largest()}\n")
                except OSError:
                    pass
            stop.wait(0.05)

    t_start = time.perf_counter()
    sampler = threading.Thread(target=sample, daemon=True)
    sampler.start()
    start = time.time()
    t0 = time.perf_counter()
    timed_out = False
    with open(log, "ab") as out:
        p = subprocess.Popen(cmd, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = p.wait(timeout=args.limit if args.limit > 0 else None)
        except subprocess.TimeoutExpired:
            timed_out = True
            os.killpg(p.pid, signal.SIGTERM)
            try:
                code = p.wait(timeout=60)
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, signal.SIGKILL)
                code = p.wait()
    wall = time.perf_counter() - t0
    end = time.time()
    stop.set()
    sampler.join()
    cpu1 = read_kv(os.path.join(cg, "cpu.stat")).get("usage_usec", -1)
    result = {
        "command": cmd,
        "start_ms": int(start * 1000),
        "end_ms": int(end * 1000),
        "wall_s": round(wall, 3),
        "exit": code,
        "timed_out": timed_out,
        "loadavg": loadavg,
        "cpu_s": round((cpu1 - cpu0) / 1e6, 3) if cpu0 >= 0 and cpu1 >= 0 else None,
        "memory_peak_bytes": read_int(os.path.join(cg, "memory.peak")),
        "anon_peak_bytes": anon_peak[0],
        "memory_max": open(os.path.join(cg, "memory.max")).read().strip() if os.path.exists(os.path.join(cg, "memory.max")) else None,
        "oom_kills": read_kv(os.path.join(cg, "memory.events")).get("oom_kill", 0),
        "cgroup": cg,
    }
    with open(args.json, "w") as f:
        json.dump(result, f, indent=1)
    return 0 if code == 0 and not timed_out else 1


if __name__ == "__main__":
    sys.exit(main())
