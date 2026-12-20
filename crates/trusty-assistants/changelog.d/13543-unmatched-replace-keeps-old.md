Changed

- A save that names an older memory the owner did not point to now saves the new
  fact and keeps the older one
  ([#13543](https://github.com/bobmatnyc/trusty-tools/issues/13543)). An older
  memory is still replaced only when it is the save's own slot or the owner
  typed its text in full. When one id on the list meets neither rule, every
  memory on the list stays, except one in the save's own slot. The save's result
  says that the older one stays, and the reply gets the line "Not replaced: I
  saved the new fact, but I didn't change or remove the older memory."
  A reply replaced by the no-Slack line, or given the Slack search line, gets
  the "Not replaced" line after it
  ([#13617](https://github.com/bobmatnyc/trusty-tools/issues/13617)).
