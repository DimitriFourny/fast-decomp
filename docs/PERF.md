# Performance: where the time goes

What `fast-decomp` spends its time and memory on, how to measure it, and what this package changed.
The numbers are from the shared 6-core development VM (another agent was building and fuzzing during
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
| data, structure | `data`; `structure.cfg`, `structure`, `structure.metrics` |
| emit | `text.header`, `text.interface`, `text.declarations`, `text.facts`, `emit` (`emit.classify`, `.coalesce`, `.build`, `.finish`, `.print`) |
| verify | `verify.ir`, `verify.ssa`, `verify.equiv`, `verify.stack`, `verify.interface`, `verify.ast` |
| run | `run.demand`, `run.index`, `run.unify`, `run.finish`; discovery's phases (`discover.*`, wall time of the driving thread) |

`--profile` also prints the resident memory (anonymous and file-backed) at points of the run.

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
```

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
  `fd-opt`, outside this package. The re-simplification after the stack stage is 5.5 % on Godot and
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

### big/godot-win64.exe (`tools/heavy -m 6G`)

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

Wall ms of the top-level phases for 1, 2, 4 and 6 threads, after this package (`bench --json`; sqlite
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

Godot's 4- and 6-thread rows ran while another agent's fuzz test took 2.7 cores; its 1- and 2-thread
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

Process CPU time of the function phase, interleaved runs `main` + timers / this package (`bench`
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

**The tree check on every function** (verify-fix package, PIPELINE.md "The tree check"):
`structure.check` 19–21 ms of thread time on `sqlite-gcc-O2` (1.2–1.3 %), 1.10 s on Godot
(1.1 %); allocation-free (`VerifyScratch`). The emitter's inlining rule now walks the operands a
statement prints (`for_each_operand_read`): `emit.classify` 84–87 → 92–96 ms on `sqlite-gcc-O2`.
Process CPU of the function phase, interleaved runs before / after: `sqlite-gcc-O2` 1.51–1.61 /
1.56–1.69 s (`bench --repeat 3`, noisy), Godot 102.4–106.0 / 104.6–107.4 s.

## 5. Targets

| Target | Reached? |
| --- | --- |
| Godot function phase under 10 s, total under 12 s (6 jobs, quiet) | **No.** About 14 s and 16 s (quiet before: 14.6 s and 16.6 s; this package saves about 3.5 % of the CPU time and some wall time in the second pass) |
| Godot peak RSS under 1.1 GB | **Yes:** 0.96–1.06 GB (1.25–1.34 GB before) |
| OpenTTD and sqlite-gcc-O2 at least 20 % faster in the function phase | **No.** OpenTTD −3.5 % CPU (−5 to −10 % wall under load), sqlite unchanged |
| Discovery on Godot under 1.0 s | **No.** 1.12–1.19 s quiet, unchanged |
| A checked run 3× faster | **Yes:** 5.5× on Godot's sample, 5.4× on sqlite-gcc-O2 |

Why not: the profile is flat (section 2). A fifth of the function phase is the simplifier (`fd-opt`, not
this package); another tenth to a sixth is the second pass, which repeats everything for presentation
facts; what remains is spread over some forty passes of 1 to 8 % each, most of them already linear and
allocation-free. The duplicated work this package found and removed (call-site classification, address
lookups, two control-flow graphs, the header's classifications) was 5 to 6 % of the thread time.

## 5a. The class flow (classflow package)

What the class flow (CLASSES.md section 14a) costs on Godot (merged `main` against the package,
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

In order of expected gain:

1. **The second pass.** Reprocess from the interface stage instead of from lifting: for kind demand
   nothing before the type stage changes and for return demand nothing before the interface stage.
   Needs the post-stack IR of the functions whose demand may change, kept compactly (only candidates:
   those with a `likely` value result or an undecided kind), or an earlier, cheaper decision of who is
   a candidate. Worth up to 8 % on Godot.
2. **Seeded re-simplification after the stack stage** (`fd-opt`): seed the worklist with what the stage
   changed (the simplifier's own `lost_use`/`touch` notices) instead of every instruction, run the
   phases once. Up to 3 to 4 % on Godot. The exits-only case alone is 0.4 to 2 %.
3. **CSE runs** (`fd-opt`): 2.7 full walks per simplifier call; most of the last ones find nothing.
4. **The emitter's snapshot questions**: `entry_shown` and `low_arg` look up the call's facts per
   operand and are asked by classify, coalesce and build: one table per function would save about 1 %.
5. **Build profile**: `bench-max` (fat LTO, one codegen unit) is about 5 % faster than `release` on
   sqlite (1.19–1.22 s against 1.23–1.29 s process CPU); it costs every agent's build time.
6. **Discovery's sequential parts** (seeding, building the `Program`, the merges between rounds:
   about 0.25 s on Godot) are what keeps it above 1 s.
