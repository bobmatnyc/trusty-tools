Added

- A markdown file that opens with a YAML front-matter block (`---` on line 1
  through a closing `---`) now indexes that block as its own chunk, headed by
  its `title:` value the way `#` heading chunks are headed, so a search can
  match a document by its front-matter title. The chunk covers exactly the
  front-matter lines, and every later chunk keeps its real line numbers. A
  file without front matter, or with an unclosed block, chunks as before.
  Existing indexes pick this up on their next reindex (Refs #13627).
