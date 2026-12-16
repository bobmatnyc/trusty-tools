Security

- An ask now saves to memory only when the current message asks for it and
  states what is saved
  ([#13543](https://github.com/bobmatnyc/trusty-tools/issues/13543)). A past
  "remember X" replayed from the window or the thread no longer writes a
  memory again, also when the current message asks to save something else or
  uses a save word for its task ("Save my draft"). A `memory_remember` call is
  refused when the turn carries no current text, when its text asks for no
  save, correction or forget, when the saved text's words, and every number
  in it, are not in the message, or when it holds a word that the replayed
  history, a recalled older turn, the saved goals and commitments shown to
  the model, or a memory read earlier in the same turn holds and the message
  does not ("send the email to Ann" no longer saves a replayed or recalled
  "Ann is vegan", nor one an open commitment or a `memory_list` or
  `memory_recall` result holds). A read drawer lends its words only to a
  save that names it in `replaces`; any other read lends only its label
  words, never a value word. So "Remember my airline is Delta now.", "...is
  United" and "...aisle seats on United too" save in the wording of a listed
  "Preferred airline: United", while a save that adds a read's value to a
  stated fact, merges or copies read drawers, or borrows the value of a
  drawer it does not replace is refused. A plain read line is checked per
  fact. A save is also refused
  when the turn's memory reads cannot be gathered. The saved text and its context are each
  checked on their own. The reply tells the owner to say "remember ..." in
  the message. Text with multibyte punctuation no longer stops the check, and
  a sentence also ends at "…" and at full-width "？", "！", "。" and "；". `memory_forget`, `memory_list` and the tool set a turn is
  offered are unchanged.
