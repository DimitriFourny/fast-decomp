#!/usr/bin/env python3
"""Compare the C++ class layouts fast-decomp writes into types.h with DWARF.

usage: class_layouts.py [--details] [--title NAME] BINARY EXPORT_DIR [BINARY EXPORT_DIR ...]

BINARY is built with -g; EXPORT_DIR is `fast-decomp export BINARY --out EXPORT_DIR`
(types.h + classes.tsv). DWARF is read from `readelf --debug-dump=info --wide`.

For every class in both, each recovered OWN field of C (a name f0x<off>_<bits> in the macro
FD_FIELDS_<C> or in struct <C>'s _beyond_size lane) is classified against C's DWARF layout
(C's direct members plus its bases' members at their offsets):
  exact        a scalar member of C with exactly that offset and size
  inside       inside one member of C (array element/part, nested struct, narrower read,
               bitfield storage)
  owner-base   inside a member declared by a BASE of C (the field belongs to the base)
  owner-derived  not in C's layout, but inside a member declared by a class derived from C,
               at C's offset in that class (attributed too high; `tailpad` when the derived
               member lies inside C's size, i.e. Itanium tail-padding reuse)
  wrong        span (exactly covers several whole members: a merged access), straddle
               (partly covers members), padding, beyond (past C's size)
`beyond size` counts fields whose end is past C's DWARF size, whatever their class.
`missing` counts C's own data members (not the vptr) that no field of struct C covers
(own fields, inherited fields, secondary bases' fields at their offsets).
"""
import os
import re
import subprocess
import sys
from collections import defaultdict

# ----------------------------------------------------------------------------- DWARF

DIE_RE = re.compile(r'^\s*<(\d+)><([0-9a-f]+)>: Abbrev Number: (\d+)(?: \((DW_TAG_\w+)\))?')
ATTR_RE = re.compile(r'^\s*<[0-9a-f]+>\s+(DW_AT_\w+)\s*: (.*)$')
REF_RE = re.compile(r'<0x([0-9a-f]+)>')
SCALAR_TAGS = {'DW_TAG_base_type', 'DW_TAG_pointer_type', 'DW_TAG_reference_type',
               'DW_TAG_rvalue_reference_type', 'DW_TAG_ptr_to_member_type',
               'DW_TAG_enumeration_type', 'DW_TAG_subroutine_type'}
QUAL_TAGS = {'DW_TAG_typedef', 'DW_TAG_const_type', 'DW_TAG_volatile_type',
             'DW_TAG_restrict_type', 'DW_TAG_atomic_type', 'DW_TAG_immutable_type'}
AGG_TAGS = {'DW_TAG_structure_type', 'DW_TAG_class_type', 'DW_TAG_union_type'}


class Die:
    __slots__ = ('off', 'tag', 'attrs', 'children', 'parent')

    def __init__(self, off, tag, parent):
        self.off, self.tag, self.attrs, self.children, self.parent = off, tag, {}, [], parent


def strip_form(v):
    v = v.strip()
    m = re.match(r'^\((\w+)\)\s*(.*)$', v)
    if m:
        v = m.group(2)
    m = re.match(r'^\((?:indirect (?:line )?string, )?offset: 0x[0-9a-f]+\): (.*)$', v)
    if m:
        v = m.group(1)
    return v


def parse_int(v):
    v = strip_form(v)
    m = re.search(r'DW_OP_plus_uconst: (\d+)', v)
    if m:
        return int(m.group(1))
    m = re.match(r'^(-?0x[0-9a-f]+|-?\d+)\b', v)
    if not m:
        return None
    return int(m.group(1), 0)


