#!/usr/bin/env python3
"""What fast-decomp knows about the class of each member function's object, against the PDB.

    FD_CORPUS=... python3 scripts/bench/msvc_classes.py NAME --export DIR [--json FILE]

NAME is openttd, gzdoom or openrct2 (msvc_measure.MSVC_INPUTS); DIR is a fast-decomp export of
the input without its PDB (`fast-decomp export EXE --out DIR --no-project`). Truth is the PDB:
a member function's class is its prototype's. Four measures (CLASSES.md section 20):

1. methods: every own member function by its class's kind (with a vtable, plain), its own kind
   (virtual: in a vftable of the PDB; constructor, destructor, static, other) and what the
   export says of it (in its class, in a base, in another class, in none; in a group of
   functions of one structure).
2. sites: at the direct call sites of own non-static member functions, what the text knows of
   the first argument (a class: right, a base, derived, unrelated; a recovered structure;
   nothing) and where the object comes from when no right class is known.
3. printed: the classes the texts print for parameters and results against the prototypes:
   right, a base of the declared class (weak, true), derived from it, unrelated, and where the
   prototype declares no class there.
4. plain: the PDB's plain classes with at least three member functions in the program against
   the export's groups of functions sharing one structure (`structure group:` header lines).
5. identity: the same from the texts alone (the unified structure of each function's first
   parameter: its printed type through the aliases of `types.h`): per plain class, into how
   many structures its member functions' first parameters fall and how many have none; per
   structure that is the first parameter of at least three functions, whether those functions'
   objects (a member function's class, else the type its first parameter points to in the
   prototype) are one type and the types it starts with (bases, members at offset 0), or
   unrelated ones. `--identity-only` prints this section alone.
"""

import argparse
import collections
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import msvc_measure as M  # noqa: E402
import msvcpe  # noqa: E402

DECL = re.compile(r"^    ((?:struct |const |unsigned )*[\w]+ ?\**)\s*([\w\[\], *]+);")
ASSIGN_CACHE = {}
GROUP = re.compile(r"^ \* structure group: struct (\w+) \(likely: the first parameter of (\d+) functions", re.M)
ROLE = re.compile(r"^ \* structure group: .*; (constructor|destructor)-like", re.M)
ALIAS = re.compile(r"^#define (s_\w+) (\w+)$", re.M)


class Classes:
    def __init__(self, truth):
        self.truth = truth
        self.T = truth.types
        self._poly = {}
        self.virtual = set()
        base = truth.pe.image_base
        for t in truth.vftables:
            for k in range(truth.table_entries(t)):
                self.virtual.add(msvcpe.u64(truth.pe.read(t + 8 * k - base, 8), 0))

    def polymorphic(self, cls, depth=0):
        """The class or one of its bases has a vtable pointer."""
        if cls in self._poly:
            return self._poly[cls]
        ti = self.T.by_name.get(cls)
        u = self.T.udt(ti) if ti else None
        r = False
        if u is not None and depth < 32:
            r = u["vfptr"] or any(self.polymorphic(self.T.name(b), depth + 1) for _o, b, _n, _k in u["bases"])
        self._poly[cls] = r
        return r

    def relation(self, got, want):
        g, w = M.norm_type(got), M.norm_type(want)
        if g == w:
            return "right"
        if g in self.truth.bases(want):
            return "a base"
        if w in self.truth.bases(got):
            return "derived"
        return "unrelated"

    def pointee(self, ti):
        """The class a parameter or result type points or refers to (its PDB name), or None."""
        n = self.T.name(ti)
        n = re.sub(r"\b(const|volatile)\b", "", n).strip()
        if not n.endswith(("*", "&")):
            return None
        n = n.rstrip("*& ").strip()
        return n if n in self.T.by_name and self.T.udt(self.T.by_name[n]) else None


    def starts_with(self, cls, depth=0):
        """The normalized names of the types an object of the class starts with or contains as a
        base: its bases with data (any offset) and its members at offset 0, transitively."""
        key = ("starts", cls)
        if key in self._poly:
            return self._poly[key]
        out = set()
        self._poly[key] = out
        ti = self.T.by_name.get(cls)
        if ti and depth < 16:
            for off, t, _n, kind in self.T.members(ti):
                if kind == "base" or (kind == "member" and off == 0):
                    n = re.sub(r"\[\d*\]$", "", self.T.name(t)).strip()
                    inner = self.T.by_name.get(n)
                    if kind == "base" and inner and not self.T.members(inner):
                        continue  # an empty base (`std::_Container_base0`) is no object type
                    out.add(no_const(n))
                    out |= self.starts_with(n, depth + 1)
        return out

    def same_object(self, a, b):
        """Two object types that one structure may describe: one type, or one starts with the
        other (`const` aside)."""
        na, nb = no_const(a), no_const(b)
        return na == nb or nb in self.starts_with(a) or na in self.starts_with(b)

    def object_type(self, va):
        """What the first argument slot of a function holds, by its prototype: (type name, how):
        a member function's class; else the type the hidden result slot or the first parameter
        points to. None when the prototype is unknown or the slot holds no pointer."""
        p = None if self.truth.folded(va) else self.truth.proto(va)
        if not p:
            return None
        if p["member"]:
            return p["cls"]
        t = p["ret"] if p["hidden_ret"] else p["args"][0] if p["args"] else None
        if t is None:
            return None
        n = re.sub(r"\b(const|volatile)\b", "", self.T.name(t)).strip()
        if p["hidden_ret"]:
            return n
        if not n.endswith(("*", "&")):
            return None
        n = n[:-1].strip()
        return n if n and not n.endswith(("*", "&")) and n != "void" else None


