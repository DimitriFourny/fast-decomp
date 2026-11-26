# Control-flow structuring

`fd-structure` turns the CFG of an SSA function into a **region tree**: blocks, `if`s with short-circuit
conditions, loops, `switch`es, and one *transfer* per CFG edge saying whether the edge is a fallthrough, a
`break`, a `continue` or a `goto`. `fd-emit` prints the tree. The function is only read.

This page is normative for the tree (sections 1 to 3): the emitter is written from it. Code:
`crates/fd-structure/src/` (`regions.rs` the tree, `loops.rs` the loop forest, `purity.rs` condition blocks,
`build.rs` placement and emission, `resolve.rs` transfers and loop forms, `verify.rs` the checker,
`metrics.rs`, `dump.rs`; `examples/goto_census.rs` classifies the gotos left on a corpus binary, section 5).

```rust
let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());   // one pair per thread
structure(&func, &cfg, &dom, &mut regions, &mut scratch);                     // never fails
verify_regions(&func, &cfg, &regions)?;                                       // every run checks
verify_regions_with(&func, &cfg, &regions, &mut verify_scratch)?;            // the same, no allocation
let metrics = Metrics::of(&func, &regions);
println!("{}", dump(&func, &regions));                                        // debug text form
```

`cfg` and `dom` (`fd_ir::Cfg`, `DomTree`) must be up to date. `structure_with` takes `Options`
(`max_depth`, `max_blocks`, `short_circuit`, `tail_copies`). After a call `scratch.loops()` is the function's
`LoopForest`.

## 1. The region tree

Ids are `u32` newtypes (`NodeId` prints `n3`, `CondId` `c3`); `NONE` means "none". `Regions` owns flat
vectors and is reused with `clear()`; `structure` overwrites it.

A **body** is a list of nodes executed in order. It is given by its first node; `regions.body(first)`
iterates it, `regions.next(node)` is the next node. `NodeId::NONE` is the empty body. The function body
starts at `regions.root()`.

| `Node` | Runs |
| --- | --- |
| `Block { block }` | the instructions of `block`. Its terminator is a `Jump` (then the transfer of its edge) or has no successor (`Return`, `TailCall`, `Trap`, `Unreachable`, `IndirectJump`: control ends, the emitter prints the terminator) |
| `If { head, cond, then_body, else_body }` | the instructions of `head`, then the test `cond`; the `then` arm when it is true, else the `else` arm |
| `Switch { head, .. }` | the instructions of `head`, then its `Switch` terminator over `regions.cases(node)` |
| `Loop { index, body }` | `body`, again and again: `for (;;) { body }`. `regions.loops()[index]` is its `LoopInfo` |

Every live block has **exactly one original occurrence**: as a `Block` node, as the head of an `If` or
`Switch`, or as a later operand of a condition. `regions.node_of(block)` is the node that holds it. A block
may in addition occur as **copies** (next section). A depth of nesting above `Options::max_depth` (96) does
not occur, so the tree can be walked recursively.

### Copies

(Copies of blocks, not to be confused with the copies of an edge's block arguments, section 2.)
`regions.is_copy(node)` marks a node that repeats blocks which also occur elsewhere: a `Block` node, or an
`If` node (its head and every operand of its condition). Copies are made only of **tails**: a block that ends
the function (`Return`, `TailCall`, `Trap`, `Unreachable`, `IndirectJump`), a block that jumps to a tail, or a
test whose two outcomes lead to tails, each entered only from that test or a copyable tail itself; at most
6 blocks and 40 instructions (parameters and terminators not counted), and **at most one instruction with
an effect** (anything but pure ops and loads), none when the tail tests. Where control would otherwise jump
to such a tail it runs a copy instead (`if (c) return x + 1;`, `if (c) { *p = 0; return 1; }`).

Why that bound: a copy repeats text at every way in. A reader takes a bare `return x;` or one statement
before the exit repeated as easily as a jump; a cleanup of several statements, or one that tests
(`if (p) free(p); return;`), reads better written once behind a label that the other exits jump to, as the
source's own `goto cleanup;` idiom does (SQLite's `sqlite3Vacuum`: one `build_vacuum_end`, printed four
times when tails could hold six effects). Measured in section 7, "Shared code". Guarantees an emitter may rely on:

- A copy executes exactly what its blocks execute; entering the copy is entering the block. Its edges have
  the same `Transfer`s as the original's (there is one transfer per edge), and each of them is correct at
  every occurrence: `verify_regions` checks every occurrence in its own place. In practice they are `Next`
  (into an arm body, or to what follows) inside a copy, and the copy ends the function.
- **Labels** stand in front of the original only (`has_label` is per block; never print it at a copy). A
  `goto` to a copied block goes to the original, which executes the same code.
- **Values.** A value defined in a copied block is used only in that block and in blocks it dominates; those
  are entered only from it and are copied with it, in the same copy. So in every occurrence the definitions
  come before their uses. Each occurrence assigns the block's values anew: declare variables once per
  function (or per occurrence, in its own scope), never once per block assuming a single assignment site.
  Block parameters of a copy are assigned by the copies of the edge that enters it, as everywhere.
- Copies are bounded: in one function they add at most about as many blocks as the function has reachable
  blocks. `Metrics::copies` and `copied_insts` count them. `Options::tail_copies = false` makes none.
- A copy stands only where control enters it: as the first node of an arm or case body, or after a node
  that can complete. A copy laid out after a node that cannot complete (after a loop left only by `return`,
  after another exit) would be dead text; such copies are removed from the tree (`prune.rs`), and the
  transfers derived again.

### Conditions

`regions.cond(id)` is a tree over the `Branch` terminators of blocks:

| `Cond` | True when |
| --- | --- |
| `Leaf { block, negated }` | the branch of `block` takes its first edge (its condition value is 1); the opposite when `negated` |
| `Not(c)` | `c` is false |
| `And(a, b)` | `a` and `b`; `b` is evaluated only when `a` is true |
| `Or(a, b)` | `a` or `b`; `b` is evaluated only when `a` is false |

