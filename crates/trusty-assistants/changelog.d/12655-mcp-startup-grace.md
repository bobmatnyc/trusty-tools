Fixed
- An ask no longer waits up to 10 s for a silent MCP server before its first model request. It waits 1.5 s after the first server is ready (`MCP_STARTUP_GRACE`); a server still starting then is left out of that ask, with its reason in one warning line, and is spawned again by the next ask (#12655).
