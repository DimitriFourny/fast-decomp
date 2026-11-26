# Performance: where the time goes

What `fast-decomp` spends its time and memory on, how to measure it, and what the optimisations bought.
The numbers are from the shared 6-core development VM (other builds and fuzzing ran during
most of the measurements, load 4 to 9; the "quiet" baseline was taken at load 1 to 2). Thread times
from the phase timers include time a thread waited for a core, so under load compare shares, and
compare runs by process CPU time (`cpu_seconds`).

## 1. How to measure

**Phase timers** (`fd_core::prof`, `fast-decomp bench --profile`, `selfcheck --profile`). A phase is a
`static`; `let _t = fd_core::phase!("opt.ssa");` times the rest of the scope. Off (the default) a timer
is one relaxed atomic load; on, each thread keeps its own table and a stack of the open phases, so every
phase has an inclusive time and an **own** time (inclusive minus the phases opened inside it): the own
times add up to the thread time of the function phase without counting anything twice. The timers
measure wall time per thread (`Instant`), so on a loaded machine they include time the thread waited
for a core; process CPU time (`cpu_seconds` of `bench --json`) is the figure to compare across runs
then. Their cost when on is within the noise (sqlite-gcc-O2: 1.20 s process CPU with them, 1.22–1.27 s
without; about sixty phases per function).

The phases, by stage (`function` is the worker's own code around them; `rerun` the second pass of
return and kind demand, whose inner phases are counted with the first pass's):

| Stage | Phases |
| --- | --- |
| graph | `graph` |
| lift | `lift` (call resolver), `lift.decode`, `lift.flags`, `lift.blocks` |
| optimize | `opt.ssa` (`ssa.prepare`, `ssa.fill`, `ssa.finish`), `opt.simplify`, `opt.compact` |
| simplifier (all three calls) | `simplify.uses`, `.control`, `.seed`, `.visit`, `.params`, `.sink`, `.cse` |
| analyze | `analyze.dead`, `stack.cfg`, `analyze.stack` (`stack.classify`, `.scan`, `.canary`, `.live`, `.promote`, `.exits`), `analyze.stack.resimplify` (and `(exits only)`), `analyze.interface` (`interface.cfg`, `.variadic`, `.exits`, `.reads`, `.present`, `.rest`), `analyze.interface.resimplify` |
| types | `types.evidence`, `.memory`, `.fields`, `.outputs` |
| data, structure | `data`; `structure.cfg`, `structure`, `structure.metrics`, `structure.check`; `unthread` (`unthread.structure`: the first structuring, `unthread.trial`: each structuring of a rewrite tried, `.rewrite`, `.redirect`, `.merge`, `.split`) |
| emit | `text.header`, `text.interface`, `text.declarations`, `text.facts`, `emit` (`emit.classify`, `.coalesce`, `.build`, `.finish`, `.print`) |
| verify | `verify.ir`, `verify.ssa`, `verify.equiv`, `verify.stack`, `verify.interface`, `verify.ast` |
| run | `run.demand`, `rerun` (a function of the second pass), `flow.prepare`, `flow.rounds`, `flow.final` (the class-flow solve), `function.release` (memory returned after a huge function), `run.index`, `run.unify`, `run.finish`; discovery's phases (`discover.*`, wall time of the driving thread) |

`--profile` also prints the resident memory (anonymous and file-backed) at points of the run, and
the **timeline**: the run's wall-clock sections in order from the start of discovery (discovery;
schedule; names, statics, class model and string names; the bottom-up pass; demand; the solve
and the second pass; the end of the run), each with its start, wall time, the CPU time of the
whole process in it (`/proc/self/task/*/schedstat`), the cores that kept busy (CPU / wall) and
the most resident memory a sampling thread saw in it (every 10 ms). It shows the serial
sections between the parallel ones at a glance (a section at 1.00 cores is one thread working)
and where the memory peak is. The readings are coarse below about 10 ms (a section of a few
milliseconds may show 0 CPU).

**Sampling** (`scripts/sampler/`): `perf` and `valgrind` are not installed. `sampler.c` (gcc) runs a
command under `ptrace`, interrupts every thread at an interval and records the instruction pointer
and the frame-pointer chain; `report.py` symbolises with `addr2line` (inlined frames included) and
prints self, leaf-function and inclusive shares, optionally within a function or by its callees.
Build the binary with frame pointers for the chains:

```sh
gcc -O2 -o /tmp/sampler scripts/sampler/sampler.c
CARGO_TARGET_DIR=target-fp RUSTFLAGS="-C force-frame-pointers=yes" cargo build --release -p fd-cli
/tmp/sampler 1000 samples.txt -- target-fp/release/fast-decomp bench FILE --jobs 6
python3 scripts/sampler/report.py target-fp/release/fast-decomp samples.txt --children 'fd_emit::emit'
python3 scripts/sampler/report.py target-fp/release/fast-decomp samples.txt --callers 'binary_search_by'
```

