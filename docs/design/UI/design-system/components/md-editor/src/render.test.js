// #13233: the rendered read view. AC1 tables, AC2 task and nested lists,
// AC3 code blocks, AC4 byte round-trip unchanged, plus raw-HTML escaping.
import { afterEach, describe, expect, it } from 'vitest';
import { createMdReadView } from './render.js';
import { createMdEditor } from './mdEditor.js';
import { CRLF, FIXTURES, LF, lines } from '../test/fixtures.js';

const live = [];
function read(value) {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const view = createMdReadView(host, { value, ariaLabel: 'Block 1' });
  live.push(view);
  return { host, view };
}
afterEach(() => { live.splice(0).forEach((v) => v.destroy()); document.body.replaceChildren(); });
const texts = (els) => [...els].map((e) => e.textContent);

describe('createMdReadView', () => {
  it('AC1: a GFM table renders as a table with a header row', () => {
    const { host } = read(FIXTURES.table);
    expect(host.querySelector('.cm-editor')).toBeNull();
    expect(texts(host.querySelectorAll('table > thead > tr > th'))).toEqual(['a', 'b']);
    expect([...host.querySelectorAll('table > tbody > tr')].map((tr) => texts(tr.children))).toEqual([['1', '2']]);
    expect(host.textContent).not.toContain('|');
    // An empty cell keeps its column; a short row is padded to the header width.
    const { host: h2 } = read(lines(LF, '| a | b | c |', '|---|---|---|', '| 1 |  | 3 |', '| x |', ''));
    expect([...h2.querySelectorAll('tbody > tr')].map((tr) => texts(tr.children))).toEqual([['1', '', '3'], ['x', '', '']]);
  });

  it('AC2: task items show checkbox state and nested lists keep their nesting', () => {
    const { host } = read(FIXTURES['nested and task lists']);
    const top = host.querySelector('.md-read > ul');
    expect(top.children.length).toBe(3);
    const two = top.querySelector(':scope > li > ul > li');
    expect(two.firstElementChild.textContent).toBe('two');
    expect(texts(two.querySelectorAll(':scope > ol > li'))).toEqual(['three']);
    const boxes = [...top.querySelectorAll(':scope > li > input[type=checkbox]')];
    expect(boxes.map((b) => b.checked)).toEqual([false, true]);
    expect(boxes.every((b) => b.disabled)).toBe(true);
    expect(texts(top.querySelectorAll(':scope > li.md-task')).map((t) => t.trim())).toEqual(['todo', 'done']);
    expect(host.textContent).not.toMatch(/\[[ x]\]|^- /m);
  });

  it('AC3: fenced code is monospace pre > code with line breaks kept and no info-string word', () => {
    const { host } = read(lines(LF, '```python', 'def f():', '    return 1', '', 'f()', '```', ''));
    expect(host.querySelector('pre > code').textContent).toBe(lines(LF, 'def f():', '    return 1', '', 'f()'));
    expect(host.textContent).not.toContain('python');
    expect(host.textContent).not.toContain('```');
    const css = document.head.querySelector('style[data-md-read]').textContent;
    expect(css).toMatch(/\.md-read pre \{[^}]*font-family: var\(--trusty-mono\)[^}]*white-space: pre;/);
  });

  it('AC3: a 4-backtick fence keeps its inner 3-backtick fence as code and drops "md"', () => {
    const { host } = read(FIXTURES['4-backtick fence']);
    const code = host.querySelectorAll('pre > code');
    expect(code.length).toBe(1);
    expect(code[0].textContent).toBe(lines(LF, '```js', 'x = 1', '```'));
    expect(host.textContent).not.toContain('````');
    expect(host.textContent.startsWith('md')).toBe(false);
  });

  it('AC4: untouched table, task and code blocks round-trip byte for byte in both views', () => {
    const blocks = [FIXTURES.table, FIXTURES['nested and task lists'], FIXTURES['4-backtick fence'],
      FIXTURES.table.split(LF).join(CRLF)];
    for (const text of blocks) {
      const { host, view } = read(text);
      expect(host.querySelector('table, ul, pre')).not.toBeNull();
      expect(view.getValue()).toBe(text);
      expect(view.isDirty()).toBe(false);
      const edit = createMdEditor(host, { value: text });
      live.push(edit);
      expect(edit.view.contentDOM.getAttribute('contenteditable')).toBe('true');
      expect(edit.getValue()).toBe(text);
      expect(edit.isDirty()).toBe(false);
    }
  });

  it('raw HTML in a table cell or a code block stays text, never live HTML', () => {
    const payload = '<script>window.__xss = 1</script> <img src=x onerror="window.__xss = 2">';
    const text = lines(LF, '| h |', '|---|', `| ${payload} |`, '', '```html', payload, '```', '');
    const { host } = read(text);
    expect(host.querySelector('td').textContent).toBe(payload);
    expect(host.querySelector('pre > code').textContent).toBe(payload);
    expect(host.querySelectorAll('script, img, iframe, svg, a, object, embed').length).toBe(0);
    for (const node of host.querySelectorAll('*')) {
      for (const attr of node.attributes) expect(attr.name.startsWith('on'), `${node.tagName} ${attr.name}`).toBe(false);
    }
    expect(window.__xss).toBeUndefined();
  });

  it('front matter shows as code, not as a heading', () => {
    const { host } = read(FIXTURES['front matter']);
    expect(host.querySelector('pre > code').textContent).toBe(lines(LF, 'title: Plan', 'tags: [a, b]'));
    expect(texts(host.querySelectorAll('h1, h2')).map((t) => t.trim())).toEqual(['Heading']);
  });

  it('setValue re-renders, destroy removes the view, and bad input is refused', () => {
    const { host, view } = read('plain');
    view.setValue(FIXTURES.table);
    expect(view.getValue()).toBe(FIXTURES.table);
    expect(host.querySelector('table')).not.toBeNull();
    view.destroy();
    view.destroy();
    expect(host.querySelector('.md-read')).toBeNull();
    expect(() => createMdReadView(null)).toThrow(TypeError);
    expect(() => createMdReadView(document.createElement('div'), { value: 1 })).toThrow(TypeError);
  });
});

