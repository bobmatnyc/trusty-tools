Added

- `POST /api/console/assistants/{id}/ask` returns the engine's reply drafts as an optional `drafts` field, unchanged: `[{text, source: {thread_id, message_ids}, flags: [{start, end, rule, match}]}]`. The key is absent when the engine sent none ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)).
