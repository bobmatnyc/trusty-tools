Breaking
- `build::cancel_reply` takes a `lookup` that returns `Result<String, E>` and returns the new `BuildError::Lookup` when the lookup fails or its text is not a JSON list; no audit row is written and the server answers 500, so a failed lookup is no longer logged as a refused cancel (#12302).
