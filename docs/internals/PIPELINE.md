# fd-pipeline: the whole-program driver

`fd-pipeline` loads an image, discovers its functions, runs every function through the
per-function pipeline bottom-up over the call graph and in parallel, and hands the results to a
sink in address order. It is the library behind `fast-decomp` ([CLI.md](../reference/CLI.md)). Code:
`crates/fd-pipeline/src/` (`session.rs` opening and queries, `schedule.rs` components and the
ready queue, `worker.rs` the per-function pipeline, `run.rs` the whole run, `sink.rs` outputs,
`names.rs` the name resolver and the session's name table, `cnames.rs` the emitter's C names,
`classes.rs` the class model's names, header lines, files and reports ([CLASSES.md](CLASSES.md)),
`resident.rs` and `invalidate.rs` the resident session ([SERVE.md](../reference/SERVE.md)), `annotate.rs` the
validation of `annotate`,
`strnames.rs` names and source files from reporter calls and registration tables ([NAMES.md](NAMES.md)
sections 5 and 6),
`debuginfo.rs` finding the PDB or DWARF, `context.rs` the analysis context, `stats.rs`, `text.rs`
headers / disassembly / image summary, `json.rs`, `sys.rs`).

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
here), `ThreadPool`, `Debug` (the PDB `Options::pdb` names cannot be used: missing, not a PDB, not
the image's GUID and age). `load_image` loads without discovering (the `info` command);
`Session::open_image` discovers an image already loaded, looking for its PDB in a directory.

Opening reads the debug information first (`debuginfo.rs`, [NAMES.md](NAMES.md) section 4): the
PDB of a PE (`Options::pdb`, else the CodeView record's path, else its file name next to the
image; a mismatch is an error for `Options::pdb` and a message in `debug_messages()` otherwise),
the DWARF of an ELF; `Options::no_debug` skips it.

`Session` gives `image()`, `program()`, `abi()`, `library()`, `names()`, `functions()` (id,
entry, size, instructions, name), `flags(id)`, `select(Selector::Name | Address)` (a name in any
form: raw, demangled, short or C identifier, or an address anywhere in the function's blocks;
`SelectError::Ambiguous` lists the candidates), `disassemble`, `ir_text(id,
IrStage::{Lifted, Ssa, Optimized, Analyzed})`, `decompile_one`, `run`; and from the debug
information `debug_info()`, `debug_file()`, `debug_messages()`, `debug_function(id)` (parameters
in declaration order with type text and class, return type, `...`) and `param_name(id, index)`;
and `class_index()`, the class model ([CLASSES.md](CLASSES.md)): built on first use from the
view, the data statics' vtables, the program and the image, on the session's pool (`classes_time`
records its wall time); and `string_names()`, what the reporter calls and registration tables say
(`fd_names::strnames::StringNames`, NAMES.md section 5): built on first use from the view, the
statics' string runs and the program, beside the class model (`strnames_time`).

After discovery, opening recognises statically linked library functions by their code
([LIBID.md](LIBID.md), `libsig.rs`, `Options::libsig`): it reads the toolset the image names,
finds the signature files that apply (none for another family: nothing is computed), signs the
functions of the lengths they have and matches them (`Session::libsig`, `library_name`). The
name table takes the names after the debug information's (source `library`), the call facts
the prototypes `fd-libdata` declares for them (`ImportSpecs::recognised`): never the function's
own prototype; their C types go to the type stage at its direct calls when they agree with the
function's summary (`recognised_agrees`).

Opening also gathers, once, what the analysis is told about the image (`context.rs`,
`fd_analysis::Context`): the stack-protector canary sources (System V: `fs:0x28`; PE: the load
configuration's `security_cookie()`; symbols `__security_cookie` and `__stack_chk_guard` as
globals, `.refptr.__stack_chk_guard` as a pointer to one) and the check functions (functions and
import stubs named `__stack_chk_fail`, `__stack_chk_fail_local`, `__security_check_cookie`,
`__report_gsfailure`, and a function whose first instruction is `cmp rcx, [SecurityCookie]`: MSVC's
statically linked `__security_check_cookie`, which also gets the helper's call effect in the
resolver); the escape rule is the default (whole frame). The functions discovery marks
`Thunk::JumpRax` go to the lifter as `LiftOptions::through_rax` (calls of them are calls through
`rax`, MSVC.md).

**The project** ([PROJECT.md](../reference/PROJECT.md), `project.rs`). `Options::project_dir` (or an already
read `Options::project`) names a project; `open` reads it (`fd_project::Project::load`, with the
image's ABI), checks the image's size and quick hash against it (another binary is
`Error::Project` unless `Options::project_force`) and binds it to the program (`Bound`: the
records by function, global and instruction, the signatures placed on the ABI, the fingerprints
checked, the `sig` tags). The name table takes its names first (`NameTable::add_user`).
`Session::set_project` rebinds a changed project and forgets the name table and the class types:
what a long-lived process needs (PROJECT.md section 13).

## The per-function pipeline (`worker.rs`)

```
FuncGraph (Function::graph) → fd_x86::lift (ABI of the image, bytes by Va, the call resolver)
  → fd_opt::optimize_with (the image's read-only bytes as ConstMemory, premise P5)
  → fd_analysis::analyze (dead cycles, stack frame, interface, re-simplifications)
  → fd_analysis::analyze_types_stage (TYPES.md; `Options::no_types` skips it)
  → [summary published here] → data scan (fd_data::scan_function)
  → fd_opt::unthread_structured (CFG rewrites that undo jump threading, OPT.md section 5; it
    structures, so Cfg, DomTree and the region tree come out of it) [Options::no_unthread: plain
    Cfg, DomTree → fd_structure::structure]
  → fd_structure::verify_regions_with on every tree (below: "The tree check")
  → text: comment header (with the signature line, strings, globals, vtable slots)
    + the structures the function uses + fd_emit::emit (C, with the interface's and the type
    stage's Facts)
```

**Classes** ([CLASSES.md](CLASSES.md), `classes.rs`). The class model exists before the function
phase (a run builds it after the data statics, beside the name table, which names the functions
only vtables know with it), so a function's header shows its roles: its slots by owner (` * class:
Control (slot 35, overrides Node::vf35; also inherited by 313 classes)`), its thunk role, its
constructor and destructor candidacies (` * destructor of Label (deleting) [likely: installs, slot,
frees]`), folded code (` * class: one body in the slots of unrelated classes …`); at most 4. These
replace the data stage's ` * known as (from vtables, not a symbol)` and ` * installs the vtable
of` lines.

**Classes in the text** (CLASSES.md part 2, `classtypes.rs`, `classdecl.rs`, `vcalls.rs`). The
session's `ClassTypes` (built after the class model: C names, vtable types and their slot names,
overlays, and each function's `this` class) gives the type stage `TypeContext::this_class` and
the class model (`ClassFacts`), the facts their class layouts' vtable pointers, virtual calls and
`this` casts, and the end of the run the class section of `types.h`. Each function's virtual call
sites (`FuncOutput::vcalls`) are indexed after the bottom-up pass (`Session::vcall_index`): a
site whose printed arguments differ from its implementations' parameters puts its function into
the second pass (with `Worker::virtual_args`), and after the data files the sink adds each
method's virtual callers to its header (`Sink::annotate`).

**The project's facts** (`project.rs`, `facts.rs`). After the type stage the worker decides
which structure views are the project's (`Worker::anchor`, phase `types.project`: the function's
own anchors, its callees' published ones from `Callees::anchors` (only callees outside its
call-graph component), the `sig` tags, merges that fit, pointer members) and publishes its anchored
tags beside its summary. The emitter's facts get the project's signature, parameter names and
types, structure members, frame names, line comments and enums (`facts::UserCtx`); after the text
the header gets the ` * asserted (project): …` and ` * project: …` lines (what could not apply).
After the structure merge a run over every function prints again, with `Worker::user_tags`, the
functions whose views belong to a component some text printed as a project structure but whose
own text did not (`run::project_reruns`, `Session::project_pass`, the second pass's demand and
flow values reproduced; `RunStats::project_reruns`), and `types.h` begins with the project's types
(`project::user_declarations`).

**Data** ([DATA.md](DATA.md), `data.rs`). A run (and `decompile_one`, `ir_text`) builds the
image's `fd_data::View` and, once per session, its `Statics` (string runs, vtable runs) before
the function phase and hands the worker a `DataCtx`. The simplifier folds loads through
`Constants` (the view's `read_constant`, recording what it read for `--verify`); after the
analysis the worker scans the final IR for the addresses it uses (stage `data`); the header gets
`strings:` / `globals:` (at most 16 each) and `vtable slots:` lines; the emitter's names come
from the view, the statics and those uses. `FuncOutput::data_uses` carries the uses to the run.

**The call resolver** (`resolver.rs`, INTERFACE.md section 4) answers the lifter
(`fd_x86::CallResolver`) and the interface stage (`fd_analysis::interface::CalleeFacts`) from one
table: the session's `ImportSpecs` (every import's prototype placed on the ABI, built at open: a
call of an import with an identity-bound prototype reads its parameters' registers, writes its
result register, clobbers the rest; runtime helpers by name) and, per function, the read lists of
its direct callees whose summary is published and which are outside its own call-graph component
(`ResolverBuffers::prepare`, before lifting, into the worker's buffers). The registers the lifted
function may write (`written_registers`) go to the interface stage too.

`analyze` runs in two halves (`analyze_stack_stage`, `analyze_interface_stage`) with the
session's context (`context.rs`: canary sources and check functions) and the interface context
(resolver, string literals, the function's own prototype by its global symbol name, discovery's
`noreturn`, the written registers, the return demand of the second pass). Its `FrameInfo` holds
instruction ids, so the function is not compacted after it (STACK.md section 1). The summary is
published right after it: callers wait for their callees' lift, optimize and analysis (not for
their structuring and text). `Work::SummaryOnly` (callees of a selection) runs exactly that and
stops.

**Unthread.** In front of structuring, `fd_opt::unthread_structured` merges duplicated tests,
sends threaded edges back to their test and copies small joins that a `goto` crosses, each phase
kept only when the tree gets fewer C gotos (OPT.md section 5). Its time is counted in the
`structure` stage (it structures the function once more per phase it tries). The rewrites add
and remove instructions but renumber none, so the analysis' facts stay valid; a block copy gets
the facts of its original (`FactBuffers::fill` duplicates the call and value facts through
`UnthreadScratch::copies`, in the order of the copies, so that a copy of a copy gets its first
copy's facts: before, such a block's calls printed their raw snapshot, every argument register,
and the values those read kept their variables: on a stripped `sqlite-gcc-O2`, 816 `/*out reg*/`
arguments became 281 and 2,598 `__clobbered_` reads 630). `FuncStats::unthread` and the `unthread_*` counters of `RunStats`
say what it did. `Options::no_unthread` (`--no-unthread`) skips it.

**The tree check.** Every region tree is checked by `fd_structure::verify_regions_with`
(STRUCTURE.md section 3) before the text is printed from it, in every run, not only under
`--verify` (phase `structure.check`; the worker's `VerifyScratch`, nothing allocated): a tree
that does not represent the function's CFG would print control flow the code does not have. A
tree that fails is never printed. The function becomes an internal error (state
`internal-error`, counted and listed like any; its summary, uses, types and data uses still go
to the run: the analysis is sound) with the check's message, which names the check and the
blocks' addresses (`structure: the region tree failed its check: WrongTarget: the transfer leads
to another block than the edge's target; at if n12 (b4 @0x401a2c); edge e17 b6 @0x401a40 ->
b9 @0x401a80, reaches b7 @0x401a52; ...`), and then:

- when un-threading changed the function, the worker processes it once more (`Worker::run`:
  the same IR up to there, the same summary, published once) and structures it without
  un-threading; the message ends `structured again without un-threading`;
- otherwise, or when that tree fails too, the function is structured flat (`Options {
  max_blocks: 0 }`: the blocks in reverse postorder, every jump a `goto`), the form every
  consumer handles; the message ends `printed flat instead: the blocks in order, every jump a
  goto`. If even the flat tree failed its check the text is the header alone.

The tree is checked against the IR it is built from, so it cannot see a rewrite of that IR
that lost a path. Before it, when un-threading changed the function, the worker checks that
the entry still reaches every block it reached before the pass
(`UnthreadScratch::lost_block`): a block it no longer reaches would print under `// not
reached from the entry:` while the code reaches it, and the paths that reached it go
somewhere else. Such a function is an internal error (`unthread: the entry no longer reaches
block b17 @0x6a259; structured again without un-threading`) processed again without
un-threading, as above. Not flat: the flat text of the rewritten IR states the same wrong
paths; the IR before the pass is the one the other checks vouch for. With the fix of
OPT.md section 5 (conditions 8 and 9) it has not fired on the corpus; before it, it would
have for every function an export printed with the comment (`sqlite3SubqueryColumnTypes`
on `sqlite-gcc-O2`, 8 functions of Godot, 23 of bun: the table in OPT.md section 5). No
analysed IR of the corpus has an unreachable block (SSA construction and every
re-simplification remove them), so in the pipeline the comment has no legitimate use left;
the emitter still prints it for IR handed to it directly.

Measured (`bench --profile`, 6 threads): `structure.check` is 1.2 to 1.3 % of the function
phase's thread time on `sqlite-gcc-O2` (19 to 21 ms) and 1.1 % on Godot (1.10 s of about 100 s);
process CPU of Godot's function phase, three interleaved runs each, 102.4 to 106.0 s before and
104.6 to 107.4 s with it.
Tests (`src/tests.rs`) inject an empty tree: every fixture function prints flat and passes the
AST check of `--verify`; on `sqlite-gcc-O2`, every function un-threading changed prints exactly
its `--no-unthread` text, every other function its usual one.

**Text.** The header gains the interface: a signature line with the parameters and result and
their evidence (`[parameters proven; result likely, forwarded from a callee]`: what
`scripts/sig.py` reads) and the summary's sets. The C body gets `fd_emit::Facts` converted from the
`Interface` (`facts.rs`: parameters, result, every call's argument values and results, `likely`
marks; what does not map is listed there). An import thunk (`Function::thunk_import`: a PLT stub, a
`jmp [rip+IAT]` thunk) is not decompiled: its text is the header saying which import it jumps to
and that import's C declaration when the library knows it (marked when only the name binds it).

The call resolver classifies each (site, static target) once per function (`ResolverBuffers::
memo`): the lifter and the analysis ask about every site about a dozen times, and the answer
takes two searches of program-wide tables. Structuring takes the interface stage's control-flow
graph when no re-simplification ran after it (`AnalysisScratch::take_cfg`).

A `Worker` owns every buffer of these stages: `FuncGraphBuilder`, `FuncGraph`, `LiftScratch`, the
working `Function` and two spares (verify mode), `OptScratch`, `AnalysisScratch` and its `Facts`,
`Cfg`, `DomTree`, `Regions`, `StructureScratch`, `EmitScratch`, the IR verifier, the three
equivalence checkers (`fd_opt::equiv`, `fd_analysis::check::FrameChecker`, `fd_emit::AstChecker`),
the mnemonics of the function's unknown effects, the text buffer and the diagnostics list. There is
one worker per pool thread, reused for every function, except that a worker which processed a
function of more than 100,000 lifted IR instructions (`LARGE_FUNCTION`) is rebuilt before the next
one: every buffer grows to the largest function a worker sees, and godot's few huge functions
kept about 300 MB alive in the six workers. Freeing them returns the memory to the thread's
heap, not to the system, where it stayed resident for the rest of the run; so the rebuild
also calls glibc's `malloc_trim` (`sys::release_free_memory`; 25 calls, 0.25 s of thread time
on godot), which took godot's peak RSS from 1.21-1.32 GB to 1.10 GB. The rebuild keeps what the driver set
for the next function (the second pass's virtual call arguments and class-flow values): losing
them made a few texts of a whole run depend on scheduling (PERF.md section 7, "Determinism"). In steady state a worker allocates nothing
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
`Metrics`, summaries seen / missing / recursive, the type stage's counters, nanoseconds per `Stage`
(`graph lift optimize analyze types structure emit verify`).

The text is a C comment header (demangled name and address; the raw name, its source and the C
name when they differ from it, ` * name: _ZNK4Rect4areaEv (symbol); C name Rect__area`; the debug
information's prototype, ` * debug info (pdb): int f(int a, char* s)`; bytes, blocks, instructions, discovery source
and confidence, state; the function's role: `funclet: catch block of sub_X; …`, `thunk to sub_X,
this-adjust -0x10`, `vcall thunk: …`; discovery flags; every call site with its target named (demangled), `(import)` for
import calls; tail calls; structure counters; the premises the stack analysis relied on, from
`FrameInfo::premises`: `P4/P8(a) calls keep the frame`, `P8(b) saved-register slots are
private`, `P8(c) escape floor`, `P9 stack protector removed`; diagnostics; the source files, the string-derived name
and the inlined code the reporter calls name, and the registration tables' names, NAMES.md
sections 5 and 6; `*/` inside names is broken as `* /`) followed by the function in C from `fd_emit::emit` ([EMIT.md](EMIT.md)). The
presentation is the raw one: `fd_emit::Facts` carries only the size (no analysis facts yet),
snapshots show every register that may carry something. `TextOptions::addresses` maps to
`EmitOptions::addr_comments` (`// 0x…` after each statement).

**Size cut-off.** `Options::max_function_insts` (default `None`: no stage needs one; every stage
is near-linear and discovery itself stops at 16 M instructions per function). A function above it
is not processed: state `size-cutoff`, a `size-cutoff` diagnostic with the count, and a header that
says so.

### C names (`cnames.rs`)

`EmitNames` implements `fd_emit::Names` for one function on top of [`Names`](#names-namesrs):
`function_name` (the identifier of the function starting at the address), `import_name` (an
import slot or stub), `import_at` (a call or jump site), `data_name` (an object symbol's or debug
data name's identifier, else the `vtable_<class>` name of a vtable's address point),
`string_literal` (the data index's runs in read-only data sections, 4 to 4,096 bytes, or a
referenced string of 2 characters or more that the function uses with address evidence; never at a
function entry), `address_kind` and `accessed_address` (`Code` for an unnamed function entry;
`Data` for an address in a data section that the function's scan records, except inside a named
object; nothing else: an arbitrary constant is not claimed to be an address), `mnemonic` (the
iced formatter's mnemonic of the instruction at the address, prefixes included, collected per
function for its `Unknown` instructions; one formatter per thread).

Every identifier comes from the session's name table ([NAMES.md](NAMES.md) section 2): unique in
the image, never one the emitter could mistake for its own. Reserved (`is_reserved`, a sorted word
list and a few prefix and number rules): C keywords and the dialect's type names (`uint64_t`,
`v128_t`, `fn_t`, `INT64_MIN`, …); the emitter's locals, inputs and frame objects (`v<n>`, `a<n>`,
register names, `local_*`, `stack_arg_*`, `shadow_*`, `ret_addr`); its address forms
(`sub_<hex>`, `g_<hex>`); the prelude's markers and helpers (`__unknown`, `__trap`, `__undef*`,
`__clobbered_*`, `fd_*`, `FD_*`, `sext`, `u128`, `as_f64`, `v_*`, `f32_*`, `f64_*`, and the helper
families `shl32`, `clz_w`, `mulhi_s64`, … of EMIT.md section 2); `vtable_*`. A reserved name gets
`_` after it (`v1_`, `rdi_`, `int_`) and, when its prefix stays reserved, `x_` before it
(`x_local_x_`). Names of the C library (`floor`, `memcpy`) are kept: they are what the code calls.
`Classes` names the vtables after their demangled class (`vtable_Separator`).

