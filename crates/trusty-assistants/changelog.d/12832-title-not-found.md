Fixed

- A request that looks up a draft by title, `Open my draft by title: Noon
  Lantern.` or `the draft titled "Noon Lantern"`, gets the engine's reply
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832), item 11).
  When no document has exactly that title, the reply says so and names the
  closest document titles, in place of the model's answer. When the document
  exists and the model's answer names neither its source file nor its editor
  link, the reply gives both, in place of the answer. When the answer already
  names one of them, the answer stays and the missing one is added. A
  request to build or revise, such as `Revise my draft titled "Noon
  Lantern"`, is no lookup: the model's answer stays as before. A model's
  generic "I don't have access" reply to a lookup no longer stands. A
  one-word title is accepted on the explicit form only; a reordered or
  partial title is not found.
