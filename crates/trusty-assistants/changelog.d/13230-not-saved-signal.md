Fixed

- The "Not saved" line on an ask answer no longer depends on how the owner
  phrased the request ([#13230](https://github.com/bobmatnyc/trusty-tools/issues/13230)).
  "Can you remember that my locker code is 4417?", "Please keep in mind …",
  "Don't forget …", "Save my locker code: 4417." and similar requests got a
  false "saved" reply with no line. The guard now reads only the reply's save
  claim and the turn's write results: a reply that says it saved, stored,
  remembered or noted something gets the line unless a memory write succeeded.
  A `memory_remember` counts only when its result reads `stored`, so an error
  or an unreadable result counts as not saved. A reply that is only an
  acknowledgement ("Done.", "Got it.", "Will do.", "Noted.") gets the line
  unless a write, a sent email, a private invite copy or a handoff proposal
  succeeded. Any other call, such as a web search, backs no acknowledgement. A file location ("saved in Drive") is not a save claim.
  "It's already stored" answering a question is a recall and gets no line;
  answering a store request ("Remember my …", "Can you remember that …?")
  with no save, it gets the line.
