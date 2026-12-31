Added

- `ta settings channels get|set --assistant <id>` reads and saves one assistant's
  channel bindings through the existing channels library: validated, under a
  revision check, persisted. A save sends no message and creates no grant or
  credential; the generic `assistant` is refused (Refs #14066).
