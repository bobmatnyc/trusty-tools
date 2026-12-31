//! Static tool descriptors returned by `tools/list`.
//!
//! Why: the JSON schemas for all 18 MCP tools are long but mechanical; keeping
//! them in a dedicated file makes it easy to update a single tool's description
//! or input schema without touching any dispatch logic.
//! What: exports `tool_descriptors()` which returns the full `serde_json::Value`
//! array consumed by the `tools/list` handler in `dispatch`.
//! Test: `tools_list_returns_all_tools`, `test_tools_list_response`,
//! `tools_list_returns_five_search_tools`, and
//! `per_lane_tool_descriptions_carry_when_to_use_hooks` in `tests.rs`.

use serde_json::Value;

/// Static metadata for `tools/list`. Keep in sync with `call_tool` in `mod.rs`.
///
/// Why: listing tools separately from their implementation allows the MCP
/// client to introspect the full tool catalogue without triggering any daemon
/// calls.
/// What: returns a `Value::Array` containing one descriptor object per
/// registered tool. Each object has `name`, `description`, and `inputSchema`.
///
/// #6317: the literal array below is the base; the read tools that answer an
/// unresolvable index with a directory get `index_id` dropped from `required`
/// and both descriptions annotated by
/// [`super::index_directory::annotate_directory_tools`], which reads the same
/// const the dispatcher does so the two cannot drift.
/// Test: `test_tools_list_response` asserts every required tool is present and
/// carries an `inputSchema`; `directory_tools_drop_required_index_id` covers
/// the annotation.
pub fn tool_descriptors() -> Value {
    let mut defs = serde_json::json!([
        // Issue #138 — per-lane MCP tools. Tool descriptions are
        // first-class LLM prompts: each one opens with "when to use",
        // gives concrete fit/don't-fit examples, states the cost, and
        // explains the failure mode (STAGE_NOT_READY). The legacy
        // `search` tool is preserved below as a back-compat alias.
        {
            "name": "search_lexical",
            "description": "Find code by exact symbol name, regex, or literal string. Equivalent to a fast ripgrep on the indexed codebase. Use this FIRST for any query where the user mentions a specific identifier (function name, struct name, file name) or a literal phrase. Best for: `apply_archive_downrank`, `pub fn main`, `\"TODO: refactor\"`, filename globs like `*.toml`. Don't use for: conceptual queries like \"how does authentication work\" — use `search_semantic` instead. Always available on any indexed project. Cheapest tool in this family.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "query"],
                "properties": {
                    "index_id":         { "type": "string", "description": "Target index id (from `list_indexes`)" },
                    "query":            { "type": "string", "description": "Exact symbol, regex, or literal phrase" },
                    "top_k":            { "type": "integer", "default": 10 },
                    "mode":             { "type": "string", "enum": ["code", "text", "data"], "description": "Unset: no file-type penalty (every file type ranks on relevance). \"code\": prose 0.1x, data 0.2x; \"text\" and \"data\" prefer their own file type." },
                    "exclude_archived": { "type": "boolean", "default": false },
                    "branch_files":     { "type": "array", "items": { "type": "string" } },
                    "branch_boost":     { "type": "number" },
                    "branch":           { "type": "string" },
                    "path_prefix":      { "type": "string", "description": "Restrict results to chunks whose file path starts with this prefix, applied before top_k truncation (issue #3401)." },
                    "repos":            { "type": "array", "items": { "type": "string" }, "description": "Restrict results to chunks whose file path names one of these repos as a path segment (issue #3401)." },
                    "compact":          { "type": "boolean", "default": false, "description": "Return only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason` per hit. Drops `content` and the KG/ranking metadata, halving the tokens a hit costs (issue #7676). Use it for symbol lookups, where you read the file afterwards anyway." }
                },
                "examples": [
                    { "index_id": "trusty-tools", "query": "apply_archive_downrank" },
                    { "index_id": "trusty-tools", "query": "pub fn main" },
                    { "index_id": "trusty-tools", "query": "TODO: refactor" }
                ]
            }
        },
        {
            "name": "search_semantic",
            "description": "Find code by meaning, not by literal text. Uses embedding-based similarity to retrieve chunks that semantically match the query, even when the query words don't appear in the code. Ranks by vector similarity alone: no BM25 lane, no fusion and no exact-match floor, and each hit's `score` is its similarity (#13406). Best for: \"code that handles JWT verification\", \"the place that does community detection\", \"how does the embedder batch requests\". Don't use for: exact symbol lookups (use `search_lexical`) or finding callers of a known function (use `search_kg`). Requires Stage 2 (embeddings) to be ready on the index — returns a STAGE_NOT_READY error with a `suggested_tools` retry hint if not. Medium cost.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "query"],
                "properties": {
                    "index_id":         { "type": "string" },
                    "query":            { "type": "string", "description": "Conceptual query — meaning, not literal text" },
                    "top_k":            { "type": "integer", "default": 10 },
                    "mode":             { "type": "string", "enum": ["code", "text", "data"], "description": "Unset: every file type. A set mode can only filter file types, never scale a score: the score is the vector similarity (#13406)." },
                    "exclude_archived": { "type": "boolean", "default": false },
                    "path_prefix":      { "type": "string", "description": "Restrict results to chunks whose file path starts with this prefix, applied before top_k truncation (issue #3401)." },
                    "repos":            { "type": "array", "items": { "type": "string" }, "description": "Restrict results to chunks whose file path names one of these repos as a path segment (issue #3401)." },
                    "compact":          { "type": "boolean", "default": false, "description": "Return only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason` per hit. Drops `content` and the KG/ranking metadata, halving the tokens a hit costs (issue #7676). Use it when you want to locate code and then read the file." }
                },
                "examples": [
                    { "index_id": "trusty-tools", "query": "code that handles JWT verification" },
                    { "index_id": "trusty-tools", "query": "the place that does community detection" }
                ]
            }
        },
        {
            "name": "search_kg",
            "description": "Explore code structure from a known seed — either a chunk_id (from a previous search result) or a symbol name. Returns chunks connected to the seed via `calls`, `called_by`, `contains`, `inherits` edges. Best for: \"what calls `validate_token`\", \"what does `Authenticator` use internally\", impact analysis before a refactor. Don't use for: free-text discovery (use `search_semantic`) or initial entry-point finding (use `search_lexical` first). Requires Stage 3 (symbol graph) to be ready. Returns empty if the seed is not in the index. Cheap once you have a seed. Optional `refine_query`: provide a longer natural-language description to rerank and filter the expanded neighbourhood by semantic relevance — useful when the seed chunk is correct but you want only the most relevant callers/callees (issue #147).",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "query"],
                "properties": {
                    "index_id":      { "type": "string" },
                    "query":         { "type": "string", "description": "Seed: a symbol name or chunk_id from a previous result" },
                    "top_k":         { "type": "integer", "default": 10 },
                    "mode":          { "type": "string", "enum": ["code", "text", "data"], "description": "Unset: no file-type penalty (every file type ranks on relevance). \"code\": prose 0.1x, data 0.2x; \"text\" and \"data\" prefer their own file type." },
                    "refine_query":  { "type": "string", "description": "Optional: rerank and filter expanded KG neighbours by cosine similarity to this natural-language description. Neighbours below the 0.4 cosine threshold are dropped. Omit to use default KG expansion without filtering." },
                    "path_prefix":   { "type": "string", "description": "Restrict results to chunks whose file path starts with this prefix, applied before top_k truncation (issue #3401)." },
                    "repos":         { "type": "array", "items": { "type": "string" }, "description": "Restrict results to chunks whose file path names one of these repos as a path segment (issue #3401)." },
                    "compact":       { "type": "boolean", "default": false, "description": "Return only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason` per hit. Drops `content` and the KG/ranking metadata, halving the tokens a hit costs (issue #7676). Note it drops `calls` and `inherits_from`, so leave it off when the edges are what you came for." }
                },
                "examples": [
                    { "index_id": "trusty-tools", "query": "validate_token" },
                    { "index_id": "trusty-tools", "query": "Authenticator", "refine_query": "callers that handle token refresh in the auth middleware" }
                ]
            }
        },
        {
            "name": "search_all",
            "description": "When in doubt, use this. Runs the full hybrid pipeline (lexical + semantic + KG expansion) and merges results via RRF. More expensive than the targeted tools but catches edge cases. Use when: your query has both literal symbols AND conceptual phrasing (\"find the `AuthValidator` that handles refresh tokens\"), or when you've tried the targeted tools and they didn't surface what you need. Always available; gracefully degrades to whatever lanes are ready. Index selection has THREE tiers, in strict precedence order (issue #5213): an explicit `index_id` wins; otherwise this session's pinned index is used if one is set (issue #1373), and cross-project fan-out is NOT reached; only an unpinned session with no `index_id` fans out across every registered index. If the pinned index has not been built yet the call fails with INDEX_NOT_READY — call `list_indexes` and pass an explicit `index_id` that exists.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "index_id":         { "type": "string", "description": "Target index id (from `list_indexes`). Omitting it falls back to this session's pinned index when one is set, and only fans out across every index when there is no pin (issue #5213)" },
                    "query":            { "type": "string" },
                    "top_k":            { "type": "integer", "default": 10 },
                    "mode":             { "type": "string", "enum": ["code", "text", "data"], "description": "Unset: no file-type penalty (every file type ranks on relevance). \"code\": prose 0.1x, data 0.2x; \"text\" and \"data\" prefer their own file type." },
                    "exclude_archived": { "type": "boolean", "default": false },
                    "full_content":     { "type": "boolean", "default": false, "description": "Fan-out path only: include full chunk content in each hit" },
                    "branch_files":     { "type": "array", "items": { "type": "string" } },
                    "branch_boost":     { "type": "number" },
                    "branch":           { "type": "string" },
                    "serial":           { "type": "boolean", "default": false, "description": "Legacy fan-out only (issue #2845): force per-index searches to run one at a time instead of the bounded-concurrency default. Safety valve for memory/CPU-constrained hosts." },
                    "max_fanout_concurrency": { "type": "integer", "description": "Legacy fan-out only (issue #2845): cap how many per-index searches run concurrently for this call, overriding the daemon default. Ignored when `serial` is true." },
                    "path_prefix":      { "type": "string", "description": "Restrict results to chunks whose file path starts with this prefix, applied before top_k truncation (issue #3401)." },
                    "repos":            { "type": "array", "items": { "type": "string" }, "description": "Restrict results to chunks whose file path names one of these repos as a path segment (issue #3401)." },
                    "compact":          { "type": "boolean", "default": false, "description": "Return only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason` per hit, plus `index_id` on the fan-out path. Drops `content` and the KG/ranking metadata, halving the tokens a hit costs (issue #7676). It overrides `full_content`, which asks for the opposite." }
                },
                "examples": [
                    { "index_id": "trusty-tools", "query": "AuthValidator that handles refresh tokens" },
                    { "query": "cross-project fan-out — reached only in an UNPINNED session" },
                    { "query": "fan-out forced serial", "serial": true }
                ]
            }
        },
        {
            "name": "search",
            "description": "Unified hybrid search (BM25+vector+KG+RRF) with mode-aware ranking (issue #77). The optional `mode` parameter (\"code\" | \"text\" | \"data\") picks the file-type penalty matrix. Unset, no file-type penalty applies (#11349). code prefers source (prose 0.1x, data 0.2x); text prefers prose docs (source 0.5x, data 0.3x); data prefers structured data (source 0.3x, prose 0.3x). Set `exclude_archived: true` to drop archived/deprecated/legacy chunks entirely instead of downranking them (issue #74). Supports branch-aware scoring via branch_files/branch_boost/branch (issue #122). Exact-match floor (issue #7675): when the query names a literal — an explicitly quoted string, a single identifier carrying an underscore, `::` or a camelCase boundary, a bare filename like `session_mcp_scope.rs`, or an issue reference like `#7675` — every chunk carrying that literal is ranked above every chunk that does not, declaration first and live before archived, and the semantic lanes only order the remainder. An unquoted multi-word phrase is a conceptual query and earns no floor; quote it to ask for it literally. `meta.exact_match_floor` reports whether the floor applied and `meta.exact_match_literal` the text it matched, while `meta.exact_match_degraded` says the lane could not run at all — an absent floor never means the literal is absent. A query naming no literal, or one that occurs nowhere in the corpus, ranks exactly as before. Replaces the legacy `search_code` tool name.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "query"],
                "properties": {
                    "index_id": { "type": "string" },
                    "query": { "type": "string" },
                    "top_k": { "type": "integer", "default": 10 },
                    "mode": {
                        "type": "string",
                        "enum": ["code", "text", "data"],
                        "description": "Ranking mode. Unset: no file-type penalty. \"code\" prefers source, \"text\" prose docs, \"data\" structured data."
                    },
                    "exclude_archived": {
                        "type": "boolean",
                        "default": false,
                        "description": "Drop archived/deprecated/legacy chunks (paths like _archive/, archive/, _deprecated/, old/, .archive/; #[deprecated]; .archived/DEPRECATED markers) instead of downranking them."
                    },
                    "branch_files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Files modified on current git branch (relative to index root). Boosted in results."
                    },
                    "branch_boost": {
                        "type": "number",
                        "description": "Score multiplier for branch files (default 1.5, range 1.0-3.0)."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Branch name; daemon will compute branch_files via git if branch_files is absent."
                    },
                    "path_prefix": {
                        "type": "string",
                        "description": "Restrict results to chunks whose file path starts with this prefix, matched at a path-segment boundary (\"foo\" will not also match a sibling \"foobar\" directory). Accepts either a root-relative path or the absolute form seen in a prior result's `file` field. Applied during candidate selection in every retrieval lane (BM25, vector, grep, KG) BEFORE top_k truncation, so a scoped match is never lost to the cutoff (issue #3401). Composes with `repos` (AND)."
                    },
                    "repos": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Restrict results to chunks whose file path names one of these repos as a path segment. Same pre-truncation guarantee as `path_prefix` (issue #3401)."
                    },
                    "compact": {
                        "type": "boolean",
                        "default": false,
                        "description": "Return only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason` per hit. Drops `content` (the snippet already carries it), `id` and `file` (both derivable from `path` and the line range), and the KG/ranking metadata. Cuts a hit to roughly half its tokens (issue #7676). Use it whenever you want to locate code and then read the file; leave it off when you need full chunk bodies or the call graph in the response."
                    }
                }
            }
        },
        {
            "name": "index_file",
            "description": "Add or update one file in an index. The reply carries `indexed` and `chunks` (#8976). A write that produced no chunks answers `indexed: false` with `reason`: `empty_file` (blank content), `too_large` (JSON above the window ceiling), `no_chunks` (content the chunker could not split), or `minified` (JavaScript read as minified, skipped as the reindex skips it; #14864). A tombstone answers `indexed: true`, `chunks: 0`, `removed: true`.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "path", "content"],
                "properties": {
                    "index_id": { "type": "string" },
                    "path":     { "type": "string" },
                    "content":  { "type": "string" }
                }
            }
        },
        {
            "name": "remove_file",
            "description": "Remove a file's chunks from an index",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "path"],
                "properties": {
                    "index_id": { "type": "string" },
                    "path":     { "type": "string" }
                }
            }
        },
        {
            "name": "list_indexes",
            "description": "List all registered indexes on this daemon",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "create_index",
            "description": "Register a new (empty) index. The reindex that populates it refuses any tree over the daemon's file-count / total-byte budget (TRUSTY_MAX_INDEX_FILES, default 50000; TRUSTY_MAX_INDEX_BYTES, default 2 GiB) rather than silently truncating it — narrow a large tree with exclude_globs.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "root_path"],
                "properties": {
                    "id":        { "type": "string" },
                    "root_path": { "type": "string" },
                    "follow_links": {
                        "type": "boolean",
                        "description": "Dereference symlinks during the index walk. Default false (do not follow) — the safe choice for roots containing symlinks that escape the tree. Set true to index vendored / monorepo-aliased subtrees reached via a symlink."
                    },
                    "exclude_globs": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Glob patterns to exclude from the walk, on top of the built-in ignores (.gitignore, node_modules, .git, target, dist, build, ...). Use this to bring an oversized tree under the index budget, e.g. [\"**/fixtures/**\", \"**/*.generated.ts\"]."
                    },
                    // #12936: forwarded to search.index.create.
                    "extra_extensions": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "File extensions to index beyond the built-in source list, without the leading dot, e.g. [\"sql\"]. Default none. Set at registration only: re-registering an existing index with another list answers extra_extensions_applied: false and changes nothing."
                    },
                    // #11903: the #11655 size caps, forwarded to search.index.create.
                    "source_file_max_bytes": {
                        "type": "integer",
                        "description": "Largest source or text file the index admits, in bytes. Default 1048576 (1 MiB); accepts 1 up to 268435456 (256 MiB). A larger file is skipped and listed in skipped_files as exceeds_size_limit. Set at registration only: re-registering an existing index with other caps answers size_caps_applied: false and changes nothing. Out of range is refused with invalid_size_cap."
                    },
                    "office_file_max_bytes": {
                        "type": "integer",
                        "description": "Largest pdf, docx, pptx, xls, xlsx or xlsm file the index admits, in bytes. Default 10485760 (10 MiB); accepts 1 up to 268435456 (256 MiB). Same registration-only and invalid_size_cap rules as source_file_max_bytes."
                    }
                }
            }
        },
        {
            "name": "search_similar",
            "description": "Find chunks semantically similar to a given file/function via HNSW (issue #31)",
            "inputSchema": {
                "type": "object",
                "required": ["file"],
                "properties": {
                    "file":     { "type": "string" },
                    "function": { "type": "string" },
                    "top_k":    { "type": "number" },
                    "index":    { "type": "string" }
                }
            }
        },
        {
            "name": "search_health",
            "description": "Diagnose this session's search back-end (issue #5264). \
                            Reports which daemon answered — base URL, version, index \
                            and chunk counts — so a healthy daemon that is not YOUR \
                            daemon is visible, and separates 'nothing is listening' \
                            from 'answered badly' from 'healthy but this project is \
                            not indexed'. Branch on `healthy`, not on the call \
                            succeeding; every non-ok status carries a `remediation`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "index_id": { "type": "string" }
                }
            }
        },
        {
            "name": "delete_index",
            // #6422: the destructive default, and the opt-out beside it.
            "description": "Delete a registered index and all its on-disk data. \
                            Pass delete_data: false to deregister the index only \
                            and leave its corpus on disk for a later \
                            re-registration.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id"],
                "properties": {
                    "index_id":    { "type": "string" },
                    "delete_data": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "reindex",
            "description": "Trigger a full reindex of a collection (async, returns immediately)",
            "inputSchema": {
                "type": "object",
                "required": ["index_id"],
                "properties": {
                    "index_id":  { "type": "string" },
                    "root_path": { "type": "string" }
                }
            }
        },
        {
            "name": "index_status",
            "description": "Get stats for an index (chunk count, root path)",
            "inputSchema": {
                "type": "object",
                "required": ["index_id"],
                "properties": {
                    "index_id": { "type": "string" }
                }
            }
        },
        {
            "name": "list_chunks",
            "description": "Paginated enumeration of every chunk in an index (issue #54). \
                            Two modes: offset/limit (stable order by file, start_line) for \
                            shallow paging, or cursor paging via `after` (issue #1325) for \
                            deep/bulk enumeration. Pass the response's `next_cursor` back as \
                            `after` to fetch the next page in O(page) time (an indexed seek) \
                            instead of the O(offset) scan that times out on large indexes. \
                            `next_cursor` is null once the corpus is exhausted. \
                            Pass `path_prefix` to enumerate one file or directory in a \
                            single call, with no seed cursor (issue #7677).",
            "inputSchema": {
                "type": "object",
                "required": ["index_id"],
                "properties": {
                    "index_id": { "type": "string" },
                    "offset":   { "type": "integer", "default": 0 },
                    "limit":    { "type": "integer", "default": 100 },
                    "after":    { "type": "string", "description": "Forward cursor (a chunk id, typically the previous page's next_cursor). When set, offset is ignored." },
                    "path_prefix": { "type": "string", "description": "Enumerate only the chunks under this path prefix, matched at a path-segment boundary (\"foo\" will not also match a sibling \"foobar\" directory). Accepts a root-relative path or the absolute form a search hit's `file` carries. The filter runs before paging, so `total` and `next_cursor` describe the scoped set. Use it to read one file's outline in a single call instead of seeding a cursor from a search hit (issue #7677)." }
                }
            }
        },
        {
            "name": "get_call_chain",
            "description": "Annotated call tree for a function entry point (issue #76). \
                            Returns plain-text prose with the entry function's signature, \
                            Why/What doc lines, its depth-1 callees with full source, and \
                            its depth-1 callers as signatures only. LLMs read this prose \
                            tree more reliably than JSON. Entry point accepts an exact \
                            symbol name, a case-insensitive fuzzy substring, or a \
                            `file:line` reference; the most-connected match wins ties.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id", "entry_point"],
                "properties": {
                    "index_id":       { "type": "string" },
                    "entry_point":    { "type": "string", "description": "Function name, fuzzy substring, or file:line" },
                    "direction":      { "type": "string", "enum": ["both", "outgoing", "callers"], "default": "both" },
                    "max_depth":      { "type": "integer", "minimum": 1, "maximum": 4, "default": 2 },
                    "include_source": { "type": "boolean", "default": true, "description": "Embed full source at depth <= 1" }
                }
            }
        },
        {
            "name": "grep",
            "description": "Search indexed files using regex/literal patterns with ripgrep-compatible options. \
                            Greps the on-disk bytes of files the index already knows about, so no \
                            re-embedding occurs and line numbers are exact. Supports regex or fixed-string \
                            matching, case folding (-i), context windows (-A/-B/-C), include globs, \
                            multiline mode, files-with-matches (-l), invert (-v), and word-regexp (-w). \
                            Omitting `index_id` searches the session's pinned project index; \
                            it fans out across every registered index ONLY when the session has \
                            no pin. Pass `index_id` explicitly to search a different project.",
            "inputSchema": {
                "type": "object",
                "required": ["pattern"],
                "properties": {
                    "pattern":            { "type": "string", "description": "Regex (default) or literal when fixed_strings=true" },
                    "index_id":           { "type": "string", "description": "Optional index id. Omitted, this resolves to the session's pinned project index (#1373) — NOT a fan-out. Only a session with no pin falls back to sweeping every registered index." },
                    "case_insensitive":   { "type": "boolean", "default": false, "description": "-i / --ignore-case" },
                    "context":            { "type": "integer", "description": "-C: equal before/after context, overrides context_before/context_after" },
                    "context_before":     { "type": "integer", "description": "-B: lines of context before each match" },
                    "context_after":      { "type": "integer", "description": "-A: lines of context after each match" },
                    "glob":                { "type": "string", "description": "--include glob, matched against the index-relative path (e.g. '**/*.rs'). A glob with no '/' matches by basename at any depth ('grep.rs' finds 'a/b/grep.rs'); a glob WITH a '/' is anchored at the index root, so 'src/**/*.rs' will not reach 'crates/x/src/y.rs' — use '**/src/**/*.rs'. An absolute path works too, so a `file` value copied from a search result can be pasted verbatim. When you pass a glob the response carries a `meta` object: `glob_matched_files: 0` means the glob excluded every file, NOT that the pattern is absent (#7674)." },
                    "multiline":          { "type": "boolean", "default": false, "description": "Let `.` span newlines" },
                    "fixed_strings":      { "type": "boolean", "default": false, "description": "-F: treat pattern as literal" },
                    "files_with_matches": { "type": "boolean", "default": false, "description": "-l: return one path per matching file" },
                    "invert_match":       { "type": "boolean", "default": false, "description": "-v: return lines that do NOT match" },
                    "word_regexp":        { "type": "boolean", "default": false, "description": "-w: require word boundaries" },
                    "max_results":        { "type": "integer", "default": 100, "description": "Hard cap on returned matches (alias: max_count)" },
                    "max_count":          { "type": "integer", "description": "Alias for max_results (ripgrep --max-count parity)" }
                }
            }
        },
        {
            "name": "chat",
            "description": "Ask a natural-language question about the indexed codebase. \
                            Automatically searches for the top_k most relevant chunks and \
                            sends them as context to an OpenRouter LLM (default model: \
                            anthropic/claude-haiku-4.5). Returns {answer, sources, model}. \
                            Requires OPENROUTER_API_KEY env var on the daemon, or an \
                            `api_key` field in the request.",
            "inputSchema": {
                "type": "object",
                "required": ["index_id"],
                "properties": {
                    "index_id": { "type": "string" },
                    "message":  { "type": "string", "description": "User question (alias: question)" },
                    "question": { "type": "string", "description": "User question (alias: message)" },
                    "history":  { "type": "array", "items": { "type": "object" } },
                    "model":    { "type": "string", "description": "OpenRouter model id (default: anthropic/claude-haiku-4.5)" },
                    "top_k":    { "type": "integer", "description": "Number of context chunks (default: 5)", "default": 5 },
                    "api_key":  { "type": "string", "description": "Fallback OpenRouter API key when OPENROUTER_API_KEY env is unset" }
                }
            }
        },
        {
            "name": "console_metrics",
            "description": "Return a ConsoleMetricsReport with daemon health and index aggregate \
                            statistics (index_count, warm_boot_degraded, index list with \
                            id/root_path/size_bytes/last_used_unix). \
                            Used by the trusty-console dashboard metrics poller (epic #1104).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        },
        {
            "name": "typeahead",
            "description": "Fast per-keystroke autocomplete suggestions for an index. \
                            Default mode (lexical) runs BM25 only — no ONNX call, <30 ms — \
                            and is safe to call on every keystroke. \
                            Set mode=blended for richer semantic+KG suggestions on a \
                            debounced trigger (100–300 ms after the user stops typing). \
                            Returns up to `limit` hits (default 6, max 25), each tagged with \
                            `source` (\"lexical\", \"semantic\", or \"kg\"), a `label` \
                            (function/symbol name or file basename), `path`, `start_line`, \
                            `score`, and a 7-line `snippet`. \
                            Empty or whitespace `query` returns an empty list (200, not an error).",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "index_id": { "type": "string", "description": "Target index id (from list_indexes)." },
                    "query":    { "type": "string", "description": "Prefix or partial symbol/phrase to complete." },
                    "limit":    { "type": "integer", "default": 6, "description": "Max suggestions (1–25, default 6)." },
                    "mode":     {
                        "type": "string",
                        "enum": ["lexical", "blended"],
                        "default": "lexical",
                        "description": "lexical (default, fast, per-keystroke) or blended (debounced, semantic+KG)."
                    }
                },
                "examples": [
                    { "index_id": "trusty-tools", "query": "rrf_fuse" },
                    { "index_id": "trusty-tools", "query": "auth", "limit": 10, "mode": "blended" }
                ]
            }
        }
    ]);
    // #6317: an unpinned read tool answers an omitted index_id with a directory,
    // so the schema must let a client send the call without one.
    super::index_directory::annotate_directory_tools(&mut defs);
    // #7493: every result-returning tool advertises the byte ceiling's two
    // knobs, from the same list the dispatcher enforces them from.
    super::byte_cap::annotate_capped_tools(&mut defs);
    // #9168: the read tools that take one index also accept `project`, from the
    // same list the dispatcher resolves it for.
    super::project::annotate_project_tools(&mut defs);
    // #9258: the lexical-lane pair on every search tool.
    super::lexical_args::annotate(&mut defs);
    // #7434: the multi-root mutation's descriptor lives beside its arm.
    if let Some(list) = defs.as_array_mut() {
        list.push(super::index::add_root_descriptor());
        // #10110: the batch removal, likewise beside its arm.
        list.push(super::index::remove_files_descriptor());
        // #10551: the embed-only resume, likewise beside its arm.
        list.push(super::index::embed_missing_descriptor());
        // #10531: find-or-create a tm project's index, likewise beside its arm.
        list.push(super::index::ensure_project_descriptor());
        // #13630: the one document read, beside its arm.
        list.push(super::document_read::descriptor());
    }
    defs
}

