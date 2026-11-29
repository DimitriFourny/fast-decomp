# fast-decomp

fast-decomp is a static decompiler for x86-64 machine code, written in Rust. It decompiles every
function of a program into C-like pseudocode (the 137,813 functions of the Godot editor in 23
seconds on 6 cores), so that the program can be read, searched and annotated, mostly by an AI
agent working through it.

**Status:** experimental. It reads x86-64 PE and ELF executables produced by MSVC, gcc, clang
and mingw. AArch64 Mach-O files are loaded and described (`info`) but not decompiled.

On the same stripped binaries it is 201 to 543 times faster than Ghidra 12.2's headless import,
analysis and decompile-all. It exports the Godot editor in 28 seconds (23 seconds of analysis,
then writing 1 GB of text) on a machine where Ghidra produced no text for it in 6.5 hours.
[Compared with Ghidra](#compared-with-ghidra) has the numbers, including where Ghidra is ahead.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmark-speed-dark.svg">
  <img src="docs/assets/benchmark-speed-light.svg" width="860" alt="Whole-program decompile time on a logarithmic axis, fast-decomp against Ghidra 12.2. Lua: 0.18 s against 36 s. SQLite (ELF): 0.41 s against 94 s. SQLite (PE): 0.47 s against 4.2 min. OpenTTD: 6.4 s against 27 min. Godot editor: 28 s; Ghidra produced no text after 6 h 28 min.">
</picture>

## What it produces

`sqlite3_str_append` from SQLite 3.54.1 (public domain), the original source:

```c
SQLITE_API void sqlite3_str_append(sqlite3_str *p, const char *z, int N){
  assert( z!=0 || N==0 );
  assert( p->zText!=0 || p->nChar==0 || p->accError );
  assert( N>=0 );
  assert( p->accError==0 || p->nAlloc==0 || p->mxAlloc==0 );
  if( p->nChar+N >= p->nAlloc ){
    enlargeAndAppend(p,z,N);
  }else if( N ){
    assert( p->zText );
    p->nChar += N;
    memcpy(&p->zText[p->nChar-N], z, N);
  }
}
```

`fast-decomp decompile sqlite-gcc-O2-stripped --address 0x36fd0` on a stripped `gcc -O2`
build (no symbols, no debug information; the comment header is cut):

<!-- run-corpus: cp "$FD_CORPUS/bin/sqlite-gcc-O2-stripped" . -->
<!-- output-corpus: fast-decomp decompile sqlite-gcc-O2-stripped --address 0x36fd0 -->
```c
struct s_36fd0_0 { /* likely: the fields this function accesses */
    uint8_t _pad_0x0[8];
    uint64_t f0x8_64; /* pointer */
    uint32_t f0x10_32;
    uint8_t _pad_0x14[4];
    uint32_t f0x18_32;
} __attribute__((packed));
_Static_assert(sizeof(struct s_36fd0_0) == 28, "");

// 0x36fd0 sub_36fd0 (36 bytes)
// likely: the result (heuristic)
uint64_t sub_36fd0(struct s_36fd0_0 *a1, void *a2, uint64_t a3)
{
    uint64_t v1;
    uint32_t v2;

    v1 = a1->f0x18_32;
    v2 = a3 + v1;
    if (v2 >= a1->f0x10_32) {
        return sub_36f90(a1, a2, a3) /* likely */;
    }
    if ((uint32_t)a3 != 0) {
        a1->f0x18_32 = v2;
        return memcpy(v1 + a1->f0x8_64, a2, (int64_t)(int32_t)a3);
    }
    return v1;
}
```

The structure layout, the comparison and the copy are recovered; what is a guess says so
(`likely`): here the result, which is wrong (the function is `void`; `rax` happens to hold a
value, and callers outside the program could use it). Three commands record what a reader
worked out, in a project directory next to the binary:

<!-- corpus -->
```sh
fast-decomp project init sqlite-gcc-O2-stripped
fast-decomp annotate sqlite-gcc-O2-stripped types --decl "struct sqlite3_str { void *db; char *zText; uint32_t nAlloc; uint32_t mxAlloc; uint32_t nChar; uint8_t accError; uint8_t printfFlags; };"
fast-decomp annotate sqlite-gcc-O2-stripped func 0x36fd0 --name sqlite3_str_append --sig "void sqlite3_str_append(struct sqlite3_str *p, const char *z, int32_t N)"
```

after which the same command prints:

<!-- output-corpus: fast-decomp decompile sqlite-gcc-O2-stripped --address 0x36fd0 -->
```c
struct sqlite3_str; /* the project's type (declared in types.h); members used here: zText, nAlloc, nChar */

// 0x36fd0 sqlite3_str_append (36 bytes)
void sqlite3_str_append(struct sqlite3_str *p, const char *z, uint64_t N)
{
    uint64_t v1;
    uint32_t v2;

    v1 = p->nChar;
    v2 = N + v1;
    if (v2 >= p->nAlloc) {
        sub_36f90(p, z, N) /* likely */; return;
    }
    if ((uint32_t)N != 0) {
        p->nChar = v2;
        memcpy(v1 + p->zText, z, (int64_t)(int32_t)N); return;
    }
    return;
}
```

`N` stays 64 bits wide because the machine code adds all of `rdx` before truncating; a
declaration changes names and types, never what the text says the code computes.

A C++ method of the Godot 4.3 editor (`Godot_v4.3-stable_win64.exe`, the official release,
built with mingw, 133 MB, no symbols, no PDB). Its source (`scene/gui/control.cpp`, MIT license,
Copyright (c) 2014-present Godot Engine contributors, Juan Linietsky, Ariel Manzur):

```cpp
void Control::_update_minimum_size_cache() {
	Size2 minsize = get_minimum_size();
	minsize = minsize.max(data.custom_minimum_size);

	data.minimum_size_cache = minsize;
	data.minimum_size_valid = true;
}

Size2 Control::get_combined_minimum_size() const {
	ERR_READ_THREAD_GUARD_V(Size2());
	if (!data.minimum_size_valid) {
		const_cast<Control *>(this)->_update_minimum_size_cache();
	}
	return data.minimum_size_cache;
}
```

fast-decomp's text for the function at `0x142563820` (from `serve`, the whole program analysed;
the comment header is cut):

