Added

- `McpToolSet::unconnected`, `McpToolSet::load_at_only_within` and
  `McpToolSet::merged_with` let a long-lived caller retry the servers whose
  spawn or handshake failed and fold them into the set it holds, without
  re-spawning the servers already connected
  ([#14134](https://github.com/bobmatnyc/trusty-tools/issues/14134)).