**Panics.** Each function runs inside `catch_unwind`. A panic becomes an `internal` diagnostic
`panic: <message>` at the function's entry, state `internal-error`, a header-only text; the
worker is rebuilt from scratch (its unlifted-instruction counts are carried over) and the run
continues. An invalid `FuncGraph` from discovery is also an internal error. Internal errors are
bugs: the corpus tests assert there are none.

## Scheduling (`schedule.rs`, `fixpoint.rs`)

`Schedule::all(program)` (or `closure(program, roots)`: the roots and everything they reach)
groups the functions into the strongly connected components of `Program::callees` (calls and
tail calls; iterative Tarjan, so components are numbered callees first), and each component
further into *units*: the strongly connected components of the edges a function depends on, which
are its calls and tail calls of other components and its tail calls inside its own (a second
Tarjan over those edges, numbered dependencies first). A call from one member of a component to
another is no dependency: it keeps the ABI's defaults (premise P1). A tail call is one: a tail
callee's summary decides what the caller reads and preserves (INTERFACE.md section 2, "Exits to
code without a summary"). A unit of several members, or one that tail-calls itself, is a *tail
cycle* (`is_tail_cycle`). Per unit: its members in address order, the number of distinct units
it depends on, the units that depend on it. Import thunks and functions without callees are
leaves. Building it for godot (137,813 functions) takes about 50 ms (38 ms with the components
alone).

