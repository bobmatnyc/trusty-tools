Fixed
- An MCP server tcode spawns for a project now receives `TRUSTY_INDEX`, the trusty-search index the daemon confirmed for the project root, as tm's session spawn exports it (#12813). With no confirmed index the variable is not set; a value configured for the server wins.
