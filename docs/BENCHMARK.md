# fast-decomp and Ghidra, measured

This page compares fast-decomp with [Ghidra](https://github.com/NationalSecurityAgency/ghidra),
the reference open-source decompiler, on the same x86-64 programs, without symbols or debug
information (the case of a game being modded). It says where fast-decomp is ahead, where Ghidra
is, and what was not measured. Every number comes from the runs described here, made on
2026-11-24; the raw results are summarised in [benchmark-results.json](benchmark-results.json),
and [Reproduce](#reproduce) gives the commands.

@@SUMMARY@@

## What was compared

**Tools.** fast-decomp 0.1.0 at commit `5433352` (`main`, 2026-11-23), release build
(`cargo build --release`, Rust 1.100). Ghidra 12.2 (`ghidra_12.2_PUBLIC_20261016.zip`, SHA-256
`2c2cd776db3c1f6a097ba418922378ac3649cadd5e844a6f5f088ae628a7be67`, as stated on the release
page) on Eclipse Temurin JDK 25.0.5.1+2 (Ghidra 12.2 requires Java 25).

**Machine.** A 6-core x86-64 virtual machine (Intel, Haswell generation, one thread per core),
11 GB of memory, Linux 6.12, no other work running; runs one after the other, never two at once.
The load average at the start of each run is in the results file (1.6 to 2.6 at the start of the
runs that followed another one, from the run before).

**Inputs.** Both tools read exactly the same file. The ELF inputs are `strip` copies of corpus
binaries (no `.symtab`, no debug information); the PE inputs have no PDB next to them, and
neither tool found one (Ghidra: `Skipping PDB processing: failed to locate PDB file`; fast-decomp
`info`: `debug names none`).

@@INPUTS@@

**The Ghidra lane** (`scripts/bench/run.py ghidra`): `analyzeHeadless PROJECT fdbench -import
FILE -preScript FdBenchMark.java ... -postScript FdBenchDecompile.java ... -deleteProject`, with
default auto-analysis (no analyzer switched on or off, no analysis timeout). The options set, all
of them:

- `GHIDRA_HEADLESS_MAXMEM=5G`: the Java heap. Ghidra's default for headless runs is 2 GB; 5 GB
  leaves room in the 8 GB memory cap for the JVM's own memory and six native decompiler
  processes. One labelled run (below) uses the 2 GB default.
- `GHIDRA_HEADLESS_JAVA_OPTIONS=-Djava.io.tmpdir=RUN/tmp`: temporary files beside the run.
- The run is in its own cgroup with an 8 GB memory cap and no swap
  (`systemd-run --user --scope -p MemoryMax=8G -p MemorySwapMax=0`) and a wall-clock limit (2 h for
  the small inputs; 4 h for OpenTTD, 10 h for Godot).

`FdBenchMark.java` runs after the import and before the analysis and records the time.
`FdBenchDecompile.java` runs after the analysis: it decompiles every function of the program
(`FunctionManager.getFunctions(true)`) with Ghidra's parallel decompiler API
(`ParallelDecompiler`, the API of Ghidra's own C/C++ exporter) on 6 threads, with default
decompiler options (`DecompileOptions` read from the program) and the default per-function
timeout (`getDefaultTimeout()`: 30 s); it writes each function's C and records, per function,
its entry, its status (text, failed, timed out, with Ghidra's message) and the time of its
`decompileFunction` call. Then, in the same warm JVM, it decompiles the sample of measure 2 on one
thread. Functions Ghidra places in its `EXTERNAL` block (the imported symbols of an ELF file,
which are not code of the file) are decompiled but not counted below.

**The fast-decomp lane** (`scripts/bench/run.py fd`): `fast-decomp export FILE --out DIR --jobs 6
--no-project`, which writes every function's text, the index files and the data index, in its
own cgroup with a 6 GB cap. The phase split comes from a separate `fast-decomp bench --json
--jobs 6` run (it runs the same pipeline without writing files).

**How time and memory are read**, the same way for both (`scripts/bench/measure.py`, which runs
inside the run's cgroup and starts the tool): wall time from the start of the tool's process; CPU
time and peak memory from the cgroup, that is, the whole process tree (Ghidra: the JVM and its
native decompiler processes; fast-decomp: its one process). Peak memory is the cgroup's
`memory.peak`, which counts the anonymous memory of the tree and the page cache of the files it
wrote during the run (Ghidra's project database and its C output, fast-decomp's export). For
Ghidra the times and the peak are read when decompile-all ends (the sample of measure 2 and the
JVM's exit are not counted); for fast-decomp at the process's exit. The file was read once before
each run, so both start with it in the page cache.

@@RESULTS@@

## Not measured

- Readability or comprehension judged by a person or a model (blind or not): the text counters
  below describe the text, they do not say which text is easier to read.
- Other architectures (Ghidra decompiles dozens; fast-decomp only x86-64), Ghidra's GUI,
  debugger, type archives and scripting, and fast-decomp's projects.
- Correctness beyond the 30 functions of measure 7.
- Inputs with symbols or debug information.

## Caveats

- **A development corpus.** fast-decomp was developed while reading these very binaries (SQLite,
  Lua, the two test programs, OpenTTD, Godot); its heuristics were tuned on them. Ghidra was not.
  Other programs may favour Ghidra more.
- **One machine, a VM**, 6 cores and 11 GB of memory. Ghidra's analysis is mostly single-threaded
  (about 1.6 cores busy on OpenTTD); its time scales with the core's speed, not the count.
- **Run counts.** The small inputs ran three times each (the tables give the minimum and the
  range); the large ones once each.
- **Ghidra's heap.** The JVM grows its heap toward its maximum before collecting, so the peak
  memory of the Ghidra runs depends on the heap limit (5 GB here); the labelled 2 GB run on SQLite
  shows by how much.
- **The person who measured works on fast-decomp.** The definitions were written before the
  results and are applied to both outputs by the same scripts; every error counted in measure 7 is
  listed with both texts so that it can be checked.
- Ghidra is Apache-2.0; the excerpts of its output on this page were produced by Ghidra 12.2.

## Reproduce

@@REPRODUCE@@