`--callers FUNC` attributes the samples to the function that called FUNC (inlined frames count),
which finds the users of a hot helper (binary searches, `Function::args`). Attributions deep in
inlined generic code (sorting networks, slice indexing) are not reliable: the phase timers decide.

It is how the call-site lookups, the interpreter's page filling and the AST check's useless steps
below were found; the phase timers alone show where, not why.

## 2. The profile

Per stage the cost is flat: optimize 23 to 28 %, analyze 27 to 30 %, emit 24 to 26 %, lift 7 to 8 %,
types 6 to 7 %, structure 4 %, data 1.5 % (sqlite-gcc-O2, OpenTTD, Godot alike). Inside the stages it is
flatter still: the hottest phase, the simplifier's rule visits, is 10 to 11 %; the next ones are 5 to 8 %
each and twenty phases make three quarters of the time. Most phases are one or two linear passes over
the function's IR; their cost is the number of passes, not an algorithm gone wrong. Three facts shape
what can be won:

- **The simplifier** (`simplify.*`, its three calls: after SSA construction, after the stack stage and
  after the interface stage) is 21 to 24 % of the function phase, SSA construction another 5 %:
  `fd-opt`. The re-simplification after the stack stage is 5.5 % on Godot and
  OpenTTD; its exits-only case (no promotion: only return-snapshot operands removed) is 0.4 to 2 %
  and, counted on OpenTTD, fired no rule but dead-code removal in 78,810 runs.
  CSE is already hash-based (one dominator-tree walk per run); its cost is the 2.7 runs per call.
- **Return and kind demand's second pass** reprocesses 301 functions of 1,646 on sqlite-gcc-O2,
  4,598 of 112,712 on OpenTTD and 10,731 of 137,813 on Godot, every stage again: 17 %, 10 % and 14 % of
  the function phase's thread time (inclusive time of `rerun`; the reprocessed functions are larger
  than average). Keeping their analysed IR for the second pass would need several hundred MB.
- **Fixed costs per function** matter on OpenTTD (112,712 functions of 24 instructions on average):
  the headers (`text.*`) were 6 % there, the worker's own code 2.3 %.

### sqlite-gcc-O2 (`bench --jobs 6 --repeat 5 --profile`, back to back, load about 6)

| # | Phase | before: own ms | share | after: own ms | share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `simplify.visit` | 193 | 11.2 % | 172 | 9.8 % |
| 2 | `emit.classify` | 121 | 7.0 % | 110 | 6.3 % |
| 3 | `interface.present` | 98 | 5.7 % | 108 | 6.1 % |
| 4 | `emit.print` | 96 | 5.6 % | 105 | 5.9 % |
| 5 | `ssa.fill` | 95 | 5.5 % | 103 | 5.8 % |
| 6 | `simplify.cse` | 86 | 5.0 % | 107 | 6.1 % |
| 7 | `emit.coalesce` | 81 | 4.7 % | 67 | 3.8 % |
| 8 | `structure` | 73 | 4.2 % | 50 | 2.8 % |
| 9 | `lift.blocks` | 62 | 3.6 % | 70 | 4.0 % |
| 10 | `emit.build` | 60 | 3.5 % | 77 | 4.4 % |
| 11 | `types.evidence` | 50 | 2.9 % | 50 | 2.8 % |
| 12 | `simplify.params` | 45 | 2.6 % | 37 | 2.1 % |
| 13 | `opt.compact` | 40 | 2.3 % | 44 | 2.5 % |
| 14 | `simplify.control` | 38 | 2.2 % | 22 | 1.2 % |
| 15 | `simplify.uses` | 37 | 2.1 % | 37 | 2.1 % |
| 16 | `stack.promote` | 34 | 2.0 % | 55 | 3.1 % |
| 17 | `interface.reads` | 33 | 1.9 % | 56 | 3.2 % |
| 18 | `interface.rest` | 33 | 1.9 % | 21 | 1.2 % |
| 19 | `analyze.dead` | 32 | 1.9 % | 25 | 1.4 % |
| 20 | `simplify.seed` | 31 | 1.8 % | 37 | 2.1 % |
| | all phases | 1,729 | | 1,760 | |

### big/openttd-msvc.exe (`--repeat 3`, back to back, load about 6)

