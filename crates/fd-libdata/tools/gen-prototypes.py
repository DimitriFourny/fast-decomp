#!/usr/bin/env python3
"""Generates fd-libdata prototype tables from real C headers.

    python3 crates/fd-libdata/tools/gen-prototypes.py windows crates/fd-libdata/data/mingw
    python3 crates/fd-libdata/tools/gen-prototypes.py glibc   crates/fd-libdata/data/glibc

The headers are parsed by clang (`zig cc -Xclang -ast-dump=json -fsyntax-only`); this script
only reads the declarations clang reports: function names, parameter names and types, variadic
and noreturn, extern data objects, and (for records passed or returned by value) sizes and
field offsets that clang folds into enum constants. No header text is copied.

  windows  mingw-w64 headers bundled with zig. A function belongs to the DLL whose import
           definition (`lib/libc/mingw/lib*/NAME.def`) exports it; functions declared by the C
           runtime headers form the family `crt`.
  glibc    the glibc headers of this machine (/usr/include, x86_64-linux-gnu), with `_GNU_SOURCE`
           and `_FORTIFY_SOURCE` so that the `__*_chk` and `*64` entry points are declared. A
           declaration is kept when the C library of this machine exports its symbol (`nm -D`).

Environment: ZIG (default ~/.local/opt/zig/ziglang/zig), GEN_VERBOSE=1 to list skipped functions.
"""

import json
import os
import re
import subprocess
import sys
import tempfile

ZIG = os.environ.get("ZIG", os.path.expanduser("~/.local/opt/zig/ziglang/zig"))
VERBOSE = bool(os.environ.get("GEN_VERBOSE"))


def run(args, **kwargs):
    return subprocess.run(args, capture_output=True, text=True, **kwargs)


ZIG_LIB = re.search(r'\.lib_dir\s*=\s*"([^"]+)"', run([ZIG, "env"]).stdout).group(1)
ZIG_VERSION = run([ZIG, "version"]).stdout.strip()
CLANG_VERSION = re.search(r"clang version (\S+)", run([ZIG, "cc", "--version"]).stdout).group(1)
INCLUDE = os.path.join(ZIG_LIB, "libc", "include")
MINGW = os.path.join(ZIG_LIB, "libc", "mingw")


class Unsupported(Exception):
    """A declaration the type model cannot express (vectors, complex, __int128, blocks)."""


# ------------------------------------------------------------------ AST intake


def top_level_nodes(stream):
    """Yields the children of the translation unit one at a time: the dump of <windows.h> is
    hundreds of megabytes, and clang prints each top-level child between `    {` and `    }`."""
    chunk = None
    for line in stream:
        if chunk is None:
            if line.startswith("    {"):
                chunk = [line]
        else:
            if line.startswith("    }"):
                chunk.append("}")
                yield json.loads("".join(chunk))
                chunk = None
            else:
                chunk.append(line)


def track_file(node, state):
    """clang prints a location's `file` only when it differs from the last one printed, so the
    current file is the last `file` seen in document order (never the one in `includedFrom`)."""
    if isinstance(node, list):
        for item in node:
            track_file(item, state)
    elif isinstance(node, dict):
        for key, value in node.items():
            if key == "includedFrom":
                continue
            if key == "file" and isinstance(value, str):
                state["file"] = value
            elif isinstance(value, (dict, list)):
                track_file(value, state)


ANONYMOUS = re.compile(r"\((?:unnamed|anonymous)[^()]*\)")


