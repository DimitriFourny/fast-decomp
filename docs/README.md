# fast-decomp documentation

Start with the [project README](../README.md) for what fast-decomp is and a first example.

## Guide

For anyone (a person or an agent) decompiling a binary with fast-decomp.

| Page | For |
| --- | --- |
| [Getting started](guide/getting-started.md) | building, the first commands on a binary, where the output goes |
| [Reading the output](guide/reading-output.md) | the C dialect: headers, names, types, `likely` marks, unknowns, `VCALL`, labels, the index files |
| [Working with a project](guide/projects.md) | recording names, prototypes, types and comments that every command then applies |
| [Working with an agent](guide/agents.md) | the session (`serve`), MCP and a client configuration, an agent loop |
| [Validity](guide/validity.md) | the three statuses, the premises, what the checks prove and what they do not: how much to trust a function |
| [Limits and troubleshooting](guide/troubleshooting.md) | what is not supported, error messages, diagnostics, stale projects, large runs |

## Reference

| Page | For |
| --- | --- |
| [Command line](reference/CLI.md) | every command and option, exit codes, JSON outputs, the columns of the index files |
| [Session protocol](reference/SERVE.md) | `serve` and `mcp`: requests, answers, errors, limits, what is kept in memory, measured latencies |
| [Project format](reference/PROJECT.md) | records, the `types.h` dialect, signatures, anchors, validation codes, what a change invalidates |

## For contributors

| Page | For |
| --- | --- |
| [Architecture](ARCHITECTURE.md) | the pipeline, the crates and their dependencies, the data flow, the premises, the validity checks, the performance rules |
| [Contributing](CONTRIBUTING.md) | building and testing, the test tiers, the corpus and how to rebuild it, the routine check |
| [Status](STATUS.md) | what the pipeline does on the corpus, measured: speed, what is not understood, interfaces, types, data, classes, validity |
| [MSVC inputs with ground truth](MSVC-GROUND-TRUTH.md) | six MSVC x64 releases with their PDBs and sources: what each is, what fast-decomp does with it, the ground-truth scripts, the survey of library signatures |
| [Benchmark against Ghidra](BENCHMARK.md) | fast-decomp and Ghidra 12.2 on the same stripped programs: time, memory, functions found, signatures, the text, C++, wrong statements, independent reviews |
| [Third-party notices](THIRD-PARTY-NOTICES.md) | the licenses of the dependencies, the library data and the fixtures |

## Internals

One page per stage, in pipeline order. Each describes its data model, its algorithms with their
validity arguments, what it measured, and its limits; the code follows them.

| Page | Crate | For |
| --- | --- | --- |
| [CORE.md](internals/CORE.md) | `fd-core` | ids, addresses, diagnostics, the function graph handed from discovery to the lifter |
| [IMAGE.md](internals/IMAGE.md) | `fd-image` | PE, ELF and Mach-O loading: mappings, sections, symbols, imports, relocations, function hints |
| [LIBDATA.md](internals/LIBDATA.md) | `fd-libdata` | library prototypes, record layouts, `noreturn` functions, constants, and where they come from |
| [LIBID.md](internals/LIBID.md) | `fd-libid` | recognising statically linked library functions by their code: signatures, files, matching, the shipped files, measurements |
| [DISCOVERY.md](internals/DISCOVERY.md) | `fd-discover` | finding functions and their control-flow graphs, jump tables, `noreturn`, stack depth as evidence |
| [MSVC.md](internals/MSVC.md) | several | what MSVC-built programs need: chained unwind records, funclets, thunks, the stack cookie |
| [IR.md](internals/IR.md) | `fd-ir` | the intermediate representation: model, text form, verifier, interpreter |
| [X86.md](internals/X86.md) | `fd-x86` | lifting x86-64 to the IR, flag liveness, the instruction coverage, validity check V1 |
| [OPT.md](internals/OPT.md) | `fd-opt` | SSA construction, simplification rules, the rewrites that undo jump threading |
| [STACK.md](internals/STACK.md) | `fd-analysis` | the stack frame: slots, promotion, the stack protector, premises P8 and P9 |
| [INTERFACE.md](internals/INTERFACE.md) | `fd-analysis` | parameters, results, call arguments, summaries, return demand |
| [TYPES.md](internals/TYPES.md) | `fd-analysis` | integer, pointer and float kinds, recovered structures, the whole-program merge |
| [DATA.md](internals/DATA.md) | `fd-data` | constant memory, strings, globals, cross references, vtables |
| [NAMES.md](internals/NAMES.md) | `fd-names` | demangling, C identifiers, PDB and DWARF, names from the program's strings |
| [CLASSES.md](internals/CLASSES.md) | `fd-classes` | the C++ class model, class layouts in the text, virtual calls, the class flow |
| [STRUCTURE.md](internals/STRUCTURE.md) | `fd-structure` | the region tree: loops, conditions, switches, gotos, and its check |
| [EMIT.md](internals/EMIT.md) | `fd-emit` | printing C: the dialect, `fd_prelude.h`, expression building, the AST check |
| [PIPELINE.md](internals/PIPELINE.md) | `fd-pipeline` | the whole-program driver: scheduling, workers, the second pass, sinks, verify mode, the routine check |
| [PERF.md](internals/PERF.md) | all | where the time goes, how to profile, what each optimisation bought |
| [TESTKIT.md](internals/TESTKIT.md) | `fd-testkit` | native execution of instructions, the instruction generator, corpus helpers |

The internals pages were written while each stage was built. They report measurements made at
the time, on a shared 6-core machine, sometimes under load; [STATUS.md](STATUS.md) has the
current figures.
