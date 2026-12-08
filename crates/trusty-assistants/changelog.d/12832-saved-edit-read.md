Added

- A writing assistant rereads a saved article before it revises it
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)). The new
  read-only `read_saved_markdown` tool, offered wherever `save_markdown` is,
  reads one markdown file this conversation saved, by its saved name, as it is
  on disk now; it takes no path and reads no other conversation's files. With
  no name or an unknown one it lists the saved names. It returns at most
  64 KiB, cut at a character boundary with a note naming the bytes left out,
  inside the untrusted-content fence. On each turn, when the newest saved
  article's bytes differ from what was saved (the author edited it), the
  engine reads it with that tool before the model runs, so the next revision
  keeps the edit. A store or read error there is logged as a warning and the
  turn runs without the reread.
