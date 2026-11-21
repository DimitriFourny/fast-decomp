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

`Options`: `noreturn_import: &dyn Fn(name, library) -> bool` (the pipeline passes
`fd_libdata::Library::is_noreturn`; `default_noreturn_import` is a small built-in list),
`noreturn_symbol` (optional, for functions defined in the image, by name), `extra_entries` (addresses
the caller knows to be functions), `use_hints` (false: ignore symbols and unwind records, the path every
image without them takes anyway), `unproven_tables`, `pointer_scan`, `gap_scan`.
`discover_timed` also returns the time per phase.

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
  half of an ELF PLT), `bytes_unexplained`; from the stack depth (*Stack depth* below): `tail_exits`,
  `indirect_tail_calls`, `exits_on_frame` and `exits_depth_unknown` (exits at a known non-zero and at an
  unknown depth), `calls_cut` (calls taken not to return, not counting callees proven noreturn).

What the graph says, beyond docs/CORE.md:

- `TailCall { target: Some(t) }`, `CondTailCall`, `FallOut`, `CondFallOut` name an address that is
  normally a function entry. When the function has `has_dangling_exit`, some such address is not: it
  lies in the middle of an instruction, in undecodable bytes, (for a stage 2/3 function) inside a
  function found earlier, which later functions never split, or at a part merged into another function
  (only while the driver has not made that part a function again). No call-graph edge exists for it.
- `TailCall { target: None }` is a jump through an import slot (`import_at` names the import) or an
  indirect jump classified as a tail call through a code pointer: taken with the stack at its entry depth
  and through a target that has the shape of a pointer only (*Stack depth*). Every other indirect jump
  that is not a proven table is `IndirectJump`.
- A `NoReturnCall` block ends in a call of a function proven noreturn, of a noreturn import, or in a
  call that discovery *takes* not to return because what follows it runs into another function with a
  frame on the stack; the last case is a `heuristic` diagnostic unless the callee is proven noreturn too.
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
  the entry of another function (→ `FallOut`), the start of a *part* merged into another function
  (→ `FallOut`, dangling; see *Function boundaries* 2), a data range (→ `Unknown`, diagnostic), the end
  of the executable range (→ `Unknown`), and for stage 2/3 functions a byte owned by an earlier function
  (→ `FallOut`, dangling). A part merged into this function is no boundary: decoding continues into it. An instruction that would *overlap* a boundary is not part of the function:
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
- Every instruction that moves the stack pointer or sets the frame register is recorded with its effect
  (*Stack depth*); when the blocks are final, the depth analysis runs and three rules use it.

### Stack depth

`depth.rs` (ISA-neutral) and `x86.rs::stack_op`. The *depth* at an instruction is how many bytes the
stack has grown since the function was entered, the return address not counted; it is known or unknown.
A call or tail call enters a function with depth 0 (only the return address on the stack), and leaves
for another function's entry with depth 0 again (everything pushed popped, the frame released). So an
exit taken at a known non-zero depth cannot enter a function entry, and code that releases stack it did
not allocate (`add rsp, N`, `pop`, `leave` at depth 0) was not entered by a call.

**Facts.** While a run is decoded, each instruction's effect on `rsp` and `rbp` is recorded
(`StackOp`, `(address, op)` per instruction, about one in thirteen instructions): `push`/`pop`/`pushf`/
`popf` (their operand size), `sub`/`add rsp, imm`, `lea rsp, [rsp+d]`, `lea rsp, [rbp+d]`/`mov rsp, rbp`
(the stack pointer from the frame register), `mov rbp, rsp`/`lea rbp, [rsp+d]` (the frame register from
the stack pointer), `leave`, `enter n, 0`, `pop rbp`. Any other write of `rsp` (`and rsp, -16`,
`sub rsp, rax` after a stack probe, `pop rsp`, 32-bit forms, `xchg`) makes the depth unknown; any other
write of `rbp` the frame register unknown. A call does not change the depth (premise P4). Nothing is
decoded again: the analysis reads the recorded effects.

**Analysis.** A forward analysis over the function's final blocks with the state *(depth of rsp, depth of
the address in rbp)*, each known or unknown, the meet keeping a value only where both agree. The state
of a block's start changes at most twice, so the analysis is linear in blocks plus effects. It yields the
depth at the end of every block and whether some instruction leaves a known negative depth
(*underflow*). It is not run when the entry is `Strong` and no block leaves the function other than by a
return: nothing would use it.

