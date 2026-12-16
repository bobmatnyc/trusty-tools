Added

- `ta handoff <instance> --cancel <key>` stops a dispatched handoff at its
  target once and records it
  ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)). tm is
  stopped with `session_stop`, which leaves the session resumable; tc with
  `session.cancel`. A `cancel_intent` row is written before the call and a
  `cancelled` row after it. A cancelled key reads `cancelled` in `--status`
  and is never dispatched or replayed again, by `ta handoff` or `ta approve`.
  A proposed, declined, failed or finished key is refused with a reason and
  nothing is sent or written; an unknown key exits non-zero. A re-run after a
  crash reads the target first and never cancels twice.
