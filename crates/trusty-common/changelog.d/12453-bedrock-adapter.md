Fixed
- The Bedrock adapter keeps a reply's `reasoningContent` blocks (reasoning text with its signature, and encrypted `redactedContent`) from both `chat` and `chat_stream`, and sends them back unchanged, ahead of the turn's text and tool use, when that assistant turn is replayed. Before, they were dropped on parse (#12453).
