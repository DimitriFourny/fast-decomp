#!/usr/bin/env python3
"""Compares the types fast-decomp prints with the C source: per parameter and result, the kind
(pointer / integer / float / void) and, for integers, the width and signedness.

usage: scripts/types_check.py SOURCE EXPORT_DIR [--examples N] [--structs DWARF_INFO NAME...]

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

With `--structs`, recovered structures are compared with the real layouts: DWARF_INFO is the
output of `readelf --debug-dump=info` on an object of the same source built with the corpus's
compiler and flags but `-g`; for each structure NAME (a typedef name such as `Mem`), the recovered
structure is the one the export prints most often for parameters declared `NAME *` in the source
(through the aliases of `types.h`). A recovered field is *exact* when a member (nested structures
and arrays flattened to their scalar members) starts at its offset with its size, *inside* when
it lies within one member (a narrower read, a part of an array), *wrong* otherwise (it straddles
members or lies in padding); a scalar member is *missing* when no recovered field starts at it.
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
    ap.add_argument('--structs', nargs='+', metavar=('DWARF_INFO', 'NAME'))
    args = ap.parse_args()
    if args.structs:
        return compare_structs(args.source, args.export, args.structs[0], args.structs[1:])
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


DIE = re.compile(r'^ <(\d+)><([0-9a-f]+)>: Abbrev Number: \d+ \((DW_TAG_\w+)\)')
ATTR = re.compile(r'^    <[0-9a-f]+>\s+(DW_AT_\w+)\s*: (.*)$')


def read_dwarf(path):
    """offset -> {tag, depth, attrs, children}"""
    dies, stack = {}, []
    cur = None
    for line in open(path, encoding='utf8', errors='replace'):
        m = DIE.match(line)
        if m:
            depth, off, tag = int(m.group(1)), int(m.group(2), 16), m.group(3)
            cur = {'tag': tag, 'attrs': {}, 'children': []}
            dies[off] = cur
            while stack and stack[-1][0] >= depth:
                stack.pop()
            if stack:
                stack[-1][1]['children'].append(off)
            stack.append((depth, cur))
            continue
        m = ATTR.match(line)
        if m and cur is not None:
            val = m.group(2).strip()
            if '(indirect string' in val:
                val = val.split('): ', 1)[-1]
            cur['attrs'][m.group(1)] = val
    return dies


def ref(v):
    m = re.search(r'<0x([0-9a-f]+)>', v or '')
    return int(m.group(1), 16) if m else None


def type_size(dies, off, depth=0):
    d = dies.get(off)
    if d is None or depth > 40:
        return None
    a = d['attrs']
    if 'DW_AT_byte_size' in a:
        return int(a['DW_AT_byte_size'], 0)
    if d['tag'] == 'DW_TAG_pointer_type':
        return 8
    if d['tag'] == 'DW_TAG_array_type':
        n = 1
        for c in d['children']:
            ca = dies[c]['attrs']
            if 'DW_AT_upper_bound' in ca:
                n *= int(ca['DW_AT_upper_bound'], 0) + 1
            elif 'DW_AT_count' in ca:
                n *= int(ca['DW_AT_count'], 0)
            else:
                return 0
        e = type_size(dies, ref(a.get('DW_AT_type')), depth + 1)
        return None if e is None else e * n
    return type_size(dies, ref(a.get('DW_AT_type')), depth + 1)


def strip(dies, off):
    for _ in range(40):
        d = dies.get(off)
        if d is None or d['tag'] not in ('DW_TAG_typedef', 'DW_TAG_const_type', 'DW_TAG_volatile_type'):
            return off
        off = ref(d['attrs'].get('DW_AT_type'))
    return off


def leaves(dies, off, base, out, depth=0):
    """Scalar members of the record at `off` as (offset, size, path), nested records flattened,
    arrays as one member."""
    for c in dies[off]['children']:
        m = dies[c]
        if m['tag'] != 'DW_TAG_member':
            continue
        a = m['attrs']
        if 'DW_AT_bit_size' in a:
            bit = int(a.get('DW_AT_data_bit_offset', '0'), 0)
            out.append((base + bit // 8, 0, a.get('DW_AT_name', '?') + ':bits'))
            continue
        loc = int(a.get('DW_AT_data_member_location', '0').split()[0], 0)
        t = strip(dies, ref(a.get('DW_AT_type')))
        size = type_size(dies, t) or 0
        td = dies.get(t)
        if td and td['tag'] in ('DW_TAG_structure_type', 'DW_TAG_union_type') and depth < 8:
            leaves(dies, t, base + loc, out, depth + 1)
        else:
            out.append((base + loc, size, a.get('DW_AT_name', '?')))


def record_layout(dies, name):
    for off, d in dies.items():
        if d['tag'] == 'DW_TAG_typedef' and d['attrs'].get('DW_AT_name') == name:
            t = strip(dies, off)
            if dies.get(t, {}).get('tag') == 'DW_TAG_structure_type' and dies[t]['children']:
                out = []
                leaves(dies, t, 0, out)
                return int(dies[t]['attrs'].get('DW_AT_byte_size', '0'), 0), sorted(out)
    for off, d in dies.items():
        if d['tag'] == 'DW_TAG_structure_type' and d['attrs'].get('DW_AT_name') == name and d['children']:
            out = []
            leaves(dies, off, 0, out)
            return int(d['attrs'].get('DW_AT_byte_size', '0'), 0), sorted(out)
    return None


# A recovered field: `uint32_t f0x10_32;`, with a float member `union { uint64_t f0x20_64; double
# f0x20_f64; };` (the older spelling `field_0x10` is still read).
FIELD = re.compile(r'^\s+(?:union \{ )?uint(\d+)_t (?:field_0x|f0x)([0-9a-f]+)(?:_\d+)?;')


def read_types_h(path):
    structs, aliases, cur = {}, {}, None
    for line in open(path, encoding='utf8'):
        m = re.match(r'^struct (\w+) \{', line)
        if m:
            cur = m.group(1)
            structs[cur] = []
            continue
        m = re.match(r'^#define (\w+) (\w+)', line)
        if m:
            aliases[m.group(1)] = m.group(2)
            continue
        if line.startswith('}'):
            cur = None
            continue
        m = FIELD.match(line)
        if cur and m:
            field = (int(m.group(2), 16), int(m.group(1)) // 8)
            if field not in structs[cur]:
                structs[cur].append(field)
    return structs, aliases


def compare_structs(source, export, dwarf, names):
    dies = read_dwarf(dwarf)
    structs, aliases = read_types_h(os.path.join(export, 'types.h'))
    defs, dup = source_sigs(source)
    votes = collections.defaultdict(collections.Counter)
    for f in sorted(glob.glob(os.path.join(export, 'functions', '*', '*.c'))):
        text = open(f, encoding='utf8', errors='replace').read()
        t = sig.TITLE.search(text)
        m = DECL.search(text)
        if not t or not m or t.group(1) not in defs or t.group(1) in dup:
            continue
        _rt, sps, _ = defs[t.group(1)]
        pps = split_printed(m.group(3))
        if len(pps) != len(sps):
            continue
        for sp, pp in zip(sps, pps):
            sm = re.match(r'^(?:const\s+)?(\w+)\s*\*\s*\w+$', sp.strip())
            pm = re.match(r'^struct (\w+) \*', pp)
            if sm and pm and sm.group(1) in names:
                votes[sm.group(1)][aliases.get(pm.group(1), pm.group(1))] += 1
    print(f'{"structure":10} {"size":>5} {"members":>7} {"recovered":>9} {"exact":>5} {"inside":>6} {"wrong":>5} {"missing":>7}  (as, of the parameters declared T *)')
    total = collections.Counter()
    for name in names:
        layout = record_layout(dies, name)
        if not layout or not votes[name]:
            print(f'{name:10} no layout or no parameter printed as a structure')
            continue
        size, members = layout
        best, n = votes[name].most_common(1)[0]
        fields = structs.get(best, [])
        exact = inside = wrong = 0
        wrong_list = []
        for off, sz in fields:
            if any(mo == off and ms == sz for mo, ms, _ in members):
                exact += 1
            elif any(mo <= off and off + sz <= mo + max(ms, 1) for mo, ms, _ in members):
                inside += 1
            else:
                wrong += 1
                wrong_list.append(hex(off))
        starts = {off for off, _ in fields}
        scalar = [m for m in members if m[1] in (1, 2, 4, 8, 16)]
        missing = sum(1 for mo, _ms, _ in scalar if mo not in starts)
        share = f'{n} of {sum(votes[name].values())}'
        print(f'{name:10} {size:5} {len(scalar):7} {len(fields):9} {exact:5} {inside:6} {wrong:5} {missing:7}  {best} ({share}) {" ".join(wrong_list[:6])}')
        for k, v in (('members', len(scalar)), ('recovered', len(fields)), ('exact', exact), ('inside', inside),
                     ('wrong', wrong), ('missing', missing)):
            total[k] += v
    print(f'{"total":10} {"":5} {total["members"]:7} {total["recovered"]:9} {total["exact"]:5} {total["inside"]:6} {total["wrong"]:5} {total["missing"]:7}')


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
