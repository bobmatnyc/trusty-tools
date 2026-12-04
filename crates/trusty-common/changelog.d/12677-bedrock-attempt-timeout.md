Fixed

- A stalled Bedrock `ConverseStream` attempt now ends after 240 s, inside the 300 s SigV4 validity window. The SDK retries it with a fresh signature, up to its default 3 attempts, so a stalled call fails after about 12 minutes with one `BedrockError::Timeout`. That timeout is not retryable for callers, so an agent loop does not stack its own retries on the SDK's. The bound ends when the response headers arrive, so an open stream is not cut off. Unary `Converse` keeps no attempt bound (#12677).