def no_const(name):
    return M.norm_type(re.sub(r"\bconst\b", "", name))


def template_of(name):
    return name.split("<", 1)[0]


def read_components(export):
    """tag -> the unified structure it is declared as (`#define a b` of types.h; a `same
    layout` alias names another structure's declaration, not its identity)."""
    comp = {}
    with open(os.path.join(export, "types.h"), encoding="utf8", errors="replace") as f:
        for m in ALIAS.finditer(f.read()):
            comp[m.group(1)] = m.group(2)
    return comp


def first_structure(rec, comp, c_to_class):
    """The unified structure of a text's first parameter: ("struct", name), ("class", name) or
    (None, None)."""
    ps = params_of(rec.get("sig", ""))
    if not ps:
        return None, None
    m = re.match(r"^struct (\w+) \*$", ps[0][0])
    if not m:
        return None, None
    name = comp.get(m.group(1), m.group(1))
    return ("class" if name in c_to_class else "struct"), name


def identity(truth, cl, fd, own, comp, c_to_class, ex, examples):
    out = collections.Counter()
    first = {}
    for va, rec in fd.items():
        kind, name = first_structure(rec, comp, c_to_class)
        if kind == "struct":
            first[va] = name
    # Per plain class.
    by_class = collections.defaultdict(list)
    for va, (want, kind, ck) in own.items():
        if ck == "plain" and kind != "static" and va in fd and "sig" in fd[va]:
            by_class[want].append(va)
    hist = collections.Counter()
    share = collections.Counter()
    for c, vas in by_class.items():
        if len(vas) < 3:
            continue
        out["plain classes with at least 3 printed member functions"] += 1
        out["their member functions"] += len(vas)
        groups = collections.Counter(first[v] for v in vas if v in first)
        none = len(vas) - sum(groups.values())
        out["with no structure as the first parameter"] += none
        out["with a structure"] += len(vas) - none
        k = len(groups)
        hist["0" if k == 0 else "1" if k == 1 else "2" if k == 2 else "3-5" if k <= 5 else "6-10" if k <= 10 else "11+"] += 1
        top = groups.most_common(1)[0][1] if groups else 0
        out["in their class's largest structure"] += top
        out["in a structure with at least 2 other functions of their class"] += sum(n for n in groups.values() if n >= 3)
        f = top / len(vas)
        share["0" if top == 0 else "<25%" if f < 0.25 else "25-50%" if f < 0.5 else "50-75%" if f < 0.75 else "75%+"] += 1
    out["classes by the number of structures"] = dict(sorted(hist.items()))
    out["classes by the largest structure's share of their functions"] = dict(sorted(share.items()))
    # Per structure that is the first parameter of at least three functions.
    by_struct = collections.defaultdict(list)
    for va, name in first.items():
        by_struct[name].append(va)
    sizes = collections.Counter()
    for name, vas in by_struct.items():
        if len(vas) < 3:
            continue
        out["structures that are the first parameter of at least 3 functions"] += 1
        out["functions in them"] += len(vas)
        n = len(vas)
        sizes["3-4" if n <= 4 else "5-9" if n <= 9 else "10-29" if n <= 29 else "30-99" if n <= 99 else "100+"] += 1
        types = collections.Counter()
        for v in vas:
            t = cl.object_type(v) if v in truth.fn else None
            if t is not None:
                types[t] += 1
        if not types:
            out["structures: no function with a known object type"] += 1
            continue
        top = types.most_common(1)[0][0]
        # One object type: every function's type is one type T or starts with it (T is a
        # base, or a member at offset 0, of each: the structure describes T).
        shared = None
        for t in types:
            mine = cl.starts_with(t) | {no_const(t)}
            shared = mine if shared is None else shared & mine
        if shared:
            out["structures of one object type (pure)"] += 1
            out["functions in pure structures"] += len(vas)
            continue
        other = {t: k for t, k in types.items() if not cl.same_object(t, top)}
        out["structures mixing unrelated object types"] += 1
        out["functions in mixed structures"] += len(vas)
        out["functions of unrelated types in mixed structures"] += sum(other.values())
        if len({template_of(t) for t in types}) == 1:
            out["mixed: instances of one template only"] += 1
        if len(ex["mixed structure"]) < examples:
            ex["mixed structure"].append(f"{name} ({len(vas)} functions): {top[:60]} x{types[top]}; unrelated: " + ", ".join(
                f"{t[:60]} x{k}" for t, k in sorted(other.items(), key=lambda kv: -kv[1])[:3]))
    known = out["structures of one object type (pure)"] + out["structures mixing unrelated object types"]
    out["mixed, percent of the structures with a known object type"] = round(100 * out["structures mixing unrelated object types"] / known, 2) if known else None
    out["structures by their number of functions"] = dict(sorted(sizes.items()))
    return dict(out)


