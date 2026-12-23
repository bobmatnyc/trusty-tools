Fixed

- ta chat takes only the reply's last non-blank line outside a ``` fence as
  its `thread-name:` line ([#13196](https://github.com/bobmatnyc/trusty-tools/issues/13196)).
  A fenced example, a quoted line or a name line followed by more text was
  removed from the reply and named the thread; it now stays in the shown text
  and names nothing. A line is inside a fence when an odd count of lines
  starting with ``` stands above it, counted from the reply's start, the rule
  the Rust side uses. The stream filter, the whole-reply strip and the page
  renderer apply the same rule, checked against the shared case file
  `tests/fixtures/name_lines.json`. A reply with a Pending action block is
  named only by a name line below the block, the order #13242 writes; a name
  line above the block now stays in the shown text. Stored replies are read
  through the same strip, so an older reply that holds a name line before its
  last line now shows that line, and so does every stored reply whose name
  line sits above its Pending action block. Until #13237 lands, a reply whose
  Not-saved line follows the name line names no thread and shows the name
  line.
