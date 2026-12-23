Added

- `POST /api/console/assistants/{id}/plans` takes an optional
  `origin_thread`, the chat thread whose card asks for the plan, and passes it
  to `ta plan add --origin-thread` only when the body has it
  ([#13112](https://github.com/bobmatnyc/trusty-tools/issues/13112)). A value
  that is not 1 to 64 of `A-Z a-z 0-9 _ -` is a 400 before `ta` runs.
  Install order: install `ta` before, or together with, this console; an
  older `ta` refuses `--origin-thread`, so a create that carries the field
  fails until `ta` is updated. A create without it works with any `ta`.
- `GET /api/console/assistants/{id}/turns` serves each scheduled turn with
  `plan`, the plan id parsed from its run thread's key `plan_<id>@<slot>`.