def method_kind(truth, cl, va):
    fn = truth.fn[va][0]
    p = truth.proto(va)
    last = M.split_top(fn.name)[-1]
    if "destructor'" in fn.name or last.startswith("~"):
        return "destructor"
    if p and p["ctor"]:
        return "constructor"
    if p and p["static"]:
        return "static"
    if va in cl.virtual:
        return "virtual"
    return "other" if p else "compiler-made"


def fd_class(rec, names):
    d = rec["demangled"] if rec["demangled"] != "-" else rec["name"]
    q = M.qualifier(d.split("(")[0] if "(" in d and not d.startswith("operator") else d)
    return q if q in names else None


def header_of(export, rec_file):
    with open(os.path.join(export, rec_file), encoding="utf8", errors="replace") as f:
        text = f.read()
    k = text.find("*/")
    return text[:k] if k > 0 else ""


def params_of(sig):
    """[(type, name)] of a printed declaration."""
    d = M.blank_comments(sig)
    if "(" not in d:
        return []
    args, _ = M.split_args(d, d.index("("))
    out = []
    for a in args or []:
        m = re.match(r"^\s*(.*?)\s*\b(\w+)\s*$", a)
        if m:
            out.append((m.group(1).strip(), m.group(2)))
    return out


def declared(rec):
    """name -> printed type of the parameters and local variables of a text."""
    out = {}
    for t, n in params_of(rec.get("sig", "")):
        out[n] = t
    text = rec.get("text", "")
    k = text.find("\n{")
    for line in text[k + 2:].split("\n")[1:] if k >= 0 else []:
        m = DECL.match(line)
        if not m:
            if line.strip() == "":
                break
            continue
        t = m.group(1).strip()
        base = t.rstrip("* ").strip()
        for part in m.group(2).split(","):
            part = part.strip()
            stars = len(part) - len(part.lstrip("*")) + (len(t) - len(t.rstrip("*")) if part == m.group(2).split(",")[0].strip() else 0)
            out[part.lstrip("* ").split("[")[0]] = base + (" *" if stars else "")
    return out


def strip_casts(e):
    e = e.strip()
    cast = None
    while True:
        m = re.match(r"^\(((?:struct )?\w+ ?\**)\)\s*(.+)$", e, re.S)
        if not m:
            break
        if cast is None:
            cast = m.group(1).strip()
        e = m.group(2).strip()
    while e.startswith("(") and e.endswith(")") and M.split_args(e, 0)[1] == len(e):
        e = e[1:-1].strip()
    return cast, e


