#!/usr/bin/env python3
"""Compares the types fast-decomp prints with the C source: per parameter and result, the kind
(pointer / integer / float / void) and, for integers, the width and signedness.

usage: scripts/types_check.py SOURCE EXPORT_DIR [--examples N]

SOURCE and EXPORT_DIR are as for scripts/sig.py (the same functions are compared: a unique
definition in the source and in the export, local clones skipped). The printed types are read
from the C declaration of each function file (`struct s_1500_0 *list_find(struct s_1500_0 *a1,
void *a2)`), not from the header comment. Parameters are compared by position, in functions
whose printed parameter count equals the source's.

Source kinds: a declarator with `*` or `[]` is a pointer; `double`, `float`, `LONGDOUBLE_TYPE`,
`lua_Number` a float; `void` (results) void; anything else an integer, with width and
signedness when the type is one of the known spellings (`int`, `unsigned`, `u8`, `i64`, `size_t`,
...). Printed kinds: a `*` is a pointer, `float`/`double` a float, `uint128_t`/`v128_t` a vector
register (counted with the floats when the source says float), `[u]intN_t` and `bool` integers.
"""

import argparse
import collections
import glob
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sig  # noqa: E402

# Width and signedness of integer spellings (after `const`, `static`, ... are removed).
INT_TYPES = {
    'int': (32, True), 'signed': (32, True), 'signed int': (32, True), 'unsigned': (32, False),
    'unsigned int': (32, False), 'long': (64, True), 'long int': (64, True), 'unsigned long': (64, False),
    'long long': (64, True), 'unsigned long long': (64, False), 'short': (16, True),
    'unsigned short': (16, False), 'char': (8, True), 'signed char': (8, True), 'unsigned char': (8, False),
    'u8': (8, False), 'i8': (8, True), 'u16': (16, False), 'i16': (16, True), 'u32': (32, False),
    'i32': (32, True), 'u64': (64, False), 'i64': (64, True), 'sqlite3_int64': (64, True),
    'sqlite_int64': (64, True), 'sqlite3_uint64': (64, False), 'sqlite_uint64': (64, False),
    'size_t': (64, False), 'Pgno': (32, False), 'LogEst': (16, True), 'Bitmask': (64, False),
    'tRowcnt': (64, False), 'uptr': (64, False), 'ynVar': (16, True), 'VList': (32, True),
    'lua_Integer': (64, True), 'lua_Unsigned': (64, False), 'lu_byte': (8, False), 'l_mem': (64, True),
    'lu_mem': (64, False), 'Instruction': (32, False), 'uInt': (32, False), 'uLong': (64, False),
    'Bytef': (8, False), 'Byte': (8, False), 'z_size_t': (64, False), 'ptrdiff_t': (64, True),
    'int64_t': (64, True), 'uint64_t': (64, False), 'int32_t': (32, True), 'uint32_t': (32, False),
    'int16_t': (16, True), 'uint16_t': (16, False), 'int8_t': (8, True), 'uint8_t': (8, False),
    'sqlite3_int64 ': (64, True),
}
QUAL = re.compile(r'\b(const|volatile|static|register|struct|union|enum|SQLITE_PRIVATE|SQLITE_API|'
                  r'SQLITE_NOINLINE|SQLITE_CDECL|SQLITE_APICALL|SQLITE_STDCALL|inline|SQLITE_NORETURN|'
                  r'LUA_API|LUALIB_API|LUAI_FUNC|LUAMOD_API|l_noret|l_sinline|ZEXTERN|ZEXPORT|ZEXPORTVA|'
                  r'local|extern)\b')


