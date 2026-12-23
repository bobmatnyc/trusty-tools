// Framework-neutral CodeMirror 6 Markdown editor (#13102).

import { EditorState, Prec } from '@codemirror/state';
import { EditorView, highlightSpecialChars, keymap, placeholder as placeholderExt } from '@codemirror/view';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { lineSeparatorOf } from './eol.js';
import { markdownLanguage } from './markdown.js';
import { trustyHighlight, trustyTheme } from './theme.js';

/**
 * @typedef {object} MdEditorOptions
 * @property {string} [value] Markdown text; kept byte for byte until edited.
 * @property {(value: string) => void} [onchange] Called after each edit.
 * @property {(value: string) => void} [onsave] `Mod-S` (Cmd-S / Ctrl-S).
 * @property {() => void} [oncancel] Escape.
 * @property {boolean} [readonly] Blocks edits; select and copy still work.
 * @property {string} [placeholder] Shown while the document is empty.
 * @property {string} [ariaLabel] Accessible name of the text area.
 */

/**
 * @typedef {object} MdEditorHandle
 * @property {'codemirror' | 'textarea'} kind
 * @property {() => string} getValue
 * @property {(value: string) => void} setValue Replaces the text; no onchange.
 * @property {() => boolean} isDirty True once the text differs from the last value set.
 * @property {() => void} focus
 * @property {() => void} destroy Idempotent; removes the editor from `host`.
 * @property {EditorView} [view] The CodeMirror view (`kind` "codemirror" only).
 */

/**
 * Mount a Markdown editor into `host` and answer its handle.
 *
 * Why: one editor for every trusty-* surface that edits Markdown, so each
 * page does not grow its own (#13102).
 * What: a CodeMirror view with the Markdown language, Foundry theme, undo
 * history and the default keymap. `Mod-S` calls `onsave` and Escape calls
 * `oncancel` at highest precedence. Tab is not bound, so it moves focus. The
 * line separator is the text's own (`lineSeparatorOf`), so an unedited
 * `getValue()` equals `value`. A readonly editor drops every document change
 * except `setValue` and is not contenteditable; native select and copy work.
 * Text is never parsed as HTML: CodeMirror renders text nodes only.
 * Test: `mdEditor.test.js`.
 * @param {HTMLElement} host
 * @param {MdEditorOptions} [opts]
 * @returns {MdEditorHandle}
 */
export function createMdEditor(host, opts = {}) {
  if (!host || typeof host.appendChild !== 'function') throw new TypeError('createMdEditor: host must be a DOM element');
  const value = opts.value ?? '';
  if (typeof value !== 'string') throw new TypeError('createMdEditor: value must be a string');
  let original = value;
  let destroyed = false;

  const keys = [];
  if (opts.onsave) keys.push({ key: 'Mod-s', preventDefault: true, run: (v) => (opts.onsave(v.state.sliceDoc()), true) });
  if (opts.oncancel) keys.push({ key: 'Escape', run: () => (opts.oncancel(), true) });

  const stateFor = (text) => {
    const ext = [
      EditorState.lineSeparator.of(lineSeparatorOf(text)),
      Prec.highest(keymap.of(keys)),
      history(),
      keymap.of([...defaultKeymap, ...historyKeymap]),
      markdownLanguage,
      trustyHighlight,
      trustyTheme,
      highlightSpecialChars(),
      EditorView.lineWrapping,
      EditorView.contentAttributes.of({ 'aria-label': opts.ariaLabel || 'Markdown', 'aria-multiline': 'true' }),
    ];
    if (opts.placeholder) ext.push(placeholderExt(opts.placeholder));
    if (opts.readonly) {
      ext.push(
        EditorState.readOnly.of(true),
        EditorView.editable.of(false),
        EditorView.contentAttributes.of({ 'aria-readonly': 'true' }),
        EditorState.transactionFilter.of((tr) => (tr.docChanged ? [] : tr)),
      );
    }
    if (opts.onchange) {
      ext.push(EditorView.updateListener.of((u) => { if (u.docChanged) opts.onchange(u.state.sliceDoc()); }));
    }
    return EditorState.create({ doc: text, extensions: ext });
  };

  const view = new EditorView({ state: stateFor(value), parent: host });
  return {
    kind: 'codemirror',
    view,
    getValue: () => view.state.sliceDoc(), // joins lines with the state's own separator
    setValue(next) {
      if (typeof next !== 'string') throw new TypeError('setValue: value must be a string');
      original = next;
      view.setState(stateFor(next));
    },
    isDirty: () => view.state.sliceDoc() !== original,
    focus: () => view.focus(),
    destroy() {
      if (destroyed) return;
      destroyed = true;
      view.destroy();
    },
  };
}