<!-- output-big: echo '{"id":1,"op":"decompile","address":"0x142563820","facts":false}' | fast-decomp serve "$FD_CORPUS/big/godot-win64.exe" 2>/dev/null | python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["result"]["text"])' -->
```c
// 0x142563820 Control__get_combined_minimum_size (334 bytes)
// likely: the result (heuristic)
uint64_t Control__get_combined_minimum_size(struct Control *this)
{
    uint64_t v1;
    uint128_t v2, v3;
    uint64_t local_30;
    uint64_t local_28;
    uint64_t local_20;

    if (*(uint64_u *)sub_145694570(&g_14581fce0) == 0) {
        if (*(uint8_t *)sub_145694570(&g_145814ca0) == 0 && (this->f0x2d5_8 & 0x40) != 0) {
            sub_1423902c0(&local_28, this);
            local_20 = 0;
            sub_1447a5c70(&local_20, "This function in this node (%s) can only be accessed from either the main thread or a thread group. Use call_deferred() instead.");
            sub_14003cd00(&local_30, &local_20, &local_28);
            sub_1447ddb30("get_combined_minimum_size", "scene/gui/control.cpp", 1689, "Condition \"!is_readable_from_caller_thread()\" is true. Returning: (Size2())", &local_30, 0, 0);
            sub_140022a90(&local_30, local_30);
            sub_140022a90(&local_20, local_20);
            sub_140022a90(&local_28, local_28);
            return 0;
        }
    }
    if (this->f0x580_8 == 0) {
        v1 = this->vt->vf90_get_minimum_size(this) /* likely */;
        this->f0x580_8 = 1;
        v2 = this->f0x5a4_64;
        v3 = v_fcmp_olt32x4(v2, (uint128_t)v1);
        this->f0x578_64 = (~v3 & v2) | ((uint128_t)v1 & v3);
    }
    return this->f0x578_64;
}
```