The first leaf is the `head` of the `If`: its instructions have already run as statements. Every other leaf
is an **operand block**: its instructions are evaluated as part of the condition, at the point where
short-circuit evaluation reaches the leaf. An operand block is guaranteed to

- be entered only by edges of earlier leaves of the same condition (it runs exactly when the CFG runs it),
- take no block parameters, and
- be a *condition block* (`condition_blocks`): every instruction before its `Branch` is pure and cannot
  trap (`Function::is_removable_when_unused`) or is a `Load`, and no value it defines is used outside the
  block or as a block argument.

So an operand block prints as one expression. Stores, calls, unknown effects, `TrapIf` and divisions keep a
block out of conditions. A `Load` is allowed: it is evaluated exactly when the original block runs, and no
instruction with an effect can stand between the loads of an operand block and its branch; a load whose value
does not reach the condition is dead and may be dropped (premise P7). The height of a condition tree is at
most `MAX_COND_DEPTH` (24), every node counted, `Not` included (a leaf is 1).

An **arm** of an `If` is entered by all edges that leave leaves when the condition has that outcome.
`regions.for_each_cond_exit(func, cond, f)` lists every leaf edge with `CondExit::Then`, `Else` or
`Operand(block)` (the edge enters the next operand). All edges of one arm have the same target and
**identical block arguments**: the arm is one place in the program.

### Switch cases

`regions.cases(node)` are the cases in layout order. A `Case` groups the edges of the terminator that share a
target and block arguments (`regions.case_edges(case)`, in edge order; the value of an edge is
`func.edge(e).case`, the default edge is the last edge of the terminator). `case.body` is the body the
edges enter, or `NONE` when the case is the transfer of its edges alone.

A case that completes **leaves the switch**. Only a case with `falls_through` set continues into the body of
the next case; then both have a body and the next case's block has no parameters (falling into it must not
run copies).

### Loops

`LoopInfo { node, header, form, continue_target, step }`:

- `header`: the first block of the body. Every loop is a natural loop; the body holds its blocks and
  whatever exit code the structurer kept inside.