class Unit:
    """The declarations of one translation unit."""

    def __init__(self):
        self.functions = {}  # name -> dict
        self.variables = {}  # name -> dict
        self.typedefs = {}  # name -> (underlying qualType, enum id or None)
        self.enums = {}  # 'enum tag' or decl id -> code of the underlying integer
        self.records = {}  # 'struct tag' / typedef name -> {fields, file}
        self.record_ids = {}  # decl id -> record dict (for typedefs of tagless records)

    def collect(self, args, source, roots):
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "unit.c")
            with open(path, "w") as file:
                file.write(source)
            command = [ZIG, "cc", *args, "-fsyntax-only", "-Xclang", "-ast-dump=json", path]
            with tempfile.TemporaryFile("w+") as errors:
                process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=errors, text=True)
                state = {"file": ""}
                for node in top_level_nodes(process.stdout):
                    self.node(node, state, roots)
                process.wait()
                errors.seek(0)
                messages = [line for line in errors.read().splitlines() if "error:" in line]
                # zig's wrapper fails to cache the (absent) object file of a syntax-only run.
                messages = [line for line in messages if "failed to rename" not in line]
                if any("fatal error:" in line for line in messages):
                    sys.exit("\n".join(messages[:10]))
                for message in messages:
                    print(f"  header error: {message}")

    def record(self, node, header):
        """Registers a record definition and the definitions nested in it (C gives those file
        scope). Members of anonymous struct/union members are flattened into their parent,
        bit-fields are left out; returns the (name, type) list of the record's fields."""
        fields, nested = [], None
        for item in node.get("inner", []):
            kind = item.get("kind")
            if kind == "RecordDecl":
                nested = self.record(item, header)
            elif kind == "EnumDecl":
                self.enum(item)
            elif kind == "FieldDecl" and not item.get("isBitfield"):
                if item.get("name"):
                    fields.append((item["name"], item["type"]["qualType"]))
                elif item.get("isImplicit") and nested is not None:
                    fields += nested
        if not node.get("completeDefinition"):
            return fields
        record = {"fields": fields, "header": header, "union": node.get("tagUsed") == "union"}
        # A transparent union (glibc's socket address arguments) is passed as its first member.
        record["transparent"] = any(item.get("kind") == "TransparentUnionAttr" for item in node.get("inner", []))
        self.record_ids[node["id"]] = record
        if node.get("name"):
            self.records[f"{node['tagUsed']} {node['name']}"] = record
        return fields

    def enum(self, node):
        fixed = node.get("fixedUnderlyingType", {}).get("qualType")
        negative = any(
            item.get("kind") == "EnumConstantDecl" and '"value": "-' in json.dumps(item.get("inner", []))
            for item in node.get("inner", [])
        )
        # Without a fixed type the enum is unsigned unless an enumerator is negative.
        entry = (None if fixed else ("i" if negative else "u"), fixed)
        if node.get("completeDefinition") or node["id"] not in self.enums:
            self.enums[node["id"]] = entry
            if node.get("name"):
                self.enums[f"enum {node['name']}"] = entry

    def node(self, node, state, roots):
        # The declaration is in the file of its own location (for a macro, where it expands).
        track_file(node.get("loc"), state)
        file = state["file"]
        inner = node.get("inner", [])
        track_file(node.get("range"), state)
        track_file(inner, state)
        kind = node.get("kind")
        name = node.get("name")
        header = next((os.path.relpath(file, root) for root in roots if file.startswith(root)), None)
        # A function or object is listed under its linker symbol: `scanf` declared with the
        # assembler name `__isoc99_scanf` describes that symbol, not `scanf`.
        if kind in ("VarDecl", "FunctionDecl"):
            name = node.get("mangledName", name)
        if kind == "TypedefDecl" and name:
            # `typedef struct { ... } name;` owns a tag declaration without a name: the typedef
            # name is then the record's only name.
            owned = inner[0].get("decl", {}) if inner and inner[0].get("isTagOwned") else {}
            tagless = owned.get("name") == ""
            self.typedefs[name] = (node["type"]["qualType"], owned.get("id"), tagless)
            if tagless and owned.get("id") in self.record_ids:
                self.records.setdefault(name, self.record_ids[owned["id"]])
        elif kind == "EnumDecl":
            self.enum(node)
        elif kind == "RecordDecl":
            self.record(node, header)
        elif kind == "VarDecl" and name and not node.get("isImplicit") and node.get("storageClass") == "extern":
            if header is not None and name not in self.variables:
                self.variables[name] = {"name": name, "type": node["type"]["qualType"], "header": header}
        elif kind == "FunctionDecl" and name and not node.get("isImplicit") and header is not None:
            qual = node["type"]["qualType"]
            decl = {
                "name": name,
                "type": qual,
                "params": [
                    (item.get("name"), item["type"]["qualType"]) for item in inner if item.get("kind") == "ParmVarDecl"
                ],
                "noreturn": bool(re.search(r"\bnoreturn\b", qual))
                or any("NoReturn" in item.get("kind", "") for item in inner),
                "format": any(item.get("kind") == "FormatAttr" and not item.get("implicit") for item in inner),
                "static": node.get("storageClass") == "static",
                "header": header,
            }
            # glibc's fortified headers add `overloadable` inline variants with other parameter
            # lists (clang only); they are not the exported function.
            if any(item.get("kind") == "OverloadableAttr" for item in inner):
                return
            prior = self.functions.get(name)
            if prior is None:
                self.functions[name] = decl
            else:
                # Redeclarations: an extern declaration wins over an inline definition; between
                # two of the same arity the one that names more parameters; attributes merge.
                named = lambda d: sum(1 for parameter in d["params"] if parameter[0])
                if prior["static"] != decl["static"]:
                    best = decl if prior["static"] else prior
                elif len(prior["params"]) == len(decl["params"]) and named(decl) > named(prior):
                    best = decl
                else:
                    best = prior
                best = dict(best)
                best["noreturn"] = prior["noreturn"] or decl["noreturn"]
                best["format"] = prior["format"] or decl["format"]
                best["static"] = prior["static"] and decl["static"]
                self.functions[name] = best


# ------------------------------------------------------------ type resolution

QUALIFIERS = {
    "const", "volatile", "restrict", "__restrict", "__restrict__", "_Nonnull", "_Nullable",
    "_Null_unspecified", "__unaligned", "_Atomic", "__ptr64", "__ptr32", "__w64", "__uptr", "__sptr",
}  # fmt: skip
ATTRIBUTE = re.compile(r"__attribute__\(\([^()]*(?:\([^()]*\)[^()]*)*\)\)")
TOKEN = re.compile(r"[A-Za-z_][A-Za-z0-9_]*|\d+|\.\.\.|[*()\[\],^@]")
BUILTIN_WORDS = {"void", "char", "short", "int", "long", "float", "double", "signed", "unsigned", "_Bool", "bool",
                 "__signed", "__signed__"}  # fmt: skip
# Typedef names the type model has a scalar for: their width is the ABI's, their spelling is kept.
NAMED_SCALARS = {
    "size_t": "z", "ssize_t": "y", "wchar_t": "w", "int64_t": "j", "uint64_t": "k",
    "va_list": "x", "__builtin_va_list": "x", "__gnuc_va_list": "x", "__isoc_va_list": "x",
    "__builtin_ms_va_list": "x",
    # clang's own spellings of the types of `sizeof` and pointer differences.
    "__size_t": "z", "__signed_size_t": "y", "__ptrdiff_t": "y",
}  # fmt: skip