**Depth at the entry** follows the evidence for the entry: 0 for named and called entries and for an
unwind record that describes an entry (an ordinary `.pdata` record, an FDE whose frame at its start is the
CIE's); for a PE record with `FRAME_AT_START` (a part split off a function, its unwind codes describing the
parent's frame), the size of the frame its unwind codes describe (`UWOP_PUSH_NONVOL`, `ALLOC_SMALL`,
`ALLOC_LARGE`, the save codes; gcc writes `SAVE_NONVOL rbx; ALLOC_SMALL 0x28` for a part of a function
with `push rbx; sub rsp, 0x20`); **unknown** for a frame register or a machine frame in those codes,
for chained records, for ELF `.cold` symbols and `FRAME_AT_START` FDEs (the CFA offset is not read), for
shared tails (shared code may run on several frames), and for stage 2 and 3 candidates (a stored address
is not always entered by a call: the targets of a label array run on their jumper's frame). A direct call
of an entry makes its depth 0.

Where a depth is unknown, nothing below applies and discovery does what it does without depths.

**Rule D1, indirect tail calls.** An unresolved indirect jump is `TailCall { target: None }` when (a) the
depth at the jump is known and 0, and (b) the jump prover saw a target that has the shape of a code
pointer and of nothing a switch is made of: the value a register other than `rsp` had at the start of
the chain; eight bytes loaded from a constant address (a writable global, an import slot); eight bytes
loaded from a register plus a displacement (a field of an object, a stack slot) where the displacement
does not hold a code address inside a code or data section (it would be a table of code pointers indexed
by a pre-scaled register; the ELF header of a PIE, whose bytes at small offsets hold the entry address,
is no such section); or entry `i` of an array of eight-byte entries whose first eight entries are null or
entries of functions (not fragments), at least one of them. How a switch whose table is not recognised
is excluded: a switch target is computed from a table entry (`base + extend(entry)`, an absolute entry
of a table whose entries are code inside the function), never one of these shapes; a target that is a
sum, an extension, an indexed load of fewer than eight bytes or anything the prover does not model is
not classified. A jump at a non-zero depth stays `IndirectJump` whatever its shape (switches of
functions with a frame, and code that jumps with stack arguments in place).

**Rule D2, fall-ins that cannot happen.** A block that runs into the entry of another function (or into
a part of another function) at a known non-zero depth is no path. When nothing but padding (no-ops, zero
bytes; an `int3` would have ended the block as a trap) follows its last call, that call does not return: the block ends after
the call as `NoReturnCall`, with a `heuristic` diagnostic "call taken not to return" (dropped when the
callee is proven noreturn later). This is gcc's SEH pattern (`call __throw_*; nop`, the `nop` keeps the
return address inside the unwind range) and LLVM's (`call panic` directly followed by the next function)
for callees whose noreturn discovery cannot prove (functions under exception handlers, callees through
pointers, imports without a catalogue entry). The decision is per call site: it says nothing about the
callee. The cut calls feed the noreturn inference like any other noreturn call. Not covered: a fall-in at
a non-zero depth with code after the last call (left as `FallOut`).

**Rule D3, code on its jumper's frame** (used by *Function boundaries* 2): a jump or fall-in into an entry
at a known non-zero depth, or an entry whose code underflows, says that the entry is no function entry.

*Cost:* recording is a match on the decoded instruction; the analysis visits each block a bounded number
of times without decoding. godot: 1.6 M effects recorded, 0.19 s of 3.7 s single-thread CPU.

### Function boundaries

Applied in this order whenever functions changed, each pass re-exploring only the functions it names:

1. **Stale entries.** A function whose blocks contain the entry of another function (it was explored
   before that entry was known) is explored again; it now stops there. *Cost:* a binary search per
   function against the entries added since the last check, then a bit-range test per block of the few
   candidates.
2. **Fragments.** A `Weak` entry that is never called, whose address is not taken (it is the target of
   no pointer in data and of no `lea`/immediate in explored code), and that exactly one *other* function
   jumps to (jump, conditional jump, fall-in, or a jump table blocked by it) is removed as an entry; the
   jumping function is explored again and absorbs it. A `Hinted` entry is merged through a jump table:
   if a table of function F is sound except that some targets are entries, and each of those fragments is
   referenced by F alone, they are part of F (the default case gcc moved to a frameless `.cold` part).
   All fragments blocking one table merge together or not at all. A `Hinted` entry is also merged when
   the stack depth says it is no function entry (rule D3: its one jumper enters it with a frame on the
   stack, or its code underflows), under the same conditions as a `Weak` one. A direct call makes any
   entry `Strong`, permanently.

   A merged fragment stays a **part**: its start is a boundary for every function but its owner (the
   function it was merged into, followed through parts merged into parts). Another function that runs
   straight into a part gets a dangling `FallOut` there, which rule D2 usually cuts (the part is the cold
   code of another function that follows a call that does not return); a jump or fall-in from another
   function that remains makes the part a function again (`SharedTail`, `Hinted`) before any merge of
   that round, and the owner is explored again. Without parts, the owner's code would run on into the
   next fragment and share it, and the shared-code rule would split it out again.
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
activation's return. Mutually recursive noreturn functions are not proven. A call cut by rule D2 ends its
path like the call of a proven function.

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
one decode of each affected caller. godot: 503 noreturn functions, 4 inference runs, 0.08 s in total.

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
multiple of the instructions in the final graphs: godot 1.12, node 1.30, zig 1.09, sqlite 1.20; bun
(almost no hints, so most code is first met as a candidate) 2.6.

