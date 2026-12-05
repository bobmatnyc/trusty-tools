Fixed

- A roster agent whose `tools:` line grants an MCP server (`mcp__trusty-memory`) now keeps that server's `mcp__<server>__<tool>` tools in tcode; a grant of one server never reaches another server's tools (#12707).
- A delegate's `bash` call with no `timeout_secs` is no longer killed at 120 s when the run deadline is longer; its default timeout follows the run deadline (#12707).
