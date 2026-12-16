// Rendered read view for the Markdown editor (#13233).
//
// Why: the readonly CodeMirror view shows Markdown source with highlighting,
// so tables, task lists and fenced code read as raw syntax (#13233).
// What: parses with the editor's own GFM parser (`mdParser`) and builds DOM
// with createElement and textContent only. No HTML string is ever parsed, so
// raw HTML in the text shows as text. Links and images show their label text;
// no href or src is set. TeX math (`$...$`, `$$...$$`, `\(...\)`,
// `\[...\]`) renders as MathML through the shared `math.js`.
// Test: `render.test.js`.

import { mdParser } from './markdown.js';
import { mathSyntax, renderMath } from './math.js';
import { readViewCss } from './theme.js';

// The read view's parser: the editor's GFM set plus math. The editor keeps `mdParser`.
const readParser = mdParser.configure(mathSyntax);

const SKIP = new Set(['HeaderMark', 'EmphasisMark', 'CodeMark', 'LinkMark', 'QuoteMark', 'ListMark',
  'TaskMarker', 'StrikethroughMark', 'TableDelimiter', 'CodeInfo', 'LinkReference']);
const INLINE_TAG = { Emphasis: 'em', StrongEmphasis: 'strong', Strikethrough: 'del', InlineCode: 'code' };
const BLOCK_TAG = { Paragraph: 'p', Blockquote: 'blockquote', BulletList: 'ul', OrderedList: 'ol' };
const RAW_BLOCKS = new Set(['HTMLBlock', 'CommentBlock', 'ProcessingInstructionBlock']);
const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' };
const FRONT_MATTER = /^---\n([\s\S]*?)\n(?:---|\.\.\.)[ \t]*(?:\n|$)/;

