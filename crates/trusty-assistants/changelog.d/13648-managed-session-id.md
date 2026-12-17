Fixed

- A `ta handoff --to tc` now survives a tcode restart
  ([#13648](https://github.com/bobmatnyc/trusty-tools/issues/13648)). The
  handoff mints a UUID, stores it in its ledger intent row before it
  dispatches, and sends it to `task.run` as `managed_session_id`; tcode keeps
  that session, its result included, in trusty-memory and answers it as the
  handle. `--status`, `--result` and the `ta plan` finish turn read it with
  `session.status` alone and never create a session; an id tcode answers
  `-32007` for reads as state unavailable, unknown to tcode. A replay of a
  key that is not dispatched reads tcode by the stored id first and calls
  `task.run` only when tcode holds no run under it, so a run whose reply was
  lost runs once; that needs the instance's `project_dir`. The replay's read is `session.status`, then, when tcode
  answers `-32007`, `session.create` with the stored id and the instance's
  `project_dir`: tcode restores a `session.*` id from its boot project only,
  and finds the handoff's session in its own project this way. A session it
  just minted (`running`) holds no run, and the replay runs it under the
  same id. On an instance with no `project_dir`, a retry of an
  `outcome_unknown` key stays `outcome_unknown` and calls tcode not at all.
  Not supported yet: after a tcode restart, a status, result or
  finish read of a run that finished in a project other than tcode's boot
  project reports the state unavailable, and its finished turn is not
  posted ([#13658](https://github.com/bobmatnyc/trusty-tools/issues/13658)).
  When tcode answers the first `task.run` under another id (too old to
  honour the managed id), that id stays the handle and one warning is
  logged. When tcode refuses the id
  because trusty-memory is unavailable (retryable `-32011`), the handoff
  reports `not dispatched`, keeps the same id for the retry, and never falls
  back to a run without it. Ledger rows written before this change carry no
  id and keep the old path.
- `ta handoff <instance> --result <key>` exits 4 when the target's state
  cannot be read; it printed `state unavailable: …` and exited 0. The text is
  unchanged. The four exit codes, also in `ta handoff` help: 0 the result was
  printed, 1 unknown key, 3 no result, 4 state unavailable.
- `ta handoff <instance> --status --session <id>` exits 4 when the target's
  state cannot be read, for example when tcode answers `-32007` after a
  restart. It still prints its JSON line, with `state_unavailable` and no
  state, and says `state unavailable` on stderr. `--status <key>` still
  exits 0.
- Note on trusty-code's released changelog: its `managed_session_id`
  durability entry says "Goals, todos and approvals are not yet restored
  (#12518)". That line is out of date; the S2b restore brings them back. The
  released entry is left as written.