/// `tools/list` descriptors with the session's pinned index advertised (#1373).
///
/// Why: when `trusty-search serve --index <id>` pins the session to one
/// project index, the LLM should not have to call `list_indexes` and guess
/// which index to pass — it routinely picks the wrong one (usually the
/// persistent `claude-mpm` index). Advertising the pin in the schema makes
/// `index_id` optional and tells the model exactly what it defaults to, so a
/// bare `search`/`grep` resolves to the session's own project index.
/// What: returns [`tool_descriptors`] verbatim when `pinned` is `None`
/// (backward-compatible); when `Some(id)`, for every tool whose `inputSchema`
/// has an `index_id` property it (1) removes `index_id` from the `required`
/// array (the pin supplies the default) and (2) appends a note to the
/// `index_id` property description naming the pinned default.
/// Test: `pinned_descriptors_make_index_id_optional` and
/// `pinned_descriptors_annotate_index_id` in `tests_tools_list.rs`;
/// `tool_descriptors_pinned_none_is_unchanged` pins the no-op case.
pub fn tool_descriptors_pinned(pinned: Option<&str>) -> Value {
    let mut defs = tool_descriptors();
    let Some(id) = pinned else {
        return defs;
    };
    // #4715: the pin can name an index that has not been built yet. Say so in
    // the schema so the model knows the retryable error exists before it hits
    // one, and knows the answer is "use grep/find now", not "give up".
    let note = format!(
        "Defaults to this session's pinned project index ('{id}') when omitted. \
         If that index has not been built yet the call fails with INDEX_NOT_READY \
         (retryable) rather than an unknown-index error — fall back to grep/find \
         and retry later."
    );
    if let Some(tools) = defs.as_array_mut() {
        for tool in tools.iter_mut() {
            let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut) else {
                continue;
            };
            // Only touch tools that actually accept an `index_id`.
            let has_index_id = schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|p| p.contains_key("index_id"));
            if !has_index_id {
                continue;
            }
            // (1) Drop `index_id` from `required` — the pin supplies it.
            if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
                required.retain(|v| v.as_str() != Some("index_id"));
            }
            // (2) Annotate the `index_id` property description with the default.
            if let Some(prop) = schema
                .get_mut("properties")
                .and_then(Value::as_object_mut)
                .and_then(|p| p.get_mut("index_id"))
                .and_then(Value::as_object_mut)
            {
                let base = prop
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("Target index id");
                // Normalise the join so the result reads "<base>. <note>" with
                // exactly one separating period+space, whether or not `base`
                // already ends in a period (avoids the ".." double-period bug).
                let base = base.trim_end().trim_end_matches('.');
                prop.insert(
                    "description".to_string(),
                    Value::String(format!("{base}. {note}")),
                );
            }
        }
    }
    defs
}
