Fixed

- A stalled Bedrock `ConverseStream` attempt now ends after 240 s, inside the 300 s SigV4 validity window, and the SDK retries it with a fresh signature, up to its default 3 attempts. The final failure is `BedrockError::Timeout`, which `is_retryable()` now reports as retryable. The bound ends when the response headers arrive, so an open stream is not cut off. Unary `Converse` keeps no attempt bound (#12677).