| # | Phase | before: own ms | share | after: own ms | share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `simplify.visit` | 2,159 | 9.4 % | 1,755 | 9.8 % |
| 2 | `emit.print` | 1,601 | 7.0 % | 1,104 | 6.2 % |
| 3 | `interface.present` | 1,274 | 5.5 % | 1,020 | 5.7 % |
| 4 | `emit.classify` | 1,231 | 5.3 % | 988 | 5.5 % |
| 5 | `simplify.cse` | 1,112 | 4.8 % | 897 | 5.0 % |
| 6 | `lift.blocks` | 924 | 4.0 % | 704 | 3.9 % |
| 7 | `ssa.fill` | 855 | 3.7 % | 660 | 3.7 % |
| 8 | `structure` | 806 | 3.5 % | 613 | 3.4 % |
| 9 | `text.header` | 796 | 3.5 % | 504 | 2.8 % |
| 10 | `emit.build` | 673 | 2.9 % | 543 | 3.0 % |
| 11 | `interface.reads` | 570 | 2.5 % | 452 | 2.5 % |
| 12 | `stack.promote` | 558 | 2.4 % | 394 | 2.2 % |
| 13 | `types.evidence` | 553 | 2.4 % | 419 | 2.3 % |
| 14 | `opt.compact` | 550 | 2.4 % | 395 | 2.2 % |
| 15 | `emit.coalesce` | 537 | 2.3 % | 470 | 2.6 % |
| 16 | `function` | 531 | 2.3 % | 443 | 2.5 % |
| 17 | `simplify.uses` | 474 | 2.1 % | 389 | 2.2 % |
| 18 | `simplify.seed` | 445 | 1.9 % | 362 | 2.0 % |
| 19 | `lift.decode` | 438 | 1.9 % | 308 | 1.7 % |
| 20 | `analyze.dead` | 388 | 1.7 % | 233 | 1.3 % |
| | all phases | 23,033 | | 17,869 | |

### big/godot-win64.exe (6 GB memory cap)

The before column is a quiet run; the after run was loaded (its thread times are inflated, 150 s for
the same work), so only its shares are given.

| # | Phase | before: own ms (quiet) | share | after: share (loaded run) |
| ---: | --- | ---: | ---: | ---: |
| 1 | `simplify.visit` | 8,835 | 10.6 % | 10.9 % |
| 2 | `emit.print` | 7,177 | 8.6 % | 7.2 % |
| 3 | `emit.classify` | 5,066 | 6.1 % | 6.3 % |
| 4 | `interface.present` | 4,941 | 5.9 % | 5.5 % |
| 5 | `simplify.cse` | 4,909 | 5.9 % | 6.0 % |
| 6 | `lift.blocks` | 3,668 | 4.4 % | 4.5 % |
| 7 | `ssa.fill` | 3,584 | 4.3 % | 4.5 % |
| 8 | `emit.build` | 3,294 | 3.9 % | 4.2 % |
| 9 | `emit.coalesce` | 2,812 | 3.4 % | 3.5 % |
| 10 | `structure` | 2,626 | 3.1 % | 3.2 % |
| 11 | `types.evidence` | 2,306 | 2.8 % | 2.6 % |
| 12 | `text.header` | 2,287 | 2.7 % | 2.0 % |
| 13 | `stack.promote` | 2,254 | 2.7 % | 2.8 % |
| 14 | `interface.reads` | 2,073 | 2.5 % | 2.4 % |
| 15 | `simplify.uses` | 1,964 | 2.4 % | 2.6 % |
| 16 | `simplify.seed` | 1,776 | 2.1 % | 2.1 % |
| 17 | `opt.compact` | 1,758 | 2.1 % | 2.3 % |
| 18 | `lift.decode` | 1,472 | 1.8 % | 1.9 % |
| 19 | `analyze.dead` | 1,249 | 1.5 % | 1.2 % |
| 20 | `data` | 1,207 | 1.4 % | 1.5 % |

## 3. Scaling

Wall ms of the top-level phases for 1, 2, 4 and 6 threads, after the optimisations of section 4 (`bench --json`; sqlite
best of 3, the others one run; "functions" is the bottom-up pass, "demand" the second pass, "finish"
the data index, files and index; names and statics are built side by side):

