// Source guards for #13102: AC3 (no HTML sinks) and AC6 (Foundry tokens only).
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const PKG = join(dirname(fileURLToPath(import.meta.url)), '..');
const SOURCES = [
  ...readdirSync(join(PKG, 'src')).filter((f) => f.endsWith('.js') && !f.endsWith('.test.js')).map((f) => join('src', f)),
  'MdEditor.svelte',
];
const read = (rel) => readFileSync(join(PKG, rel), 'utf8');
const code = (text) => text.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '').replace(/<!--[\s\S]*?-->/g, '');

describe('source guards', () => {
  it('covers every source file', () => {
    expect(SOURCES).toEqual(expect.arrayContaining(['src/mdEditor.js', 'src/theme.js', 'src/fallback.js', 'MdEditor.svelte']));
  });

  it.each(SOURCES)('%s uses no innerHTML, outerHTML or insertAdjacentHTML', (rel) => {
    expect(read(rel)).not.toMatch(/innerHTML|outerHTML|insertAdjacentHTML|\{@html/);
  });

  it.each(SOURCES)('%s holds no colour literal', (rel) => {
    const src = code(read(rel));
    expect(src).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(src).not.toMatch(/\b(rgba?|hsla?)\(/);
  });

  it('the theme reads only --trusty-* custom properties, so data-theme=dark switches it', () => {
    const vars = [...code(read('src/theme.js')).matchAll(/var\((--[\w-]+)/g)].map((m) => m[1]);
    expect(vars.length).toBeGreaterThan(5);
    expect(vars.filter((v) => !v.startsWith('--trusty-'))).toEqual([]);
    const tokens = read('../../tokens.css');
    const dark = tokens.slice(tokens.indexOf("[data-theme='dark']"));
    for (const v of new Set(vars.filter((x) => x.includes('text') || x.includes('accent')))) {
      expect(dark, `${v} has a dark value`).toContain(`${v}:`);
    }
  });

  // #13102: the committed bundle must pass `check_content.py public-leaks`
  // with no baseline row. Applies the scanner's own HOSTNAME rule the way it
  // does: per line, case-folded, each match then tested against ALLOW.
  it('the bundle holds no HOSTNAME-shaped text', () => {
    const row = read('../../../../../../scripts/public_leak_patterns.txt')
      .split('\n').find((l) => l.startsWith('HOSTNAME\t')).split('\t');
    const flags = row[1] === 'i' ? 'i' : '';
    const match = new RegExp(row[2], `g${flags}`);
    const allow = row[3] ? new RegExp(`^(?:${row[3]})$`, flags) : null;
    const hits = read('bundle/md-editor.js').split('\n').flatMap((line) =>
      [...line.matchAll(match)].map((m) => m[0]).filter((m) => !allow || !allow.test(m)));
    expect(hits).toEqual([]);
  });
});
