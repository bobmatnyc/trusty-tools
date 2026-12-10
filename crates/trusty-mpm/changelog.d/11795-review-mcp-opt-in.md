Changed

- A default tm session now starts three tm MCP servers, `trusty-memory`, `trusty-search` and `trusty-mpm`; `trusty-review` is opt-in. Opt in with `tm mcp add trusty-review -- trusty-review serve --stdio` (add `--project` for one project). A host seeded by an earlier release keeps its `trusty-review` entry until `tm mcp remove trusty-review` (refs [#11795](https://github.com/bobmatnyc/trusty-tools/issues/11795))
