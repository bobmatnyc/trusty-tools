import { afterEach, describe, expect, it, vi } from 'vitest';
import { syntaxTree } from '@codemirror/language';
import { createMdEditor } from './mdEditor.js';
import { lineSeparatorOf } from './eol.js';

const CR = String.fromCharCode(13);
const LF = String.fromCharCode(10);
const CRLF = CR + LF;
const lines = (sep, ...xs) => xs.join(sep);
const FENCE4 = '````';

// #13102 AC1 fixtures. Every one must come back byte for byte, unedited.
export const FIXTURES = {
  'front matter': lines(LF, '---', 'title: Plan', 'tags: [a, b]', '---', '', '# Heading', ''),
  table: lines(LF, '| a | b |', '|---|:-:|', '| 1 | 2 |', ''),
  'nested and task lists': lines(LF, '- one', '  - two', '    1. three', '- [ ] todo', '- [x] done', ''),
  '4-backtick fence': lines(LF, FENCE4 + 'md', '```js', 'x = 1', '```', FENCE4, ''),
  mermaid: lines(LF, '```mermaid', 'graph TD; A-->B', '```', ''),
  'raw HTML': lines(LF, '<details><summary>More</summary>', '', '<b>bold</b> &amp; &lt;', '</details>', ''),
  footnote: lines(LF, 'Text with a note.[^1]', '', '[^1]: The note.', ''),
  CRLF: lines(CRLF, '# Title', '', 'para one', 'para two', ''),
  'lone CR': lines(CR, '# Title', '', 'old mac', ''),
  'mixed EOL': '# a' + CRLF + 'b' + LF + 'c' + CR + 'd' + CRLF,
  'no final newline': lines(LF, '# Title', '', 'last line'),
  'trailing spaces and tabs': 'hard break  ' + LF + '\tindented' + LF,
  empty: '',
};

const live = [];
function mount(opts) {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const ed = createMdEditor(host, opts);
  live.push(ed);
  return { host, ed };
}
afterEach(() => { live.splice(0).forEach((e) => e.destroy()); document.body.replaceChildren(); });

const key = (ed, init) => {
  const ev = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  ed.view.contentDOM.dispatchEvent(ev);
  return ev;
};

describe('lineSeparatorOf', () => {
  it.each([['a' + CRLF + 'b', CRLF], ['a' + CR + 'b', CR], ['a' + LF + 'b', LF], ['none', LF], ['', LF]])(
    'answers the first separator of %j', (text, sep) => expect(lineSeparatorOf(text)).toBe(sep));
});