def scalar(code):
    return ("scalar", code)


class Resolver:
    """Turns clang's type spellings into type codes, keeping typedef names."""

    def __init__(self, unit):
        self.unit = unit
        self.typedefs = {}  # name -> resolved type (the `#name=` lines)
        self.busy = set()

    # -- parsing

    def parse(self, text):
        if "vector_size" in text or "ext_vector_type" in text or "__vector" in text:
            raise Unsupported("vector")
        text = ATTRIBUTE.sub(" ", text)
        if "__attribute__" in text:
            raise Unsupported("attribute")
        text = ANONYMOUS.sub("@", text)
        tokens = TOKEN.findall(text)
        if "".join(tokens) != re.sub(r"\s+", "", text):
            raise Unsupported(f"type syntax: {text}")
        ty, _, at = self.declarator(tokens, *self.specifiers(tokens, 0))
        if at != len(tokens):
            raise Unsupported(f"type syntax: {text}")
        return ty

    def specifiers(self, tokens, at):
        words, const = [], False
        while at < len(tokens) and tokens[at] not in ("*", "(", ")", "[", ",", "^", "..."):
            word = tokens[at]
            at += 1
            if word == "const":
                const = True
            elif word not in QUALIFIERS:
                words.append(word)
        return at, self.base(words), const

    def base(self, words):
        if not words:
            raise Unsupported("empty type")
        if any(word in ("_Complex", "__complex__", "__int128", "__float128", "_Float128", "_Float16", "__fp16",
                        "__bf16", "_Decimal32", "_Decimal64", "_Decimal128") for word in words):  # fmt: skip
            raise Unsupported(" ".join(words))
        if words[0] in ("struct", "union"):
            if len(words) != 2:
                raise Unsupported(" ".join(words))
            if words[1] == "@":
                raise Unsupported("unnamed record")
            # clang spells a tagless record after its typedef, with the keyword: there is no
            # such tag, the record's name is the typedef.
            tagless = self.unit.typedefs.get(words[1], (None, None, False))[2]
            if tagless and f"{words[0]} {words[1]}" not in self.unit.records:
                return self.named(words[1])
            return ("record", f"{words[0]} {words[1]}")
        if words[0] == "enum":
            if len(words) != 2 or words[1] == "@":
                raise Unsupported("unnamed enum")
            if f"enum {words[1]}" not in self.unit.enums and self.unit.typedefs.get(words[1], (None, None, False))[2]:
                return self.named(words[1])
            return ("enum", words[1], self.enum_code(f"enum {words[1]}"))
        if all(word in BUILTIN_WORDS for word in words):
            return scalar(self.builtin(words))
        if len(words) != 1:
            raise Unsupported(" ".join(words))
        return self.named(words[0])

    def enum_code(self, key):
        entry = self.unit.enums.get(key)
        if entry is None:
            raise Unsupported(f"unknown {key}")
        code, fixed = entry
        if code is None:
            ty = self.strip(self.parse(fixed))
            if ty[0] != "scalar" or ty[1] not in "cahstiulmqrjk":
                raise Unsupported(f"enum type {fixed}")
            code = ty[1]
        return code

    @staticmethod
    def builtin(words):
        longs = words.count("long")
        unsigned = "unsigned" in words
        if words == ["void"]:
            return "v"
        if "_Bool" in words or "bool" in words:
            return "o"
        if "float" in words:
            return "f"
        if "double" in words:
            return "e" if longs else "d"
        if "char" in words:
            return "h" if unsigned else ("a" if any(word.strip("_") == "signed" for word in words) else "c")
        if "short" in words:
            return "t" if unsigned else "s"
        if longs >= 2:
            return "r" if unsigned else "q"
        if longs == 1:
            return "m" if unsigned else "l"
        return "u" if unsigned else "i"

    def named(self, name):
        if name in NAMED_SCALARS:
            return scalar(NAMED_SCALARS[name])
        if name in self.typedefs:
            return ("typedef", name)
        if name not in self.unit.typedefs:
            raise Unsupported(f"unknown type name {name}")
        if name in self.busy:
            raise Unsupported(f"recursive typedef {name}")
        underlying, owned, tagless = self.unit.typedefs[name]
        bare = [word for word in ATTRIBUTE.sub(" ", underlying).split() if word not in QUALIFIERS and word != "const"]
        # clang spells a tagless record or enum after its typedef (`enum ACTION`); only a direct
        # typedef of it is tagless, not `typedef ACTION *PACTION`.
        tagless = tagless and bare[:1] in (["struct"], ["union"], ["enum"]) and len(bare) == 2
        if tagless and bare[:1] == ["enum"]:
            code, fixed = self.unit.enums.get(owned, ("u", None))
            if code is None:
                raise Unsupported("fixed tagless enum")
            target = ("enum", "", code)
        elif tagless:
            # `typedef struct { ... } name;`: the typedef name is the record's only name.
            record = self.unit.record_ids.get(owned)
            if record is None or not (record["transparent"] and record["fields"]):
                return ("record", name)
            target = self.parse(record["fields"][0][1])
        else:
            self.busy.add(name)
            try:
                target = self.parse(underlying)
            finally:
                self.busy.discard(name)
        self.typedefs[name] = target
        return ("typedef", name)

    def declarator(self, tokens, at, base, const):
        while at < len(tokens) and tokens[at] in ("*", "^"):
            if tokens[at] == "^":
                raise Unsupported("block pointer")
            at += 1
            base = self.pointer(base, const)
            const = False
            while at < len(tokens) and (tokens[at] in QUALIFIERS or tokens[at] == "const"):
                const = const or tokens[at] == "const"
                at += 1
        if at + 1 < len(tokens) and tokens[at] == "(" and tokens[at + 1] in ("*", "(", "^"):
            close = self.matching(tokens, at)
            base, const, end = self.suffixes(tokens, close + 1, base, const)
            ty, inner_const, stop = self.declarator(tokens[at + 1 : close], 0, base, const)
            if stop != close - at - 1:
                raise Unsupported("declarator")
            return ty, inner_const, end
        return self.suffixes(tokens, at, base, const)

    @staticmethod
    def matching(tokens, at):
        depth = 0
        for index in range(at, len(tokens)):
            if tokens[index] in "([":
                depth += 1
            elif tokens[index] in ")]":
                depth -= 1
                if depth == 0:
                    return index
        raise Unsupported("unbalanced type")

    def suffixes(self, tokens, at, base, const):
        if at < len(tokens) and tokens[at] == "(":
            close = self.matching(tokens, at)
            inside = tokens[at + 1 : close]
            variadic = inside[-1:] == ["..."]
            if variadic:
                inside = inside[:-1]
                if inside[-1:] == [","]:
                    inside = inside[:-1]
            params, start, depth = [], 0, 0
            for index, token in enumerate(inside + [","]):
                if token in "([":
                    depth += 1
                elif token in ")]":
                    depth -= 1
                elif token == "," and depth == 0:
                    if index > start:
                        part = inside[start:index]
                        ty, _, stop = self.declarator(part, *self.specifiers(part, 0))
                        if stop != len(part):
                            raise Unsupported("parameter")
                        params.append(ty)
                    start = index + 1
            prototyped = bool(params) or variadic
            if params == [scalar("v")] and not variadic:
                params = []
            return ("function", base, tuple(self.decay(param) for param in params), variadic, prototyped), False, close + 1
        dims = []
        while at < len(tokens) and tokens[at] == "[":
            close = self.matching(tokens, at)
            extent = [token for token in tokens[at + 1 : close] if token not in QUALIFIERS and token != "static"]
            if len(extent) > 1 or (extent and not extent[0].isdigit()):
                raise Unsupported("array extent")
            dims.append(int(extent[0]) if extent else None)
            at = close + 1
        for extent in reversed(dims):
            base = ("array", base, extent)
        return base, const, at

    # -- shaping

    def strip(self, ty):
        while ty[0] == "typedef":
            ty = self.typedefs[ty[1]]
        return ty

    def pointer(self, to, const):
        target = self.strip(to)
        if target[0] == "function":
            return ("fnptr", target)
        return ("pointer", to, const)

    def decay(self, ty):
        """A parameter of array or function type is a pointer."""
        target = self.strip(ty)
        if target[0] == "array":
            return ("pointer", target[1], False)
        if target[0] == "function":
            return ("fnptr", target)
        if target == scalar("v"):
            raise Unsupported("void parameter")
        return ty

    def value(self, text, parameter=False):
        """A type a function may take or return."""
        ty = self.parse(text)
        ty = self.decay(ty) if parameter else ty
        target = self.strip(ty)
        # SysV `va_list` is an array of one `__va_list_tag`: as a parameter, a pointer to it.
        if target[0] == "pointer" and self.strip(target[1]) == ("record", "struct __va_list_tag"):
            return scalar("x")
        if target[0] in ("array", "function"):
            raise Unsupported(f"bare {target[0]}")
        return ty

    # -- encoding

    def encode(self, ty, used):
        kind = ty[0]
        if kind == "scalar":
            return ty[1]
        if kind == "pointer":
            return ("^" if ty[2] else "*") + self.encode(ty[1], used)
        if kind == "array":
            return f"[{'' if ty[2] is None else ty[2]}]" + self.encode(ty[1], used)
        if kind == "record":
            return f"@{ty[1]};"
        if kind == "enum":
            return f"%{ty[1]};{ty[2]}"
        if kind == "typedef":
            self.use(ty[1], used)
            return f"#{ty[1]};"
        if kind == "fnptr":
            _, ret, params, variadic, prototyped = ty[1]
            ret_target = self.strip(ret)
            if ret_target[0] in ("array", "function"):
                raise Unsupported("function returning an array or function")
            tail = "." if variadic else ("" if prototyped else "?")
            return "(" + self.encode(ret, used) + "".join(self.encode(param, used) for param in params) + tail + ")"
        raise Unsupported(f"bare {kind}")

    def use(self, name, used):
        """Marks a typedef, and the typedefs its definition uses, as needed by the output."""
        if name not in used:
            used[name] = None
            used[name] = self.encode(self.typedefs[name], used)