def source_kind(decl, is_result=False):
    """(kind, width, signed) of a C type; the declarator's name, if any, is ignored."""
    t = re.sub(r'\[[^\]]*\]', '*', decl)
    if '(' in t:  # a function pointer
        return ('ptr', 64, False)
    if '*' in t:
        return ('ptr', 64, False)
    t = QUAL.sub(' ', t)
    words = t.split()
    if not words:
        return ('int', None, None)
    if is_result:
        base = ' '.join(words)
    else:
        # The last word is the parameter's name unless the list is a bare type (`int`).
        base = ' '.join(words[:-1]) if len(words) > 1 and words[-1] not in INT_TYPES else ' '.join(words)
    if base == 'void':
        return ('void', None, None)
    if re.search(r'\bva_list\b', base):  # an array type on System V x86-64: passed as a pointer
        return ('ptr', 64, False)
    if re.search(r'\b(double|float|LONGDOUBLE_TYPE|lua_Number)\b', base):
        return ('fp', None, None)
    if base in INT_TYPES:
        w, s = INT_TYPES[base]
        return ('int', w, s)
    return ('int', None, None)


def printed_kind(t):
    t = t.replace('/* likely */', '').strip()
    if '*' in t:
        return ('ptr', 64, False)
    if t in ('float', 'double'):
        return ('fp', None, None)
    if t in ('uint128_t', 'v128_t', 'int128_t'):
        return ('vec', 128, None)
    if t == 'void':
        return ('void', None, None)
    if t == 'bool':
        return ('int', 1, False)
    if t == '__regs_t':
        return ('regs', None, None)
    m = re.fullmatch(r'(u?)int(\d+)_t', t)
    if m:
        return ('int', int(m.group(2)), m.group(1) == '')
    return ('?', None, None)


def source_sigs(path):
    """name -> (result type text, [parameter declarations], variadic) for unique definitions."""
    files = [path] if os.path.isfile(path) else sorted(glob.glob(os.path.join(path, '**', '*.c'), recursive=True))
    defs, dup = {}, set()
    for f in files:
        src = open(f, encoding='utf8', errors='replace').read()
        src = re.sub(r'/\*.*?\*/', '', src, flags=re.S)
        src = re.sub(r'//[^\n]*', '', src)
        pat = sig.SQLITE_PAT if 'sqlite3' in os.path.basename(f) else sig.OTHER_PAT
        for m in pat.finditer(src):
            rt, name, params = m.group(1), m.group(2), m.group(3)
            if name in sig.KEYWORDS:
                continue
            rtq = re.sub(sig.QUALIFIERS, '', rt).strip()
            if not rtq or rtq in sig.KEYWORDS:
                continue
            # Commas inside a function-pointer parameter's own list are not separators.
            flat, depth = [], 0
            cur = ''
            for ch in params:
                if ch == '(':
                    depth += 1
                elif ch == ')':
                    depth -= 1
                if ch == ',' and depth == 0:
                    flat.append(cur)
                    cur = ''
                else:
                    cur += ch
            flat.append(cur)
            ps = [p.strip() for p in flat]
            if ps == ['void'] or ps == ['']:
                ps = []
            var = '...' in ps
            ps = [p for p in ps if p != '...']
            if name in defs:
                dup.add(name)
            # A `*` in the result type text before the name belongs to the result.
            defs[name] = (rtq, ps, var)
    return defs, dup


DECL = re.compile(r'^// 0x[0-9a-f]+ \S+ \(\d+ bytes\)\n(?:// .*\n)*(.*?)\b([A-Za-z_]\w*)\((.*)\)\n\{', re.M)


def split_printed(params):
    out, depth, cur = [], 0, ''
    for ch in params:
        if ch == '(':
            depth += 1
        elif ch == ')':
            depth -= 1
        if ch == ',' and depth == 0:
            out.append(cur.strip())
            cur = ''
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    if out == ['void']:
        return []
    return [p for p in out if p != '...']