The name and the class come from the program itself: the error-reporting call passes
`"get_combined_minimum_size"` and the source file (a name marked `likely` in the header), and
the function sits in slot 91 of the vtable that the RTTI names `Control`. `this` is typed
with the class layout recovered from the whole program; the inlined
`_update_minimum_size_cache` shows its virtual call to `get_minimum_size` through the vtable
slot, the flag `minimum_size_valid` at offset `0x580`, `custom_minimum_size` at `0x5a4`, the
lane-wise maximum of the two floats of `Size2`, and the cache at `0x578`. The thread guard
macro is expanded as the compiler expanded it.

## What is different

**It does not state what the code does not do.** Each fact in the output has one of three
statuses: *proven* from the machine code (under a short list of premises), *likely* (a
heuristic, printed as such: `/* likely */`, `// likely: ...`), or *asserted* by the user's
project. Likely and asserted facts change names and types only, never the computation the text
shows. What is not understood is printed as an unknown instead of being dropped or guessed: an
instruction without semantics becomes `__unknown("unlifted fld", ...)` with the registers it
reads and writes, an unresolved indirect jump stays `__indirect_jump(...)`, a value a callee may
have destroyed reads as `__clobbered_rdx`. The nine premises (callees follow the calling
convention; the floating-point environment and the direction flag have their ABI defaults;
calls return to their caller with its frame intact; code is not self-modifying and read-only
memory does not change; pointers not derived from the stack pointer do not reach the function's
private stack slots; unused loads may be dropped; callees touch only their own stack arguments;
the stack-protector check passes) are listed with their exact scope in
[the validity guide](docs/guide/validity.md); a function that visibly breaks one is flagged.

How this is tested (on random inputs, which finds differences but proves nothing; the
[validity guide](docs/guide/validity.md) says what the checks can and cannot show):

