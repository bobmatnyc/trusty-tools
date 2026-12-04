Changed
- `McpToolSet::load_only` and `McpToolSet::load_at_only` take a `grace: Option<Duration>`. With `Some`, the load stops waiting that long after the first server connects, and reports each server still starting as not usable with the grace in its reason. `None` waits for every server, as before. New: `mcp::spawn::connect_all` (#12655).
