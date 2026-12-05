Fixed
- When a client hangs up mid-ask, the ask daemon drops the ask at once, including a model call in flight. Before, the call ran to its end and its answer was written to the turn log. The dropped ask writes nothing to the turn log, counts as abandoned, and the daemon serves the next ask (#12453).
- A dropped ask that had started also resets the daemon's shared MCP server set. Its stdio MCP servers are stopped, and the next ask starts fresh ones, so a tool call cut off mid-request never corrupts the next ask's request (#12453).
