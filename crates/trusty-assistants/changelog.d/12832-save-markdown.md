Added

- An assistant can save markdown into the conversation's own files with one
  new ask tool, `save_markdown`
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)). The
  model gives the text and at most a title; code names the file
  (`<title slug>.md`) and places it in `<home>/attachments/<thread>/`. It is
  the only write on the read-only ask path. It saves text only: binary data,
  images (including SVG markup anywhere in the text), other file types and
  files over 256 KiB are refused. A `path` argument is refused. One ask saves
  at most 8 files; a ninth save is refused. Each write goes to a temp file
  that is renamed into place, never through a symlink and never over an
  existing file; a save that fails on a corrupt manifest leaves no file
  behind. The file is listed with the thread's attachments, and the reply,
  and so the turn log, names every saved file with its path. A reply sentence
  that says a file was saved, written or stored, with or without a subject,
  gets a "Not saved" note for each named file of any type the turn did not
  save.
- `save_markdown` exports an existing document by name: it takes exactly one
  of `content` (text the model wrote) or `source` (a document's title or OKG
  path), and with `source` it copies the document's own file unchanged, the
  doc store's current file when there is one, so an export never holds
  retyped or stale text. A `source` is matched only against the OKG's
  documents, never used as a filesystem path; both or neither is refused.
- An ask request can name the chat thread whose file store its saves go to
  (`files_session`, a `thr_` id, ask protocol 4), and the reply lists the
  saved files (`files`). Any other value is refused as a bad request; it never
  falls back to the instance's default ask store.
- `save_markdown` refuses `content` for an existing document: when the file
  title or the text's first heading is a document's title (ignoring case,
  spacing and punctuation), or names a document the ask read through
  `okg_search`, the model gets an error telling it to pass that document as
  `source`. A `source` export starts with a short header naming the
  document's OKG path and its Notebook link, when it has one, followed by the
  document's bytes unchanged; a `content` file starts with a line saying the
  assistant wrote it.
