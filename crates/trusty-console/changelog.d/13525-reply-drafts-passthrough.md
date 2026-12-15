Added

- `POST /api/console/assistants/{id}/ask` returns the engine's reply drafts as an optional `drafts` field, unchanged: `[{text, source: {thread_id, message_ids}, flags: [{start, end, rule, match}]}]`. The key is absent when the engine sent none ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)).
- The ask route accepts `"kind": "digest"` and forwards it to the daemon at protocol 2, so the engine runs the turn with no send, draft-creating or handoff tool; any other `kind` is `400` `bad_kind` and never dialled ([#13525](https://github.com/bobmatnyc/trusty-tools/issues/13525)).