`execute(pool, work, settle)` is a ready queue with dependency counters inside one
`rayon::scope`: every unit without dependencies starts; each member of a started unit is its own
task (`work(f, pass, publish)`); a unit is **released** when all of its members have published
their summary, and releasing decrements the counters of its dependents, starting those that
reach zero. A unit of one member runs `Pass::Final` at once. A tail cycle first runs
`Pass::Round(1)`, `Round(2)`, … for all its members (each round a task per member, summary only,
into `fixpoint::Rounds`); when a round's last member is done, `settle(unit, round)` compares the
round with the one before and either starts the next round or the final pass (INTERFACE.md,
"Tail cycles: the fixpoint": a round that changes no sound set ends it; after `MAX_ROUNDS` = 32
the final pass assumes `opaque_summary`). `execute_here` does the same on the calling thread, unit
by unit in number order. Consequences:

- A function's callers wait only for its summary, not for its structuring and text: `publish` is
  called right after the summary is computed (after `analyze`), so the long text stages of a big
  function do not hold up the chain above it.
- The members of a unit run in parallel, and so do the units of a component that only call each
  other; on sqlite the largest component has 64 members (expression code generation) and was the
  critical path while members ran one after the other (303 ms → 116 ms for the parallel phase on
  6 threads). The tail calls inside a component order its units (the tail callee first).
