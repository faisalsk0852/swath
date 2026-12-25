// The licences of everything that is inside the programs, for whoever gets them: node tools/licences.mjs <file> [target]
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

const [out, target = 'x86_64-pc-windows-gnu'] = process.argv.slice(2);
const run = (program, ...args) => execFileSync(program, args, { encoding: 'utf8', maxBuffer: 1 << 28 });
const all = JSON.parse(run('cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', target));
const packages = new Map(all.packages.map((p) => [p.id, p]));
const nodes = new Map(all.resolve.nodes.map((n) => [n.id, n]));

// What ends up in the programs: not what only tests or build scripts use.
const seen = new Set();
const walk = (id) => {
  if (seen.has(id)) return;
  seen.add(id);
  for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k) => k.kind === null)) walk(d.pkg);
};
all.packages.filter((p) => ['swath', 'swath-link'].includes(p.name) && p.source === null).forEach((p) => walk(p.id));

const texts = new Map();
const add = (who, folder) => {
  let found = 0;
  for (const e of readdirSync(folder, { recursive: true, withFileTypes: true })) {
    if (!e.isFile() || !/^(licen[cs]e|copying|copyright|notice|unlicense|ofl|ufl|hack-regular\.txt)/i.test(e.name) || /\.(rs|html|json|toml)$/i.test(e.name)) continue;
    const text = readFileSync(join(e.parentPath, e.name), 'utf8').replace(/\r\n?/g, '\n').trim();
    texts.set(text, [...(texts.get(text) ?? []), who]);
    found += 1;
  }
  return found;
};
const bare = [];
for (const p of [...seen].map((id) => packages.get(id)).filter((p) => p.source !== null).sort((a, b) => a.name.localeCompare(b.name))) {
  const who = `${p.name} ${p.version} (${p.license ?? 'see its text'})`;
  if (add(who, dirname(p.manifest_path)) === 0) bare.push(`${who}  ${p.repository ?? ''}`);
}
add("Rust's own libraries", join(run('rustc', '--print', 'sysroot').trim(), 'share/doc/rust'));

const line = '='.repeat(80);
const parts = [
  'Swath is free software under the MIT License: https://github.com/faisalsk0852/swath\n\nIt contains work of other people. Thank you! These are their names and licences.',
  ...[...texts].map(([text, who]) => `${[...new Set(who)].join('\n')}\n\n${text}`),
  `These come without a text of their own, under the licence in brackets:\n\n${bare.join('\n')}`,
];
writeFileSync(out, `${parts.join(`\n\n${line}\n\n`)}\n`.replace(/\n/g, '\r\n'));
console.log(`${seen.size} parts, ${texts.size} texts, ${bare.length} without one`);
