# fd-pipeline: the whole-program driver

`fd-pipeline` loads an image, discovers its functions, runs every function through the
per-function pipeline bottom-up over the call graph and in parallel, and hands the results to a
sink in address order. It is the library behind `fast-decomp` ([CLI.md](CLI.md)). Code:
`crates/fd-pipeline/src/` (`session.rs` opening and queries, `schedule.rs` components and the
ready queue, `worker.rs` the per-function pipeline, `run.rs` the whole run, `sink.rs` outputs,
`names.rs` the name resolver, `stats.rs`, `text.rs` headers / disassembly / image summary,
`json.rs`, `sys.rs`).

```rust
let session = fd_pipeline::open(path, &Options { jobs: 6, ..Options::default() })?;
for f in session.functions() { println!("{} {} {}", f.entry, f.size, f.name); }
let id = session.select(Selector::Name("main"))?;
let mut worker = session.new_worker();
let out = session.decompile_one(id, &mut worker, &FuncOptions::default());   // out.text, out.state
let stats = session.run(&RunOptions::default(), &mut DirSink::new("out"))?;   // everything
println!("{}", stats.table());
```

## Opening

`open(path, &Options)` maps the file (`fd_image::Image::open`), builds a `rayon` pool of
`Options::jobs` threads (0: one per CPU), picks the ABI from the image (PE → `fd_x86::WIN64`, ELF →
`fd_x86::SYSV`) and the matching `fd_libdata::Library`, and runs `fd_discover::discover` on the
pool with the library's `is_noreturn` as the import predicate. `noreturn_symbol` is not passed:
it is name evidence for functions defined in the image, which discovery's own inference covers
without guessing. Errors (`Error`): `Load` (unsupported format, with what was found; malformed
headers; I/O), `Discover` (an architecture other than x86-64: Mach-O arm64 loads but is refused
here), `ThreadPool`. `load_image` loads without discovering (the `info` command).

`Session` gives `image()`, `program()`, `abi()`, `library()`, `names()`, `functions()` (id,
entry, size, instructions, name), `flags(id)`, `select(Selector::Name | Address)` (an exact
display name, or an address anywhere in the function's blocks; `SelectError::Ambiguous` lists the
candidates), `disassemble`, `ir_text(id, IrStage::{Lifted, Ssa, Optimized})`, `decompile_one`,
`run`.

## The per-function pipeline (`worker.rs`)

```
FuncGraph (Function::graph) → fd_x86::lift (ABI of the image, bytes by Va from the image)
  → fd_opt::optimize → [fd-analysis: summary published here] → Cfg, DomTree → fd_structure::structure
  → text: comment header + IR (fd-emit replaces the IR text when it lands)
```

A `Worker` owns every buffer of these stages: `FuncGraphBuilder`, `FuncGraph`, `LiftScratch`, the
working `Function` and two spares (verify mode), `OptScratch`, `Cfg`, `DomTree`, `Regions`,
`StructureScratch`, the IR verifier, the equivalence checker, the text buffer and the diagnostics
list. There is one worker per pool thread, reused for every function: in steady state a worker
allocates nothing per function except one table inside `fd_ir::print` (the IR printer builds its
named-set list per call; it goes away with `fd-emit`). Tested with a counting allocator
(`src/tests.rs`).

`FuncOutput { id, state, text, summary, diagnostics, stats }` borrows the worker. `State`: `Ok`,
`SizeCutoff`, `VerifyFailed`, `InternalError`. `FuncStats`: blocks, unresolved jumps, unknown
block ends and unproven tables of the graph, `LiftStats`, SSA and optimized IR sizes, structure
`Metrics`, summaries seen / missing / recursive, nanoseconds per `Stage` (`graph lift optimize
structure emit verify`).

The text is a C comment header (name and address; bytes, blocks, instructions, discovery source
and confidence, state; discovery flags; every call site with its target named, `(import)` for
import calls; tail calls; structure counters; diagnostics; `*/` inside names is broken as `* /`)
followed by the optimized IR in `fd_ir`'s text form. Provenance comments (`; @0x…`) are removed
unless `TextOptions::addresses` is set.

**Size cut-off.** `Options::max_function_insts` (default `None`: no stage needs one; every stage
is near-linear and discovery itself stops at 16 M instructions per function). A function above it
is not processed: state `size-cutoff`, a `size-cutoff` diagnostic with the count, and a header that
says so.

