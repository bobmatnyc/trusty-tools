Fixed

- An operator abort during an in-place reactivate over the daemon socket now
  rolls the session record back off `Active` in the route itself, instead of
  leaving it `Active` until the runtime reaper marks it stopped.
  `mpm.managed.reactivate` is marked cancel-on-hangup, and the mark and its
  rollback task now start in one task so no drop point can strand the record.
  The rollback for a departed caller no longer runs inside a `tracing::warn!`
  argument, where a disabled WARN level skipped it.
- The rollback runs as soon as the caller goes, not when the index steps end,
  so the runtime reaper never records a death for an aborted reactivate. A
  rollback only undoes its own attempt: a later reactivate of the same record
  is left `Active`.
- A rename or a pending decision written while an in-place reactivate waits
  no longer blocks its rollback: the attempt is tracked by an in-memory token
  that only a write off `Active` ends, not by the record's activity stamp. A
  rollback that writes nothing now says it did not roll back and why, instead
  of reporting "rolled back to Active".
- `tm` prints one line before an in-place reactivate that may wait for the
  daemon to restore the project index, so a long wait does not look like a
  hang (Refs #12019).
