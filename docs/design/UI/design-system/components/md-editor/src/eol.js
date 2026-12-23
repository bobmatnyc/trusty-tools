// Line-separator detection for byte-exact round trips (#13102 AC1).

/**
 * Return the first line separator in `text`: `"\r\n"`, `"\r"` or `"\n"`.
 *
 * Why: CodeMirror splits a document on every `\r\n`, `\r` and `\n` and joins
 * it back with `\n`, so a CRLF file would come back with different bytes.
 * What: the editor sets `EditorState.lineSeparator` to this value. Lines then
 * split only on it, and any other separator stays inside a line as a
 * character, so `state.sliceDoc()` returns the input byte for byte, mixed
 * endings included. Text with no separator answers `"\n"`.
 * Test: `mdEditor.test.js` "round-trips ... byte for byte".
 * @param {string} text
 * @returns {"\r\n" | "\r" | "\n"}
 */
export function lineSeparatorOf(text) {
  const i = text.search(/[\r\n]/);
  if (i < 0 || text[i] === '\n') return '\n';
  return text[i + 1] === '\n' ? '\r\n' : '\r';
}