# ------------------------------------------------------------------- output

IDENTIFIER = re.compile(r"^[A-Za-z][A-Za-z0-9_]*$")
PRINTF = re.compile(r"(?:^|_)(?:f|s|sn|d|as|v|w)?printf(?:_s)?$|^(?:err|warn|syslog)x?$|^__.*printf_chk$|^__syslog_chk$")


def parameter_names(params):
    """Declared names without the reserved-identifier underscores; `a<n>` when unnamed."""
    names = []
    for index, (name, _) in enumerate(params):
        clean = (name or "").lstrip("_")
        clean = clean if IDENTIFIER.match(clean) else f"a{index + 1}"
        while clean in names:
            clean = f"{clean}{index + 1}"
        names.append(clean)
    return names


def format_flag(decl, types, resolver):
    """`f<i>` / `s<i>`: the last string parameter of a printf- or scanf-like variadic function."""
    scanf = "scanf" in decl["name"]
    if not (decl["format"] or scanf or PRINTF.search(decl["name"])):
        return ""
    for index in range(len(types) - 1, -1, -1):
        target = resolver.strip(types[index])
        if target[0] != "pointer":
            return ""
        if resolver.strip(target[1]) in (scalar("c"), scalar("w")):
            return f"{'s' if scanf else 'f'}{index}"
    return ""


