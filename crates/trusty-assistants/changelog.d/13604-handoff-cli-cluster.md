Fixed

- `ta handoff` flag handling (#13604). A standalone `--status`, `--result`,
  `--session` or `--resolve` word after `--` is task text, as `--help`
  says; before `--` it is still refused, and the refusal names the `--`
  route. A misplaced `--session` is told it goes after `--status` or
  `--result`. `--status <key>` whose target cannot be read now exits 4,
  as `--result` does, instead of 0.
- Failure-path tests for `ta handoff --status` and `--result` (#13601): a
  corrupt, truncated or unreadable ledger exits 1 and changes nothing; a
  missing tcode socket exits 4 and dispatches nothing.
- The `ta plan` finished-handoff turn no longer back-fills old handoffs
  (#13619). A tc key dispatched more than 24 hours before the tick gets no
  model turn and no target read; it is recorded as notified, with the
  reason in its `notify_intent` row. The limit is `NOTICE_MAX_AGE_HOURS`,
  the issue's proposed value, pending the owner's ruling.
