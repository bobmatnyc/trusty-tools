Added

- The ask daemon sends a turn's live model and tool steps to a client that asks
  for them ([#14098](https://github.com/bobmatnyc/trusty-tools/issues/14098)).
  A request with `progress: true` gets one `{"activity": {...}}` line per step
  start and end before its reply line: the step kind (`model` or `tool`), its
  state (`running`, `done` or `failed`), the tool's name without its
  `mcp__<server>__` prefix, and milliseconds. No argument, result, question or
  model text is sent. A step cut off by an error settles as `failed`. A request
  without the field gets the reply line alone, as before.
