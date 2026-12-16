Fixed

- A `ta handoff --to tc` now survives a tcode restart
  ([#13648](https://github.com/bobmatnyc/trusty-tools/issues/13648)). The
  handoff mints a UUID, stores it in its ledger intent row before it
  dispatches, and sends it to `task.run` as `managed_session_id`; tcode keeps
  that session, its result included, in trusty-memory and answers it as the
  handle, so `--status`, `--result` and the `ta plan` finish turn read it
  after a restart. A replay of a key that is not dispatched reads tcode by
  the stored id first and calls `task.run` only when tcode holds no such
  session, so a run whose reply was lost runs once. When tcode refuses the id
  because trusty-memory is unavailable (retryable `-32011`), the handoff
  reports `not dispatched`, keeps the same id for the retry, and never falls
  back to a run without it. Ledger rows written before this change carry no
  id and keep the old path.
- `ta handoff <instance> --result <key>` exits 4 when the target's state
  cannot be read; it printed `state unavailable: …` and exited 0. The text is
  unchanged. An unknown key still exits 1, and a key with no result exits 3.
- Note on trusty-code's released changelog: its `managed_session_id`
  durability entry says "Goals, todos and approvals are not yet restored
  (#12518)". That line is out of date; the S2b restore brings them back. The
  released entry is left as written.
