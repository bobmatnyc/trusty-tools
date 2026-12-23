// TeX math: the Markdown syntax (mathSyntax) and the MathML renderer (renderMath).
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { GFM, parser } from '@lezer/markdown';
import { mathSyntax, renderMath, stripDelimiters } from './math.js';

const MATHML = 'http://www.w3.org/1998/Math/MathML';
const p = parser.configure([GFM, mathSyntax]);

/** Every node name with its source text, in document order. */
function nodes(src) {
  const out = [];
  p.parse(src).iterate({ enter: (n) => { out.push([n.name, src.slice(n.from, n.to)]); } });
  return out;
}
const named = (src, name) => nodes(src).filter(([n]) => n === name).map(([, t]) => t);
const MATH = ['InlineMath', 'DisplayMath', 'BlockMath'];
const anyMath = (src) => nodes(src).filter(([n]) => MATH.includes(n));

describe('mathSyntax', () => {
  it('finds $...$ and \\(...\\) inline', () => {
    expect(named('Area $\\pi r^2$ and \\(e^x\\).', 'InlineMath')).toEqual(['$\\pi r^2$', '\\(e^x\\)']);
  });

  it('finds $$...$$ and \\[...\\] display math inside a paragraph', () => {
    expect(named('so $$a+b$$ and \\[c\\] here', 'DisplayMath')).toEqual(['$$a+b$$', '\\[c\\]']);
  });

  it('finds a top-level $$ block across lines, blank lines and list-like lines included', () => {
    const src = 'Before.\n\n$$\n\\begin{aligned}\n- a &= b \\\\\n\n c &= d\n\\end{aligned}\n$$\n\nAfter.\n';
    expect(named(src, 'BlockMath')).toEqual(['$$\n\\begin{aligned}\n- a &= b \\\\\n\n c &= d\n\\end{aligned}\n$$']);
    expect(named(src, 'BulletList')).toEqual([]);
    expect(named('\\[\nx\n\\]\n', 'BlockMath')).toEqual(['\\[\nx\n\\]']);
    expect(named('$$x^2$$\n', 'BlockMath')).toEqual(['$$x^2$$']);
  });

  it('never reads an escaped dollar, a currency amount or a code span or fence as math', () => {
    expect(anyMath('Price \\$5 and \\$6.')).toEqual([]);
    expect(anyMath('From $5 to $10 a day.')).toEqual([]);
    expect(anyMath('Run `echo $HOME $PATH` now.')).toEqual([]);
    expect(anyMath('```sh\necho $a $b\n$$\nx\n$$\n```\n')).toEqual([]);
    expect(anyMath('    $$\n    x\n    $$\n')).toEqual([]);
    expect(named('Price \\$5.', 'Escape')).toEqual(['\\$']);
  });
});

describe('renderMath', () => {
  afterEach(() => vi.restoreAllMocks());

  it('renders inline TeX as a MathML <math> element', () => {
    const el = renderMath(document, '$x^2$');
    expect(el.tagName).toBe('SPAN');
    expect(el.className).toBe('md-math');
    const math = el.firstElementChild;
    expect(math.namespaceURI).toBe(MATHML);
    expect(math.localName).toBe('math');
    expect(math.getAttribute('display')).not.toBe('block');
    expect(el.querySelector('msup')).not.toBeNull();
    expect(el.textContent).not.toContain('$');
  });

  it('renders block TeX with display="block" in a div', () => {
    const el = renderMath(document, '$$\n\\frac{a}{b}\n$$', { display: true });
    expect(el.tagName).toBe('DIV');
    expect(el.classList.contains('md-math-block')).toBe(true);
    expect(el.firstElementChild.getAttribute('display')).toBe('block');
    expect(el.querySelector('mfrac')).not.toBeNull();
  });

  it('shows invalid TeX as its source with the error class, and never throws', () => {
    for (const raw of ['$\\frac{a$', '$\\notacommand$', '$$\nx\n', '$ $', '\\(\\)']) {
      const el = renderMath(document, raw, { display: raw.startsWith('$$') });
      expect(el.classList.contains('md-math-error'), raw).toBe(true);
      expect(el.textContent, raw).toBe(raw);
      expect(el.title, raw).toMatch(/^TeX error: /);
      expect(el.querySelector('math'), raw).toBeNull();
    }
  });

  it('makes no link, image or class from \\href, \\includegraphics or \\class', () => {
    for (const raw of ['$\\href{javascript:alert(1)}{x}$', '$\\includegraphics{http://example.com/a.png}$', '$\\class{evil}{x}$']) {
      const el = renderMath(document, raw);
      expect(el.querySelector('a, img, [href], [src]'), raw).toBeNull();
      expect(el.querySelector('.evil'), raw).toBeNull();
    }
  });

  it('builds DOM without innerHTML, outerHTML, insertAdjacentHTML or DOMParser', () => {
    const inner = vi.spyOn(Element.prototype, 'innerHTML', 'set');
    const outer = vi.spyOn(Element.prototype, 'outerHTML', 'set');
    const adj = vi.spyOn(Element.prototype, 'insertAdjacentHTML');
    const dom = vi.spyOn(DOMParser.prototype, 'parseFromString');
    const frag = vi.spyOn(Range.prototype, 'createContextualFragment');
    renderMath(document, '$\\sum_{i=0}^n \\sqrt{x_i} <b>bold</b>$');
    renderMath(document, '$$\\begin{matrix} a & b \\\\ c & d \\end{matrix}$$', { display: true });
    renderMath(document, '$\\frac{$');
    for (const spy of [inner, outer, adj, dom, frag]) expect(spy).not.toHaveBeenCalled();
    expect(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'math.js'), 'utf8')).not.toMatch(/innerHTML|outerHTML|insertAdjacentHTML|DOMParser/);
  });

  it('strips each delimiter pair and flags a missing close', () => {
    expect(stripDelimiters('$a$')).toEqual({ tex: 'a', closed: true });
    expect(stripDelimiters('$$\na\n$$')).toEqual({ tex: '\na\n', closed: true });
    expect(stripDelimiters('\\[a\\]')).toEqual({ tex: 'a', closed: true });
    expect(stripDelimiters('\\(a\\)')).toEqual({ tex: 'a', closed: true });
    expect(stripDelimiters('$$\na')).toEqual({ tex: '\na', closed: false });
  });
});
