Fixed

- An owner ask can no longer re-save a replayed `remember` request
  ([#13543](https://github.com/bobmatnyc/trusty-tools/issues/13543)). The
  `memory_remember` text must now be a verbatim span of the owner's own message
  in the current turn, so a request seen only in the replayed window, a recall
  block, a memory read or a quoted, fenced or `>`-pasted copy writes nothing,
  and "not vegan" cannot be saved as "vegan". A refused save is a plain error
  that asks the model to quote the owner's words, so a paraphrase is a retry,
  not a lost save. `context` is gone from the ask-side save schema; `fact_key`,
  `tags` and `room` must be short single-token labels; and a `replaces` id must
  come from a read in the same turn and be the save's own slot or a text the
  owner typed in full, as whole words, so a drawer that was merely listed is
  never deleted.
  A message that is only a fenced block or `>` lines is data too; only a
  message that is one `"…"` quotation counts as the owner's words.
  A bare approval (`yes`, `y`, `ok`, `okay`, `approve`, `approved` or `sure`,
  with trailing punctuation, or `yes <token>` such as `Yes, please.`) confirms a
  pending save: when the reply before
  it asked whether to remember something (or to save it to memory), the owner's
  previous message is the text the save quotes, and the approval word itself is
  never saved, nor is one that opens a longer message.
  A `yes` to an offer such as "Should I save the draft?" stores no
  memory. A `yes` saves only the owner's own words of the one pending offer: an
  offer whose fact only a tool result held saves nothing, and the refusal tells
  the model to ask the owner to restate it. With no save pending, a bare
  `yes` saves nothing and the refusal tells the model to ask the owner to restate
  the fact. A quoted value saves when a save cue stands earlier in the same
  sentence (`Remember my wifi password is "xyz"`); a cue in another sentence or
  inside the quote does not ask for it. A fence or `>` line still needs the cue
  just before it. `Don't let me forget X` and `I don't want to forget X` save X;
  `forget X` and `I don't want you to remember X` do not. A refusal that leads
  into X with a colon or a dash (`Don't save this: X`), or points at it from the
  next clause or sentence (`Don't save this. X`, `X. Forget it.`), saves nothing,
  unless a later request asks for X.
