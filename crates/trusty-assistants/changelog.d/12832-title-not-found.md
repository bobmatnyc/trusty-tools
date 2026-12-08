Fixed

- A request that names a draft by title, `Open my draft by title: Noon
  Lantern.` or `the draft titled "Noon Lantern"`, gets the engine's reply in
  place of the model's
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832), item 11):
  the document with exactly that title, its source file and its editor link,
  or that the title was not found, with the closest document titles. A
  model's generic "I don't have access" reply no longer stands. A one-word
  title is accepted on this explicit form only; a reordered or partial title
  is not found.
