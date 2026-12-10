// #13233: moved out of mdEditor.test.js so render.test.js imports them
// without registering that file's tests a second time.

export const CR = String.fromCharCode(13);
export const LF = String.fromCharCode(10);
export const CRLF = CR + LF;
export const lines = (sep, ...xs) => xs.join(sep);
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