function entity(raw) {
  const m = /^&(?:#[xX]([0-9a-fA-F]+)|#(\d+)|(\w+));$/.exec(raw);
  const cp = m && (m[1] ? parseInt(m[1], 16) : m[2] ? parseInt(m[2], 10) : -1);
  if (cp > 0 && cp <= 0x10ffff) return String.fromCodePoint(cp);
  return (m && ENTITIES[m[3]]) || raw;
}

/** Render the inline children of `node` between `from` and `to` into `out`. */
function inline(cx, out, node, from = node.from, to = node.to) {
  let pos = from;
  for (let c = node.firstChild; c; c = c.nextSibling) {
    if (c.to <= from || c.from >= to) continue;
    if (c.from > pos) out.append(cx.src.slice(pos, c.from));
    inlineNode(cx, out, c);
    pos = c.to;
  }
  if (pos < to) out.append(cx.src.slice(pos, to));
}

function inlineNode(cx, out, n) {
  const name = n.name;
  if (SKIP.has(name)) return;
  if (INLINE_TAG[name]) return inline(cx, out.appendChild(cx.doc.createElement(INLINE_TAG[name])), n);
  if (name === 'Link' || name === 'Image') { // label text only: no href, no src
    const open = n.firstChild;
    let close = open?.nextSibling;
    while (close && !(close.name === 'LinkMark' && cx.src[close.from] === ']')) close = close.nextSibling;
    const span = out.appendChild(cx.doc.createElement('span'));
    span.className = name === 'Link' ? 'md-link' : 'md-image';
    return inline(cx, span, n, open ? open.to : n.from, close ? close.from : n.to);
  }
  if (name === 'InlineMath' || name === 'DisplayMath') {
    return out.append(renderMath(cx.doc, cx.src.slice(n.from, n.to), { display: name === 'DisplayMath' }));
  }
  if (name === 'Autolink') return out.append(cx.src.slice(n.from + 1, n.to - 1));
  if (name === 'Escape') return out.append(cx.src.slice(n.from + 1, n.to));
  if (name === 'Entity') return out.append(entity(cx.src.slice(n.from, n.to)));
  if (name === 'HardBreak') return out.append(cx.doc.createElement('br'));
  inline(cx, out, n); // HTMLTag, Comment, URL and the rest: their source, as text
}

/** The body of a fenced or indented code block: its CodeText, line breaks kept. */
function codeText(cx, n) {
  let s = '';
  for (let c = n.firstChild; c; c = c.nextSibling) if (c.name === 'CodeText') s += cx.src.slice(c.from, c.to);
  return s;
}

function codeBlock(cx, out, text) {
  const pre = out.appendChild(cx.doc.createElement('pre'));
  pre.appendChild(cx.doc.createElement('code')).textContent = text;
}

/** Table cells of a header or body row; an empty cell between two pipes answers null. */
function cells(row) {
  const out = [];
  let delim = false, cell = false;
  for (let c = row.firstChild; c; c = c.nextSibling) {
    if (c.name === 'TableCell') { out.push(c); cell = true; }
    else if (c.name === 'TableDelimiter') { if (delim && !cell) out.push(null); delim = true; cell = false; }
  }
  return out;
}

function table(cx, out, n) {
  const t = out.appendChild(cx.doc.createElement('table'));
  let width = 0, body = null;
  for (let r = n.firstChild; r; r = r.nextSibling) {
    if (r.name !== 'TableHeader' && r.name !== 'TableRow') continue;
    const head = r.name === 'TableHeader';
    const row = cells(r);
    if (head) width = row.length;
    const parent = head ? t.appendChild(cx.doc.createElement('thead'))
      : body || (body = t.appendChild(cx.doc.createElement('tbody')));
    const tr = parent.appendChild(cx.doc.createElement('tr'));
    for (let i = 0; i < width; i++) { // GFM: a body row is cut or padded to the header width
      const td = tr.appendChild(cx.doc.createElement(head ? 'th' : 'td'));
      if (row[i]) inline(cx, td, row[i]);
    }
  }
}

function listItem(cx, out, n) {
  const li = out.appendChild(cx.doc.createElement('li'));
  for (let c = n.firstChild; c; c = c.nextSibling) {
    if (c.name !== 'Task') { block(cx, li, c); continue; }
    const marker = c.firstChild;
    const box = li.appendChild(cx.doc.createElement('input'));
    box.type = 'checkbox';
    box.disabled = true;
    box.checked = /x/i.test(cx.src.slice(marker.from, marker.to));
    li.className = 'md-task';
    inline(cx, li.appendChild(cx.doc.createElement('span')), c, marker.to);
  }
}

function block(cx, out, n) {
  const name = n.name;
  if (SKIP.has(name)) return;
  const heading = /^(?:ATX|Setext)Heading(\d)$/.exec(name);
  if (heading) return inline(cx, out.appendChild(cx.doc.createElement('h' + heading[1])), n);
  if (name === 'FencedCode' || name === 'CodeBlock') return codeBlock(cx, out, codeText(cx, n));
  if (name === 'Table') return table(cx, out, n);
  if (name === 'BlockMath') return out.append(renderMath(cx.doc, cx.src.slice(n.from, n.to), { display: true }));
  if (name === 'ListItem') return listItem(cx, out, n);
  if (name === 'HorizontalRule') return out.append(cx.doc.createElement('hr'));
  if (RAW_BLOCKS.has(name)) return codeBlock(cx, out, cx.src.slice(n.from, n.to).replace(/\n$/, ''));
  const tag = BLOCK_TAG[name];
  if (!tag) return inline(cx, out.appendChild(cx.doc.createElement('p')), n); // unknown block: its text
  const el = out.appendChild(cx.doc.createElement(tag));
  if (name === 'Paragraph') return inline(cx, el, n);
  if (name === 'OrderedList') {
    const mark = n.firstChild?.firstChild;
    const start = mark ? parseInt(cx.src.slice(mark.from, mark.to), 10) : 1;
    if (start !== 1 && Number.isFinite(start)) el.start = start;
  }
  for (let c = n.firstChild; c; c = c.nextSibling) block(cx, el, c);
}

/**
 * Render Markdown `text` into `out` as DOM.
 *
 * Why: the read view must show tables, task lists and code as rendered
 * elements, not as highlighted source (#13233 AC1-3).
 * What: CR and CRLF become LF for parsing only. A leading `---` front matter
 * block shows as code. A table becomes `table` > `thead`/`tbody`; a task
 * item a disabled checkbox; nested lists nest; fenced and indented code
 * become `pre` > `code` with the fence and info string dropped.
 * Test: `render.test.js`.
 * @param {Element} out
 * @param {string} text
 */
export function renderMarkdown(out, text) {
  const doc = out.ownerDocument;
  let src = text.replace(/\r\n?/g, '\n');
  const fm = FRONT_MATTER.exec(src);
  if (fm) {
    codeBlock({ doc }, out, fm[1]);
    src = src.slice(fm[0].length);
  }
  const cx = { doc, src };
  for (let c = readParser.parse(src).topNode.firstChild; c; c = c.nextSibling) block(cx, out, c);
}

function injectStyle(doc) {
  if (doc.querySelector('style[data-md-read]')) return;
  const style = doc.createElement('style');
  style.dataset.mdRead = '';
  style.textContent = readViewCss;
  (doc.head || doc.documentElement).appendChild(style);
}

/**
 * Mount the rendered read view of `opts.value` into `host`.
 *
 * Why: the docs page shows each block read-only until it is clicked; that
 * view must be rendered Markdown (#13233). The edit view stays
 * `createMdEditor`, unchanged.
 * What: a `div.md-read` (role group, labelled by `ariaLabel`) holding
 * `renderMarkdown(value)`, plus one shared `<style data-md-read>` per
 * document. `getValue()` answers `value` byte for byte; the view never
 * edits it. The handle has the `createMdEditor` shape with `kind`
 * "rendered", so `createLazyViews` can mount it.
 * Test: `render.test.js`.
 * @param {HTMLElement} host
 * @param {{value?: string, ariaLabel?: string}} [opts]
 */
export function createMdReadView(host, opts = {}) {
  if (!host || typeof host.appendChild !== 'function') throw new TypeError('createMdReadView: host must be a DOM element');
  let value = opts.value ?? '';
  if (typeof value !== 'string') throw new TypeError('createMdReadView: value must be a string');
  const doc = host.ownerDocument;
  injectStyle(doc);
  const root = doc.createElement('div');
  root.className = 'md-read';
  root.setAttribute('role', 'group');
  root.setAttribute('aria-label', opts.ariaLabel || 'Markdown');
  renderMarkdown(root, value);
  host.appendChild(root);
  return {
    kind: 'rendered',
    getValue: () => value,
    setValue(next) {
      if (typeof next !== 'string') throw new TypeError('setValue: value must be a string');
      value = next;
      root.replaceChildren();
      renderMarkdown(root, next);
    },
    isDirty: () => false,
    focus: () => root.focus(),
    destroy: () => root.remove(),
  };
}