- Only the members of tail cycles are processed more than once (`Rounds` keeps two summaries per
  member, by round parity, and the rounds' stage times, added to the final pass's in the
  statistics).

`publish` stores into a write-once cell (`OnceLock<Summary>` per function); the `AcqRel`
counters order those writes before the reads of the functions they make ready (and a round's
results before `settle` and the next round). `FuncStats` counts per function the callees outside
its component whose summary was there (`summaries_seen`), those missing (always 0: the tests
check it) and callees in its own component (`recursive_callees`); `FuncStats::exits` the calls
and exits without a callee summary by kind (in a call-graph cycle, calls inside the component,
tail calls inside it and inside the tail cycle, tail calls of targets without a known summary,
unresolved jumps), printed as the `cycles:` line of the statistics; `RunStats::fixpoint` the
cycles, rounds and fallbacks (`tail-cycle fixpoints:`), and `RunStats::recursion` the calls
inside call-graph cycles compared with their callees' final summaries (premise P1).

`Summary` is `fd_analysis::interface::Summary` (INTERFACE.md section 2: reads, writes,
clobbers, `noreturn`, stack facts, and the compact parameter and result shape callers print
from; about 170 bytes). A function whose processing fails (internal error, verify failure, size
cut-off) publishes the empty one, which callers treat as unknown (ABI defaults; a tail call of
it: `opaque_summary`).

