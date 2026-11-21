// Extracts open-decomp's library knowledge into fd-libdata's text format.
//
//   bun crates/fd-libdata/tools/extract-open-decomp.ts /path/to/open-decomp crates/fd-libdata/data/open-decomp
//
// Reads (never writes) the open-decomp checkout: the generated prototype tables
// (`generated/data/*.ts`), the per-ABI record layouts and constant values
// (`generated/types/*.ts`), the curated catalog (`catalog.ts`: only entries the generated
// table of the same family lacks), the constant sets (`constants.ts`), the ABI typedef
// columns (`spec.ts`) and the FP-environment writer names (`service/analysis/calls.ts`).
// The table bodies are open-decomp's encoding with one mechanical change: named pointer
// typedefs `&Name;` / `&Name=T` become general typedefs `#Name;` / `#Name=*T`.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const [, , rootArgument, outArgument] = process.argv;
if (!rootArgument || !outArgument) {
  console.error('usage: extract-open-decomp.ts <open-decomp checkout> <output directory>');
  process.exit(2);
}
const ROOT = resolve(rootArgument);
const OUT = resolve(outArgument);
const CONTRACTS = join(ROOT, 'src/metadata/library-contracts');
const commit = execFileSync('git', ['-C', ROOT, 'rev-parse', '--short=12', 'HEAD'], {
  encoding: 'utf8',
}).trim();
mkdirSync(OUT, { recursive: true });

const ALL = 'darwin-arm64,sysv-amd64,win64';
/** open-decomp library kind -> [family, ABIs it is declared for, library-identity rule].
 * open-decomp serves its macOS-SDK-derived `c` and `posix` tables to every ABI. Here they
 * apply to Darwin only: glibc and the Windows CRT have tables generated from their own headers
 * (tools/gen-prototypes.py), and the macOS declarations differ from those in places
 * (`strerror_r` returns `char *` in glibc). */
const FAMILIES: Record<string, readonly [string, string, string]> = {
  c: ['c', 'darwin-arm64', 'libc'],
  posix: ['posix', 'darwin-arm64', 'libc'],
  darwin: ['darwin', 'darwin-arm64', 'libc'],
  glibc: ['glibc', 'sysv-amd64', 'libc'],
  cxx: ['cxx', ALL, 'cxx'],
  objc: ['objc', 'darwin-arm64', 'objc'],
  corefoundation: ['corefoundation', 'darwin-arm64', 'corefoundation'],
  'swift-core': ['swift-core', 'darwin-arm64', 'swift-core'],
  'swift-concurrency': ['swift-concurrency', 'darwin-arm64', 'swift-concurrency'],
  'windows-crt': ['crt', 'win64', 'libc'],
  'windows-kernel': ['kernel32', 'win64', 'dll'],
  'windows-user': ['user32', 'win64', 'dll'],
  'windows-advapi': ['advapi32', 'win64', 'dll'],
  'windows-winsock': ['ws2_32', 'win64', 'dll'],
  'windows-shell': ['shell32', 'win64', 'dll'],
};
const familyLine = (kind: string): string => `!family ${FAMILIES[kind]!.join(' ')}`;
const write = (name: string, lines: readonly string[]): void => {
  writeFileSync(join(OUT, name), lines.join('\n') + '\n');
  console.log(`${name}: ${lines.length} lines`);
};
const headerList = (headers: readonly string[]): string => {
  if (headers.some((header) => /\s/.test(header))) throw new Error('header path with a space');
  return `!headers ${headers.join(' ')}`;
};
const origin = (path: string): string => `!origin open-decomp ${commit} ${path}`;

/** `&Name;` -> `#Name;` in type codes; a `&Name=T` line -> `#Name=*T`. */
const typedefSigil = (line: string): string =>
  (line.startsWith('&') ? line.replace(/^&([^=]+)=/, '#$1=*') : line).replace(
    /&([^;|=,:]+);/g,
    '#$1;',
  );

/* ------------------------------------------------------------ prototypes */

