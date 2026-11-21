# Control-flow structuring

`fd-structure` turns the CFG of an SSA function into a **region tree**: blocks, `if`s with short-circuit
conditions, loops, `switch`es, and one *transfer* per CFG edge saying whether the edge is a fallthrough, a
`break`, a `continue` or a `goto`. `fd-emit` prints the tree. The function is only read.

This page is normative for the tree (sections 1 to 3): the emitter is written from it. Code:
`crates/fd-structure/src/` (`regions.rs` the tree, `loops.rs` the loop forest, `purity.rs` condition blocks,
`build.rs` placement and emission, `resolve.rs` transfers and loop forms, `verify.rs` the checker,
`metrics.rs`, `dump.rs`, `tails.rs` the optional exit-block duplication).

```rust
let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());   // one pair per thread
structure(&func, &cfg, &dom, &mut regions, &mut scratch);                     // never fails
verify_regions(&func, &cfg, &regions)?;                                       // tests, --verify
let metrics = Metrics::of(&func, &regions);
println!("{}", dump(&func, &regions));                                        // debug text form
```

`cfg` and `dom` (`fd_ir::Cfg`, `DomTree`) must be up to date. `structure_with` takes `Options`
(`max_depth`, `max_blocks`, `short_circuit`). After a call `scratch.loops()` is the function's `LoopForest`.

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

Every live block occurs **exactly once**: as a `Block` node, as the head of an `If` or `Switch`, or as a
later operand of a condition. `regions.node_of(block)` is the node that holds it. A depth of nesting above
`Options::max_depth` (96) does not occur, so the tree can be walked recursively.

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
most `MAX_COND_DEPTH` (24).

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
body-less arm or case edge is `Next` exactly when its target is the follow of its `If` / `Switch`.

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
the CFG edge. It returns the first `RegionError { kind, node, block, edge }`:

| Checked | `RegionErrorKind` |
| --- | --- |
| nodes form trees: valid ids, no node reached twice | `BadNode` |
| every live block occurs exactly once; reachable blocks in the body, the others in the unreachable list | `BadBlock`, `MissingBlock` |
| node kind matches the terminator (`Jump` or none, `Branch`, `Switch`) | `WrongTerminator` |
| condition trees are well formed, at most `MAX_COND_DEPTH` high, first leaf = head | `BadCondition` |
| operand blocks: no parameters, condition blocks, every in-edge is an operand entry of the same condition | `BadOperand` |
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
disagree with the function. The tests run the verifier on every tree, and the unit tests show that it rejects
each kind of damage, including random single faults (1,200 trees, four faults each).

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
   needs it. Absorbed operands can be compound, which gives `a && (b || c)`.
4. **Placement**, bottom-up. Each block is placed relative to the (head of the condition of the) block
   that immediately dominates it, by the first rule that applies: loop tail, loop-exit candidate, arm,
   fallthrough case, follower.
   - *arm*: every forward edge into it comes from one arm of the `if`, or from the cases of the `switch`;
     it is that arm's body;
   - *fallthrough case*: a case target whose other predecessors all lie in one other case's body, if some
     case needs the place after the switch for another block; it is laid out right after that case;
   - *follower*: a node after its dominator's node, in reverse postorder. A sink with several entries is
     kept only if the node before it can fall into it; otherwise it is *deferred* to the end of the function;
   - *loop tail*: when all back edges of a loop leave one block (other than the header), that block is the
     last node of the loop body, whatever dominates it: the step of a `for`, the test of a `do-while`;
   - *loop exits*: a block outside a loop whose dominator is inside is a candidate **follow** of the
     outermost such loop. The follow is the candidate with the most in-edges that become plain `break`s
     (an edge from an inner loop or from inside a switch of the loop does not count; a candidate that could
     stay inside as an arm or a join loses its other edges). Ties: the exit of the loop's own test, a join,
     a block that leads on rather than only returns, the larger continuation, the later block. A candidate that leads into another candidate is never the
     follow. Without a gain a loop gets a follow only if that reads as its exit, and not if the loop also
     leaves to a block its header does not dominate (only a loop with nothing after it reaches such a block
     by `break`). Other candidates stay inside the loop as arms or joins, are deferred (sinks), or follow
     the follow.
5. **Emission**, top-down, writing nodes. Shape decisions that need to know what follows a node are made
   here, from a bounded summary of where each fragment can end:
   - an `if`/`else` whose one arm cannot reach what follows the `if` gives up the `else`: the other body
     follows the `if` (`if (c) return; rest`). The same for an arm that is the loop's `continue` in front
     of a longer body;
   - when a single case of a switch can reach what follows it, that code moves after the switch: the last
     join of the case body (so jumps to it become `break`s), or the whole default body
     (`switch (x) { case 1: return a; } rest`);
   - a body that would nest deeper than `max_depth` is laid out at the end of the enclosing loop body or of
     the function; a loop that would is not formed.
