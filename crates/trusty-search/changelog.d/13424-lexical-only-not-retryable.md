Fixed

- A semantic query pinned to a `lexical_only` index now answers
  `503 vector_unavailable` with `reason: skipped_by_config` and
  `retryable: false`. It answered `stage_not_ready` and `retryable: true`, so a
  caller that retried never ended. The message says to register the index again
  without `lexical_only`. `meta.vector_disabled_by_config` of an unpinned search
  and the `search_semantic` refusal (MCP and `trusty-search semantic`) follow
  the same rule. The `skip_vector` message now names the config field that
  exists, `{"vector": true}`, and a query that arrives while vectors are being
  turned on stays retryable (#13424).
