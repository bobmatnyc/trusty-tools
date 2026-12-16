Security

- An ask can no longer search another assistant's index: the trusty-search tools that list or search every index (`search_all`, `list_indexes`, `search_health`, `index_status`) are no longer offered, and a search naming any `index_id` other than the pinned index, or any `project`, is refused before the call. The pinned index is the `--index` trusty-search really starts with, after the project's `.mcp.json` and `mcp.toml` overrides; with none, every search is refused (#13633).