def parse_dwarf(binary):
    out = subprocess.run(['readelf', '--debug-dump=info', '--wide', binary],
                         capture_output=True, text=True, errors='replace').stdout
    dies = {}
    stack = []  # stack[depth] = Die
    cur = None
    for line in out.splitlines():
        m = DIE_RE.match(line)
        if m:
            depth, off, abbrev, tag = int(m.group(1)), int(m.group(2), 16), int(m.group(3)), m.group(4)
            if abbrev == 0:
                cur = None
                continue
            del stack[depth:]
            parent = stack[depth - 1] if depth > 0 and len(stack) >= depth else None
            d = Die(off, tag, parent)
            if parent is not None:
                parent.children.append(d)
            dies[off] = d
            stack.append(d)
            cur = d
            continue
        if cur is None:
            continue
        m = ATTR_RE.match(line)
        if m:
            cur.attrs[m.group(1)] = m.group(2)
    return dies


class Dwarf:
    def __init__(self, binary):
        self.dies = parse_dwarf(binary)
        self.defs = {}  # qualified name -> struct/class Die (definition)
        for d in self.dies.values():
            if d.tag in ('DW_TAG_structure_type', 'DW_TAG_class_type') and \
                    'DW_AT_declaration' not in d.attrs and 'DW_AT_byte_size' in d.attrs:
                q = self.qname(d)
                if q and q not in self.defs:
                    self.defs[q] = d

    def name(self, d):
        v = d.attrs.get('DW_AT_name')
        if v is None and 'DW_AT_specification' in d.attrs:
            s = self.ref(d, 'DW_AT_specification')
            return self.name(s) if s else None
        return strip_form(v) if v is not None else None

    def qname(self, d):
        n = self.name(d)
        if n is None:
            return None
        parts = [n]
        p = d.parent
        if 'DW_AT_specification' in d.attrs:
            s = self.ref(d, 'DW_AT_specification')
            if s is not None:
                p = s.parent
        while p is not None and p.tag != 'DW_TAG_compile_unit':
            if p.tag == 'DW_TAG_namespace':
                parts.append(self.name(p) or '(anonymous namespace)')
            elif p.tag in AGG_TAGS:
                parts.append(self.name(p) or '<anon>')
            p = p.parent
        return '::'.join(reversed(parts))

    def ref(self, d, attr):
        v = d.attrs.get(attr)
        if v is None:
            return None
        m = REF_RE.search(v)
        return self.dies.get(int(m.group(1), 16)) if m else None

    def resolve(self, t):
        """Follow typedefs/cv; declarations to their definition."""
        seen = 0
        while t is not None and t.tag in QUAL_TAGS and seen < 64:
            t = self.ref(t, 'DW_AT_type')
            seen += 1
        if t is not None and t.tag in AGG_TAGS and 'DW_AT_declaration' in t.attrs:
            t = self.defs.get(self.qname(t), t)
        return t

    def size(self, t):
        t = self.resolve(t)
        if t is None:
            return 0
        if t.tag == 'DW_TAG_array_type':
            n = 1
            for c in t.children:
                if c.tag == 'DW_TAG_subrange_type':
                    if 'DW_AT_count' in c.attrs:
                        n *= parse_int(c.attrs['DW_AT_count']) or 0
                    elif 'DW_AT_upper_bound' in c.attrs:
                        ub = parse_int(c.attrs['DW_AT_upper_bound'])
                        n *= (ub + 1) if ub is not None else 0
                    else:
                        n *= 0
            return n * self.size(self.ref(t, 'DW_AT_type'))
        bs = t.attrs.get('DW_AT_byte_size')
        if bs is not None:
            return parse_int(bs) or 0
        if t.tag in ('DW_TAG_pointer_type', 'DW_TAG_reference_type', 'DW_TAG_rvalue_reference_type'):
            return 8
        return 0

    def is_scalar(self, t):
        t = self.resolve(t)
        return t is not None and t.tag in SCALAR_TAGS

    def class_layout(self, cls):
        """Top-level members of cls and of its (non-virtual) bases at absolute offsets:
        list of dict(off, size, end, owner, name, scalar, bitfield, vptr)."""
        out = []

        def walk(c, base, depth):
            if depth > 40:
                return
            for m in c.children:
                if m.tag == 'DW_TAG_inheritance':
                    if 'DW_AT_virtuality' in m.attrs:
                        continue
                    off = parse_int(m.attrs.get('DW_AT_data_member_location', '0'))
                    b = self.resolve(self.ref(m, 'DW_AT_type'))
                    if b is not None and off is not None:
                        walk(b, base + off, depth + 1)
                elif m.tag == 'DW_TAG_member':
                    if 'DW_AT_declaration' in m.attrs or 'DW_AT_external' in m.attrs:
                        continue
                    t = self.ref(m, 'DW_AT_type')
                    name = self.name(m) or '<anon>'
                    if 'DW_AT_data_bit_offset' in m.attrs or 'DW_AT_bit_size' in m.attrs:
                        bits = parse_int(m.attrs.get('DW_AT_bit_size', '0')) or 0
                        if 'DW_AT_data_bit_offset' in m.attrs:
                            boff = parse_int(m.attrs['DW_AT_data_bit_offset'])
                        else:  # DWARF 2-3 style
                            loc = parse_int(m.attrs.get('DW_AT_data_member_location', '0')) or 0
                            bsz = parse_int(m.attrs.get('DW_AT_byte_size', '0')) or self.size(t)
                            bo = parse_int(m.attrs.get('DW_AT_bit_offset', '0')) or 0
                            boff = loc * 8 + bsz * 8 - bo - bits
                        lo, hi = base + boff // 8, base + (boff + bits + 7) // 8
                        out.append(dict(off=lo, size=hi - lo, end=hi, owner=c, name=name, base=base,
                                        scalar=True, bitfield=True, vptr=False))
                        continue
                    off = parse_int(m.attrs.get('DW_AT_data_member_location', '0'))
                    if off is None:
                        continue
                    sz = self.size(t)
                    out.append(dict(off=base + off, size=sz, end=base + off + sz, owner=c, name=name, base=base,
                                    scalar=self.is_scalar(t), bitfield=False,
                                    vptr=name.startswith('_vptr')))
        walk(cls, 0, 0)
        return out

    def bases(self, cls):
        """Direct non-virtual bases: [(Die, offset)]."""
        r = []
        for m in cls.children:
            if m.tag == 'DW_TAG_inheritance' and 'DW_AT_virtuality' not in m.attrs:
                b = self.resolve(self.ref(m, 'DW_AT_type'))
                off = parse_int(m.attrs.get('DW_AT_data_member_location', '0'))
                if b is not None and off is not None:
                    r.append((b, off))
        return r