**Determinism.** A function's result depends only on the function, on the summaries of its
callees outside its component and of its tail callees outside its unit, which are complete when
it starts, and, for a member of a tail cycle, on the previous round's summaries of the others,
which are complete when the round starts; the number of rounds depends only on those results.
So the text, the states and every counter are the same for any thread count; only times differ.
That holds for the first pass's texts only up to the calls inside a component, which a text
presents when the callee happens to be done (below, "Calls inside a component"): the second pass
prints again every function whose text that changes, and a function's diagnostics are those of
the run that printed its last text, never those of an earlier run (`run.rs`, `SecondRun`: they
replace the first text's; the project's pass replaces them again). Until that rule a function
the second pass printed again kept its first text's warnings as well: a `likely-withdrawn`
warning of a first text printed before a callee was done stood in `diagnostics.tsv` beside a
last text in the state `ok` (OpenRCT2: 44 warnings for 31 functions in that state, and one of
them only with `--jobs 2`, the schedule-dependent first text of `0x1401cf320`; since the merge
of args-noise, which made first texts depend on the schedule, on top of validity2's union of
both runs' diagnostics). Tests: the whole output compared for 1, 2 and 6 threads on the fixture
(`-O0`, `-O2`), on the tail-cycle fixture (`tests/cycles.rs`), on `sqlite-gcc-O2`,
`sqlite-pe-O2.exe`, `m-pe-O2.exe` (`tests/corpus.rs`), and the export files byte for byte
(`fd-cli/tests/cli.rs`); a schedule forced through `Session::test` (`src/tests.rs`: the first
pass presents no call inside a component, as when every such callee is done after its callers)
gives every file of the export of a fixture and of four corpus binaries as the usual schedule
does, with one `likely-withdrawn` warning for each function in that state and none for one in
the state `ok`. `scripts/determinism.sh` compares whole exports at two thread counts on the MSVC
inputs and Godot ([CONTRIBUTING.md](../CONTRIBUTING.md#the-determinism-check)).

**Keeping a run** (`run.rs`, `Session::run_kept`; [SERVE.md](../reference/SERVE.md)). A run over every function
can keep, instead of dropping them, every input of each function's last text beyond the function
itself (`run::Kept`): the schedule, the summaries and the tail cycles' rounds, the second pass's
demand and class-flow values, the virtual calls' arguments, per function the anchor record of its
first run (the run that publishes its anchors, captured through `Callees::anchor_records`) and of
its last text run, the structure merge's tag → component map and the project pass's tags.
`Resident` (`resident.rs`) prints any function again from them (`Worker::run` with those inputs,
then the virtual callers' header lines): the text the run gave, tested for every function of the
corpus. The anchors are computed from an `AnchorRecord` (`project.rs`) in the worker as well, so a
resident session solves them again after a project change with the worker's own code
(`anchor_views`), and `run::reruns_of` decides the project pass from kept records as the run
does. `Options::keep_names` keeps the image's own name table (demangled once) and copies it for
each project's name table.

`decompile_one(id)` builds the closure schedule of `id` and runs it on the calling thread
(`execute_here`, up to `id`'s unit): callees summary-only, their tail cycles in rounds, `id` in
full. Its text is the text a whole run without return demand gives
(tested for every function of the fixture): demand needs every caller.

**Virtual slots and passed-on parameters in the demand pass.** Two more whole-program facts
are computed with the demand, from the same records (`DemandRecord`): the passed-on parameters
(`demand::passed_on_params` with `forwarded_params`, to a fixpoint: INTERFACE.md section 3; a
function that gains a parameter is processed again, and so are its callers), and one answer per
virtual slot (`vcalls::slot_families`: every slot of the class model with its implementations
and, for the call sites whose receiver's class the first pass knows, the use of the result;
`demand::compute` takes the families as nodes after the functions: INTERFACE.md section 5). The
class flow runs after return demand, so the sites it alone types do not count. Neither needs
state of its own in a resident session: both end in the per-function `Demand`
(`extra_params`, `result`, `slot_void`).

**Return demand** (`demand.rs`, INTERFACE.md section 5). In a run over every function
(`select: None`, unless `RunOptions::no_demand`), each function records, per direct call and tail
call, what it does with each of the callee's possible result registers, `rax` and `xmm0`
(`Use` = `fd_analysis::interface::ResultUse`: none, returned unchanged, a likely argument,
semantic), and the function addresses it uses as values. After the bottom-up pass the demand of
every function and register is computed: a function whose callers are all known (not exported,
not an entry point, not the target of a relocated pointer or of an address used as a value, at
least one direct caller) and none of which uses the register (a forwarding caller counts as its
own callers' use, to a fixpoint) is `Unused` for it (`ResultDemands`). Which functions are
processed again, in parallel, with their demand depends on the platform (INTERFACE.md section 5
has the table and its measurements; `DemandRecord::sensitive`): for gcc and clang code (the compiler family, IMAGE.md) every function whose
result was a `likely` value (not from a prototype) whose register is `Unused` (its result
becomes `void`, `likely`, by demand, unless that would leave a computation out of the text, or
the other register, read by a caller, becomes the result); for MSVC code the functions whose first
text printed `void` over a weak candidate (`FuncResult::candidate`) that a caller reads (`Used`,
`UsedProven`: the candidate is printed), those whose value rests on a constant beside a call's
result and is `Unused`, and those whose other result register alone is read. A caller that
passes a callee's result on into a result it prints whatever its own callers do (`return f(x) *
5;`, `return f(x);` beside `return 0;`) reads it (`demand::compute`'s `prints`): a text never
shows the value of a call whose callee prints `void`. Its summary does not change (callers were lifted with it
already); its text replaces the first one (`Sink::replace`). The statistics keep the second run's
counters and add up both runs' stage times; `demand_reruns` counts them.

**Passed-on parameters** ride on the same records (`demand::passed_on_params`, INTERFACE.md
section 3): each call of a callee whose parameter list is "at least these" records the extra
argument slots it sets for the call, and those it holds a constant in; a function every direct
call (at least two) sets a slot for or holds a constant in, one at least setting it, gets it as a
`likely` parameter in the second pass (`Demand::extra_params`). The function is processed again,
and so is every direct caller of it, with the function's summary carrying the new parameters
(`Callees::overrides`, kept by a resident session for its texts): the callers print the
argument. The diagnostics of the second pass's last run of a function replace its first text's (a run's
summary, `diagnostics.tsv` and `selfcheck` list the diagnostics of the text that was printed).

**Calls inside a component** (`demand::forwarded_params`, `demand::presented_reruns`,
INTERFACE.md section 3, "Calls inside a component"). A direct call of a member of the caller's
own call-graph component is lifted with the ABI's defaults (premise P1); in a run with return
demand (`Callees::presented`) the resolver answers `CalleeFacts::presented` with the callee's
summary when it is published, and the text shows the callee's parameters. A function's record
lists its calls of such callees (`FuncOutput::guesses`: the guessed list's register slots, the
slots holding its own entry value, those it sets, its stack arguments, whether the text presented
the callee). After the bottom-up pass, `forwarded_params` adds to the passed-on parameters
(`Demand::extra_params`) the integer slots a function hands on, unchanged, to a parameter such
a callee reads (proven, not one of its own `likely` ones), and `presented_reruns` processes again
every function one of whose calls the first text could not present (its callee was not done yet)
and whose guessed list prints otherwise than the presented one would (`presented_differs`). Where
the two lists name the same registers they print the same (the presented list keeps the guess's
`likely` mark and no narrowing), so the last text of every function is the presented one, for any
number of threads: what changes with the threads' order is only which functions the second pass
processes, and so which runs printed a text before the last one: nothing of such a run stays
(its text, state and diagnostics are replaced). Only the text depends on the presentation: the
summary, the markings, the types and the demand records read the guessed list (`present.rs`),
so what callers and the whole-program passes see of a function is the same whichever lists its
first text presented. The type record of a function processed again for that alone is its first run's (the
type stage reads the guessed lists): it does not go to the merge twice, whose counts would
otherwise depend on that order. A resident session presents in every text when its run had
demand (`Kept::presented`); a run without demand (`--no-demand`, `decompile_one`, a selection)
prints the guesses. Measured on the second pass: `sqlite-gcc-O2` 319 → 346 to 349 functions
processed again (the number depends on the threads' order, the texts do not), `lua-gcc-O2` 229 →
248 to 250, Godot 15,856 → 15,837 (INTERFACE.md section 7c has the time).

**Kind demand** (`demand::kinds`, TYPES.md section 3a) rides on the same records and the same
second pass: each function also records, per direct call, the kinds of the arguments it passes
and of its use of the result (`fd_analysis::types::CallKinds`). A function whose own evidence
left its result or a parameter slot of undecided kind (`demand::new_kinds`), where some caller
uses (or passes) a pointer and none anything else, is processed again with `Demand::kinds`
(`likely` pointers).
A function is processed again once for both demands together.

**The class flow** (CLASSES.md section 14a, `classflow.rs`) rides on the same pass: each
function's first pass leaves a compact `FlowRecord` (its type stage's `Types::flow`, callees by
id; what reaches a parameter or the result that is no object is a bit per callee slot); after
the bottom-up pass the records are solved once, serially, in rounds of a worklist
(`classflow::solve`, with the callers-known rule of return demand, the virtual methods' slots
and the class model), beside the second pass (below), and the records are dropped. A function
whose virtual calls' objects,
parameters or result get a class from it is processed again with `Worker::flow_values`
(`TypeContext::flow`), together with its demands; the field classes go to the class layouts of
`types.h` (pointer members). The counters are the `class flow:` line of the statistics
(`class_flow` in `--json`). The solution also names the functions that are non-virtual
methods by their callers' objects (`FlowSolution::methods`, CLASSES.md section 14b): among a
function's values it is one entry with the value `classflow::METHOD_VALUE`, which the worker
takes out (`Worker::flow_method`: `this`, the header line), and after the run the entries of
the functions without a name get `Class::sub_<hex>` as their demangled form for `index.tsv`.
The structure merge takes the classes' known sizes (`unify_classes`, TYPES.md section 3).

**The second pass beside the solve** (`rerun.rs`). The demands and the virtual calls'
arguments are known when the bottom-up pass ends; the flow's values only once it is solved
(2.3 s on one thread on godot). So the solve runs on one pool thread while the others process
the functions with a demand at once, as if the flow gave them nothing; a function the solve
then gives a class is queued again and processed with it (by the thread that finds it, after
its first run), and the functions only the flow sends are queued when it ends. Every text is a
function of (function, demand, flow values), so each function's last text is the one a pass
after the solve gives, for any thread count; `Sink::replace` may therefore come more than once
per function (the last one wins). On godot 15,324 functions are processed again, 317 of them
twice (their first run's flow was empty and the solve gave them a class); 3.0 s (the demand
records, the solve) + 3.5 s (the second pass) became 4.2 s.

The functions go to the threads longest first (by the first pass's time; each thread takes the
next one), so that the slowest functions do not end up together at the end; the results are
kept by function, so the order changes nothing. On godot the second pass is about a fifth of
the function phase's thread time: the functions are larger than average. Keeping their
analysed IR to restart after the expensive stages was measured and ruled out: which functions
come back is known only after the bottom-up pass (every caller, the whole-program solve), a
first-pass predictor would keep far more than it saves (62,317 `likely` results for 7,800 return
demand reruns on godot; 115,598 functions whose record could get a class from the flow, 4,991
that do), and the post-stack IR of the functions with a demand alone is 290 MB on godot.

## Runs and sinks (`run.rs`, `sink.rs`)

`run(&RunOptions { func: FuncOptions { verify, text }, select, no_demand, index_only }, &mut dyn
Sink)`. `select` limits the text to some functions (their callees are processed summary-only);
`index_only` processes every function summary-only to build the data index (what
`Session::data_index` runs when no full run built it). Each pool thread has a slot
(its worker, its diagnostics, its busy time) behind an uncontended mutex indexed by
`rayon::current_thread_index` (no stage uses rayon, so a thread never starts a second function
while holding its slot). A finished function's text goes straight to the sink; its state and
stats go to a preallocated per-function cell. After the pool is done, the records are summed in
address order, diagnostics are sorted by function (stable: one function's diagnostics keep their
order). A run over every function then merges the per-function data uses (kept in write-once
cells) into the `DataIndex`, stores it in the session and gives it to `Sink::data`; then the
sink's `finish` gets every function in address order. After the second pass the workers and
the demand records are dropped; then the structure merge (`unify`, its scans and sorts on the
pool, then the declarations' text while the type records are freed) runs on one thread beside
the rest on the others: the per-function statistics are summed (their records go), the data
index is built (the data uses go) and the virtual callers' header lines are computed (applied
with `Sink::annotate` afterwards, in address order). On godot that end took 0.84 s one after
the other and takes 0.47 s; its memory stays below the second pass's peak.

After the structure merge, `structgroups.rs` groups the functions by the structure of their
first parameter (TYPES.md section 3b): `Sink::structures` gets the index (`structs.tsv`), each
function of a group one header line, delivered with its virtual callers' lines in one
annotation per function (`Sink::annotate_all`; the directory sink rewrites the files on the
session's thread pool). A session keeps the groups (`Kept::groups`) and prints the same line.
`Sink::annotate(session, entry, lines)` (after `types`, before `finish`) adds header lines known
only at the end (a method's virtual callers): `DirSink` rewrites the file, `FileSink` splices them
while copying, `MemorySink` keeps the new text. `Sink`: `start(session, functions, workers)`, `function(worker, entry, text)` (concurrent, any
order), `replace(worker, entry, text, old_len)` (the second pass's texts, after every `function`
call; possibly several per function, one after the other: the last one wins), `data(session, index) -> bytes` (default: nothing), `types(session,
declarations)` (the merged structure declarations of the image, once, after `data` and before
`finish`; TYPES.md), `finish(session, entries, diagnostics) -> bytes`. `DirSink` rewrites the
file, `FileSink` and `MemorySink` keep the second text in a second table that wins, `NullSink`
corrects its byte count. `inline_declarations()` (default yes) says whether each function text
declares the structures it uses (`FileSink` says no: the declarations come once, after the
prelude); `takes_types()` (default yes; `NullSink` no) whether the declarations are written at
all. After the bottom-up pass (and return demand) the run merges every function's `TypeRecord`
(`fd_analysis::types::unify`; `RunStats::unify`, `unify_time`).

- `DirSink`: `functions/<entry >> 16, hex>/<entry hex>_<C name>.c` (characters outside
  `[A-Za-z0-9_.-]` become `_`, at most 96 kept), `fd_prelude.h` (`fd_emit::PRELUDE`) and
  `types.h` (the merged structures) at the root. A bucket is 64 KiB of address space: godot's
  138,419 functions land in 1,366 directories of at most 1,656 files, node's 104,144 in 649 of at
  most 2,486. Workers write their files directly. `finish` writes `index.tsv` (`address size name
  state file c_name demangled short source source_file source_lines other_files`: `name` raw,
  `file` from the C name; the last three from the reporter calls, NAMES.md section 5) and `diagnostics.tsv` (`function address severity code message`: discovery's
  diagnostics first with function `-`, then the run's by function; tabs and newlines in messages
  become spaces). `data` writes `strings.tsv`, `globals.tsv`, `xrefs.tsv`, `vtables.tsv`,
  `classes.tsv`, `methods.tsv` and `globals.h` (CLI.md); `types` writes `types.h`.
- `FileSink`: one `.c` file, functions in address order, after a comment line,
  `#include "fd_prelude.h"`, `#include "globals.h"` (written next to the file by `data`) and the
  structure declarations; the prelude is written next to the file. Each worker appends to its own spool file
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
the entry address, stack pointer excluded from scribbling, `step_limit` 4,000 by default; the
image's bytes fixed at every address the simplifier read as constant, DATA.md section 1); the
verifier after `analyze`; `fd_analysis::check::FrameChecker` (V3 of the stack stage, STACK.md
section 9) between the function before and after the stack stage, on `equiv_runs` states with the
session's canary facts and the whole-frame rule (`verify(stack)`), and again between the stack
stage's and the interface stage's output with snapshot-independent callees
(`independent_answers`: the interface stage narrows call snapshots) (`verify(interface)`); the
summary's structural check, `check_summary` (INTERFACE.md section 6, `verify(summary)`); a failing
check publishes the empty summary; V3 and the IR verifier between the function before and after
`unthread_structured` when it changed something (`verify(unthread)`); the region tree's check,
which every run makes (above: a failure is an internal error, `structure: ...`, with the
fallback); `fd_emit::AstChecker` (AST
against IR, EMIT.md section 7) on `equiv_runs` seeds `entry,
entry + 1, …` (odd seeds scribble), run before the header is written so that the header shows
its result (`verify(emit)`). A failure is an `internal` diagnostic `verify(<stage>): <first
violation>` and the state `verify-failed`; after a verifier failure the function stops (later
stages would run on ill-formed IR). The output of a verified run is byte-identical to a plain one
(tested).

**The routine check.** `scripts/selfcheck_all.sh [--quick] [--seeds N] [--jobs N] [FAST_DECOMP]`
runs `fast-decomp selfcheck` (every function, every checker) on every x86-64 binary of the corpus
tiers `small/`, `bin/` and `big/` (`$FD_CORPUS`), each under the memory cap `$FD_WRAP` names
(`$FD_WRAP_BIG` for `big/`; [CONTRIBUTING.md](../CONTRIBUTING.md#the-routine-check)), and prints one `PASS`/`FAIL` line per binary with its counts and time, the failing
functions with their first internal error under a `FAIL`, and a last `PASS all`/`FAIL all`
line; exit status 1 on any failure. Its AST check includes `check_frame` and `check_likely`
(EMIT.md section 7). It is run after every merged change. Measured on the
quiet 6-core VM (one selfcheck at a time, 4 seeds): 852 s in all, Godot 173 s, node 99 s,
OpenTTD 33 s, zig 410 s (188,846 functions), bun 111 s (87,793), the 17 binaries of `small/` and
`bin/` 26 s together. `--quick` checks a deterministic sample of 20,000 functions of zig (44 s)
and bun (27 s) (`selfcheck --sample`): about 400 s in all. With `--seeds 8` the times about
double. The last run is in [STATUS.md](../STATUS.md#validity).

## Names (`names.rs`)

`Names` borrows the image, the program and the session's `NameTable`. `function(id)`: the raw name
(`FuncName`: the symbol or export name at the entry, else the import a thunk forwards to, else the
debug information's name, else the class model's (`FuncName::Derived`: `Window::vf12`), else
`sub_<hex>`), `function_name(id)`: every form (`NameForms`: raw, full, short, identifier, scheme,
kind) and the source (`NameSource`: `symbol`, `export`, `import`, `pdb`, `dwarf`, `vtable`); `forms(raw)` for an import's or data symbol's name; `import_at(site)` (calls and
jumps through import slots or to stubs, `Program::import_at`), `import_slot(va)`, `import_ident`,
`data(va)` / `data_ident(va)` (an object symbol at exactly `va`, else a debug data name),
`symbol_forms(va)` / `symbol_ident(va)` (any symbol but a function's, objects first: the names of
`globals.tsv` and headers), `string_literal(va)`: bytes from `va` up to the first NUL, in a
readable non-writable mapping, 4 to 4,096 bytes, printable ASCII (tab, newline, carriage return
allowed) or UTF-8 above ASCII without control characters. `FuncName` and `ImportName` implement
`Display` without allocating (`ordinal_<n>` for a PE import by ordinal).

**The name table** is built once per session, on first use, on the session's pool: every function
name, import name, non-function symbol name and debug data name, deduplicated, demangled in chunks
of 2,048 per task (`fd_names::Demangler`, one per task), its forms in one text arena (equal forms
share bytes), then identifiers by the four rules of NAMES.md section 2 (hash maps keyed by
candidate, fresh names checked by hash) and the numbering of names several addresses share; then
the class model's names for the functions that have none (`NameTable::add_derived`, CLASSES.md
section 8: spelled by `classes::spell`, an identifier already taken gets `_2`, `_3` in address
order; thunks after their targets); then the reporter calls' names for the functions with no name
or only the class model's (`add_strings`, spelled by `strnames::spell`: an unqualified method in
the slot's class), then the registration tables' for those still without one (`add_tables`),
each with `_2`, `_3` for a taken identifier. Queries are a hash lookup (raw name) or a binary search (by
address) and allocate nothing. A run builds the table before the function phase beside the data
statics, the class model and the string names (`rayon::join`: the names' demangling on one side,
the statics then the class model and the string names side by side on the other); `RunStats::names` is what it adds to the run (its wall time beyond
the statics' and the class model's, plus reading the debug information at open).

## Statistics (`stats.rs`)

`RunStats` is one struct, printed by `table()` and `json(file)`: functions per state; code bytes,
blocks, machine instructions (exact / intrinsic / unknown); IR sizes lifted / SSA / optimized;
wall time of load, discover, schedule, names, the function phase and finish; thread time per stage
summed over workers, and the **driver** time (thread time of the function tasks outside the
stages: panic guard, publishing, the sink call, the ready queue); the critical path (the longest
call-graph chain of components, each weighing its slowest member: about the least time the
function phase can take); process CPU time of the function phase; functions/s and machine
instructions/s of the function phase; peak RSS; output bytes; and the counters of what was not
understood: unlifted instructions by mnemonic, unresolved indirect jumps, unknown block ends,
unproven jump tables, gotos and labels (`Metrics`), internal errors, verify failures, missing
summaries.

`RunStats` also reports the class model (`classes`: classes, with RTTI and only as bases, tables,
base edges by status, slots by kind, folded slots, constructor and destructor candidates, sizes,
functions named; `classes_time`, in `total()`), the string names (`strings`: reporters, reporter
calls, functions with a source file, named (from `sub_<hex>`, from the class model's name),
with candidates only, registration tables, their entries and the functions they named, functions
left without a name; `strings_time`, beside the class model: `total()` adds the longer of the
two), and, in wall time, the data statics (built beside
the name table), return
demand's second pass (part of the function phase) and the structure merge; `total()` adds them
(it left the statics and the merge out before). With the phase timers on (`fast-decomp bench
--profile`, [PERF.md](PERF.md)) it also records the resident memory at points of the run
(`RunStats::memory`) and the run's wall-clock timeline (`RunStats::timeline`: discovery, then
each section of the run with its wall and CPU time, the cores it kept busy and the most
resident memory seen in it, sampled every 10 ms).

Measured (`fast-decomp bench --jobs 6`, shared 6-core VM under load from other jobs, so upper
bounds; full table in [STATUS.md](../STATUS.md)): the driver is 0.1–0.4 % of the thread time.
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

- What `fd_emit::Facts` cannot say yet (narrow parameter types, `...`, hidden prepared
  stores, missing arguments) shows only in the header (`facts.rs`).
- Return demand runs only in whole-program runs; a selected function's result keeps its
  first-pass decision.
- Identifiers are distinct from every other name of the image, but not checked against the C
  library's (a static binary's own `floor` prints as `floor`).
- `decompile_one` is the local text (the function with its callees); the export's text of one
  function needs the whole program (`Resident`, `decompile --exact`, `serve`).
- `decompile_one` processes callees on the calling thread: a single function of a large program
  costs its callee closure (lift, optimize, analysis of each callee).
- Process CPU time sums `/proc/self/task/*/schedstat` of live threads; elsewhere than Linux CPU
  time and peak RSS are reported as unknown.
- Spool files of `FileSink` need as much free disk as the output.