Memory: the explorer's per-function state is a paged bitmap (1 bit per code byte, only touched pages)
and a few vectors, all reused. Program-wide: bitmaps of 1 bit per executable byte (entries, strong
entries, owned bytes, frozen bytes, a few more), the per-function records, and the final arrays.

## Measured results

6-core x86-64 VM shared with other jobs, release profile, `discover_stats` through `tools/heavy`, file in
the page cache. Wall time is the best of 3 runs (20 for sqlite); the machine was loaded while measuring,
so the multi-thread numbers are upper bounds.

### Speed and memory

Best of 3 runs per cell (20 for sqlite), two campaigns; where they differ the range is given. Peak RSS is
of a single run and includes the mapped file. "Decoded" counts every instruction decoded, including
explorations that were redone; the rate per CPU second is decoded instructions over user+system time of
the single-thread run.

| Image | Code | Functions | Wall, 6 threads | 4 | 2 | 1 thread | Decoded | per CPU second | Peak RSS |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `bin/sqlite-gcc-O2` | 0.9 MB | 1,646 | 12–17 ms | 14–15 ms | 20–22 ms | 34 ms | 0.26 M | 6.4 M | 18 MB |
| `big/godot-win64.exe` | 92.4 MB | 138,419 | 1.21–1.54 s | 1.28–1.34 s | 2.10–2.13 s | 3.33–3.71 s | 21.8 M | 6.6 M | 412 MB |
| `big/node` | 43.2 MB | 104,144 | 1.24–1.36 s | 1.31–1.76 s | 1.95 s | 2.87–3.01 s | 13.1 M | 4.3 M | 324 MB |
| `big/zig` | 106.3 MB | 188,851 | 1.68–2.47 s | 1.89–2.55 s | 3.59–4.35 s | 5.84 s | 28.3 M | 4.9 M | 552 MB |
| `big/bun` | 56.8 MB | 89,013 | 5.6 s | 6.1 s | 9.9 s | 17.5 s | 34.1 M | 1.9 M | 305 MB |

Targets: sqlite under 20 ms (met, with little margin on a loaded machine), godot under 5 s and 1.5 GB (1.2
to 1.5 s, 0.41 GB), node under 8 s (1.2 to 1.4 s). From 1 to 6 threads the wall time improves 2.2–2.8×
(godot), 2.1–2.4× (node), 3.5× (zig), 3.1× (bun): exploration scales, the passes between rounds are partly
sequential (seeding from 180,000 symbols in node: 0.34 s; building the `Program`: 0.14–0.18 s), and the
machine was shared. The `Program` is the same for every thread count (equal fingerprints in every row;
`==` on whole programs in the tests).

Where the time goes (godot, 6 threads, one run of 1.35 s): explore 0.56 s in 9 rounds, build program
0.14 s, shared code 0.12 s, gap scan 0.10 s, fragments 0.08 s, noreturn 0.08 s, freeze 0.05 s, seed
0.05 s, coverage 0.04 s, stale entries 0.03 s, thunk scan 0.02 s. bun spends 1.3 s exploring in 148
rounds (the call graph is discovered breadth-first from 17 entry points), 1.3 s validating 40,000
pointer candidates, 1.0 s on shared code and 0.8 s on fragments over 43 and 74 iterations.

### What was found