def origin(e, decl, rec, caller_state, param_names):
    """Where the object of a first argument comes from, read off the text."""
    if re.match(r"^&\(?g_|^&?vtable_|^&[A-Za-z_]\w*$", e) and not re.match(r"^&(shadow|local|stack|var|v\d|a\d)", e):
        return "a global object"
    if re.match(r"^&(shadow|local|stack|var|v\d)", e) or re.match(r"^(shadow|local|stack)_\w+$", e):
        return "a stack object"
    if re.match(r"^\w+$", e):
        if e in param_names:
            return "a parameter of a caller " + caller_state
        text = rec.get("text", "")
        m = re.search(r"^\s*" + re.escape(e) + r" = (.*?);$", text, re.M)
        if not m:
            return "a variable (no single assignment found)"
        rhs = strip_casts(m.group(1))[1]
        c = re.match(r"^([A-Za-z_]\w*)\(", rhs)
        if c:
            name = c.group(1)
            if re.search(r"operator_new|malloc|alloc|^sub_1405c4e6c$", name, re.I):
                return "the result of an allocation call"
            return "the result of a call"
        if re.match(r"^\(?\w+->[\w.]+$", rhs) or "->" in rhs and "(" not in rhs:
            return "a pointer field of a structure or class"
        if re.match(r"^\*\(", rhs) or "[" in rhs:
            return "loaded from memory (an element, a computed address)"
        if re.match(r"^&?g_", rhs):
            return "a global pointer"
        if re.match(r"^&|^\(void \*\)|\+ \d+$", rhs):
            return "a member object (an address inside another object)"
        return "a variable (other)"
    if re.match(r"^&\w+->|^\(?\(?void \*\)?\w+ \+ |^\w+ \+ \d", e) or re.match(r"^&\(", e):
        return "a member object (an address inside another object)"
    if "->" in e and "(" not in e:
        return "a pointer field of a structure or class"
    if re.match(r"^g_\w+$|^\*\(\w+ \*\)&g_", e):
        return "a global pointer"
    if re.match(r"^[A-Za-z_]\w*\(", e):
        return "the result of a call"
    if e.startswith("*") or "[" in e:
        return "loaded from memory (an element, a computed address)"
    return "another expression"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("name", choices=sorted(M.MSVC_INPUTS))
    ap.add_argument("--export", required=True)
    ap.add_argument("--corpus", default=os.environ.get("FD_CORPUS"))
    ap.add_argument("--json")
    ap.add_argument("--examples", type=int, default=12)
    ap.add_argument("--identity-only", action="store_true")
    args = ap.parse_args()
    if not args.corpus:
        sys.exit("msvc_classes: set --corpus/FD_CORPUS")
    truth = M.Truth(args.corpus, args.name)
    cl = Classes(truth)
    fd, fd_classes, cname = M.load_fd(args.export)
    names = {c["name"] for c in fd_classes if c["source"] != "address"}
    c_to_class = {c["c_name"]: c["name"] for c in fd_classes}
    files = {}
    with open(os.path.join(args.export, "index.tsv")) as f:
        hdr = f.readline().rstrip("\n").split("\t")
        col = {h: i for i, h in enumerate(hdr)}
        for line in f:
            r = line.rstrip("\n").split("\t")
            files[int(r[col["address"]], 16)] = r[col["file"]]
    res = {"name": args.name, "export": args.export}
    ex = collections.defaultdict(list)

    # 1. Methods.
    methods = collections.Counter()
    own = {}
    group_of = {}
    for va, (fn, cat) in truth.fn.items():
        if cat != "own":
            continue
        want = truth.method_class(va)
        if want is None:
            if va in fd and fd_class(fd[va], names):
                methods["free functions put in a class"] += 1
            continue
        kind = method_kind(truth, cl, va)
        ck = "vtable" if cl.polymorphic(want) else "plain"
        own[va] = (want, kind, ck)
        rec = fd.get(va)
        if rec is None:
            state = "not printed"
        else:
            got = fd_class(rec, names)
            state = "no class" if got is None else {"right": "right class", "a base": "a base class"}.get(
                cl.relation(got, want), "wrong class")
            if state == "wrong class" and len(ex["wrong class"]) < args.examples:
                ex["wrong class"].append(f"{va:#x} {fn.name}: {got}")
            head = header_of(args.export, files[va]) if va in files else ""
            g = GROUP.search(head)
            if g:
                group_of[va] = g.group(1)
                methods[f"{ck} | {kind} | in a structure's group"] += 1
        methods[f"{ck} | {kind} | {state}"] += 1
        methods[f"{ck} | all | {state}"] += 1
        methods[f"all | all | {state}"] += 1
    res["methods"] = dict(sorted(methods.items()))
    res["identity"] = identity(truth, cl, fd, own, read_components(args.export), c_to_class, ex, args.examples)
    if args.identity_only:
        print(json.dumps({"name": args.name, "identity": res["identity"], "examples": ex.get("mixed structure", [])}, indent=1))
        return

    # 2. Call sites of own non-static member functions.
    sites = collections.Counter()
    why = collections.Counter()
    for a, rec in fd.items():
        if "text" not in rec or truth.category(a) != "own":
            continue
        text = rec["text"]
        k = text.find("\n{")
        if k < 0:
            continue
        body = text[k:]
        clean = M.blank_strings(M.blank_comments(body))
        decl = None
        for m in M.FD_CALL.finditer(clean):
            callee = cname.get(m.group(1))
            if callee not in own or own[callee][1] == "static" or callee == a and False:
                continue
            p = truth.proto(callee)
            if not p or not p["member"]:
                continue
            argv, _ = M.split_args(clean, m.end() - 1)
            if not argv or not argv[0].strip():
                sites[f"{own[callee][2]} | no first argument printed"] += 1
                continue
            if decl is None:
                decl = declared(rec)
                pnames = {n for _t, n in params_of(rec.get("sig", ""))}
                cw = truth.method_class(a)
                cstate = ("that is no member function" if cw is None else
                          "attributed to a class" if fd_class(rec, names) else "that is itself in no class")
            cast, e = strip_casts(argv[0])
            t = cast if cast and cast.startswith("struct ") else decl.get(e) if re.match(r"^\w+$", e) else None
            want, kind, ck = own[callee]
            mm = re.match(r"^struct (\w+) \*$", t or "")
            if mm and mm.group(1) in c_to_class:
                know = "class: " + cl.relation(c_to_class[mm.group(1)], want)
            elif mm:
                know = "a recovered structure only"
            else:
                know = "nothing"
            sites[f"{ck} | {know}"] += 1
            if know != "class: right":
                o = origin(e, decl, rec, cstate, pnames)
                why[f"{ck} | {o}"] += 1
                if len(ex[o]) < args.examples:
                    ex[o].append(f"{a:#x} -> {truth.fn[callee][0].name}: {re.sub(chr(10), ' ', argv[0].strip())[:80]}")
    res["sites"] = dict(sorted(sites.items()))
    res["sites_origin"] = dict(sorted(why.items(), key=lambda kv: (kv[0].split(" | ")[0], -kv[1])))

    # 3. Printed classes of parameters and results against the prototypes.
    printed = collections.Counter()
    for va, (fn, cat) in truth.fn.items():
        if cat != "own" or va not in fd or "sig" not in fd[va]:
            continue
        p = truth.proto(va)
        if not p:
            continue
        pos = []
        if p["member"]:
            pos.append(("this", p["cls"]))
        if p["hidden_ret"]:
            n = re.sub(r"\b(const|volatile)\b", "", truth.types.name(p["ret"])).strip()
            pos.append(("result slot", n if n in truth.types.by_name else None))
        pos += [("parameter", cl.pointee(t)) for t in p["args"]]
        sig = fd[va]["sig"]
        for t, n in params_of(sig):
            mm = re.match(r"^struct (\w+) \*$", t)
            if not mm or mm.group(1) not in c_to_class:
                continue
            k = 0 if n == "this" else int(n[1:]) - 1 if re.match(r"^a\d+$", n) else None
            if k is None:
                continue
            if k >= len(pos):
                printed["parameter | the prototype has no such parameter"] += 1
                continue
            what, want = pos[k]
            if want is None:
                printed[f"{what} | the prototype declares no class"] += 1
                continue
            r = cl.relation(c_to_class[mm.group(1)], want)
            printed[f"{what} | {r}"] += 1
            if what == "this":
                how = "by its roles in the model" if n == "this" and not fd[va].get("flow_method") else "by its callers' objects"
                printed[f"this, {how} | {r}"] += 1
            if r in ("derived", "unrelated") and len(ex[f"printed {what} {r}"]) < args.examples:
                ex[f"printed {what} {r}"].append(f"{va:#x} {fn.name}: {n} is {mm.group(1)}, declared {want}")
        mm = re.match(r"^struct (\w+) \*\w+\(", M.blank_comments(sig).strip())
        if mm and mm.group(1) in c_to_class:
            want = cl.pointee(p["ret"]) if not p["hidden_ret"] else pos[1 if p["member"] else 0][1]
            if p["ctor"]:
                want = p["cls"]
            if want is None:
                printed["result | the prototype declares no class"] += 1
            else:
                r = cl.relation(c_to_class[mm.group(1)], want)
                printed[f"result | {r}"] += 1
                if r in ("derived", "unrelated") and len(ex[f"printed result {r}"]) < args.examples:
                    ex[f"printed result {r}"].append(f"{va:#x} {fn.name}: {mm.group(1)}, declared {want}")
    tot = collections.Counter()
    for k, v in printed.items():
        if not k.startswith("this, "):
            tot[k.split(" | ")[1]] += v
    comparable = sum(tot[k] for k in ("right", "a base", "derived", "unrelated"))
    res["printed"] = dict(sorted(printed.items()))
    res["printed_total"] = dict(tot, comparable=comparable,
                                wrong_percent=round(100 * (tot["derived"] + tot["unrelated"]) / comparable, 2) if comparable else None,
                                unrelated_percent=round(100 * tot["unrelated"] / comparable, 2) if comparable else None)

    # 4. Plain classes against the groups of functions sharing a structure.
    by_class = collections.defaultdict(list)
    for va, (want, kind, ck) in own.items():
        if ck == "plain" and kind != "static" and va in fd:
            by_class[want].append(va)
    by_group = collections.defaultdict(list)
    for va, g in group_of.items():
        by_group[g].append(va)
    plain = collections.Counter()
    plain["plain classes with at least 3 printed member functions"] = 0
    covered = total = 0
    for c, vas in by_class.items():
        if len(vas) < 3:
            continue
        plain["plain classes with at least 3 printed member functions"] += 1
        groups = collections.Counter(group_of[v] for v in vas if v in group_of)
        total += len(vas)
        if not groups:
            plain["classes with no group"] += 1
            continue
        g, n = groups.most_common(1)[0]
        covered += n
        plain["classes with a group"] += 1
        plain["classes whose functions are in one group only"] += len(groups) == 1
        if 2 * n >= len(vas):
            plain["classes with at least half of their functions in one group"] += 1
    plain["member functions of those classes"] = total
    plain["of them in their class's largest group (coverage)"] = covered
    mixed = pure = 0
    for g, vas in by_group.items():
        classes = collections.Counter(own[v][0] if v in own else None for v in vas)
        top, n = classes.most_common(1)[0]
        related = sum(k for c2, k in classes.items()
                      if c2 is not None and top is not None and cl.relation(c2, top) != "unrelated")
        if top is None:
            # Free functions taking one structure (a C-style interface): no class to compare.
            plain["groups of free functions only (not compared)"] += all(c2 is None for c2 in classes)
            if not all(c2 is None for c2 in classes):
                mixed += 1
            continue
        if related == len(vas):
            pure += 1
        else:
            mixed += 1
            if len(ex["mixed group"]) < args.examples:
                ex["mixed group"].append(f"{g}: " + ", ".join(f"{c2} x{k}" for c2, k in classes.most_common(4)))
        plain["functions in groups led by a class"] += len(vas)
        plain["of them of the leading class or one related to it (purity)"] += related
    plain["groups"] = len(by_group)
    plain["groups of one class and its bases or derived classes"] = pure
    plain["groups mixing unrelated classes or free functions"] = mixed
    res["plain"] = dict(plain)
    res["examples"] = dict(ex)
    if args.json:
        with open(args.json, "w") as f:
            json.dump(res, f, indent=1)
    res.pop("examples")
    print(json.dumps(res, indent=1))


if __name__ == "__main__":
    main()
