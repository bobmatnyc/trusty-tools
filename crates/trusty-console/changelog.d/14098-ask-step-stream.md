Added

- `POST /api/console/assistants/{id}/ask` streams the ask daemon's live model
  and tool steps to a caller that sends `X-TA-Progress: 1`
  ([#14098](https://github.com/bobmatnyc/trusty-tools/issues/14098)). The answer
  is `200 application/x-ndjson`: one `{"activity": ...}` line per step (kind,
  state, a checked tool name and milliseconds only, re-encoded so nothing else
  passes), then one `{"status", "body"}` line with the plain route's status and
  body. A step still open when the ask ends is settled first: `done` after an
  answer, `failed` after any failure, including a daemon that hangs up. A
  refusal before the dial, and every request without the header, is answered
  as before.