| Image | Functions | by source | noreturn | Tables (unproven bound) | Unresolved: table-fed / other | Code in functions | Padding | Unreached in functions | Unexplained |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `godot-win64.exe` | 138,419 | 137,582 unwind, 163 call, 167 shared, 62 pointer, 440 gap, 5 entry | 503 | 2,854 (339) | 18 / 6,036 | 96.60% | 3.20% | 0.19% | 2,076 B |
| `node` | 104,144 | 71,281 symbol, 31,306 export, 952 entry, 542 stub, 36 shared, 12 call, 9 gap, 6 unwind | 2,433 | 3,400 (712) | 9 / 3,814 | 94.41% | 5.40% | 0.18% | 421 B |
| `zig` | 188,851 | 188,148 unwind, 679 entry, 20 call, 3 gap, 1 code-ref | 571 | 22,341 (12,001) | 122 / 4,894 | 97.09% | 2.18% | 0.74% | 0 |
| `bun` (551 exports, no other hints) | 89,013 | 37,365 call, 28,055 pointer, 9,813 shared, 6,816 gap, 5,988 code-ref, 551 export, 408 stub, 17 entry | 2,590 | 6,743 (2,613) | 3,205 / 3,384 | 98.08% | 1.56% | 0 | 0.36% |
| `sqlite-gcc-O2` | 1,646 | 1,599 symbol, 42 stub, 5 entry | 0 | 48 (0) | 0 / 55 | 94.5% | 5.5% | 0 | 0 |
| `sqlite-pe-O2.exe` | 2,188 | 2,084 unwind, 47 pointer, 37 call, 17 gap, 3 entry | 8 | 100 (0) | 0 / 84 | 97.4% | 2.6% | 0 | 0 |
| `lua-gcc-O2` | 778 | 691 symbol, 82 stub, 5 entry | 28 | 47 (5) | 0 / 8 | 90.8% | 8.3% | 0.45% | 0 |

