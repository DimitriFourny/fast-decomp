# fd-discover: functions, control flow, call graph

`fd-discover` turns an `fd_image::Image` (x86-64 PE or ELF) into a `Program`: every function it can
find with its block graph, the direct call graph, the call sites that go to imports, per-function
`noreturn`, diagnostics and counters. It is the first stage that touches every byte of the code, so it
is parallel and its result does not depend on the number of threads. Code: `crates/fd-discover/src/`.

```rust
let options = Options { noreturn_import: &|name, lib| library.is_noreturn(name, lib), ..Options::default() };
let program = discover(&image, &options)?;          // Err(UnsupportedArch) for a Mach-O arm64 image
for f in program.functions() {                       // by entry address; ids are dense
    f.graph(&mut builder, &mut graph)?;              // fd_core::FuncGraph, into reused buffers
}
```

`cargo run --release -p fd-discover --example discover_stats -- FILE [--threads N] [--repeat N]
[--no-hints] [--no-pointers] [--no-gaps] [--proven-tables-only] [--functions] [--diagnostics]
[--unresolved] [--indirect] [--check]` prints the counters, the time per phase and a fingerprint of the
`Program`; `--check` rebuilds every graph and decodes every block against the image.

## Data model

`Program` is plain data in a handful of program-wide arrays (no reference to the image, `PartialEq`,
`fingerprint()` for comparing runs).

- **Functions**, sorted by entry, `FuncId` = position. `Function` accessors: `entry()`, `name()` (the raw
  symbol or export name at the entry; `None` → the consumer prints `sub_<hex>`), `source()` (the strongest
  evidence: `EntryPoint`, `User`, `Export`, `Symbol`, `UnwindHint`, `ImportStub`, `CallTarget`,
  `SharedTail`, `Pointer`, `CodeRef`, `GapScan`), `stage()` (1: the image's own evidence and direct calls;
  2: pointer and code-reference candidates and what they call; 3: gap scan), `confidence()` (`High` for
  stage 1, `Medium` for stage 2 and shared tails, `Low` for stage 3 and for call targets whose callers
  were all cut away), `is_noreturn()`, `thunk_import()` (index into `Image::imports()` when the whole
  function is one jump through an import slot), `is_strong()`, and the flags `has_invalid_code`,
  `has_unknown_flow`, `has_unresolved_jump`, `has_dangling_exit`, `has_unproven_table`, `overlaps_other`.
- **Graphs.** A function is stored as 16-byte block records and 8-byte call records in the program-wide
  arrays (godot: 3.0 M blocks and 2.0 M call sites in 64 MB, against about 350 MB as `FuncGraph`s).
  `Function::graph(&mut FuncGraphBuilder, &mut FuncGraph)` materialises the `fd_core::FuncGraph`
  (docs/CORE.md) into buffers a worker reuses; it costs a sort of already sorted blocks and one binary
  search per edge. `block_ranges()`, `call_sites()`, `code_size()`, `num_blocks()` read the records
  directly.
- **Call graph**, CSR: `program.callees(id)` and `program.callers(id)` give sorted `CallEdge`s
  (`function()`, `is_tail()`). A tail edge is a jump, conditional jump or fall-through into the other
  function. Calls to addresses that are no function, indirect calls and calls through import slots have
  no edge.
- **Imports.** `program.import_at(site)` is the import a call or jump instruction goes to: a
  `call [rip+slot]` / `jmp [rip+slot]` through an import slot (IAT entry, GOT entry), or a direct call of
  an import thunk (ELF PLT entry, PE `jmp [rip+IAT]` thunk). A direct *jump* to a thunk is an ordinary
  tail call of the thunk function, whose `thunk_import()` names the import. `import_sites()` lists all.
