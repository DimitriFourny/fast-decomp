# fd-core

Foundation types every crate shares. No knowledge of instruction sets, file formats or the IR.
Code: `crates/fd-core/src/`.

## Addresses

`Va(u64)` is a virtual address, `Rva(u32)` an image-relative one (images are below 4 GiB). Arithmetic is
checked: `checked_add`, `checked_sub`, `checked_add_signed` (branch displacements),
`checked_offset_from(base)`, `Va::checked_rva(image_base)`, `Rva::to_va(image_base)` all return `Option`.
`Va::wrapping_add` exists for modelling machine address arithmetic only. Both print as `0x…`.

## Ids and containers

```rust
fd_core::define_id! {
    /// A node.
    pub struct Node = "n";      // u32 newtype; prints `n7`
}
```

An id has `from_u32`, `as_u32`, `index()`, implements `Idx`, and reserves `u32::MAX` as `Node::NONE`
(`is_none`, `is_some`, `expand() -> Option<Node>`), so an optional id is four bytes.

- `IdxVec<I, T>`: a `Vec<T>` indexed by `I` (`push` returns the id; `next_id`, `ids`, `iter_enumerated`,
  `reset(len, value)` for per-id scratch tables; `clear` keeps the allocation).
- `SecondaryMap<I, T>`: a dense side table keyed by ids another container allocates; reading an unwritten
  id gives the default, writing grows.
- `BitSet<I>`: growable bitset (`insert`/`remove` report change, `union_with`/`intersect_with`/`subtract`
  report change for fixpoints, `iter` in increasing order, set equality ignores capacity).
- `FixedBitSet<const W>`: `Copy` bitset of `64·W` bits, usable in `const` tables (`from_slice`, `with`,
  `union`, `intersection`, `difference`, `is_subset`). `fd_ir::RegSet` wraps `FixedBitSet<4>`.
- `ListPool<T>` + `ListRef { start, len }`: many short lists in one vector.
- `Worklist<I>`: LIFO worklist holding each id at most once.

## Diagnostics

`Diagnostic { severity: Note | Warning | Error, code: DiagCode, va: Option<Va>, message: Cow<'static, str> }`.
`DiagCode` is one closed list for the whole pipeline (`Truncated`, `Malformed`, `Unsupported`,
`InvalidInstruction`, `UnliftedInstruction`, `UnresolvedIndirectJump`, `FunctionBoundary`,
`PremiseViolated`, `SizeCutoff`, `Heuristic`, `GraphMismatch` (a function graph contradicts the bytes), `Internal`) so that counters can be kept per code; a stage
that needs a new code adds it there. `code.name()` is the stable text; the message is optional detail.

## FuncGraph

One discovered function: what discovery hands to a lifter. It stores address ranges and facts, never
decoded instructions (the lifter decodes the ranges again).

- `entry(): Va`, and `entry_block()`, the block that starts there.
- **Blocks** (`FgBlock`, ids in address order): `FgBlockData { start, end, end_kind }` covering the
  instructions in `[start, end)`. Blocks are sorted by address and do not overlap; they need not be
  contiguous (cold parts, shared tails). `block_at(va)`, `block_containing(va)`, `code_size()`.
- **Edges**: `succs(block) -> &[FgEdge { kind, target }]`, `EdgeKind`: `Fallthrough`, `Jump`, `CondTaken`,
  `CondNotTaken`, `SwitchCase(i)`.
- **How a block ends** (`BlockEnd`) and the edges it has, in this order:

| `BlockEnd` | Edges | Meaning |
| --- | --- | --- |
| `Fallthrough` | `Fallthrough` to the block at `end` | the next address starts another block |
| `Jump` | `Jump` | direct jump inside the function |
| `CondJump` | `CondTaken`, `CondNotTaken` (to the block at `end`) | conditional jump inside the function |
| `CondTailCall { target }` | `CondNotTaken` (to the block at `end`) | conditional jump to another function |
| `CondFallOut { target }` | `CondTaken` | conditional jump inside the function; when not taken, control runs on into the function that starts at `target` (= the block's `end`) |
| `Switch { table }` | `SwitchCase(i)` for every table entry `i`, to the block at entry `i`'s target | indirect jump through a recovered table |
| `FallOut { target }` | none | the next address is the entry `target` (= `end`) of another function: control runs on into it; the block's last instruction is not a jump |
| `Return`, `TailCall { target: Option<Va> }`, `IndirectJump`, `Trap`, `NoReturnCall`, `Invalid`, `Unknown` | none | `IndirectJump`: targets not proven; `Invalid`: the bytes at `end` do not decode; `Unknown`: could not be followed |

  A call that returns does not end a block.
- **Call sites**: `calls(block) -> &[CallSite { va, target: Option<Va>, noreturn }]` by increasing address
  (`all_calls()` for the function). A `noreturn` call is the last call of a `NoReturnCall` block.
- **Jump tables**: `table(id) -> &JumpTable { table_va, entry: EntryEncoding, load_va, bound_proven }` and
  `table_targets(id) -> &[Va]`, one target per selector value; its length is the proven selector bound.
  When `bound_proven` is false the code indexes the table without a check that discovery could find, the
  extent is a heuristic (where plausible entries end), and a selector at or beyond the length has an
  unknown destination (`FuncGraphBuilder::bound_not_proven(table)` records it).
  `load_va` is the instruction that reads the table entry: the selector is that instruction's index
  operand. `EntryEncoding { size, signed, shift, base }` decodes an entry as
  `base + (extend(entry) << shift)` (`absolute(size)`, `relative(size, base)`, `decode(raw)`).

Everything lives in five vectors (blocks, edges, call sites, tables, table targets); a block refers to its
edges and calls by range. `clear()` keeps the allocations.

`FuncGraphBuilder` takes blocks in any order and edges by target address:
`begin(entry)`, `block(start, end, end_kind) -> PendingBlock`, `edge(from, kind, target_va)`,
`call(block, site)`, `jump_table(table_va, encoding, load_va, &targets) -> FgTable`, then `finish(&mut graph)`,
which sorts the blocks, resolves edge targets, groups edges and calls per block and validates.

`validate()` returns the first broken rule as a `FuncGraphError` (no blocks, entry not a block start, empty
or overlapping block, edge to an address where no block starts, edges not matching the block end, call
site outside its block or out of order, `noreturn` mismatch, bad table); `debug_validate()` panics on it in
debug builds.

Limits: a two-level jump table (index table plus address table) is described by its flattened target
list only; `table_va` and `entry` then describe the table the code offsets come from.