describe('createMdEditor', () => {
  it.each(Object.entries(FIXTURES))('round-trips %s byte for byte when unedited', (_name, text) => {
    for (const readonly of [false, true]) {
      const { ed } = mount({ value: text, readonly });
      expect(ed.getValue()).toBe(text);
      expect(ed.isDirty()).toBe(false);
    }
  });

  it('edits: an insert reaches getValue and onchange, and keeps the file separator', () => {
    const onchange = vi.fn();
    const { ed } = mount({ value: FIXTURES.CRLF, onchange });
    const at = ed.view.state.doc.line(3).to; // end of "para one"
    ed.view.dispatch({ changes: { from: at, insert: ed.view.state.lineBreak + 'inserted' } });
    const want = lines(CRLF, '# Title', '', 'para one', 'inserted', 'para two', '');
    expect(ed.getValue()).toBe(want);
    expect(ed.isDirty()).toBe(true);
    expect(onchange).toHaveBeenCalledTimes(1);
    expect(onchange).toHaveBeenCalledWith(want);
  });

  it('setValue replaces the text without onchange and resets dirty', () => {
    const onchange = vi.fn();
    const { ed } = mount({ value: 'a', onchange });
    ed.setValue('b' + CR + 'c');
    expect(ed.getValue()).toBe('b' + CR + 'c');
    expect(ed.isDirty()).toBe(false);
    expect(onchange).not.toHaveBeenCalled();
    expect(() => ed.setValue(3)).toThrow(TypeError);
  });

  it('parses Markdown', () => {
    const { ed } = mount({ value: '# Head' + LF + LF + '- [ ] task' + LF });
    const names = [];
    syntaxTree(ed.view.state).iterate({ enter: (n) => { names.push(n.name); } });
    expect(names).toContain('ATXHeading1');
    expect(names).toContain('Task');
  });

  it('Mod-S fires onsave once with the text; Escape fires oncancel', () => {
    const onsave = vi.fn();
    const oncancel = vi.fn();
    const { ed } = mount({ value: 'hello', onsave, oncancel });
    const ev = key(ed, { key: 's', ctrlKey: true });
    expect(onsave).toHaveBeenCalledTimes(1);
    expect(onsave).toHaveBeenCalledWith('hello');
    expect(ev.defaultPrevented).toBe(true);
    key(ed, { key: 'Escape' });
    expect(oncancel).toHaveBeenCalledTimes(1);
    expect(onsave).toHaveBeenCalledTimes(1);
  });

  it('Tab is not trapped: the editor leaves it to the browser', () => {
    const { ed } = mount({ value: 'x', onsave: () => {}, oncancel: () => {} });
    expect(key(ed, { key: 'Tab' }).defaultPrevented).toBe(false);
    expect(ed.getValue()).toBe('x');
  });

  it('readonly blocks edits but still allows select and copy', () => {
    const { ed } = mount({ value: 'copy me please', readonly: true });
    const content = ed.view.contentDOM;
    expect(content.getAttribute('contenteditable')).toBe('false');
    expect(content.getAttribute('aria-readonly')).toBe('true');
    ed.view.dispatch({ changes: { from: 0, insert: 'X' } });
    expect(ed.getValue()).toBe('copy me please');
    // Select with the DOM selection, as a mouse drag does, then copy.
    document.getSelection().selectAllChildren(content);
    document.dispatchEvent(new Event('selectionchange'));
    const sel = ed.view.state.selection.main;
    expect(ed.view.state.sliceDoc(sel.from, sel.to)).toBe('copy me please');
    const store = {};
    const copy = new Event('copy', { bubbles: true, cancelable: true });
    copy.clipboardData = { clearData() {}, setData: (k, v) => { store[k] = v; }, getData: (k) => store[k] };
    content.dispatchEvent(copy);
    expect(store['text/plain']).toBe('copy me please');
  });

  it('the editable editor is labelled and contenteditable', () => {
    const { ed } = mount({ value: '', ariaLabel: 'Block Markdown', placeholder: 'Write here' });
    expect(ed.view.contentDOM.getAttribute('aria-label')).toBe('Block Markdown');
    expect(ed.view.contentDOM.getAttribute('contenteditable')).toBe('true');
    expect(ed.view.dom.textContent).toContain('Write here');
  });

  it('destroy removes the editor and is idempotent', () => {
    const { host, ed } = mount({ value: 'x' });
    expect(host.querySelector('.cm-editor')).not.toBeNull();
    ed.destroy();
    ed.destroy();
    expect(host.querySelector('.cm-editor')).toBeNull();
  });

  it('refuses a missing host or a non-string value', () => {
    expect(() => createMdEditor(null, {})).toThrow(TypeError);
    expect(() => createMdEditor(document.createElement('div'), { value: 42 })).toThrow(TypeError);
  });
});

// #13102 AC3: Markdown and HTML in the text are shown as text, never run.
describe('no XSS', () => {
  const PAYLOADS = [
    '<script>window.__xss = 1</script>',
    '<img src=x onerror="window.__xss = 2">',
    '[click](javascript:window.__xss=3)',
    '<iframe src="javascript:window.__xss=4"></iframe>',
    '<svg onload="window.__xss = 5"><circle r="1"/></svg>',
    '![data](data:text/html;base64,PHNjcmlwdD4=)',
  ];
  it.each([false, true])('readonly=%s renders the payload set as inert text', (readonly) => {
    const text = PAYLOADS.join(LF + LF);
    const { host, ed } = mount({ value: text, readonly });
    expect(ed.getValue()).toBe(text);
    expect(host.querySelectorAll('script, iframe, img, svg, object, embed, a, form').length).toBe(0);
    for (const node of host.querySelectorAll('*')) {
      for (const attr of node.attributes) {
        expect(attr.name.startsWith('on'), `${node.tagName} ${attr.name}`).toBe(false);
        expect(/^\s*(javascript|data):/i.test(attr.value), `${node.tagName} ${attr.name}`).toBe(false);
      }
    }
    expect(window.__xss).toBeUndefined();
  });
});
