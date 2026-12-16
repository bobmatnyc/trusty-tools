// Foundry look for the Markdown editor (#13102).
//
// Why: the editor sits in pages that switch light and dark through
// `data-theme`; colours taken from `--trusty-*` custom properties follow that
// switch with no second theme to keep in step.
// What: an EditorView theme and a Markdown highlight style. Every colour and
// font is a `var(--trusty-*)` token; the source holds no colour literal.
// Test: `theme.test.js` (grep guard over every source file).

import { EditorView } from '@codemirror/view';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags as t } from '@lezer/highlight';

const MUTED = 'var(--trusty-text-muted)';

export const trustyTheme = EditorView.theme({
  '&': {
    color: 'var(--trusty-text-primary)',
    backgroundColor: 'transparent',
    fontFamily: 'var(--trusty-font)',
  },
  '&.cm-focused': { outline: '1.5px solid var(--trusty-accent)' },
  '.cm-content': { fontFamily: 'var(--trusty-font)', caretColor: 'var(--trusty-accent)', padding: '2px 0' },
  '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--trusty-accent)' },
  '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection':
    { backgroundColor: 'var(--trusty-accent-soft)' },
  '.cm-placeholder': { color: MUTED },
  '.cm-specialChar': { color: MUTED },
  '.cm-activeLine': { backgroundColor: 'transparent' },
});

const highlight = HighlightStyle.define([
  { tag: t.heading, fontFamily: 'var(--trusty-display)', fontWeight: '600' },
  { tag: t.heading1, fontSize: '1.3em' },
  { tag: t.heading2, fontSize: '1.15em' },
  { tag: t.strong, fontWeight: '700' },
  { tag: t.emphasis, fontStyle: 'italic' },
  { tag: t.strikethrough, textDecoration: 'line-through' },
  { tag: [t.link, t.url], color: 'var(--trusty-accent)' },
  { tag: t.monospace, fontFamily: 'var(--trusty-mono)' },
  { tag: [t.processingInstruction, t.meta, t.contentSeparator, t.quote, t.comment], color: MUTED },
]);

export const trustyHighlight = syntaxHighlighting(highlight);

// #13233: styles of the rendered read view (render.js), scoped to `.md-read`.
// Code is monospace with its line breaks kept; tables show their grid.
export const readViewCss = [
  '.md-read { color: var(--trusty-text-primary); font-family: var(--trusty-font); overflow-wrap: anywhere; }',
  '.md-read > :first-child { margin-top: 0; } .md-read > :last-child { margin-bottom: 0; }',
  '.md-read h1, .md-read h2, .md-read h3, .md-read h4, .md-read h5, .md-read h6 { font-family: var(--trusty-display); font-weight: 600; }',
  '.md-read pre { font-family: var(--trusty-mono); white-space: pre; overflow-x: auto; background: var(--trusty-surface-raised); padding: var(--trusty-space-1) var(--trusty-space-2); border-radius: var(--trusty-radius-sm); }',
  '.md-read code { font-family: var(--trusty-mono); }',
  '.md-read table { border-collapse: collapse; }',
  '.md-read th, .md-read td { border: 1px solid var(--trusty-border); padding: 2px var(--trusty-space-2); text-align: left; }',
  '.md-read th { font-weight: 600; background: var(--trusty-surface-raised); }',
  '.md-read li.md-task { list-style: none; } .md-read li > p { margin: 0; }',
  // TeX math (math.js): display math scrolls instead of widening the page; a bad formula shows its source.
  '.md-read .md-math-block { margin: var(--trusty-space-2) 0; overflow-x: auto; }',
  '.md-read .md-math-error { font-family: var(--trusty-mono); color: var(--trusty-danger); background: var(--trusty-danger-soft); white-space: pre-wrap; }',
  '.md-read blockquote { margin-left: 0; padding-left: var(--trusty-space-2); border-left: 3px solid var(--trusty-border); color: var(--trusty-text-muted); }',
].join('\n');
