Fixed

- A line the engine adds to an answer at settle time now goes before the
  reply's closing `thread-name:` line, so the name stays the last non-blank
  line ([#13237](https://github.com/bobmatnyc/trusty-tools/issues/13237)).
  This covers the "Not saved" and "Not stored" lines, the "No file was saved"
  notice, the unverified, coverage and relayed-status notes, forget outcomes
  and the pending-action block, on the plain and the thread ask. The name line
  is matched in every marker form the chat window's filter accepts; a
  name-like line followed by more text, or inside an open code fence, is not
  the name.
