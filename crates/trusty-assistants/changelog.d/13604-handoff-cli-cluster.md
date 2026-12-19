Fixed

- `ta handoff` flag handling (#13604). A standalone `--status`, `--result`,
  `--session`, `--resolve` or `--cancel` word after `--` is task text, as
  `--help` says; before `--` it is refused, and the refusal names the `--`
  route. A misplaced `--cancel` was not refused: it started a run whose
  task text was `--cancel <key>`. A misplaced `--session` is told it goes
  after `--status` or `--result`. `--status <key>` now exits 4 when
  `--result` does: the key has a handle and its target could not be read.
  It exited 0. A key with no handle, or a cancelled key, still exits 0.
- Failure-path tests for `ta handoff --status` and `--result` (#13601): a
  corrupt, truncated or unreadable ledger exits 1 and changes nothing; a
  missing tcode socket exits 4 and dispatches nothing.
- The `ta plan` finished-handoff turn no longer back-fills old handoffs
  (#13619). A tc key dispatched more than 24 hours before the tick gets no
  model turn and no target read; it is recorded as notified, with the
  reason in its `notify_intent` row. The limit is `NOTICE_MAX_AGE_HOURS`,
  the issue's proposed value, pending the owner's ruling.
