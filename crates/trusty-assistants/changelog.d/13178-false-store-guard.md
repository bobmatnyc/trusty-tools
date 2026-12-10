Fixed

- An ask reply that claims a save ("Stored!", "I've noted that ...", "I'll
  remember that ...") with no successful write tool call in the turn now ends
  with a plain "Not saved" line, so the owner is never told a fact was stored
  when it was not ([#13178](https://github.com/bobmatnyc/trusty-tools/issues/13178)).
  A claim to have stored or remembered a fact needs a successful
  `memory_remember`: beside only a saved Markdown file it ends with a "Not
  stored" line instead.
- The ask system prompt names the turn's write tools once, read from the tool
  registry the model is given, and says a save claim needs one of them to
  succeed in this turn. The static "your tools are read-only" line, which
  contradicted the memory writes an owner-channel turn holds, is gone, and the
  personal and CTO instruction templates now say "Never claim you stored, sent
  or filed anything that no tool did in this turn." Existing instance
  instruction files are not rewritten.
