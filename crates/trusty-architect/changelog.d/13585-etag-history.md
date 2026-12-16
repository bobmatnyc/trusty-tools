Performance
- `GET /api/<coll>` checks the ETag before it builds anything: while the list memo is unchanged, a matching `If-None-Match` is a 304 that reads no doc, and a repeated poll (the history view included) gets the memoised body. A body is memoised under the list memo's own settle, age and invalidate-on-write contract, and never for a view with an open task (#13585).
