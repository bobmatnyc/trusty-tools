// Markdown language for the editor, without @codemirror/lang-markdown (#13102).
//
// Why: lang-markdown pulls in the HTML, CSS and JavaScript languages for
// nested code, which costs bundle budget (AC7) the editor does not need.
// What: the @lezer/markdown parser with GitHub extensions (tables, task
// lists, strikethrough, autolinks), wrapped in a CodeMirror Language. The
// parser carries its own highlight tags.
// Test: `mdEditor.test.js` "parses Markdown".

import { Language, defineLanguageFacet, languageDataProp } from '@codemirror/language';
import { GFM, parser } from '@lezer/markdown';

const data = defineLanguageFacet({ commentTokens: { block: { open: '<!--', close: '-->' } } });

// #13233: exported so the rendered read view (render.js) parses with the same GFM set.
export const mdParser = parser.configure([
  GFM,
  { props: [languageDataProp.add((type) => (type.isTop ? data : undefined))] },
]);

export const markdownLanguage = new Language(data, mdParser, [], 'markdown');