class Table:
    """One output file: sections of rows that share a header list and typedef definitions."""

    def __init__(self, resolver, provenance, generator):
        self.resolver = resolver
        self.meta = [("provenance", provenance), ("generator", generator)]
        self.headers = []
        self.used = {}
        self.sections = {}  # family -> {'directive': str, 'functions': {}, 'variables': {}}
        self.skipped = {}

    def header(self, path):
        if path not in self.headers:
            self.headers.append(path)
        return base36(self.headers.index(path))

    def section(self, family, directive):
        return self.sections.setdefault(family, {"directive": directive, "functions": {}, "variables": {}})

    def skip(self, name, error):
        key = str(error).split(":")[0]
        self.skipped[key] = self.skipped.get(key, 0) + 1
        if VERBOSE:
            print(f"  skip {name}: {error}")

    def function(self, section, decl):
        resolver = self.resolver
        used = dict(self.used)
        try:
            whole = resolver.strip(resolver.parse(decl["type"]))
            if whole[0] != "function":
                raise Unsupported("not a function type")
            ret = whole[1]
            if resolver.strip(ret)[0] in ("array", "function"):
                raise Unsupported("bare return")
            types = [resolver.value(text, parameter=True) for _, text in decl["params"]]
            variadic = whole[3]
            names = parameter_names(decl["params"])
            params = ",".join(f"{name}:{resolver.encode(ty, used)}" for name, ty in zip(names, types))
            flags = ("n" if decl["noreturn"] else "") + ("v" if variadic else "")
            if variadic:
                flags += format_flag(decl, types, resolver)
                if decl["name"] in ("open", "open64", "openat", "openat64"):
                    flags += f"o{len(types) - 1}"
            row = f"{decl['name']}|{resolver.encode(ret, used)}|{params}|{flags}|{self.header(decl['header'])}"
        except Unsupported as error:
            self.skip(decl["name"], error)
            return
        self.used = used
        section["functions"][decl["name"]] = row

    def variable(self, section, variable):
        resolver = self.resolver
        used = dict(self.used)
        try:
            text = ATTRIBUTE.sub(" ", variable["type"])
            ty = resolver.parse(text)
            if resolver.strip(ty)[0] in ("function", "scalar") and resolver.strip(ty) == scalar("v"):
                raise Unsupported("void object")
            if resolver.strip(ty)[0] == "function":
                raise Unsupported("function object")
            # The object itself is const: after the last `*`, or anywhere without a pointer.
            star = text.rfind("*")
            const = re.search(r"\bconst\b", text[star:] if star >= 0 else text) is not None
            row = f"={variable['name']}|{resolver.encode(ty, used)}|{'c' if const else ''}|{self.header(variable['header'])}"
        except Unsupported as error:
            self.skip(variable["name"], f"variable {error}")
            return
        self.used = used
        section["variables"][variable["name"]] = row

    def write(self, path, unit, args, source, abi):
        used = dict(self.used)
        body = []
        for section in self.sections.values():
            if not section["functions"] and not section["variables"]:
                continue
            body.append(section["directive"])
            body += [section["functions"][name] for name in sorted(section["functions"])]
            body += [section["variables"][name] for name in sorted(section["variables"])]
        records = record_rows(unit, self, used, body, args, source)
        lines = ["!fd-libdata 1"]
        lines += [f"!{key} {value}" for key, value in self.meta]
        lines.append("!headers " + " ".join(self.headers))
        lines += [f"#{name}={code}" for name, code in sorted(used.items())]
        lines += body
        if records:
            lines.append(f"!records {abi}")
            lines += records
        with open(path, "w") as file:
            file.write("\n".join(lines) + "\n")
        functions = sum(len(section["functions"]) for section in self.sections.values())
        variables = sum(len(section["variables"]) for section in self.sections.values())
        print(f"{path}: {functions} functions, {variables} variables, {len(used)} typedefs, "
              f"{len(records)} records, {os.path.getsize(path) // 1024} KiB")  # fmt: skip
        print("  skipped:", dict(sorted(self.skipped.items())))


def base36(value):
    digits = ""
    while True:
        digits = "0123456789abcdefghijklmnopqrstuvwxyz"[value % 36] + digits
        value //= 36
        if value == 0:
            return digits


PROBE = "fdlibdata_probe_"


