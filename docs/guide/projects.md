# Working with a project

A **project** holds what you learn about one binary: names of functions and globals, prototypes,
C types, comments. It is a directory of plain text next to the binary (`BIN.fdproj/`), meant to
be committed and diffed, and every command that reads the binary applies it. Its main user is an
agent working in a loop for hours (read, conclude, record, read again); every command is built
for that loop. The format is specified in the [project reference](../reference/PROJECT.md); this
page is the practical part.

## What a record means

Everything a project says is an **assertion**: it names and types what the code does; it never
changes what the text says the code does. A wrong name makes the output misnamed, a wrong type
mistyped, never wrong about the computation: a member access your structure does not describe
exactly prints raw, a parameter your prototype leaves out still shows as an input. The
headers say which facts are yours (`asserted (project): ...`).

## Create one

```sh
cc -O2 -o demo crates/fd-cli/tests/project_fixture.c
fast-decomp project init demo
```

<!-- skip: the output of the command above -->
```
created demo.fdproj: project.toml (binary demo, 16432 bytes, SHA-256 ...), annotations.jsonl, types.h, AGENTS.md
read demo.fdproj/AGENTS.md first: it explains the format and the commands with examples from this binary
```

| File | Content |
| --- | --- |
| `project.toml` | the binary's name, size and hashes (a project made for another build is refused, unless `--force`) |
| `annotations.jsonl` | the records, one JSON object per line |
| `types.h` | your C types |
| `AGENTS.md` | the format and the commands, with examples taken from this binary: give it to an agent as its instructions |

## Records

Each record is about one subject, identified by an address, never by a display name, so
renaming never breaks another record. The last record for a subject wins: you change something by
appending, never by editing earlier lines.

```jsonl
{"func":"0x12c0","name":"sum_keys","note":"loops over ->next adding ->key"}
{"func":"0x12c0","sig":"int32_t sum_keys(struct node *list)"}
{"func":"0x12c0","comment":"used by player_score"}
{"line":"0x12c0","comment":"an empty list sums to 0"}
{"global":"0x4034","name":"nodes_created","type":"int32_t"}
{"local":{"func":"0x12c0","param":1},"name":"list"}
{"field":{"struct":"node","offset":"0x10"},"name":"name","type":"char[16]"}
{"func":"0x12c0","name":"sum_keys","delete":true}
```

`by` and `note` (who, and the evidence) are kept and shown, never interpreted: record why you
concluded something, the next reader needs it. You rarely write these lines yourself:
`annotate` writes them after validating them against the binary.

## `annotate`

```sh
fast-decomp annotate demo func 0x12c0 --name sum_keys --note "loops over ->next adding ->key"
fast-decomp annotate demo types --decl "struct node { int32_t key; int32_t flags; struct node *next; char name[16]; double weight; };"
fast-decomp annotate demo func 0x12c0 --sig "int32_t sum_keys(struct node *list)"
fast-decomp annotate demo line 0x12c0 --comment "an empty list sums to 0"
```

Each command validates before writing: the address is a function's entry (otherwise it says
which function holds it), the name is free (otherwise it says what has it and proposes a free
one), the C reads against `types.h` (otherwise it says where and the closest declared type). A
refused record changes nothing:

```sh
fast-decomp annotate demo func 0x12c1 --name inside || true
```

<!-- output: fast-decomp annotate demo func 0x12c1 --name inside || true -->
```
refused the command line: [not-a-function] 0x12c1 is not a function's entry: it is inside the function at 0x12c0
0 written, 1 refused
```

`--batch FILE` (or `-` for standard input) takes many records in one call, which matters
because each call loads and discovers the binary (about 1.5 s on a game executable; a session
does it once). `--dry-run` checks without writing, `--json` reports each record as an object,
`--delete` retracts.

## Types and anchors

`types.h` is C with two additions for what a reverse engineer knows: `@ offset` places a member
exactly, `@size(N)` gives a structure's size.

```c
struct Player @size(0x240) {
    int32_t id;
    int32_t health @ 0x10;
    struct Vec3 pos;
    union { uint32_t bits; float f; } @ 0x30;
};
enum Mode { MODE_IDLE = 0, MODE_RUN = 1 };
```

A structure takes effect where a value is **anchored** to it: a parameter or result of a
`sig` typed `struct node *`, a parameter record, a global's type, a member of another anchored
structure. The structure the analysis recovered for that value (`struct s_12c0_0`) then *is*
`struct node`, in this function and, in an export or a session, in every function that shares
it: accesses print as `list->key`, the ones your declaration does not describe keep their
`f0x<offset>_<bits>` names, an access that overlaps a member without being it prints raw. A C++
class of the program is named by declaring a structure with the class's name. One anchor
names a whole group of `structs.tsv` ([reading the output](reading-output.md)): the functions
of a group share the merged structure, also where they touch different fields and only the
object their callers pass connects them.

Never write the analysis's names (`s_12c0_0`, `sub_12c0`) in records: they derive from addresses
and are not stable.

## Checking a project

```sh
fast-decomp project check demo
fast-decomp project status demo
```

`check` lists every record that does not apply, with its file, line and a code: an address that
is not a function entry, a name another function took, C that does not read, a structure nothing
anchors, a function whose code changed (its fingerprint), a binary that is not the project's.
It exits with 1 when there is an error. `status` counts what is named by the project, by the
binary, and still unnamed. `project compact` rewrites `annotations.jsonl` with one line per
subject. The codes are listed in the [project reference](../reference/PROJECT.md#10-stale-and-dangling-records).

## One-shot commands or a session

Every command applies the project; a one-shot command loads the binary and finds its functions
each time. A session (`fast-decomp serve BIN`, [agents](agents.md)) does that once and applies a
change in milliseconds (a rename on Godot: 196 ms from the request to the function's new text),
then tells you which texts changed. The session and the commands share the same files: you can
edit `annotations.jsonl` or `types.h` by hand while a session runs, it notices.

## Limits

- Assertions that would change the analysis (a function is `noreturn`, code is data, a jump
  table's bound) are refused: they need their own validity rules.
- Only parameters and stack objects can be named; other local values have no stable identity.
- Bit-fields, base-class lists and preprocessor lines are not read in `types.h`.
- Accesses inside a global typed as a structure print by address.
- A `double` parameter passed in a vector register prints as `uint128_t`.
- A project does not follow the binary to a new build yet (the fingerprints it stores are meant
  for that).
