Changed
- `trusty-architect-il ilio` matches `ilio.py` at the Architect freeze `2b2096bf06` (#12294, T20 slice 2): a `remind:` line in the loose form `[<task>] [at=]<ts> [every=14d] <note>` is read as the strict `<task> at=<ts> [every=14d] "note"` (the task defaults to the block's own), and a note over 160 characters is cut at a sentence or word instead of refused.
- The `IL-REJECT REMIND` form reject names the `at=` shapes and the loose form, and is no longer cut at 200 characters.
- In a `new:` line, a backslash-n in `detail=` is a newline and `~~~` is a code fence; a `new:` D or A refused for a command outside a copy block adds `; in a new: line ~~~ is a fence, backslash-n a newline`.
- `ilio check` and `ilio apply` refuse a bad `new:` or `act:` line, and an unchanged `pct` with progress in `done:`, on stdout as `IL-REJECT <code> <field>: <detail>` (codes `APPLY`, `LONG`, `OPTS`, `PCT-STALE`; one line per bad line, `new[2]` when a field repeats) with exit 1, instead of `ilio: <msg>` on stderr with exit 2 (#12294, slice 2b).
- An unchanged `pct` with progress in `done:` is accepted when the task already stores a `remaining`.
- The `IL-REJECT PCT` reject names the bad value: `an integer 0-100, got '105'`.
