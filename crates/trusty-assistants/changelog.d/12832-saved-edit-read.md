Added

- A writing assistant rereads a saved article before it revises it
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)). The new
  read-only `read_saved_markdown` tool, offered wherever `save_markdown` is,
  reads one markdown file this conversation saved, by its saved name, as it is
  on disk now; it takes no path and reads no other conversation's files. With
  no name or an unknown one it lists the saved names. It returns at most
  64 KiB, cut at a character boundary with a note naming the bytes left out,
  inside a saved-file fence that keeps the markdown byte for byte and escapes
  only its own tag. It reads without following a symlink or blocking on a
  FIFO, refuses anything but a regular file, and reads at most its cap. Only
  files whose stored name is one `save_markdown` can produce (lowercase
  letters, digits, `.` and `-`) are listed or read; an upload under such a
  name is listed too, one under any other name is not. A file `content` that
  already starts with the assistant-written line is saved with that line
  once. A
  failed read gives the model a fixed message. On a thread turn, when the
  newest saved article differs from what was saved (the author edited it),
  the engine reads it with that tool before the model runs, so the next
  revision keeps the edit. If that reread fails, a warning is logged and the
  model is told the article could not be reread. The reread is not counted
  as a save behind a "saved" claim, nor as the model's own work.
