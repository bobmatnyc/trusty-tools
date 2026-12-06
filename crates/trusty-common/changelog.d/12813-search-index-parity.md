Fixed
- tm and trusty-code now register one trusty-search index per root in every case (#12813). `search_index::ensure_project_indexed*` registers a git worktree BM25+KG-only for every caller (new `index_skips_vector`), so the vector setting no longer depends on which tool registers the worktree first.
- When the basename id names another tree, a failed `search.indexes.list` during the collision recovery now registers nothing instead of minting a second id. An index tm already registered for the root under its registry id is adopted, as before.
- New `search_index::SEARCH_INDEX_ENV` (`TRUSTY_INDEX`), the variable both tools export into the MCP servers they spawn.