def last_component(q):
    """Last ::-component outside template brackets."""
    depth, start = 0, 0
    i = 0
    while i < len(q):
        ch = q[i]
        if ch in '<(':
            depth += 1
        elif ch in '>)':
            depth -= 1
        elif ch == ':' and depth == 0 and q[i:i + 2] == '::':
            start = i + 2
            i += 1
        i += 1
    return q[start:]


def norm(q):
    return re.sub(r'\s+', '', q)

# ----------------------------------------------------------------------------- export


FIELD_RE = re.compile(r'\bf0x([0-9a-f]+)_f?(\d+)\b')
CLASS_COMMENT_RE = re.compile(r'^/\* class (.*); (\d+|\?|-) bytes; (\d+) own fields \*/')


def read_classes_tsv(path):
    rows = []
    with open(path) as f:
        hdr = f.readline().rstrip('\n').split('\t')
        for line in f:
            v = line.rstrip('\n').split('\t')
            r = dict(zip(hdr, v))
            r['id'] = int(r['id'])
            r['base_list'] = [(int(a), int(b, 16)) for a, b in re.findall(r'(\d+)@0x([0-9a-f]+)', r.get('bases', '-'))]
            r['size_int'] = int(r['size']) if r.get('size', '-').isdigit() else None
            rows.append(r)
    return rows