- **The lifter against the CPU** (test suite, `cargo test -p fd-x86`): every instruction form
  the lifter handles that the test machine can execute (1,560 instruction codes, pinned in
  `crates/fd-x86/tests/lifted_codes.txt`) is run natively and in the IR interpreter on random
  states, and registers, flags, memory and faults are compared. Not compared against the CPU:
  instructions the harness cannot run (`cpuid`, `rdtsc`, `xgetbv`, `rdrand`, `hlt`, `int n`:
  their IR is checked against hand-written expectations), a few the test machine lacks, and the
  inner function of intrinsics (AES, CRC32, ...), whose operands and results are checked while
  the CPU computes the function ([details](docs/internals/X86.md#coverage)).
- **The per-function checks**: the IR verifier after every stage; the IR before and after
  simplification, and before and after the stack analysis, run in the interpreter on random
  states with the traces compared; the structural check of each function's summary; the region
  tree that decides the printed control flow (checked in every run: a tree that fails is never
  printed); and the statement tree the C text is printed from, run against the IR the same way.
  The printer itself is tested separately: generated functions are printed, compiled with gcc
  and run against the IR (integer, float and 128-bit lane operations, memory; not the 256-bit
  AVX values, whose helpers are not defined).
- `fast-decomp selfcheck BIN` runs the per-function checks on every function of a binary. On
  the 29 x86-64 binaries of the test corpus (862,105 functions, from SQLite, Lua and zlib built by
  gcc, clang and mingw to OpenTTD, the Godot editor, node, zig and bun, and six MSVC programs
  without their PDBs), 4 random states each,
  it reports no failure and no internal error ([STATUS.md](docs/STATUS.md#validity), measured on
  the machine below).

**It is fast.** Whole-program runs, all stages, the text of every function produced
(`fast-decomp bench --jobs 6`, one run each, 6-core x86-64 VM (Intel, Haswell generation, no
SMT), 11 GB RAM, Linux, otherwise idle):

| Binary | File | Functions | Time | Peak memory |
| --- | ---: | ---: | ---: | ---: |
| SQLite 3.54.1 with a small driver (gcc -O2, ELF) | 1.2 MB | 1,646 | 0.37 s | 90 MB |
| OpenTTD 14.1 (MSVC, PE) | 15 MB | 112,898 | 3.9 s | 411 MB |
| node 24.22 (ELF, C++) | 127 MB | 104,144 | 14.8 s | 1,175 MB |
| Godot 4.3 editor (mingw, PE, C++) | 133 MB | 137,813 | 22.6 s | 1,123 MB |

The output is byte-identical for any number of threads. Writing the files of an `export` adds
the time to write them (Godot's text is 0.81 GB). Per-stage figures for these and the
other corpus binaries are in [STATUS.md](docs/STATUS.md); the latest checks and readability
work cost 2.5 to 10 % of the wall time on these four, more on Lua
([PERF.md](docs/internals/PERF.md#8-what-the-un-threading-fix-and-the-readability-packages-cost-2026-11-25)).

**It is built for agents.** What a reader learns goes into a *project*, a directory of plain
text next to the binary (names, prototypes, C types, comments) that every command applies; it
starts with an `AGENTS.md` written for that binary. `fast-decomp serve` analyses the whole
program once and then answers JSON requests from memory, with exactly the text a full export
would write; `fast-decomp mcp` offers the same operations as Model Context Protocol tools.
Measured with `scripts/serve_bench.py` on the machine above:

| | SQLite | Godot |
| --- | ---: | ---: |
| start (whole program analysed) | 0.38 s | 23.1 s |
| memory after start | 25 MB | 692 MB |
| `decompile` one function, median / p99 | 0.53 / 6.0 ms | 1.1 / 8.8 ms |
| `xrefs` of an address, median | 0.13 ms | 0.83 ms |
| rename a function, then read its new text | 3.6 ms | 214 ms |

## Quick start

Requirements: Rust 1.100 (the repository's `rust-toolchain.toml` selects it through rustup) and
a C compiler for the example program; tested on Linux x86-64.

Clone `https://github.com/DimitriFourny/fast-decomp`, then in the checkout:

```sh
cargo build --release                       # about a minute on 6 cores
export PATH=$PWD/target/release:$PATH
cc -O2 -o demo crates/fd-cli/tests/project_fixture.c    # a small program to try it on

fast-decomp functions demo --name list      # address, size, instructions, name, flags
fast-decomp decompile demo --function list_sum           # one function, C, to standard output
fast-decomp export demo --out demo-decomp   # every function in its own file, plus index files
fast-decomp project init demo               # demo.fdproj/, with an AGENTS.md for this binary
fast-decomp annotate demo types --decl "struct node { int32_t key; int32_t flags; struct node *next; };"
fast-decomp annotate demo func 0x12c0 --name sum_keys --sig "int32_t sum_keys(struct node *list)"
fast-decomp decompile demo --function sum_keys           # the names and the type, everywhere
echo '{"id":1,"op":"callers","function":"sum_keys"}' | fast-decomp serve demo
```

`0x12c0` is the address `functions` printed for `list_sum` with the compiler used here; use the
one your build prints. [Getting started](docs/guide/getting-started.md) explains each step and
the files an export writes; [working with an agent](docs/guide/agents.md) shows a session, an
MCP client configuration and an agent loop.

## What it does not do

- AArch64 is not decompiled (Mach-O arm64 files are only loaded and described).
- x87 floating point and AVX-512 instructions are not lifted: each is an explicit `__unknown(...)`
  effect bounded by the registers it touches (MMX likewise).
- C++ exception handlers are shown as separate functions (funclets, landing pads) and calls,
  not as `try`/`catch` in their parent function.
- The class of the object behind a virtual call is known for about a quarter of the call sites
  of a large engine (Godot: 13,014 of 53,637); the others print as `VCALL(p, slot)`.
- Heavily optimised code keeps `goto`s where structuring cannot express the control flow, and
  code that several exits share is written once behind a label rather than copied into each
  (Godot: 224,034 `goto`s for 137,813 functions; more than Ghidra prints on Lua and OpenTTD).
- The output is pseudocode, not source that recompiles: declarations of callees and globals are
  missing in places.
- Classes without virtual methods are not recovered as classes: their functions are only grouped
  by the structure they share (`structs.tsv`), and most are in no group.
- Statically linked library code is named only for the runtime builds fast-decomp has signatures
  for (Microsoft's C and C++ runtimes of four toolset versions); for another build few functions
  get a name, and `fast-decomp libsig build` makes signatures from any program that has a PDB.
- C++ built with MSVC is measured against the PDBs and sources of six programs
  ([MSVC-GROUND-TRUTH.md](docs/MSVC-GROUND-TRUTH.md)); independent reviewers still found wrong
  statements there in 6 of 60 functions (in Ghidra's text: 39), mostly about call arguments,
  before the latest fixes to those.
- Heuristics (names from strings, inferred class hierarchies, results, pointer kinds) are marked
  `likely` and can be wrong.

## Compared with Ghidra

Ghidra 12.2's import, analysis and decompile-all against `export` ([the benchmark](docs/BENCHMARK.md):
Ghidra measured on 2026-11-24, fast-decomp at commit `6ce5878`); memory: the peak with the page
cache of the text written, in parentheses the anonymous memory:

| | Ghidra: wall time, memory, functions with text | fast-decomp |
| --- | --- | --- |
| SQLite (gcc -O2, ELF) | 94 s, 1.9 GB, 1,077 | 0.41 s, 97 MB, 1,646 |
| OpenTTD 14.1 (MSVC) | 27 min, 5.4 GB (4.9), 44,851 (one decompiler thread: six exceeded 8 GB) | 6.4 s, 1.0 GB (0.3), 112,712: 44,775 in common, the others mostly leaf functions of a few instructions |
| Godot 4.3 editor (mingw) | no text: one run hit the 8 GB cap, another stopped on an internal error after 6.5 h of analysis | 28 s, 2.5 GB (0.9), 137,813 |

In 30 functions read against their source, Ghidra printed 9 wrong statements (all missing call
arguments), fast-decomp's current text none (its first measurement had 6, [since
fixed](docs/BENCHMARK.md#defects-this-benchmark-found-in-fast-decomp)). Model reviewers shown
both texts under neutral labels: before an un-threading fix and three readability packages they
preferred Ghidra's text in 10 of 14 functions; on the same 14 afterwards, fast-decomp's in 5,
Ghidra's in 4, neither in 5; on 20 fresh functions, fast-decomp's in 15 and Ghidra's in 3, with
22 wrong statements in Ghidra's text and none in fast-decomp's ([small samples, one
reviewer each](docs/BENCHMARK.md#independent-reviews)). Ghidra is ahead elsewhere: fewer tokens, fewer
lines and `goto`s on some inputs, fewer values for `void` functions, library functions named by
their bytes for more toolsets (fast-decomp has signatures for four MSVC versions), many
architectures. Not measured: readability judged by people.

## Relation to open-decomp

fast-decomp continues [open-decomp](https://github.com/DimitriFourny/open-decomp) (TypeScript)
with the same pipeline idea (lift to a typed IR, SSA, analyses, structuring, C-like text, explicit
unknowns) and a different architecture: one whole-program pass in parallel instead of per-function
analysis on demand with a cache. Its speed and the share of functions it decompiles were measured
against open-decomp on the same binaries; the readability of the two outputs was not compared
blind. open-decomp still has what this one lacks: AArch64 Mach-O decompilation, a Python-like
output dialect, and Objective-C and Swift metadata.

## Documentation

[docs/README.md](docs/README.md) is the index. In short:

- Guide: [getting started](docs/guide/getting-started.md), [reading the output](docs/guide/reading-output.md),
  [projects](docs/guide/projects.md), [agents](docs/guide/agents.md),
  [validity](docs/guide/validity.md), [limits and troubleshooting](docs/guide/troubleshooting.md).
- Reference: [commands](docs/reference/CLI.md), [session protocol](docs/reference/SERVE.md),
  [project format](docs/reference/PROJECT.md).
- For contributors: [architecture](docs/ARCHITECTURE.md), [contributing and the test corpus](docs/CONTRIBUTING.md),
  [status](docs/STATUS.md), the [internals](docs/README.md#internals) of each stage.

## License

[MIT](LICENSE). Dependencies and the library data derived from system headers keep their own
licenses: [third-party notices](docs/THIRD-PARTY-NOTICES.md).