def probe_values(args, source):
    """Compiles `source` and returns the values of its `fdlibdata_probe_*` enum constants."""
    values = {}
    with tempfile.TemporaryDirectory() as directory:
        path = os.path.join(directory, "probe.c")
        with open(path, "w") as file:
            file.write(source)
        command = [ZIG, "cc", *args, "-fsyntax-only", "-Xclang", "-ast-dump=json", path]
        process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        for node in top_level_nodes(process.stdout):
            if node.get("kind") != "EnumDecl":
                continue
            for constant in node.get("inner", []):
                name = constant.get("name", "")
                found = re.search(r'"value": "(\d+)"', json.dumps(constant.get("inner", [])))
                if name.startswith(PROBE) and found:
                    values[name[len(PROBE) :]] = int(found.group(1))
        process.wait()
    return values


RECORD_REFERENCE = re.compile(r"@([^;]+);")


def record_rows(unit, table, used, rows, args, source):
    """Layout rows of every record the rows and typedefs of the table mention, and of the
    records those mention in turn. One compile measures every record of the unit: clang folds
    `sizeof`, `_Alignof` and `offsetof` into the enum constants of a probe translation unit."""
    resolver = table.resolver
    index_of, fields_of, probes = {}, {}, []
    for index, name in enumerate(sorted(unit.records)):
        fields = []
        for field, text in unit.records[name]["fields"]:
            try:
                ty = resolver.parse(text)
                resolver.encode(ty, {})
            except Unsupported:
                continue  # its bytes are a gap
            fields.append((field, ty))
        index_of[name], fields_of[name] = index, fields
        probes.append(f"{PROBE}s{index} = sizeof({name}), {PROBE}a{index} = _Alignof({name}),")
        probes += [f"{PROBE}o{index}_{at} = __builtin_offsetof({name}, {field})," for at, (field, _) in enumerate(fields)]
    values = probe_values(args, source + "\nenum {\n" + "\n".join(probes) + "\n};\n")

    def row(name):
        index = index_of.get(name)
        if index is None or f"s{index}" not in values:
            return None  # not defined by these headers, or not measurable
        placed = [(field, values.get(f"o{index}_{at}"), ty) for at, (field, ty) in enumerate(fields_of[name])]
        fields = ",".join(f"{field}:{offset}:{resolver.encode(ty, used)}" for field, offset, ty in placed if offset is not None)
        record = unit.records[name]
        kind = "u" if record["union"] else "s"
        return f"{name}|{values[f's{index}']}|{values[f'a{index}']}|{kind}|{table.header(record['header'] or '')}|{fields}"

    done, out = set(), {}
    pending = set(RECORD_REFERENCE.findall("\n".join(rows)))
    while True:
        # Typedefs (also those record fields pulled in) may mention more records.
        pending |= set(RECORD_REFERENCE.findall("\n".join(code for code in used.values() if code)))
        pending -= done
        if not pending:
            return [out[name] for name in sorted(out)]
        for name in sorted(pending):
            done.add(name)
            text = row(name)
            if text is not None:
                out[name] = text
                pending |= set(RECORD_REFERENCE.findall(text))


def include(headers):
    return "".join(f"#include <{header}>\n" for header in headers)


# ------------------------------------------------------------------ windows

CRT_HEADERS = """assert.h conio.h ctype.h direct.h dos.h errno.h fcntl.h fenv.h float.h inttypes.h io.h locale.h
malloc.h math.h mbctype.h mbstring.h memory.h process.h search.h setjmp.h share.h signal.h stdarg.h stddef.h stdint.h
stdio.h stdlib.h string.h strings.h sys/locking.h sys/stat.h sys/timeb.h sys/types.h sys/utime.h time.h uchar.h
wchar.h wctype.h""".split()

API_HEADERS = """winsock2.h ws2tcpip.h mswsock.h windows.h winternl.h ntsecapi.h aclapi.h sddl.h lm.h
shellapi.h shlobj.h shlwapi.h shellscalingapi.h tlhelp32.h psapi.h dbghelp.h wincrypt.h bcrypt.h ncrypt.h wintrust.h
ole2.h oleauto.h objbase.h commctrl.h commdlg.h uxtheme.h dwmapi.h imm.h usp10.h iphlpapi.h wininet.h
setupapi.h cfgmgr32.h hidsdi.h userenv.h wtsapi32.h powrprof.h avrt.h mmsystem.h vfw.h dsound.h dinput.h xinput.h
d3d9.h dxgi.h d3d11.h d3d12.h d3dcompiler.h dwrite.h GL/gl.h GL/glu.h pdh.h evntprov.h rpc.h sspi.h""".split()
WINHTTP_HEADERS = ["windows.h", "winhttp.h"]

# Earlier DLLs win when several export a name; the rest follow in name order, ntdll last (it
# re-exports much of the C runtime and of kernel32).
DLL_PRIORITY = ["kernel32", "user32", "gdi32", "advapi32", "shell32", "ole32", "oleaut32", "ws2_32"]
DLL_LAST = ["ntdll"]


