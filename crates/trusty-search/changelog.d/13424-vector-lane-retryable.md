Fixed

- A semantic query refused with `503 vector_unavailable` now reports
  `retryable: false` for `no_vector_store` and `no_query_vector`. Both are
  configuration states that no retry clears. `no_vectors` stays retryable
  (Refs #13424).
