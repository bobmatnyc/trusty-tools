Added

- An assistant can own a skill: a directory `<instance home>/skills/<name>/`
  holding `skill.toml` (name, description, native tools, `[config]`) and
  `instructions.md` ([#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)).
  On the ask path its tools join that assistant's registry and its
  instructions join that assistant's system prompt; a home with no such
  directory gets neither. A manifest that does not parse, carries an unknown
  key, or names a tool outside the compile-time catalog (today only
  `get_train_schedule` and `get_train_alerts`) disables that whole skill and
  is logged. The repo ships Izzie's `metro-north` unit under
  `content/agents/trusty-agents/agents/izzie/skills/metro-north/`.
- `get_train_schedule` marks each departure and arrival time `live` or
  `scheduled` from the feed's own fields (`scheduled` only where the feed
  flags the stop `NO_DATA`), reports the feed delay, and skips stops the feed
  marks `SKIPPED`. A failed feed fetch names its cause, for example
  `HTTP 403 Forbidden`, and says it is not an empty timetable.