- `continue_target`: where `Transfer::Continue` of this loop goes. When all back edges leave from the last
  node of the body (the loop's **tail**), it is the block heading that node; otherwise the header.
- `form`: a shape the tree was *found* to have. The tree is always the endless form.
  - `While`: the first node of the body is an `If` on the header without bodies, one arm `Break` of this
    loop, the other `Next`, and the header is a condition block: `while (c) { rest }`.
  - `DoWhile`: the last node is an `If` without bodies, one arm back to the header (`Next`), the other
    `Break` of this loop, and no other edge goes to the header: `do { rest; head's instructions } while (c)`.
  - `Endless` otherwise.
- `step`: for a `While` loop whose tail is a `Block` node, that block: the step of a `for`.

### Unreachable blocks, flat functions

Blocks the entry does not reach are not structured. They are listed in block order in a second body,
`regions.unreachable_root()`, one node per block without arm or case bodies; their edges are transfers like
any other (in practice `Goto`).

A function with more reachable blocks than `Options::max_blocks` (default: no limit) is not structured
either: the body is the list of its blocks in reverse postorder, `regions.is_flat()` is true, there are no
loops and no bodies. This is also the shape every consumer can fall back on.

## 2. Transfers: where every edge and its copies go

`regions.transfer(edge)` is defined for every edge of every live block:

| `Transfer` | The edge leads to | C |
| --- | --- | --- |
| `Next` | where control continues anyway (see `follow` below) | nothing (but see switch cases below) |
| `Break(node)` | what follows the loop or switch `node` | `break;` when `node` is the innermost enclosing loop or switch, else `goto` |
| `Continue(node)` | the `continue_target` of the loop `node` | `continue;` when `node` is the innermost enclosing loop **and** the printed loop form makes C's `continue` go there (below), else `goto` |
| `Goto` | the label of its target block | `goto L;` |
| `Operand` | the next operand of the condition it is in | nothing: the edge has no arguments |

**`follow`**, the block control reaches when a node completes:

- the first block of the next node in the body (`regions.entry_block(next)`), if there is one; otherwise
- for the body of an `If` arm: the follow of the `If`;
- for a case body: the first block of the next case's body if the case `falls_through`, else the follow of
  the `Switch`;
- for a loop body: the loop's header (the body starts again);
- for the function body and the unreachable list: nothing.

An edge with an arm or case body is always `Next` and its target is the first block of that body. A
body-less arm or case edge is `Next` exactly when its target is the follow of its `If` / `Switch`. An edge into
a copy is `Next` too: the copy is the body it enters, or the node that follows its place.

In C a case does not leave its switch by itself, so a C printer ends every case body that is not marked
`falls_through` with `break;` (it may leave it out when the body cannot complete), prints a body-less case
whose transfer is `Next` as `case ..: break;`, and may drop such a case altogether when it holds the default
edge and has no copies.

**Copies.** The block arguments of an edge are a parallel copy into the target's parameters. They are
printed at the transfer, before the jump if there is one:

| Edge of | Place of its copies |
| --- | --- |
| a `Block` node's `Jump` | after the block's instructions |
| an `If` arm | first thing in the arm, once for all its edges (they are identical); an arm that is only `Next` with copies still prints them: `if (c) { x = a; }` |
| a `Switch` case | after the case labels, once for all its edges |
| `Operand` | none exist |

**Labels.** `regions.has_label(block)` is set for the target of every `Goto` and of every `Break` /
`Continue` that C cannot write without a label (not of the innermost loop or switch, respectively loop). A
label stands directly in front of the block's own instructions, after any copies of the arm that owns the
block: whoever jumps to a label has made its own copies. An emitter may add labels (next point).

**Loop forms and `continue`.** The endless form is always correct. The other forms are permissions:

- `While` prints as `while (c) { rest }` if the exit arm has no copies, or if it has and no other transfer
  breaks this loop (then they go after the loop). Copies of the other arm open the body.
- `DoWhile` prints as `do { .. } while (c)` if the repeating arm has no copies; the exit arm as for `While`.
- With `continue_target == header`, `continue;` is right in the endless and `while` forms.
- With a tail as `continue_target`, `continue;` is right only if the printed form makes C continue there:
  a `do-while` whose test is the tail and whose head prints nothing but the condition, or a
  `for (;; step)` whose third clause is the whole tail block. Otherwise print `goto` to a label the emitter
  puts on the tail.

Whether copies vanish (coalesced variables) is the emitter's knowledge, which is why forms are not decided
here.

## 3. Invariants and `verify_regions`

`verify_regions(func, cfg, regions)` proves that the tree represents the CFG exactly. It shares no code with
the builder or the resolver except `condition_blocks`. From the tree alone it computes `follow` for every
node, then for every edge of every block the block its transfer leads to, and compares it with the target of
the CFG edge. It returns the first `RegionError { kind, node, block, edge, detail, reached }`: `detail` says
which check of the kind failed, `reached` is where a wrong transfer leads instead of the edge's target, and
`error.describe(func, regions)` prints it with the node's kind and head and every block's machine address
(`WrongTarget: the transfer leads to another block than the edge's target; at block n3 (b2 @0x401020); edge
e4 b2 @0x401020 -> b4 @0x401040, reaches b3 @0x401030`). `verify_regions_with` takes a `VerifyScratch` and
allocates nothing in the steady state: the pipeline checks every tree it prints (PIPELINE.md, "The tree
check").

| Checked | `RegionErrorKind` |
| --- | --- |
| nodes form trees: valid ids, no node reached twice | `BadNode` |
| every live block occurs exactly once as an original, at the node `node_of` names; reachable blocks in the body, the others in the unreachable list; copies only as `Block` or `If` nodes, of live blocks of the right list | `BadBlock`, `MissingBlock` |
| node kind matches the terminator (`Jump` or none, `Branch`, `Switch`) | `WrongTerminator` |
| condition trees are well formed (valid ids), at most `MAX_COND_DEPTH` high counting `Not`s, first leaf = head | `BadCondition` |
| operand blocks: no parameters, condition blocks, every in-edge is an operand entry of the same condition (counted per occurrence) | `BadOperand` |
| each transfer leads to the edge's target: `Next` to the follow, `Break(n)` to the follow of `n`, `Continue(n)` to `n`'s continue target; an edge inside a condition is `Operand`, without arguments, into the operand that short-circuit evaluation reaches | `WrongTarget`, `BadTransfer` |
| `Break`/`Continue` name a loop or switch (a loop) that encloses the edge | `BadJumpScope` |
| the edges of one arm or case agree on target and arguments | `MixedArm` |
| a body is entered by the edges of its arm or case | `BodyNotEntered` |
| the cases of a switch hold each edge of its terminator exactly once | `BadCases` |
| `falls_through` only where both cases have a body and the next takes no parameters | `BadFallthrough` |
| labels are exactly the targets of jumps C writes as `goto` | `BadLabel` |
| loop records: node, header, continue target (header or tail), the claimed form, the step | `BadLoopInfo` |

Which branch outcome leads where is part of the check: a leaf's taken edge is followed for "true" (or
"false" when negated) through `And`/`Or`/`Not`. Case values are not copied into the tree, so they cannot
disagree with the function. Copies are checked like any node: each occurrence's edges must lead to their
targets from where that occurrence stands, and a copy, since it runs the block's own instructions, needs no
other proof. The tests run the verifier on every tree, and the unit tests show that it rejects each kind of
damage, including random single faults (1,200 trees, five faults each: a jump turned into a fallthrough, a
fallthrough into a goto, a label added or removed, a node unlinked, a copy turned into an original or the
original into a copy).

Transfers are **derived, not chosen**: `resolve.rs` assigns them from the finished tree by the rules of
section 2 (`Next` if the target is the follow; else the innermost enclosing construct that a `break` or
`continue` takes there, preferring what C prints without a label; else `Goto`). The builder only decides the
shape of the tree. A bad heuristic costs gotos, never correctness.

## 4. Algorithm

Dominator-driven placement, loops from the loop forest, lexical resolution of the edges. Why not iterative
collapse with a goto search (open-decomp's algorithm, in the family of Ghidra's): in open-decomp its cost is
not linear (the eight best candidate edges are simulated on a copy of the graph, under a work budget), and
its failure mode is a search that gives up. Why not pure dominator-tree structuring ("Beyond Relooper"): it nests everything a loop header
dominates inside the loop and every join inside labelled blocks, which C can only print with gotos. The
mix keeps both strengths: each block is placed once from local facts, and anything the shape cannot express
falls out as a `goto` in the resolution step. All steps are linear in blocks plus edges (the loop forest
uses a union-find; the few searches up the dominator tree are capped at 256 steps).

1. **Loop forest** (`LoopForest`, reusable on its own). A back edge is an edge whose target dominates its
   source; all back edges of one header form one natural loop; bodies are found innermost first by walking
   predecessors, skipping over inner loops through a union-find. Loop ids are a preorder of the forest, so a
   body is a contiguous slice and `contains` is an interval test. A retreating edge whose target does not
   dominate its source closes an **irreducible** cycle: it forms no loop and is listed in
   `irreducible_edges()`. Such a cycle gets no `Loop` node; its retreating edge becomes a `goto`.
2. **Per-block facts**, bottom-up over the dominator tree: forward in-degree (edges from unreachable
   blocks and back edges do not count), subtree size, and whether an edge leaves the subtree (a subtree
   without one is a *sink*: it only returns). Per loop: whether an edge of the body leaves the header's
   dominator subtree, and up to four exit targets.
3. **Conditions.** `condition_blocks`, one pass over the instructions. Then, in reverse postorder, the
   condition of each branching block absorbs the block one of its outcomes leads to, as long as that block
   (a) is entered only by edges of that outcome, (b) is a condition block without parameters, (c) has an
   outcome going to the same target as the other outcome of the absorbing condition, with identical block
   arguments. `x true -> y` gives `x && y`, `x false -> y` gives `x || y`, with `Not` where the polarity
   needs it. Absorbed operands can be compound, which gives `a && (b || c)`. Absorbing stops where the
   condition would grow higher than `MAX_COND_DEPTH`; a compound operand that enters negated counts its
   `Not` (`a && !(b || !(c && ..))` adds two levels per test: before this was counted such chains reached
   47 levels in Godot and node, and the verifier rejected the trees).
4. **Tails** (`find_tails`, successors first). A block is a tail as defined in section 1 (an exit, a jump
   to a tail, or a test whose outcomes lead to tails entered only from it or copyable themselves, within
   the bounds). A tail entered by two or more forward edges is *copyable*. A block that may occur several
   times (a copyable tail, or a block of a tail entered only from one) is *in a copy*: inside it every jump
   must lead the same way at every occurrence, so its arms and jumps get a copy of a copyable target
   unconditionally unless they fall into it, and never use `break`/`continue` instead. Since nothing a tail
   runs leads anywhere but to the end of the function, copying it changes no other block's dominators: the
   per-block facts treat an edge into a copyable tail as entering a copy of the source's own (it does not
   leave the source's subtree, it is no loop exit).
5. **Placement**, bottom-up. Each block is placed relative to the (head of the condition of the) block
   that immediately dominates it, by the first rule that applies: loop tail, loop-exit candidate, arm,
   fallthrough case, follower.
   - *arm*: every forward edge into it comes from one arm of the `if`, or from the cases of the `switch`;
     it is that arm's body;
   - *fallthrough case*: a case target whose other predecessors all lie in one other case's body, if some
     case needs the place after the switch for another block; it is laid out right after that case;
   - *follower*: a node after its dominator's node, in reverse postorder. A sink with several entries is
     kept only if the node before it can fall into it; otherwise it is *deferred* to the end of the function.
     A copyable sink is never deferred: it gets no place of its own (`Place::Copy`) and every way into it
     gets a copy, the first being the original; and it does not take the place after a node that also
     completes into a join that is no copyable tail;
   - *loop tail*: when all back edges of a loop leave one block (other than the header), that block is the
     last node of the loop body, whatever dominates it: the step of a `for`, the test of a `do-while`;
   - *loop exits*: a block outside a loop whose dominator is inside is a candidate **follow** of the
     outermost such loop. The follow is the candidate with the most in-edges that become plain `break`s
     (an edge from an inner loop or from inside a switch of the loop does not count; a candidate that could
     stay inside as an arm or a join loses its other edges). Ties: the exit of the loop's own test, a join,
     a block that leads on rather than only returns, the larger continuation, the later block. A candidate that leads into another candidate is never the
     follow. Without a gain a loop gets a follow only if that reads as its exit, and not if the loop also
     leaves to a block its header does not dominate (only a loop with nothing after it reaches such a block
     by `break`). Gains are ranked first among candidates that are no copyable tails (a jump to a copyable
     tail becomes a copy anyway), then the copyable tails' own. Other candidates stay inside the loop as arms
     or joins, are copied (copyable tails), deferred (sinks), or follow the follow.
6. **Emission**, top-down, writing nodes. Shape decisions that need to know what follows a node are made
   here, from a bounded summary of where each fragment can end:
   - an `if`/`else` whose one arm cannot reach what follows the `if` gives up the `else`: the other body
     follows the `if` (`if (c) return; rest`). The same for an arm that is the loop's `continue` in front
     of a longer body;
   - when a single case of a switch can reach what follows it, that code moves after the switch: the last
     join of the case body (so jumps to it become `break`s), or the whole default body
     (`switch (x) { case 1: return a; } rest`);
   - a body that would nest deeper than `max_depth` is laid out at the end of the enclosing loop body or of
     the function; a loop that would is not formed;
   - **copies**, lazily: an arm, a case or a jump block whose target is a copyable tail gets a copy as its
     body (respectively as the next node) unless control reaches the target anyway: it is what follows,
     or the target of a plain `break`/`continue`. Copies come out of a budget of as many blocks as the
     function has; the first occurrence of a tail without a place of its own is free. A copied test laid out
     at `max_depth`, where its arms cannot nest, would resolve differently from its other copies: the
     function is then structured again with chain tails only;
   - **guards**: an `if` whose one arm goes on to a copyable tail that follows it anyway, opposite a body of
     four or more blocks, gets a copy of the tail in that arm and lets the body follow:
     `if (c) return 0; rest` rather than `if (!c) { rest } return 0;`;
   - a **switch** whose cases jump more often to what comes after its followers (the joins its head
     dominates) than to the first of them moves those followers to the end of the enclosing loop body or of
     the function, so the jumps to what follows become `break`s (`sqlite3VdbeExec`: the `pOp++` after the
     big `switch`, 234 gotos).
7. **Resolution** (section 2), top down, then loop forms and tails are read off the finished tree. Then
   the copies nothing enters are removed (`prune.rs`, "Copies" in section 1): a copy after a node that cannot
   complete (C's "can complete normally": a block whose jump is not `Next`, an exit, an `if` none of whose
   arms completes, a loop no edge `break`s, a switch none of whose cases leaves it), and when one was, the
   transfers are resolved again on the smaller tree. While it
   resolves a body, an `if` without bodies whose one arm falls into the next node and whose other arm would
   be a `goto` to a later node of the same body **adopts** the nodes in between as the falling arm's body
   (when they fit under `max_depth`): only that arm falls into them, whatever else enters them jumps there
   wherever they are, and they still fall into what followed them. The `goto` becomes the fallthrough
   (`if (c) goto L; X; L:` becomes `if (!c) { X } L:`). Moved runs are resolved, and refined, in their new
   place. Not done in flat bodies.

Determinism: every order is reverse postorder or edge order; no hashing.

## 5. What produces gotos

A `goto` is what remains when the target of an edge is neither the follow of its place nor reachable by
`break`/`continue`. `Break`/`Continue` of a construct that is not the innermost one are kept as such (a
printer with labelled breaks can use them) and counted separately; C prints them as `goto`.

**On real code.** `cargo run --release -p fd-structure --example goto_census -- FILE [--list] [--unthread]`
structures every function of a binary (the IR after the analysis, printed and parsed back; with
`--unthread` after `fd_opt::unthread_structured` too, which is what the pipeline structures),
checks every tree with `verify_regions`, and classifies every jump C prints as `goto` by the shape around
it, first class that applies:

| Class | The jump | Remedy |
| --- | --- | --- |
| `Irreducible` | closes or enters a cycle with two entries | node splitting (not done) |
| `Continue` | is a back edge that C cannot write as `continue` (an outer loop) | |
| `ExitSmall`/`ExitLarge`/`ExitChain` | goes to a block that ends the function (with at most 8 instructions besides parameters and terminator, more, or through up to four jump blocks) | copies (section 1) |
| `MultiBreak` | leaves two constructs at once (out of a loop from inside a `switch`, out of two loops) | exit flags in the emitter |
| `CondShape` | is in an `&&`/`||` that did not form: the second test has an effect, computes a value used elsewhere (often a register a call snapshot reads, until analysis narrows snapshots), has parameters | comma operands in the emitter; snapshot narrowing |
| `ToLatch` | goes to a latch that is not the loop's continue target (a loop with several back edges) | |
| `KnownTest` | skips a test right after its place that also leads to the target: the compiler knew the outcome (jump threading) | un-threading in the simplifier |
| `Threaded` | leaves a test that has the same two successors as another test of the function: a test the compiler copied into the paths that lead to it | merging such tests in the simplifier |
| `SkipsTest` | skips code that contains a test with an edge to the target (two joins that cross) | duplicating the code in between |
| `Switch` | leaves a switch head or a case body | |
| `LoopExit` | leaves a loop to a block that is not its follow | |
| `Join` | any other forward jump to a join | |

Measured on `sqlite-gcc-O2` (1,646 functions), before and after this work:

| Class | before | after |
| --- | --- | --- |
| `Irreducible` | 105 | 103 |
| `Continue` | 52 | 45 |
| `ExitSmall` + `ExitLarge` + `ExitChain` | 1,916 + 91 + 1,276 | 3 + 1 + 26 |
| `MultiBreak` | 151 | 154 |
| `CondShape` | 382 | 321 |
| `ToLatch` | 406 | 150 |
| `KnownTest` | 543 | 426 |
| `Threaded` | 859 | 661 |
| `SkipsTest` | 2,012 | 1,637 |
| `Switch` | 361 | 341 |
| `LoopExit` | 88 | 72 |
| `Join` | 1,715 | 1,306 |
| total C gotos | 9,957 | 5,246 |

`KnownTest` and `Threaded` (21 % of what remains) are the compiler's jump threading by construction;
`SkipsTest` (31 %) are joins that cross, mostly made by the same threading and by tail merging: at `-O0` the
three classes hold 143 jumps, of which 94 are `goto` statements of the source. SQLite's own source has about 1,000 `goto` statements; the remaining gotos are
concentrated: the top 1 % of the functions hold 43 %, the top 10 % hold 88 %, and 447 of 1,646 functions
have any (807 before). `sqlite3VdbeExec` alone has 524 (771 before; its source has 250).

At `-O0` (`sqlite-gcc-O0`, 2,678 functions): 1,841 C gotos before, 370 after, in 129 functions (608 before).
Mapped to the source lines of the jumps (the same build with `-g`, `addr2line`): 113 are `goto` statements of
the source, 34 `break`s and 3 `continue`s (mostly the jump out of a loop to an empty block that the loop's
normal exit also passes through, `unixNextSystemCall`: a block between the two exits that prints nothing but
is a different block), 31 `return`s whose exit is too large to copy or reached through a large chain, and
189 other jumps. By class: 85 `CondShape` (a second test that stores, calls, or computes a value that a
call's register snapshot reads), 126 `Join`, 107 `SkipsTest`, 32 `KnownTest`, the rest below 10 each.

**Which compiler transformations.** SQLite built again with the corpus command line
(`gcc -O2 main.c sqlite3.c`, gcc 14.2; the build reproduces `bin/sqlite-gcc-O2` byte for byte)
and one family of passes turned off, census without the rewrites of OPT.md section 5:

| `gcc -O2` and | C gotos | labels | blocks |
| --- | --- | --- | --- |
| nothing (the corpus binary) | 5,233 | 2,836 | 46,443 |
| `-fno-thread-jumps` | 3,303 | 1,829 | 44,362 |
| `-fno-tree-dominator-opts` | 4,823 | 2,605 | 46,126 |
| `-fno-tree-vrp` | 5,251 | 2,851 | 46,398 |
| `-fno-crossjumping -fno-tree-tail-merge` | 5,298 | 2,643 | 48,160 |
| `-fno-reorder-blocks` | 5,233 | 2,836 | 46,443 |
| `-fno-tree-ch` (loop header copying) | 4,674 | 2,528 | 45,385 |
| the first five together | 3,074 | 1,678 | 45,413 |

Jump threading makes 37 % of the gotos (and 2,081 blocks: the threader copies the blocks on
the path it threads); loop header copying 11 %; tail merging *removes* a few. OPT.md section 5
takes part of the threading back (the rest is copies the threader specialised, which no longer
compute the same thing as their original).

**After the CFG rewrites** of OPT.md section 5 (`goto_census --unthread`, what the pipeline
structures): on `sqlite-gcc-O2` 4,133 C gotos (5,233 without), `Threaded` 660 → 280, `KnownTest`
420 → 268, `CondShape` 319 → 169, `Join` 1,303 → 1,077, `SkipsTest` 1,636 → 1,546; OPT.md
section 5 has the table per binary.

**Rotated loops.** Compilers turn `while (c) body` into `if (c) do body while (c')`. A `do-while` whose
guard `if` leads, on its other arm, exactly where the loop exits: 77 on `sqlite-gcc-O2` (of 1,245
`do-while`s; 116 of 1,297 before), 3 at `-O0`. Printing them as `while` needs proof that the guard and the latch test are the same
condition on the loop's header parameters (the guard on the entry arguments, the latch on the back-edge
arguments); that is a comparison of expressions the emitter builds, so it belongs there. The tree gives what
it needs: the guard is the `If` whose arm starts with (or falls into) the `Loop` node, and the latch is the
loop's last node.

## 6. Metrics

`Metrics::of(func, regions)`: blocks (originals), copies and the instructions in them, unreachable blocks, nodes, `if`s, switches, cases, case fallthroughs,
loops by form (`loops_endless`, `loops_while`, `loops_do_while`, and `loops_with_step`), short-circuit
conditions and their operators, `gotos`, `labels`, plain `breaks` / `continues`, `labeled_breaks` /
`labeled_continues`, `max_depth`. Jumps are counted per site: a `Jump`, one arm of an `if`, one case.
`c_gotos()` = gotos + labelled breaks and continues, the number a C printer writes. `add` sums the counters
of many functions (the corpus dashboard). `dump(func, regions)` prints a tree in a stable text form, described
at the top of `dump.rs` and used by the tests.

## 7. Measured

**Real code**, `goto_census` on every function (godot: the 20,000 functions with the smallest hash of their
address, as `selfcheck --sample`, under a 6 GB memory cap), `main` at dda74f1 (stack analysis before
structuring) against the change.
`verify_regions` passes on every function of every binary. No function of any of them has more gotos than
before (compared function by function).

| binary | C gotos | gotos | labels | ifs | loops while / do-while / endless | short-circuit | max depth | nested >=4 | copies (IR insts) | functions with a goto |
|---|---|---|---|---|---|---|---|---|---|---|
| sqlite-gcc-O2 | 9957 -> 5246 | 9547 -> 4963 | 4565 -> 2843 | 24226 -> 25078 | 171/1297/853 -> 223/1245/853 | 1615 -> 1641 | 24 -> 24 | 43% -> 31% | 9748 (87806) | 807 of 1646 -> 447 |
| sqlite-clang-O2 | 9601 -> 5208 | 9154 -> 4892 | 4456 -> 2944 | 28259 -> 28940 | 163/1761/1010 -> 168/1770/996 | 1695 -> 1715 | 26 -> 23 | 46% -> 35% | 9164 (70466) | 900 of 1640 -> 565 |
| sqlite-gcc-O0 | 1841 -> 370 | 1812 -> 357 | 869 -> 204 | 12993 -> 13131 | 791/86/524 -> 783/82/536 | 1463 -> 1472 | 18 -> 18 | 29% -> 24% | 3388 (22296) | 608 of 2678 -> 129 |
| sqlite-pe-O2.exe | 10511 -> 5531 | 10026 -> 5193 | 4866 -> 3099 | 30679 -> 31383 | 172/2046/1063 -> 177/2038/1066 | 1965 -> 1984 | 26 -> 23 | 44% -> 33% | 10155 (56522) | 1062 of 2188 -> 620 |
| lua-gcc-O2 | 1791 -> 1038 | 1723 -> 1019 | 668 -> 342 | 3741 -> 3809 | 11/203/160 -> 13/181/180 | 192 -> 194 | 12 -> 10 | 21% -> 17% | 1279 (9722) | 207 of 778 -> 86 |
| m-gcc-O2 | 1 -> 0 | 1 -> 0 | 1 -> 0 | 50 -> 50 | 0/12/1 -> 0/11/2 | 0 -> 0 | 4 -> 4 | 1% -> 1% | 2 (18) | 1 of 34 -> 0 |
| godot | 56927 -> 31485 | 55342 -> 30445 | 29885 -> 19136 | 211596 -> 216259 | 823/10033/5265 -> 867/9912/5342 | 26429 -> 26739 | 85 -> 85 | 37% -> 27% | 54192 (362304) | 7249 of 20000 -> 3862 |

`ifs` and `short-circuit` count copies of `if`s too. "nested >=4" is the share of nodes nested four levels
or deeper. The copies add 19 % IR instructions to the printed tree on `sqlite-gcc-O2` (87,806 to 459,631;
a copied block repeats its return or call snapshot);
`fd-emit`'s `emit_corpus` prints 9 % more text (11.89 to 12.95 MB) and 5 % more statements, and its count of
printed `goto` statements goes from 10,893 to 6,286 (`-O0`: 2,315 to 843), with 0 failures of its AST check
(the emitted program interpreted against the IR) on `sqlite-gcc-O2`, `-O0`, `sqlite-pe-O2.exe`,
`lua-gcc-O2` and `m-gcc-O2`.

**Throughput on real code**, `goto_census --jobs 1` (one thread; best of five `structure` calls per function,
summed; CFG and dominator tree before; a loaded machine, load 8 to 10 on 6 cores):

| Binary | before | after |
| --- | --- | --- |
| `sqlite-gcc-O2`, 46,455 blocks | 16.6 to 17.0 ms, 2.8 M blocks/s | 19.9 to 20.1 ms, 2.3 M blocks/s |
| godot sample, 424,432 blocks | 129.6 to 130.1 ms, 3.3 M blocks/s | 154.9 to 156.0 ms, 2.7 M blocks/s |

A factor of 1.2. Most of the extra time is the copies (more nodes) and the scan of instructions of
candidate tails.

Tests (`cargo test -p fd-structure`): 43 shapes with their expected tree (one a chain of thirty negated
tests), 9 of copies and guards; loop forest against the definition on 600 random graphs; verifier fault
tests and its messages; and the fuzzers below, every tree verified, the small ones also in flat mode,
without short-circuit and with `max_depth` 0, 1, 2.

**Structured programs.** Random ASTs of `if`/`else`, `while`, `do-while`, `for`, `for (;;)`, `switch` with
fallthrough and default, `break`, `continue`, `return`, `&&`/`||`/`!` conditions (with
`ProgramOptions::long_conditions` also chains of 8 to 40 tests whose operands mostly enter negated, higher
than `MAX_COND_DEPTH`: `long_conditions_verify` and the deep run), lowered to a CFG directly
("raw") and after jump threading and block merging ("simplified"). Excluded from the goto count, because
they have no goto-free form without changing the graph: programs with a loop that can never repeat (it is no
loop in the graph, its `break` is a jump out of straight-line code), and, for simplified graphs, programs
with a `break`/`continue` directly after a loop or switch or a loop that starts the body of a `do-while`
or endless loop.

| Corpus | Graphs counted | With a goto (before) | Gotos (before) |
| --- | --- | --- | --- |
| depth-3 programs, raw (deep run, 30,000 programs) | 16,096 | 60 (144) | 67 (157) |
| depth-3 programs, simplified | 12,428 | 53 (92) | 70 (123) |
| depth-5 programs, raw (2,000 programs) | 426 | 2 (4) | 2 (4) |
| depth-5 programs, simplified | 346 | 0 (1) | 0 (3) |
| depth-3 programs in the default test run (1,500 programs), raw / simplified | 791 / 619 | 3 / 3 (4 / 2) | 4 / 4 (5 / 3) |
| depth-4 programs with stores in half of the `&&`/`||` operands, raw / simplified | 1,613 / 1,189 | 441 / 178 (509 / 234) | 1,076 / 351 (1,422 / 530) |

The test asserts at most 2 % of the graphs with a goto (`structured_programs_need_no_goto`); the last row is
the "operand with an effect" cause and has no bound.

**Arbitrary graphs** (irreducible, unreachable blocks, parameters): 3,000 graphs of up to 40 blocks per test
run; 300,000 graphs of up to 2,000 blocks (12.0 M blocks) in the deep run
(`cargo test --release -p fd-structure --test fuzz -- --ignored`, about a minute). All verify.

**Synthetic throughput**, `cargo run --release -p fd-structure --example structure_bench`, one core, best of
five, `structure` alone (CFG and dominator tree computed before), load 9 on 6 cores:

| Workload | Functions | Blocks | Insts/block | `structure`, M blocks/s | `Cfg`+`DomTree`, M blocks/s | C gotos | Max depth |
| --- | --- | --- | --- | --- | --- | --- | --- |
| programs, small | 4,000 | 62,980 | 3.2 | 1.74 | 4.14 | 2 | 6 |
| programs, medium | 2,000 | 84,084 | 3.1 | 1.86 | 4.80 | 68 | 8 |
| programs, large | 200 | 49,524 | 3.1 | 1.80 | 4.97 | 121 | 10 |
| programs, unsimplified | 2,000 | 108,117 | 2.6 | 1.85 | 5.14 | 27 | 8 |
| medium, 12 insts/block | 2,000 | 84,084 | 12.1 | 1.43 | 3.89 | 68 | 8 |
| random, 5-64 blocks | 2,000 | 68,857 | 2.6 | 1.95 | 7.72 | 73,439 | 15 |
| random, 10,000 blocks | 1 | 10,000 | 2.4 | 4.64 | 26.51 | 15,030 | 0 |
| random, 100,000 blocks | 1 | 100,000 | 2.4 | 0.94 | 3.98 | 100,348 | 23 |
| random non-local, 10,000 | 1 | 10,000 | 2.4 | 1.76 | 4.15 | 9,380 | 6 |
| 10,000 sequential ifs | 1 | 20,001 | 3.0 | 3.70 | 9.75 | 0 | 1 |
| 10,000 nested ifs | 1 | 10,002 | 4.0 | 3.63 | 8.79 | 0 | 3 |
| 10,000 nested loops | 1 | 20,002 | 2.5 | 2.51 | 10.44 | 9,904 | 96 |
| 5,000-case switch | 1 | 4,002 | 2.0 | 4.22 | 7.69 | 0 | 1 |
| 50,000-case switch | 1 | 40,002 | 2.0 | 3.85 | 8.45 | 0 | 1 |
| 3,000 irreducible cycles | 1 | 9,001 | 3.0 | 2.15 | 10.04 | 6,024 | 96 |

"programs" are the structured programs of the fuzzer (depth 2, 3, 5; all of them, the excluded classes
included, hence the gotos); the "12 insts/block" row pads every block with pure instructions to the size
blocks have in lifted code. The 10,000-block random graph is almost entirely unreachable from its entry, so
it measures the flat list. The nested `if`s share their exit, a return: each of them now returns on the spot
(a guard with a copy). The nested loops show the depth limit: one goto per level beyond 96.

Nothing is allocated in the steady state (counted by the example's allocator). Time per block grows with
the number of instructions because of the passes that find condition blocks and tails, and with function
size because the per-block tables stop fitting the caches.

### Shared code: what is repeated and what is written once

`scripts/shape.py EXPORT [--ghidra OUTDIR]` counts where statements go in an export (lines, `goto`s,
labels, loops by printed form, statements C can never reach, the split loop steps of EMIT.md section 5)
and compares the line count of each function with Ghidra's text of it (the benchmark's
`bench-ghidra/<name>/ghidra-1/out`, OpenTTD's `ghidra-4`). The `duplicated:` line of `fast-decomp bench`
gives the statements printed for copies of exit tails and the instructions of the joins un-threading
copies (OPT.md section 5). Before (`main` at b13c4e0) and after this section's rules (copies of exits with
at most one effect and no test, copies nothing enters removed, splits of joins with at most one effect,
the do-while back-edge copies, one-line jumps, no `else` after a jump, fused returns; EMIT.md section 5):

| | stripped `sqlite-gcc-O2` | stripped `lua-gcc-O2` | `sqlite-pe-O2.exe` | OpenTTD | Godot |
| --- | --- | --- | --- | --- | --- |
| statements (calls) in copies of exit tails | 15,264 (2,093) → 5,585 (645) | 1,900 (330) → 1,097 (175) | 13,111 (1,709) → 6,441 (530) | 66,117 (10,981) → 38,348 (4,699) | 592,145 (139,314) → 222,153 (31,902) |
| instructions (calls) in copies of joins | 8,455 (512) → 6,472 (399) | 1,147 (44) → 966 (16) | 9,445 (442) → 8,194 (421) | 21,579 (1,432) → 20,297 (2,086) | 384,949 (36,379) → 190,821 (19,118) |
| lines of the export | 185,377 → 163,947 | 34,274 → 31,970 | 239,194 → 218,442 | 2,112,711 → 2,019,952 | 13,059,826 → 12,147,713 |
| C tokens | 1,447,333 → 1,302,743 | 256,407 → 245,954 | 2,050,236 → 1,958,546 | 15,130,850 → 14,752,910 | 104,846,293 → 100,013,701 |
| `goto`s / labels | 5,048 / 2,409 → 5,889 / 2,815 | 1,035 / 295 → 1,114 / 348 | 5,252 / 2,575 → 6,008 / 2,904 | 12,491 / 6,994 → 14,520 / 8,138 | 203,802 / 94,738 → 260,671 / 127,121 |
| functions without a `goto` | 1,119 → 1,042 | 605 → 594 | 1,453 → 1,379 | 109,234 → 108,869 | 113,944 → 106,536 |
| statements C never reaches | 521 → 10 | 94 → 4 | 502 → 16 | 3,293 → 8 | 21,483 → 2,424 |
| loops `for (;;)` / `while` / `for` / `do-while` | 1,491 / 313 / 16 / 519 → 1,018 / 355 / 22 / 943 | 285 / 18 / 4 / 67 → 190 / 26 / 4 / 154 | 2,216 / 267 / 31 / 768 → 1,413 / 331 / 31 / 1,507 | 9,802 / 6,385 / 95 / 4,374 → 4,876 / 7,210 / 489 / 8,081 | 72,427 / 9,286 / 1,098 / 30,304 → 40,514 / 11,871 / 3,296 / 57,417 |
| split steps (`if (c) i = i + 1; else break;`) | 152 → 63 | 12 → 4 | 544 → 124 | 1,812 → 201 | 8,859 → 694 |

On the functions both tools print (Godot has no Ghidra run):

| | `sqlite-gcc-O2` (1,020) | `lua-gcc-O2` (481) | `sqlite-pe-O2.exe` (2,087) | OpenTTD (44,465) |
| --- | --- | --- | --- | --- |
| lines, fast-decomp / Ghidra | 155,137 → 136,981 / 115,669 | 27,943 → 26,056 / 22,840 | 228,151 → 208,164 / 213,917 | 1,675,234 → 1,586,589 / 1,609,350 |
| median and 90th percentile of the line ratio | 1.19, 1.49 → 1.08, 1.31 | 1.06, 1.38 → 1.00, 1.25 | 1.04, 1.41 → 1.00, 1.25 | 1.00, 1.30 → 1.00, 1.20 |
| `goto`s, fast-decomp / Ghidra | 4,527 → 5,167 / 5,278 | 969 → 1,039 / 994 | 4,719 → 5,465 / 5,871 | 12,217 → 14,233 / 13,559 |

The trade, measured on stripped `sqlite-gcc-O2` while choosing the bounds (export lines on the common
functions, `goto`s): copies of tails with six effects 155.1k, 4,527; with none 137.7k, 6,027 (joins
split with any effect) ; one effect and no test, joins with at most one 137.0k, 5,167. Lua's excess over
Ghidra is `luaV_execute` alone (673 `goto`s against 474; 366 against 520 in the other functions); OpenTTD's
`goto`s that rose are spread over 942 functions, mostly joins that are no exits and that a split with
two effects would have removed. The fifty functions with the largest excess of lines over Ghidra are long
by their statements, not by their shape (excess summed over them, stripped `sqlite-gcc-O2`):
assignments to variables 8,608, stores 3,204, declarations 2,164, braces 1,841, other control lines 773,
calls 393, `goto`s 192, `return`s 179, labels -508.

## 8. Limits

- Irreducible cycles are not loops. Loops that share a header are one loop; a loop with several latches
  continues at its header, so jumps to one of the latches are gotos (`ToLatch`).
- The follow of a loop and the join of a switch are chosen greedily from local counts.
- Copies are made only of tails, which end the function, and only of those that repeat at most one
  statement: a function with many exits that each run a cleanup prints them as `goto`s to it (Godot:
  +28 % `goto`s for -7 % lines). A `goto` to the label that comes next anyway is left (five on stripped
  `sqlite-gcc-O2`, from a latch the compiler duplicated and un-threading merged). Joins that cross (`SkipsTest`), mostly from jump
  threading, would need copies of code that continues, with transfers that differ between occurrences;
  the tree has one transfer per edge. `fd_opt::unthread_structured` copies such joins in the IR
  instead (OPT.md section 5), where the tree gets better for it.
- Unreachable blocks and flat functions are lists of labelled blocks.
- `max_depth` (96) bounds nesting: code nested deeper in the source comes out with gotos.
- `condition_blocks` scans every instruction once per function, the tail search the instructions of
  blocks that may end the function; the forms `While` and the short-circuit operands depend on the first.
- `structure` changes no IR. The passes in front of it (merging copied tests, un-threading jumps, node
  splitting of crossed joins) are `fd_opt::unthread_structured` (OPT.md section 5); header splitting is
  not done.