6. **Resolution** (section 3), then loop forms and tails are read off the finished tree.

Determinism: every order is reverse postorder or edge order; no hashing.

## 5. What produces gotos

A `goto` is what remains when the target of an edge is neither the follow of its place nor reachable by
`break`/`continue`. The cases, with what the pipeline could do beforehand (nothing here changes the IR):

| Cause | Example | Remedy outside this crate |
| --- | --- | --- |
| irreducible cycles | a loop entered at two blocks | node splitting |
| a join reached from the middle of a construct | `goto fail`; shared `return` blocks | `duplicate_exit_tails` before structuring (below) |
| an operand with an effect and an `else` | `if (a && f()) A else B` after `f()` was not merged into the test | comma operands in the emitter |
| leaving two constructs at once | `break` out of a loop from inside a `switch`; `break` right after an inner loop, once the empty block between is threaded away | exit flags in the emitter; not threading such jumps |
| loops sharing a header | a `while` that starts the body of a `do-while`, after threading | splitting the header |
| a case entered by fallthrough whose block has parameters | | critical-edge splitting of the case edges |
| nesting beyond `max_depth`; flat fallback; unreachable blocks | | |

`Break`/`Continue` of a construct that is not the innermost one are kept as such (a printer with labelled
breaks can use them) and counted separately; C prints them as `goto`.

**Duplicating exit blocks.** The structurer never copies code. The one rewrite provided is a separate
helper that changes the function *before* structuring:
`duplicate_exit_tails(&mut func, &cfg, &TailLimits, &mut copies)` gives every edge into a small block
without successors (`Return`, `TailCall`, `Trap`, `Unreachable`, `IndirectJump`) its own copy of the block:
parameters, instructions with their provenance, own sites. Defaults: blocks of at most 4 instructions, at
most 64 copies per function, all edges of a block or none. The function stays verifier-clean and every
execution keeps its trace (tested with the interpreter). `copies` lists `(copy, original)`: that is the
mark of a duplicated block, for the printer. The pipeline decides whether to call it (and recomputes the
CFG after); it is off unless called. Measured only on small cases so far: a shared return reached from
both arms of an `if` goes from 2 gotos to 0, one reached from three guards from nested inverted `if`s
(depth 3) to flat early returns, and the 300 random graphs of its test (whose gotos are mostly irreducible
and unreachable code) from 5,338 gotos to 5,257 with 227 copies. Its effect on real functions is open.

## 6. Metrics

`Metrics::of(func, regions)`: blocks, unreachable blocks, nodes, `if`s, switches, cases, case fallthroughs,
loops by form (`loops_endless`, `loops_while`, `loops_do_while`, and `loops_with_step`), short-circuit
conditions and their operators, `gotos`, `labels`, plain `breaks` / `continues`, `labeled_breaks` /
`labeled_continues`, `max_depth`. Jumps are counted per site: a `Jump`, one arm of an `if`, one case.
`c_gotos()` = gotos + labelled breaks and continues, the number a C printer writes. `add` sums the counters
of many functions (the corpus dashboard). `dump(func, regions)` prints a tree in a stable text form, described
at the top of `dump.rs` and used by the tests.

## 7. Measured

Tests (`cargo test -p fd-structure`): 42 shapes with their expected tree; loop forest against the
definition on 600 random graphs; verifier fault tests; and the fuzzers below, every tree verified, the small
ones also in flat mode, without short-circuit and with `max_depth` 0, 1, 2.

**Structured programs.** Random ASTs of `if`/`else`, `while`, `do-while`, `for`, `for (;;)`, `switch` with
fallthrough and default, `break`, `continue`, `return`, `&&`/`||`/`!` conditions, lowered to a CFG directly
("raw") and after jump threading and block merging ("simplified"). Excluded from the goto count, because
they have no goto-free form without changing the graph: programs with a loop that can never repeat (it is no
loop in the graph, its `break` is a jump out of straight-line code), and, for simplified graphs, programs
with a `break`/`continue` directly after a loop or switch or a loop that starts the body of a `do-while`
or endless loop (section 5).

| Corpus | Graphs counted | With a goto | Gotos |
| --- | --- | --- | --- |
| depth-3 programs, raw (deep run, 30,000 programs) | 16,096 | 144 (0.9 %) | 157 |
| depth-3 programs, simplified | 12,428 | 92 (0.7 %) | 123 |
| depth-5 programs, raw (2,000 programs) | 426 | 4 | 4 |
| depth-5 programs, simplified | 346 | 1 | 3 |
| depth-3 programs in the default test run (1,500 programs), raw / simplified | 791 / 619 | 4 / 2 | 5 / 3 |
| depth-4 programs with stores in half of the `&&`/`||` operands, raw / simplified | 1,613 / 1,189 | 509 / 234 | 1,422 / 530 |