**Panics.** Each function runs inside `catch_unwind`. A panic becomes an `internal` diagnostic
`panic: <message>` at the function's entry, state `internal-error`, a header-only text; the
worker is rebuilt from scratch (its unlifted-instruction counts are carried over) and the run
continues. An invalid `FuncGraph` from discovery is also an internal error. Internal errors are
bugs: the corpus tests assert there are none.

## Scheduling (`schedule.rs`)

`Schedule::all(program)` (or `closure(program, roots)`: the roots and everything they reach)
groups the functions into the strongly connected components of `Program::callees` (calls and
tail calls; iterative Tarjan, so components are numbered callees first). Per component: its
members in address order, the number of distinct components it calls, the components that call
it. Import thunks and functions without callees are leaves. Building it for godot (138,419
functions) takes about 48 ms.

`execute(pool, work)` is a ready queue with dependency counters inside one `rayon::scope`: every
component without dependencies starts; each member of a started component is its own task
(`work(f, publish)`); a component is **released** when all of its members have published their
summary, and releasing decrements the counters of its callers, starting those that reach zero.
Two consequences:

- A function's callers wait only for its summary, not for its structuring and text: `publish` is
  called right after the summary is computed (today right after `optimize`), so the long text
  stages of a big function do not hold up the chain above it.
- The members of a cycle run in parallel. They see each other's summaries as unknown, so none
  waits for another; on sqlite the largest component has 64 members (expression code
  generation) and was the critical path while members ran one after the other (303 ms → 116 ms
  for the parallel phase on 6 threads).

`publish` stores into a write-once cell (`OnceLock<Summary>` per function); the `AcqRel`
counters order those writes before the reads of the functions they make ready. `FuncStats` counts
per function the callees outside its component whose summary was there (`summaries_seen`), those
missing (always 0: the tests check it) and callees in its own component (`recursive_callees`).

`Summary` carries nothing yet. `Work::SummaryOnly` (what callees of a selection get) therefore
runs no stage today; when `fd-analysis` lands it runs lift, optimize and analysis.

**Determinism.** A function's result depends only on the function and on the summaries of its
callees outside its component, which are complete when it starts and unknown inside it. So the
text, the states and every counter are the same for any thread count; only times differ. Tests:
the whole output compared for 1, 2 and 6 threads on the fixture (`-O0`, `-O2`), on
`sqlite-gcc-O2`, `sqlite-pe-O2.exe`, `m-pe-O2.exe` (`tests/corpus.rs`), and the export files
byte for byte (`fd-cli/tests/cli.rs`).

`decompile_one(id)` builds the closure schedule of `id` and runs it on the calling thread:
callees summary-only, `id` in full. Its text is the text a whole run gives (tested for every
function of the fixture).

## Runs and sinks (`run.rs`, `sink.rs`)

`run(&RunOptions { func: FuncOptions { verify, text }, select }, &mut dyn Sink)`. `select` limits
the text to some functions (their callees are processed summary-only). Each pool thread has a slot
(its worker, its diagnostics, its busy time) behind an uncontended mutex indexed by
`rayon::current_thread_index` (no stage uses rayon, so a thread never starts a second function
while holding its slot). A finished function's text goes straight to the sink; its state and
stats go to a preallocated per-function cell. After the pool is done, the records are summed in
address order, diagnostics are sorted by function (stable: one function's diagnostics keep their
order) and the sink's `finish` gets every function in address order.

`Sink`: `start(session, functions, workers)`, `function(worker, entry, text)` (concurrent, any
order), `finish(session, entries, diagnostics) -> bytes`.

- `DirSink`: `functions/<entry >> 16, hex>/<entry hex>_<name>.c` (name characters outside
  `[A-Za-z0-9_.-]` become `_`, at most 96 kept). A bucket is 64 KiB of address space: godot's
  138,419 functions land in 1,366 directories of at most 1,656 files, node's 104,144 in 649 of at
  most 2,486. Workers write their files directly. `finish` writes `index.tsv` (`address size name
  state file`) and `diagnostics.tsv` (`function address severity code message`: discovery's
  diagnostics first with function `-`, then the run's by function; tabs and newlines in messages
  become spaces).
