Added

- `ta handoff <instance> --cancel <key>` stops a dispatched handoff at its
  target once and records it
  ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)). tm is
  stopped with `session_stop`, which leaves the session resumable; tc with
  `session.cancel`. A `cancel_intent` row is written before the call and a
  `cancelled` row after it. A cancelled key reads `cancelled` in `--status`
  and is never dispatched or replayed again, by `ta handoff` or `ta approve`.
  The command exits zero only when the key ends cancelled: cancelled now, or
  already cancelled. A proposed, declined, failed or finished key is refused
  with a reason and nothing is sent or written; it and an unknown key exit
  non-zero, so a caller can tell nothing was cancelled. A re-run after a
  crash reads the target first and never cancels twice.
  `ta handoff --result` and the `handoff_status` tool report a cancelled key
  as `no result` with state `cancelled`, through one shared check; `--result`
  exits 3 for it, as for a declined or failed key.
