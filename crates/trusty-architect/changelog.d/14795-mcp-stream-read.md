Performance
- The Architect MCP server reads `mcp-replies.jsonl`, `codex-threads.jsonl` and `codex-redirects.jsonl` one line at a time instead of reading each whole file into memory, and frees the buffer of a request over 64 KiB once it is answered. An idle session's server no longer keeps several copies of a large record as its footprint. Answers and the wire format are unchanged.
