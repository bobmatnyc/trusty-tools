Added

- `trusty-summarizer open` (Search's `document_read`) reports each read and each summary build to `tm savings record`, for `tm savings status`. It answers first and never waits: with `tm` absent, failing or hanging, the answer is the same. It needs `CLAUDE_CODE_SESSION_ID`; without it nothing is recorded. Rows hold token counts, cost and opaque ids, never a path, title or text (#13629)
