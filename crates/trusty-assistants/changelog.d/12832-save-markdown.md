Added

- An assistant can save markdown into the conversation's own files with one
  new ask tool, `save_markdown`
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)). The
  model gives the text and at most a title; code names the file
  (`<title slug>.md`) and places it in `<home>/attachments/<thread>/`. It is
  the only write on the read-only ask path. It saves text only: binary data,
  images, other file types and files over 256 KiB are refused. A `path`
  argument is refused. Each write goes to a temp file that is renamed into
  place, never through a symlink and never over an existing file. The file
  is listed with the thread's attachments, and the reply, and so the turn
  log, names every saved file with its path. A reply that claims a file the
  turn did not save gets a "Not saved" note.
