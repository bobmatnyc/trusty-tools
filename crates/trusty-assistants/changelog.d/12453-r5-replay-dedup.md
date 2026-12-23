Fixed

- `ta plan tick` and `ta plan run` post a crashed, unsettled slot once when two ticks replay it at the same time ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). The 10-minute replay now appends a fresh `fired` record for the same slot and key before it posts, so a second runner that wakes during the replay finds the slot in flight and posts nothing. A store may therefore hold two `fired` records for one slot: the claim and its replay.