def read_types_h(path):
    """tag -> dict(fields=set((off, bytes)), beyond=set(...))."""
    out = {}
    lines = open(path, errors='replace').read().split('\n')
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        m = re.match(r'^#define FD_FIELDS_(\w+)', line)
        if m:
            tag = m.group(1)
            ent = out.setdefault(tag, dict(fields=set(), beyond=set()))
            first = True
            while i < n:
                l = lines[i]
                body = l[len(m.group(0)):] if first else l
                first = False
                for o, b in FIELD_RE.findall(body):
                    ent['fields'].add((int(o, 16), int(b) // 8))
                if not l.rstrip().endswith('\\'):
                    break
                i += 1
            i += 1
            continue
        m = re.match(r'^struct (\w+) \{', line)
        if m and m.group(1) in out:
            tag = m.group(1)
            ent = out[tag]
            depth = 0
            beyond_depth = None
            while i < n:
                l = lines[i]
                if beyond_depth is None and '_beyond_size[' in l:
                    beyond_depth = depth
                if beyond_depth is not None and '_at_' not in l:
                    for o, b in FIELD_RE.findall(l):
                        f = (int(o, 16), int(b) // 8)
                        ent['fields'].add(f)
                        ent['beyond'].add(f)
                depth += l.count('{') - l.count('}')
                if beyond_depth is not None and depth <= beyond_depth:
                    beyond_depth = None
                if depth <= 0 and l.startswith('}') or (depth == 0 and l.rstrip().endswith(';')):
                    break
                i += 1
        i += 1
    return out

# ----------------------------------------------------------------------------- compare


def contained(a, b, m):
    return m['off'] <= a and b <= m['end'] and m['size'] > 0


def compare(binary, export):
    dw = Dwarf(binary)
    rows = read_classes_tsv(os.path.join(export, 'classes.tsv'))
    types = read_types_h(os.path.join(export, 'types.h'))
    by_id = {r['id']: r for r in rows}

    # name -> DWARF class
    by_norm = {norm(q): d for q, d in dw.defs.items()}
    by_last = defaultdict(list)
    for q, d in dw.defs.items():
        by_last[norm(last_component(q))].append(d)

    def find(name):
        d = by_norm.get(norm(name))
        if d is not None:
            return d
        c = by_last.get(norm(last_component(name)), [])
        return c[0] if len(c) == 1 else None

    # DWARF derivation: for class die X, list of (D, offset of X in D) for every class D below X
    derived = defaultdict(list)
    ancestors = defaultdict(set)  # die off -> set of ancestor die offs

    def all_bases(d, off, acc, depth=0):
        for b, bo in dw.bases(d):
            acc.append((b, off + bo))
            if depth < 40:
                all_bases(b, off + bo, acc, depth + 1)
    layouts = {}
    for q, d in dw.defs.items():
        acc = []
        all_bases(d, 0, acc)
        for b, bo in acc:
            bd = dw.defs.get(dw.qname(b), b)
            derived[bd.off].append((d, bo))
            ancestors[d.off].add(bd.off)

    def layout(d):
        if d.off not in layouts:
            layouts[d.off] = dw.class_layout(d)
        return layouts[d.off]

    def recovered_full(cid, base, acc, depth=0):
        r = by_id[cid]
        t = types.get(r['c_name'])
        if t:
            for o, w in t['fields']:
                acc.append((base + o, base + o + w))
        if depth < 40:
            for bid, bo in r['base_list']:
                if bid in by_id:
                    recovered_full(bid, base + bo, acc, depth + 1)
        return acc

    fd_by_name = {}
    for r in rows:
        fd_by_name.setdefault(norm(r['name']), r)
        fd_by_name.setdefault(norm(last_component(r['name'])), r)

    def in_owner(owner_die, rel, w):
        """Does fast-decomp's class for owner_die have own field (rel, w)?"""
        q = dw.qname(owner_die)
        r = fd_by_name.get(norm(q)) or fd_by_name.get(norm(last_component(q)))
        if r is None:
            return False
        t = types.get(r['c_name'])
        return bool(t) and (rel, w) in t['fields']

    results = []
    unmatched = []
    for r in rows:
        d = find(r['name'])
        if d is None:
            unmatched.append(r['name'])
            continue
        dsize = dw.size(d)
        lay = layout(d)
        anc = ancestors[d.off]
        own_members = [m for m in lay if m['owner'].off == d.off and not m['vptr']]
        t = types.get(r['c_name'], dict(fields=set(), beyond=set()))
        cnt = defaultdict(int)
        details = []
        for (o, w) in sorted(t['fields']):
            a, b = o, o + w
            cat = None
            note = ''
            hits = [m for m in lay if contained(a, b, m)]
            over = [m for m in lay if m['off'] < b and a < m['end'] and m['size'] > 0]
            if not hits and over and all(m['bitfield'] for m in over) and \
                    min(m['off'] for m in over) <= a and b <= max(m['end'] for m in over):
                hits = [over[0]]
            if hits:
                m = hits[0]
                shape = 'exact' if (m['scalar'] and not m['bitfield'] and m['off'] == a and m['end'] == b) else 'inside'
                if m['owner'].off == d.off:
                    cat = shape
                else:
                    cat = 'owner-base'
                    dup = in_owner(m['owner'], a - m['base'], w)
                    cnt['dup'] += dup
                    note = '%s %s::%s%s' % (shape, dw.qname(m['owner']), m['name'], ' (also in the base)' if dup else '')
            else:
                # attributed too high? look in derived classes
                found = []
                for D, k in derived[d.off]:
                    dl = layout(D)
                    A, B = a + k, b + k
                    dover = [m for m in dl if m['off'] < B and A < m['end'] and m['size'] > 0]
                    if not dover:
                        continue
                    if all(m['owner'].off != d.off and m['owner'].off not in anc for m in dover) and \
                            min(m['off'] for m in dover) <= A and B <= max(m['end'] for m in dover):
                        m = dover[0]
                        found.append((m, k, D, dover, A))
                if found:
                    cat = 'owner-derived'
                    tp = a < dsize
                    dup = any(in_owner(m['owner'], A - m['base'], w) for m, k, D, dover, A in found)
                    cnt['dup'] += dup
                    cnt['tailpad'] += tp
                    names = []
                    for m, k, D, dover, A in found:
                        n_ = '%s::%s' % (dw.qname(m['owner']), '+'.join(x['name'] for x in dover))
                        if k:
                            n_ += ' (+0x%x in %s)' % (k, dw.qname(D))
                        if n_ not in names:
                            names.append(n_)
                    note = ' | '.join(names) + (' [tail padding of %s]' % r['name'] if tp else '') + \
                        (' (also in the owner)' if dup else '')
                if cat is None:
                    if b > dsize:
                        sub = 'beyond'
                    elif not over:
                        sub = 'padding'
                    elif min(m['off'] for m in over) == a and max(m['end'] for m in over) == b:
                        sub = 'span'
                    else:
                        sub = 'straddle'
                    cat = 'wrong'
                    note = sub + (' ' + '+'.join(m['name'] for m in over) if over else '')
                    cnt['wrong-' + sub] += 1
            cnt[cat] += 1
            if b > dsize:
                cnt['beyond'] += 1
            if (o, w) in t['beyond']:
                cnt['lane'] += 1
            if cat not in ('exact', 'inside'):
                details.append('  f0x%x_%d: %s %s' % (o, w * 8, cat, note))
        full = recovered_full(r['id'], 0, [])
        missing = [m for m in own_members if not any(x < m['end'] and m['off'] < y for x, y in full)]
        # bases agreement
        fd_bases = sorted((by_id[b]['name'], o) for b, o in r['base_list'] if b in by_id)
        dw_bases = sorted((dw.qname(b), o) for b, o in dw.bases(d))
        fd_b = sorted((norm(last_component(n)), o) for n, o in fd_bases)
        dw_b = sorted((norm(last_component(n)), o) for n, o in dw_bases)
        results.append(dict(name=r['name'], dsize=dsize, fsize=r['size_int'], members=len(own_members),
                            fields=len(t['fields']), cnt=cnt, missing=missing, details=details,
                            bases_ok=(fd_b == dw_b), fd_bases=fd_bases, dw_bases=dw_bases))
    return results, unmatched


COLS = ['exact', 'inside', 'owner-base', 'owner-derived', 'wrong', 'beyond']


def table(title, results, unmatched, details):
    print('### %s\n' % title)
    print('| class | DWARF size | fd size | bases | members | own fields | exact | inside | owner-base | owner-derived | wrong | beyond size | missing |')
    print('|---|---|---|---|---|---|---|---|---|---|---|---|---|')
    tot = defaultdict(int)
    for r in results:
        c = r['cnt']
        print('| %s | %d | %s | %s | %d | %d | %s | %d |' % (
            r['name'], r['dsize'], r['fsize'] if r['fsize'] is not None else '-',
            'ok' if r['bases_ok'] else 'DIFF', r['members'], r['fields'],
            ' | '.join(str(c[k]) for k in COLS), len(r['missing'])))
        tot['classes'] += 1
        tot['members'] += r['members']
        tot['fields'] += r['fields']
        tot['missing'] += len(r['missing'])
        tot['size_ok'] += r['fsize'] == r['dsize']
        tot['bases_ok'] += r['bases_ok']
        for k, v in c.items():
            tot[k] += v
    print('| **total (%d classes)** | | %d size ok | %d ok | %d | %d | %s | %d |' % (
        tot['classes'], tot['size_ok'], tot['bases_ok'], tot['members'], tot['fields'],
        ' | '.join(str(tot[k]) for k in COLS), tot['missing']))
    w = ', '.join('%s %d' % (k[6:], tot[k]) for k in sorted(tot) if k.startswith('wrong-'))
    print('\nwrong by kind: %s; owner-derived inside the tail padding of the class: %d; '
          'wrong-owner fields also present in the true owner: %d; fields kept in a _beyond_size lane: %d'
          % (w or 'none', tot['tailpad'], tot['dup'], tot['lane']))
    if unmatched:
        print('classes not found in DWARF: %s' % ', '.join(unmatched))
    if details:
        for r in results:
            if r['details'] or r['missing'] or not r['bases_ok']:
                print('\n%s:' % r['name'])
                if not r['bases_ok']:
                    print('  bases: fd %s, DWARF %s' % (r['fd_bases'], r['dw_bases']))
                for l in r['details']:
                    print(l)
                if r['missing']:
                    print('  missing: ' + ', '.join('%s@0x%x' % (m['name'], m['off']) for m in r['missing']))
    print()
    return tot


def main(argv):
    details = '--details' in argv
    argv = [a for a in argv if a != '--details']
    if len(argv) < 2 or len(argv) % 2:
        print(__doc__, file=sys.stderr)
        return 2
    totals = []
    for i in range(0, len(argv), 2):
        b, e = argv[i], argv[i + 1]
        res, un = compare(b, e)
        totals.append((os.path.basename(b), table(os.path.basename(b), res, un, details)))
    if len(totals) > 1:
        print('### summary\n')
        print('| binary | classes | size ok | bases ok | own fields | exact | inside | owner-base | owner-derived | wrong | beyond size | members | missing |')
        print('|---|---|---|---|---|---|---|---|---|---|---|---|---|')
        g = defaultdict(int)
        for name, t in totals:
            print('| %s | %d | %d | %d | %d | %s | %d | %d |' % (
                name, t['classes'], t['size_ok'], t['bases_ok'], t['fields'],
                ' | '.join(str(t[k]) for k in COLS), t['members'], t['missing']))
            for k, v in t.items():
                g[k] += v
        print('| **all** | %d | %d | %d | %d | %s | %d | %d |' % (
            g['classes'], g['size_ok'], g['bases_ok'], g['fields'],
            ' | '.join(str(g[k]) for k in COLS), g['members'], g['missing']))
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
