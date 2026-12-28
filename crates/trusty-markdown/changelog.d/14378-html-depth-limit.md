Fixed

- An HTML page nested deeper than the converter's 1,024 levels fails with `depth_limit`, which names the limit, in the library, the CLI (exit 1) and the MCP server; it was a success with the deep text missing. `trusty-summarizer-convert` must be upgraded with it (#14378)
