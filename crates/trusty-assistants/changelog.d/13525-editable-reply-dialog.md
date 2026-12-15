Added

- An ask reply now carries the answer's suggested reply drafts as data
  ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)). The
  daemon's reply line has a `drafts` array of `{text, source: {thread_id,
  message_ids}, flags: [{start, end, rule, match}]}`, omitted when the answer
  has no draft. A deterministic check flags commitments ("I'll"), status
  claims ("on track", "done"), deadlines ("by Friday", "tomorrow") and dates
  the turn's sources do not state, in draft text only, so quoted notification
  titles are never flagged. A turn with no source text (no successful read)
  flags every date and lists no message id or thread as the draft's source.
  Flags are shown, never applied: the text is unchanged, and nothing records
  a draft, a flag or an edit.
- A request may name the new ask kind `digest`
  ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)). A digest
  turn runs on the everyday model, and its tool registry and system prompt
  carry no `send_email`, `gmail_draft` or `propose_handoff`, for every origin,
  the owner's included, whatever the instance grants. `ask` and `brief` turns,
  and requests with no kind, keep their tools.
