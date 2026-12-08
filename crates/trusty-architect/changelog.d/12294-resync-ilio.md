Changed
- `trusty-architect-il ilio` matches `ilio.py` at the Architect freeze `2b2096bf06` (#12294, T20 slice 2): a `remind:` line in the loose form `[<task>] [at=]<ts> [every=14d] <note>` is read as the strict `<task> at=<ts> [every=14d] "note"` (the task defaults to the block's own), and a note over 160 characters is cut at a sentence or word instead of refused.
- The `IL-REJECT REMIND` form reject names the `at=` shapes and the loose form, and is no longer cut at 200 characters.
- In a `new:` line, a backslash-n in `detail=` is a newline and `~~~` is a code fence; a `new:` D or A refused for a command outside a copy block adds `; in a new: line ~~~ is a fence, backslash-n a newline`.