| Binary | Threads | discover | names + statics | functions | demand | merge types | finish | total | process CPU, function phase |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sqlite-gcc-O2` | 1 | 47.5 | 2.5 | 984 | 183 | 9.6 | 2.0 | 1,230 | 1,167 |
| `sqlite-gcc-O2` | 2 | 27.4 | 1.4 | 483 | 92.3 | 6.4 | 1.9 | 614 | 1,145 |
| `sqlite-gcc-O2` | 4 | 20.1 | 1.4 | 253 | 48.3 | 7.5 | 1.5 | 333 | 1,180 |
| `sqlite-gcc-O2` | 6 | 20.7 | 1.6 | 184 | 31.8 | 8.0 | 1.4 | 248 | 1,172 |
| OpenTTD | 1 | 964 | 28.0 | 12,595 | 1,543 | 95.7 | 93.7 | 15,354 | 14,128 |
| OpenTTD | 2 | 568 | 17.4 | 6,117 | 784 | 105 | 71.2 | 7,695 | 13,742 |
| OpenTTD | 4 | 382 | 11.6 | 3,137 | 410 | 96.3 | 60.1 | 4,129 | 14,047 |
| OpenTTD | 6 | 342 | 10.7 | 2,113 | 322 | 90.0 | 59.4 | 2,968 | 14,099 |
| Godot | 1 | 3,851 | 358 | 64,337 | 10,959 | 519 | 353 | 80,444 | 75,259 |
| Godot | 2 | 2,416 | 186 | 32,738 | 5,562 | 509 | 258 | 41,734 | 76,258 |
| Godot | 4 | 1,589 | 168 | 20,075 | 3,518 | 556 | 211 | 26,181 | 78,994 |
| Godot | 6 | 1,591 | 110 | 19,382 | 3,238 | 512 | 221 | 25,124 | 79,323 |

Godot's 4- and 6-thread rows ran while a fuzz test took 2.7 cores; its 1- and 2-thread
rows and the other binaries scale as expected: the function phase 5.4× (sqlite) and 6.0× (OpenTTD)
from 1 to 6 threads, Godot 3.2× at 4 threads under that load (1.97× at 2). The critical path (longest
call chain, `bench`) is 0.13 s on OpenTTD and 0.5 to 0.9 s on Godot: not the limit. Discovery scales 2.3
to 2.8×: its parallel exploration is three quarters of it, and the rest is sequential (seeding 50 to
70 ms, building the `Program` 100 to 110 ms, the merges between exploration rounds 70 to 80 ms on Godot).

## 4. What changed and what it bought

Every change of Part A leaves the export byte-identical (`scripts/export_diff.sh`, `diff` of per-file
checksums of a directory export): `main` against the last Part A commit, and the commit after the
output-changing items against the final one, on `sqlite-gcc-O2`, `sqlite-pe-O2.exe`, `lua-gcc-O2`,
`cpp-gcc-O2`, OpenTTD and all of Godot (137,822 files).

| Change | Where | What it bought (measured) |
| --- | --- | --- |
| Call sites classified once per function (`ResolverBuffers::memo`) | fd-pipeline | the lifter and the analysis asked about each site about a dozen times, two program-wide binary searches each: 2.2 % of Godot's samples in `Resolver::target` |
| `function_at` / `import_at` through a page index (`KeyIndex`) | fd-discover | a binary search over 138,000 function records ran in the resolver, the headers and the emitter's names; with the memo, Godot thread time 83.6 → 79.1 s (`emit.print` 7.2 → 5.8 s) |
| Dead-value removal and the stack stage share one `Cfg`; structuring takes the interface stage's | fd-analysis, fd-pipeline | 0.2 + 0.4 s of Godot thread time (two `Cfg::compute` per function) |
| A header classifies each data use once (was four times) | fd-pipeline | about 0.5 s on Godot |
| Header names and numbers appended without `fmt` (`push_va`, `push_dec`, a comment writer that copies a piece without `/` at once) | fd-pipeline | `text.header` 3.5 → 2.8 % on OpenTTD (796 → 504 ms), 2.7 → 2.0 % on Godot |
| Return demand's second pass longest first, each thread taking the next | fd-pipeline | its wall time 468 → 340 ms on OpenTTD (the slowest functions no longer end up together at the end) |
| Workers rebuilt after a function of more than 100,000 lifted IR instructions; workers, demand records, per-function statistics and data uses dropped before the structure merge | fd-pipeline | peak RSS on Godot 1.25–1.34 GB → 0.96–1.06 GB; OpenTTD 353 → 323 MB |
| Seed tables reserved | fd-discover | within the noise |
| Interpreter memory computes the background of pages nothing wrote, fills only written words | fd-ir | `selfcheck`: sqlite-gcc-O2 14.1 → 5.5 s |
| The AST check stops the AST once it has as many events as a cut IR run | fd-emit | with the line above: sqlite-gcc-O2 14.1 → 2.6 s, Godot `--sample 20000` 150 → 26.5 s, OpenTTD 42–66 → 7.8 s |

Process CPU time of the function phase, interleaved runs before / after (`bench`
without `--profile`): sqlite-gcc-O2 1.21–1.29 / 1.22–1.27 s (no measurable change: its program-wide
tables are small), OpenTTD 14.4–15.0 / 14.0–14.5 s (−3.5 %), Godot 81.6–82.9 / 78.7–80.3 s (−3.3 %).
The function phase's wall time on OpenTTD improved more (demand ordering): 3.0–3.4 → 2.9–3.1 s under load.

**The checked mode** (Part B 5). Profiled with `selfcheck --profile` on a 20,000-function Godot sample:
the AST check was 79 % of the thread time (705 s), the frame checkers 11 %, V3 3 %. Two causes, no
duplicated lifting or optimising: (1) every check runs on random register states, so loads and stores
go through random pointers, and the interpreter's memory created and filled a fresh 4 KiB page
(1,024 hash mixes and a zeroed allocation) for each one; (2) when the IR run of a seed was cut at its
step limit, the AST run went on for four times as many steps, all compared with nothing. After both,
the frame check is the largest (34 %); its runs cannot be cut the same way (it drops stack stores
from the traces and compares the callees' observations), and the seeds of a function run one after
the other while the functions run in parallel.

**The tree check on every function** (PIPELINE.md "The tree check"):
`structure.check` 19–21 ms of thread time on `sqlite-gcc-O2` (1.2–1.3 %), 1.10 s on Godot
(1.1 %); allocation-free (`VerifyScratch`). The emitter's inlining rule now walks the operands a
statement prints (`for_each_operand_read`): `emit.classify` 84–87 → 92–96 ms on `sqlite-gcc-O2`.
Process CPU of the function phase, interleaved runs before / after: `sqlite-gcc-O2` 1.51–1.61 /
1.56–1.69 s (`bench --repeat 3`, noisy), Godot 102.4–106.0 / 104.6–107.4 s.

## 5. Targets

| Target | Reached? |
| --- | --- |
| Godot function phase under 10 s, total under 12 s (6 jobs, quiet) | **No.** About 14 s and 16 s (quiet before: 14.6 s and 16.6 s; the optimisations save about 3.5 % of the CPU time and some wall time in the second pass) |
| Godot peak RSS under 1.1 GB | **Yes:** 0.96–1.06 GB (1.25–1.34 GB before) |
| OpenTTD and sqlite-gcc-O2 at least 20 % faster in the function phase | **No.** OpenTTD −3.5 % CPU (−5 to −10 % wall under load), sqlite unchanged |
| Discovery on Godot under 1.0 s | **No.** 1.12–1.19 s quiet, unchanged |
| A checked run 3× faster | **Yes:** 5.5× on Godot's sample, 5.4× on sqlite-gcc-O2 |

Why not: the profile is flat (section 2). A fifth of the function phase is the simplifier (`fd-opt`); another tenth to a sixth is the second pass, which repeats everything for presentation
facts; what remains is spread over some forty passes of 1 to 8 % each, most of them already linear and
allocation-free. The duplicated work found and removed (call-site classification, address
lookups, two control-flow graphs, the header's classifications) was 5 to 6 % of the thread time.

## 5a. The class flow

What the class flow (CLASSES.md section 14a) costs on Godot (before and after it,
alternating `bench` runs at load about 4): process CPU of the function phase 89.9–90.8 s →
102.4–103.2 s (+14 %; OpenTTD +10 % under load), total wall 18.4 → 23 s, peak RSS +145 to +185
MB. It is three parts:

- the type stage's evidence (`types.flow`, 3.3 s, about 3 % of the thread time; the driver's
  conversion to records 0.6 s): one more linear pass
  over the function's values, accesses and calls, with binary searches over its locals;
- the solve (`classflow::solve`, serial, 2.7 s under load 10, 6.8 s under load 15): 416,000
  record evaluations; the cost is hash lookups of cells and of field subscriptions. Reading a
  global's or a parameter cell's readers from the records instead of subscribing them cut the
  subscription set (and the peak RSS, which the solve had set: 1,300 → 1,180 MB); ranges of
  the callees' offsets instead of copies, and a second phase only over the records a value
  without a class flowed out of, halved it. Rounds: the second round gives 98 % of the gain;
  capping the first phase at a few rounds would save little (most evaluations are early);
- the second pass's 3,791 more functions (every stage again, PIPELINE.md): 14.5 → 20.6 s of
  thread time, the largest part. Processing again only the functions whose virtual calls get
  a class (not those whose signature alone does) would save about a third of it.

Candidates: parallel rounds (Jacobi: every record of a round evaluated against the round
before, the writes applied in record order: deterministic) for the solve; the second pass from
the type stage (section 6, item 1) for the reruns; records in one arena per worker.

## 6. Next candidates

After the optimisations of section 7, in order of expected gain:

1. **The second pass** is about a fifth of the function phase's thread time (Godot 15,324
   functions, 23.5 s of thread time). Restarting it after the expensive stages is blocked by
   prediction, not by code: which functions come back is known only after the bottom-up pass,
   the first-pass predictors are poor (62,317 `likely` results for 7,800 return-demand reruns,
   115,598 records that could get a class for 4,991 that do) and keeping the post-stack IR of
   just the functions with a demand is 290 MB on Godot. Its texts are not redundant either: 1.4 %
   of the second texts equal the first. A cheaper decision of who comes back (callers known
   earlier: a scheduling change) is the way in.
2. **The phases before the function phase**: discovery (1.1–1.2 s at 3.7 cores on Godot) and the
   names, statics, class model and string names (1.05 s at 3.2 cores): 2.2 s of wall time with
   about 4.5 idle core-seconds. The class model's serial steps (hierarchy, inference, slots,
   structors, sizes, names: about 330 ms) after the statics (about 220 ms) are its critical path.
3. **Seeded re-simplification after the stack stage** (`fd-opt`): up to 3 to 4 % on Godot, but the
   simplifier's fixpoint is reached in visit order; it changes the output unless the rules are
   shown to be confluent on what the stage changes.
4. **Build profile**: `bench-max` (fat LTO, one codegen unit) is about 5 % faster than `release` on
   sqlite; it costs build time on every change.
5. **The class-flow solve** (2.3 s on one thread on Godot, now beside the second pass): rounds in
   parallel would change the result (section 7); a faster serial solve frees one core of the
   second pass (about 0.2 s of wall time on Godot).
6. **Memory latency in the IR**: what remains hot in the samples is reading instructions
   (`Function::args`, `Op` tables) and binary searches spread over a dozen tables (3 % of the
   samples): a denser instruction layout or per-function lookup tables, one at a time.

## 7. A second round of optimisations (2026-11-23)

Nothing else running on the 6-core VM (load 1 to 3 outside the runs); `bench --jobs 6` through
a 6 GB memory cap; interleaved runs of the code before (5424fe3) and after.

### The timeline before and after (Godot, `bench --profile`)

| Section | before: start ms | wall ms | cores | after: start ms | wall ms | cores |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| discover | 0 | 1,218 | 3.65 | 0 | 1,206 | 3.65 |
| schedule | 1,218 | 51 | 1.02 | 1,206 | 50 | 0.98 |
| names, data statics, class model, string names | 1,269 | 1,086 | 3.05 | 1,255 | 1,058 | 3.20 |
| class types (built by the first worker before) | | | | 2,314 | 16 | 1.02 |
| bottom-up pass | 2,375 | 13,597 | 5.95 | 2,347 | 13,211 | 5.97 |
| virtual call index and arguments | 15,972 | 18 | 0.90 | 15,558 | 25 | 0.89 |
| return and kind demand (and known callers) | 15,989 | 375 | 1.00 | 15,583 | 62 | 0.95 |
| class flow solve | 16,364 | 2,685 | 1.00 | | | |
| second pass (after: beside the solve) | 19,060 | 3,454 | 5.95 | 15,645 | 4,201 | 5.96 |
| workers dropped | 22,514 | 36 | 1.00 | 19,845 | 47 | 1.03 |
| statistics, data index, structure merge, types.h, virtual callers | 22,550 | 788 | 1.0–2.4 | 19,892 | 482 | 2.62 |
| end of the run | 23,338 | | | 20,374 | | |

(`bench` without `--profile`: the totals below. node: the solve and the second pass 2.05 + 2.57 s
→ 2.87 s together, the demand 145 → 37 ms; OpenTTD 318 + 373 ms → 436 ms.)

### What changed and what it bought

Every change keeps the export byte-identical (`scripts/export_diff.sh` on every x86-64 binary
of `small/` and `bin/`, OpenTTD, ninja, node and Godot; see "Determinism" for the reference),
and the class-flow changes were also compared on the solve's whole result (every assignment,
field class and counter, `evaluations` included) on sqlite, cpp, OpenTTD, node and Godot.

| Change | Where | What it bought (measured) |
| --- | --- | --- |
| Timeline with cores and resident memory per section (`bench --profile`), `unthread.trial`, `flow.*`, `rerun` phases, `report.py --callers` | fd-pipeline, fd-cli, scripts | the picture above |
| The second pass beside the class-flow solve: the functions with a demand run at once as if the flow gave them nothing, those the solve gives a class run again after it (`rerun.rs`, PIPELINE.md); `Sink::replace` may come several times | fd-pipeline | Godot: solve + second pass 6.15 → 4.20 s of wall time (317 of 15,324 functions run twice); node 4.63 → 2.87 s |
| The solve: a record's facts split into sources and sinks, one round of its local fixpoint when no local reads another, the parameters' pointee cells in dense arrays (CLASSES.md 14a); the same evaluations in the same order | fd-pipeline | node solve 2.05 → 1.65 s, Godot 2.6 → 2.3 s |
| Return demand's fixpoints over the forwarding edges only, unsorted (monotone: the order changes the number of passes, not the result); one computation of the callers instead of two | fd-pipeline | Godot 375 → 50–62 ms of serial time |
| `malloc_trim` after rebuilding a worker that processed a huge function; the analysis counters out of the per-function statistics the run keeps (776 → 496 bytes each) | fd-pipeline | Godot peak RSS 1.21–1.32 GB (second pass beside the solve) → 1.05–1.11 GB; main 1.25–1.30 GB in the same session |
| `Op`'s properties in one small array each; `Function::args` reads one byte (inline operand count or pool) instead of matching the shape | fd-ir | process CPU −4 %: sqlite 1.48–1.50 → 1.42–1.43 s, OpenTTD 17.3–17.6 → 16.6–16.8 s |
| `Cfg::compute` reads each block's successors once; the emitter's per-function table of shown operands and narrowed low parts; the flow evidence's locals by value in a dense table; one block lookup per operand in the condition blocks; no size check per instruction in `Uses::compute`; no string-run search outside the runs' span | fd-ir, fd-emit, fd-analysis, fd-structure, fd-data | sqlite process CPU 1.44–1.46 → 1.40–1.43 s |
| The structure merge beside the statistics, the data index and the virtual callers' lines; its record scans, sorts and list merges on the pool (results put together in record order); the type records freed beside the declarations' text | fd-pipeline, fd-analysis | Godot end of the run 0.84 → 0.47 s |
| The simplifier skips a common-subexpression run when every edit since the last one was a removal (`cse.rs`: such a run finds nothing) | fd-opt | 9 % of the runs on sqlite |
| The class model's C types built before the function phase (15 ms), not by the first worker while the others wait | fd-pipeline | |
| Determinism: a worker rebuilt after a huge function kept the second pass's inputs (below) | fd-pipeline | correctness |
| Unlifted instructions by mnemonic counted once per function (the second pass counted its functions again) | fd-pipeline | statistics |

### Measured before and after

Interleaved before / after runs (`bench --jobs 6`; sqlite best of 10 per run):

| Binary | total (s) | process CPU of the function phase (s) | peak RSS (MB) |
| --- | --- | --- | --- |
| `big/godot-win64.exe` | 23.24–23.64 → 19.72–19.88 | 103.6–104.6 → 100.6–101.8 | 1,250–1,296 → 1,052–1,110 |
| `big/node` | 15.09–15.42 → 12.52–12.82 | 65.7–66.9 → 62.8–64.6 | 1,084–1,091 → 1,074–1,126 |
| `big/openttd-msvc.exe` | 3.79–3.93 → 3.39–3.53 | 17.0–17.3 → 16.6–17.3 | 384–391 → 361–363 |
| `bin/sqlite-gcc-O2` | 0.314–0.324 → 0.273–0.283 | 1.47–1.50 → 1.40–1.42 | 89–101 → 91–105 |

The smaller binaries (`bench --repeat 5`, two alternating pairs, ms): `sqlite-gcc-O0` 258–261 →
220–225, `-O3` 424–434 → 376–380, `sqlite-clang-O2` 375–381 → 331–358, `sqlite-pe-O2.exe`
407–411 → 350, `lua-gcc-O2` 103–106 → 90–91, `lua-pe-O2.exe` 156–161 → 134–136, ninja 154–161 →
141–144, `minigzip-gcc-O2` 26–28 → 26–27; the `small/` binaries 3 to 8 ms either way
(`m-pe-O2.exe` 42–43 → 39–40). None is slower.

### Targets

| Target | Reached? |
| --- | --- |
| Godot total ≤ 17 s (stretch 14 s) | **No**: 19.7–19.9 s (23.2–23.6 before) |
| Godot peak RSS ≤ 1.15 GB | **Yes**: 1.05–1.11 GB |
| node ≤ 11.5 s | **No**: 12.5–12.8 s (15.1–15.4) |
| OpenTTD ≤ 3.2 s | **No**: 3.39–3.53 s (3.79–3.93) |
| `sqlite-gcc-O2` ≤ 0.30 s | **Yes**: 0.273–0.283 s |
| No binary slower than before | **Yes** |

What blocks the rest: the function phase runs at 5.9 to 6.0 cores busy and its CPU is flat (no
phase above 9 %; these changes took 3 to 4 % off it); most of the wall time won here came from the
serial sections (6.1 → 4.2 s around the solve on Godot, 0.84 → 0.47 s at the end, 0.38 → 0.06 s
of demand). What is left serial or under-used is the 2.2 s before the function phase (section 6,
item 2) and the solve's one core. The second pass (section 6, item 1) is the largest single
cost left.

### Measured and not kept

- Restarting the second pass after the expensive stages: the post-stack IR of Godot's functions
  with a demand is 183 MB (result demand, virtual call arguments) + 103 MB (kinds only), and the
  set is known only after the bottom-up pass (item 1 above).
- Skipping second texts equal to the first: 223 of the 15,676 runs on Godot (1.4 %).
- A change clock in the solve's local fixpoint (recompute a local only when a local or frame slot
  it reads changed): no measurable gain (`flow.rounds` 1,242 → 1,243 ms on node).
- Parallel rounds of the solve (every record of a round against the round before): the solve is
  not monotone everywhere (a field's owner moves with its base's class, a lower bound gives way
  to a derived class), so its result depends on the evaluation order; another order would give
  other, equally defensible classes and change the output. Not made.
- glibc's malloc tuned by environment (`MALLOC_TRIM_THRESHOLD_`, `MALLOC_MMAP_THRESHOLD_`): the
  same peak as `malloc_trim` after huge functions, but 2 to 4 % slower on OpenTTD (every large
  buffer mapped and unmapped); `malloc_trim` at the phase boundaries alone does not lower the
  peak (it is inside the passes).

### Determinism

Before these changes, exports were not deterministic: any two of five exports of Godot differed
in 3 to 9 function files and `types.h` (node: one function and `types.h` in one comparison).
`Worker::run` rebuilds a worker that processed a function of more than 100,000 IR instructions
before the next function, and the second pass sets that function's virtual call arguments and
class-flow values on the worker before calling `run`: the rebuild lost them, and the function was
processed again without them; which function a thread had processed before depends on
scheduling. `rebuild` keeps them now. The reference of the byte-identical comparisons was
therefore the earlier code with that fix alone (four lines, `fd-pipeline/src/worker.rs`): it is
deterministic (three Godot exports identical), and the exports after the changes are identical
to it on every binary listed above, `--jobs 1` and `--jobs 6` alike on Godot; on the 17 binaries
of `small/` and `bin/`, OpenTTD and ninja they are also identical to the earlier code itself.

## 8. What the un-threading fix and the readability packages cost (2026-11-25)

Between `2c3d285` (the code the Ghidra benchmark measured at `58d74b8`) and `6ce5878`, four
merges changed the output: the un-threading fix (redirects proven on the joint graph, the
lost-block check in every run), call arguments, the shape of the control flow (cleanup code
written once behind a label, loops with their step) and expressions and types (with the check of
byte arithmetic on pointers in every run). Measured together: release builds of both commits,
`bench --jobs 6 --json` through a 6 GB memory cap, the two builds alternating (before, after,
before, ...), six pairs on the two small binaries and three on the large ones, nothing else
running on the 6-core VM (load 1 to 5 from the runs themselves). Minima, the range in
parentheses; stage times are thread time summed over the workers (wall time per thread, so a
thread waiting for a core counts).

| Binary | total (s) | process CPU (s) | peak RSS (MB) | lift / optimize / analyze / types / data / structure / emit (thread s) | text written by `export` |
| --- | --- | --- | --- | --- | --- |
| `bin/sqlite-gcc-O2` | 0.324 (–0.365) → 0.356 (–0.402), +9.9 % | 1.62 → 1.80, +11.3 % | 86–92 → 84–86 | 0.093 / 0.352 / 0.370 / 0.137 / 0.016 / 0.206 / 0.391 → 0.097 / 0.401 / 0.410 / 0.147 / 0.023 / 0.240 / 0.435 (+12.8 % in all) | 11.4 → 10.2 MB |
| `bin/lua-gcc-O2` | 0.098 (–0.117) → 0.155 (–0.168), +58 % | 0.370 → 0.471, +27 % | 33–36 → 35–43 | 0.023 / 0.071 / 0.086 / 0.030 / 0.004 / 0.048 / 0.088 → 0.026 / 0.096 / 0.106 / 0.034 / 0.005 / 0.072 / 0.107 (+26 %) | 2.2 → 2.1 MB |
| `big/openttd-msvc.exe` | 3.74 (–3.92) → 3.90 (–3.91), +4.3 % | 18.8 → 19.4, +3.2 % | 361–367 → 363–368 | 1.33 / 3.53 / 4.77 / 1.73 / 0.20 / 1.30 / 4.71 → 1.35 / 3.57 / 4.81 / 1.73 / 0.24 / 1.48 / 5.04 (+3.5 %) | 178 → 174 MB |
| `big/node` | 13.66 (–13.92) → 14.56 (–14.79), +6.6 % | 69.0 → 74.4, +7.7 % | 1,057–1,091 → 1,087–1,111 | 4.24 / 13.59 / 16.35 / 6.30 / 0.68 / 6.58 / 17.77 → 4.36 / 14.81 / 17.63 / 6.44 / 0.83 / 7.41 / 19.37 (+8.2 %) | 649 → 614 MB |
| `big/godot-win64.exe` | 21.18 (–21.32) → 21.71 (–22.21), +2.5 % | 109.4 → 113.2, +3.5 % | 1,067–1,088 → 1,037–1,081 | 7.51 / 22.27 / 24.33 / 10.04 / 1.26 / 11.28 / 27.53 → 7.50 / 23.16 / 24.69 / 10.04 / 1.62 / 12.13 / 29.00 (+3.6 %) | 851 → 815 MB |

So the four merges together cost 2.5 to 10 % of the wall time and 3 to 11 % of the process CPU
on the four binaries the README's speed table names, and nothing measurable in memory; the text
they print is 2 to 10 % smaller. Structuring (the un-threading proof on the joint graph, the
shared exits) and emit (the printing rules, the always-on byte-pointer check) take most of it;
`data` rises by a fifth to a half of a small stage. On SQLite `optimize` and `analyze` rise too
(+14 % and +11 %), which the stage list of the merges does not explain; the second pass (return
and kind demand) went from 56 to 70 ms of wall time there.

**Lua is the exception**: +58 % of wall time (98 → 155 ms) for +27 % of CPU. Most of the
difference is the second pass, 16 → 59 ms of wall time (`bench --profile`: "class flow solve and
second pass" 72 ms at 2.5 cores busy, 248 texts redone where the code before redid 229): a few
functions redone late and one after another. Not investigated further here.
