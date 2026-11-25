#!/usr/bin/env python3
"""Compares the signatures fast-decomp prints with the C source (parameter count, void or value,
result width), split by the evidence fast-decomp gives (proven / likely).

usage: scripts/sig.py SOURCE EXPORT_DIR [--examples N]

SOURCE is a C file (the SQLite amalgamation) or a directory of C files (Lua, zlib). EXPORT_DIR is
the output of `fast-decomp export FILE --out EXPORT_DIR` on an unstripped build of that source.

The method is open-decomp's signature comparison, so that the numbers compare: a source
function counts when its name is defined once in the source and once in the export (local clones
such as `.isra.0`, `.part.0`, `.constprop.0`, `.cold` are skipped); the source's parameter count
is the number of comma-separated declarators (`void` and empty lists count 0, `...` is not a
parameter); the result kind is `ptr` when the return type has a `*`, `void`, `fp` for `double`,
`float` and `LONGDOUBLE_TYPE`, `i64` for SQLite's 64-bit typedefs, `i32` otherwise. The SQLite
definition pattern is the one of the original script; for other sources the Lua and zlib
declaration macros are accepted as well.
"""

import argparse
import collections
import glob
import os
import re
import sys

SQLITE_PAT = re.compile(
    r'^(?:SQLITE_PRIVATE|SQLITE_API|static|SQLITE_NOINLINE|SQLITE_WSD)\b([^;{}()=]*?)\b(\w+)\s*\(([^{};]*?)\)\s*\{',
    re.M | re.S,
)
OTHER_PAT = re.compile(
    r'^((?:(?:static|LUA_API|LUALIB_API|LUAI_FUNC|LUAMOD_API|l_noret|l_sinline|inline|ZEXTERN|ZEXPORT|local|const|unsigned|signed|struct|enum)\s+)*'
    r'[A-Za-z_][\w]*(?:\s+[A-Za-z_][\w]*)*[\s\*]+)(\w+)\s*\(([^{};()]*(?:\([^()]*\)[^{};()]*)*)\)\s*\{',
    re.M | re.S,
)
QUALIFIERS = r'\b(static|SQLITE_NOINLINE|SQLITE_PRIVATE|SQLITE_API|SQLITE_CDECL|SQLITE_APICALL|SQLITE_STDCALL|const|inline|SQLITE_NORETURN|LUA_API|LUALIB_API|LUAI_FUNC|LUAMOD_API|l_noret|l_sinline|ZEXTERN|ZEXPORT|ZEXPORTVA|local|extern)\b'
KEYWORDS = {'if', 'while', 'for', 'switch', 'return', 'sizeof', 'else', 'do'}


def source_defs(path):
    files = [path] if os.path.isfile(path) else sorted(glob.glob(os.path.join(path, '**', '*.c'), recursive=True))
    defs, dup = {}, set()
    for f in files:
        src = open(f, encoding='utf8', errors='replace').read()
        src = re.sub(r'/\*.*?\*/', '', src, flags=re.S)
        src = re.sub(r'//[^\n]*', '', src)
        pat = SQLITE_PAT if 'sqlite3' in os.path.basename(f) else OTHER_PAT
        for m in pat.finditer(src):
            rt, name, params = m.group(1), m.group(2), m.group(3)
            if name in KEYWORDS:
                continue
            rt = re.sub(QUALIFIERS, '', rt).strip()
            if not rt or rt in KEYWORDS:
                continue
            ps = [p.strip() for p in re.sub(r'\([^()]*\)', '()', params).split(',')]
            n = 0 if ps == ['void'] or ps == [''] else len([p for p in ps if p != '...'])
            var = '...' in params
            if name in defs:
                dup.add(name)
            defs[name] = (rt, n, var)
    return defs, dup


def kind(rt):
    if '*' in rt:
        return 'ptr'
    if rt == 'void':
        return 'void'
    if re.search(r'\b(double|float|LONGDOUBLE_TYPE|lua_Number)\b', rt):
        return 'fp'
    if re.search(r'\b(i64|u64|sqlite3_int64|sqlite3_uint64|sqlite_int64|sqlite_uint64|Bitmask|tRowcnt|uptr|size_t|sqlite3_value|Pgno64|LogEst64|YYMINORTYPE|ino_t|lua_Integer|lua_Unsigned|l_mem|lu_mem|ptrdiff_t|uLong|z_size_t|z_off64_t|off_t)\b', rt) \
            and 'int' not in rt.replace('int64', '').replace('uint64', ''):
        return 'i64'
    return 'i32'


