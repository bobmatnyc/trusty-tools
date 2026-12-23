Added
- A thread ask times each step: the MCP load, the model loop, each tool call, each post-model settle step and the thread-file write. An ask over 60 s logs one warn line, `ask steps: total_ms=<n> slowest=<name> ms=<n>`, with no question or reply text; the full step list logs at debug (refs [#13419](https://github.com/bobmatnyc/trusty-tools/issues/13419))