const generated = new Map<string, Set<string>>();
for (const kind of Object.keys(FAMILIES)) {
  const path = `src/metadata/library-contracts/generated/data/${kind}.ts`;
  let module: { provenance: string; headers: readonly string[]; data: string };
  try {
    module = await import(join(ROOT, path));
  } catch {
    continue; // objc and swift have no generated table
  }
  const body = module.data.split('\n').filter(Boolean).map(typedefSigil);
  generated.set(
    kind,
    new Set(body.filter((line) => !/^[#=]/.test(line)).map((line) => line.split('|')[0]!)),
  );
  write(`${FAMILIES[kind]![0]}.txt`, [
    '!fd-libdata 1',
    `!provenance ${module.provenance}`,
    origin(path),
    headerList(module.headers),
    // Typedef definitions precede the first section.
    ...body.filter((line) => line.startsWith('#')),
    familyLine(kind),
    ...body.filter((line) => !line.startsWith('#')),
  ]);
  // The `c` table also holds open-decomp's hand-declared runtime-support symbols "present in
  // both glibc and Darwin libSystem" (`__cxa_atexit`...): glibc keeps those.
  const extras = module.headers.indexOf('c-extras.h');
  if (kind === 'c' && extras >= 0)
    write('c-extras.txt', [
      '!fd-libdata 1',
      '!provenance scripts/library-prototypes/c-extras.h (libc runtime support)',
      origin(path),
      '!headers c-extras.h',
      '!family glibc sysv-amd64 libc',
      ...body
        .filter((line) => line.endsWith(`|${extras.toString(36)}`))
        .map((line) => line.replace(/\|[^|]*$/, '|0')),
    ]);
}

/* -------------------------------------------------------- curated catalog */

const { catalog } = await import(join(CONTRACTS, 'catalog.ts'));
const { SCALAR_CODES, ABI_TYPEDEFS } = await import(join(CONTRACTS, 'spec.ts'));
const codeOf = new Map<string, string>(
  Object.entries(SCALAR_CODES as Record<string, string>).map(([code, name]) => [name, code]),
);
function encode(spec: any): string {
  if (typeof spec === 'string') {
    if (Object.hasOwn(ABI_TYPEDEFS, spec)) return `$${spec};`;
    const code = codeOf.get(spec);
    if (!code) throw new Error(`no code for ${spec}`);
    return code;
  }
  if (spec.kind === 'pointer') return `${spec.const ? '^' : '*'}${encode(spec.to)}`;
  if (spec.kind === 'opaque' && spec.spelled !== false) return `@${spec.name};`;
  throw new Error(`curated type not representable: ${JSON.stringify(spec)}`);
}
{
  const sources: string[] = [];
  const sections = new Map<string, string[]>();
  for (const [name, entry] of Object.entries(catalog as Record<string, any>)) {
    if (generated.get(entry.library)?.has(name)) continue;
    let header = sources.indexOf(entry.source);
    if (header < 0) header = sources.push(entry.source) - 1;
    const rule = entry.variadic_rule;
    const ruleFlag =
      rule?.kind === 'format'
        ? `f${rule.argument}`
        : rule?.kind === 'scanf_format'
          ? `s${rule.argument}`
          : rule?.kind === 'open_flags'
            ? `o${rule.argument}`
            : '';
    const flags =
      (entry.noreturn ? 'n' : '') +
      (entry.variadic ? 'v' : '') +
      ruleFlag +
      (entry.allocates ?? []).map((index: number) => `a${index}`).join('') +
      // open-decomp keeps Swift runtime declarations without a C calling convention.
      (entry.library.startsWith('swift-') ? 'S' : '');
    const parameters = entry.parameters
      .map(([parameter, type]: [string, unknown]) => `${parameter}:${encode(type)}`)
      .join(',');
    const row = `${name}|${encode(entry.returns)}|${parameters}|${flags}|${header.toString(36)}`;
    const rows = sections.get(entry.library) ?? [];
    rows.push(row);
    sections.set(entry.library, rows);
  }
  const lines = [
    '!fd-libdata 1',
    '!provenance open-decomp curated catalog (entries its generated tables lack); the header of a row is its cited source',
    origin('src/metadata/library-contracts/catalog.ts'),
    headerList(sources),
  ];
  for (const kind of Object.keys(FAMILIES)) {
    const rows = sections.get(kind);
    if (!rows) continue;
    const name = (row: string): string => row.slice(0, row.indexOf('|'));
    rows.sort((a, b) => (name(a) < name(b) ? -1 : name(a) > name(b) ? 1 : 0));
    lines.push(familyLine(kind), ...rows);
  }
  write('curated.txt', lines);
}

/* ------------------------------------------------- records and constants */

for (const [abi, ours] of [
  ['sysv-amd64', 'sysv-amd64'],
  ['darwin-arm64', 'darwin-arm64'],
  ['windows-x64', 'win64'],
] as const) {
  const path = `src/metadata/library-contracts/generated/types/${abi}.ts`;
  const module: {
    provenance: string;
    headers: readonly string[];
    records: string;
    constants: string;
  } = await import(join(ROOT, path));
  write(`types-${ours}.txt`, [
    '!fd-libdata 1',
    `!provenance ${module.provenance}`,
    origin(path),
    headerList(module.headers),
    `!records ${ours}`,
    ...module.records.split('\n').filter(Boolean),
    `!constants ${ours}`,
    ...module.constants.split('\n').filter(Boolean),
  ]);
}

/* ------------------------------------------- constant sets, ABI typedefs */

{
  const { CONSTANT_SETS, CONSTANT_ARGUMENTS } = await import(join(CONTRACTS, 'constants.ts'));
  const lines = [
    '!fd-libdata 1',
    '!provenance open-decomp curated constant sets; values are in the per-ABI types tables',
    origin('src/metadata/library-contracts/constants.ts'),
    '!constant-sets',
  ];
  for (const [name, set] of Object.entries(CONSTANT_SETS as Record<string, any>)) {
    const fields = (set.fields ?? [])
      .map((field: any) => `${field.mask}:${field.names.join(',')}`)
      .join(';');
    lines.push(`${name}|${set.kind}|${set.names.join(',')}|${fields}`);
  }
  lines.push('!constant-args');
  for (const [name, args] of Object.entries(CONSTANT_ARGUMENTS as Record<string, any>))
    lines.push(
      `${name}|${Object.entries(args)
        .map(([index, set]) => `${index}:${set}`)
        .join(',')}`,
    );
  write('constants.txt', lines);
}
{
  const lines = [
    '!fd-libdata 1',
    '!provenance open-decomp ABI_TYPEDEFS: scalar behind a typedef whose width or signedness differs between the ABIs',
    origin('src/metadata/library-contracts/spec.ts'),
    '!abi-typedefs darwin-arm64,sysv-amd64,win64',
  ];
  for (const [name, columns] of Object.entries(ABI_TYPEDEFS as Record<string, string[]>))
    lines.push(`${name}|${columns.map((scalar) => codeOf.get(scalar)!).join('|')}`);
  write('abi-typedefs.txt', lines);
}
{
  const path = 'src/service/analysis/calls.ts';
  const source = readFileSync(join(ROOT, path), 'utf8');
  const block = /const ENVIRONMENT_WRITERS[^=]*= new Set\(\[([^\]]*)\]\)/.exec(source);
  if (!block) throw new Error('ENVIRONMENT_WRITERS not found');
  const names = [...block[1]!.matchAll(/'([^']+)'/g)].map((match) => match[1]!);
  write('fp-env-writers.txt', [
    '!fd-libdata 1',
    '!provenance open-decomp ENVIRONMENT_WRITERS: C names of library functions that change the FP control state (fenv.h, MSVC CRT, BSD fpset*)',
    origin(path),
    '!names fp-env-writers',
    ...names,
  ]);
}
