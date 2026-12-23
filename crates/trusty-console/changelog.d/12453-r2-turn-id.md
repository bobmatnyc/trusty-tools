Fixed
- The assistant turn history reads `ask-turns.jsonl` lines that carry the new `turn_id` field instead of skipping them as an unknown field ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453) R2). The field is accepted, not served.