describe('createMdReadView math', () => {
  const MATHML = 'http://www.w3.org/1998/Math/MathML';

  it('renders inline and block TeX as MathML and keeps the surrounding text', () => {
    const { host } = read(lines(LF, 'Energy $E = mc^2$ holds.', '', '$$', '\\int_0^1 x\\,dx', '$$', '', '| f | g |', '|---|---|', '| $a_1$ | b |', ''));
    const p = host.querySelector('.md-read > p');
    expect(p.textContent.startsWith('Energy ')).toBe(true);
    expect(p.querySelector('span.md-math > math').namespaceURI).toBe(MATHML);
    expect(p.textContent).not.toContain('$');
    const block = host.querySelector('.md-read > div.md-math-block > math');
    expect(block.getAttribute('display')).toBe('block');
    expect(block.querySelector('msubsup, munderover')).not.toBeNull();
    expect(host.querySelector('td span.md-math > math')).not.toBeNull();
    expect(host.querySelector('.md-math-error')).toBeNull();
    const css = document.head.querySelector('style[data-md-read]').textContent;
    expect(css).toMatch(/\.md-read \.md-math-error \{[^}]*var\(--trusty-danger\)/);
  });

  it('keeps an escaped dollar, a code span and a fence as text, not math', () => {
    const { host } = read(lines(LF, 'Costs \\$5 and `$x$` here.', '', '```', '$$y$$', '```', ''));
    expect(host.querySelector('math, .md-math')).toBeNull();
    expect(host.querySelector('p').textContent).toBe('Costs $5 and $x$ here.');
    expect(host.querySelector('p > code').textContent).toBe('$x$');
    expect(host.querySelector('pre > code').textContent).toBe('$$y$$');
  });

  it('shows invalid TeX as source with the error style and renders the rest of the document', () => {
    const { host, view } = read(lines(LF, 'Bad $\\frac{a$ then good $b$.', '', 'Last paragraph.', ''));
    const bad = host.querySelector('.md-math-error');
    expect(bad.textContent).toBe('$\\frac{a$');
    expect(host.querySelectorAll('math').length).toBe(1);
    expect(host.querySelectorAll('p')[1].textContent).toBe('Last paragraph.');
    expect(view.getValue()).toBe(lines(LF, 'Bad $\\frac{a$ then good $b$.', '', 'Last paragraph.', ''));
  });
});
