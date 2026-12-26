Fixed

- `trusty-architect-instructions` follows the current `instructions.py` again (#14222):
  - a source that cites the harness's compaction summary is refused, not recorded as the owner's words;
  - an unknown `cite.channel` or `role` is refused by name with the allowed values;
  - the missing-sources refusal names the field;
  - `dispose` accepts a pasted shell transcript that contains a `?`.
