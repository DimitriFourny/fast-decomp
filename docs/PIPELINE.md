# fd-pipeline: the whole-program driver

`fd-pipeline` loads an image, discovers its functions, runs every function through the
per-function pipeline bottom-up over the call graph and in parallel, and hands the results to a
sink in address order. It is the library behind `fast-decomp` ([CLI.md](CLI.md)). Code:
`crates/fd-pipeline/src/` (`session.rs` opening and queries, `schedule.rs` components and the
ready queue, `worker.rs` the per-function pipeline, `run.rs` the whole run, `sink.rs` outputs,
`names.rs` the name resolver, `cnames.rs` the emitter's C names, `context.rs` the analysis
context, `stats.rs`, `text.rs` headers / disassembly / image summary, `json.rs`, `sys.rs`).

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
candidates), `disassemble`, `ir_text(id, IrStage::{Lifted, Ssa, Optimized, Analyzed})`,
`decompile_one`, `run`.

Opening also gathers, once, what the analysis is told about the image (`context.rs`,
`fd_analysis::Context`): the stack-protector canary sources (System V: `fs:0x28`; PE: the load
configuration's `security_cookie()`; symbols `__security_cookie` and `__stack_chk_guard` as
globals, `.refptr.__stack_chk_guard` as a pointer to one) and the check functions (functions and
import stubs named `__stack_chk_fail`, `__stack_chk_fail_local`, `__security_check_cookie`,
`__report_gsfailure`); the escape rule is the default (whole frame).

## The per-function pipeline (`worker.rs`)

```
FuncGraph (Function::graph) → fd_x86::lift (ABI of the image, bytes by Va from the image)
  → fd_opt::optimize → [summary published here] → fd_analysis::analyze (stack frame, re-simplification)
  → Cfg, DomTree → fd_structure::structure → text: comment header + fd_emit::emit (C)
```

`analyze` runs with the session's context; its `FrameInfo` holds instruction ids, so the function
is not compacted after it (STACK.md section 1). Its `unproven-stack` warnings join the function's
diagnostics. The summary is still the empty one and is published right after `optimize`, as
before; the interface stage of `fd-analysis` will compute it.

A `Worker` owns every buffer of these stages: `FuncGraphBuilder`, `FuncGraph`, `LiftScratch`, the
working `Function` and two spares (verify mode), `OptScratch`, `AnalysisScratch` and its `Facts`,
`Cfg`, `DomTree`, `Regions`, `StructureScratch`, `EmitScratch`, the IR verifier, the three
equivalence checkers (`fd_opt::equiv`, `fd_analysis::check::FrameChecker`, `fd_emit::AstChecker`),
the mnemonics of the function's unknown effects, the text buffer and the diagnostics list. There is
one worker per pool thread, reused for every function. In steady state a worker allocates nothing
per function on the fixture (asserted: 0 allocations); on the corpus, a second pass over all
functions allocates 94 times for 1,646 functions on `sqlite-gcc-O2`, 193 for 2,188 on
`sqlite-pe-O2.exe`, 74 for 561 on `m-pe-O2.exe`, nearly all in `Function::graph` of
`fd-discover` (85, 191, 72), the rest in `fd-opt` (8 on sqlite-gcc), `fd-analysis` (1) and
`fd-emit` (1). Tested with a counting allocator (`src/tests.rs`; the corpus test asserts at most
one per function).

`FuncOutput { id, state, text, summary, diagnostics, stats }` borrows the worker. `State`: `Ok`,
`SizeCutoff`, `VerifyFailed`, `InternalError`. `FuncStats`: blocks, unresolved jumps, unknown
block ends and unproven tables of the graph, `LiftStats`, SSA, optimized and analyzed IR sizes, the
stack premises used, structure
`Metrics`, summaries seen / missing / recursive, nanoseconds per `Stage` (`graph lift optimize
analyze structure emit verify`).

The text is a C comment header (name and address; bytes, blocks, instructions, discovery source
and confidence, state; discovery flags; every call site with its target named, `(import)` for
import calls; tail calls; structure counters; the premises the stack analysis relied on, from
`FrameInfo::premises`: `P4/P8(a) calls keep the frame`, `P8(b) saved-register slots are
private`, `P8(c) escape floor`, `P9 stack protector removed`; diagnostics; `*/` inside names is
broken as `* /`) followed by the function in C from `fd_emit::emit` ([EMIT.md](EMIT.md)). The
presentation is the raw one: `fd_emit::Facts` carries only the size (no analysis facts yet),
snapshots show every register that may carry something. `TextOptions::addresses` maps to
`EmitOptions::addr_comments` (`// 0x…` after each statement).

**Size cut-off.** `Options::max_function_insts` (default `None`: no stage needs one; every stage
is near-linear and discovery itself stops at 16 M instructions per function). A function above it
is not processed: state `size-cutoff`, a `size-cutoff` diagnostic with the count, and a header that
says so.

### C names (`cnames.rs`)

