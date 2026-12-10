Fixed

- The ask save guard now reads the owner's request as well as the reply
  ([#13178](https://github.com/bobmatnyc/trusty-tools/issues/13178)). A turn
  that asks to remember, note, store or record a fact, or corrects a fact
  about the owner or the assistant ("Correction: my name is Ann, not Bea."),
  ends with the "Not saved" line when no `memory_remember` succeeded, whatever
  the reply says: "Noted.", "Done — your locker code is saved." and "already
  stored" no longer pass unflagged. "Save this ..." is backed by a successful
  `save_markdown` or `memory_remember`. A question ("Do you remember ...?",
  "What do you remember about ...?") or "save" in another sense ("save me
  time") asks for no write and is unchanged, as is a correction of the task's
  input ("Correction: use this newer ledger ... Revise the brief."). Plain and
  thread asks both apply it.