`discover_stats --check` on all of them: every `FuncGraph` validates, every block decodes instruction by
instruction exactly to its end, and no byte is owned by two functions (godot 3.0 M blocks, node 1.8 M,
zig 4.5 M, bun 2.5 M: 0 failures). For `node`, all 10,045,038 instruction addresses inside functions are
instruction addresses of `objdump -d` (it has symbols, so objdump's sweep restarts at every function).
The same holds in the tests for the eleven unstripped ELF binaries of `bin/` and `small/` and for the
three PE binaries.

`fd-x86` lifts every graph of the 17 ELF and PE binaries of `bin/` and `small/` (20,700 functions)
without once finding the bytes at odds with the graph, and the IR verifies (`tests/corpus.rs`,
`the_lifter_accepts_every_graph`); every recovered table has its selector in the switch block.

bun shows the limits of the code-only path: 1,240 blocks end `Unknown`, 3,205 jumps through tables at
constant addresses stay unresolved (JavaScriptCore's interpreter dispatches through writable tables),
and a third of the functions are heuristics of stages 2 and 3.

### Function boundaries against symbols

For every sized function symbol of the unstripped ELF binaries (`tests/corpus.rs`,
`function_symbols_are_covered`): is there a function at its address, and who owns its bytes.

| Binary | Function symbols | Function at the symbol | `.cold` merged into its function | Missed | Symbol bytes owned by that function | by another function | padding | in no function |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `sqlite-gcc-O2` | 1,631 | 1,598 | 33 | 0 | 849,764 | 474 | 36,890 | 0 |
| `sqlite-gcc-O3` | 1,524 | 1,490 | 34 | 0 | 1,157,838 | 520 | 52,166 | 0 |
| `sqlite-gcc-Os` | 1,905 | 1,905 | 0 | 0 | 526,618 | 0 | 0 | 0 |
| `sqlite-gcc-O0` | 2,631 | 2,631 | 0 | 0 | 973,405 | 0 | 0 | 0 |
| `sqlite-gcc-O2-distro` | 2,126 | 2,042 | 84 | 0 | 1,144,160 | 2,947 | 43,709 | 0 |
| `sqlite-clang-O2` | 1,595 | 1,595 | 0 | 0 | 979,659 | 0 | 13,205 | 0 |
| `lua-gcc-O2` | 697 | 690 | 7 | 0 | 163,807 | 73 | 9,489 | 773 |
| `minigzip-gcc-O2` | 141 | 137 | 4 | 0 | 54,737 | 84 | 2,733 | 0 |
| `cpp-gcc-O2` | 31 | 30 | 1 | 0 | 5,813 | 246 | 231 | 305 |
| `m-gcc-O2` / `m-gcc-O0` / `m-clang-O2` | 22 / 21 / 22 | 21 / 21 / 22 | 1 / 0 / 0 | 0 | all but padding | 5 / 0 / 0 | 244 / 0 / 27 | 0 |

"By another function" is the cold part of a symbol that was merged into its parent (the parent owns the
bytes of the `.cold` symbol) and a few shared tails. "In no function": Lua's 773 bytes are code after
calls of functions proven noreturn (`luaL_error` and friends, which the source does not declare
noreturn, so gcc emitted the code after the call); `cpp-gcc-O2`'s 305 bytes are exception landing pads.
Both are counted by the run itself as `bytes_unreached`.

`sqlite-gcc-O2-stripped` against the 1,637 function symbols of `sqlite-gcc-O2` (same code):

| Run | Functions | Missed | Extra |
| --- | --- | --- | --- |
| with `.eh_frame` | 1,646 | 33: 32 `.cold` parts merged into their function (frame at start); `register_tm_clones`, which has no FDE and is reached by one jump from `frame_dummy`, is part of it | 42 PLT stubs (not in the symbol table); no other |
| code only (`use_hints: false`) | 1,624 | 55: the 33 `.cold` parts; 22 functions that are never called, only jumped to from one function, and whose address is not taken (`sqlite3BlobCompare`, `allocateTempSpace`, `pcache1FetchStage2`, …): merged into their only tail caller | 42 PLT stubs; no other |

The one `.cold` part that stays a function with `.eh_frame` (`sqlite3_vtab_collation.cold`) is frameless.
In code-only mode 989 functions are found as call targets, 497 through pointers, 76 through code
references, 9 as shared tails and 6 by the gap scan; no function of the symbol table has a wrong start,
and no function was found that is not in the symbol table.

PE: the mingw-built images keep no COFF function symbols (0 symbols in `sqlite-pe-O2.exe`, 2 in godot),
so the `.pdata` entries are the reference there: every primary entry that is not a split-off part is a
function (2,084 of 2,087 in `sqlite-pe-O2.exe`; the other 3 are entry points). In godot 3,411 of the
3,862 entries whose unwind record has a frame at its start were merged into the one function that jumps
to them; the rest are jumped to from several functions or not reached.

### Indirect jumps

Per binary: tables with a proven bound, tables recovered without one (heuristic, marked), and jumps left
`IndirectJump` (`tests/corpus.rs`, `jump_tables`).

| Binary | Proven | Unproven bound | Unresolved, fed by a table load | Unresolved, other | Through an import slot |
| --- | --- | --- | --- | --- | --- |
| `sqlite-gcc-O2` (and `-stripped`) | 48 | 0 | 0 | 55 | 43 |
| `sqlite-gcc-O0` / `-O3` / `-Os` | 41 / 57 / 40 | 0 / 0 / 1 | 0 | 2 / 118 / 53 | 41 / 43 / 42 |
| `sqlite-gcc-O2-distro` | 76 | 1 | 0 | 110 | 103 |
| `sqlite-clang-O2` | 68 | 0 | 0 | 84 | 45 |
| `sqlite-pe-O2.exe` | 100 | 0 | 0 | 84 | 104 |
| `lua-gcc-O2` | 42 | 5 | 0 | 8 | 82 |
| `lua-pe-O2.exe` | 80 | 31 | 0 | 11 | 116 |
| `minigzip-gcc-O2` | 3 | 0 | 0 | 2 | 29 |
| `m-gcc-O2` / `m-clang-O2` / `m-pe-O2.exe` | 2 / 2 / 36 | 0 | 0 | 2 / 0 / 0 | 7 / 7 / 42 |

The unresolved jumps of `sqlite-gcc-O2`, `sqlite-clang-O2`, `lua-gcc-O2` and `sqlite-pe-O2.exe` were
listed with `discover_stats --indirect` and read against `objdump -d -M intel`:

| Kind | gcc | clang | PE | Lua |
| --- | --- | --- | --- | --- |
| `jmp [rip+x]`: function pointer in writable data (`sqlite3Config` hooks, `__imp`-less globals) | 27 | 60 | 59 | 0 |
| `jmp reg` after loading a pointer from an object or global | 12 | 15 | 14 | 5 |
| `jmp [reg+disp]`: method or callback pointer in an object | 8 | 1 | 1 | 0 |
| `jmp reg`, register loaded further up (same kinds) | 8 | 8 | 10 | 3 |

All are tail calls through function pointers; none is a missed table. With `--proven-tables-only` Lua
additionally loses the VM dispatch (`luaV_execute`: `and eax,0x7f` allows 128 values, `disptab` has 83
labels and is followed by a zero word; five jumps share the table) and the three SQLite builds lose
nothing. Before the last two prover changes the same reading had found `sqlite3GetToken` unresolved in
all three SQLite builds (a guarded index read from the `aiClass` byte array, mistaken for a two-level
table) and `inflateBack` in zlib (first dispatch with a constant state); both are tests now.

What is still unresolved although a table at a constant address feeds the jump (godot 18, node 9, zig
122): a table one of whose targets is the entry of a fragment that several functions reach (so it cannot
be merged), and tables with fewer than three plausible entries.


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
