Changed

- The `tokens` module exposes `count_pieces`, `Counts` and `estimate_from`; `estimate_tokens` gives the same result as before. `tests/estimate.rs` asserts, from stored piece counts, that `tokens_est` is within 25% of the measured count for every format on the 2026-12-16 benchmark (#13630)
