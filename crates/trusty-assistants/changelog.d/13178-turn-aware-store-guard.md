Fixed

- The ask save guard now reads the owner's request as well as the reply
  ([#13178](https://github.com/bobmatnyc/trusty-tools/issues/13178)). A turn
  that asks to remember, note, store or record a fact ("Remember that my
  locker code is 4417."), or corrects one with a single personal fact
  ("Correction: my name is Ann, not Bea."), ends with the "Not saved" line
  when no `memory_remember` succeeded, whatever the reply says: "Noted.",
  "Done — your locker code is saved." and "already stored" no longer pass
  unflagged. "Save this ..." is backed by a successful `save_markdown` or
  `memory_remember`. A question ("Do you remember ...?"), "save" in another
  sense ("save me time"), a task instruction ("Remember to mention ...",
  "Remember what I said ...", "Note the date ... and fix it.") and a
  correction of the task's input ("Correction: I meant the April ledger ...
  Revise the brief.") ask for no write and are unchanged. Plain and thread
  asks both apply it.
