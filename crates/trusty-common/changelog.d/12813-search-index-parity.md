Fixed
- tm and trusty-code now register one trusty-search index per root in every case (#12813). `search_index::ensure_project_indexed*` registers a git worktree BM25+KG-only for every caller (new `index_skips_vector`), so the vector setting no longer depends on which tool registers the worktree first.
- The collision fallback for a taken basename is the new `collision_fallback_index_id` (the checkout path digest), which trusty-search's `search.project.ensure` uses too. A failed `search.indexes.list` during that recovery now registers nothing instead of minting a second id.
- New `search_index::SEARCH_INDEX_ENV` (`TRUSTY_INDEX`), the variable both tools export into the MCP servers they spawn.
