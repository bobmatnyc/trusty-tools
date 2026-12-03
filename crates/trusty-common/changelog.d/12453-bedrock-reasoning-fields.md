Breaking
- `inference::ChatMessage`, `inference::AssistantMessage` and `inference::StreamCompletion` gain a public `reasoning: Vec<ReasoningBlock>` field, and `inference::ReasoningBlock` is new. A struct literal of any of the three must now set it (`Vec::new()` for none). `ChatMessage` never serialises it; `AssistantMessage` serialises it only when non-empty (#12453).
