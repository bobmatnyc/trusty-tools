Changed
- `send_email` is registered only when the assistant's `[grants]` table holds `send_email = "approve"`; the default is off, and the approval flow is unchanged. Event and unknown-origin turns stay read-only. An instance that relied on `send_email` needs the row (#12453).
