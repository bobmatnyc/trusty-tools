Added

- `slack-mcp serve --read-details` adds `bot_id`, `subtype`, `thread_ts`, `reply_count` and `edited_ts` to read messages, `is_archived` to listed channels, and `self` (the token's user and bot ID) to a channel listing. `slack-mcp serve --no-rate-limit-retry` returns a rate limit at once as error `-32029` with `retry_after_seconds`. Without the flags every answer is unchanged (#12800).