def printed_param_type(p):
    p = p.replace('/* likely */', '').strip()
    m = re.fullmatch(r'(.*?)\s*\**\s*([A-Za-z_]\w*)', p)
    if not m:
        return p
    name = m.group(2)
    return p[: p.rfind(name)].strip()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('source')
    ap.add_argument('export')
    ap.add_argument('--examples', type=int, default=6)
    args = ap.parse_args()
    defs, dup = source_sigs(args.source)
    c = collections.Counter()
    ex = collections.defaultdict(list)

    def note(key, what):
        c[key] += 1
        if len(ex[key]) < args.examples:
            ex[key].append(what)

    for f in sorted(glob.glob(os.path.join(args.export, 'functions', '*', '*.c'))):
        text = open(f, encoding='utf8', errors='replace').read()
        t = sig.TITLE.search(text)
        m = DECL.search(text)
        if not t or not m:
            continue
        name = t.group(1)
        base = name.split('.')[0]
        if name != base or base not in defs or base in dup:
            continue
        rt, sps, _var = defs[base]
        c['functions'] += 1
        pret, _pname, pparams = m.group(1).strip(), m.group(2), m.group(3)
        # Result.
        sk = source_kind(rt, is_result=True)
        pk = printed_kind(pret)
        compare(note, 'result', base, sk, pk)
        pps = split_printed(pparams)
        if len(pps) != len(sps):
            c['parameter lists of another length (not compared)'] += 1
            continue
        for i, (sp, pp) in enumerate(zip(sps, pps)):
            compare(note, 'param', f'{base}#{i + 1}', source_kind(sp), printed_kind(printed_param_type(pp)))
    print('functions compared', c['functions'])
    print('parameter lists of another length (not compared):', c['parameter lists of another length (not compared)'])
    for what in ('param', 'result'):
        src_ptr = c[f'{what} src ptr']
        print(f'\n{what}s:')
        print(f'  pointer recall: {c[f"{what} ptr->ptr"]} of {src_ptr} source pointers printed as pointers'
              f' ({100.0 * c[f"{what} ptr->ptr"] / max(src_ptr, 1):.1f}%)')
        printed_ptr = c[f'{what} printed ptr']
        print(f'  pointer precision: {c[f"{what} ptr->ptr"]} of {printed_ptr} printed pointers are source pointers'
              f' ({100.0 * c[f"{what} ptr->ptr"] / max(printed_ptr, 1):.1f}%)')
        print(f'  float: {c[f"{what} fp->fp"]} of {c[f"{what} src fp"]} source floats printed float'
              f' ({c[f"{what} fp->vec"]} more as a vector register); {c[f"{what} printed fp"]} printed floats,'
              f' {c[f"{what} printed fp not src fp"]} of them not a float in the source')
        known = c[f'{what} int known']
        print(f'  integers of known type: {known}; width agrees {c[f"{what} int width ok"]},'
              f' signedness agrees {c[f"{what} int sign ok"]} (signed in the source: {c[f"{what} src signed"]},'
              f' printed signed {c[f"{what} signed->signed"]})')
        for key in sorted(k for k in ex if k.startswith(what + ' x ')):
            print(f'  {key[len(what) + 3:]}: {c[key]} {ex[key]}')


def compare(note, what, label, sk, pk):
    s, p = sk[0], pk[0]
    if s == 'ptr':
        note(f'{what} src ptr', label)
    if p == 'ptr':
        note(f'{what} printed ptr', label)
    if s == 'fp':
        note(f'{what} src fp', label)
    if p == 'fp':
        note(f'{what} printed fp', label)
        if s != 'fp':
            note(f'{what} printed fp not src fp', label)
    if s == 'ptr' and p == 'ptr':
        note(f'{what} ptr->ptr', label)
    elif s == 'fp' and p == 'fp':
        note(f'{what} fp->fp', label)
    elif s == 'fp' and p == 'vec':
        note(f'{what} fp->vec', label)
    elif s == 'int' and p == 'int' and sk[1] is not None:
        note(f'{what} int known', label)
        if sk[2]:
            note(f'{what} src signed', label)
        if pk[1] == sk[1]:
            note(f'{what} int width ok', label)
        if pk[2] == sk[2]:
            note(f'{what} int sign ok', label)
        if sk[2] and pk[2]:
            note(f'{what} signed->signed', label)
    if s != p and not (s == 'fp' and p == 'vec') and p not in ('void', 'regs', '?'):
        note(f'{what} x {s}->{p}', label)


if __name__ == '__main__':
    sys.exit(main())