def dll_exports():
    """DLL base name -> (exported function names, exported data names), from mingw-w64's import
    definitions for x86_64. API-set and CRT definitions are left out: API sets forward to the
    DLLs listed here, and the C runtime is the `crt` family."""
    exports = {}
    for directory in ("lib-common", "lib64"):
        root = os.path.join(MINGW, directory)
        for entry in sorted(os.listdir(root)):
            stem = entry.split(".def")[0].lower()
            if ".def" not in entry or stem.startswith(("api-ms-", "ext-ms-")) or stem.endswith("_windowsapp"):
                continue
            if re.match(r"(ucrtbase|msvcr|vcruntime|msvcp|crtdll|ntdllcrt|.*-common$)", stem):
                continue
            path = os.path.join(root, entry)
            if entry.endswith(".in"):
                text = run([ZIG, "cc", "-target", "x86_64-windows-gnu", "-E", "-P", "-x", "c",
                            "-I", os.path.join(MINGW, "def-include"), path]).stdout  # fmt: skip
            else:
                with open(path, errors="replace") as file:
                    text = file.read()
            functions, data = exports.setdefault(stem, (set(), set()))
            for line in text.splitlines():
                words = line.split(";")[0].split()
                if not words or words[0] in ("LIBRARY", "EXPORTS", "NAME"):
                    continue
                name = words[0].split("=")[0].split("@")[0]
                if IDENTIFIER.match(name.lstrip("_") or "x"):
                    (data if "DATA" in words[1:] else functions).add(name)
    return exports


def windows(out):
    os.makedirs(out, exist_ok=True)
    root = os.path.join(INCLUDE, "any-windows-any") + os.sep
    args = ["-target", "x86_64-windows-gnu", "-D_WIN32_WINNT=0x0A00", "-DSECURITY_WIN32", "-DCOBJMACROS",
            "-DDIRECTINPUT_VERSION=0x0800", "-DINITGUID"]  # fmt: skip
    provenance = f"zig {ZIG_VERSION} (clang {CLANG_VERSION}) mingw-w64 headers, x86_64-windows-gnu"
    generator = "crates/fd-libdata/tools/gen-prototypes.py windows"

    print("clang windows crt")
    unit = Unit()
    source = include(CRT_HEADERS)
    unit.collect(args, source, [root])
    resolver = Resolver(unit)
    table = Table(resolver, provenance, generator)
    section = table.section("crt", "!family crt win64 libc")
    for name in sorted(unit.functions):
        decl = unit.functions[name]
        # Compiler intrinsics and mingw's own statically linked helpers are not CRT entry points.
        if decl["header"].startswith("psdk_inc") or name.startswith(("__mingw", "__builtin", "_mm_", "__ms_")):
            continue
        table.function(section, decl)
    for name in sorted(unit.variables):
        table.variable(section, unit.variables[name])
    table.write(os.path.join(out, "crt.txt"), unit, args, source, "win64")

    exports = dll_exports()
    order = [dll for dll in DLL_PRIORITY if dll in exports]
    order += sorted(dll for dll in exports if dll not in DLL_PRIORITY and dll not in DLL_LAST)
    order += [dll for dll in DLL_LAST if dll in exports]
    with open(os.path.join(out, "dlls.txt"), "w") as file:
        file.write(
            "!fd-libdata 1\n"
            f"!provenance zig {ZIG_VERSION} mingw-w64 import definitions (lib-common, lib64): the system DLLs they describe\n"
            f"!generator {generator}\n"
            "!names system-dlls\n" + "".join(f"{dll}\n" for dll in sorted(exports))
        )
    # <wininet.h> and <winhttp.h> define the same names differently: winhttp gets its own unit.
    for file_name, headers, only in (("api.txt", API_HEADERS, None), ("api-winhttp.txt", WINHTTP_HEADERS, "winhttp")):
        print(f"clang windows {file_name}")
        unit = Unit()
        source = include(headers)
        unit.collect(args, source, [root])
        resolver = Resolver(unit)
        table = Table(resolver, provenance, generator + f" ({len(exports)} import definitions)")
        for dll in order:
            if only in (None, dll):
                table.section(dll, f"!family {dll} win64 dll")
        for name in sorted(unit.functions):
            dll = next((dll for dll in order if name in exports[dll][0]), None)
            if dll in table.sections:
                table.function(table.sections[dll], unit.functions[name])
        for name in sorted(unit.variables):
            dll = next((dll for dll in order if name in exports[dll][1]), None)
            if dll in table.sections:
                table.variable(table.sections[dll], unit.variables[name])
        table.write(os.path.join(out, file_name), unit, args, source, "win64")


# -------------------------------------------------------------------- glibc

GLIBC_HEADERS = """aio.h aliases.h argp.h argz.h arpa/inet.h assert.h ctype.h dirent.h dlfcn.h endian.h envz.h err.h
errno.h error.h execinfo.h fcntl.h fenv.h fnmatch.h fstab.h fts.h ftw.h getopt.h glob.h gnu/libc-version.h grp.h
iconv.h ifaddrs.h inttypes.h langinfo.h libgen.h libintl.h link.h locale.h malloc.h math.h mcheck.h mntent.h
monetary.h mqueue.h net/if.h netdb.h netinet/ether.h netinet/in.h nl_types.h obstack.h poll.h printf.h pthread.h
pty.h pwd.h regex.h resolv.h sched.h search.h semaphore.h setjmp.h sgtty.h shadow.h signal.h spawn.h stdio.h
stdio_ext.h stdlib.h string.h strings.h sys/auxv.h sys/epoll.h sys/eventfd.h sys/file.h sys/fsuid.h
sys/inotify.h sys/ioctl.h sys/ipc.h sys/mman.h sys/mount.h sys/msg.h sys/personality.h sys/prctl.h sys/ptrace.h
sys/quota.h sys/random.h sys/resource.h sys/select.h sys/sem.h sys/sendfile.h sys/shm.h sys/signalfd.h
sys/socket.h sys/stat.h sys/statfs.h sys/statvfs.h sys/swap.h sys/syscall.h sys/sysinfo.h sys/sysmacros.h
sys/time.h sys/timeb.h sys/timerfd.h sys/times.h sys/timex.h sys/types.h sys/uio.h sys/un.h sys/utsname.h
sys/vfs.h sys/wait.h sys/xattr.h syslog.h termios.h threads.h time.h ttyent.h uchar.h ucontext.h ulimit.h
unistd.h utime.h utmp.h utmpx.h wchar.h wctype.h wordexp.h""".split()

