// Textarea fallback and loader for the Markdown editor (#13102).
//
// This file imports only eol.js (no CodeMirror), so a consumer can load it
// even when the CodeMirror bundle cannot be fetched or fails to evaluate.

import { lineSeparatorOf } from './eol.js';

/**
 * Mount a plain `<textarea>` with the same handle as `createMdEditor`.
 *
 * Why: the editor must degrade to a textarea, not to nothing, when CodeMirror
 * does not load (#13102 scope).
 * What: `Mod-S` (Ctrl-S or Cmd-S) calls `onsave` once; Escape calls
 * `oncancel`; Tab keeps its browser meaning. `readonly` sets the attribute.
 * The value is assigned as text, never parsed.
 * Test: `fallback.test.js`.
 * @param {HTMLElement} host
 * @param {import('./mdEditor.js').MdEditorOptions} [opts]
 * @returns {import('./mdEditor.js').MdEditorHandle}
 */
export function createTextareaEditor(host, opts = {}) {
  if (!host || typeof host.appendChild !== 'function') throw new TypeError('createTextareaEditor: host must be a DOM element');
  const value = opts.value ?? '';
  if (typeof value !== 'string') throw new TypeError('createTextareaEditor: value must be a string');
  let original = value;
  // A textarea's value reports every line break as LF (HTML spec), so an
  // unedited value answers the original bytes and an edited one is put back
  // on the original's first separator (#13102 AC1).
  const LF = String.fromCharCode(10);
  const normal = (s) => s.replace(/\r\n?/g, LF);
  const read = () => {
    if (ta.value === normal(original)) return original;
    const sep = lineSeparatorOf(original);
    return sep === LF ? ta.value : ta.value.split(LF).join(sep);
  };
  const ta = host.ownerDocument.createElement('textarea');
  ta.className = 'md-editor-fallback';
  ta.value = value;
  ta.rows = Math.min(24, value.split('\n').length + 1);
  ta.readOnly = Boolean(opts.readonly);
  ta.setAttribute('aria-label', opts.ariaLabel || 'Markdown');
  if (opts.placeholder) ta.placeholder = opts.placeholder;
  const onkey = (e) => {
    if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 's' && opts.onsave) {
      e.preventDefault();
      opts.onsave(read());
    } else if (e.key === 'Escape' && opts.oncancel) {
      e.preventDefault();
      opts.oncancel();
    }
  };
  const oninput = () => opts.onchange && opts.onchange(read());
  ta.addEventListener('keydown', onkey);
  ta.addEventListener('input', oninput);
  host.appendChild(ta);
  return {
    kind: 'textarea',
    getValue: read,
    setValue(next) {
      if (typeof next !== 'string') throw new TypeError('setValue: value must be a string');
      original = next;
      ta.value = next;
    },
    isDirty: () => read() !== original,
    focus: () => ta.focus(),
    destroy() {
      ta.removeEventListener('keydown', onkey);
      ta.removeEventListener('input', oninput);
      ta.remove();
    },
  };
}

/**
 * Mount the CodeMirror editor if `load` provides it, else the textarea.
 *
 * Why: a consumer needs one call that cannot leave the user with no editor.
 * What: awaits `load()` (for example `() => import('./mdEditor.js')`), then
 * calls its `createMdEditor`. A rejected load, a module without
 * `createMdEditor`, or a throw from it is reported to `onfallback` (default
 * `console.error`) and the textarea is mounted in a cleared host.
 * Test: `fallback.test.js` "falls back when ...".
 * @param {HTMLElement} host
 * @param {import('./mdEditor.js').MdEditorOptions} opts
 * @param {() => Promise<{createMdEditor?: Function}>} load
 * @param {(err: unknown) => void} [onfallback]
 * @returns {Promise<import('./mdEditor.js').MdEditorHandle>}
 */
export async function mountMdEditor(host, opts, load, onfallback = (e) => console.error('md-editor: using the textarea fallback:', e)) {
  try {
    const mod = await load();
    if (!mod || typeof mod.createMdEditor !== 'function') throw new Error('the loaded module has no createMdEditor');
    return mod.createMdEditor(host, opts);
  } catch (err) {
    onfallback(err);
    host.replaceChildren();
    return createTextareaEditor(host, opts);
  }
}
