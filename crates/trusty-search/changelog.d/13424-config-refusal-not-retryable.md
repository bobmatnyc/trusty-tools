Fixed

- A semantic query refused with `503 vector_unavailable` now answers
  `retryable: false` when the reason is `no_vector_store` or
  `no_query_vector`. Both are configuration states, so a caller that retried
  on `retryable` looped forever on a BM25-only index. `no_vectors`, which an
  embed pass fills, stays `retryable: true` (#13424).
