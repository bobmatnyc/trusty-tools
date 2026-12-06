Fixed

- The `chat` Bedrock client (`BedrockProvider`, `bedrock` feature) now bounds each `ConverseStream` attempt at 240 s, with the same policy and code path as the `inference` Bedrock adapter. A stalled stream is retried with a fresh signature, up to the SDK's default 3 attempts, and then fails with an error that says `ConverseStream timed out` instead of an expired-signature error (#12677).
