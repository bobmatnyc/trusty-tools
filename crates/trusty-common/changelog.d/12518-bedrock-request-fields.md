Added

- `BedrockAdapter::chat_with_fields` and `chat_stream_with_fields` send a JSON object as Converse `additionalModelRequestFields` (for example an `anthropic_beta` list); a non-object is refused before any AWS call. `chat` and `chat_stream` are unchanged (#12518).

- `inference::bedrock::{MIN_CACHEABLE_TOKENS, estimate_tokens, estimate_tools_tokens}` expose the cache-point size floor and its estimates, so a caller can tell a marker it forces will not be sent; the floor is unchanged (#12518).