- **Diagnostics** (`fd_core::Diagnostic`, by address) and **`Stats`**: functions by source, blocks,
  instructions in the graphs and decoded in total, call and import sites, jump tables (and how many have
  no proven bound), unresolved indirect jumps (fed by a table load / others), invalid and unknown-flow
  blocks, and where the executable bytes went: `bytes_in_functions`, `bytes_padding`, `bytes_data`,
  `bytes_unreached` (inside the range an unwind record or sized symbol gives a known function, but on none
  of its static paths: landing pads, code after noreturn calls, cases of an unresolved table),
  `bytes_unreachable` (after a noreturn call, outside such ranges), `bytes_linker_stubs` (the lazy-binding
  half of an ELF PLT), `bytes_unexplained`.

What the graph says, beyond docs/CORE.md:

- `TailCall { target: Some(t) }`, `CondTailCall`, `FallOut`, `CondFallOut` name an address that is
  normally a function entry. When the function has `has_dangling_exit`, some such address is not: it
  lies in the middle of an instruction, in undecodable bytes, or (for a stage 2/3 function) inside a
  function found earlier, which later functions never split. No call-graph edge exists for it.
- `TailCall { target: None }` is only used for a jump through an import slot. Every other indirect jump
  that is not a proven table is `IndirectJump`; most are tail calls through function pointers, which
  discovery does not try to prove (it would need the stack depth).
- A jump table with `bound_proven == false` is a heuristic (see *Jump tables*).
- `Trap` covers `ud2`-like traps and `int3`/`hlt`; only the former make a function `noreturn`.

## Algorithm

One function is explored at a time by `Explorer::explore(entry)`, a *pure function* of the entry and a
read-only context (the image, the set of known entries, the set of known noreturn functions). The driver
runs explorations of many functions in parallel (`rayon`), merges their results in address order, and
between such rounds runs passes that change the context. That is the whole concurrency model: no shared
mutable state during a round, except bitmaps written only with `fetch_or`, whose final content is
order-independent. Hence the determinism.

```
seeds ─▶ settle ─▶ pointer candidates ─▶ settle ─▶ gap scan ─▶ settle ─▶ Program
settle:  explore dirty functions (new call targets become functions) until none is left, then
         stale entries → fragments → shared code → noreturn; any pass that changes something
         queues the affected functions and the loop starts over
```

### Seeds and evidence

Every entry carries the strongest *evidence* found for it:

| Evidence | Sources | Meaning |
| --- | --- | --- |
| `Strong` | image entry points, exports, `Options::extra_entries`, function symbols, import stubs declared by the image, control-flow-guard / function-start tables, ifunc resolvers, **targets of direct calls** | a function start whatever leads to it |
| `Hinted` | a PE `.pdata` entry or ELF FDE whose frame at its first instruction is that of a function entry; code that two functions were found to share | a function, unless a proven jump table of exactly one function targets it |
| `Weak` | a `.pdata` entry / FDE flagged `FRAME_AT_START` or `CHAINED` by `fd-image`; a symbol named `*.cold` / `*.cold.N` (and any unwind record at its address); pointer, code-reference and gap candidates | a fragment unless the jump structure says otherwise |

`FRAME_AT_START` is the fact that makes fragments recognisable without symbols: an FDE whose first
call-frame instruction redefines the CFA, or a PE unwind record with codes and a zero-length prologue,
describes code that runs with a frame already set up. Code entered by a call or tail jump starts with
only the return address on the stack, so such a range is a part split off a function (gcc's `.cold`
sections: 32 of 33 in `sqlite-gcc-O2`, 3,862 `.pdata` entries in godot). A cold part of a frameless
function has an ordinary record and is `Hinted`.

Seeding order is entry points, user entries, exports, image stubs, symbols, unwind hints; an entry keeps
the best source and the strongest evidence it ever got.

### Exploring one function

Recursive descent from the entry. Straight-line *runs* are decoded until a terminator or a boundary;
jump targets are queued; runs are cut into blocks at every jump target at the end. Per instruction the
explorer decodes (iced-x86), compares the end address with a precomputed boundary, sets one bit and
dispatches on the flow kind; nothing is allocated.

