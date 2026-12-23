Fixed

- `ta plan tick` re-reads a plan just before posting its claimed slot ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). A `ta plan delete` or `ta plan pause` that landed after the claim no longer fires the turn; the slot is settled `failed` with a cancelled reason, so neither the 10-minute retry nor a restart posts it, and a resumed plan fires at its next slot. A failed re-read posts nothing either: the slot is settled `failed` like a failed post, or, when the store cannot be written, is left for the retry, which checks again.
