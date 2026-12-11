Fixed

- The "Not saved" line on an ask answer no longer depends on how the owner
  phrased the request ([#13230](https://github.com/bobmatnyc/trusty-tools/issues/13230)).
  "Can you remember that my locker code is 4417?", "Please keep in mind …",
  "Don't forget …", "Save my locker code: 4417." and similar requests got a
  false "saved" reply with no line. The guard now reads only the reply's save
  claim and the turn's write results: a reply that says it saved, stored,
  remembered or noted something gets the line unless a memory write succeeded.
  A `memory_remember` counts only when its result reads `stored`, so an error
  or an unreadable result counts as not saved. A bare "Noted." now counts as a
  claim.
