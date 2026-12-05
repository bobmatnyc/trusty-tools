Fixed

- A roster agent whose `tools:` line grants an MCP server (`mcp__trusty-memory`) now keeps that server's `mcp__<server>__<tool>` tools in tcode; a grant of one server never reaches another server's tools (#12707).
- An MCP server whose name contains `__` or starts or ends with `_` is reported as not usable and is not connected, because its composed tool names would read as another server's (#12707).
- A delegate's `bash` call with no `timeout_secs` is no longer killed at 120 s when the run deadline is longer; its default timeout is the run deadline less 60 s, and never under 120 s (#12707).
- A `bash` call cut off by the agent loop's deadline no longer leaves its processes running: dropping the call kills the command's whole process group (#12707).
