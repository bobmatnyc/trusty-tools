Fixed

- An ask reply that claims a save ("Stored!", "I've noted that ...", "I'll
  remember that ...") with no successful write tool call in the turn now ends
  with a plain "Not saved" line, so the owner is never told a fact was stored
  when it was not ([#13178](https://github.com/bobmatnyc/trusty-tools/issues/13178)).
  The system prompt also names the turn's write tools, read from the tool
  registry the model is given, and says a save claim needs one of them to
  succeed in this turn.
