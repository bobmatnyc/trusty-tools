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
