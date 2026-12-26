Fixed

- A commit whose posted result was `UNKNOWN` can be reviewed again. At most 3 `UNKNOWN` results are posted for one commit; the third ends the retries.
- When the dedup claim of a posted `UNKNOWN` cannot be released, `error` says so and `run` exits non-zero.
