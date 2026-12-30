Fixed

- `ta handoff` flag handling (#13604). A standalone `--status`, `--result`,
  `--session`, `--resolve` or `--cancel` word after `--` is task text, as
  `--help` says; before `--` it is refused, and the refusal names the `--`
  route. A misplaced `--cancel` was not refused: it started a run whose
  task text was `--cancel <key>`. A misplaced `--session` is told it goes
  after `--status` or `--result`.
- `ta handoff --status` and `--result` exit 4 for every report that is
  `state_unavailable`, and for nothing else (#13604). `--status <key>` exited
  0. A key whose outcome is unknown and whose target cannot be read now exits
  4 for both; `--result` printed `no result` and exited 3. A failed or
  cancelled key keeps its exit codes, 0 for `--status` and 3 for `--result`,
  and its report no longer carries `state_unavailable`: the ledger states how
  it ended. The `handoff_status` tool reports such an unknown outcome as
  `unavailable`.
- A key whose outcome is unknown and that stores no session id (a tc key from
  before #13648, or any tm or Architect key) still exits 0 for `--status` and
  3 for `--result`. Both reports now carry a `note`: the outcome is unknown
  and no session is linked to the key (#13604).
- Failure-path tests for `ta handoff --status` and `--result` (#13601): a
  corrupt, truncated or unreadable ledger exits 1 and changes nothing; a
  missing tcode socket exits 4 and dispatches nothing.
- The `ta plan` finished-handoff turn no longer back-fills old handoffs
  (#13619). A tc key dispatched more than 24 hours before the tick gets no
  model turn and no target read; it is recorded as notified, with the
  reason in its `notify_intent` row. The limit is `NOTICE_MAX_AGE_HOURS`,
  the issue's proposed value, pending the owner's ruling.
