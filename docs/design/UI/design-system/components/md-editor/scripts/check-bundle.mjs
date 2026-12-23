// Budget and freshness gate for bundle/md-editor.js (#13102 AC7).
//
// Why: the bundle is committed and served as-is, so nothing else notices a
// source edit without a rebuild, or a dependency that blows the size budget.
// What: the source digest is SHA-256 over each input file's path and bytes
// (src/**/*.js except tests, package.json, pnpm-lock.yaml, vite.config.js),
// in sorted order. `--stamp` (run by `pnpm build`) writes it to
// bundle/source-hash.txt; without it the script compares the digest with that
// file. Either way it measures gzip -9 of the bundle with node:zlib and fails
// over BUDGET. A digest, not a byte diff, because minified output is not
// byte-stable across toolchain patch versions.
// Exit: 0 fresh and in budget; 1 BUNDLE-STALE, STAMP-MISSING or OVER-BUDGET.
// Test: run by the CI job in .github/workflows/assistants-chat-prototype.yml.

import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

export const BUDGET = 200 * 1024;
const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const BUNDLE = join(ROOT, 'bundle', 'md-editor.js');
const STAMP = join(ROOT, 'bundle', 'source-hash.txt');

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((d) =>
    d.isDirectory() ? walk(join(dir, d.name)) : [join(dir, d.name)]);
}

export function sourceDigest(root = ROOT) {
  const files = [
    ...walk(join(root, 'src')).filter((f) => f.endsWith('.js') && !f.endsWith('.test.js')),
    ...['package.json', 'pnpm-lock.yaml', 'vite.config.js'].map((f) => join(root, f)),
  ].map((f) => relative(root, f).split('\\').join('/')).sort();
  const h = createHash('sha256');
  for (const f of files) h.update(f).update('\0').update(readFileSync(join(root, f))).update('\0');
  return { digest: h.digest('hex'), count: files.length };
}

const stamp = process.argv.includes('--stamp');
const fail = (code, msg) => { console.error(`md-editor bundle: ${code}: ${msg}`); process.exit(1); };
if (!existsSync(BUNDLE)) fail('BUNDLE-MISSING', 'bundle/md-editor.js does not exist; run `pnpm build`');
const bytes = readFileSync(BUNDLE);
const gz = gzipSync(bytes, { level: 9 }).length;
const { digest, count } = sourceDigest();
if (stamp) writeFileSync(STAMP, digest + '\n');
const recorded = existsSync(STAMP) ? readFileSync(STAMP, 'utf8').trim() : '';
if (!recorded) fail('STAMP-MISSING', 'bundle/source-hash.txt is missing or empty; run `pnpm build`');
if (recorded !== digest) fail('BUNDLE-STALE', `source digest ${digest} != stamped ${recorded}; run \`pnpm build\` and commit bundle/`);
if (gz > BUDGET) fail('OVER-BUDGET', `gzip ${gz} bytes > budget ${BUDGET}`);
console.log(`md-editor bundle: ${bytes.length} bytes, gzip -9 ${gz} bytes (budget ${BUDGET}); ${count} source files, digest ${digest.slice(0, 12)} fresh`);