- **Boundaries of a run**: an instruction of this function already decoded there (→ `Fallthrough`),
  the entry of another function (→ `FallOut`), a data range (→ `Unknown`, diagnostic), the end of the
  executable range (→ `Unknown`), and for stage 2/3 functions a byte owned by an earlier function
  (→ `FallOut`, dangling). An instruction that would *overlap* a boundary is not part of the function:
  the block ends before it as `Unknown` with a diagnostic. Instructions never overlap inside a function.
- **Direct jump** to the entry of another function → `TailCall` / `CondTailCall`; to anything else in
  executable memory → an edge inside the function; outside executable memory → `Unknown`.
- **Conditional jump** whose next address is another function's entry → `CondFallOut`; if both ways
  leave the function → `Unknown` (no block end can say it).
- **Jump whose target has no block** (inside one of this function's instructions, or undecodable at its
  first byte) → the jump becomes an exit to that address (`TailCall` / `CondTailCall`, dangling,
  diagnostic).
- **Bytes that do not decode** end the block as `Invalid`; the block's `end` is the address of those
  bytes. The first byte of a function not decoding leaves no block: the function is dropped with an
  `invalid-instruction` diagnostic.
- **Calls** do not end a block, unless the callee is known not to return (`NoReturnCall`).
  `call next-address` is recorded as a call site without target. A call through a constant, non-writable
  pointer slot (`call [rip+x]` where `x` is a relocated pointer in read-only or RELRO memory) is a direct
  call of what the slot holds; the same for jumps.
- `ret` → `Return`; `retf`/`iret`/`sysret` → `Unknown`; `ud2`/`ud0`/`ud1`/`int 0x29` → `Trap`
  (never continues); `int3`/`int1`/`hlt` → `Trap` (a debugger may continue: no noreturn evidence);
  `syscall` and other `int n` continue.
- **Cut-offs** (with a `size-cutoff` diagnostic): 16 M instructions per function; a run longer than 8 MiB
  is split into `Fallthrough` blocks.

### Function boundaries

Applied in this order whenever functions changed, each pass re-exploring only the functions it names:

1. **Stale entries.** A function whose blocks contain the entry of another function (it was explored
   before that entry was known) is explored again; it now stops there. *Cost:* a binary search per
   function against the entries added since the last check, then a bit-range test per block of the few
   candidates.
2. **Fragments.** A `Weak` entry that is never called, whose address is not taken (it is the target of
   no pointer in data and of no `lea`/immediate in explored code), and that exactly one *other* function
   jumps to (jump, conditional jump, fall-in, or a jump table blocked by it) is removed as an entry; the
   jumping function is explored again and absorbs it. A `Hinted` entry is merged only through a jump
   table: if a table of function F is sound except that some targets are entries, and each of those
   fragments is referenced by F alone, they are part of F (the default case gcc moved to a frameless
   `.cold` part). All fragments blocking one table merge together or not at all. A direct call makes any
   entry `Strong`, permanently.
