# trusty-search

Machine-wide, blazingly fast hybrid code search service. Single install per machine,
serves multiple named indexes (one per project) via HTTP daemon and MCP server.

> **Coordination:** Shared library patterns, consistent conventions, and CI/CD configuration for this project are managed by [trusty-common](../trusty-common). See that repo's CLAUDE.md for cross-project guidelines.

## Project Goals

- **Machine-wide service**: one install (`cargo install trusty-search`), one daemon
  per machine, serves all projects on the box
- **Multiple named indexes**: each project registers an `IndexId`; one daemon manages
  all of them concurrently
- **Hybrid search**: BM25 (lexical) + HNSW vector (semantic) + Knowledge Graph
  expansion, fused via Reciprocal Rank Fusion (RRF, k=60, parameter-free)
- **Query-type routing**: classify intent (Definition / Usage / Conceptual / BugDebt /
  Keyword / Unknown) and route to optimal weighting before searching
- **MCP server**: stdio for Claude Code integration (#9542 retired HTTP/SSE)
- **Zero cold-start**: HNSW stays hot (Duration::MAX cool-after), LRU embedding cache
  (256 entries) skips re-embedding on repeated queries
- **Native multi-request**: `Arc<SearchAppState>`, concurrent reads via `RwLock`
  — many concurrent socket callers never block each other
- **Zero dependency on trusty-memory**: bundles its own storage layer
  (redb + usearch + fastembed) — `cargo install trusty-search` works standalone

## Architecture

```
Machine-wide service (single install, one daemon per machine)
  └── IndexRegistry: DashMap<IndexId, Arc<IndexHandle>>
        └── IndexHandle
              ├── CodeIndexer: Arc<RwLock<HnswIndex>> (usearch) — concurrent reads
              │     ├── parse_and_embed_files()  — runs outside write lock (parse + embed)
              │     └── commit_parsed_batch()    — holds write lock only for redb+HNSW commit
              ├── BM25Builder: per-query, built from chunk corpus
              ├── KnowledgeGraph: Arc<SymbolGraph> (petgraph, tree-sitter derived)
              ├── FileWatcher: notify-debouncer-mini, 500ms debounce
              └── QueryCache: Arc<Mutex<LruCache<QueryHash, Vec<f32>>>> — skip embedding on repeat
```

### Query Pipeline

1. **Classify intent**: `QueryClassifier` (sub-ms regex) →
   `Definition / Usage / Conceptual / BugDebt / Keyword / Unknown`
2. **Route weights**: `alpha` (vector), `beta` (BM25), `use_kg_first`
3. **Search**: 4×top_k HNSW candidates + per-query BM25 index over chunk corpus
4. **Fuse**: Reciprocal Rank Fusion (k=60, parameter-free)
5. **KG expand**: 1–2 hop `callers_of` / `callees_of` via `SymbolGraph`,
   scored at 70% of trigger chunk's RRF score
6. **Return**: compact (7-line snippet) or full chunk

### Query Intent → Routing Weights

| Intent      | alpha (vector) | beta (BM25) | use_kg_first |
|-------------|----------------|-------------|--------------|
| Definition  | 0.3            | 0.7         | false        |
| Usage       | 0.5            | 0.5         | true         |
| Conceptual  | 0.7            | 0.3         | false        |
| BugDebt     | 0.1            | 0.9         | false        |
| Keyword     | 0.6            | 0.4         | false        |
| Unknown     | 0.6            | 0.4         | false        |

`Keyword` (#9027) is a single bare word such as `authentication`. It keeps
`Unknown`'s routing in every lane; only the reported label differs.

**Dated test reports (#12809).** For a Conceptual query with effective mode
`All`, a chunk of a test report takes a 0.5 factor before the `top_k` cut
(`core/indexer/test_report.rs`). A test report has a folder named in
`[search].test_report_dirs`, a `YYYY-MM-DD` date in its file name, and a prose
extension. The archive factor does not multiply on top: the stronger one counts.

### CodeChunk

```rust
pub struct CodeChunk {
    pub id: String,                       // "{path}:{start}:{end}" — collision-safe
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
    pub function_name: Option<String>,
    pub score: f32,
    pub compact_snippet: Option<String>,  // 7-line snippet for token-efficient output
    pub match_reason: String,             // "hybrid", "hybrid+kg", "bm25", "vector", "fallback:ripgrep"
}
```

### Socket API (JSON-RPC 2.0, single daemon, multi-index)

**Audience**: integrators (e.g. trusty-agents, trusty-console) calling the
daemon.

The daemon serves JSON-RPC 2.0 on its Unix socket only and binds no TCP port
(#9214). The method table is `service::socket::METHODS`
(`src/service/socket.rs`); each `service::rpc::*` module documents its methods
and the retired HTTP route each one replaced. The endpoint catalogue below
still names each body by that former route; the socket method carries the same
request and response body.

**Transport conventions**:

- **Socket**: `service::socket::socket_path()` resolves it; trusty-common's
  `search_rpc` client derives the same path. The socket is `0600` in a `0700`
  directory, and the daemon checks the peer uid.
- **Frame budget**: `service::socket::MAX_FRAME_BYTES` (64 MiB) in both
  directions.
- **Error response**: a refusal is a JSON-RPC error whose `data` is the JSON
  body below, with its `error` field a machine-readable code. The status named
  below maps to the JSON-RPC code (`404` = the index exists nowhere, `503` =
  exists but cannot serve this request, `500` = internal error).

  **Index-scoped error contract (#5061, #5068).** Every index-scoped endpoint
  reports the same daemon state the same way, because they all render it through
  one builder (`service/server/degraded.rs`). Two fields are present on every
  such body and are the ones to branch on:

  - `index_id` — the index the verdict is about.
  - `retryable` — `true` when waiting or retrying can succeed, `false` when it
    never will without operator action. Never absent; do not treat an absent
    value as either.

  | `error` | Status | `retryable` | Meaning |
  |---|---|---|---|
  | `unknown index: <id>` | 404 | — | Absent from the hot registry, the cold store, AND the failed set. Permanent. |
  | `index_not_resident` | 503 | `true` | Registered and built, cold-parked by `TRUSTY_MAX_RESIDENT_INDEXES`. Carries `restore_via` — see below. |
  | `index_restore_failed` | 503 | `false` | Restore permanently failed (blocked volume, missing `root_path`). Restart the daemon or re-register. |
  | `index_loading` | 503 | `true` | A lazy load is in flight; also carries `retry_after_secs`. A refused `index-file`, `remove-file`, `search.index.files.remove` or unpark also carries `reindex_deferred` (#14185): `true` means the daemon queues one reindex after the load, and that reindex brings the change in: the file on disk holds the pushed content, or every removed path is proven deleted. `false` means the change was not applied and must be sent again after the load, and `message` says so: the pushed content is not what the file on disk holds, a removal names a file still on disk or one whose deletion is not proven (such as under an empty root), a path is outside the index, the root is away, or the index is serve-only (adds `reason: "serve_only"`). No refused change is remembered. |
  | `embedder_initializing` | 503 | `true` | Retry once `/health` reports `embedder: "ready"`. |
  | `index_corpus_unavailable` | 503 | yes/no | The durable corpus cannot answer. Two producers, one field set: it failed to OPEN (#4087, `failure_kind` per the #4333 classification, `retryable` mirroring `transient`), or it opened and then failed a READ (#6043, #5917 — `failure_kind: "read_failed"`, `retryable: true`). Every corpus-backed endpoint reports a read failure this way: `search`, `chunks`, `grep` (per-index and global), and `call_chain`. Each used to answer it as something else — `200 {"results": []}`, an empty page, `200 {"matches": [], "total": 0}`, and `404 entry point not found` for a symbol that exists. The global `POST /search` fan-out is the one exception by design: it still answers `200` so one broken index cannot fail the sweep, and reports the drop as `corpus_read_failed_indexes_skipped` (the read-failure sibling of `corpus_failed_indexes_skipped`). |
  | `index_migration_in_progress` | 503 | `true` | A schema migration is rebuilding this index's corpus (#6581). M005 empties the corpus and re-chunks it in batches, so every read still succeeds and simply finds nothing — answering would report a mid-rebuild corpus as a genuine miss. Carries `failure_kind: "migrating"` and `transient: true`. Reported by `search`, `chunks`, `grep` (per-index and global), `call_chain`, `graph/neighbors`, and the `graph` ingest, which refuses before it persists. `GET /indexes/:id/status` and `GET /health` deliberately still answer, so a caller can find out why the rest are refusing. The global `POST /search` fan-out also still answers `200` and reports the drop as `migration_in_progress_indexes_skipped`. |
  | `vector_unavailable` | 503 | per `reason` | Semantic lane cannot serve this query — see `POST /indexes/:id/search`. |
  | `contrib_not_merged` | 503 | earned | `POST /indexes/:id/graph` only (#5505). The contributed graph was stored durably (`persisted: true`, plus `producer` / `replaced` / `reason`) but could not be folded into the serving graph, so it is not queryable yet. One unreadable `kg_contrib` row fails the whole load, so `blocking_producer` names the row to fix when one is to blame: `retryable` is `true` only when no row is implicated or when the blocker is THIS producer's row (a re-send replaces it), and `false` when another producer's row is the blocker — retrying then fails identically forever. |

  `restore_via` on `index_not_resident` names `POST /indexes/{id}/search`.
  `search`, `index-file`, and `remove-file` all RELOAD a cold-parked index
  themselves (#5349), so none of them returns `index_not_resident` at all — a
  cold-but-not-failed index is loaded and the request served, and only a load
  that fails produces a verdict (`index_restore_failed`, `index_loading`, or
  `embedder_initializing`). `status`, `chunks`, and `grep` report the state
  truthfully but cannot clear it themselves; any of the three reloading
  endpoints does, after which they answer normally.

  **The MCP surface relays this contract as data (#5350).** A `503` whose body
  is a JSON object with an `error` field becomes a structured MCP error rather
  than a prose string: `tools/call` puts the daemon body verbatim in `_meta`
  under `error_code: "INDEX_UNAVAILABLE"`, and the bare-method form puts it in
  `error.data` under JSON-RPC code `-32012`. Two fields are added and nothing
  is removed or rewritten — `error_code` (the MCP-level family) and
  `http_status` — so `error`, `index_id`, `retryable`, `restore_via`, `reason`,
  `transient`, and `stages` read exactly as the HTTP table above describes
  them. A `503` with no JSON body, or any other status, still reaches the
  caller as the plain transport error it always did. Since #9168 the bridge
  (`trusty-search serve`) reaches the daemon only over its Unix socket: the
  `503` body arrives as the refusal's `data` member and is relayed unchanged,
  and every MCP error names the daemon socket rather than a URL. The read
  tools that take one index also accept an optional `project` (name,
  `owner/repo`, or path), resolved by the daemon's `search.project.resolve`;
  a miss answers `PROJECT_UNRESOLVED` (bare-method code `-32014`) carrying the
  daemon's `candidates`.

#### Endpoint catalogue

##### `GET /health`

Liveness + readiness probe. Used by `trusty-search status`, `trusty-search doctor`,
and external process detectors (trusty-agents) to decide whether to spawn their own
daemon.

- **Request body**: none.
- **Response 200**:
  ```json
  { "status": "ok", "version": "0.1.0", "indexes": 3 }
  ```
  - `status`: `"ok"` normally; `"degraded"` when at least one registered index
    has a failed search lane (issue #1870) OR at least one index's file
    watcher was refused because its root is network-mounted (issue #3408 —
    see `indexes_watcher_network_degraded` below).
  - `version`: `CARGO_PKG_VERSION` of the running binary.
  - `indexes`: number of indexes currently registered in the in-memory registry.
  - `indexes_populated` / `indexes_empty` / `total_chunks` (#4839): registration
    is not population. `indexes` and `warmboot_summary.indexes_loaded` count
    SLOTS — a deployment where 220 of 222 indexes held zero chunks reported
    `222/222` and `status: ok` while a consuming application returned empty
    context for 44 days. These three count from the DURABLE corpus (the
    in-memory map reads 0 after idle eviction). An index whose count is
    UNKNOWN rather than zero — corpus failed to open, count unreadable, or its
    lock was contended for this poll — is excluded from both counters, so
    `indexes_populated + indexes_empty <= indexes`; the shortfall is the honest
    signal. An empty-but-walked index is not itself a fault and does not force
    `degraded` — `indexes_stuck_empty` (#4680) covers the genuinely broken case.
  - `indexes_stuck_mid_walk` (#5336): registered indexes whose lexical walk
    STARTED and was then abandoned — the reindex task panicked, was cancelled,
    or returned early, leaving `stages.lexical` frozen at `in_progress` with
    nothing driving the index. On every other field, and on
    `GET /indexes/:id/status`, that is indistinguishable from a genuine
    multi-minute reindex. Liveness is read from the index's own
    mutual-exclusion permit, which the reindex runner takes before it flips the
    stage and releases only when its task ends, so a running reindex is never
    counted here. Partitions with `indexes_stuck_empty` (#4680, the
    never-walked cohort) on whether a walk ever started — an index is counted by
    at most one. Non-zero forces `status: "degraded"`. Surfacing only: nothing
    retries it, because a partial walk may have committed chunks and the cause
    that killed the first walk would likely kill the retry. Clear it with
    `POST /indexes/:id/reindex`.
  - `chat_available` (#9030): `true` only when a chat provider exists - a
    reachable local Ollama / LM Studio server or an OpenRouter key - the same
    detection (`SearchAppState::chat_provider_available`) that makes
    `search.chat` answer "no chat provider available". It means
    "`search.chat` would not refuse with 503"; it never fills the
    provider cell, so an early poll cannot lock the choice in. A per-request
    `api_key` can still get chat when it is `false`. Fails closed: `false` with
    no provider, and `false` when resolution takes over 2 s. Additive, always
    present; the console passes the `search.health` body through unchanged.
  - `indexes_stage_failed_ids` (#6688): the ids behind
    `warmboot_summary.indexes_stage_failed`, so a consumer can act on the
    specific index instead of polling `GET /indexes/:id/status` for every
    registration. Same `IndexStages::any_failed()` predicate, same registry
    scan, so `indexes_stage_failed_ids.len() == indexes_stage_failed` always,
    including under the fail-open arm (a handle whose `stages` lock is
    contended is skipped by both and counted in
    `warmboot_summary.indexes_health_scan_skipped`). Sorted — the registry
    iterates arbitrarily. **Omitted entirely when the count is `0`**, so a
    consumer must spell it `Option<Vec<String>>` or add `#[serde(default)]`; a
    bare `Vec<String>` hard-fails against a daemon that omits it. A
    corpus-open failure marks every lane `Failed`, so those indexes are named
    here too, but `indexes_corpus_failed`'s post-warm-boot backstop case is
    not — this field tracks the lane counter, not the corpus one.
  - `indexes_watcher_network_degraded` (issue #3408): count of registered
    indexes whose file watcher was refused because `root_path` was detected as
    a network-mounted filesystem (NFS/EFS/SMB/CIFS). inotify/FSEvents cannot
    observe writes made by a *different* host onto a shared network mount —
    an OS-level limitation, not a bug — so starting the watcher there would
    leave the daemon reporting healthy while silently never reacting to
    cross-host changes. A non-zero count means those indexes must be kept in
    sync via `POST /indexes/:id/index-file` / `POST /indexes/:id/remove-file`
    instead — see "Supported network-mount pattern" under
    `POST /indexes/:id/remove-file` below. Per-index detail (which index, and
    the actionable message) is on `GET /indexes/:id/status`'s `watcher` field.

##### `GET /indexes`

List every registered index.

- **Request body**: none.
- **Response 200**:
  ```json
  { "indexes": ["my-project", "trusty-search", "trusty-agents"],
    "parked": [{ "id": "old-wt", "root_path": "/repo/.claude/worktrees/old-wt",
                 "root_state": "orphaned" }] }
  ```
  - `indexes`: the resident ids.
  - `parked` (#8727): every registered-but-not-resident id — the rest of the
    set `POST /indexes`'s overlap check consults. `root_state` is the
    `/registry/orphans` classification (`present` / `orphaned` /
    `indeterminate`). Also on `?details=true`; a `?repo_identity=` filter
    narrows it to that repo's rows. Omitted when nothing is
    parked, so a consumer must treat it as optional.
  - A row with `parked: true` (#9169) is an index parked in
    `project-map.toml` (below). It also carries `reason`, `key` and
    `canonical_index_id`.

##### Project map — `project-map.toml` (#9169)

Socket-only, free lane. The map sits next to `indexes.toml` (with a
`project-map.toml.lock` sidecar) and names one index per project.

- **Schema 1.** `[[projects]] {key, index_id, root_path, pinned_by =
  migration|create|operator, pinned_unix}` and `[[parked]] {index_id, key,
  root_path, reason = worktree|orphaned|operator|decommissioned, parked_unix}`. `key` is the
  resolver's group key: the repo identity, or `root:<path>` for a
  subdirectory index.
- **Migration.** The first boot with no map pins every group to the index
  `search.project.resolve` returned before the map existed, parks nothing,
  and writes once. `indexes.toml` and `projects.json` are not changed. An
  unreadable `indexes.toml` writes no map.
- **Fail closed.** A map that cannot be parsed, names a schema other than 1,
  or cannot be read is never rewritten. `search.project.resolve` and
  `search.project.map` answer `CODE_INTERNAL_ERROR` naming the file and the
  remedy; a resolve by an exact index id still answers. Requests that name
  an index id do not read parks from an unreadable map, prune deletes
  nothing, the boot orphan heal and relocation salvage are skipped, the
  runtime orphan reaper reaps nothing, and `search.index.delete` is refused
  with `500 project_map_unreadable`.
  `trusty-search project rebuild-map --yes` moves the file to
  `project-map.toml.corrupt-<unix>` and migrates again.
- `search.project.resolve` answers from the map: a group's pin wins, a parked
  index never wins, and the answer carries `pinned_by` (`null` when derived).
  Each duplicate carries `parked`.
- `search.project.map` → `{path, schema, projects, parked}`.
- `search.project.health` (#10535) → `{registered, resident, parked,
  orphaned, never_queried}`: counts from `indexes.toml`, the resident handles
  and the map. Loads no corpus and never migrates a missing map (nothing is
  parked then). `parked` and `orphaned` count only registered ids;
  `orphaned` is a park whose stored reason is `orphaned` (roots are not
  re-checked). `never_queried` counts rows with no `last_queried_unix`, an
  upper bound that includes pre-#993 rows. An unreadable registry or map is
  `CODE_INTERNAL_ERROR` naming the file. Socket-only, free lane.
- `search.project.park {index_id}` → `{index_id, parked, key, reason,
  canonical_index_id, unpinned, unloaded}`. A pin naming the parked index is
  dropped; `unpinned` lists the group keys it held. Only a worktree, an orphaned root, or an
  index sharing its root with another registration (not the group's live
  index) parks. A main checkout is refused with `-32009`
  `data.error = "park_refused"`. A parked index keeps its corpus and its
  `indexes.toml` row; it is unloaded and is not warm-loaded, watched,
  reindexed, or searched by `search.query.all`.
- `search.project.park {index_id, decommission: true}` (#10989) is tm's
  project decommission. Any registered index parks, a main checkout and the
  group's live index included, with `reason = decommissioned`. A watcher
  rescan is waited for, at most 15 s, and the index is not unloaded later than
  20 s into the call, because tm stops waiting at 30 s (#14094). If the unload
  is refused (a reindex or embed job runs, or the wait ends), the park is
  rolled back (row removed, dropped
  pins restored) and the call fails `-32009` with
  `data.error = "park_unload_refused"`, `data.rolled_back` and `data.holder`
  (the job that holds the index, or `null`). Unpark
  reloads it as for any park.
- `search.project.unpark {index_id}` → `{index_id, unparked, watching,
  reindex_queued, reindex | reindex_error}`: clears the row, reloads the
  index, restarts its watcher (#10989), queues a reindex. tm unparks a
  `decommissioned` park when a new session starts for the project.
- `search.project.pin {index_id}` → `{index_id, key, pinned_by, previous}`.
  A worktree, orphaned or parked index is refused.
- A request naming a parked index (`search.query`, reindex, file reads and
  writes) answers `409 index_parked` — socket `-32009` with `data`
  `{parked: true, canonical_index_id, key, reason}`. It never redirects and
  never returns empty hits. `canonical_index_id` is the group's live answer
  under the map (`null` when it has none), never a parked or unregistered id.
- Deleting an index drops its park row and pins from the map, so an index
  registered again at the same root is not parked.
- `search.project.ensure {project_key, name, root, profile?}` (#10531) →
  `{index_id, project_key, created, root_path, reindex_queued, reindex |
  reindex_error, profile, profile_applied, project_map_error?}`. Find-or-create
  the one index of a tm project; MCP tool `ensure_project`. Socket-only, free
  lane. An index already registered at that exact tree is returned
  (`created: false`, no reindex). Otherwise a root that contains, or sits
  inside, any registered root (live or parked, additional roots included) is
  refused `-32009` with `data.error = "project_root_overlap"`, `data.overlap`
  (`inside_existing_root` or `encloses_existing_root`) and
  `data.overlapping_index_id`. A home or filesystem root is
  `project_root_unindexable`. A new index takes the id
  `trusty_common::index_id_for_root` names (the root basename until
  `REGISTRY_IDS_ADOPTED` flips), or the registry-derived id when that basename
  is registered at another tree (`project_id_taken` when that is taken too).
  It pins the group (as `search.index.create` does) and queues the first
  reindex. Excludes (#10532): the checkout's `.trusty-search.yaml`
  `exclude` list, else the request's `exclude` (the tm registry override), else
  `profile` (default `std-v1`, the only one defined; another name is
  `400 unknown_profile`). The response's `profile` is the stored `name@hash`
  (`std-v1@3fa2c9d1`, or `custom@<hash>` for a caller list),
  `profile_source` is `Profile`, `Registry` or `RepoConfig`, and
  `profile_applied` is `true` on the call that created the index.
  `repo_config_error` reports a `.trusty-search.yaml` that did not parse.

##### Exclude profile `std-v1` (#10532)

`core::profile::STD_V1_GLOBS` is the standard exclude set: record directories
(`owner-queue`, `owner-queue-archive`), archives, `.worktrees`, `*.db`,
`*.sqlite*`, `*.lock`, `dashboard*.log`, `logs`, `checkpoints`, `backups`,
`actions.md`, `local/usage` and `local/dashboard*/**/*.json`. Paths fall into
the `code`, `docs` (`*.md *.mdx *.rst *.adoc *.txt`) or excluded class
(`core::profile::classify`).

- `POST /indexes` / `search.index.create`: an empty or absent `exclude_globs`
  applies `profile` (default `std-v1`); a non-empty list wins and is stored as
  `custom`. The response carries `profile`.
- `PATCH /indexes/:id/config`: `profile: "std-v1"` replaces the list with the
  profile; `exclude_globs` replaces it with exactly that list (`custom`); both
  together is `400 profile_and_exclude_globs`. Indexed files the new list
  excludes and the old one did not are removed in place with the
  `search.index.files.remove` machinery; no reindex runs. The body carries
  `profile` and `profile_purge` (`files_removed`, `chunks_removed`,
  `rebuilt: false`, or `error`).
- `GET /indexes/:id/status`: `profile` is `std-v1@<hash>` or `custom@<hash>`,
  `null` for an index persisted before profiles existed.
- `search.index.create` pins a new index's group when it has no pin
  (`pinned_by = create`); a pin that cannot be written is reported as
  `project_map_error` and the index stays registered.

##### `POST /indexes`

Register a new (empty) index. Idempotent: re-registering an existing id returns
`created: false` rather than an error.

- **Request body**:
  ```json
  { "id": "my-project", "root_path": "/Users/me/code/my-project" }
  ```
- **Response 200** (created):
  ```json
  { "id": "my-project", "created": true }
  ```
- **Response 200** (already existed):
  ```json
  { "id": "my-project", "created": false, "reason": "already exists" }
  ```
- **`fda_notice`** (#12587): present on either 200 answer only when the
  canonical root is on an external or network volume (`/Volumes/...`). One
  line saying macOS Full Disk Access is needed only for such roots. The CLI
  prints it as a `note:` line; the MCP `create_index` result carries it.
  `/health`'s `warmboot_summary.indexes_skipped_external` is the live count of
  probe-skipped roots on such a volume, a subset of `indexes_skipped_tcc`.
- **Response 400** `invalid_exclude_glob` (#8922): an `exclude_globs` entry
  does not parse. Nothing is registered. `PATCH /indexes/:id/config` refuses
  the same way.
- **Response 409** (#8499): the index store would land inside the git work
  tree that holds the index root — `TRUSTY_DATA_DIR` anywhere in that
  repository (not only under `<root_path>`), or the default data dir under a
  root such as `$HOME`. Outside any repository the root itself is the bound.
  A linked worktree or submodule is its own work tree. An id already in
  `indexes.toml` at the same root is exempt only while its store already
  exists there; a missing store is never created. Nothing is registered and no
  store is written. `PATCH /indexes/:id` refuses a new root the same way, and
  also answers `409` while a reindex holds that index.
- **Response 200** (registered but parked, #13265): an id whose pending cold
  entry is at the same root answers
  `{ "created": false, "reason": "already exists", "parked": true }` and opens
  no second indexer. With `roots`, `colocated: false`, a size cap or
  `extra_extensions` it answers the retryable `503 index_not_resident`
  instead (options are checked once the index loads, never dropped). A
  restore in flight with no cold entry answers the retryable
  `503 index_loading`. A failed cold entry, or one at another root, takes the
  create path.
- **Response 503** `index_corpus_unavailable` (#8499): the store is still
  open under an earlier registration of the same index (a deferred embed job
  or an unfinished delete close), or under a lazy load in flight, which the
  `message` then names (#13265). Carries `index_id`, `failure_kind`, and
  `retryable: true`; nothing is registered. Retry.
- **`colocated` (bool, optional, #8147)**: `false` keeps the store at
  `<data_dir>/indexes/<id>/` even when `<root_path>/.trusty-search/` already
  holds a corpus, and registration writes nothing under `root_path`. Use it to
  register a read-only or root-owned root. Omitted or `true` is the #8499
  placement below. Carried by `POST /indexes` and `search.index.create`; the
  MCP `create_index` tool and the CLI do not send it.
- **Response 403** (#8147): the root's `.trusty-search/` holds a corpus the
  daemon would adopt but cannot write. `error` starts `permission denied:`
  and names the directory and the `colocated: false` alternative. Nothing is
  registered or created, so that retry succeeds. This used to be a
  `500 corpus open failed`.
- **Response 409** (#8147): `colocated: false` for an id registered colocated
  at the same `root_path`, resident or recorded in `indexes.toml`. A
  registration never changes an index's layout. The body carries
  `registered_colocated: true` and `requested_colocated: false`; nothing
  changes. Checked before embedder readiness, so a `503` never hides it. If
  `indexes.toml` cannot be read for this check the answer is `500` and nothing
  is registered.

Concurrent registrations and relocates wait for each other only when they
share an id or their roots are equal or nested; unrelated roots register in
parallel.

**Storage placement (#8499).** A new index keeps its store in the data dir
(`<data_dir>/indexes/<id>/`), outside the work tree, so `git reset --hard` plus
`git clean -fdx` cannot delete it. Registration never reads or writes the
repository's `.gitignore`. A root whose `.trusty-search/` already holds an
index file (a pre-#8499 index, or an off-box artifact below) is adopted in
place; that directory then carries its own `.gitignore` (`*`), which hides it
from `git status` and `git clean -fd` but not from `git clean -fdx`. To move
such an index out of the work tree, `DELETE /indexes/:id?delete_data=true`
and register it again.

- **`roots` (array, optional, #7434)**: additional absolute directories this
  index also covers, beyond `root_path`. Each passes the same gates as
  `root_path` plus the #2336/#4289 guards against every root of every other
  index; one that nests with this index's own roots is refused
  `409 index_root_overlap`. On an id that is already registered, a root the
  index does not hold answers `409 roots_not_applied` — use the route below.

##### `POST /indexes/:id/roots` (#7434)

Add directory trees to a live index. Socket: `search.index.roots.add`
(`{"index_id", "body": {"roots": [...]}}`); MCP: `add_root`.

- **Request body**: `{ "roots": ["/abs/dir", ...] }` — append-only; slot `n`
  of the table is the `@root<n>/` prefix of every stored path under it.
- **Response 200**: `{ "id", "root_path", "roots": [primary, ...],
  "added": [...], "reindex_queued", "stream_url" }`. A request naming only
  roots the index already holds answers `added: []`, `reindex_queued: false`.
  Otherwise the table is persisted to `indexes.toml`, the new roots are
  watched, and a background reindex is queued.
- **Response 409**: `reindex_already_running` (a reindex holds the index),
  `index_busy` (a relocate, config catch-up or embed pass holds it),
  `index_root_overlap`, or the #2336/#4289 collision bodies. Nothing changes.
- **Response 500** `roots_not_persisted`: `indexes.toml` could not be written;
  nothing was added.

`GET /indexes/:id/status` reports `roots` (the full table, primary first),
`missing_index_roots` (additional roots absent at the last walk) and
`watcher.roots` (each root's watch: `watching`, `degraded` or `failed`, with
`reason`). Search results and grep matches under an additional root resolve
to that root; `remove-file` maps an absolute path under it to its
`@root<n>/` key.

###### Off-box per-index delivery (issue #8135)

`POST /indexes` also restores an index that was built on a different host and
copied over — there is no separate import/attach endpoint, and none is
needed. The colocated storage layout (issue #403) makes the corpus a plain
directory the daemon reads on registration.

Recipe:

1. On the source host, copy `<root_path>/.trusty-search/` in full — at least
   `index.redb`, `hnsw.usearch`, `hnsw.keys.json`, and `schema_version.json`.
   All four live under that one directory; none of them is optional.
2. Place the copied `.trusty-search/` directory under the same relative
   position at `<root_path>` on the destination host.
3. Allowlist `root_path` on the destination daemon (`trusty-search index add
   <root_path>` or an `allowlist.toml` entry — see "Opt-in index allowlist"
   above).
4. `POST /indexes` with the same `id` and `root_path`. The daemon finds the
   colocated corpus, registers it, and serves it with no walk, no re-embed,
   and no restart.

**Constraint:** the artifact must be produced by the same `CURRENT_SCHEMA_VERSION`
major version as the receiving daemon (see "Schema Versioning and Migrations"
below) — this recipe moves bytes, it runs no migration on the way over. A
corpus from an older schema version still opens; a corpus from a newer major
version does not.

**Replacing an already-registered id:** `DELETE /indexes/:id` (default, no
`delete_data`) followed by `POST /indexes` with the same `id`/`root_path` is
the supported way to swap a registration's data while the daemon keeps
running. `DELETE` (via `unregister_index`) always stops that index's
filesystem watcher and drops its in-memory handle before returning. A
delete that answers `quiesced: true` also closes the redb corpus and unmaps
`hnsw.usearch` first, even while another handle clone survives it (#8167,
#8232), so the files can then be replaced and the root unmounted. A delete
that lands during a detached corpus rehydrate (#3683) first waits up to 30 s
for the scan, without blocking searches; a scan still running then answers
`500` with a `rehydrate` reason and nothing changed — re-issue the delete. A
delete that answers `quiesced: false` could not close the files, because a
live writer still holds them. The id is already deregistered, so a second
delete answers `404` and cannot help. Instead the daemon closes the files in
the background once that writer finishes, and the response says nothing
about it: do not replace the files or unmount until the daemon log shows
`delete[<id>]: deferred close done`. An ERROR line starting
`delete[<id>]: deferred close` means they stayed open. Re-registering or
writing to the same index id waits until `delete[<id>]: deferred close done`
is logged, because the queued deferred close holds the teardown lock queue.
Skipping the `DELETE` and dropping a handle out-of-process (or
racing the two calls) risks `DatabaseAlreadyOpen` on the re-register, because
some other handle (e.g. a detached watcher task) still holds the corpus open;
see `tests_2984.rs` for the concrete failure mode this ordering avoids.

###### Serve-only indexes (issue #8883)

A serving daemon that loads an index built on a dedicated indexer can mark it
serve-only, so a stray reindex never rebuilds it locally and replaces it. Set
the mark on the index's `indexes.toml` entry and restart the daemon; the flag
is read at restore, and no route sets it. A `POST /indexes` over an id that
is already registered, live or cold, keeps the mark. `DELETE /indexes/:id`
removes the entry and the mark with it:

```toml
[[index]]
id = "my-project"
root_path = "/srv/my-project"
serve_only = true
```

For a serve-only index the daemon:

- refuses every reindex with `403 index_serve_only` — HTTP, the socket, the
  MCP `reindex` tool, the CLI, and the catch-up a config PATCH starts;
- starts no file watcher, so saves under its root are not indexed;
- skips it in the boot reconcile (no stuck-walk retry, git delta, mtime
  catch-up or full reindex);
- queues no boot deferred-embed re-arm and no vector-gap backfill. A gap in the
  shipped vectors marks `stages.semantic` `failed` with a reason naming the mark.

Search and every other read are unaffected. Explicit per-file writes
(`index-file`, `remove-file`), `PATCH /indexes/:id/config` component toggles,
`quantize` and relocate are not gated. To rebuild, reindex on the indexer and
ship the result, or remove the line and restart.

##### `DELETE /indexes/:id[?delete_data=true]`

Drop an index from the in-memory registry and from `indexes.toml` / `roots.toml`.

By default on-disk redb data is **preserved** — re-registering with the same id
reuses it. This is the safe deregistration verb for registry hygiene. Pass
`?delete_data=true` to also destroy the index's data directory.

> **Behaviour change (issue #4123).** Before this, `DELETE` ALWAYS destroyed the
> data directory and the documented "preserved" contract above was not what the
> handler did. Callers that rely on `DELETE` reclaiming disk must now pass
> `?delete_data=true` explicitly.

> **The wire default is NOT what the operator-facing surfaces do (issue #6422).**
> The owner ruling made purging the on-disk data the default on every
> delete-index surface an operator drives — `trusty-search index remove`, the
> `delete_index` MCP tool, and the trusty-console delete and prune dialogs. All
> of them send `delete_data` EXPLICITLY on every call, so this endpoint's own
> default stays the #4123 `false` and the two never have to agree. Deregister-
> only survives on each surface as a labelled opt-out (`--keep-data`,
> `delete_data: false`, unticking the confirm checkbox).

- **Request body**: none.
- **Query**: `delete_data` (bool, default `false`). An unparseable value is
  rejected with `400` rather than silently defaulting either way.
  `expected_root_path` (string, optional, #6380): the `root_path` the caller
  believes this registration still has. Absent ⇒ unchecked. Present ⇒ the
  delete is refused unless the registration's current root is exactly that
  string. An id is derived from its root path, so a path deleted and recreated
  between a census and the delete names a different, live index under the same
  id; pass this to pin a delete to the root the census reported. A registration
  the daemon cannot find, and a registry file it cannot read, are refusals too —
  a comparison that could not run never permits the delete.
- **Response 200**: `{ "id": "my-project", "ok": true, "removed": true, "data_deleted": false }`
- **Response 404**: `{ "error": "unknown index: <id>", "ok": false, … }` — the id
  is in neither in-memory store AND has no `indexes.toml` row (#6363). A row the
  #767 allowlist excluded at warm boot is NOT this case: it exists only in
  `indexes.toml`, and it is deleted like any other registration. Before #6363
  both answered `200 {"removed": false}`, so an excluded row could not be
  cleared through the API at all.
- **Response 409** (#6380): `{ "ok": false, "removed": false, "error": "'<id>'
  now points at …, not at the expected …" }` — only reachable with
  `expected_root_path`. Nothing was touched.
- **Response 500**: `{ "ok": false, "error": "<what failed>", … }` — the delete's
  durable cleanup failed (the `indexes.toml` rewrite, or the data-dir removal),
  or `expected_root_path` was sent and the registry could not be read to check
  it. `removed` is `false` when nothing was removed at all. Never treat a `500`
  here as "probably removed".

##### `GET /registry/orphans`

Census of `indexes.toml` — which registrations have a root that is gone (#6371).

Reads the REGISTRY FILE, not the in-memory registry. That is the point: a row
the #767 allowlist excluded at warm boot is absent from `GET /indexes` and from
every roster built on it, and this is where it becomes visible. The route
removes nothing; `DELETE /indexes/:id` stays the one deregistration path.

- **Request body**: none.
- **Response 200**:
  ```json
  {
    "orphans": [
      { "id": ".tmp8eTxnc", "root_path": "/private/var/folders/…/T/ts-x",
        "colocated": false, "repo_identity": null }
    ],
    "indeterminate": [
      { "id": "kemono", "root_path": "/Volumes/Kemono/project",
        "reason": "the root is on an external volume; …",
        "colocated": false, "repo_identity": null }
    ],
    "live_count": 7,
    "total": 9
  }
  ```
  - `orphans`: roots `service::orphan_reaper::is_reapable_orphan` calls gone —
    the root is missing and its immediate parent survives it. Safe to offer for
    deletion.
  - `indeterminate`: roots the daemon DECLINED to judge — anything under
    `/Volumes` (a mounted-but-TCC-blocked volume answers `false` to `exists()`,
    or hangs), and a missing root whose parent is missing too, which is what an
    unmounted volume looks like. `exists()` answers `false` for a deleted
    directory and an unavailable one alike, so these are reported separately
    rather than folded into `orphans`. A caller must never delete them in bulk.
    Each row carries `colocated` and `repo_identity` alongside the reason
    (#6423) so a caller offering a per-row review — trusty-console does — can
    show what the registration is before an operator settles it.
  - `live_count` + `orphans.len()` + `indeterminate.len()` == `total`.
- **Response 500**: `{ "error": "could not read the index registry: …" }` — an
  unreadable registry is an error, never an empty census.

##### `GET /indexes/:id/status`

Per-index stats.

- **Request body**: none.
- **Response 200**:
  ```json
  {
    "index_id": "my-project",
    "root_path": "/Users/me/code/my-project",
    "status": "ready",
    "chunk_count": 14823,
    "watcher": {
      "active": true,
      "network_mount_degraded": false,
      "degraded_reason": null
    }
  }
  ```
  - `status`: one of four values, checked in this order.
    - `"indexing"` — a reindex task is running for this index.
    - `"held"` (#9059) — an `exclude_globs` entry does not parse (a glob
      restored from `indexes.toml`; entry points reject one). The index
      serves reads but indexes nothing: watcher saves, `index-file`, rescans,
      boot reconcile and reindexes all refuse. `last_walk_error` names the
      glob, and `GET /indexes/:id/config` lists it in `invalid_exclude_globs`.
      A `PATCH /indexes/:id/config` with valid globs lifts it, no restart,
      and starts a catch-up reindex for the changes refused while held. The
      PATCH response reports it as `catch_up_reindex` (`started`, then
      `stream_url` or the refusal `reason`).
    - `"degraded"` (#8134) — a stage in `stages` has `failed`, or
      `migration_error` is non-null. Both fields name the cause. An index
      that restored vectors over an empty corpus reports this, not `ready`.
    - `"ready"` — neither of the above.
  - `watcher` (issue #3408): `active` is whether a live OS-level watcher is
    currently running for this index. `network_mount_degraded` is `true` when
    the watcher was refused because `root_path` was detected as
    network-mounted; `degraded_reason` then carries the full actionable
    message (names the `index-file`/`remove-file` endpoints). Both are
    `false`/`null` for a normal local-disk index.
    `budget_skipped_total` (#12159) counts watcher writes refused because a
    new file would put the index over `TRUSTY_MAX_INDEX_FILES` /
    `TRUSTY_MAX_INDEX_BYTES`; `budget_skip_reason` is `over_budget`,
    `budget_check_failed` (the file set could not be read), or `null`.
  - `disk_bytes` (#4706): sum of all file sizes across BOTH storage layouts —
    the legacy global `<data_dir>/indexes/<id>/` and the colocated
    `<root_path>/.trusty-search/` of issue #403. `null` only when neither
    exists. A `.trusty-search/` without an `index.redb` is not counted: that
    directory name is also the daemon's own runtime directory, so an index
    rooted at `$HOME` would otherwise report the daemon's runtime files as its
    corpus. Same metric as `size_bytes` on `GET /indexes?details=true`.
  - `semantic_coverage` (#4787): cumulative vector coverage, beside the
    per-pass delta. `vectors_present` is read from the live vector store, so it
    is ground truth rather than bookkeeping; `stages.semantic.embedded` counts
    only what the CURRENT boot's embed pass computed and reads `0` on a
    fully-working index whose HNSW snapshot was already current at boot.
    `embedded_this_boot` restates that delta under a name that says what it
    measures. When `vectors_present` is `null`,
    `vectors_unavailable_reason` says which state produced it:
    `no_vector_store` (BM25-only / `skip_vector` — healthy) or
    `count_unreadable` (a store is attached but its count errored — a fault).
  - `migration_waiting` (#8659): `null` unless a schema-migration chain is
    queued behind this index's permit (a reindex, deferred-embed pass or
    relocate holds it). Then `{pending, waiting_since_unix_ms, waited_secs,
    holder}`: the migrations still to run, when the wait began, and the
    holder's label (`null` when it registered none). The daemon also logs
    the wait at INFO when it starts, every 60 s, and when the permit arrives.
  - `stuck_mid_walk` (#5336): the per-index form of `/health`'s
    `indexes_stuck_mid_walk`. `true` when this index's walk started and nothing
    is driving it any more, so `status: "indexing"` and
    `stages.lexical: in_progress` above are a frozen claim rather than live
    work. `POST /indexes/:id/reindex` clears it.
  - `bm25_truncated` / `bm25_docs_dropped` / `bm25_corpus_cap` (#9235): the
    BM25 corpus cap (`TRUSTY_BM25_CORPUS_CAP`) kept `bm25_docs_dropped`
    resident chunks out of the lexical lane; only the vector lane can find
    them. `bm25_docs_dropped` is the resident chunk-map length minus
    `bm25.len()`, saturating at `0` — not the durable `chunk_count` above.
    While the index is evicted, or a memory-pressure reclaim is clearing it,
    it is the durable chunk count minus the cap. When that durable count
    cannot be read, all three are `null` and
    `bm25_truncation_unavailable_reason` is `"corpus_count_unreadable"`; it
    is `null` otherwise. The search `meta` block carries the same four fields.
  - `embed_window` (#9284): `{window, truncated, unmeasured}`, cumulative
    counts of embed events since this indexer was built (in memory; a restart
    resets it). They are not distinct chunks: a forced reindex, or a retry
    after a stall, embeds a chunk again and counts it again. `truncated`:
    embed events whose chunk token count, special tokens included, exceeds the
    embedder's input window, so the vector misses the tail. Counted with the
    tokenizer the embedder truncates with. `unmeasured`: embed events the
    window applies to whose length could not be counted (no tokenizer, a
    tokenizer error, or a failed count task). `window: null` means either no
    embed pass has run since the daemon started, or the embedder reports no
    window (a sidecar that predates the optional `result.window` field, #9284);
    in the second case nothing is counted, and `0` does not mean nothing was
    cut. A sidecar reports its window on its first answer, so a lazy sidecar's
    first pass learns it after its first wave and counts from there. Counts
    need the MiniLM tokenizer in the fastembed cache; without it the chunks
    are `unmeasured`, not `truncated`. Each embed pass logs one WARN per affected file for at most 8 files,
    then one summary.
- **Response 404 / 503**: see the index-scoped error contract above.

##### `POST /indexes/:id/search`

Hybrid search (BM25 + vector + KG expansion + RRF fusion).

- **Request body**:
  ```json
  {
    "text": "fn authenticate",
    "top_k": 10,
    "expand_graph": true,
    "compact": true,
    "branch_files": ["src/auth.rs", "src/middleware.rs"],
    "branch_boost": 1.5,
    "branch": "feature/new-auth"
  }
  ```
  - `text` (required): the query string.
  - `top_k` (optional, default `10`): max results to return.
  - `expand_graph` (optional, default `true`): perform 1–2 hop KG expansion on top hits.
  - `compact` (optional, default `true`): include `compact_snippet` (7-line) in each chunk.
  - `branch_files` (optional): files modified on the current git branch
    (relative to the index `root_path`). Chunks whose `file` appears here have
    their RRF score multiplied by `branch_boost`. Leading `./` is stripped
    before comparison. Issue #122.
  - `branch_boost` (optional, default `1.5`, range `[1.0, 3.0]`): score
    multiplier applied to branch-modified chunks. `1.0` disables boosting.
    Values outside the range are clamped server-side. Issue #122.
  - `branch` (optional): branch name hint. When `branch_files` is absent, the
    daemon shells out to `git merge-base HEAD <branch>` followed by
    `git diff --name-only <base>..HEAD` inside the index `root_path` to
    derive the file list. Failure is non-fatal: a `tracing::warn!` is logged
    and search proceeds with no boost. Issue #122.
  - `ripgrep_fallback` (optional bool, #9258): `false` stops the
    content-scan lanes (grep fallback, exact-match injection) from adding
    rows, so no result carries `fallback:ripgrep`. Omitted: the daemon's
    `[search].ripgrep_fallback` from `~/.trusty-search/config.toml`, else on.
  - `lexical_limit` (optional, `1..=10000`, #9258): candidate depth of each
    lexical lane (BM25, grep, exact-match). Omitted: `[search].lexical_limit`,
    else `top_k × 4`. Out of range answers `400 invalid_lexical_limit`, never a
    clamp. A bad `[search]` value in `config.toml` (wrong type, negative, `0`,
    above `10000`, or a file that declares `[search]` but is not valid TOML)
    stops `trusty-search start`; the error names the key, never the value.
    `POST /search` carries both fields too.
  - `[search].test_report_dirs` (#12809) has no per-query field. It is the list
    of folder names whose dated prose files count half for conceptual queries,
    for every index of the daemon, read at start. Default
    `["regression-testing", "test-reports", "test-results"]`; a given list
    replaces it and `[]` switches the rule off. A value that is not a list of
    strings, or an entry that is empty, `.`, `..` or contains `/`, `\` or `*`,
    stops `trusty-search start` in the same way.
- **Response 200**:
  ```json
  {
    "results": [
      {
        "id": "src/auth.rs:42:78",
        "file": "src/auth.rs",
        "start_line": 42,
        "end_line": 78,
        "content": "fn authenticate(...) { ... }",
        "function_name": "authenticate",
        "score": 0.0184,
        "compact_snippet": "fn authenticate(...) {\n  ...\n}",
        "match_reason": "hybrid+kg",
        "on_branch": true
      }
    ],
    "intent": "Definition",
    "latency_ms": 7
  }
  ```
  - `intent`: one of `"Definition" | "Usage" | "Conceptual" | "BugDebt" | "Keyword" | "Unknown"`.
  - `match_reason`: one of `"hybrid" | "hybrid+kg" | "bm25" | "vector" | "fallback:ripgrep"`.
  - `on_branch` (issue #122): `true` when the chunk's file appears in the
    branch-modified file set resolved for this query (either explicitly via
    `branch_files` or derived from `branch`). Always `false` when no branch
    context was provided. Lets clients highlight branch work in the UI
    without re-doing the lookup.
  - `meta.vector_unavailable` / `meta.vector_disabled_by_config` (#5068): `true`
    when no vector lane contributed to this result set — the results are
    lexical however conceptual the query was. The second field separates "off
    for this index" (`skip_vector` or `lexical_only`) from "not built yet", by
    the same rule as the 503's `reason` (#13424). Counterparts to the existing
    `meta.bm25_lane_degraded`.
  - `meta.bm25_truncated` / `meta.bm25_docs_dropped` / `meta.bm25_corpus_cap`
    / `meta.bm25_truncation_unavailable_reason` (#9235): the
    converged-but-truncated signal, the same four fields
    `GET /indexes/:id/status` reports. `bm25_lane_degraded` means the lane has
    not converged; these mean it converged without some chunks.
  - `meta.exact_match_floor` / `meta.exact_match_literal` (#7675): `true` when
    the query named a literal that occurs verbatim in the corpus, and every
    chunk carrying it was ranked above every chunk that does not, declaration
    first. The semantic lanes then order only the remainder. Four shapes earn
    the floor, each one a caller could have typed into ripgrep: an explicitly
    quoted string; a single identifier carrying an underscore, `::` or a
    camelCase boundary (optionally behind `fn`/`struct`/`const`); a bare
    filename or path-shaped suffix (`session_mcp_scope.rs`,
    `indexer/search/exact.rs`), matched against each chunk's path and then
    against content; and an issue reference (`#7675`), matched verbatim. An
    UNQUOTED multi-word phrase earns nothing — it is a conceptual query, and
    flooring one let a prose sentence occurring verbatim in a single doc line
    take the top slot from every semantically-relevant chunk. A bare word and
    a single unsignalled type name (`Palace`) stay out for the same reason.
    `exact_match_literal` is the text that was matched and is present whenever
    a literal was RECOGNISED, so a caller can tell "read as a literal query,
    found nowhere" from "read as a conceptual query" (where it is `null`).
    Ordering inside the floored group is lane-independent (declaration, then
    live-before-archived, then the caller's `on_branch` preference, then
    occurrence count, then chunk id), which is what makes `search` and
    `search_lexical` agree on top-1 for an identifier. For every shape but
    the filename one, that order is then interleaved by file: each file's
    best hit precedes any file's second hit, so overlapping chunks of one file
    cannot push another carrying file off the page (#7675, #10203). For the filename shape,
    "declaration" is repurposed as "exact path-suffix match" (a chunk whose
    whole path ends with the query) outranking a same-basename-only match
    (#7675 round 3), and a single query's floor contribution from this shape
    is capped at a small constant (`FILENAME_HIT_CAP`, 8) so a basename as
    common as `mod.rs` cannot flood the page with an arbitrary subset of
    unrelated files. A filename query also floors the chunks whose content
    names the file (owner ruling 2026-10-26, #7675): they rank below every
    path hit, are interleaved by file, and take their own cap
    (`FILENAME_CONTENT_HIT_CAP`, 8), which never changes the path-hit count.
  - `meta.exact_match_degraded` / `meta.exact_match_full_scan` (#7675): the
    lane's own honesty bits. `exact_match_degraded` is `true` when the lane
    could not read the corpus at all (the same bounded-rehydrate exhaustion
    `meta.bm25_lane_degraded` reports for its lane, #3683), so an absent floor
    means "the lane did not run", never "the literal is not there".
    `exact_match_full_scan` is `true` when the BM25 postings prefilter was
    unavailable — an evicted or corpus-capped lexical index, where
    `bm25.len() < chunks.len()` means the postings can miss a chunk — and the
    lane matched the literal against every chunk's content instead. For a
    filename query it describes the content pass; path matching always reads
    every chunk's path.
  - `meta.embedder` (#9970): `{active, intended, bootstrap, note}`. `active`
    is the backend that embedded this query (`ort`, `python`, ...);
    `intended` is the one the host is configured or defaulted to (`python`
    whenever a python bootstrap applies). `bootstrap` is `/health`'s
    `embedder_bootstrap` refined to `installing_venv` or `probing` while an
    attempt runs. `note` is a plain-language sentence for the agent whenever
    `active != intended` — installing, retrying at a time, failed with the
    cause, or fell back — and `null` otherwise. Omitted before the daemon
    installs its embedder. The `search.query.all` fan-out carries the same
    object as a top-level `embedder`. Whether the index's own vectors are
    built is a separate signal: `vector_unavailable` and `search_capabilities`.
  - `meta.timings` (#10195): milliseconds per stage — `resolve_ms` (index
    lookup, including a cold lazy load), `lock_ms` (the index read lock),
    `embed_ms` (query and `refine_query` embeds), `vector_ms`, `lexical_ms`,
    `ripgrep_ms` (grep lane, grep fallback, exact-match lane), `fusion_ms` (RRF,
    MMR, KG, score adjustments, materialisation), `rehydrate_wait_ms` (inside
    `lexical_ms` and `ripgrep_ms`) and `total_ms`, equal to `latency_ms`, which now starts
    before the index is resolved. `rehydrate_ran` / `hnsw_promoted` say
    whether the query started a corpus rehydrate or ran while the vector index
    promoted its mmap view. `vector_lock_ms`, `vector_traverse_ms` and
    `vector_map_ms` split `vector_ms` into graph lock wait, HNSW traversal
    (mmap page fault-in lands here) and key mapping; `hnsw_view` says the
    traversal ran on the mmap view (#12108). `chunk_fetch_ms` (corpus chunk
    fetches, blocking-pool queue wait included), `chunk_fetch_queue_ms` (that
    wait alone), `kg_ms` (KG expansion) and `rerank_ms` (MMR) sit inside
    `fusion_ms` (#11964). The `search` log line carries the same fields. A
    search the query deadline cancels logs one `query_timeout` line at WARN
    with `index_id`, `query`, `stage` and `elapsed_ms`; `search_all` logs one
    `info` line naming its target indexes.
  - `meta.dropped` / `meta.dropped_total` (#2203): how many candidates this
    query retrieved and then discarded, per site. Without it a short `results`
    array was indistinguishable from a small match set. Sites:
    `unresolved_corpus` (a ranked id with no corpus row — a fault; the durable
    read failed or the chunk was removed mid-query, and it also increments
    `trusty_search_dropped_unresolved_corpus_total`), `docstring_filtered` and
    `mode_filtered` (the requested `mode`'s chunk-type and file-type filters),
    `archived` (`exclude_archived`), and `out_of_root` (the #541 post-filter
    that `meta.stale_index_root` already flagged as a boolean). A non-zero
    `unresolved_corpus` is the only one that means something is wrong.
  - `meta.routed_from_index` / `meta.served_by_index` / `meta.served_root_path`
    (#5069): present ONLY when a pinned `"stage": "semantic"` was answered by a
    different facet of the same repo — see the 503 below. `served_root_path` is
    the tree every returned `file` is relative to, and it is not the root of the
    index named in the URL: the base checkout sits on a different commit than
    the worktree, so a caller that opens a returned path must resolve it against
    this root, not its own. Absent on every unrouted response, which is
    byte-identical to what it was before.
- **Response 503** `vector_unavailable` (#5068, narrowed by #5069): returned when
  the request PINNED `"stage": "semantic"`, the vector lane cannot serve it, and
  no facet of the same repo can either. Returning
  lexical rows under a `200` would answer a different question than the one
  asked, so this mirrors the `503 kg_unavailable` contract `get_call_chain`
  already uses for `skip_kg` indexes. `reason` is `skipped_by_config`
  (`retryable: false` — the index is `skip_vector`, the default for worktree
  indexes since #5060, changed via `PATCH /indexes/{id}/config
  {"vector": true}`; or it is `lexical_only` (#13424), which only deleting and
  re-registering the index without that flag undoes) or `stage_not_ready`
  (`retryable: true` — the embed pass has not finished). The body carries the
  `stages` snapshot so the caller need not re-probe. An UNPINNED query is unaffected: it still
  returns `200` and degrades to whatever lanes are ready, reporting that via
  the `meta` flags above.

  **Embed-only trigger (#8148).** `PATCH /indexes/{id}/config {"vector": true}`
  is also how a corpus that was registered with unembedded chunks gets its
  vectors, with no full reindex: when the lane is ALREADY enabled and the
  semantic stage is `pending` or `failed`, the PATCH queues the same C2 embed
  pass a reindex queues and answers `components.catch_up_started: true`. The
  pass waits for the one background permit, so re-arming many indexes runs
  their passes one at a time, and it sets the `deferred_embed_pending` marker,
  so a restart re-arms an interrupted pass. It stays a no-op
  (`catch_up_started: false`) once the stage is `ready` or a pass is already
  `in_progress`. A `500` from a failed `indexes.toml` write still starts the
  requested catch-up, because the in-memory config it serves is live.

  **Facet routing (#5069).** Before refusing, the daemon looks for a sibling
  index carrying the same `PersistedIndex::repo_identity` that was built with
  the vector component enabled, loads it, and runs the caller's own query there
  — that is how a `tm` session worktree, which #5060 registers `skip_vector`,
  reaches the embeddings on its base checkout. The declaration decides
  everything: routing fires only for a PINNED semantic lane, never substitutes
  one lane for another, and never crosses `repo_identity`. When nothing
  qualifies the original `503` is returned unchanged, so this narrows when the
  refusal fires without changing its shape.

##### `POST /indexes/:id/search_similar`

Code-to-code similarity: find chunks similar to a known file/function.

- **Request body**:
  ```json
  { "file": "src/auth.rs", "function": "authenticate", "top_k": 10 }
  ```
  - `function` (optional): when omitted, uses the first chunk of the file as seed.
  - `top_k` (optional, default `10`).
- **Response 200**:
  ```json
  {
    "results": [/* CodeChunk[] */],
    "seed_chunk_id": "src/auth.rs:42:78",
    "latency_ms": 4
  }
  ```
- **Response 404**: unknown index, or seed chunk not found.

##### `POST /indexes/:id/index-file`

Add or replace one file in the index.

- **Request body**:
  ```json
  { "path": "src/auth.rs", "content": "fn authenticate() { ... }" }
  ```
- **Response 200**:
  ```json
  { "index_id": "my-project", "path": "src/auth.rs", "indexed": true, "chunks": 3 }
  ```
  - `indexed` (#8976): `true` only when the file's chunks landed. A write
    that produced no chunks answers `200` with `indexed: false`, `chunks: 0`,
    and `reason`: `empty_file` (blank content), `too_large` (a `.json` file
    above the 50-window ceiling of 10,000 lines; owner ruling item 232, Q1(b)),
    or `no_chunks` (non-blank content the chunker could not split; also logged
    at WARN). A reindex keeps the content hash of an `empty_file` or
    `too_large` file, so it is not re-read on every run.
  - Tombstone exemption (owner ruling item 232, Q2): a tombstone write removes
    the file's chunks and answers `indexed: true`, `chunks: 0`,
    `removed: true`. It is the one reply where `indexed: true` comes with zero
    chunks.
  - `chunks` (#8976): chunks the write committed.
  - `path` (#9510) is index-relative, or absolute under the index root. An
    absolute path is stored under the same key `remove-file` maps it to, the
    root-relative key the watcher and reindex use, so re-adding a file by
    its absolute path replaces its chunks. A relative path is stored as
    sent. `path` in the reply echoes the request.
- **Response 400** `index_file_path_outside_root` (#9510): an absolute path
  outside every root, or the root itself. Nothing is indexed (`indexed:
  false`, `chunks: 0`); `message` names both accepted forms.
- **Response 403** `index_file_excluded` (#8922): the write is refused and
  nothing is indexed. `reason` is `excluded_path` — the reindex walker would
  skip this path (`exclude_globs`, `extensions`, `include_paths`,
  `path_filter`, ignore files when the file is on disk, skip dirs, source
  extensions, size caps measured on `content`, or a `..` segment) — or
  `sops_encrypted` — the content is a sops-encrypted file. Either way any
  chunks an earlier write left for the path are removed (`removed_chunks`).
  Carries `indexed: false` and `chunks: 0`. A tombstone write is never refused.
- **Response 503** `index_file_admission_undetermined` (#8922): the
  filesystem could not say whether the path is admitted (an unresolvable
  symlink, a permission error). Nothing is indexed or removed;
  `retryable: true`.
- **Response 409** `index_held` (#9059): the index is held because an
  `exclude_globs` entry does not parse. Nothing is indexed or removed.
  `reason: "invalid_exclude_glob"`, the patterns in `invalid_exclude_globs`,
  `retryable: false`; fix them with `PATCH /indexes/:id/config`.
- **Response 500** `index_file_failed`: the write did not land (quarantine,
  chunk cap, embed failure). Carries `indexed: false` and `message`.

##### `POST /indexes/:id/remove-file`

Remove a file (and all its chunks) from the index.

- **Request body**: `{ "path": "src/auth.rs" }`
- **Response 200**:
  ```json
  { "index_id": "my-project", "path": "src/auth.rs", "removed_chunks": 4 }
  ```
  - `path` (#9236) is index-relative, or absolute under the index root. An
    absolute path is mapped to its index-relative key by text against the raw
    and the canonical root; only when both fail is its parent directory
    canonicalized. The last component is never resolved, so an in-root
    symlink removes its own key, not its target's. A key stored verbatim by
    an absolute `index-file` write before #9510 is removed too. `path` in the reply echoes
    the request.
  - A successful removal also drops the file's content hash, so the next
    reindex indexes the file again.
- **Response 500** `remove_file_failed`: a 500 from the delete itself keeps
  the file's chunks and its hash. A 500 from the hash step comes after the
  chunks are gone; the request is safe to retry, and the retry answers 200
  with `removed_chunks: 0` and clears the hash.
- **Response 400** `remove_file_path_outside_root` (#9236): an absolute path
  outside the root, the root itself, or a path, relative or absolute, that is
  empty, `.`, or holds a `..` segment. Nothing is removed (`removed_chunks: 0`);
  `message` names both accepted forms.

###### Supported network-mount pattern (EFS/NFS/SMB) — issue #3408

**`POST /indexes/:id/index-file` and `POST /indexes/:id/remove-file` are the
officially supported, stability-committed incremental-indexing path for
network-mounted (EFS/NFS/SMB/CIFS) and build/serve-split deployments.** This
is not a fallback or a workaround — it is the correct integration point
whenever the index root is not a local disk local to the daemon's host.

Why this is necessary (rather than just a suggestion): the native file watcher
(`service/watcher.rs`, backed by `notify`'s inotify/FSEvents) is a *local-host
kernel notification* mechanism. It cannot observe a write made by a
*different* host onto a shared network mount — this is a limitation of
inotify/FSEvents themselves, not something this crate can fix by retrying or
reconfiguring the debouncer. A build box that writes to a shared EFS/NFS mount
will never wake a serving box's inotify watch. As of issue #3408 the daemon
detects a network-mounted index root (via `statfs` — see
`service/network_fs.rs`) and refuses to start the watcher for that index
rather than silently reporting healthy while never reacting to changes; see
`indexes_watcher_network_degraded` (`GET /health`) and the `watcher` field
(`GET /indexes/:id/status`) above.

Equivalent MCP tools: `index_file` (`{ index_id, path, content }`) and
`remove_file` (`{ index_id, path }`) — see "MCP Tools" below.

**Worked example — a build box pushes to shared storage; each consumer (e.g. a
CI job, a git post-merge hook, or a small sidecar poller) detects its own
changes and drives the daemon directly:**

```bash
#!/usr/bin/env bash
# Run after `git pull` (or any local mutation of the network-mounted root),
# from a process that has its own view of what changed — e.g. `git diff`
# against the previous HEAD, an fswatch on the LOCAL side of a build step, or
# a CI job's own manifest of touched files. Do NOT rely on the daemon's
# watcher to discover these — see the "why" above.
set -euo pipefail
INDEX_ID="my-project"
DAEMON="http://127.0.0.1:$(trusty-search port)"

# IFS=$'\t': git's --name-status output is TAB-delimited (not generic
# whitespace), so this also handles paths containing spaces correctly. A
# rename line has a THIRD field ("R100<TAB>old_path<TAB>new_path"); reading
# into three variables leaves $new_path empty for D/A/M lines and populated
# only for renames.
git diff --name-status "$PREV_HEAD" HEAD | while IFS=$'\t' read -r status path new_path; do
  case "$status" in
    D)
      curl -sf -X POST "$DAEMON/indexes/$INDEX_ID/remove-file" \
        -H 'Content-Type: application/json' \
        -d "$(jq -n --arg path "$path" '{path: $path}')"
      ;;
    A|M)
      content=$(jq -Rs . < "$path")
      curl -sf -X POST "$DAEMON/indexes/$INDEX_ID/index-file" \
        -H 'Content-Type: application/json' \
        -d "$(jq -n --arg path "$path" --argjson content "$content" \
              '{path: $path, content: $content}')"
      ;;
    R*)
      # Rename (any similarity index, e.g. R100 or R087): $path is the OLD
      # path, $new_path is the new one. git diff --name-status gives no
      # chunk-level delta for a rename, so remove the old path's chunks and
      # index the new path fresh — simplest and correct.
      curl -sf -X POST "$DAEMON/indexes/$INDEX_ID/remove-file" \
        -H 'Content-Type: application/json' \
        -d "$(jq -n --arg path "$path" '{path: $path}')"
      content=$(jq -Rs . < "$new_path")
      curl -sf -X POST "$DAEMON/indexes/$INDEX_ID/index-file" \
        -H 'Content-Type: application/json' \
        -d "$(jq -n --arg path "$new_path" --argjson content "$content" \
              '{path: $path, content: $content}')"
      ;;
  esac
done
```

Note: `index_file` replaces the file's prior chunks, and neither it nor
`remove_file` rebuilds the symbol graph per call (#8959, #9179). Each marks the
graph stale; the daemon rebuilds it once the index has been quiet for 2 s, or
after 60 s under a continuous write stream. Search reads the last built graph
in the meantime; `GET /graph`, `call_chain` and `graph/neighbors` flush pending
writes first. There is
currently no HTTP/MCP-exposed batch variant of `index-file` (the internal
`index_files_batch_no_rebuild` fast path is only used by the full-reindex
pipeline); removal has one, `search.index.files.remove` below (#10110). A consumer that needs to apply a LARGE batch of per-file changes at
once (e.g. after pulling hundreds of commits) should prefer
`POST /indexes/:id/reindex` over looping many single-file `index-file` calls.

##### `search.index.files.remove` (#10110)

Remove every file under a path prefix, or every file in a list, in one call.
Socket-only (no HTTP twin); MCP tool `remove_files`. `remove-file` is
unchanged.

- **Request body**: exactly one of `path_prefix` (string) or `paths` (array of
  at most 10,000 strings), plus `dry_run` (bool, default `false`). Each path is
  index-relative or absolute under a root, mapped with the `remove-file` rules
  (#9236). A prefix matches at a path-segment boundary: `vendor/foo` never
  selects `vendor/foobar/`.
- **Response 200**: `{ "index_id", "dry_run", "matched_files",
  "matched_chunks", "removed_files", "removed_chunks" }`. A dry run answers the
  counts with `removed_*: 0` and changes nothing; the real run then removes
  what it counted.
- **Memory bound**: a view-mode HNSW index is not copied (#10303): the
  removal writes the removed keys to `hnsw.tombstones.json`, one write per
  slice, and the next save of a promoted index folds them in and deletes the
  file. An index already on the heap removes in place. The selected rows are read by redb key
  range, so the removal path itself rehydrates no chunks; the one scheduled
  graph rebuild rehydrates the corpus, and if the scan outlasts its bounded
  wait the rebuild is deferred, the durable mark stays set and the ticker
  retries (#10110). Chunk and entity rows leave in one write transaction per slice of
  500 ids; the call stamps one durable graph-dirty mark, so the symbol graph
  rebuilds once. A committed delete stamps `reindexed_unix` (#9230); the
  selected content hashes are forgotten, so the next reindex indexes the files
  again unless `exclude_globs` excludes them. A reindex that is already
  running and has already scanned a file can add it back. The call is allowed
  while a reindex runs.
- **Response 400** `remove_files_invalid_request`: neither or both selectors,
  an empty list, or more than 10,000 paths. `remove_files_path_outside_root`:
  a path that is empty, `.`, the root (or a whole `@root<n>` root), outside the
  roots, or holds a `..` segment. Nothing is removed.
- **Response 503** `remove_files_busy` (`retryable: true`): a corpus
  rehydrate or another batch removal holds the index. Nothing changed.
- **Response 500** `remove_files_failed` / `hash_forget_failed`
  (`retryable: true`): carries `partial` and the `matched_*` / `removed_*`
  counts committed before the failure. The socket error's `data` is this body.
  A retry finishes the job, including vectors whose rows the failed call
  already deleted and hashes it did not forget.

##### `search.index.embed_missing` (#10551)

Embed only the chunks that have no vector, and settle the semantic stage.
Socket-only (no HTTP twin); MCP tool `embed_missing`; CLI `trusty-search index
embed-missing [--dry-run]`. Use it on an index that reads `degraded` after an
embedder fault (`embedder stdio IPC error: child closed stdout`) with
`semantic_coverage.vectors_present` below `chunk_count`; a full reindex is not
needed.

- **Request body**: `{ "dry_run": false }`. `dry_run: true` reports the gap and
  queues nothing.
- **Response 200**: `{ "index_id", "dry_run", "action", "chunks", "missing",
  "vectors_rejected", "semantic" }`. `action` is `queued` (the missing chunks
  went to the deferred-embed pass; poll `status` until `semantic` is `ready`),
  `would_queue` (dry run), `already_running`, `noop` (nothing missing), or
  `settled` (nothing missing and a `failed` stage was set `ready`). `missing`
  is measured by chunk id; chunks the store durably refused
  (`vectors_rejected`, #8884) are not a gap. A repeat run is a `noop`.
- **Response 409** `embed_missing_not_applicable` (`retryable: false`): the
  vector lane is off (`skip_vector`, `lexical_only`, serve-only) or no embedder
  is wired. `embed_missing_busy` (`retryable: true`): a reindex holds the index.
- **Response 503** `embed_missing_embedder_unavailable` and
  `embed_missing_unreadable` (`retryable: true`): the embedder failed a probe
  embed, or the vector store or corpus could not be read. The stage is not
  touched.
- **Auto-retry**: the daemon runs the same operation by itself for every index
  whose semantic stage is `failed`. A ticker wakes every 30 s; per index it
  waits 30 s, then 60 s, doubling to 15 min, and probes the embedder before it
  resumes. A dead embedder is probed at the 15 min cap indefinitely; a resume
  that was queued and failed again counts against a cap of 5, after which the
  ticker leaves the index to an operator.

##### `POST /indexes/:id/reindex`

Fire-and-forget full reindex. Returns immediately with an SSE stream URL; poll
`GET /indexes/:id/reindex/stream` for progress.

- **Request body** (all fields optional):
  ```json
  { "root_path": "/Users/me/code/my-project", "force": false }
  ```
  - `root_path`: override the path stored on the handle (lets CLI register + reindex in one call).
  - `force`: when `true`, clear the per-index content-hash cache so every file is re-embedded.
- **Response 200**:
  ```json
  {
    "index_id": "my-project",
    "queued": true,
    "stream_url": "/indexes/my-project/reindex/stream"
  }
  ```
- **Response 409** `index_write_quarantined` (#8105): the index's durable
  corpus failed to open, so a reindex could persist nothing. Nothing is
  queued. The body carries `index_id`, `failure_kind`, `queued: false`,
  `retryable`, and a `message` naming the quarantine. A successful corpus
  open lifts the quarantine. For a transient kind (`contention`,
  `open_timeout`) the daemon re-attempts the open on each reindex request and
  every 30 s in the background (#8085, #8958), so `retryable` is `true` and a
  reindex requested after the other opener releases the file proceeds. Any
  other kind answers `retryable: false`; restart the daemon.
- **Response 409** `reindex_already_running` (#8889): a reindex of this index
  is already running. Nothing is queued and the running job's progress entry
  is untouched. The body carries `index_id`, `running` (`run_id`, `origin`,
  `started_unix_ms`, `force`), that job's `stream_url`, `queued: false`, and
  `retryable: true`. Follow the stream, or retry after it ends.
- **Response 503** `reindex_guard_unavailable` (#8889): the one-reindex guard
  could not be checked, so the reindex is refused rather than started
  unguarded. `retryable: false`; restart the daemon.
- **Response 409** `index_held` (#9059): an `exclude_globs` entry does not
  parse, so the index takes no reindex. Same body as `index-file`'s 409, plus
  `queued: false`. Fix the globs with `PATCH /indexes/:id/config`.
- **Response 403** `index_serve_only` (#8883): the index is serve-only on this
  daemon (see "Serve-only indexes" below), so it is never rebuilt here.
  Nothing is queued and the corpus is unchanged. The body carries `index_id`,
  `reason: "serve_only"`, a `message` naming the index and both remedies,
  `queued: false`, and `retryable: false`. The socket's
  `search.index.reindex` answers `CODE_FORBIDDEN` with the same message, and
  the MCP `reindex` tool and `trusty-search index --force` / `reindex` relay it.

##### `GET /indexes/:id/reindex/stream`

SSE stream of reindex progress. **Content-Type**: `text/event-stream` (not JSON).

Event payloads are JSON strings, one per SSE `data:` line, with shapes:

```json
{ "event": "start",    "total_files": 14823 }
{ "event": "progress", "indexed": 1024, "total": 14823, "current_file": "src/auth.rs" }
{ "event": "complete", "indexed": 14823, "elapsed_ms": 142000 }
{ "event": "error",    "message": "<error>" }
```

The handler replays any buffered events to late subscribers before streaming
live updates, so a subscriber that connects after `start` still sees it.

- **Response 404**: no reindex has been queued for this index.

##### `GET /indexes/:id/chunks?offset=&limit=&after=`

Paginated enumeration of all chunks. Two modes:

- **Offset mode** (default, issue #54): stable `(file, start_line)` order; the
  slice `[offset .. offset+limit]`. Simple but O(N log N) per page — it
  materialises and sorts the whole corpus each call, so deep offsets on large
  indexes are slow (and previously 502'd, issue #1325). `next_cursor` is always
  `null` in this mode.
- **Cursor mode** (issue #1325, preferred for deep / bulk enumeration): opt in
  by sending the `after` param. Pages by chunk `id` via an indexed redb B-tree
  seek — O(page) regardless of depth. Send `after=` (empty) to start from the
  first chunk; pass the response's `next_cursor` back as `after` to walk
  forward. `next_cursor` is `null` once the corpus is exhausted. `offset` is
  ignored. Cursor order (by `id`) differs from offset order — pick one mode and
  page consistently; do not seed a cursor walk from an offset page.

- **Query params**:
  - `offset` (optional, default `0`) — offset mode only.
  - `limit` (optional, default `100`, clamped to `1000`).
  - `after` (optional) — cursor mode. Empty string = from the first chunk;
    otherwise the opaque cursor (a chunk `id`) from a prior `next_cursor`.
- **Response 200**:
  ```json
  {
    "index_id": "my-project",
    "total": 14823,
    "offset": 0,
    "limit": 100,
    "chunks": [/* CodeChunk[] */],
    "next_cursor": "src/zzz.rs:10:42"
  }
  ```
  `next_cursor` is the chunk `id` to pass as the next `after`, or `null` when
  the page was the last one (cursor mode) / always `null` (offset mode).

##### Complexity / smells / quality endpoints

> **Moved to trusty-analyze (issue #71).** As of v0.2.0, `CodeChunk` no longer
> carries `complexity_score`, `complexity`, or `blame` fields. Complexity
> hotspots, code-smell findings, and aggregate quality grades are now served by
> the standalone **trusty-analyze** service, which owns the canonical
> cyclomatic / Halstead / cognitive metrics and git-blame integration. The
> previous `GET /indexes/:id/complexity_hotspots`, `GET /indexes/:id/smells`,
> and `GET /indexes/:id/quality` endpoints are not implemented in
> trusty-search.

##### `GET /facts?subject=&predicate=&object=`

Query the optional facts store (used by the KG/IA pipeline). Any combination of
the three filters is allowed; omitted filters match anything.

- **Response 200**:
  ```json
  { "facts": [/* FactRecord[] */], "count": 17 }
  ```
- **Response 503**: facts store not configured.

##### `POST /facts`

Upsert a fact.

- **Request body**:
  ```json
  {
    "subject": "fn authenticate",
    "predicate": "calls",
    "object": "fn verify_token",
    "index_id": "my-project",
    "confidence": 1.0,
    "provenance": ["src/auth.rs:42"]
  }
  ```
  - `confidence` (optional, default `1.0`).
  - `provenance` (optional, default `[]`).
- **Response 200**: `{ "id": 1234567890, "upserted": true }`
- **Response 503**: facts store not configured.

##### `DELETE /facts/:id`

Delete a fact by its u64 hash id.

- **Response 200**: `{ "id": 1234567890, "removed": true }`

##### `search.chat` (formerly `POST /chat`)

Conversational Q&A with auto-injected search context. Needs a local model
server or `OPENROUTER_API_KEY` in the daemon's environment.

- **Request body**:
  ```json
  {
    "index_id": "my-project",
    "message": "How does authentication work?",
    "history": [
      { "role": "user",      "content": "..." },
      { "role": "assistant", "content": "..." }
    ]
  }
  ```
- **Response 200**: forwarded OpenRouter chat-completion payload.
- **Response 503**: `{ "error": "OpenRouter not configured" }` (API key missing).

### MCP Tools

<!-- BEGIN GENERATED: mcp-tools -->
The MCP server registers **25 tools**. Authoritative source: `trusty_search::mcp::tools::tool_descriptors` —
this table is generated from it, not maintained by hand.

| Tool | Arguments | Summary |
|---|---|---|
| `add_root` | `index_id`, `roots` | Add one or more directory trees to an existing index, so one index covers several roots. |
| `chat` | `index_id`, `api_key?`, `history?`, `message?`, `model?`, `question?`, `top_k?` | Ask a natural-language question about the indexed codebase. |
| `console_metrics` | — | Return a ConsoleMetricsReport with daemon health and index aggregate statistics (index_count, warm_boot_degraded, index list with… |
| `create_index` | `id`, `root_path`, `exclude_globs?`, `extra_extensions?`, `follow_links?`, `office_file_max_bytes?`, `source_file_max_bytes?` | Register a new (empty) index. |
| `delete_index` | `index_id`, `delete_data?` | Delete a registered index and all its on-disk data. |
| `document_read` | `path`, `cached_only?`, `index_id?` | Read one document of this session's pinned index: the full text when its estimated tokens are at or under the summarizer's one limit… |
| `embed_missing` | `index_id`, `dry_run?` | Embed only the chunks of an index that have no vector, then settle its semantic stage. |
| `ensure_project` | `project_key`, `name`, `root`, `exclude?`, `profile?` | Find or create the one index of a trusty-mpm project and pin it for its group. |
| `get_call_chain` | `entry_point`, `direction?`, `full?`, `include_source?`, `index_id?`, `max_bytes?`, `max_depth?`, `project?` | Annotated call tree for a function entry point (issue #76). |
| `grep` | `pattern`, `case_insensitive?`, `context?`, `context_after?`, `context_before?`, `files_with_matches?`, `fixed_strings?`, `full?`, `glob?`, `index_id?`, `invert_match?`, `max_bytes?`, `max_count?`, `max_results?`, `multiline?`, `project?`, `word_regexp?` | Search indexed files using regex/literal patterns with ripgrep-compatible options. |
| `index_file` | `index_id`, `path`, `content` | Add or update one file in an index. |
| `index_status` | `index_id?`, `project?` | Get stats for an index (chunk count, root path). |
| `list_chunks` | `after?`, `full?`, `index_id?`, `limit?`, `max_bytes?`, `offset?`, `path_prefix?`, `project?` | Paginated enumeration of every chunk in an index (issue #54). |
| `list_indexes` | — | List all registered indexes on this daemon |
| `reindex` | `index_id`, `root_path?` | Trigger a full reindex of a collection (async, returns immediately) |
| `remove_file` | `index_id`, `path` | Remove a file's chunks from an index |
| `remove_files` | `index_id`, `dry_run?`, `path_prefix?`, `paths?` | Remove every file under a path prefix, or in a file list, from an index in one call. |
| `search` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Unified hybrid search (BM25+vector+KG+RRF) with mode-aware ranking (issue #77). |
| `search_all` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `full_content?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `max_fanout_concurrency?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `serial?`, `top_k?` | When in doubt, use this. |
| `search_health` | `index_id?` | Diagnose this session's search back-end (issue #5264). |
| `search_kg` | `query`, `compact?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `refine_query?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Explore code structure from a known seed — either a chunk_id (from a previous search result) or a symbol name. |
| `search_lexical` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Find code by exact symbol name, regex, or literal string. |
| `search_semantic` | `query`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Find code by meaning, not by literal text. |
| `search_similar` | `file`, `function?`, `index?`, `top_k?` | Find chunks semantically similar to a given file/function via HNSW (issue #31) |
| `typeahead` | `query`, `index_id?`, `limit?`, `mode?`, `project?` | Fast per-keystroke autocomplete suggestions for an index. |
<!-- END GENERATED: mcp-tools -->

## Stack

- **Language**: Rust 2021
- **Async runtime**: tokio (full features)
- **HTTP**: axum 0.8 types for the transport-neutral cores (no listener since #9214)
- **Vector store**: usearch 2.25 (HNSW), wrapped in `Arc<RwLock<>>` for concurrent reads
- **Embeddings**: fastembed 5.x (ONNX, all-MiniLM-L6-v2, 384-dim, SIMD/AVX2/NEON)
- **Lexical**: BM25 (zero-dep port from trusty-agents' `context/bm25.rs`, since cut in #11632)
- **KV store**: redb 2.6 (chunk metadata, file→chunks mapping, `_meta` schema version)
- **File watching**: notify 6 + notify-debouncer-mini 0.4 (500ms debounce, fsevent)
- **Code parsing**: tree-sitter 0.24 (rust, python, js, ts, go, java, c, cpp)
- **Graph**: petgraph 0.6 (`SymbolGraph` for callers_of / callees_of)
- **Concurrency**: dashmap 5 (`IndexRegistry`), lru 0.12 (embedding cache),
  rayon 1 (parallel chunk hashing)
- **Serde**: serde + serde_json
- **Errors**: anyhow (app), thiserror (lib)
- **Tracing**: tracing + tracing-subscriber (env-filter)
- **CLI**: clap 4 (derive)
- **HTTP client**: reqwest 0.12 (rustls-tls, no native-tls dependency)
- **Progress display**: indicatif (progress bars during reindex)
- **Content hashing**: sha2 (stable file fingerprints for incremental reindex skip)

## Schema Versioning and Migrations

trusty-search uses a forward-only, idempotent migration framework to evolve the
redb corpus schema across releases without requiring manual reindexing.

### How it works

Each redb corpus database contains a `_meta` table (keyed `&str → &[u8]`) that
stores a 4-byte little-endian `u32` under the key `"schema_version"`. Legacy
databases without this table are treated as version 0.

On daemon startup (after `restore_indexes`), the framework:
1. Reads each index's stored `schema_version` from redb.
2. Computes the migration chain: all registered migrations whose
   `source_version >= current`.
3. Applies each migration in sequence, writing the new `schema_version` to redb
   **after** each successful `apply` (crash-safe: a crash before the write
   causes a retry on next startup; idempotent `apply` implementations make
   retries safe).
4. Runs per-index migrations in background `tokio::spawn` tasks — the daemon
   continues serving queries while migration runs.

Set `TRUSTY_DISABLE_MIGRATIONS=1` to skip auto-migrations.

### Adding a new migration

1. Create `src/core/migration/m00<N>.rs` implementing `Migration` (`source_version`,
   `target_version`, `description`, `apply`). The `apply` method must be
   idempotent.
2. Register it in `MigrationRegistry::new()` in `src/core/migration/mod.rs`.
3. Increment `CURRENT_SCHEMA_VERSION` in the same file.
4. Add unit tests in `m00N::tests` (especially idempotency) and add a
   `changelog.d/` fragment.

### Key types

| Type | Location | Purpose |
|---|---|---|
| `CURRENT_SCHEMA_VERSION` | `core::migration` | Monotonic `u32`; bump per migration |
| `Migration` (trait) | `core::migration` | `source_version`, `target_version`, `description`, `apply` |
| `MigrationRegistry` | `core::migration` | Ordered list of all migrations; `chain_from(v)` |
| `run_migrations` | `core::migration` | Runner: reads version, applies chain, writes version |
| `META_TABLE` | `core::migration` | redb `_meta` table definition |
| `M001PerPubConstRust` | `core::migration::m001` | Re-chunk Rust `pub const`/`pub static` (issue #143) |

---

## Multi-Request Design

- `Arc<SearchAppState>` shared by every socket method and ticker
- `DashMap<IndexId, Arc<IndexHandle>>` is shard-locked — different indexes never
  contend for locks
- `IndexHandle.indexer: Arc<RwLock<CodeIndexer>>` — reader-priority RwLock; many
  concurrent searches against the same index never block each other
- Indexing operations use `tokio::sync::Semaphore` to prevent thread-pool starvation
  (carry-over fix from trusty-agents BUG-2)
- Each socket connection is served on its own task, so concurrent callers do not queue
  behind each other

## Performance Targets

- **Sub-10ms p50 warm query** on a 100k-chunk index
- **10× faster than ripgrep** on whole-repo conceptual queries
- **HNSW pre-warmed**: index loaded at daemon start, never paged out
  (`Duration::MAX` cool-after)
- **LRU embedding cache** (256 entries): repeated queries skip the embedder entirely
- **~2–3 min for a 14k-file repo** (4 optimizations: INT8 quantized model
  `AllMiniLML6V2Q`, batch upsert into HNSW, split lock via
  `parse_and_embed_files` / `commit_parsed_batch`, batch size 512)

## Embedder Configuration (Environment Variables)

`trusty-search start` selects an embedding back-end based on the `TRUSTY_EMBEDDER`
environment variable (issue #110 Phase 2):

| `TRUSTY_EMBEDDER` value | Behaviour |
|-------------------------|-----------|
| unset / `auto`          | **Default, platform-aware (epic #3524 slice 6, PR 5/5 — the default flip).** Resolves via `resolve_default_embedder_mode()`: **on Apple Silicon (aarch64 macOS), always** serves on the ort stdio sidecar immediately while bootstrapping the python/MPS sidecar in the background and hot-swapping when ready (see "Graceful Apple-Silicon default" below) — no ship-gate env var required; with `TRUSTY_EMBEDDER_PYTHON_EAGER` enabled on a non-Apple-Silicon host, takes the eager blocking `python` path below instead; otherwise (every other platform) arms a `LazyEmbedderHandle` at boot (issue #315 — deferred spawn): `trusty-embedderd --stdio` is spawned on the **first embed request** (reindex, hybrid search, `context_inference`), not at daemon startup. |
| `stdio`                 | **Permanent user override back to ort — the escape hatch.** Always the plain ort stdio sidecar (identical to the unset/`auto` fallback on non-Apple-Silicon hosts), even on Apple Silicon where it is now the ONLY way to opt back out of the graceful-Python default — never routed through the platform-aware resolution (see `is_forced_ort_override`). `trusty-embedderd` is a **required runtime dependency** for this and the default ort path — binary discovery runs at boot and fails fast with an install hint if the binary is missing. **`cargo install trusty-search` installs `trusty-embedderd` automatically.** |
| `python`                | **Explicit Python/MPS sidecar, eager/blocking, any platform (epic #3524).** Eagerly bootstraps a pinned `uv`-managed venv (torch + sentence-transformers) at `start`, then lazy-spawns `trusty-embedderd-py` speaking the exact same stdio JSON-RPC 2.0 protocol as the Rust sidecar. On Apple Silicon this embeds ~2.4x faster than the ort path with numerically identical (>=0.999 cosine) results — though on Apple Silicon the unset/`auto` default already reaches the same sidecar non-blocking, so this explicit value is mainly useful for testing the sidecar off Apple Silicon or forcing the eager/blocking startup path. On ANY bootstrap or launcher-discovery failure, falls back to the Rust ort stdio sidecar so search never hard-fails, and reports it: `embedder_bootstrap` `failed` (startup) or `fell_back_to_ort` (runtime), with the cause in `meta.embedder.note` and `/health` `degraded` (#9970) — see "Python/MPS sidecar tuning" below. Requires `uv` installed (or `TRUSTY_UV_BIN` set) and ~3 GB free disk on first use. |
| `in-process` / `local`  | Explicit escape hatch — in-process ONNX embedding. Use for tests, debugging, or environments where the sidecar cannot be installed. **Never activated silently**: you must set this variable explicitly to use the in-process path. |
| `http://…`              | HTTP remote — `POST /embed` to a manually-managed `trusty-embedderd` HTTP listener. |
| `unix:/path/to/sock`    | UDS remote — JSON-RPC 2.0 to a manually-managed `trusty-embedderd --socket` listener. |
| `candle`                | Candle Metal backend (requires `--features candle`). |

### Graceful Apple-Silicon default (epic #3524 slice 6, PR 5/5 — the default flip)

On Apple Silicon (aarch64 macOS), `trusty-search start` serves on the ort
stdio sidecar immediately (zero HTTP-listener delay) while a detached
background task bootstraps the python/MPS sidecar, proves it with one real
readiness-probe embed call, and hot-swaps the running embedder over to it.
When every startup attempt fails on the readiness probe, or on a network
failure or timeout during the venv build (#9971), the bootstrap keeps
retrying in the background (#9949) after 2, 5 and 10 minutes, then every 30
minutes, and hot-swaps on the first success; ort serves throughout.
`/health`'s `embedder_bootstrap` reports `"retrying"` (and `status:
"degraded"`), and its `python_bootstrap` object carries `state`, `attempts`,
`last_error` and `next_retry_at` (RFC 3339 UTC), plus `phase` and `note`
(#9970, below). Only a permanent failure — the
launcher is missing, or the venv build fails for a reason other than a
network failure or timeout (low disk, `TRUSTY_UV_FETCH=0` with no uv, a
failed local step; #9971) — is terminal: the
first one ends the bootstrap, the daemon stays on ort for its lifetime and
`embedder_bootstrap` reports `"failed"`, with `last_error` naming the cause.
After python serves, a sidecar whose supervisor gives up
(`TRUSTY_EMBEDDERD_MAX_RESTARTS`) is swapped back to ort with
`embedder_bootstrap: "fell_back_to_ort"`, and python is re-armed on the same
backoff (#12582): `python_bootstrap.next_retry_at` says when, `last_error`
why, and `active` / `intended` which backend serves and which is wanted. The
backoff continues across deaths rather than restarting, so a python that
keeps dying is retried at most every 30 minutes; a python that served at
least 30 minutes before dying starts again at the 2-minute step. A re-arm
never ends on a permanent failure (a missing launcher, say): python has run
in this daemon before, so the daemon stays on `fell_back_to_ort` with
`last_error` set and tries again at the next step.
Each attempt looks up the launcher before any venv work, so a missing
launcher creates no venv and downloads nothing (#9468). Each attempt's budget (N x `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS`,
capped at 3x) is also the supervisor's spawn timeout, and only the first
attempt runs the full-import venv recheck. **This is now the default on Apple Silicon** — validated by the
epic #3524 slice 2-4 spike (numerically identical results, ~2.4x faster) and
soaked per PR #3610 before this flip. The prior ship-gate env var
(`TRUSTY_PY_DEFAULT`) has been retired; `TRUSTY_EMBEDDER=stdio` is now the
one documented, permanent way back to the unchanged ort behavior. Non-Apple-
Silicon hosts are completely unaffected (unchanged ort default).

| Variable | Default | Purpose |
|----------|---------|---------|
| `TRUSTY_EMBEDDER=stdio` | — | **User escape hatch.** Forces the unchanged ort stdio sidecar on any platform, including Apple Silicon — bypasses the platform-aware default resolution entirely (see `is_forced_ort_override`). |
| `TRUSTY_EMBEDDER_PYTHON_EAGER` | unset (off) | Reaches the existing eager, blocking `python` arm (identical to explicit `TRUSTY_EMBEDDER=python`) via unset/`auto` instead of an explicit value. Not platform-gated, but only reachable off Apple Silicon — on Apple Silicon the graceful default wins outright (see `resolve_default_embedder_mode_for`'s precedence doc). |
| `TRUSTY_PY_BOOTSTRAP_RETRIES` | `2` | Number of bootstrap→probe attempts the background orchestrator makes (linear backoff between attempts) before it moves to background retries (`Retrying`, on a probe failure — #9949); a permanent failure ends the bootstrap on its first attempt (`Failed`, #9468). Ort serves throughout. A malformed or `0` value falls back to the default. |

### Python/MPS sidecar tuning (`TRUSTY_EMBEDDER=python` path only)

| Variable | Default | Purpose |
|----------|---------|---------|
| `TRUSTY_UV_BIN` | — (PATH search) | Explicit path to the `uv` binary used to bootstrap the venv (`uv python install`, `uv venv`, `uv export`, `uv pip sync`). Must point to an existing file if set; otherwise `uv` is located on `PATH` and the well-known install dirs, then in the verified cache `<data>/py-embedder/uv/0.12.23/uv`, and finally fetched over HTTPS and checked against an embedded SHA-256 (#9966). |
| `TRUSTY_UV_FETCH` | unset (on) | `0`/`false`/`off`/`no` turns the uv download off (#9966). With no uv found the bootstrap then fails naming this variable and `TRUSTY_UV_BIN`, and the daemon stays on ort. |
| `TRUSTY_EMBEDDERD_PY_BIN` | — (sibling/PATH search) | Explicit path to the `trusty-embedderd-py` launcher binary. Overrides the sibling-binary/PATH discovery `locate_launcher_binary` performs. **`cargo install trusty-search` installs the launcher next to `trusty-search`** (#9468), where the sibling search finds it; the trusty-embedderd-py crate is library-only. |
| `TRUSTY_PY_BOOTSTRAP_TIMEOUT_SECS` | `600` | Bounded timeout applied to each individual `uv` bootstrap step (python install, venv create, export, pip sync) and to the post-build import+embed smoke test. Each step gets one retry on a transient failure. |
| `TRUSTY_DEVICE` | `auto` | Device selection inside the sidecar: `auto` (MPS if available, else CUDA, else CPU), `gpu` (same as `auto` but logs a warning if it falls back to CPU), or `cpu` (force CPU). |
| `TRUSTY_PY_EMBED_FP16` | unset (fp32) | Set to `1`/`true`/`yes`/`on` to opt into fp16 on MPS/CUDA (~1.3x faster; cosine similarity still >= 0.9999 vs the fp32 reference per the spike). fp32 is the default everywhere, including MPS/CUDA. |
| `TRUSTY_PY_EMBED_BATCH_SIZE` | unset | Python-sidecar-specific batch-size override; wins over the forwarded `TRUSTY_EMBED_BATCH_SIZE`. Clamped to at most 512 on MPS (Apple Silicon unified memory) and to at least 1 everywhere; falls back to 256 when unset and nothing is forwarded. |
| `TRUSTY_EMBEDDERD_PY_IDLE_SHUTDOWN_SECS` | `1800` | **Python-arm idle-shutdown override (epic #3524 fast-follow).** The shared `TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS` default (300s) is tuned for the lightweight Rust ort sidecar; the Python/MPS sidecar's cold restart is cheap (~2.5–3s: torch import + model load + one MPS warmup) but still worth avoiding mid-session, so this arm defaults to **1800s (30 min)** instead — the sidecar survives a typical work session's think-time gaps while still reclaiming its ~500 MB after genuine extended idle (matters on the 16 GB minimum-spec tier). Resolution precedence: this var (if set, including `0`) always wins; else an explicitly-set shared `TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS` (any value, including `0`) is honoured; else the python-specific 1800s default applies. Set `0` for always-warm (idle-shutdown disabled) on higher-RAM machines. Has no effect on the default ort/`stdio` arm. |

### Supervisor tuning (stdio-sidecar path only)

| Variable | Default | Purpose |
|----------|---------|---------|
| `TRUSTY_EMBEDDERD_BIN` | — | Explicit path to the `trusty-embedderd` binary. Overrides PATH search. Must point to an existing file if set. |
| `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS` | `30` | How long to wait for the sidecar's readiness probe. The supervisor multiplies it by `1 + load1/ncpu` (capped by `TRUSTY_EMBEDDERD_STARTUP_LOAD_SCALE_MAX`); a recycle replacement or crash respawn gets at least 120 s before that scaling (#10207). |
| `TRUSTY_EMBEDDERD_STARTUP_LOAD_SCALE_MAX` | `4` | **Load-aware startup probe (#10207).** Ceiling on the host-load multiplier applied to the sidecar startup timeout. `0` or `1` turns load scaling off. |
| `TRUSTY_QUERY_EMBED_DEADLINE_MS` | `5000` | **Query-embed deadline (#10194).** How long a per-index query waits for its query embed on a cache miss. Past it, whether the sidecar is cold or warm but busy, an unpinned query answers from the lexical lane (`meta.vector_unavailable: true`, `meta.embedder_error` names this variable). A query pinned to `stage: semantic` takes no deadline and does not consult the gate: it waits for the embed up to the query budget (`TRUSTY_QUERY_TIMEOUT_SECS`), so a cold spawn that finishes inside it answers hybrid; a failed embed is still `503 vector_unavailable`. The embed (and any sidecar spawn under it) keeps running detached, so later queries are hybrid; while an abandoned embed runs, later unpinned cache misses on that index degrade at once, for at most 60 s. `0` disables the deadline. The all-index fan-out uses `TRUSTY_SEARCH_FANOUT_EMBED_TIMEOUT_MS` instead. |
| `TRUSTY_EMBEDDERD_RESTART_BACKOFF_MAX_SECS` | `60` | Exponential back-off ceiling between crash restarts. |
| `TRUSTY_EMBEDDERD_MAX_RESTARTS` | `5` | Maximum restarts before the supervisor gives up. |
| `TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS` | `300` | **Idle shutdown (issue #315; default flipped to 300s in #2315).** After this many seconds with no embed request the sidecar is SIGTERM/SIGKILLed and the spawn gate is reset so the next request triggers a fresh spawn. Defaults to `300` (5 min): an idle `trusty-embedderd` was measured pinning ~2.9 GB RSS indefinitely, so it is now reclaimed at rest; the cold-respawn cost on the next request is ~2–15 s. The watchdog never kills a request mid-flight — an in-flight counter defers eviction until the request completes. Set `0` to explicitly disable idle-shutdown (old always-resident behaviour). |
| `TRUSTY_EMBEDDERD_CALL_TIMEOUT_SECS` | `120` | **Per-call deadline (fix: reindex-stall).** Maximum seconds to wait for a single `embed_batch` response from the sidecar. Under memory pressure (Apple Silicon unified memory) the sidecar can stall mid-batch; this deadline converts an indefinite hang into a fast error so the reindex task can emit a terminal SSE event and the supervisor can notice a stalled child. Increase only on machines with very large batches or extremely slow model init. |
| `TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS` | `60` | Overall timeout for the initial embedder init (all modes). |
| `TRUSTY_EMBEDDERD_RECYCLE_FOOTPRINT_MB` | `4096` | **Recycle by footprint (#9828).** When the sidecar's footprint (macOS physical footprint, Linux `VmRSS`) exceeds this many MB, the supervisor starts a replacement, swaps it in, drains the old sidecar's in-flight calls, then stops it. A recycle is never counted toward `TRUSTY_EMBEDDERD_MAX_RESTARTS`. Three consecutive failed footprint reads recycle once (`footprint_unreadable`); further failures recycle nothing until a read succeeds (max age still applies). `0` disables. |
| `TRUSTY_EMBEDDERD_RECYCLE_HARD_FOOTPRINT_MB` | 2x `TRUSTY_EMBEDDERD_RECYCLE_FOOTPRINT_MB` | **Hard footprint limit (#10207).** Bounds the sidecar when a recycle cannot start its replacement. Checked on every recycle check, during a recycle back-off hold, and while a replacement is starting. Over it, the sidecar is killed like a crash and respawned at once; each kill counts toward `TRUSTY_EMBEDDERD_MAX_RESTARTS` (`/health` `embedder_recycle.hard_footprint_kills`) and becomes the last-recycle record: `last_trigger` `hard_footprint`, `last_old_pid`, `last_new_pid` (null until the respawned sidecar serves) and `last_recycle_unix_secs`. `last_footprint_mb` is the footprint any trigger fired on, null when it was not read (#12387). A value not above the recycle ceiling is ignored with a WARN. `0` disables. |
| `TRUSTY_EMBEDDERD_RECYCLE_MAX_AGE_SECS` | `21600` | **Recycle by age (#9828).** Same graceful recycle once the sidecar is this many seconds old (6 h). `0` disables. |
| `TRUSTY_EMBEDDERD_RECYCLE_MAX_CALLS` | `100000` | **Recycle by call count (#9828).** Same graceful recycle once the sidecar has served this many embed calls (the startup probe is not counted). `0` disables. |
| `TRUSTY_EMBEDDERD_RECYCLE_CHECK_SECS` | `30` | How often the three recycle triggers are evaluated (minimum 1). A sidecar is never judged before its second check. A recycle on a fresh sidecar's first judged check, or a replacement that fails to start, holds the next recycle for twice this interval, doubling per repeat up to 1 h; `/health` `embedder_recycle.backoff_*` shows the hold. |
| `TRUSTY_EMBEDDERD_RECYCLE_DRAIN_SECS` | `60` | During a recycle the old sidecar is stopped once no call is in flight on it (new calls already go to the replacement). This bound applies only when no call on it has finished for this long; it is never below the per-call timeout plus 5 s, so `0` means that floor. |

---

## Memory Tuning (Environment Variables)

> **Supported hardware: 24 GB target, 16 GB minimum, documented degrade
> below (#6820, epic #6802).** 24 GB is the size the suite is tuned for; it
> sits inside the `Medium` band and needs no boundary of its own. 16 GB is
> the minimum supported configuration. **Below 16 GB the daemon no longer
> exits** — it warns once at startup and serves on the reduced `Degraded`
> caps (see the tier table below). It used to `bail!` here, so a 12 GB
> laptop got no search at all rather than a smaller one. Indexing large
> codebases on a `Degraded` host is slower and evicts resident state more
> aggressively; it is not a supported configuration, only a working one.
> `TRUSTY_SKIP_RAM_CHECK=1` silences the advisory.

The daemon caps several in-memory structures to keep RAM bounded on
long-running deployments (issue #75). **Defaults are computed from detected
system RAM at daemon startup.** Since #6820 the RAM read, the tier bands, and
the proportional formulas live in `trusty_common::machine_tier` — shared with
trusty-memory so the two daemons cannot disagree about the host — and
`src/core/memory_policy/` layers this daemon's own caps and env overrides on
top of the resulting `MachineBudget`. Env vars always override the auto-tuned
values; precedence is **shell env > `daemon.env` > tier default**.

### Auto-tuned defaults (per tier)

> **Note:** `MEMORY_LIMIT_MB` is now computed dynamically as
> `clamp(system_RAM × 25%, 1 GiB, 64 GiB)`. The table shows representative
> values per tier. Set `TRUSTY_MEMORY_LIMIT_MB` to override.

`MemoryPolicy::detect()` reads `hw.memsize` (macOS) or `/proc/meminfo`
(Linux) at daemon startup and selects one of four tiers. **Issue #3657:** on
Linux, if this process is confined to a smaller ceiling by a cgroup
(systemd `MemoryMax=`/`MemoryHigh=`, Docker `--memory`, Kubernetes resource
limits) — `/proc/meminfo` reports the HOST's total RAM, not the cgroup's —
the detector resolves THIS process's own cgroup path from
`/proc/self/cgroup` (a systemd-managed service like `trusty-search.service`
lives at a NESTED path such as `/system.slice/trusty-search.service`, not
the cgroupfs root) and reads `memory.max` (cgroup v2) or
`memory.limit_in_bytes` (cgroup v1) at that nested location, using whichever
ceiling is smaller (falling back to the cgroupfs root only when
`/proc/self/cgroup` itself is unreadable). Without this, a host with far
more physical RAM than the cgroup allows this one service could auto-tune
`TRUSTY_MEMORY_LIMIT_MB` *above* the cgroup's actual hard limit, silently
defeating the issue #2846 enforcement ticker (its high-water check would
never cross before the kernel's cgroup OOM-killer fires).

Four tiers. Only `EMBEDDING_CACHE`, `BM25_CORPUS_CAP`, `MAX_KG_NODES`, and
`MAX_RESIDENT_INDEXES` are keyed off the tier itself; `MEMORY_LIMIT_MB`,
`MAX_CHUNKS`, and `MAX_BATCH_SIZE` scale continuously with actual RAM, so the
representative host in each row is one point on a line, not a bucket.

| Tier | Total RAM | `EMBEDDING_CACHE` | `BM25_CORPUS_CAP` | `MAX_KG_NODES` | `MAX_RESIDENT_INDEXES` | batch-size hard cap |
|------|-----------|-------------------|-------------------|----------------|------------------------|---------------------|
| **Degraded** (#6820) | < 16 GB | 500 | 50 000 | 75 000 | 2 | 64 |
| Medium | 16–31 GB | 1 000 | 100 000 | 150 000 | 8 | 128 |
| Large | 32–63 GB | 10 000 | 400 000 | 300 000 | 12 | 256 |
| XLarge | ≥ 64 GB | 20 000 | 400 000 | 500 000 | 16 | 512 |

🔴 **The `MAX_RESIDENT_INDEXES` column is new in #6821 and it is the one cap
that changes an existing host's behaviour on upgrade.** Before it, an unset
`TRUSTY_MAX_RESIDENT_INDEXES` disabled residency entirely. A host that wants the
old posture sets `TRUSTY_MAX_RESIDENT_INDEXES=off`; a host that already sets a
number is unaffected. The same number also caps eager warm-boot when
`TRUSTY_WARMBOOT_MAX_INDEXES` is unset, so the boot never reaches a peak the
sweep would then have to park back down.

The continuous caps, at representative host sizes. `MEMORY_LIMIT_MB` is
`clamp(RAM × 25%, 1 GiB, 64 GiB)`; `INDEX_MEMORY_LIMIT_MB` is
`clamp(RAM × 75%, 2 GiB, 96 GiB)`; `MAX_CHUNKS` is
`clamp(MEMORY_LIMIT_MB × 50, 50 000, 800 000)`; `MAX_BATCH_SIZE` is
`clamp(INDEX_MEMORY_LIMIT_MB × 0.75 / 32, 32, 512)`.

| Host RAM | Tier | `MEMORY_LIMIT_MB` | `INDEX_MEMORY_LIMIT_MB` | `MAX_CHUNKS` | `MAX_BATCH_SIZE` |
|----------|------|-------------------|-------------------------|--------------|------------------|
| 12 GB | Degraded | 3 072 | 9 216 | 153 600 | 216 |
| 16 GB (minimum) | Medium | 4 096 | 12 288 | 204 800 | 288 |
| **24 GB (supported target)** | Medium | **6 144** | **18 432** | 307 200 | 432 |
| 32 GB | Large | 8 192 | 24 576 | 409 600 | 512 (ceiling) |
| 64 GB | XLarge | 16 384 | 49 152 | 800 000 (ceiling) | 512 (ceiling) |
| 128 GB | XLarge | 32 768 | 98 304 (ceiling) | 800 000 (ceiling) | 512 (ceiling) |

The batch-size hard cap only constrains an explicit `TRUSTY_MAX_BATCH_SIZE`
override — the auto-derived defaults above sit below it, and
`TRUSTY_MAX_BATCH_SIZE_EXPLICIT=1` bypasses it.

The resolved policy is logged at daemon startup so operators can confirm
which tier was selected. If RAM detection fails on an unsupported OS, the
daemon assumes 8 GB — the `Degraded` tier — with a `tracing::warn!`.

### Per-variable reference

| Variable | Description |
|----------|-------------|
| `TRUSTY_MAX_CHUNKS` | Hard cap on chunks per index. Also clamps HNSW reserve growth, so a single index never holds more than this many vectors. New chunks past the cap are dropped with a warning. |
| `TRUSTY_EMBEDDING_CACHE` | LRU capacity for the in-memory chunk-embedding cache (≈1.5 MB per 1 000 entries at 384-dim f32). Evicted entries are gracefully re-embedded or fall back to relevance-only MMR. |
| `TRUSTY_MAX_BATCH_SIZE` | Hard cap on the embedding batch size used inside `parse_and_embed_files` (chunks per ONNX `embed_batch` call). Auto-derived from `TRUSTY_MEMORY_LIMIT_MB` as `floor(limit_mb × 0.75 / 55)` and clamped to `[32, 512]`, where 55 MB is the empirical ORT transient arena cost per batch slot (issue #95). Tier defaults: Medium (4 GB)=55, Large (8 GB)=111, XLarge (16 GB)=223. Setting this env var explicitly always wins. ORT allocates working memory proportional to batch size *during* each call, so the between-batch RSS poller cannot catch intra-call spikes; this formula bounds the spike below the soft cap. |
| `TRUSTY_BM25_CORPUS_CAP` | Maximum number of live BM25 documents per index. Once reached, new chunks are dropped from the lexical index (the HNSW lane still indexes them). Updates to existing chunks are always honoured. A single warn is logged on first cap hit. |
| `TRUSTY_MAX_KG_NODES` | Maximum number of nodes in the symbol-graph per index. Set to `0` to disable the cap entirely. |
| `TRUSTY_MEMORY_LIMIT_MB` | Soft RSS ceiling. Enforced in two places: (1) the reindex pipeline skips remaining batches with a `tracing::warn!` when hit (partial index preserved; `memory_limit_hit: true` in the SSE `complete` event); (2) the steady-state memory-pressure enforcement ticker (issue #2846) sheds evictable caches across every resident index once RSS crosses `TRUSTY_MEMORY_HIGH_WATER_PCT`% of this ceiling. Auto-tuned to ~25% of host RAM when unset. **Note (issue #3683 slice 3):** on Linux, (2) now compares against anon RSS by default, not total RSS — see `TRUSTY_MEMORY_ENFORCE_MEASURE`'s upgrade note below before relying on an existing limit as an OOM backstop. |
| `TRUSTY_MEMORY_ENFORCE_SECS` | Cadence (seconds) at which the memory-pressure enforcement ticker samples process RSS (issue #2846). Default `30`. `0` disables the ticker entirely (it never spawns) — use when an external cgroup (`MemoryMax`) already caps the process. |
| `TRUSTY_MEMORY_HIGH_WATER_PCT` | High-water mark, as a percent of `TRUSTY_MEMORY_LIMIT_MB`, at which the enforcement ticker begins reclaiming evictable in-memory caches (raw chunk text, BM25 corpus, per-file entities, promoted HNSW heap copy — all durable-corpus-backed and lazily rehydrated, so reclaim is non-destructive). Default `90`, clamped to `[50, 100]`. **Hysteresis:** a sweep only reclaims again once RSS has risen past the RSS observed right after the previous sweep — a host whose steady-state RSS simply sits at/above the mark does not force a full-fleet cache clear on every tick forever; the baseline resets once RSS drops back under the mark. |
| `TRUSTY_MEMORY_ENFORCE_MEASURE` | Which RSS reading the memory-pressure enforcement gate above (`over_high_water`, its hysteresis baseline, and the sweep's `target_freed_mb` budget) compares against `TRUSTY_MEMORY_LIMIT_MB` (issue #3683 slice 3 — Defect 3). `anon` reads `/proc/<pid>/status`'s `RssAnon` (Linux only — anonymous heap/stack pages, excluding file-backed mmap pages the kernel can reclaim on its own). `total` reads the same total-RSS figure `/health` reports. Default `anon` on Linux, `total` on macOS (macOS's total-RSS reading already goes through `phys_footprint`, which already excludes reclaimable file-backed pages — see `core::memguard::anon_rss_mb_for_pid`'s doc comment). Case-insensitive; unset or any other value falls back to the platform default with a `tracing::warn!`. If `anon` is selected but `RssAnon` is permanently unavailable on this host (pre-4.5 kernel, hardened/restricted container), enforcement degrades to `total` automatically (once, with a `tracing::warn!`) rather than silently disabling the enforcement ticker forever. Total RSS is always still sampled and stays visible in `/health` and this ticker's log lines for operator context regardless of which measure gates enforcement — this only changes the ENFORCEMENT decision. Gated on the #3683 RCA finding that total RSS on a large NFS/EFS-backed index reads as permanently over the ceiling (file-backed redb mmap pages dominate it) even when a reclaim sweep frees almost nothing durable. **Upgrade note:** anon RSS is always `<=` total RSS, so on a Linux host upgrading into this default, the SAME `TRUSTY_MEMORY_LIMIT_MB` now trips the pressure sweep — and, more importantly, the `TRUSTY_MEMORY_RESTART_ON_LIMIT` hard-limit restart — LATER (at a higher real memory footprint) than it did pre-slice-3. If that limit was tuned as an OOM backstop under total-RSS semantics, re-validate (and likely lower) it after upgrading, or set `TRUSTY_MEMORY_ENFORCE_MEASURE=total` explicitly to preserve the exact prior trip point. |
| `TRUSTY_MEMORY_RESTART_ON_LIMIT` | Opt-in last resort (issue #2846). When `1`/`true`/`yes`/`on` AND RSS is still at/over the hard `TRUSTY_MEMORY_LIMIT_MB` after a reclaim sweep (i.e. the growth is un-evictable — allocator fragmentation, native ONNX/usearch arenas, or a true leak), the daemon gracefully drains in-flight requests and exits so a supervisor (launchd/systemd) respawns it; warm-boot reloads every index from disk, so no data is lost. **Defaults OFF** — only safe under a supervisor; an unsupervised daemon would not restart. |
| `TRUSTY_CHUNKS_IDLE_EVICT_SECS` | BASE idle window (seconds) after which a durably-backed index's in-memory `chunks` map (raw `RawChunk` text), BM25 corpus (`doc_terms` — a full tokenized second copy of every chunk's text), and per-file entity map are all evicted to reclaim heap (issue #2162 extended BM25 + entities onto the same window). Default `300` (5 min, raised from a 60s default in issue #3683 slice 2 — the 60s default from issue #2166 thrash-evicted large/expensive-to-rehydrate indexes on essentially every idle tick; see `DEFAULT_CHUNKS_IDLE_EVICT_SECS`). This is only the FLOOR: the actual per-index window is this value scaled up by that index's own measured/estimated rehydrate cost — see `TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS` below. The query hot path materialises results from the mmap-backed redb corpus, so the in-memory copies are only a convenience cache once a durable corpus is wired; evicting them on idle shrinks a quiet daemon to its durable baseline and every in-memory reader (`grep` fallback, `list_chunks`, `get_call_chain`, BM25 search, entity-exact-match) lazily rehydrates from redb on next access. Set `0` to disable eviction entirely (no scaling is applied in this case either). The symbol graph stays hot regardless (rebuilding it is far more expensive than a redb read). A background ticker drives both evictions every 60 s, oldest-idle-first. Indexes without a durable corpus (BM25-only / tests) are never evicted. |
| `TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS` | Cost-scaling unit (milliseconds) for the idle-eviction window above (issue #3683 slice 2). Formula: `scaled_secs = TRUSTY_CHUNKS_IDLE_EVICT_SECS × (1 + rehydrate_cost_ms / this_value)`, capped at 6h. `rehydrate_cost_ms` is that specific index's own MEASURED last rehydrate duration (scan through commit, #10192) once it has rehydrated at least once in this process's lifetime, otherwise an ESTIMATE from its on-disk chunk count (`CorpusStore::chunk_count`, calibrated so a 315K-chunk corpus estimates ≈31.5s, inside the #3683 incident's observed 27-40s band). Default `1000` (1s of cost earns one extra base-window multiple — e.g. a 30s-to-rehydrate index idles ≈31× longer than a sub-millisecond one at the same base). `0` disables cost-scaling entirely: every index reverts to the flat `TRUSTY_CHUNKS_IDLE_EVICT_SECS` window regardless of size. |
| `TRUSTY_MEMORY_PRESSURE_EXEMPT_IDLE_SECS` | Recency-exemption floor (seconds) for the memory-pressure sweep (issue #3683 slice 2 — distinct ticker/mechanism from the idle-eviction window above; see `TRUSTY_MEMORY_ENFORCE_SECS`/`TRUSTY_MEMORY_HIGH_WATER_PCT`). An index idle LESS than this is exempt from the sweep's first pass — a hot, actively-queried index is never the first thing cleared just because RSS crossed the high-water mark. Default `30`. If the exemption-respecting pass can't free enough to get back under the high-water mark (genuine memory pressure, not just cold caches), a second "desperation" pass clears exempt (hot) indexes too, oldest-idle-first among them — avoiding an OOM kill outweighs a hot index's warm cache. `0` disables the exemption (every index is a pass-1 candidate, matching pre-#3683-slice-2 behaviour). The sweep also now stops once it has (estimatedly) freed enough to reach the high-water mark, rather than unconditionally clearing every registered index. |
| `TRUSTY_MAX_RESIDENT_INDEXES` | Usage-based resident-index cap (issue #2161; **defaults ON, tier-scaled, since #6822's sibling #6821**). A periodic sweep (`TRUSTY_RESIDENCY_SWEEP_SECS`) ranks every currently-**resident** index by the same recency key used at boot-time selective warm-boot (`max(last_queried_unix, last_indexed_unix)`, issue #993) and cold-parks everything beyond the top `N` — a **non-destructive** detach that only removes the in-memory `IndexHandle` from the registry; `indexes.toml`, `roots.toml`, and every on-disk artifact (redb corpus, HNSW snapshot) are left untouched. The next query against a parked index reloads it lazily via the same cold-load path a never-yet-warm-booted index uses (subject to `TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS`). An index with an in-flight reindex is never parked. **Unset resolves to the machine tier's default** (see the table below), NOT to disabled — before #6821 the feature shipped built and tested but off, so an index queried even once stayed resident for the daemon's whole lifetime (56 indexes / 15 GB on a 128 GB reporting host, 35 of them never queried). **`off` (any case) is the one spelling that disables it** and restores the pre-#6821 posture. A number is honoured verbatim: `0` still parks every resident index on the next sweep (the #2161 meaning — which is exactly why `off` had to be a separate spelling). An unparseable value warns and falls back to the tier default, not to disabled. The resolved cap and its source are logged once at startup and reported on `GET /health` as `resident_index_cap` / `resident_index_cap_source` (`"env"` \| `"env (off)"` \| `"tier default"`). |
| `TRUSTY_RESIDENCY_SWEEP_SECS` | Interval (seconds) between residency-cap sweeps (issue #2161). Default `120`. `0` disables the sweep ticker outright (it never spawns), independent of `TRUSTY_MAX_RESIDENT_INDEXES`. Since #6821 the cap defaults on, so a tick is no longer a no-op unless `TRUSTY_MAX_RESIDENT_INDEXES=off`. |
| `TRUSTY_RESIDENCY_PULL_SECS` / `TRUSTY_RESIDENCY_STALE_SECS` / `TRUSTY_RESIDENCY_GRACE_SECS` / `TRUSTY_RESIDENCY` | **Active-set residency (#10533).** The daemon pulls trusty-mpm's `mpm.residency.active` set every pull interval (default `30`; `0` disables the pull). An index in a trusted set is never parked by the cap above — members still count against it, and the cap ranks only the rest — and a cold-parked member is loaded before its first query, only if it was queried inside the `TRUSTY_QUERY_IDLE_EVICT_SECS` window: a member never queried, or idle past the window, is not pre-woken (#14094). A resident index outside the set parks once it has been out of the set and unqueried (latest query or index) for the grace period (default `120`), even under the cap. The set is trusted until `TRUSTY_RESIDENCY_STALE_SECS` (default `600`) passes with no successful pull. Activity is the latest of the query stamp, the last reindex and the indexer's in-memory clock, which every search, fan-out, grep and chunk page advances. A stale, never-fetched or empty set, or one naming no registered index (ids this daemon does not know are dropped), means no grace parks and an unpinned cap, exactly the pre-#10533 sweep. Pre-wake loads members only up to `cap - 1` resident, and when members fill the cap the most recently active non-member keeps one slot; the daemon warns once each time members reach the cap. `GET /health` reports `residency_active_set: {trusted, pinned_members}`. `TRUSTY_RESIDENCY=off` disables the pull. `TRUSTY_MAX_RESIDENT_INDEXES=off` still parks nothing and bounds nothing. |
| `TRUSTY_QUERY_IDLE_EVICT_SECS` | **Query-idle eviction (#14094).** An index with no real query (search, grep, chunk page, fan-out read) for this many seconds is cold-parked, active-set members included. Default `43200` (12 h); `0` or `off` disables. Watcher ingest, reindexes, hygiene passes and pins never reset the clock. A query in flight (search, grep, chunk page, fan-out, typeahead, similar, call chain, graph neighbours, chat context) or a `Running` reindex blocks the park. A warm-all pin does not: it lapses on query idle like any other pin. Durable, and never idle-evicted, are only an index with `resident_pin = true` on its `indexes.toml` entry (no time limit; its bytes still count against the budget below; a create over the id keeps it) and an index whose unsaved vectors cannot be saved (the #6870 park refusal). The clock is the later of the persisted `last_queried_unix` and the live stamp; a never-queried index runs from when this daemon first saw it resident. A cold member past the window, or never queried, is not pre-woken. Swept every 60 s; after a park the allocator is purged (`malloc_trim` on Linux, `malloc_zone_pressure_relief` on macOS) and RSS is logged 100 s later as `rss_settled_mb`. |
| `TRUSTY_RESIDENT_INDEX_BUDGET_MB` | **Resident byte budget (#14094).** Bounds resident index bytes, pins included. Default `8192`; `0` or `off` disables. Each resident index is charged `chunk_count x 10 KiB + 64 MiB` (its fully hydrated ceiling, so a rehydrate never exceeds it). A cold load claims its bytes first with the same formula (the chunk count comes from the last charge seen, else `indexes.toml` `resident_chunks`, which the sweep persists; only an index never charged anywhere is estimated from its on-disk store size + 64 MiB, walked for at most 5 s), unloading least-recently-queried indexes to fit. Every restore is re-checked at its measured size just before it is registered: one that does not fit is never registered and answers `too_large` (over the whole budget) or `budget_full`; only a request's restore evicts LRQ indexes to fit, while a pre-wake, a timeout recovery or a restore that outlived its caller fits only into free budget. A config-pinned (`resident_pin`) index is never parked by the resident cap or the active-set grace park either. Warm boot keeps only the eager indexes that fit the budget, and timeout recovery loads only into free budget; a load that cannot fit, or an index larger than the budget, answers `503 index_capacity` (`retryable: true`, `reason` `budget_full`/`too_large`, `retry_after_secs`) and never loads. A pre-wake evicts nothing. The 60 s sweep unloads LRQ indexes while charges exceed the budget. `/health` reports `resident_budget`; `GET /indexes/:id/status` reports `resident_bytes_est` and `last_query_unix`. |
| `TRUSTY_WARMBOOT_MAX_INDEXES` | How many indexes warm-boot loads **eagerly** at startup (issue #993); the rest are parked in the cold store and loaded on first query. **Unset now inherits `TRUSTY_MAX_RESIDENT_INDEXES`'s resolved cap (#6821)** rather than warm-booting everything — otherwise a boot loads every registered index and waits up to `TRUSTY_RESIDENCY_SWEEP_SECS` for the sweep to park them back down, and it is that transient peak, not the steady state, that a 16 GB host cannot absorb (epic #6802). Ordering is unchanged: most-recently-used first, and an index that was never queried and never indexed (sort key `0`) is always in the deferred remainder. `0` lazy-loads everything. `TRUSTY_MAX_RESIDENT_INDEXES=off` with this unset restores the pre-#993 warm-boot-everything behaviour. |
| `TRUSTY_WARMBOOT_MAX_AGE_HOURS` | Warm-boot age gate, in hours (#8275). Default `24`. An index whose recency key (`max(last_queried_unix, last_indexed_unix)`) is older than this, or was never set, is not loaded eagerly at startup; it is parked in the cold store and loads on its first query, like the rest of the deferred set. The filter runs **before** the `TRUSTY_WARMBOOT_MAX_INDEXES` cut, so a stale index never takes a slot from a fresh one, and it applies with the cap off too. `0` disables the gate. An unparsable value logs a warning and uses the default. Warm-boot only: the residency sweep is unchanged. After a restart, an index idle for 24 h or more stays cold until a per-index search (or an `index-file` / `remove-file` write) names it; the global `POST /search` / `search_all` fan-out searches hot indexes only, counting cold ones in `cold_indexes_skipped` without reviving them. |
| `TRUSTY_HNSW_MMAP_SERVE` | **Out-of-core quick win #1 (#709).** Controls whether warm-booted HNSW snapshots are served directly from the memory-mapped `Index::view` (low RSS — the OS page cache holds the graph) or eagerly promoted to a heap-resident copy at load time. Default **enabled** (`1`/`true`/`yes`/`on`): search serves from the view and never duplicates the graph onto the heap; promotion to a mutable heap copy happens lazily only on the first *write* (index_file / reindex / add / remove). Set to `0`/`false`/`no`/`off` to opt out — `load_from` then promotes immediately so all serving is heap-resident (higher RSS, but no cold page-fault latency on the first queries). **Trade-off:** mmap serving lowers RSS but the first touch of a cold page faults it in from disk; on EFS/NFS-backed snapshot storage that fault is a network round-trip and can add noticeable tail latency to the first few queries after a restart — opt out on such hosts if cold-start latency matters more than RSS. |
| `TRUSTY_VECTOR_QUANT` | **Out-of-core quick win #2 (#709); default flipped to `f16` by #6822.** Scalar precision new HNSW indexes are built with: `f16` (**default** — ≈2× smaller vectors, recall@10 = 1.00 in the `ooc_quick_wins` fixture, no measured loss) \| `f32` / `none` (full precision — opt in to keep the pre-#6822 behaviour) \| `i8` (≈4× smaller vectors, recall ≈0.96 — stays opt-in). An empty value means unset and resolves to the default; an unrecognised value warns and falls back to the default. Applied only at index **creation** time and maps onto usearch's `ScalarKind`. The `search` API still takes `f32` queries regardless (usearch quantizes the query internally). **An existing index is never re-quantized by this knob** — usearch writes the scalar kind into the snapshot header and `load`/`view` rebuild the metric and casts from there, so opening an f32 index under the f16 default reads it as f32 and rewrites nothing. **A forced reindex does not adopt the new setting either** (#6822 corrects the earlier claim here): the store object is built once at warm-boot by `service::persistence_loader::build_store_for_entry` and a reindex upserts into that same handle, so `reindex --force` re-embeds at the OLD precision. Converting an existing index is the explicit backfill below. The whole-snapshot on-disk reduction is diluted by fixed HNSW graph + key-map overhead at small dimensionality; at the production 384-dim size the vector-byte reduction measures exactly 2.000× (`tests/vector_quant_default_6822.rs::backfill_halves_the_vector_bytes_within_five_percent`). |

### Backfilling an existing index to `f16` (issue #6822)

🔴 **`reindex --force` cannot change an existing index's precision.** The vector
store is built once at warm-boot and a reindex upserts into it, so a forced
reindex re-embeds at the precision the store already holds. The one-shot
conversion is its own command:

```bash
trusty-search quantize --dry-run              # names the index, root, chunk count, vectors, bytes
trusty-search quantize --to f16               # prompts, then converts
trusty-search quantize --to f16 --yes         # scripted fleet run
trusty-search quantize --to f32               # undo, same machinery
```

- HTTP equivalent: `POST /indexes/:id/quantize` with `{"quant":"f16","dry_run":true}`.
- Idempotent — a conversion to the precision the index already holds reports
  `applied: false` and writes nothing, so re-running it across a fleet is safe.
- Read the result back on `GET /indexes/:id/status` as
  `semantic_coverage.vector_quant`; that field reads the LIVE index, not the env
  var, which is the only reading that is true for an index built before the flip.
- 🟡 **Why this is not a `reindex --quant` flag (#402):** a reindex resolves a
  root and walks a tree — the machinery that let #402 hijack another index's
  corpus and prune it. `quantize` accepts no root, performs no walk, and never
  re-registers a handle; it is addressed by index id through `state.registry.get`
  alone and rewrites only that index's own vector arena. It also refuses while a
  reindex is running (the same `ReindexStatus::Running` check
  `service::shutdown_flush` uses, #1717 / #3970), and its single durable write
  goes through `UsearchStore::save`, keeping that function's #1711
  empty-over-populated and #1717 shrink guards.

Additional internal caps (not env-tunable):

- Per-index file-hash cache: ~200 000 entries (excess shrunk by ~10% on overflow).
- Reindex SSE replay buffer: 500 events (oldest dropped on overflow).
- Reindex progress entries on `SearchAppState`: GC'd 60 s after completion.

## CLI

```bash
trusty-search start                                  # start the socket-only daemon (background)
trusty-search stop                                   # stop the daemon bound to this env's socket (#12227)
trusty-search index [path] [--name <id>] [--force]  # register + index (primary command)
                                                     # auto-detects ./trusty-search.yaml for multi-index repos
                                                     # (see docs/trusty-search/examples/trusty-search.yaml)
trusty-search query <text> [--index <id>] [--top-k N] [--json]
trusty-search status                                 # daemon + index overview (alias: health)
trusty-search similar <file> [--function F] [-k N]   # MCP search_similar (#11625)
trusty-search call-chain <entry> [--direction D] [--max-depth N] [--no-source]  # get_call_chain
trusty-search grep <pattern> [--all] [-F -w -l -A/-B/-C N --glob G ...]  # MCP grep
trusty-search typeahead <prefix> [--limit N] [--mode lexical|blended]   # MCP typeahead
trusty-search lexical|semantic|kg <query> [-k N] [--path-prefix P] [--mode M]  # MCP search_lexical/_semantic/_kg
                                                     # kg: [--refine-query R]; semantic/kg refuse until their stage is ready
trusty-search list [--details]                       # --details --json = MCP list_indexes
trusty-search doctor [--fix]                         # 6-check diagnostic + auto-repair
trusty-search ui [--port N]                          # open web management UI in browser
trusty-search convert project|all [--dry-run]        # migrate from mcp-vector-search
trusty-search serve                                  # MCP stdio (#9542: no HTTP/SSE)
trusty-search project map|park <id>|unpark <id>|pin <id>|rebuild-map --yes   # #9169 project map
# Aliases preserved for backward compatibility:
trusty-search init [path]                            # alias for index
trusty-search reindex [path]                         # alias for index --force
```

### Socket-only daemon (#9214)

The daemon serves every method on its Unix socket and binds no TCP port
(ADR-0032, #9214 PR-A). It:

- writes no `daemon.port` or `http_addr` file, and removes any an older build
  of the same data dir left;
- clears the default instance's shared discovery registry entry, and
  registers none. A stale file or entry it cannot remove is logged as a
  warning naming its path, and the daemon keeps serving;
- reports `transport.http_addr: null` from `search.health`;
- runs every background ticker, and `trusty-search stop` finds it as the
  listener on its socket (#12227);
- runs auto-discovery over the socket.

#9536 removed `--port` and `--no-http` from `start`: clap rejects either as
an unknown argument (exit 2), and `TRUSTY_SEARCH_NO_HTTP` is not read. A unit
that still passes a flag fails to start; `service install` regenerates it
without them. #9535 deleted the test-only axum router (ruling D1) and every
HTTP route it served; the search dashboard is served by trusty-console.

Every CLI path uses the socket. `port` exits 1 with `no HTTP listener
(socket-only daemon at <socket>)`; `dashboard` and `monitor web` exit
non-zero, name the socket and trusty-console, and open no browser. `port`
reports "no daemon running" only when nothing answers on the socket, and
never starts a daemon. `doctor` reports the HTTP listener the daemon says it
bound, and warns when an older daemon still binds one. `--no-http` on
`trusty-search serve` is a different, older flag and is still a no-op there.

## Crate Layout

As of v0.3.0, `trusty-search` is a **single crate** with both `[lib]` and
`[[bin]]` targets — the previous `trusty-search-core` / `-service` / `-mcp`
sub-crates were consolidated into three sibling modules under `src/`. The
library target (`trusty_search`) re-publishes `core`, `service`, and `mcp` so
integration tests and downstream consumers can reach the internal APIs.

```
trusty-search/
├── Cargo.toml                       single-crate manifest (lib + bin)
├── CLAUDE.md                        this file
├── CHANGELOG.md
├── README.md
├── src/
│   ├── lib.rs                       re-publishes `core`, `service`, `mcp`
│   ├── main.rs                      CLI binary entry point
│   ├── commands/                    per-subcommand handlers
│   ├── detect.rs                    project auto-detection
│   ├── doctor.rs                    diagnostic checks
│   ├── core/                        CodeIndexer, BM25, HNSW, chunking, classifier
│   ├── service/                     socket daemon, FileWatcher, socket client
│   └── mcp/                         MCP server (stdio)
└── tests/
    ├── integration_tests.rs         imports `trusty_search::core::*`
    └── benchmark_harness.rs         MRR@5 / Recall@10 quality bench
```

### Shared Library (`trusty-common`, in-workspace path dep)

`trusty-search` depends on the in-workspace `trusty-common` crate
(`trusty-common = { workspace = true }`). The formerly separate
`trusty-mcp-core` and `trusty-embedder` crates were consolidated into
`trusty-common` modules behind feature flags (`mcp` and `embedder`); enable
them via the crate's `Cargo.toml` features. Key surfaces consumed here:

| Feature / module | Contents |
|------------------|----------|
| the `trusty-mcp` crate (`trusty_mcp`) | `McpRequest`/`McpResponse`/`JsonRpcError`, `run_stdio_loop`, OpenRPC discovery — extracted out of `trusty_common::mcp` by ADR-0040 (#5803) |
| `embedder` (`trusty_common::embedder`) | `Embedder` trait, `FastEmbedder` (LRU + persistent model cache), `MockEmbedder` (formerly `trusty-embedder`) |
| core (always available) | `resolve_data_dir`/`cache_dir`, `ConcurrentRegistry`, `init_tracing`, `daemon_http_client` |

## Development

```bash
# Build
cargo build

# Test
cargo test

# Run daemon with debug logging
RUST_LOG=debug cargo run -- start

# Query a registered index
cargo run -- query "fn authenticate" --index myproject

# Lint (no warnings allowed)
cargo clippy --all-targets --all-features -- -D warnings
```

### Release Process

```bash
cargo publish                                  # single crate (lib + bin)
```

The crate ships no UI and has no build script (#9535). The search dashboard's
Svelte source is `crates/trusty-console/ui-search/`; trusty-console builds it,
serves it at `/tools/search/`, and publishes the bundle in its own tarball.
`scripts/preflight-publish.sh` CHECK 7 still runs for this crate and reports
that it tracks no committed UI bundle.

### GPU-accelerated embedding (CUDA, optional)

Default builds and installs are CPU-only and require no GPU drivers. To enable
GPU-accelerated embedding via the ONNX Runtime CUDA execution provider, opt in
with the `cuda` Cargo feature at *build time*:

```bash
# Install with CUDA support (machine must have CUDA toolkit + NVIDIA GPU)
cargo install trusty-search --features cuda

# Dev build with GPU support
cargo build --features cuda
```

**Runtime behaviour (issue #113):** when the binary is built with `--features
cuda`, the CUDA EP is auto-registered at daemon startup and prepended to the
ORT execution-provider list, with CPU-no-arena as the fallback. There is no
runtime flag to "enable" it — once the binary has CUDA support compiled in,
GPU usage is the default. Operators can:

- Force CPU at runtime: `trusty-search start --device cpu` (or `TRUSTY_DEVICE=cpu`)
- Require GPU (fail-fast if absent): `trusty-search start --device gpu`
- Auto-detect (default): `trusty-search start --device auto`

When CUDA is the active EP, the daemon **auto-bumps `TRUSTY_MAX_BATCH_SIZE`
to 512** so ONNX dispatches use the GPU efficiently (CPU's ≈55 MB/slot ORT
arena formula starves the GPU). Set `TRUSTY_MAX_BATCH_SIZE_EXPLICIT=1` to
preserve a manually configured batch size. The startup log reports the
resolved provider:

```
embedder initialized: model=AllMiniLML6V2(Q) dim=384 provider=CUDA (CUDA GPU)
gpu_batch_tuning: provider=CUDA → TRUSTY_MAX_BATCH_SIZE=512 (was 128)
```

**VRAM arena bounding (issue #600).** The CUDA EP is configured with
`arena_extend_strategy = kSameAsRequested` and an explicit `gpu_mem_limit`
so ORT's BFCArena no longer grows by `kNextPowerOfTwo` and grabs nearly all
device VRAM on the first large batch — which previously OOM'd a 16 GB Tesla
T4 and forced the `TRUSTY_MAX_BATCH_SIZE=32` workaround. The per-process
device-memory ceiling defaults to **12 GiB** (T4-safe headroom) and is
tunable:

| Variable | Default | Purpose |
|----------|---------|---------|
| `TRUSTY_GPU_MEM_LIMIT_BYTES` | `12884901888` (12 GiB) | Exact CUDA `gpu_mem_limit` in bytes. Takes precedence over the MB knob. A malformed or `0` value is ignored (falls through to MB, then the default). |
| `TRUSTY_GPU_MEM_LIMIT_MB` | — | CUDA `gpu_mem_limit` in megabytes (scaled by 1024²). Used only when `TRUSTY_GPU_MEM_LIMIT_BYTES` is unset/invalid. |

Lower the ceiling on smaller cards (e.g. `TRUSTY_GPU_MEM_LIMIT_MB=6144`
for an 8 GB GPU) or raise it on larger ones. With this bounding in place
the `TRUSTY_MAX_BATCH_SIZE=32` workaround is no longer required on a 16 GB
T4. The resolved limit is logged at EP registration.

If CUDA EP initialisation fails at runtime (no driver, wrong CUDA version,
GPU in use by another process), the daemon falls back to CPU with a warning —
unless `--device gpu` was specified, in which case it exits non-zero so the
operator is not silently running CPU-bound on a "GPU node".

Requirements when compiling with `--features cuda`:
- NVIDIA CUDA toolkit installed (`nvcc` on PATH, or `CUDA_PATH` env set)
- Compatible NVIDIA GPU available at runtime
- Builds on CPU-only machines (including macOS) **will fail** the `cudarc` /
  `ort` build scripts — this is expected, not a bug. Omit `--features cuda`
  for CPU-only environments.

**Dynamic ORT linking + `ORT_DYLIB_PATH` (required for glibc 2.34 hosts,
e.g. Amazon Linux 2023 — issue #114):** the CUDA build deliberately does
NOT enable the default `bundled-ort` feature, so `ort-sys` skips its
prebuilt static libraries (which require glibc ≥ 2.38) and `ort` loads
`libonnxruntime.so` dynamically at runtime via `libloading`. The operator
must install a host-compatible ONNX Runtime shared library and point to
it with `ORT_DYLIB_PATH`. Always pair `--features cuda` with
`--no-default-features`:

```bash
# Build trusty-search without bundled ORT (load-dynamic path)
cargo install trusty-search --no-default-features --features cuda

# Install ONNX Runtime GPU 1.24.x — ort 2.0.0-rc.12 (api-24) refuses any
# older runtime (#8612)
curl -L https://github.com/microsoft/onnxruntime/releases/download/v1.24.2/onnxruntime-linux-x64-gpu-1.24.2.tgz \
  | sudo tar xz -C /opt
sudo ln -s /opt/onnxruntime-linux-x64-gpu-1.24.2 /opt/onnxruntime

# Point ort at the dynamic library and start the daemon
export ORT_DYLIB_PATH=/opt/onnxruntime/lib/libonnxruntime.so
trusty-search start
```

On macOS / modern Linux (glibc ≥ 2.38) the default `bundled-ort` build
keeps working unchanged — no `ORT_DYLIB_PATH` needed and no separate ORT
install.

The feature flag chain is:
`trusty-search/cuda` → `trusty-embedder/cuda` →
`{fastembed/cuda, fastembed/ort-load-dynamic, ort/cuda, ort/load-dynamic}`.
The `ort/cuda` link is the load-bearing one for GPU dispatch — the
all-MiniLM-L6-v2 model uses the ONNX runtime path, so `fastembed/cuda`
(which only enables candle-cuda) alone does not move embedding to the
GPU. The `ort/load-dynamic` link is the load-bearing one for glibc
compatibility on AL2023 and any other host whose glibc is older than
2.38.

### Apple Silicon GPU acceleration (CoreML, auto-detected)

On M1/M2/M3/M4 Macs the same ONNX session (all-MiniLM-L6-v2) runs on the
GPU / Neural Engine via ONNX Runtime's CoreML execution provider **with no
opt-in required**. As of v0.3.13 the `coreml` Cargo feature is no longer
needed — `trusty-embedder` always pulls in the `ort` dep with the `coreml`
feature on macOS, and at runtime registers the CoreML EP whenever
`cfg(all(target_arch = "aarch64", target_os = "macos"))` is true. The
startup log reports which provider is active:

```
embedder initialized: model=AllMiniLML6V2(Q) dim=384 provider=CoreML (Metal GPU / ANE)
```

```bash
# Standard install — no feature flag needed
cargo install trusty-search
```

The legacy `coreml` feature flag is kept as a no-op alias for backward
compatibility, so `cargo install trusty-search --features coreml` still
works but is equivalent to a plain install.

Implementation notes:
- `trusty-embedder` injects `ort::ep::CoreML::default().build()` into
  fastembed's `TextInitOptions::with_execution_providers` (fastembed does
  not expose a `coreml` passthrough feature, but it does accept an external
  `Vec<ExecutionProviderDispatch>`).
- The `ort` dep is pinned to `=2.0.0-rc.12` to match fastembed-rs's
  exact-version requirement.
- On Intel Macs / Linux / Windows the runtime cfg gate is false and the
  default CPU provider is used.

## Project Status

**Phase**: Production-ready. Full hybrid search pipeline, web UI, MCP server, and
robust CLI are all functional. The project is installable as a machine-wide service
via `cargo install trusty-search`.

**Working**:
- `FastEmbedder` with fastembed-rs, LRU cache, persistent model cache (`~/Library/Caches/trusty-search/models/`)
- `UsearchStore` wired to real usearch HNSW index (add/search/remove)
- `CodeIndexer::search` end-to-end (HNSW + BM25 + RRF fusion)
- Tree-sitter AST-aware chunker (rust, python, js, ts, go, java, c, cpp)
- `EntityExtractor` Phase A structural entities (functions, classes, imports)
- `SymbolGraph` KG expansion (callers_of / callees_of, 1–2 hop, EdgeKind multipliers)
- `FileWatcher` with notify-debouncer-mini, 500ms debounce
- MCP server: full JSON-RPC 2.0 stdio transport (see [MCP Tools](#mcp-tools))
- Daemon: auto-port, fs4 PID lockfile, graceful shutdown, persistent model cache
- Chat with search context injection (`search.chat`)
- SSE reindex progress streaming with replay buffer
- Incremental reindex skip via sha2 content fingerprinting
- Parallel batch indexing (rayon + 256-chunk ONNX batches)
- HNSW capacity hinting for large codebases (> 50k chunks)
- Minified JS / build-dir exclusion from indexing
- `trusty-search doctor` 6-check diagnostic with `--fix` auto-repair
- `trusty-search convert` migration from mcp-vector-search
- `indicatif` progress bars for reindex
- HTTP timeouts (2s connect / 5s request) on all daemon calls
- GitHub Actions CI + Dependabot
- 170+ tests passing; clippy clean

**Potential next steps**:
- KG Phase B: IMPORTS/INHERITS edge propagation across file boundaries
- ONNX NER: enable doc comment entity extraction when model file is present
- Benchmark regression CI gate (MRR@5 / Recall@10)
- `cargo install trusty-search` smoke test in CI
- Windows / Linux daemon path support in `trusty-common`
- Blue-green verify canary query tuning (currently uses a fixed probe string)