`EmitNames` implements `fd_emit::Names` for one function on top of [`Names`](#names-namesrs):
`function_name` (the function starting at the address), `import_name` (an import slot or stub),
`import_at` (a call or jump site), `data_name` (an object symbol), `string_literal` (as `Names`,
but not in an executable mapping nor at a function entry), `address_kind` (`Code` for an unnamed
function entry, nothing else: an arbitrary constant inside a data section is not claimed to be an
address), `mnemonic` (the iced formatter's mnemonic of the instruction at the address, prefixes
included, collected per function for its `Unknown` instructions; one formatter per thread).

Every name returned is a C identifier the emitter cannot mistake for one of its own:

1. no name, `sub_<hex>` (no symbol), an import by ordinal only: `None`, and the emitter prints its
   own form;
2. an identifier that is not reserved: the name itself (C++ mangled names are identifiers);
3. otherwise the name is rewritten: each character outside `[A-Za-z0-9_]` becomes `_`
   (`yy_reduce.isra.0` → `yy_reduce_isra_0`, `main.cold` → `main_cold`, `memcpy@plt` →
   `memcpy_plt`), a leading digit gets a `_` in front, a reserved result gets a trailing `_`
   (`v1` → `v1_`, `rdi` → `rdi_`, `int` → `int_`); when that spelling is the name of another
   symbol of the image or of an earlier rewrite (raw names in byte order), `_2`, `_3`, … is
   appended. Reserved: C keywords and the dialect's type names (`uint64_t`, `v128_t`, `fn_t`,
   `INT64_MIN`, …); the emitter's locals, inputs and frame objects (`v<n>`, `a<n>`, register
   names, `local_*`, `stack_arg_*`, `shadow_*`, `ret_addr`); its address forms (`sub_<hex>`,
   `g_<hex>`); the prelude's markers and helpers (`__unknown`, `__trap`, `__undef*`,
   `__clobbered_*`, `fd_*`, `FD_*`, `sext`, `u128`, `as_f64`, `v_*`, `f32_*`, `f64_*`, and the
   helper families `shl32`, `clz_w`, `mulhi_s64`, … of EMIT.md section 2).

The rewrites are computed once per session, on first use (`Session::spellings`: every function,
import and data symbol name; a hash set of the names kept as they are detects collisions); a
lookup of a name that needs none is a scan of its bytes. Names of the C library (`floor`,
`memcpy`) are kept: they are what the code calls.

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
  `[A-Za-z0-9_.-]` become `_`, at most 96 kept), and `fd_prelude.h` (`fd_emit::PRELUDE`) at the
  root. A bucket is 64 KiB of address space: godot's
  138,419 functions land in 1,366 directories of at most 1,656 files, node's 104,144 in 649 of at
  most 2,486. Workers write their files directly. `finish` writes `index.tsv` (`address size name
  state file`) and `diagnostics.tsv` (`function address severity code message`: discovery's
  diagnostics first with function `-`, then the run's by function; tabs and newlines in messages
  become spaces).
- `FileSink`: one `.c` file, functions in address order, after a comment line and
  `#include "fd_prelude.h"`; the prelude is written next to the file. Each worker appends to its own spool file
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
the entry address, stack pointer excluded from scribbling, `step_limit` 4,000 by default); the
verifier after `analyze`; `fd_analysis::check::FrameChecker` (V3 of the stack stage, STACK.md
section 9) between the function before and after `analyze`, on `equiv_runs` states with the
session's canary facts and the whole-frame rule (`verify(stack)`); `verify_regions` on the region
tree; `fd_emit::AstChecker` (AST against IR, EMIT.md section 7) on `equiv_runs` seeds `entry,
entry + 1, …` (odd seeds scribble), run before the header is written so that the header shows
its result (`verify(emit)`). A failure is an `internal` diagnostic `verify(<stage>): <first
violation>` and the state `verify-failed`; after a verifier failure the function stops (later
stages would run on ill-formed IR). The output of a verified run is byte-identical to a plain one
(tested).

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

Measured (`fast-decomp bench --jobs 6`, shared 6-core VM under load from other agents, so upper
bounds; full table in [STATUS.md](STATUS.md)): the driver is 0.1–0.4 % of the thread time.
sqlite-gcc-O2: export 0.27 s on a quiet machine (0.5–0.76 s while loaded, 12.3 MB of C); godot:
bench 17 s total (functions phase 14.8 s, thread time optimize 32.5 s, analyze 17.7 s, emit
24.3 s), peak RSS 0.79 GB, 862 MB of C (the IR text was 1.66 GB); export 15.5 s as a directory,
18.0 s as one file; node: functions phase 8.6 s, 627 MB of C, peak RSS 0.61 GB.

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

- The C text is the raw presentation (no parameters, results or call arguments from analysis);
  summaries are empty until the interface stage of `fd-analysis`.
- A sanitised name (`foo_cold`) is distinct from every other name of the image, but names are
  not checked against the C library's (a static binary's own `floor` prints as `floor`).
- `decompile_one` processes callees on the calling thread (free today; with real summaries a
  single function of a large program will cost its callee closure).
- Process CPU time sums `/proc/self/task/*/schedstat` of live threads; elsewhere than Linux CPU
  time and peak RSS are reported as unknown.
- Spool files of `FileSink` need as much free disk as the output.
