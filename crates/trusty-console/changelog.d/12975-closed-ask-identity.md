Security

- The console can no longer build an ask that names the assistant's
  typed-yes owner channel `cli`, or the owner flag without `chat`. The
  console's ask identity has three fixed states: no origin, `chat`, and the
  verified owner (`chat` plus the owner flag), which only the owner check
  picks. `cli` is no longer a console origin value; `ta ask` keeps it. No
  request bytes change (Refs #12975).
