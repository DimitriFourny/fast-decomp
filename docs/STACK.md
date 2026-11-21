# fd-analysis: the stack frame

`fd_analysis::stack` turns the machine frame of one SSA-form function (after `fd_opt::optimize`) into
facts and SSA values: which values are addresses in the frame, which frame slots exist, which of them
can become SSA values (promotion), which callee-saved registers are proven preserved, whether every exit
is balanced, what each call has in its outgoing argument area, which incoming stack slots the function
reads, and whether the function carries a stack protector. It never states something the code does not
do: what it cannot prove stays memory, stays in the snapshot, or is reported as unknown.

Code: `crates/fd-analysis/src/stack/` (`mod.rs` the pass, `classify.rs` frame addresses, `slots.rs`
accesses, escapes and slot decisions, `live.rs` slot liveness and call bounds, `promote.rs` renaming,
`canary.rs`, `exits.rs` exits and call facts, `frame.rs` the `FrameInfo` data), `crates/fd-analysis/src/
lib.rs` the per-function driver, `crates/fd-analysis/src/check.rs` the frame-aware equivalence checker.

```rust
let mut scratch = AnalysisScratch::new();              // one per worker thread
let mut facts = Facts::default();                       // reused; `facts.frame` is the FrameInfo
let stats = fd_analysis::analyze(&mut func, abi, &ctx, &mut facts, &mut scratch);
// or the stage alone:  stack::analyze_stack(&mut func, abi, &ctx.stack, &mut frame, &mut stack_scratch)
```

The crate is ISA-neutral: everything comes from `AbiDesc` (stack pointer, callee-saved registers,
shadow space, return address size), from the function's sites, and from `StackContext` (the canary
sources and the check functions of the image, supplied by the pipeline).

## 1. Model

**Offsets.** Every frame position is an offset from `entry_sp`, the stack pointer at function entry
(`EntryReg sp`): `entry_sp + 0 .. + return_address_bytes` is the return address, positive offsets above
it are the caller's (incoming stack arguments; on Win64 the 32-byte home area at `+8 .. +0x28`, then the
arguments), negative offsets are this function's frame.

**Frame values.** Each SSA value gets one class, computed by an optimistic fixpoint over the function
(like sparse conditional constant propagation; parameters start unknown and are lowered):

| Class | Meaning | Produced by |
| --- | --- | --- |
| `Frame(base, c)` | provably `base + c` | `EntryReg sp` (`base` = entry, `c` = 0); `add`/`sub` of a `Frame` value and a constant; a block parameter all of whose arguments are the same `Frame(base, c)` |
| `Frame(aligned k, c)` | a second base: the realigned frame | `and(Frame(entry, c), -2^j)` (`and rsp, -32`): the base lies in `entry_sp + [c - 2^j + 1, c]`, a bounded unknown |
| `Derived` | derived from the stack pointer, offset not provable | any other pure operation with a `Frame` or `Derived` operand (`sub rsp, rax`, `rsp + rdi*8`), a parameter mixing `Frame` and other values |
| none | not derived from the stack pointer (as far as the code shows) | everything else |