3. **Shared code.** All blocks are marked in a bitmap; a byte marked twice is shared by two functions.
   For each sharer the *heads* are the addresses where its own code enters shared bytes: the target of a
   jump from an instruction that is not shared, or the first shared byte it runs into. Heads become
   functions (`SharedTail`, `Hinted`), the sharers are explored again and now exit to them. So **every
   instruction belongs to one function**: code jumped to from two functions is a function, code jumped to
   from one function is part of it. A head must be an instruction boundary in every function containing
   it; where two functions decode the same bytes at different boundaries nothing is done and both get
   `overlaps_other` and a diagnostic. *Cost:* only functions explored since the last check are marked
   (the bitmap is kept up to date by releasing a function's old blocks); the full rebuild happens only
   when an overlap was found.
4. **noreturn** (below).

Functions of a later stage never change earlier ones: for them the bytes owned by earlier functions are
boundaries (a jump into such bytes is a dangling exit), and a call from them into the middle of an
earlier function creates no function (`Stats::interior_calls`).

The evidence order of the brief is implemented as: hints and symbols decide what is `Strong`, `Hinted` or
`Weak`; call targets are `Strong`; the jump structure decides the rest (2 and 3).

### noreturn

Seeds: `Options::noreturn_import(name, library)` for imports (asked once per import), and optionally
`Options::noreturn_symbol(name)` for functions defined in the image. The image's import stubs and every
`jmp [rip+slot]` thunk of a noreturn import (found by one scan of the code for the encoding) are known
before the first exploration, so `call abort@plt` ends its block at once.

Inference: a function is noreturn when no path from its entry reaches a `Return`, an `IndirectJump`, an
`Unknown` or `Invalid` end, a breakpoint-like trap, or a tail transfer to something not known noreturn,
where a call of a known noreturn function (or **of the function itself**) ends its path. Proven
functions are added and the functions that call or jump to them are evaluated again, to a fixpoint. The
self-call rule is sound: the first activation to return would need a path that does not pass an inner
activation's return. Mutually recursive noreturn functions are not proven.

A function with code in a range whose unwind record names a handler (PE `HANDLER`, ELF `LSDA`) is never
*inferred* noreturn: the unwinder can enter it at a landing pad that no static edge reaches. If the
unwind tables could not be read, no function that makes calls is inferred noreturn.

**Ordering.** Callers are explored optimistically (calls return). After the fixpoint, exactly the
functions that still continue after a call to a newly proven function are explored again; they shrink.
Code that was only reachable through such a continuation is released; if it lies in a known function's
range it is counted as `bytes_unreached`, otherwise the gap scan sees it and, because it directly follows
a noreturn call, counts it as `bytes_unreachable` instead of making a function of it.

*Complexity:* the first round evaluates every function once (a walk over its block records, no
decoding). A reverse index (callee → callers, one parallel sort) is built only in a settle iteration in
which something was proven; later rounds touch only callers of newly proven functions. Re-exploration is
one decode of each affected caller. godot: 504 noreturn functions, 4 inference runs, 0.1 s.

### Jump tables

At an indirect jump the explorer takes the jump's block and the chain of *sole predecessors* above it
(at most 16 blocks / 2 KiB; the function entry ends a chain because the caller precedes it) and replays
it over a small symbolic domain (`x86_tables.rs`): constants, opaque symbols, zero/sign extension, sums,
shifts, and loads that remember the form of their memory operand. Conditional jumps on the chain give
upper bounds to the value they compared (`ja`/`jae`/`jb`/`jbe`, `je`, and the signed forms when the
value is known not to be negative); a low-bit `and` and a zero extension are bounds too. Memory read
twice is the same value while no store could have changed it; a store to a frame slot at a constant
offset from the stack pointer does not change memory addressed without the stack pointer and vice
versa (**premise P6, used without an escape check**); a call clobbers the caller-saved registers
(premise P1) and all memory knowledge.

The jump target must then have one of these forms; `T`, `B` are constants and the table bytes must be
file-backed in a mapping that is not writable (read-only or RELRO):

| Shape | Code | `EntryEncoding` |
| --- | --- | --- |
| absolute | `jmp [T + i*8]`, or the same through a register | `absolute(8)`; with relocations every entry must be a pointer slot (`image.pointer_slot`), without them it is the raw 8 bytes |
| offsets (gcc/clang PIC, mingw) | `lea r,[rip+T]; movsxd x,[r+i*4]; add x,r; jmp x` | `relative(4, T)` |
| image-relative (MSVC) | `lea r,[rip+ImageBase]; mov e,[r+i*4+rva]; add x,r; jmp x` | `{4, unsigned, base: ImageBase}` |
| two-level | index `i = zext(byte_or_word [T2 + j])`, bound on `j`, no check on `i` | of the second table; targets are flattened, one per `j`; `load_va` is the instruction reading `T2` |
| unoptimised | selector in a stack slot, `lea r,[i*4]`, `cdqe` | as the table |

**Proof obligations** for a table with `bound_proven`: (1) the target is exactly one of the forms,
evaluated over the chain; (2) the index has a bound from a guard on the chain, or a bound from a mask or
zero extension for which *every* entry is a plausible target; (3) every entry is file-backed,
non-writable, and decodes to a *plausible target*: executable, not in a data range, not the entry of a
`Strong` function, not inside an instruction this function already decoded, and its first instruction
decodes. One implausible entry under a guard refutes the reading of the code: nothing is claimed.
`load_va` is the instruction that reads the entry; the selector is its index operand.

When the chain does not determine a register the proof needs (a table base loaded once at the function
entry, an index zero-extended in another block), a forward must-analysis over the function's current
blocks gives per-register facts at the chain start: constant, "only the low *n* bits set", or unknown;
calls keep callee-saved registers (P1). This is how the Lua VM (`lea r13,[rip+disptab]` in the prologue,
`jmp [r13+rax*8]` at five places) and clang's loop-hoisted table bases are resolved. Functions above
200,000 blocks get no such facts.

A proof made while the function is still being explored can rest on a chain that later gets another
predecessor. So after exploration every resolved jump is proven again on the final blocks; if a proof
changed, the function is explored again with the new proofs in place from the start (at most 4 times,
then once without tables, with a diagnostic). Example: zlib's `inflateBack` dispatches the first time
with a constant state (one target, a constant jump); only behind it is the loop edge that makes the
dispatch a 19-entry table.

**Tables the code does not bound** (`Options::unproven_tables`, default on; a heuristic and marked as
one). A switch whose default the compiler knew to be unreachable, a computed goto over a label array,
or a guard that discovery cannot connect to the index leaves obligation (2) open. Then the table is taken
to end before the first entry that is not a *strictly* plausible target: within the function's own
stretch of code (from its entry to the next function entry, at most 4 MiB), on an instruction boundary
of the straight decode from the entry, not a function entry; and at the next table of the same function
that is already known; at most 1,024 entries, at least 3. Such a table has `bound_proven == false`, the
function `has_unproven_table`, and a `heuristic` diagnostic names the jump. What can be wrong: the table
may be cut short (the next real entry looked implausible) or run on into data that happens to hold
plausible entries; a lifter must treat a selector at or beyond the entries as leading to an unknown
place. With the option off these jumps stay `IndirectJump`.

A table whose targets include entries of `Weak`/`Hinted` functions stays unresolved in that exploration
and reports them; the fragment pass decides (see *Function boundaries* 2). Recovered tables that lie in
executable memory become data ranges for the later stages.

### Pointer candidates (stage 2)

Candidates are the executable targets of the image's pointer slots, or, in an image without relocations,
of every aligned 8-byte word in non-executable file-backed memory; and the addresses explored code
materialises (`lea r,[rip+x]`; in an image without relocations also `mov`/`push` immediates). A candidate
must be unclaimed, no entry, outside every range an unwind record or sized symbol gives a known function,
not start with padding, and (image without relocations only) be 16-byte aligned or directly follow
claimed code, `ret`, `int3`, `nop` or a zero byte. It is then followed for up to 2,048 instructions with
earlier functions as boundaries and rejected at the first undecodable byte, unfollowable transfer or
instruction that compiled user-mode code does not contain (port I/O, privileged and far-control
instructions, a zero-byte `add`). Accepted candidates become `Weak` entries (`Pointer` / `CodeRef`) and
the function set is settled again; rounds repeat until nothing is accepted (at most 8).

### Gap scan (stage 3)

The executable bytes no function owns, minus data ranges, linker stub sections (`.plt*`, `.iplt`), known
function ranges and bytes rejected before, are walked gap by gap in parallel, each gap front to back:
padding (`int3`, zero bytes, `nop` forms, `ud2`, `lea r,[r+0]`) is skipped; the first other byte is a
candidate, explored in full with earlier functions and the candidates already accepted in this gap as
boundaries. A clean candidate is accepted (`GapScan`, lowest confidence) unless it directly follows a
call proven not to return (unreachable code: counted, not a function). A rejected candidate skips its
whole first run, because a start at any later instruction of that run reaches the same code. Rounds
repeat until nothing is accepted.

## Complexity

With *n* instructions, *b* blocks, *f* functions: an exploration is linear in the code it decodes plus
`O(blocks log blocks)` for cutting runs into blocks; a jump-table proof decodes at most 2 KiB, a
register-fact analysis decodes the function once per register (cached per exploration). The driver's
passes are `O(f)` or `O(blocks of the functions explored since the last pass)` except the shared-code
rebuild (`O(b)`, only on an overlap), the reverse call index for noreturn (`O(calls log calls)`, only
when something was proven) and building the `Program` (`O(b)`). Instructions decoded in total, as a
multiple of the instructions in the final graphs: godot 1.12, node 1.30, zig 1.10, sqlite 1.20; bun
(almost no hints, so most code is first met as a candidate) 4.0.

Memory: the explorer's per-function state is a paged bitmap (1 bit per code byte, only touched pages)
and a few vectors, all reused. Program-wide: bitmaps of 1 bit per executable byte (entries, strong
entries, owned bytes, frozen bytes, a few more), the per-function records, and the final arrays.

## Measured results

6-core x86-64 VM shared with other jobs, release profile, `discover_stats` through `tools/heavy`, file in
the page cache. Wall time is the best of 3 runs (20 for sqlite); the machine was loaded while measuring,
so the multi-thread numbers are upper bounds.

MEASURED_TABLES

## Known misses and limits

- **Indirect tail calls are not classified.** `jmp rax`, `jmp [rdi+0x48]`, `jmp [rip+global]` stay
  `IndirectJump` (sqlite: 55 to 118 per build, all of this kind when checked against `objdump`; godot:
  about 6,000). Proving them tail calls needs the stack depth at the jump; a later stage has it.
- **Guards that the chain does not connect to the index** make a table unproven instead of proven: a
  bound checked on a memory cell while the index sits in a register loaded in another block (SQLite's
  `yy_reduce`, 348 cases, in the `-Os` build), an index bounded by a loop counter (V8), a dispatch block
  with several predecessors each of which checked. The unproven-table heuristic recovers them, marked.
- **MSVC's hoisted image base** across several predecessors is covered by the register facts only when
  one write of the register reaches the jump; more complex cases stay unresolved. No MSVC binary is in
  the corpus: the image-relative and two-level shapes are tested on hand-assembled code only.
- **Unresolved tables hide code.** Blocks reached only through an unresolved jump are not in the graph.
  Inside a known function range they are counted (`bytes_unreached`) and nothing is made of them;
  without ranges (code-only images) the pointer and gap stages make functions of the case blocks.
- **Exception landing pads** are not blocks of their function: no static edge reaches them (godot: most
  of the 0.6% `bytes_unreached`). Reading the LSDA / `.pdata` handler data would add them.
- **Frameless cold parts without a symbol** (an FDE with an ordinary frame, reached by one conditional
  jump) stay separate functions, tail-called by their parent: 1 in stripped SQLite, none merged wrongly.
  The reverse error, merging a real function that is only tail-called once and has no symbol or ordinary
  unwind record, happens only without hints (22 of 1,637 SQLite functions in code-only mode).
- **Mutually recursive noreturn functions** are not proven; functions under exception handlers are
  never inferred noreturn.
- **A conditional jump both of whose ways leave the function** ends its block `Unknown`.
- **Code-only images** (bun): every result of stages 2 and 3 is a heuristic. Targets of unresolved
  absolute tables are accepted as functions; data inside code that happens to decode cleanly is too.
- **Images whose executable ranges lie beyond 2 GiB from the image base** are ignored with a diagnostic.
- AArch64 is refused (`DiscoverError::UnsupportedArch`). The instruction-set part is the `Isa` trait
  (`isa.rs`: a decoding cursor, padding, the slot-jump scan, the jump prover and block register
  effects); `x86.rs` and `x86_tables.rs` are its only implementation.
