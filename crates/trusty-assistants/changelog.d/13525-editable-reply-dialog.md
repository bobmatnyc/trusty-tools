Added

- An ask reply now carries the answer's suggested reply drafts as data
  ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)). The
  daemon's reply line has a `drafts` array of `{text, source: {thread_id,
  message_ids}, flags: [{start, end, rule, match}]}`, omitted when the answer
  has no draft. A deterministic check flags commitments ("I'll"), status
  claims ("on track", "done"), deadlines ("by Friday", "tomorrow") and dates
  the turn's sources do not state, in draft text only, so quoted notification
  titles are never flagged. Flags are shown, never applied: the text is
  unchanged, and nothing records a draft, a flag or an edit.
