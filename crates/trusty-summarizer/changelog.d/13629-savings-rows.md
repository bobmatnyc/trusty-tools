Added

- `trusty-summarizer` reports to `tm savings record`, for `tm savings status`: one full read as the baseline for each session and document version (`open`, Search's `document_read`), minus every answer of `open`, `read`, `find` and `summarize`, and the cost of each summary `open` builds. It answers first and never waits: with `tm` absent, failing or hanging, the answer is the same. It needs `CLAUDE_CODE_SESSION_ID`; without it nothing is recorded. Rows hold token counts, cost and opaque ids, never a path, title or text (#13629)