GLIBC_LIBRARIES = ["libc.so.6", "libm.so.6", "ld-linux-x86-64.so.2"]


def glibc_exports():
    """Dynamic symbols the C library of this machine defines: function names, data names, the
    library version, and for each function name the other function names at the same address
    (aliases: one piece of code, so one prototype)."""
    functions, data, by_address = set(), set(), {}
    version = "unknown"
    for library in GLIBC_LIBRARIES:
        path = next(
            (os.path.join(root, library) for root in ("/lib/x86_64-linux-gnu", "/lib64", "/usr/lib64")
             if os.path.exists(os.path.join(root, library))), None)  # fmt: skip
        if path is None:
            sys.exit(f"{library} not found")
        if library == "libc.so.6":
            found = re.search(r"release version (\S+?)\.?\n", run([path]).stdout)
            version = found.group(1) if found else version
        for line in run(["nm", "-D", "--defined-only", path]).stdout.splitlines():
            parts = line.split()
            if len(parts) != 3:
                continue
            name = parts[2].split("@")[0]
            if parts[1] in "TtWw":
                functions.add(name)
                by_address.setdefault((library, parts[0]), set()).add(name)
            elif parts[1] == "i":
                functions.add(name)  # an IFUNC: the address is its resolver's
            else:
                data.add(name)
    aliases = {}
    for names in by_address.values():
        for name in names:
            aliases[name] = names - {name}
    return functions, data, version, aliases


def glibc(out):
    os.makedirs(out, exist_ok=True)
    # The headers of the C library whose exports select the rows: this machine's. (zig bundles
    # glibc headers too, but newer ones: C23 changed `fromfp` to return a floating type under a
    # new symbol version, and a table from those headers would be wrong for today's binaries.)
    roots = ["/usr/include/x86_64-linux-gnu/", "/usr/include/"]
    # `-target x86_64-linux-gnu` would make zig put its own glibc headers first; with the
    # `none` ABI it adds no C library, and the system directories below are the only one.
    args = ["-target", "x86_64-linux-none", "-nostdlib"]
    for root in roots:
        args += ["-isystem", root]
    # Fortified declarations (`__*_chk`) need an optimizing compile.
    args += ["-D_GNU_SOURCE", "-O1", "-U_FORTIFY_SOURCE", "-D_FORTIFY_SOURCE=2"]
    functions, data, version, aliases = glibc_exports()
    print("clang glibc")
    unit = Unit()
    source = "".join(f"#if __has_include(<{header}>)\n#include <{header}>\n#endif\n" for header in GLIBC_HEADERS)
    unit.collect(args, source, roots)
    # Without `_GNU_SOURCE` the headers bind some names to other symbols (`strerror_r` to the
    # XSI `__xpg_strerror_r`): a second, POSIX-only reading adds the symbols only it declares.
    posix = Unit()
    posix_args = [arg for arg in args if arg != "-D_GNU_SOURCE"] + ["-D_POSIX_C_SOURCE=200809L", "-D_XOPEN_SOURCE=700"]
    posix.collect(posix_args, source, roots)
    for name, decl in posix.functions.items():
        if name not in unit.functions:
            unit.functions[name] = decl
    resolver = Resolver(unit)
    table = Table(
        resolver,
        f"glibc {version} headers (/usr/include, x86_64-linux-gnu) read by zig {ZIG_VERSION} (clang {CLANG_VERSION}); "
        f"a declaration is kept when that glibc exports its symbol",
        "crates/fd-libdata/tools/gen-prototypes.py glibc",
    )
    section = table.section("glibc", "!family glibc sysv-amd64 libc")
    for name in sorted(unit.functions):
        if name in functions:
            table.function(section, unit.functions[name])
    # An exported name no header declares, at the address of exactly one declared function
    # (`__newlocale` and `newlocale`), is that function under another name.
    for name in sorted(functions - set(section["functions"])):
        declared = sorted(alias for alias in aliases.get(name, ()) if alias in section["functions"])
        rows = {section["functions"][alias].split("|", 1)[1] for alias in declared}
        if len(rows) == 1:
            section["functions"][name] = f"{name}|{rows.pop()}"
    for name in sorted(unit.variables):
        if name in data:
            table.variable(section, unit.variables[name])
    table.write(os.path.join(out, "glibc.txt"), unit, args, source, "sysv-amd64")


if __name__ == "__main__":
    targets = {"windows": windows, "glibc": glibc}
    if len(sys.argv) != 3 or sys.argv[1] not in targets:
        sys.exit(__doc__)
    targets[sys.argv[1]](sys.argv[2])