def dkind(ret):
    """The kind of fast-decomp's printed result: `void`, `TYPE@REG`, or `?` (undecided)."""
    if ret == 'void':
        return 'void', None
    if ret == '?':
        return '?', None
    ty = ret.split('@')[0]
    if ty in ('f32', 'f64', 'v128'):
        return 'fp', ty
    if ty in ('i64', 'ptr'):
        return 'i64', ty
    return 'i32', ty


SIG = re.compile(r'^ \*   signature: (\S+) (\S+)\((.*)\)  \[parameters (.*?); result ([^\]]*)\]$', re.M)
TITLE = re.compile(r'^/\* (\S+) @ (0x[0-9a-f]+)', re.M)


def split_params(text):
    if not text:
        return []
    return [p.strip() for p in text.split(', ')]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('source')
    ap.add_argument('export')
    ap.add_argument('--examples', type=int, default=8)
    args = ap.parse_args()
    defs, dup = source_defs(args.source)
    tot = 0
    arity = collections.Counter()
    arity_by = collections.defaultdict(collections.Counter)
    ret = collections.Counter()
    ret_by = collections.defaultdict(collections.Counter)
    width = collections.Counter()
    examples = collections.defaultdict(list)
    for f in sorted(glob.glob(os.path.join(args.export, 'functions', '*', '*.c'))):
        head = open(f, encoding='utf8', errors='replace').read(8192)
        t = TITLE.search(head)
        m = SIG.search(head)
        if not t or not m:
            continue
        name = t.group(1)
        base = name.split('.')[0]
        if name != base or base not in defs or base in dup:
            continue
        rt, n, var = defs[base]
        dret, _dname, dparams, pev, rev = m.groups()
        # `proven`, `likely`, `at least these (...)` (the summary reads registers the list leaves
        # out), `likely, at least these (...)`.
        pev = 'likely' if pev.startswith('likely') else ('at least' if pev.startswith('at least') else pev)
        ps = split_params(dparams)
        dn = len([p for p in ps if p != '...'])
        dvar = '...' in ps
        tot += 1
        # The proven part alone: the list without its trailing `likely` parameters.
        proven_n = dn
        while proven_n > 0 and '(likely' in ps[proven_n - 1] or (proven_n > 0 and ps[proven_n - 1] == '...'):
            proven_n -= 1
        pkey = 'equal' if proven_n == n else ('fewer' if proven_n < n else 'more')
        arity_by['proven part only'][pkey] += 1
        key = 'equal' if dn == n else ('fewer' if dn < n else 'more')
        arity[key] += 1
        arity_by[pev][key] += 1
        if dvar and not var:
            arity['spurious ...'] += 1
        if var and not dvar:
            arity['missed ...'] += 1
        if key != 'equal' and len(examples[key]) < args.examples:
            examples[key].append(f'{base}({n}->{dn},{pev})')
        k = kind(rt)
        dk, dty = dkind(dret)
        rev_kind = rev.split(',')[0].strip()
        ret[(k, dk)] += 1
        ret_by[rev_kind][('void' if k == 'void' else 'value', 'void' if dk == 'void' else ('?' if dk == '?' else 'value'))] += 1
        if len(examples[(k, dk)]) < args.examples and k != dk:
            examples[(k, dk)].append(f'{base}({rev_kind})')
        if k not in ('void',) and dk not in ('void', '?'):
            ok = (k == dk) or (k == 'ptr' and dk == 'i64')
            width['agree' if ok else 'differ'] += 1
            if k == 'ptr' and dty in ('i32', 'i16', 'i8'):
                width['pointer printed narrower than 64 bits'] += 1
    print('functions compared', tot, '(unique-name source definitions, local clones skipped)')
    print('arity:', dict(arity))
    for ev in sorted(arity_by):
        print(f'  parameters {ev}:', dict(arity_by[ev]))
    print(' fewer:', examples['fewer'])
    print(' more:', examples['more'])
    print('void or value (source -> printed), by result evidence:')
    for ev in sorted(ret_by):
        print(f'  result {ev}:', dict(ret_by[ev]))
    void_src = sum(c for (k, dk), c in ret.items() if k == 'void')
    void_as_value = sum(c for (k, dk), c in ret.items() if k == 'void' and dk not in ('void', '?'))
    print(f'void in source, value printed: {void_as_value} of {void_src}'
          f' ({100.0 * void_as_value / max(void_src, 1):.1f}%)')
    print('result width (both a value):', dict(width))
    print('return kind source->printed:')
    for (k, dk), c in sorted(ret.items(), key=lambda x: -x[1]):
        ok = 'OK' if k == dk or (k == 'ptr' and dk == 'i64') else ''
        print(f'  {k:5}->{dk:5} {c:5}  {ok} {examples[(k, dk)][:args.examples] if not ok else ""}')


if __name__ == '__main__':
    sys.exit(main())
