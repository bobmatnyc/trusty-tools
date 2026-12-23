// TeX math for the rendered read view: syntax and MathML rendering.
//
// Why: documents carry LaTeX math, and the read view showed it as raw
// `$...$` text. Every surface that renders Markdown should share one math
// renderer, so this module holds both the Markdown syntax and the renderer.
// What: `mathSyntax` is a @lezer/markdown extension. Inline: `$...$` and
// `\(...\)` become InlineMath; `$$...$$` and `\[...\]` inside a paragraph
// become DisplayMath. Block: a top-level line that is `$$` or `\[` alone
// (or a one-line `$$...$$` / `\[...\]`) starts BlockMath, which runs to the
// line that ends with the closing delimiter. Code spans and fences are
// parsed first, and `\$` stays an Escape, so neither is ever math.
// `renderMath` turns one delimited source into MathML DOM with temml, which
// builds nodes with createElementNS and createTextNode; no HTML string is
// parsed. Invalid TeX shows its source text with the `md-math-error` class.
// No TeX engine, no fonts, no `.tex` typesetting.
// Test: `math.test.js`; integration in `render.test.js` "math".

import temml from 'temml';

const DOLLAR = 36, BACKSLASH = 92, PAREN = 40, BRACKET = 91;
const isSpace = (c) => c === 32 || c === 9 || c === 10 || c === 13;
const isDigit = (c) => c >= 48 && c <= 57;

/** End of `$...$` opened at `pos` (single dollar), or -1. Pandoc's rules. */
function closeDollar(cx, pos) {
  const start = pos + 1;
  if (start >= cx.end || isSpace(cx.char(start))) return -1;
  for (let i = start; i < cx.end; i++) {
    const c = cx.char(i);
    if (c === BACKSLASH) { i++; continue; } // `\$` inside math is TeX's own dollar
    if (c === DOLLAR && !isSpace(cx.char(i - 1)) && !isDigit(cx.char(i + 1))) return i + 1;
  }
  return -1;
}

/** End of `$$...$$` opened at `pos`, or -1. */
function closeDoubleDollar(cx, pos) {
  for (let i = pos + 2; i < cx.end - 1; i++) {
    const c = cx.char(i);
    if (c === BACKSLASH) { i++; continue; }
    if (c === DOLLAR && cx.char(i + 1) === DOLLAR) return i > pos + 2 ? i + 2 : -1;
  }
  return -1;
}

function parseInlineMath(cx, next, pos) {
  if (next === DOLLAR) {
    if (cx.char(pos + 1) === DOLLAR) {
      const end = closeDoubleDollar(cx, pos);
      return end < 0 ? -1 : cx.addElement(cx.elt('DisplayMath', pos, end));
    }
    const end = closeDollar(cx, pos);
    return end < 0 ? -1 : cx.addElement(cx.elt('InlineMath', pos, end));
  }
  const kind = cx.char(pos + 1);
  if (next !== BACKSLASH || (kind !== PAREN && kind !== BRACKET)) return -1;
  const close = kind === PAREN ? '\\)' : '\\]';
  const at = cx.slice(pos + 2, cx.end).indexOf(close);
  if (at < 1) return -1;
  return cx.addElement(cx.elt(kind === PAREN ? 'InlineMath' : 'DisplayMath', pos, pos + 2 + at + 2));
}

const BLOCK_OPEN = /^(\$\$|\\\[)(.*)$/;

function parseBlockMath(cx, line) {
  if (cx.depth > 1) return false; // inside a list or quote, `$$` stays inline math
  const m = BLOCK_OPEN.exec(line.text.slice(line.pos).trimEnd());
  if (!m) return false;
  const close = m[1] === '$$' ? '$$' : '\\]';
  const from = cx.lineStart + line.pos;
  if (m[2]) { // one line: `$$x$$`
    if (m[2].length <= close.length || !m[2].endsWith(close)) return false;
    cx.addElement(cx.elt('BlockMath', from, cx.lineStart + line.text.trimEnd().length));
    cx.nextLine();
    return true;
  }
  let to = cx.lineStart + line.text.length;
  while (cx.nextLine()) { // an unclosed block runs to the end and renders as an error
    const text = line.text.trimEnd();
    to = cx.lineStart + text.length;
    if (text.endsWith(close)) { cx.nextLine(); break; }
    to = cx.lineStart + line.text.length;
  }
  cx.addElement(cx.elt('BlockMath', from, to));
  return true;
}

/**
 * The @lezer/markdown extension adding InlineMath, DisplayMath and BlockMath.
 *
 * Why: math must be found by the same parser that finds code spans, so
 * code is never read as math (#13233 follow-up).
 * What: the inline parser runs before Escape, so `\(` and `\[` open math
 * while `\$` falls through to Escape; the block parser runs before
 * FencedCode, after IndentedCode, so indented `$$` stays code.
 * Test: `math.test.js` "mathSyntax".
 */
export const mathSyntax = {
  defineNodes: [{ name: 'InlineMath' }, { name: 'DisplayMath' }, { name: 'BlockMath', block: true }],
  parseInline: [{ name: 'Math', parse: parseInlineMath, before: 'Escape' }],
  parseBlock: [{ name: 'BlockMath', parse: parseBlockMath, before: 'FencedCode' }],
};

const DELIMS = [['$$', '$$'], ['\\[', '\\]'], ['\\(', '\\)'], ['$', '$']];

/** `{tex, closed}` of a delimited source; `closed` is false when the closing delimiter is missing. */
export function stripDelimiters(raw) {
  const s = raw.trim();
  for (const [open, close] of DELIMS) {
    if (!s.startsWith(open)) continue;
    const closed = s.length >= open.length + close.length && s.endsWith(close);
    return { tex: s.slice(open.length, closed ? s.length - close.length : s.length), closed };
  }
  return { tex: s, closed: true };
}

/**
 * Render one delimited TeX source as MathML DOM.
 *
 * Why: the read view must show math, and a bad formula must never throw or
 * blank the document.
 * What: answers a `span.md-math` (or `div.md-math.md-math-block` when
 * `display`) holding temml's `<math>` element. temml runs with `trust`
 * off, so `\href`, `\includegraphics` and `\class` make no link, image or
 * attribute. On a parse error, an unclosed delimiter or any other throw the
 * element instead holds `raw` as text, gains `md-math-error`, and its title
 * carries the error message.
 * Test: `math.test.js` "renderMath".
 * @param {Document} doc
 * @param {string} raw The source with its delimiters, e.g. `$x^2$`.
 * @param {{display?: boolean}} [opts]
 * @returns {HTMLElement}
 */
export function renderMath(doc, raw, { display = false } = {}) {
  const host = doc.createElement(display ? 'div' : 'span');
  host.className = display ? 'md-math md-math-block' : 'md-math';
  const { tex, closed } = stripDelimiters(raw);
  try {
    if (!closed) throw new Error('missing closing delimiter');
    if (!tex.trim()) throw new Error('empty formula');
    temml.render(tex, host, { displayMode: display, throwOnError: true, trust: false, annotate: false });
  } catch (e) {
    host.replaceChildren(raw);
    host.classList.add('md-math-error');
    host.title = 'TeX error: ' + (e && e.message ? e.message : String(e));
  }
  return host;
}
