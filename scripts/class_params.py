#!/usr/bin/env python3
"""Parameter classes of a directory export against the demangled symbols' signatures.

usage: class_params.py EXPORT_DIR [--show N]

For every function whose demangled name lists its parameters (an unstripped C++ ELF: node),
each parameter declared a pointer or reference to a class of the class model (`classes.tsv`)
is compared with the class the text's signature prints for it (`struct X *aN`): equal, a class
derived from the declared one (what flows is more derived), a base of it, unrelated, or none.
Derivation is the class model's (`bases` of classes.tsv). A method's `this` is skipped (its
class is the model's roles, not the flow). Only parameters in the integer argument registers
are compared (System V: the first six), by position.
"""
import os
import re
import sys
from collections import Counter


def split_params(s):
    """Top-level comma split of a parameter list."""
    out, depth, cur = [], 0, ''
    for ch in s:
        if ch in '<([':
            depth += 1
        elif ch in '>)]':
            depth -= 1
        if ch == ',' and depth == 0:
            out.append(cur.strip())
            cur = ''
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    return out


def signature_parts(demangled):
    """(qualified name, parameter list) of a demangled function name, or None."""
    d = demangled.strip()
    # Trailing qualifiers: ` const`, `&`, `&&`.
    d = re.sub(r'\s*(const|volatile|&&|&)\s*$', '', d)
    if not d.endswith(')'):
        return None
    depth = 0
    for i in range(len(d) - 1, -1, -1):
        if d[i] == ')':
            depth += 1
        elif d[i] == '(':
            depth -= 1
            if depth == 0:
                return d[:i], split_params(d[i + 1:-1])
    return None


def pointee(param):
    """The class a parameter type points or refers to (`v8::Isolate*`, `Foo const&`)."""
    p = param.replace('const', ' ').replace('volatile', ' ').strip()
    m = re.fullmatch(r'([A-Za-z_][\w:<>, ]*?)\s*[*&]', p)
    if not m or '*' in m.group(1) or '&' in m.group(1):
        return None
    return m.group(1).strip()


def main():
    export = sys.argv[1]
    show = int(sys.argv[sys.argv.index('--show') + 1]) if '--show' in sys.argv else 0
    classes = {}  # name -> id
    c_name = {}  # c_name -> id
    bases = {}
    with open(os.path.join(export, 'classes.tsv')) as f:
        header = f.readline().rstrip('\n').split('\t')
        col = {h: i for i, h in enumerate(header)}
        for line in f:
            r = line.rstrip('\n').split('\t')
            cid = int(r[col['id']])
            classes.setdefault(r[col['name']], cid)
            c_name[r[col['c_name']]] = cid
            bases[cid] = [int(b.split('@')[0].replace('virtual ', '')) for b in re.findall(r'(?:virtual )?\d+@', r[col['bases']])]

    def derives(d, b, depth=0):
        return d == b or depth < 32 and any(derives(x, b, depth + 1) for x in bases.get(d, []))

    # The functions in vtable slots (virtual methods): reported apart.
    virtual = set()
    path = os.path.join(export, 'methods.tsv')
    if os.path.exists(path):
        with open(path) as f:
            header = f.readline().rstrip('\n').split('\t')
            col = {h: i for i, h in enumerate(header)}
            for line in f:
                r = line.rstrip('\n').split('\t')
                if r[col['function']] != '-':
                    virtual.add(int(r[col['function']], 16))
    counts = Counter()
    examples = {}
    with open(os.path.join(export, 'index.tsv')) as f:
        header = f.readline().rstrip('\n').split('\t')
        col = {h: i for i, h in enumerate(header)}
        for line in f:
            r = line.rstrip('\n').split('\t')
            # A thunk receives an adjusted `this`; its signature is its target's.
            if 'thunk to ' in r[col['demangled']]:
                continue
            parts = signature_parts(r[col['demangled']])
            if not parts:
                continue
            qname, params = parts
            owner = qname.rsplit('::', 1)[0] if '::' in qname else None
            method = owner in classes
            path = os.path.join(export, r[col['file']])
            try:
                text = open(path, errors='replace').read()
            except OSError:
                continue
            lines = text.split('\n')
            try:
                at = lines.index('{')
            except ValueError:
                continue
            sig = lines[at - 1]
            inside = sig[sig.find('(') + 1:sig.rfind(')')]
            printed = [] if inside.strip() in ('', 'void') else [p.strip() for p in inside.split(', ')]
            shift = 1 if method else 0
            group = 'virtual' if int(r[col['address']], 16) in virtual else 'other'
            for i, p in enumerate(params):
                k = i + shift
                if k >= 6 or k >= len(printed):
                    break
                declared = pointee(p)
                if declared not in classes:
                    continue
                # `this` (and a parameter the roles name so) is the class model's, not the flow's.
                if printed[k].endswith('*this'):
                    continue
                m = re.match(r'struct (\w+) \*', printed[k])
                ours = c_name.get(m.group(1)) if m else None
                d = classes[declared]
                if ours is None:
                    v = 'none'
                elif ours == d:
                    v = 'equal'
                elif derives(ours, d):
                    v = 'derived'
                elif derives(d, ours):
                    v = 'base'
                else:
                    v = 'unrelated'
                counts[v] += 1
                counts[(group, v)] += 1
                examples.setdefault(v, []).append((r[col['demangled']], i, printed[k]))
    verdicts = ('equal', 'derived', 'base', 'unrelated', 'none')
    total = sum(counts[v] for v in verdicts)
    typed = total - counts['none']
    print(f'parameters declared as class pointers: {total}; typed: {typed}')
    for v in verdicts:
        print(f'  {v}: {counts[v]} (virtual methods {counts[("virtual", v)]}, others {counts[("other", v)]})')
    for v in ('unrelated', 'base', 'derived'):
        for e in examples.get(v, [])[:show]:
            print(f'  {v}: {e[0]} [param {e[1]}] -> {e[2]}')


if __name__ == '__main__':
    main()
