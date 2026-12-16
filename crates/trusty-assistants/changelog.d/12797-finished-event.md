Added

- The `ta plan run` tick posts one thread turn to the owning instance when a
  keyed tc handoff finishes
  ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)). The
  turn names the key, the target's state and its result text, and goes to an
  event thread with the new `handoff_finished` origin, which is not an owner
  channel and gets the read-only tool set. A `notify_intent` row is written
  before the post and a `notified` row after it; a repeat tick, or a re-run
  after a crash, never posts a second turn. An unfinished, cancelled,
  resolved, failed or unknown-outcome key, a tm or Architect key, and a
  proposal post nothing and write nothing. A target whose state cannot be
  read is left for the next tick; a failed post leaves the `notify_intent`
  for the next tick. The runner reads tc `session.status` only and holds no
  client that dispatches, cancels or sends. `ta plan install-agent` writes
  the installer's `TRUSTY_MPM_SOCKET` into the plist when it is set.
- #12797: `ta handoff --result` and the `handoff_status` tool read a proposed key as `proposed`, whatever handle it carries, instead of `unknown state`. Exit codes are unchanged.