A base of an access is the entry or an aligned base; an access on an aligned base has an *entry-offset
range* (its offset plus the base's interval). Aligned bases are classified and reported, never promoted.

**Accesses.** Every `Load`/`Store` whose address is `Frame(base, c)` is an access of `w` bytes at `c`.
A `Load`/`Store` through a `Derived` address is *unclassified*: it touches the frame somewhere.

**Escapes.** Every other use of a `Frame` value is an escape at its offset: an operand of a call (other
than the stack pointer of its snapshot), of an unknown effect or an intrinsic, the stored value of a
store, a comparison, arithmetic that is not a constant offset (which yields `Derived`), an edge argument
whose parameter is not the same `Frame` value, a non-stack-pointer entry of a tail call snapshot. Not
escapes: the stack pointer entry of a call, tail call or return snapshot (that is how arguments are
passed and how balance is proven); any entry of a `Return` snapshot (after the return nothing of this
activation runs); any entry of an `IndirectJump` snapshot (the unknown continuation is handled by keeping
every store that reaches it, see 3). An escape also has a *floor*: the lowest entry offset the escaping
value can take (its offset; for an indexed address `Frame + x` the offset when `x` is a zero extension or
masked to non-negative, otherwise unbounded). An unknown effect that reads a `Frame` value or writes the
stack pointer, and arithmetic producing `Derived`, are unbounded escapes.

**Slots.** Accesses are grouped into *slots*: maximal sets of accesses whose entry-offset ranges overlap
transitively. A slot has a range (the hull), its accesses, and a kind (section 8).

**Stack pointer at sites.** For every `Call`, `TailCall` and `Return` the stack pointer entry of the
snapshot is classified; `s(X)` below is its entry offset (an interval for an aligned base; unknown when
not `Frame`).

## 2. Premises

Promotion and store removal are not provable from the IR's semantics alone: a `mem=rw` call may write any
byte of memory. They rest on the DESIGN.md premises P4 (calls return with the caller's frame intact, the
return address slot is not accessed by the body) and P6 (accesses through pointers not derived from the
stack pointer do not touch non-escaped slots), and on two new ones, proposed for DESIGN.md:

- **P8 Frame ownership.**
  (a) *Arguments.* A callee reads and writes only its stack arguments, which occupy one contiguous range
  starting at the stack pointer of the call plus the shadow space, and (Win64) the shadow space itself;
  the caller does not read any of those bytes after the call before writing them again.
  (b) *Compiler slots.* The slots where the function saves the entry value of a callee-saved register,
  and its stack-protector slot, are accessed by nothing but the function's own loads and stores: no
  pointer to a frame object (or a dynamic allocation, or an argument area) reaches them.
  (c) *Escapes.* A pointer to a frame object may reach every other slot of the frame and of the incoming
  area: after an escape anywhere, no slot other than those of (b) is assumed private (rule **whole
  frame**, the default). The alternative rule **floor** assumes instead that it reaches only bytes at or
  above the escape's floor; it is offered for measurement and is *not* the default, because it is false
  for valid programs: a C++ pointer to a base subobject that is not the first one (`f(&d.base2)`, then
  a `static_cast` back to the derived class in `f`), and `container_of` on a stack-allocated node, reach
  bytes below the escaped address.
- **P9 Stack protector.** The stack protector check passes: at each check the canary slot still holds
  the value stored there, and the canary source still holds the same value.

P8(a) is what every compiler does (the outgoing area is the callee's; the caller rewrites it before the
next call) and what lets a slot be kept as an SSA value across a call. P8(b) holds for compiled code
(saves and the canary are placed outside every object; reaching them is an overflow). Neither is true of
hand-written assembly that passes `rsp` to a callee as a pointer; such code shows an escape or an
unclassified access and loses only the promotions the argument below needs.

## 3. Promotion and its validity argument

### Which slots are promoted

A slot is promoted (becomes SSA values) when all of these hold, checked in this order; the first that
fails gives the slot its memory reason:

1. it is on the entry base (not an aligned base) and does not overlap the return address
   `[0, return_address_bytes)`;
2. its range is at most 64 bytes and every store of the slot writes exactly the slot's range (loads may
   read any part of it: a narrower load becomes `trunc`/`extract` of the slot's value). Partial overlaps
   and mixed widths beyond that (a struct written by fields and copied as a whole, an `int` read as a
   `long`) stay memory;
3. it is not a slot of P8(b) whose address escapes directly, and either it is a slot of P8(b) or the
   escape rule allows it: under *whole frame* no escape exists in the function; under *floor* the slot
   lies entirely below the lowest floor;
4. at every call after which the slot is live (some path from the call reaches a load of it before a
   store), the slot lies entirely at or above `s(X) + shadow_space`: a slot live across a call below its
   stack pointer (overwritten by the return address and the callee's frame) or in its shadow space
   (writable by the callee) stays memory.
5. the entry block has no predecessors (otherwise no slot is promoted: entry values cannot be merged).

*Saved-register slots* (P8(b)): every store writes `EntryReg r` of the same callee-saved `r`, the range is
`r`'s width, and no escape lies inside it. *The canary slot*: section 7.

### Why the promoted values are the memory contents

Fix an execution and a promoted slot `S` with range `R`. Claim: at every load of `S`, the bytes of `R`
are those the reaching definition in the renamed SSA form says (the last store of `S` on the path taken,
or the initial contents).

- *No classified store of another slot writes `R`*: slots are maximal overlap groups, so another slot's
  ranges are disjoint from `R`.
- *No store through a pointer that is not derived from the stack pointer writes `R`*: P6, since `S` is not
  escaped in the sense of P6: under the whole-frame rule no frame address escapes at all, under the floor
  rule `S` is below every floor, and for a slot of P8(b) by P8(b).
- *No unclassified (`Derived`) access writes `R`*: a `Derived` value comes from an escape, which is
  unbounded, so `S` is promoted only if it is a P8(b) slot, which P8(b) protects.
- *No unknown effect writes `R`*: an unknown effect that saw a frame value or writes the stack pointer is
  an unbounded escape (same argument); one that did not is covered by P6.
- *No callee writes `R` in a way that a later load could see*: by P8(a) a callee writes only its
  argument area and shadow space. If `S` is live after the call, P8(a) puts `S` outside the argument area
  (the caller reads it before writing it), and condition 4 puts it outside the shadow space and above the
  stack pointer. If `S` is not live after the call, every path to a load of `S` stores `S` first, so what
  the callee wrote is never read.
- *Code after an exit* does not execute within this activation.

With that, `S` behaves exactly like a variable written by its stores and read by its loads, and the
renaming is the classic SSA construction for such a variable (below), so each load's replacement is the
value in memory. A narrower load reads bytes `[k, k + w)` of the value last stored, which is `extract`
at bit `8k` (little-endian memory, as IR.md specifies).

**Initial contents.** A load of `S` reached by no store reads what was there at entry: for a slot below
`entry_sp` that is stale data of earlier calls, `undef.uninit` (the IR's "some value"); for a slot at or
above `return_address_bytes` it is the caller's data, and the canonical definition is one `load
(entry_sp + c)` placed at the start of the entry block (stack inputs, section 6). Moving that load to the
entry is valid because nothing but `S`'s own stores writes `R` in between (the claim above), and a load
has no effect besides its value (the incoming area is mapped: it is the caller's frame).

### Which stores are removed

A store of a promoted slot is removed unless the value it writes can be read by something that is not a
load of the slot, i.e. unless its definition (directly, or through the block parameters it flows into)
reaches, with no store of the slot in between:

- an `IndirectJump` (the unknown continuation may be code of this function that reads the slot);
- a call `X` while the slot intersects `[s(X) + shadow, L(X))`, where `L(X)` is the lowest start at or above `s(X) +
  shadow` of a slot live after `X` (capped at 0): the possible argument area of `X`. By P8(a) the argument area is one
  contiguous range from `s(X) + shadow` that contains no slot read after the call, so it ends at or below
  `L(X)`. A slot of P8(b) is never an argument (P8(b));
- a tail call `T` while the slot intersects `[s(T) + return_address_bytes + shadow, ∞)`: the tail callee's
  stack arguments;
- with an unknown `s(X)` or `s(T)`, every non-P8(b) slot (such a function has an unbounded escape, so
  only P8(b) slots are promoted anyway).

Nothing else can read the bytes: other slots' loads are disjoint, unclassified and foreign loads and
unknown effects are excluded by the same arguments as for writes, and after a `Return` the frame below
`entry_sp` is dead while the incoming area is the caller's outgoing area, which the caller does not read
again (P8(a) for our caller). When the function has an unbounded escape (dynamic allocation, an unknown
effect on the stack pointer) the stores of P8(b) slots are all kept: their loads might also happen
through an unclassified address, which then reads the kept store.

**Static liveness.** `L(X)` comes from a static liveness over slots (a path in the graph, not proven
feasible). A load on an infeasible path makes a slot look live and lowers `L(X)`. It cannot make the
promotion wrong (the loads are renamed whatever `L(X)` is), only the decision to drop a store above
`L(X)`; that needs a compiler to read, on a path that never executes, a slot that is an argument of the
call, i.e. a read of an uninitialised variable placed in the outgoing area. For liveness a store kills a
slot when it overlaps it (an under-approximation of liveness for slots with partial stores: `L(X)` can
only rise, which keeps more stores).

### Renaming

Near-linear SSA construction for many variables at once (Cytron et al.): dominance frontiers once; per
promoted slot the iterated frontier of its store blocks and the entry, pruned to blocks where the slot is
live (no dead parameters); one walk of the dominator tree with a stack of current definitions per slot.
Loads are forwarded to the current definition (or replaced in place by `trunc`/`extract`), stores become
definitions, edges into blocks with new parameters get the current definition as argument, and at each
site the definitions it can observe are marked (then propagated backwards through the parameters they
flow into). Unmarked stores are removed; forwarded values are resolved in one sweep over the function.
Edges out of unreachable blocks (none after `optimize`) pass a fresh `undef`.

## 4. Saved registers, the frame pointer and balance

After renaming, `push rbx … pop rbx` makes the `Return` snapshot's `rbx` the stored value, `EntryReg rbx`.
For each `Return` and `TailCall` and each callee-saved register of its snapshot whose value is `EntryReg`
of that register (looking through block parameters whose arguments all are that value), the register is
removed from the snapshot (IR.md "Narrowing"). The register is *proven preserved* when that holds at every
exit and the function has no `IndirectJump`. The stack is *balanced* at a `Return` whose stack pointer is
`Frame(entry, return_address_bytes)` and at a `TailCall` whose stack pointer is `Frame(entry, 0)`; the
stack pointer is then removed from the snapshot. An exit that is not provably balanced keeps its stack
pointer and gets a diagnostic. A frame pointer (`push rbp; mov rbp, rsp; … leave`) needs nothing
special: after simplification `rbp` is a `Frame` value like any other, `leave` restores the stack pointer
from it, and the saved `rbp` is a slot of P8(b).

## 5. Call-site stack facts

For each `Call`: `s(X)` and the *prepared stack argument* candidates: walking back from the call in its
block until another call or unknown effect (for memory slots also until a store through a pointer that
is not a frame address), the latest store to each 8-byte position `s(X) + shadow + 8k`, `k = 0, 1, …`,
below `L(X)`, in ABI slot order, stopping at the first position without one. These stores are kept in the
IR (they are observable by the rule of section 3). The interface stage decides which are arguments.

## 6. Stack inputs

Slots at or above `return_address_bytes + shadow_space` are incoming stack arguments; on Win64 the slots
in `[8, 0x28)` are the home area, where unoptimised code spills its register arguments: they are ordinary
slots once written. A promoted input slot read before any store gets the canonical entry load of section
3; the `FrameInfo` lists it as a stack input with offset and width (`StackInput::load` is that load). A
memory input slot (escaped) keeps its loads and is listed with no canonical load.

## 7. Stack protector

Only with `StackContext` facts (`canary` sources, `is_check` predicate); without them nothing happens.

- *Canary value*: a 64-bit `load` of a canary source: `tls(base, offset)` (SysV: `load(fs_base + 0x28)`),
  `global(a)` (`load(a)`: `__security_cookie`, `__stack_chk_guard`), `indirect(a)`
  (`load(load(a))`: mingw's `.refptr.__stack_chk_guard`). Possibly `xor`ed with a `Frame` value (MSVC
  xors with `rsp`, mingw-clang with `rbp`): that `xor` is not an escape.
- *Canary slot*: one slot, 8 bytes, every store writes a canary value (with the same frame mask), every
  load is used only by checks, no escape inside it.
- *Check, branch form* (gcc, clang, mingw): `branch (eq|ne a, b)` where one side is a load of the canary
  slot (with the same mask) and the other a canary value of the same source, and the failing edge goes to
  a block that is only pure instructions, a `noreturn` call whose static target satisfies `is_check`, and
  `unreachable`. Rewritten into a jump along the passing edge.
- *Check, call form* (MSVC): a call whose target satisfies `is_check`, whose first integer argument is a
  masked load of the canary slot, and whose projections are all unused (today's lifter gives the call
  ABI clobbers, so `rax` after `__security_check_cookie` is a `calldef` the return reads; until the
  pipeline supplies its real register effect such a check is recognised and kept). Removed.

When every load of the canary slot is in a recognised check and every check is rewritten, the stores of
the slot are removed (P9), the slot is reported as the canary and the function as protected; the loads of
the canary source become unused and are removed by re-simplification (P7). Anything else leaves the code
as it is. The canary slot is a P8(b) slot for the escape rules.

## 8. `FrameInfo`

See `frame.rs`; every field is plain data, cleared and refilled per function.

(field list: filled in below)

## 9. Verification

(see below)

## 10. Measured on the corpus

(see below)

## 11. Limits

(see below)