The test asserts at most 2 % of the graphs with a goto (`structured_programs_need_no_goto`); the last row is
the "operand with an effect" cause of section 5 and has no bound.

The remaining gotos are greedy choices: of the loop follow when an exit join is left in front of the loop's
tail, and around switches whose edges all go to one block (the generator makes them; an optimiser folds
them), where a `break` of the switch has nothing to leave. Each costs one goto where another layout would
need none.

**Arbitrary graphs** (irreducible, unreachable blocks, parameters): 3,000 graphs of up to 40 blocks per test
run; 300,000 graphs of up to 2,000 blocks (12.0 M blocks) in the deep run
(`tools/heavy cargo test --release -p fd-structure --test fuzz -- --ignored`, about a minute). All verify.

**Throughput**, `cargo run --release -p fd-structure --example structure_bench`, one core of the 6-core
development VM, best of five, `structure` alone (CFG and dominator tree computed before):

| Workload | Functions | Blocks | Insts/block | `structure`, M blocks/s | `Cfg`+`DomTree`, M blocks/s | C gotos | Max depth |
| --- | --- | --- | --- | --- | --- | --- | --- |
| programs, small | 4,000 | 62,980 | 3.2 | 2.10 | 5.35 | 4 | 6 |
| programs, medium | 2,000 | 84,084 | 3.1 | 2.04 | 5.73 | 80 | 8 |
| programs, large | 200 | 49,524 | 3.1 | 2.05 | 6.82 | 172 | 10 |
| programs, unsimplified | 2,000 | 108,117 | 2.6 | 2.48 | 6.05 | 37 | 8 |
| medium, 12 insts/block | 2,000 | 84,084 | 12.1 | 1.66 | 4.90 | 80 | 8 |
| random, 5-64 blocks | 2,000 | 68,857 | 2.6 | 2.39 | 7.49 | 75,421 | 16 |
| random, 10,000 blocks | 1 | 10,000 | 2.4 | 7.92 | 26.13 | 15,030 | 0 |
| random, 100,000 blocks | 1 | 100,000 | 2.4 | 1.05 | 3.35 | 104,762 | 23 |
| random non-local, 10,000 | 1 | 10,000 | 2.4 | 2.71 | 4.18 | 10,677 | 5 |
| 10,000 sequential ifs | 1 | 20,001 | 3.0 | 6.24 | 15.31 | 0 | 1 |
| 10,000 nested ifs | 1 | 10,002 | 4.0 | 4.84 | 0.06 | 9,905 | 96 |
| 10,000 nested loops | 1 | 20,002 | 2.5 | 3.61 | 0.12 | 9,904 | 96 |
| 5,000-case switch | 1 | 4,002 | 2.0 | 5.46 | 12.33 | 0 | 1 |
| 50,000-case switch | 1 | 40,002 | 2.0 | 4.96 | 12.51 | 0 | 1 |
| 3,000 irreducible cycles | 1 | 9,001 | 3.0 | 5.16 | 14.50 | 6,030 | 96 |

"programs" are the structured programs of the fuzzer (depth 2, 3, 5; all of them, the excluded classes
included, hence the gotos); the "12 insts/block" row pads every block with pure instructions to the size
blocks have in lifted code. The 10,000-block random graph is almost entirely unreachable from its entry, so
it measures the flat list. Other agents were building on the machine during the run (load 6 to 7 on 6
cores); between runs the first row was between 1.98 and 2.10. The two rows with 0.06 and 0.12 M blocks/s for the
analyses are `DomTree::compute`, whose iteration is quadratic on 10,000 nested constructs; `structure` is
not affected. Those two shapes also show the depth limit: one goto per level beyond 96.

Nothing is allocated in the steady state (counted by the example's allocator). Time per block grows with
the number of instructions because of the one pass that finds condition blocks, and with function size
because the per-block tables stop fitting the caches.

## 8. Limits

- Irreducible cycles are not loops (section 5). Loops that share a header are one loop.
- The follow of a loop and the join of a switch are chosen greedily from local counts.
- Unreachable blocks and flat functions are lists of labelled blocks.
- `max_depth` (96) bounds nesting: code nested deeper in the source comes out with gotos.
- `condition_blocks` scans every instruction once per function; the forms `While` and the short-circuit
  operands depend on it, nothing else does.
- `structure` duplicates no code and splits no block. Of the remedies in section 5 only
  `duplicate_exit_tails` exists; header splitting and node splitting would be further passes in front of
  `structure` that keep the function verifier-clean.