- `FileSink`: one `.c` file, functions in address order. Each worker appends to its own spool file
  (`<file>.spool<N>`, 1 MiB buffered); the sink records (worker, offset, length) per function, and
  `finish` copies the texts in address order into the file and deletes the spools. Memory is
  bounded whatever the output size (godot: 1.66 GB written, peak RSS 690 MB, the same as the
  directory export). A bounded reorder buffer was not chosen: bottom-up completion order is far
  from address order (`main`-like roots finish last), so any small buffer would stall the
  workers.
- `NullSink` (benchmarks: counts bytes), `MemorySink` (tests and small programs).

## Verify mode

`FuncOptions::verify = Some(VerifyOptions { equiv_runs, step_limit })` runs, per function:
`fd_ir` verifier after lifting; SSA construction alone on a copy of the lifted function, then
the verifier (so the checked pipeline is the real `optimize`); the verifier after `optimize`;
`fd_opt::equiv` (V3) between the lifted and the optimized function on `equiv_runs` states (seed:
the entry address, stack pointer excluded from scribbling, `step_limit` 4,000 by default);
`verify_regions` on the region tree. A failure is an `internal` diagnostic `verify(<stage>):
<first violation>` and the state `verify-failed`; after a verifier failure the function stops
(later stages would run on ill-formed IR). `check_ast` joins when `fd-emit` lands. The output of
a verified run is byte-identical to a plain one (tested).

## Names (`names.rs`)

`Names` borrows the image and the program and caches nothing. `function(id)`: the symbol or export
name at the entry (raw, no demangling yet), else the import a thunk forwards to, else
`sub_<hex>`; `FuncName` and `ImportName` implement `Display` without allocating (`ordinal_<n>`
for a PE import by ordinal). `import_at(site)` (calls and jumps through import slots or to stubs,
`Program::import_at`), `import_slot(va)`, `data(va)` (an object symbol at exactly `va`),
`string_literal(va)`: bytes from `va` up to the first NUL, in a readable non-writable mapping, 4
to 4,096 bytes, printable ASCII (tab, newline, carriage return allowed) or UTF-8 above ASCII
without control characters. It will implement `fd-emit`'s `Names` trait.

## Statistics (`stats.rs`)

`RunStats` is one struct, printed by `table()` and `json(file)`: functions per state; code bytes,
blocks, machine instructions (exact / intrinsic / unknown); IR sizes lifted / SSA / optimized;
wall time of load, discover, schedule, the function phase and finish; thread time per stage
summed over workers, and the **driver** time (thread time of the function tasks outside the
stages: panic guard, publishing, the sink call, the ready queue); the critical path (the longest
call-graph chain of components, each weighing its slowest member: about the least time the
function phase can take); process CPU time of the function phase; functions/s and machine
instructions/s of the function phase; peak RSS; output bytes; and the counters of what was not
understood: unlifted instructions by mnemonic, unresolved indirect jumps, unknown block ends,
unproven jump tables, gotos and labels (`Metrics`), internal errors, verify failures, missing
summaries.

Measured (`fast-decomp bench --jobs 6`, shared 6-core VM; full table in [STATUS.md](STATUS.md)):
the driver is 0.2–0.5 % of the thread time (sqlite 1.5 ms of 750 ms, godot 360 ms of 81 s).
sqlite-gcc-O2: whole pipeline 0.15–0.2 s, export 0.2 s; godot: 12–15 s, peak RSS 0.7 GB; node:
6–8 s, 0.5 GB.

## How a new stage plugs in

1. Add its scratch to `Worker` (created in `Worker::new`, reused: `clear()`, never `new` per
   function) and its call in `Worker::process` at its place in the order above; time it with
   `self.lap(&mut clock, Stage::X)` (add the variant to `Stage`).
2. Copy what it does not understand into `self.diagnostics` and its counters into `FuncStats`
   and `RunStats::add_function` (both tables print them).
3. Under `verify`, run its checker right after it and report with `verify(<stage>): …`.
4. If its result feeds callers, compute it before `publish(summary)`, extend `Summary`, and run it
   in `Work::SummaryOnly` as well; read callee summaries through `Callees` (components other than
   the function's own only).

## Limits

- The text is IR until `fd-emit` is integrated; summaries are empty until `fd-analysis`.
- `decompile_one` processes callees on the calling thread (free today; with real summaries a
  single function of a large program will cost its callee closure).
- Process CPU time sums `/proc/self/task/*/schedstat` of live threads; elsewhere than Linux CPU
  time and peak RSS are reported as unknown.
- Spool files of `FileSink` need as much free disk as the output.
