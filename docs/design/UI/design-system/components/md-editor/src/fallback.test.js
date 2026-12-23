import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTextareaEditor, mountMdEditor } from './fallback.js';

const CRLF = String.fromCharCode(13, 10);
afterEach(() => document.body.replaceChildren());

function host() {
  const h = document.createElement('div');
  document.body.appendChild(h);
  return h;
}
const key = (el, init) => {
  const ev = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  el.dispatchEvent(ev);
  return ev;
};

describe('createTextareaEditor', () => {
  it('keeps the text byte for byte and edits through the textarea', () => {
    const onchange = vi.fn();
    const h = host();
    const ed = createTextareaEditor(h, { value: 'a' + CRLF + 'b', onchange, ariaLabel: 'Block Markdown' });
    const ta = h.querySelector('textarea.md-editor-fallback');
    expect(ed.kind).toBe('textarea');
    expect(ed.getValue()).toBe('a' + CRLF + 'b');
    expect(ta.getAttribute('aria-label')).toBe('Block Markdown');
    expect(ed.isDirty()).toBe(false);
    ta.value = 'changed\nagain';
    ta.dispatchEvent(new Event('input'));
    expect(onchange).toHaveBeenCalledWith('changed' + CRLF + 'again'); // edited text keeps the file's CRLF
    expect(ed.isDirty()).toBe(true);
    ed.destroy();
    expect(h.querySelector('textarea')).toBeNull();
  });

  it('Mod-S saves once, Escape cancels, Tab is left alone', () => {
    const onsave = vi.fn();
    const oncancel = vi.fn();
    const h = host();
    createTextareaEditor(h, { value: 'x', onsave, oncancel });
    const ta = h.querySelector('textarea');
    expect(key(ta, { key: 's', metaKey: true }).defaultPrevented).toBe(true);
    expect(onsave).toHaveBeenCalledTimes(1);
    expect(onsave).toHaveBeenCalledWith('x');
    key(ta, { key: 'Escape' });
    expect(oncancel).toHaveBeenCalledTimes(1);
    expect(key(ta, { key: 'Tab' }).defaultPrevented).toBe(false);
  });

  it('readonly sets the attribute and the value is never parsed as HTML', () => {
    const h = host();
    createTextareaEditor(h, { value: '<img src=x onerror=alert(1)>', readonly: true });
    expect(h.querySelector('textarea').readOnly).toBe(true);
    expect(h.querySelector('img')).toBeNull();
  });

  it('refuses a non-string value', () => {
    expect(() => createTextareaEditor(host(), { value: 1 })).toThrow(TypeError);
  });
});

describe('mountMdEditor', () => {
  it('mounts CodeMirror when the module loads', async () => {
    const h = host();
    const ed = await mountMdEditor(h, { value: 'hi' }, () => import('./mdEditor.js'));
    expect(ed.kind).toBe('codemirror');
    expect(h.querySelector('.cm-editor')).not.toBeNull();
    expect(h.querySelector('textarea')).toBeNull();
    ed.destroy();
  });

  it.each([
    ['the bundle fails to load', () => Promise.reject(new TypeError('Failed to fetch dynamically imported module'))],
    ['the module lacks createMdEditor', async () => ({})],
    ['createMdEditor throws', async () => ({ createMdEditor: (el) => { el.append('half-built'); throw new Error('boom'); } })],
  ])('falls back to the textarea when %s', async (_why, load) => {
    const onfallback = vi.fn();
    const onsave = vi.fn();
    const h = host();
    const ed = await mountMdEditor(h, { value: 'keep me', onsave }, load, onfallback);
    expect(onfallback).toHaveBeenCalledTimes(1);
    expect(ed.kind).toBe('textarea');
    expect(h.textContent).not.toContain('half-built');
    expect(h.querySelectorAll('textarea').length).toBe(1);
    expect(ed.getValue()).toBe('keep me');
    key(h.querySelector('textarea'), { key: 's', ctrlKey: true });
    expect(onsave).toHaveBeenCalledWith('keep me');
  });
});
