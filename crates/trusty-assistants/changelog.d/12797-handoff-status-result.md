Added

- `ta handoff <instance> --status <key>` prints one JSON line with the key's
  ledger record (proposed, declined, dispatched, failed or outcome_unknown,
  and when it was resolved) and, once dispatched, the target's live state
  ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)).
  `--result <key>` prints a finished trusty-code run's summary, or
  `not finished` with the state. A declined, failed or outcome_unknown key,
  a trusty-code run that ended other than `finished` (failed, cancelled,
  deadline_exceeded, turn_cap_exceeded), or an unknown trusty-code status
  word prints `no result` or `unknown state` with that state and the `ta`
  process exits 3 (escaping the error for the terminal keeps that status);
  such a run's summary is never printed as its result, and `--status` omits
  `finished` for an unknown word. Both read tm `session_activity` or tcode
  `session.status` only: they dispatch nothing and write no ledger. An
  unknown key exits non-zero. `--session <id> --to tm|tc` in place of the key
  reads an existing tm or tc session. A tm session has no per-task end, so
  `--result` for tm reports its state and says no per-task output exists.
  `--status`, `--result`, `--session` or `--resolve` anywhere but directly
  after the instance (for example `ta handoff izzie --to tc --status k1`) is
  refused with a non-zero exit and starts no task.
