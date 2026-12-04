Fixed

- A stalled Bedrock `Converse` or `ConverseStream` attempt now ends after 240 s, inside the 300 s SigV4 validity window, and is retried once with a fresh signature. A second stalled attempt fails as `BedrockError::Timeout`, which `is_retryable()` now reports as retryable. An open stream is not bounded: the timeout ends when the response headers arrive (#12677).
