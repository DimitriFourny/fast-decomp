#!/usr/bin/env python3
"""Reports the samples of scripts/sampler/sampler.c (docs/internals/PERF.md).

usage: report.py BINARY SAMPLES [--top N] [--line] [--within FUNC] [--children FUNC] [--callers FUNC]

Each sample is a stack: the leaf address (or `lib` and the caller of a library function), then
the return addresses. Addresses are symbolised with `addr2line -f -i -C` (inlined frames
included), so BINARY must be the executable that ran, with line tables (the release profile
has them). Prints, as a share of all samples:

- self: the innermost (inlined) function at the leaf, or its source line with --line;
- leaf: the outermost real function at the leaf (where the time is, as a non-inlined function);
- inclusive: every function anywhere on the stack.

--within FUNC keeps the samples whose stack has a function whose name contains FUNC;
--children FUNC adds, for those, the function called directly from its outermost occurrence;
--callers FUNC the function its outermost occurrence was called from (inlined frames count).
"""
import argparse
import collections
import re
import subprocess

parser = argparse.ArgumentParser()
parser.add_argument('binary')
parser.add_argument('samples')
parser.add_argument('--top', type=int, default=30)
parser.add_argument('--line', action='store_true')
parser.add_argument('--within')
parser.add_argument('--children')
parser.add_argument('--callers')
args = parser.parse_args()

stacks = collections.Counter()
for line in open(args.samples):
    fields = line.split()
    if fields and fields[0].startswith('r') and fields[0][1:].isdigit():
        fields = fields[1:]  # SAMPLER_ROUNDS prefix
    if fields:
        stacks[tuple(fields)] += 1

addresses = sorted({a for s in stacks for a in s if a != 'lib'})
out = subprocess.run(['addr2line', '-e', args.binary, '-f', '-i', '-C', '-a'],
                     input='\n'.join('0x' + a for a in addresses), capture_output=True, text=True).stdout.splitlines()

short_cache = {}


def short(name):
    """`<A as B>::f` → `A::f`, `<A>::f` → `A::f`, without generic arguments and argument lists."""
    if name not in short_cache:
        s = re.sub(r'<([^<>]*?) as [^<>]*>', r'\1', name)
        for _ in range(4):
            s = re.sub(r'<([^<>]*)>::', r'\1::', s)
        for _ in range(4):
            s = re.sub(r'<[^<>]*>', '', s)
        short_cache[name] = re.sub(r'\(.*\)$', '', s)
    return short_cache[name]


chains = {}  # address -> [(function, source line)], innermost first
current = None
i = 0
while i < len(out):
    if re.fullmatch(r'0x[0-9a-f]+', out[i]):
        current = format(int(out[i], 16), 'x')
        chains[current] = []
        i += 1
    else:
        chains[current].append((short(out[i]), out[i + 1].split(' (')[0] if i + 1 < len(out) else ''))
        i += 2

LIB = [('(library)', '(library)')]


def frames(stack):
    names = []
    for a in stack:
        names.extend(f for f, _ in (LIB if a == 'lib' else chains.get(a, [('?', '?')])))
    return names


total = sum(stacks.values())
own, leaf, inclusive, children, callers = (collections.Counter() for _ in range(5))
kept = 0
for stack, n in stacks.items():
    names = frames(stack)
    if args.within and not any(args.within in f for f in names):
        continue
    kept += n
    first = LIB if stack[0] == 'lib' else chains.get(stack[0], [('?', '?')])
    own[first[0][1] if args.line else first[0][0]] += n
    leaf[first[-1][0]] += n
    for f in set(names):
        inclusive[f] += n
    if args.children:
        hits = [k for k, f in enumerate(names) if args.children in f]
        if hits:
            k = hits[-1]
            while k > 0 and args.children in names[k - 1]:
                k -= 1
            children[names[k - 1] if k > 0 else '(itself)'] += n
    if args.callers:
        hits = [k for k, f in enumerate(names) if args.callers in f]
        if hits:
            k = hits[-1]
            callers[names[k + 1] if k + 1 < len(names) else '(none)'] += n

print(f'{total} samples' + (f', {kept} within {args.within}' if args.within else ''))
sections = [('self', own), ('leaf function', leaf), ('inclusive', inclusive)]
if args.children:
    sections.insert(0, (f'called from {args.children}', children))
if args.callers:
    sections.insert(0, (f'callers of {args.callers}', callers))
for title, counter in sections:
    print(f'--- {title}')
    for name, n in counter.most_common(args.top):
        print(f'{100 * n / total:6.2f}% {n:7} {name}')
