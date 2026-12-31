# Changelog

All notable changes are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

---

## [1.2.4] — 2026-12-27

### Added

- Tests: a regression check for the cold first query. A cold-parked index is loaded from disk by its first search, its vector lane reads the mmap view without promoting it, and the stage and vector-split timings nest inside `latency_ms`; the repeat query takes the warm path ([#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108))
- An index can now opt in to file extensions beyond the built-in source list with `extra_extensions` (for example `["sql"]`): set it on `POST /indexes` / `search.index.create`, the MCP `create_index` tool, `trusty-search.yaml`, or the index's `indexes.toml` entry (then restart). The walk, the watcher, `trusty-search add` and reindex all admit the listed extensions; the `extensions` narrowing list, name skips and size caps still apply. The list is set at registration: re-registering an existing index with another list answers `extra_extensions_applied: false` (and `trusty-search index` prints a warning), and `PATCH /indexes/:id/config` refuses the field with `400 extra_extensions_not_patchable`. An index without the setting is unchanged ([#12936](https://github.com/bobmatnyc/trusty-tools/issues/12936))
- Delphi / Object Pascal sources are indexed: `.pas`, `.dpr`, `.dpk`, `.inc`
  and text-form `.dfm`, in any extension case. A file with a UTF-16 byte-order
  mark is decoded as UTF-16; any other file that is not UTF-8 is decoded as
  Windows-1252, so search, `grep` and boot reconcile find it instead of
  skipping it. Only a binary `.dfm` form adds no chunks; a source file is
  never emptied. `.pas`, `.dpr`, `.dpk` and `.inc` count as source in
  code-mode filtering and ranking, and their filenames earn the exact-match
  floor in any case.
- `index add --download-cloud-docs[=BYTES]` lets a reindex download the
  cloud-only (not downloaded) documents of that exact folder, up to BYTES in
  total (bare flag: 4 GiB), and index them. Files already on disk in the
  folder count against BYTES, and so do indexed files the provider has
  evicted, so a second reindex of an unchanged folder downloads nothing. The budget is stored on the
  allowlist entry as `download_cloud_docs` and is also the folder's index
  byte budget, for the reindex walk and the file watcher. Folders inside it,
  worktrees under it, project-registry roots and an index's additional roots
  do not gain it, and no HTTP
  or MCP request sets it. Without the flag nothing is downloaded and
  cloud-only files are skipped and counted as before.
- Downloads run on dedicated threads that set the macOS per-thread I/O
  policy that allows a dataless file to be fetched; no other daemon thread
  gets it. At most 8 downloads run at once, each has a 5-minute limit, a
  reindex downloads for at most 2 hours, before it takes a reindex slot, so
  other indexes keep reindexing meanwhile. Free space is read before each
  file, counting every download still running, and a download that would
  leave less than 210 GiB free on the volume is skipped. Deleting the index
  stops the downloads after the current files. A file still to download
  waits for the next reindex; an indexed file the provider evicted is not
  downloaded again until it changes. Off macOS nothing is downloaded.
- `index_status` reports `skipped_by_reason`, a per-reason count of files and
  bytes: `cloud_only`, `download_timeout`, `download_error`, `budget`,
  `disk_floor`, `not_yet_downloaded`, `exceeds_size_limit` and
  `unsupported_extension` (files only). `index` prints a one-line summary and
  the daemon logs one line per reindex.
- `AllowlistEntry` gained the public field `download_cloud_docs`; struct
  literals that end in `..Default::default()` keep compiling.
- A markdown file that opens with a YAML front-matter block (`---` on line 1
  through a closing `---` or `...` by line 100) now indexes that block as its
  own chunk, headed by its `title:` value the way `#` heading chunks are
  headed, so a search can match a document by its front-matter title. The
  chunk covers exactly the front-matter lines, and every later chunk keeps
  its real line numbers. A file without front matter, with an unclosed
  block, or opening with a `---` rule followed by prose chunks as before.
  Existing indexes pick this up on their next reindex (Refs #13627).
- MCP tool `document_read`: one read of one document in the session's pinned index, served by `trusty-summarizer open` in a child process. Refused with no pin, with an `index_id` other than the pin, and for a real path outside the index's roots (symlinks included). A summarizer that cannot be started, times out or answers no JSON gives `form: reader_unavailable`; Search keeps serving (#13630).

### Fixed

- On an index with no vector lane, a search that arrives while BM25 is
  rebuilding after idle eviction now answers from the grep fallback within
  the 500 ms query wait, still flagged `meta.bm25_lane_degraded`. It used to
  return no results. The rehydrate now publishes the chunk map before it
  builds BM25, so the grep fallback can scan it during the build. Indexes
  with a vector lane answer as before (Refs #10193).
- A natural-language `search` at the default mode no longer multiplies prose
  and data files by Code's 0.1x and 0.2x penalty. The default mode already
  upgrades such a query to `all`, but `all` still took Code's penalty row, so
  a doc that ranked first in `mode: "text"` fell below every code chunk.
  Explicit `mode: "all"` now applies no file-type penalty either (Refs #11349).
- A search that sets no `mode` no longer applies the `code` file-type penalty (prose 0.1x, data 0.2x) or drops prose and data hits, for any query intent; Usage and BugDebt queries used to keep it. A request body without `mode`, the all-index fan-out and the UI search now run as `all`. An explicit `mode: "code"` behaves as before. The MCP `mode` descriptors no longer declare a `"code"` default (#11349).
- The python embedder background retry rounds now grow the readiness-probe budget by one base per attempt up to 8x (240 s at the default 30 s base), instead of reusing the 3x startup cap every round, so a cold start slower than 90 s eventually reaches Ready. A sidecar that never starts still falls back to ort each round ([#12582](https://github.com/bobmatnyc/trusty-tools/issues/12582))
- Full Disk Access is named only for an index root on an external or network
  volume (refs [#12587](https://github.com/bobmatnyc/trusty-tools/issues/12587)).
  Registering such a root (`search.index.create`, the `create_index` MCP tool,
  `trusty-search index`) answers a one-line `fda_notice`, and the CLI prints it;
  a local root's answer carries none.
- The warm-boot "< 80% of prior" error no longer blames a revoked Full Disk
  Access grant or a changed cdhash. With no skipped root on an external volume
  it names no permission cause; the allowlist error no longer mentions Full
  Disk Access. A probe-skipped root on an external volume gets its own error
  line with the Full Disk Access notice, and a permission error on a local root
  during the colocated scan no longer names Full Disk Access.
- `/health` `warmboot_summary` gains `indexes_skipped_external`, the live count
  of probe-skipped roots on an external volume (a subset of
  `indexes_skipped_tcc`). `WarmBootSummary` gained that public field, and
  `ColdIndexStore` gained `probe_skipped_external_len`.
- Tests: the warm-boot probe-stall tests restore `TRUSTY_DISABLE_WATCHER` and `TRUSTY_DATA_DIR` when they end, so later park/decommission tests start real watchers, and the standby SIGTERM test signals only once the standby is waiting ([#12754](https://github.com/bobmatnyc/trusty-tools/issues/12754))
- A `serve` session started in a linked git worktree with no index of its own now pins the index rooted at the worktree's main checkout, for a worktree nested under the checkout or beside it, from any directory inside it. A worktree with its own registered index keeps it. A submodule, a worktree whose common dir is not named `.git`, and a worktree whose main checkout is gone resolve as before. `search_health` reports the same index as `cwd_root_match` (#12771).
- A `trusty-search start` on the production data dir and a socket other than `<data dir>/trusty-search.sock` (an explicit `--socket`, or `TRUSTY_DATA_DIR_OVERRIDE` without `TRUSTY_DATA_DIR`) is now refused with exit 1 before it takes the daemon lock, so launchd's `com.trusty.search` starts in either boot order. The error names the lock holder's pid and the socket it serves, which a running daemon now records in `<data dir>/daemon.socket`; a holder without a record is named with an unknown socket. The CLI auto-start fails at once on such a socket instead of waiting 60 s. A start on the production data dir whose socket cannot be resolved (for example a relative `TRUSTY_DATA_DIR_OVERRIDE`) is refused the same way, before the lock, instead of taking the lock and then failing. An isolated daemon (`--data-dir` / `TRUSTY_DATA_DIR`) still binds any socket (#12840).
- A corpus open that times out while redb flushes the header of an uncleanly stopped file, before redb reports its repair, now says a repair may be pending instead of the ordinary "an opener is still running" message. The open still times out at `TRUSTY_CORPUS_OPEN_TIMEOUT_SECS`, so a hung volume is still released (#12884).
- A SIGTERM sent to a launchd standby right after it installs its stop handling
  no longer kills it with the default signal action. The handlers are now
  registered before setup continues, so the standby logs the signal and exits 0
  (Refs #13062).
- A launchd copy standing by behind a healthy daemon now exits 0 on a SIGTERM
  that arrives before its wait loop first checks for a stop. Such a signal used
  to be recorded only for the later daemon startup, so the standby kept running
  until something killed it (Refs #13062).
- A binary Pascal-family file (`.pas`, `.dpr`, `.dpk`, `.inc`, `.dfm`) or a
  UTF-16 one with no byte-order mark is no longer decoded as Windows-1252 and
  indexed as garbage text. A file where more than one byte in eight is NUL now
  yields no chunks, for every Pascal extension; a source with a stray NUL
  still keeps its text (Refs #13095).
- `search.index.create` no longer hangs on a root whose git probe stalls, such as a folder under `~/Library/CloudStorage`. The repo-identity probe and `head_sha` give up after 5 s, kill and reap git, log a warning naming the root, and the index registers without a remote identity ([#13137](https://github.com/bobmatnyc/trusty-tools/issues/13137))
- `index` now prints the skipped cloud-only file count when its output is not a terminal (piped, redirected or run from a script). Before, the note was drawn only above the progress bars, which are hidden then ([#13137](https://github.com/bobmatnyc/trusty-tools/issues/13137))
- `index add --allow-sensitive-path` now admits a folder on any part of the
  sensitive-path denylist, such as a cloud-storage folder under `~/Library`,
  a credential-style folder name or a top-level home folder. The approval is
  stored on the allowlist entry (`allow_sensitive_path`, plus the
  `sensitive_classes` it overrode) and survives a daemon restart. It applies
  to that exact folder only: folders inside it, worktrees under it,
  project-registry roots and the request-body `allow_sensitive_path` flag do
  not gain it. Without the approval the CLI refusal names
  `--allow-sensitive-path`; a daemon (MCP) refusal names it for home and
  temporary folders only, and for a credential-style or `.env` path says the
  user can approve it from their own terminal. A credential-style folder name prints a warning
  that its search results can leave the machine through the model provider.
  `index list --json` shows both fields.
- Cloud-only files (not downloaded, `SF_DATALESS` on macOS) are skipped
  without being opened or read. `index` prints how many were skipped, and
  `index_status` reports `skipped_cloud_only_total`. An indexed file that
  becomes cloud-only keeps its chunks until it is downloaded again.
- A reindex walk that stalls now fails after `TRUSTY_WALK_DEADLINE_SECS`
  (default 1800, `0` disables) instead of holding its reindex slot forever,
  and a plain-text read gives up after 30 seconds. While a timed-out walk is
  still stuck, a new reindex of that index is refused with that reason, and
  at most 32 file reads (stuck ones included) run at once.
- `AllowlistEntry` gained the public fields `allow_sensitive_path` and
  `sensitive_classes`. A downstream struct literal of `AllowlistEntry` no
  longer compiles; add `..Default::default()` to it.
- A residency park now closes the index's redb corpus before it reports
  success. It takes the store out of the indexer and waits up to 3 s for the
  last reference to drop; if a holder keeps it longer, the park rolls back and
  the index stays resident. Before, a park after a staged-swap force reindex
  could leave `index.redb` open, so every reload failed with
  `DatabaseAlreadyOpen` and queries answered `503 index_loading` until a
  restart (Refs #13216).
- A finished on-demand restore now counts as activity, so the next residency
  sweep no longer parks a large index before its first query. The idle clock
  used to start when the indexer was built, before a corpus open that can run
  for minutes (Refs #13265).
- `POST /indexes` on an id that is parked cold at the same root answers
  `200 {created: false, reason: "already exists", parked: true}` and opens no
  second indexer. It used to race the lazy load for the redb file and answer
  `503 index_corpus_unavailable`. A request that also carries `roots`,
  `colocated: false`, a size cap or `extra_extensions` is refused with the
  retryable `503 index_not_resident` instead, so the option is checked once
  the index loads rather than dropped. A restore in flight with no cold entry
  answers the retryable `503 index_loading`. A failed cold entry, or one at
  another root, keeps the re-create path (Refs #13265).
- When a lazy load is in flight, the `503 index_corpus_unavailable` message on
  create names it as the holder instead of an embed pass or a delete
  (Refs #13265).
- `trusty-search status <index>` (and `index-status`, including the `--watch`
  line) prints semantic coverage from `semantic_coverage.vectors_present`
  over the chunk count. After a daemon restart a fully embedded index read
  `0/23,589 chunks  (0%)` because the line used the per-boot embed count; it
  now reads `23,589/23,589 chunks  (100%)  (0 embedded since start)`
  (Refs #13283).
- The first query on a cold-parked index whose restore outlasts the query
  deadline now answers the retryable `503 index_loading` with
  `retry_after_secs`, not `408 query_timeout`. The lazy-load wait inside a
  query now ends one second before the query deadline. The restore keeps
  running detached and registers the index, so a later query is served. The
  wait used to follow only `TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS`, so a
  restore bound above the deadline (the host's
  `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS=60`) let the deadline fire first at
  stage=resolve. The corpus open now logs `corpus: opened <path> in <ms> ms`
  beside the existing `corpus: opening` line (Refs #13387).
- A query on a cold-parked index that queues behind a write already loading
  it now answers the retryable `503 index_loading` before the query deadline,
  not `408 query_timeout`. Inside a query, the wait for the per-index loading
  gate now counts against the same lazy-load wait as the restore. Writes and
  reloads still wait for the gate as before. Adds
  `get_or_load_index_with_gate_wait` and `GateWait` (Refs #13392).
- A semantic query refused with `503 vector_unavailable` now answers
  `retryable: false` when the reason is `no_vector_store` or
  `no_query_vector`. Both are configuration states, so a caller that retried
  on `retryable` looped forever on a BM25-only index. `no_vectors`, which an
  embed pass fills, stays `retryable: true` (#13424).
- A semantic query pinned to a `lexical_only` index now answers
  `503 vector_unavailable` with `reason: skipped_by_config` and
  `retryable: false`. It answered `stage_not_ready` and `retryable: true`, so a
  caller that retried never ended. The message says to register the index again
  without `lexical_only`. `meta.vector_disabled_by_config` of an unpinned search
  and the `search_semantic` refusal (MCP and `trusty-search semantic`) follow
  the same rule. The `skip_vector` message now names the config field that
  exists, `{"vector": true}`, and a query that arrives while vectors are being
  turned on stays retryable (#13424).
- A clean exit of the embedder sidecar (for example a SIGTERM to the python child) no longer leaves embedding unhealthy: the supervisor restarts it, and repeated clean exits exhaust `TRUSTY_EMBEDDERD_MAX_RESTARTS` and trigger the ort fallback and python re-arm, as crashes do (#13576).
- On macOS the file watcher no longer asks the operating system for events
  under directories that are never indexed. For each index root it now
  watches the root's top-level directories one by one and skips `.claude`,
  `.git`, `.trusty-search`, `.worktrees`, `.venv`, `__pycache__`,
  `node_modules` and `target`; the root level itself is polled every 2 s. This
  stops fseventsd from carrying events for agent worktrees, build output and
  dependency trees. A new top-level directory is picked up by the poll, and a
  reconcile covers the moment its watch is added. Changes to files directly in
  the root now arrive up to 2 s late. On Linux and every other platform the
  watcher keeps one recursive watch on the root, as before (Refs #13721).
- On macOS, when a root's watch starts, one reconcile of the root now runs, so
  an edit made while its top-level directories were being watched is indexed.
  A top-level directory that is deleted and recreated is watched again, and
  one that cannot be watched is logged as a warning, still reconciled, and
  retried later (Refs #13721).
- A dropped-event rescan no longer writes to a write-quarantined index. A
  queue-overflow rescan could fill such an index's in-memory chunks, which
  search and status then reported; it is now refused and counted like a
  per-file watcher save, and no retry is scheduled (Refs #13721).
- On macOS a save under an index rooted inside `.claude/worktrees/<id>` is
  indexed again: the watcher judged excluded directory names against the
  whole path, so the root's own `.claude` segment dropped every save. On macOS
  watcher events under a nested `.worktrees/` directory are now dropped; what
  a full reindex admits is unchanged. Linux and every other platform keep the
  watcher's skip-directory handling unchanged (Refs #13721).
- On macOS the watcher drops events under excluded directories nested at any
  depth inside a watched root (`a/node_modules/`, `scripts/__pycache__/`,
  `pkg/sub/target/`, and the other directory names a full reindex skips) as
  soon as the operating system reports them, before the 500 ms debounce, so
  they queue no index work. These directories still sit inside a watched
  top-level directory, so the operating system still reports them (Refs
  #13721).
- On macOS, under the Architect's project root only, the watcher also drops,
  before the debounce, everything under `local/cache/`, files in
  `local/meta/` whose name starts with `sched.alive`, and files in `inbox/`
  whose name starts with `statusline-usage.json` (temp and rename siblings
  included). The Architect's root is the one whose `.trusty-mpm.toml` sets
  `profile = "supervisor"`. Any other root keeps live updates for these
  paths. Under the Architect's root, files in `local/cache/` get no live
  updates; a full reindex still covers them. The paths are judged relative to
  each index root, so `local/cache2/` is kept, and a root configured at or
  below one of these paths keeps its own events (Refs #13721).
- On macOS a root that sits inside a directory another index already watches
  no longer opens its own operating-system watches; it is fed from the
  enclosing root's event stream. A root watched before its enclosing root
  keeps its own watches until it restarts (Refs #13721).
- A forced reindex whose walk finds zero files no longer replaces a populated index with an empty one, and an incremental reindex that finds zero files no longer prunes every file when the primary root is absent or unreadable, or when the walk met entries it could not read. The run now fails, `last_walk_error` says nothing was replaced, and the old index stays searchable. To empty an index on purpose, run `trusty-search index remove` and register it again ([#13768](https://github.com/bobmatnyc/trusty-tools/issues/13768))
- An embedder init that outlasts the startup deadline (`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS`, 60 s by default), such as a first python venv bootstrap, now installs the embedder when it finishes, with no daemon restart. Until then `/health` reports the embedder as `initializing` and `POST /indexes` answers the retryable "embedder initializing" 503; only an init that fails reports `error` and the init-failure answer ([#13800](https://github.com/bobmatnyc/trusty-tools/issues/13800))
- A reindex no longer removes the stored chunks of files it could not see. An incremental reindex removes a file only when its deletion is proven or the index's settings exclude it; files under a folder that cannot be read or listed, an absent index root, a link that does not resolve or an index root with no entry are kept, `last_walk_error` says why, and `last_indexed_at` is not stamped. To empty an index whose root is empty, remove it and register it again. A forced reindex that would lose such files is refused and names the location. Files whose content is only in the cloud are the exception: a forced reindex leaves them out and names each one in the log and in `last_walk_error`; download them, then reindex. Refusing would switch vector search off after every model change until every placeholder is downloaded. A volume lost during a forced reindex can still replace the index with a partial one; a new reindex restores it. A run that cannot list the stored files is no longer stamped as current (#13873)
- A search whose `path_prefix` names one Markdown, TOML, YAML or XML file again returns that file's named chunks (headings, tables, top-level keys, elements). The path filter took their ids for outdated ones on every index past the chunk-id migration. No reindex is needed. Removing such a file also deletes vectors it left orphaned ([#14263](https://github.com/bobmatnyc/trusty-tools/issues/14263))
- The rescan that follows a dropped watcher event stores a file's content hash
  only after a vector snapshot that holds the file's new vectors is on disk. A
  kill, or a snapshot save that fails or is refused, costs one more embed of
  those files and never leaves an old vector behind a matching hash. The
  snapshot is written every 16,384 chunks or 120 seconds of a pass
  (`TRUSTY_EMBED_CHECKPOINT_CHUNKS`, `TRUSTY_EMBED_CHECKPOINT_SECS`) and at its
  end. A file whose chunks exceed the index's chunk cap never gets a hash, so
  each rescan indexes it again (Refs #14269).
- A rescan no longer adds hashes to the cache of a reindex that is running or
  resumed, and a watcher delete holds the file's write lock (Refs #14269).
- A daemon restart no longer embeds unchanged files again. The rescan that
  follows a dropped watcher event now stores each file's content hash in the
  corpus, after the file's chunks are committed and only when the corpus holds
  exactly those chunks. Files edited while the daemon was down are still
  indexed again. The first restart after this upgrade re-indexes the files that
  have no stored hash yet (Refs #14269).
- A file deleted while the watcher runs also loses its stored content hash, so
  the same content restored later is indexed again (Refs #14269).
- The rescan that follows a dropped watcher event no longer embeds the files of
  an index whose vector lane is off (`skip_vector`). Keyword search and symbols
  are updated as before. A vector left from the time the lane was on is removed
  when its file is indexed again (Refs #14269).
- A file deleted while the daemon was down leaves the index after the restart.
  A watcher start on an index that already holds files now runs one rescan;
  while a reindex runs, the rescan waits for it. On macOS the watcher of a root
  with a top-level folder sends its own start rescan whatever the index holds,
  and the first reindex may wait for it. The rescan removes each stored file
  that is proven deleted: its chunks, vectors, content hash, entities and graph
  nodes. A delete seen while the daemon runs also removes a file this process
  had not tracked yet, and a delete that fails is tried again by a rescan
  (Refs #14284).
- Behaviour change: content pushed through `index_file` for a path with no file
  on disk is removed at the next rescan, and the index generation is raised. A
  rescan runs after a restart, after an idle index wakes, after the system
  loses file events, and on macOS after a top-level folder is added, removed or
  renamed. This affects outside clients that push content without a file, on an
  index with a file watcher. A reindex already removed such content
  (Refs #14284).
- Known limit: a volume that is mounted inside a healthy index root and is not
  mounted when a rescan runs looks like a deleted folder, so its files leave
  the index. They are indexed again by the first rescan after it is mounted,
  which costs a full index of those files (Refs #14284).
- Known limit: files deleted while the index could not be opened stay until the
  next full rescan, reindex or restart (Refs #14284).
- A removed file's entity rows leave the corpus in the same transaction as its
  chunks and hash, so a kill during the removal cannot leave them behind
  (Refs #14284).
- A search that ran while a file's entries were being replaced or removed
  could miss that file, or answer with nothing. It now waits and repeats, for
  up to 1 second and 3 repeats. If files are still being replaced then, the
  answer says so in `meta.dropped.index_changing`; the all-index search uses a
  top-level `index_changing`. `grep`, `search_similar`, typeahead and the UI
  chat neither wait nor report this. A failed or cancelled commit still leaves
  the file missing until the retry (Refs #14411).
- Known cost: searches are slower during a large rescan. While 1,024 files were rescanned, the median search time rose from 8-9 ms to 127-182 ms, the 95th percentile from 0.23-0.37 s to 1.6-2.4 s, and the slowest search from 1.4 to 2.4 seconds. 28 of 66 answers carried the mark above. Searches while no rescan runs are as fast as before (three runs per side, release build, index of 165,000 chunks, test embedder, one search at a time) (Refs #14411).
- A save seen by the watcher no longer removes the file's entries before the
  new ones are embedded, so a search finds the old ones until then, and a failed
  embedding keeps them. An entry that the symbol graph still names but a save has
  replaced no longer takes the place of a search result. The symbol graph
  follows a save 2 to 3 seconds after the last write, or within about 60 seconds
  while writes go on (Refs #14411).
- A save that could not be written to the index is now retried by a rescan,
  except when the chunk cap refused it. Known limits (Refs #14411):
  - A file that can never be embedded is retried without end: after 5 seconds,
    then at growing intervals of up to 5 minutes. Each retry walks the whole
    tree.
  - A rescan writes changed files in batches of up to 256. A batch that fails
    ends that rescan: its other files, the later batches and the removal of
    deleted files wait for a retry that gets past it.
- The text output of `search`, `query`, `lexical`, `semantic` and `kg` now ends
  with a warning line when files are being re-indexed and the results may be
  incomplete. Before, only the JSON output said so (Refs #14411).
- A rescan that could not write a batch of files to the index's on-disk store now reports the failure and is retried. Before, the failure was only logged as a warning and the rescan ended as complete, so the files' chunks were held in memory only and were lost at the next restart. The file hash of a single file whose write failed is no longer recorded, so a later rescan indexes it again (Refs #13896)
- A write that the index's on-disk store refused is now reported as an error, and no file hash is kept for it.
  - A single-file index request answers an error instead of `indexed: true`. The boot reconcile does not record the new HEAD. A watched save is sent again by a rescan.
  - Until a later write lands or the file is removed, every search of that index carries `meta.dropped.index_changing`, or the top-level `index_changing` for the all-index search. Before, a changed file whose write failed was missing from searches without a warning, and rescans skipped it until its next edit. `grep`, `search_similar`, typeahead and the UI chat do not report this.
  - The same mark is set when the vector store refuses a write after the file's old rows were deleted.
  - A file whose last write was refused is now removed by `remove_files`, a live delete, an exclude change, a rescan and a reindex. Before, these looked only at the on-disk store, so the removed text stayed in memory and the next shutdown wrote it back.
  - Migrations M001 and M005 stop with the error and run again at the next start. M005 keeps its resume plan, so the next start re-chunks every file (Refs #13905)
- The rescan and the watcher no longer remove files when an index root is
  absent or empty, when a folder cannot be read, or when a stat fails for any
  reason that does not prove the file gone. The files are kept and the rescan
  is retried, with one retry timer per index and at most 5 minutes between
  tries. A folder without permission causes no such retries (#14513)
  (Refs #14284).
- A file that can never be read (no permission, a PDF that does not parse, text that is not UTF-8) no longer makes the watcher read the whole tree again every 5 minutes for good ([#14513](https://github.com/bobmatnyc/trusty-tools/issues/14513))
  - Such a file causes no further rescan. A failure that may pass, such as a timeout or a busy file, causes at most 8, also when the file is saved again and again. A read that never returns holds one read slot, not one per retry.
  - The file comes back by itself: every 5 minutes the watcher looks at the files it gave up, in every root of the index, and indexes those it can read again. It does not read the tree for that.
  - A stored file in a folder without permission is kept, and no longer repeats the rescan. One rescan runs when the folder opens.
  - The log names the file or folder once when its state changes, and the index status counts them in `watcher.files_unreadable`. What the index held for the file stays.
  - Known limit: a PDF that makes the PDF reader panic is still not indexed. The panic is caught and the file is counted as unreadable.
- A read that overlaps the unload of an idle index no longer answers `200` with
  no rows. It gives the full answer or a retryable `503 index_corpus_unavailable`.
  This covers every search stage, typeahead, similar code, grep, call chain,
  chunk pages, file status and chat. A search during an unload that was rolled
  back no longer leaves the index looking empty until a restart
  ([#14545](https://github.com/bobmatnyc/trusty-tools/issues/14545))
  - typeahead, similar code, call chain and chat on an unloaded index start its
    load. They answer from it, or a retryable `503` ("try again") while it
    loads, so the same call succeeds later without a search. Before, the answer
    was `404 unknown index`, or a chat reply without sources
  - the same four and file status refuse with a `503` when the stored index did
    not open or is being migrated, as search does
  - similar code answers a retryable `503`, not `404 no seed chunk`, while an
    idle index is read back into memory
  - typeahead and chat replies carry `bm25_lane_degraded: true` when the keyword
    part of the search was not ready, so that an empty reply is not final
  - file status during an unload is a retryable `503`, not `present: false`
  - a file deleted on disk during an unload that was rolled back leaves the
    search results
  - a search over all indexes counts an index that unloads during the search in
    `cold_indexes_skipped`, and a grep over all indexes now reports that count
  - an index deleted while its unload waits stays deleted
  - a forced reindex that starts during an unload is refused, to be sent again. It
    no longer empties or shortens the index when the unload is rolled back

### Changed

- Semantic search (`search_semantic`, `trusty-search semantic`, `stage: "semantic"`) is now vector-only: results are ranked by vector similarity alone, each hit's `score` is that similarity and its `match_reason` is `vector`. The BM25 and grep lanes, RRF fusion, entity exact-match injection, the MMR pass and the score multipliers no longer run for it, and the #7675 exact-literal floor no longer applies to it. Hybrid `search` and every other stage are unchanged ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
- Semantic hits no longer take the archive or docs score multipliers: `exclude_archived` still filters archived chunks out, but an archived chunk that stays on the page keeps its raw similarity and carries no `archive_reason` ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
- `lexical_limit` and `ripgrep_fallback` no longer change semantic results, because the semantic stage runs no lexical lane ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
- A semantic search on an index whose vector lane is blocked by an embedder mismatch (#10664) now fails with `503 vector_lane_blocked`, the refusal `search_similar` already returns, on HTTP, the socket, MCP `search_semantic` and `trusty-search semantic`, instead of answering from the text lanes. Unpinned search still answers from the text lanes ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
- A semantic search whose vector lane cannot run now fails with `503 vector_unavailable` instead of an empty `200`. `reason` is `no_vector_store` (no vector store is wired), `no_query_vector` (no embedder is wired, so the query has no vector) or `no_vectors` (the index holds chunks but none has a vector); `retryable` is `true`. A semantic search whose lane ran and matched nothing still answers an empty `200`. In the all-index fan-out such an index is skipped and counted as errored ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
- Blended typeahead runs the hybrid stage without KG expansion, so its results and `source` tags match what it returned before semantic search became vector-only. One change: when the query embed fails, blended typeahead now returns text-lane rows within the query-embed deadline instead of a `500` ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))

### Security

- MCP tool `document_read` serves only files the session's pinned index holds. A file under an index root that the index leaves out (gitignored or glob-excluded, such as an ignored env file or `.git/config`) is now refused before the reader starts, and a failed membership lookup refuses the read (#13630).

### Documentation

- The M005 migration doc comments no longer name an index after the owner (#13223).
- Known limit, not new in 1.2.4: combined search often leaves the file that
  contains a rare word out of its first ten results when that single word is the
  whole query. Keyword search finds it. On a 330,000-chunk index, combined search
  missed 47 of 71 such words in 1.2.2 and 46 in 1.2.4 in the first minutes after
  the start. After the graph rebuild it missed 44 and 40, so most misses stay.
  The rebuild took 207 seconds in 1.2.2 and 417 seconds in 1.2.4. Limits of the
  measurement: one index, one run per version, only single words that keyword
  search found in its first ten results; 1.2.3 was not measured (Refs #14417).

## [1.2.2] — 2026-12-07

### Breaking

- trusty-search 1.2.0 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-search-1.2.0.txt` (Refs #8699).

### Fixed

- BM25 corpus truncation is no longer silent after the first index (#12809). Every warm boot, chunk-snapshot restore and rehydrate that drops chunks over `TRUSTY_BM25_CORPUS_CAP` now logs one warning per load naming the index, the cap, the total and dropped counts, and the variable to raise. The `search.query.all` fan-out reports `bm25_truncated`, `bm25_docs_dropped` and `bm25_truncated_index_ids`, as the per-index `meta` block already did. The baseline relevance test fails on a truncated corpus.
- A cold-parked index whose restore takes longer than the 10 s lazy-load deadline no longer latches `index_restore_failed` until a restart. The query answers the retryable `index_loading`; the restore keeps running and registers the index, and the next query is served. A second query during that restore waits for it and starts no competing restore on the same corpus. A registration clears any failed mark on the id, so a later residency park no longer brings the failure back. During warm boot, a query for an index whose restore is running answers `index_loading` instead of `unknown index` (#12810).
- A corpus left unclosed by a stop is no longer refused for as long as its repair runs. An open that has to run redb's repair after an unclean shutdown now waits for the repair instead of failing at `TRUSTY_CORPUS_OPEN_TIMEOUT_SECS`, so the index comes back when the open returns, with no daemon restart. Other opens of that corpus are refused while it runs, as before (#3659), and an open already queued behind the repair is released at its own timeout instead of waiting for the repair. A query against a cold index whose corpus open is still running answers `index_loading` without starting a restore, and the refusal logs once per index per minute instead of on every query. A timeout that fires as the open ends can no longer leave the path refused with nothing left to clear it (#12819).
- The background re-open of quarantined indexes runs each index's attempt as its own task and waits at most 2 s for them, so a corpus repair on one index no longer delays the re-open of any other index or the next sweep. An index whose attempt is still running is skipped until it ends (#12819).
- Two concurrent requests to a cold-parked index both succeed again. The second request waits for the first one's load and uses the same index; it no longer answers `index_loading` while the first load runs. A restore past its deadline still answers `index_loading`, and an index in neither store whose warm-boot restore is running still answers `index_loading` instead of `unknown index` (#12827).

### Changed

- The Large memory tier (32–63 GB RAM) now defaults the BM25 keyword corpus cap to 400,000 chunks, up from 200,000 (#12844). An index of up to 400,000 chunks now keeps every chunk in the lexical lane instead of truncating at 200,000. Only Large-tier hosts change; the Degraded, Medium and XLarge defaults are unchanged, and `TRUSTY_BM25_CORPUS_CAP` still overrides the tier default.
- Memory cost: the 2026-12-05 measurement read 6.56 GB after load against 4.53 GB on a 352,284-chunk index. A second data point, `docs/trusty-search/research/bm25-memory-2026-05-28.md`, puts BM25 `doc_terms` at about 1.5–2.3 KB per chunk (35–55 MB for 23,513 chunks). A host that cannot afford the extra memory sets `TRUSTY_BM25_CORPUS_CAP=200000`.

## [1.2.0] — 2026-11-30

### Added

- The daemon now deletes a duplicate or unregistered index, corpus included, once it has been idle for 30 days. Duplicate means a worktree root, so a worktree session's own index is covered, or an index parked as `worktree` or `operator`; unregistered means parked as `decommissioned`. Idle time runs from the latest of `last_queried_unix` and `last_indexed_unix` in `indexes.toml`, or from the park time when that is later; grep, global grep, chunk pages and the `search.query.all` fan-out now write `last_queried_unix` too, as search already did. An index with neither stamp (a stamp of 0 counts as none), a main checkout or other registered non-duplicate index, an index named in tm's active set, and a loaded, warm-pinned or reindexing index are kept. Each delete decides again from fresh inputs under the index's teardown lock, so an index loaded, named in the active set or used after the pass read it is kept. A missing root stays with the orphan reaper and its 7-day grace. Nothing is deleted when the active set is not trusted or when `indexes.toml` or `project-map.toml` cannot be read; the error is logged. The pass runs on the orphan-reaper ticker, so `TRUSTY_ORPHAN_REAP_SECS=0` turns it off too (Refs #10534).
- `search.project.health`, a read-only socket method that answers `{registered, resident, parked, orphaned, never_queried}` from `indexes.toml`, the loaded indexes and `project-map.toml` (#10535). It loads no index and never writes a missing project map. `orphaned` counts parks whose stored reason is `orphaned`; `never_queried` counts rows with no query stamp, which also includes rows written before query stamps existed. An unreadable registry or map answers an internal error naming the file.
- A full rebuild (first build or forced reindex) stamps the embedder that produced the index's vectors (model, dimension, precision) into the corpus `_meta` table. An incremental reindex keeps the existing stamp (Refs #10664).
- A load compares the stamp exactly with the running embedder and logs one WARN on a mismatch or an unreadable stamp. The index still loads; nothing is re-embedded or deleted. `GET /indexes/:id/status` reports `embedder_identity` with `status` set to `match`, `mismatch`, `unknown` (no stamp, such as an index built before this change), `unreadable` or `active_unknown` (Refs #10664).
- The `search` log line and `meta.timings` split `vector_ms` into
  `vector_lock_ms` (graph lock wait), `vector_traverse_ms` (HNSW traversal,
  where mmap page fault-in lands) and `vector_map_ms` (key-to-chunk-id
  mapping), plus `hnsw_view` for a traversal on the mmap view. Ranking and
  latency are unchanged (Refs #12108).
- The same line and `meta.timings` split `fusion_ms` into `chunk_fetch_ms`
  (every corpus chunk fetch, from submit to the blocking pool to the result),
  `chunk_fetch_queue_ms` (the blocking-pool queue wait inside it), `kg_ms`
  (KG expansion) and `rerank_ms` (the MMR pass). `fusion_ms` stays. Ranking
  and latency are unchanged (Refs #11964).

### Fixed

- An incremental reindex no longer promotes a staging corpus that misses a write, or brings back a delete, committed to the live corpus while the carryover copy ran. Such a run now stops before its swap: the staging copy is deleted, the live corpus stays attached with every write, and the reindex is reported failed with a reason naming the window write. The index's stages are put back to what they were before the run, so the index does not report degraded, and the stop does not count toward reindex quarantine. Nothing schedules a retry: the next reindex, from the next daemon start's reconcile or the next reindex request, runs it again. Deletes and content-hash changes now count as live writes, as puts already did (#12064).
- The file watcher now indexes a new file only while the index stays inside the same `IndexBudget` the reindex walk uses (`TRUSTY_MAX_INDEX_FILES`, `TRUSTY_MAX_INDEX_BYTES`), so a bulk drop into a watched root no longer grows the index past it. The dropped-event rescan follows the same rule. An edit to a file the index already holds is always indexed. Each burst of refusals logs one WARN naming the index, the limits and the skipped count, and `GET /indexes/:id/status` reports `watcher.budget_skipped_total` and `watcher.budget_skip_reason` (`over_budget` or `budget_check_failed`). If the index's file set cannot be read, a new file is refused (Refs #12159).
- `trusty-search index <path> -i <id>` now registers and indexes under `<id>` instead of silently using the path basename. A typed `-i` that differs from `--name` is refused with an error naming both; an env-only `TRUSTY_INDEX` does not rename the registration. In a repo with a `trusty-search.yaml` manifest, `-i <id>` also selects that one declared index, as `--name` does (#12161).
- Stabilised the dead-entries budget test in the `trusty-search` start command tests (closes [#12170](https://github.com/bobmatnyc/trusty-tools/issues/12170))
- On macOS, `trusty-search stop` now stops only the daemon listening on the socket this environment resolves (`TRUSTY_DATA_DIR` aware), found by the kernel's peer pid, instead of every process named `trusty-search`. With nothing bound to the socket, `stop` signals nothing, exits non-zero and names the socket. It also exits non-zero, naming the pid and the socket, when a signal cannot be sent or the daemon is still alive after SIGKILL (#12227).
- The usearch re-link sweep now converges on an f16 index holding near-duplicate vectors. A key missing from its own top-10 self-search counts as a duplicate tie when every hit's stored vector is within one f16 step of its own (the step of the larger vector's largest component, about 1e-4 at embedding scale), not only on an exact match, so a group of more than 10 near-identical copies no longer re-inserts on every pass and warns "still stranded". Copies two or more steps away, and f32 or i8 indexes, still need an exact match, so a real strand is still re-linked (Refs #12235).
- The watcher's dropped-event rescan no longer leaves a file's old chunks beside its new ones. The batch writer it uses now removes each file's chunks from an earlier chunking before it commits, so a long function committed whole and later split at the embedder window keeps only its windows, and a line-shift edit leaves no old-span chunk. A file that now parses to no chunks loses its old ones. The rescan forgets each re-admitted file's content hash before the write, so a failed commit cannot leave a hash over removed chunks, and it records the chunk ids the batch committed. Rows already written by earlier builds stay until the file is next re-indexed (Refs #12315).
- An index whose warm-boot volume probe stalled is now parked in the cold store instead of dropped, so it loads on the first request after its volume answers, with no daemon restart. A request while the volume still stalls answers a retryable `503 index_loading`; the lazy load re-probes the root on one bounded probe thread per root and never marks the entry failed for the stall. A root that answers but cannot be restored (a TCC denial) fails once and is reported under `indexes_failed` (#12365).
- A tracked `roots.toml` root that the warm-boot discovery scan skipped because its volume probe stalled is now held and rescanned by the warm-boot retry ticker (`TRUSTY_WARMBOOT_RETRY_SECS`, default 60 s) once its volume answers; its colocated indexes are then parked cold and load on first request (#12365).
- `/health` `warmboot_summary.indexes_skipped_tcc` is now the live count of probe-skipped indexes and roots still held back, and `warm_boot_degraded` clears once none remain and nothing else is degraded (#12365).
- `trusty-search upgrade` no longer reports "already up to date" when the crates.io lookup fails; it exits non-zero with "could not check crates.io" (#12480).
- After the python embedder's supervisor gives up and the daemon falls back to ort, the daemon now retries python on a bounded backoff (2, 5, 10, then every 30 minutes) while ort serves, and switches back when python answers. A re-arm that fails permanently is retried too, and a python that served at least 30 minutes before dying restarts the backoff at 2 minutes. Before, the fallback lasted until a restart. `/health`'s `python_bootstrap` object gains `active` and `intended`, shows the last error and `next_retry_at` during the re-arm, and `trusty-search health` prints an `Embedder:` line and an `embedder` key in `--json` (#12582).
- `/health` `disk_bytes` no longer walks the daemon's data directory. The 60 s ticker now sums the store directories of each `indexes.toml` row, in both layouts (`<data_dir>/indexes/<id>/` and a colocated `<root>/.trusty-search/`), the same figure `GET /indexes/:id/status` reports. The data-dir walk also visited directories no registry row names, such as leaked `indexes/.tmp*` stores and the python embedder venv; on a large data dir it ran past its 30 s budget on every pass, logged `directory walk exceeded its 30s budget`, and stored a truncated total. A pass that cannot read `indexes.toml` keeps the previous figure and logs a warning (#12652).

### Changed

- An index whose embedder stamp names another model or dimension than the running embedder now answers from the text lanes only: queries skip the vector lane, and `GET /indexes/:id/status` reports `vector_lane: "disabled"` with `vector_lane_block` (`reason: embedder_mismatch`, both identities, and the rebuild state). A precision-only difference, an unknown stamp and an unreadable stamp keep the vector lane (Refs #10664).
- The daemon rebuilds such an index by itself after warm boot: one queue, one forced rebuild at a time, waiting for any other reindex of the index and never waking a parked or evicted one. The vector lane comes back only after a successful swap whose new stamp matches the embedder captured at the rebuild's start. After three failed attempts the index stays text-only with `rebuild: rebuild_failed` and is not retried. Each retry first checks again that the index is still resident, unparked and the same handle. The queue is held in memory, so a daemon restart or an index reload starts the attempt count again (Refs #10664).
- `search_similar` on such an index answers 503 `vector_lane_blocked` with the `vector_lane_block` body instead of reading the old model's vectors (Refs #10664).
- A full rebuild clears the stamp it carried into staging, and stamps only when the embedder did not change during the run, so a failed stamp write never leaves an old stamp on new vectors (Refs #10664).
- The "vectors still stranded after N re-link passes" warning now carries
  `left=` (the count still stranded) and `passes=` (the stranded count of
  each sweep) beside `path=` (Refs #11891).
- Test builds only: the 1.5 s delete quiesce timeout is now crate-visible, so the keep-data delete/re-open race tests drive a paused clock by its real value. Release builds are unchanged (#10938).

## [1.1.3] — 2026-11-28

### Breaking

- trusty-search 1.1.1 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-search-1.1.1.txt` (Refs #8699).

### Added

- The daemon now pulls trusty-mpm's active-project set (`mpm.residency.active`) every `TRUSTY_RESIDENCY_PULL_SECS` (default 30 s). An index named in the set is never parked by the resident cap, and a cold-parked one is loaded before its first query. A resident index outside the set parks once it has been out of the set and unqueried for `TRUSTY_RESIDENCY_GRACE_SECS` (default 120 s). A set that is stale (`TRUSTY_RESIDENCY_STALE_SECS`, default 600 s), never fetched or empty changes nothing. An id the set names that this daemon has not registered is ignored, and a set naming none is untrusted. Grep, chunk pages and the all-index fan-out count as use, as a query or reindex does. Pre-wake leaves one resident slot for an index outside the set, and when the set fills the cap the most recently active other index stays resident; `/health` reports `residency_active_set` (`trusted`, `pinned_members`). `TRUSTY_RESIDENCY=off` turns the pull off. `lazy_loader::ids_to_park` takes the pinned ids as a third argument (Refs #10533).

### Fixed

- The usearch re-link sweep after an HNSW rebuild no longer reports exact-duplicate vectors as stranded: a key missing from its own top-10 self-search counts as reachable when all 10 hits hold its identical stored vector, so more than 10 duplicates no longer re-insert on every pass and warn "still stranded". A distinct stranded vector, and a stranded member of a smaller duplicate group, are still re-linked. Each sweep that sees a strand or a tie now logs one `re-link sweep` line with `path`, the per-pass strand counts (`passes`), `duplicate_ties`, `graph_stranded` and `left` (Refs #11891).
- The usearch re-link warnings after an HNSW rebuild ("re-linked N stranded vectors", "N vectors still stranded") now carry a `path` field naming the index's snapshot file, so a warning can be traced to its index (Refs #11891).
- the lifecycle test fixture copy is now installed through `write_executable` (Refs #11911)
- An HNSW graph compaction on Linux no longer leaves a vector copy resident after it ends. The copy now uses 64 MiB pieces, above glibc's mmap threshold cap, so each piece is returned to the OS when freed; with 16 MiB pieces, every compaction after the first kept about one copy (~230 MB at 150K x 384) in the heap (#12007).
- A deferred-embed pass now plans its owed chunks from the redb corpus, the same source the coverage check reads, and loads an owed chunk the in-memory chunk map lacks from redb, one wave at a time. A corpus row the map had lost was owed by the check but never planned, so every retry embedded nothing and the semantic stage stayed `failed`, serving BM25 only until a restart. One retry now embeds it and the stage leaves `failed`; a failed row read fails the pass instead of settling `ready` (#12064).
- Memory-policy max-chunks tests no longer race on a shared process environment variable (Refs #12111).

### Changed

- The allowlist's fallback tm registry dir, used when `install.toml` does not parse, takes its name from `trusty_common::install_paths::MPM_DIR_NAME` instead of a copied literal; the path is unchanged (#11821).

## [1.1.1] — 2026-11-27

### Breaking

- `WalkDiagnostics` gains the public field `walk_refused` (#11732). Code that builds the struct with a struct literal must set it.

### Added

- `trusty-search similar`, `call-chain`, `grep` (`--all` for every index) and `typeahead`: CLI verbs for the MCP `search_similar`, `get_call_chain`, `grep` and `typeahead` tools. Each sends the same socket method and params as its tool, and `--json` prints the method result (#11625).
- `trusty-search list --details` sends `details: true`, so `list --details --json` matches the MCP `list_indexes` tool. `query --indexes "*"` is documented as the CLI form of `search_all` (#11625).
- `trusty-search lexical`, `semantic` and `kg`: CLI verbs for the MCP `search_lexical`, `search_semantic` and `search_kg` tools. Each sends `search.query` with the same `stage` and `expand_graph` as its tool, and takes `-k`, `--path-prefix`, `--mode`, `--exclude-archived`, `--lexical-limit` and (for `kg`) `--refine-query`. `semantic` and `kg` refuse with a stage-not-ready error, and send no query, when the index status lacks the `vector` or `kg` capability or carries no `search_capabilities` at all (#11625).
- `source_file_max_bytes` and `office_file_max_bytes` set an index's size caps in `.trusty-search.yaml` or per index in `trusty-search.yaml`. Defaults stay 1 MiB for source files and 10 MiB for pdf/docx/pptx/xls/xlsx/xlsm; each cap accepts 1 byte up to a hard ceiling of 256 MiB, and 0 or a value over the ceiling fails config loading. The walk, single-file admission, pushed writes, the watcher and office extraction all apply the configured cap, and a file over it is still recorded in `skipped_files` as `exceeds_size_limit`. The caps are set when the index is registered: re-registering an existing index with other caps leaves them unchanged and answers `size_caps_applied: false` with the registered and requested caps, and `trusty-search index` prints a warning to delete the index and re-index. `search.index.create` / `POST /indexes` take the same two optional fields and refuse an out-of-range value with `400 invalid_size_cap` (#11655).

### Fixed

- Watcher tests that start a real OS file watcher retry a start that overruns the 5 s `WATCHER_START_BOUND` on a loaded host, instead of failing on host timing (#9466). Test code only; the production bound and watcher behaviour are unchanged.
- A reindex refused for exceeding the file or byte budget no longer marks the index's Ready lexical, semantic and graph stages `failed`. Those lanes keep serving, so search stays on the vector path; the refusal is still recorded in `last_walk_error` and sent as the reindex's fatal error event (#10692).
- After a refused walk, `GET /indexes/:id/status` reads `status: "degraded"` and adds `walk_refused` and `degraded_reason`; `/health` reads `degraded` and adds `indexes_walk_refused` (index id to reason). The next walk clears both (#10692).
- The `candle` embedder's first-use model download no longer fails with `RelativeUrlWithoutBase`: hf-hub moves to the workspace 0.5 pin, which follows HuggingFace's relative 307 redirect. `HF_HOME` is still honoured (#10866). Candle-only builds now verify TLS against bundled Mozilla roots instead of the system trust store, so custom or corporate CAs are not trusted on that path.
- Test suite only: corpus-attaching unit tests now join the `serial_test` group, so they no longer write `index-identity/` into the data dir a serial test points `TRUSTY_DATA_DIR` at; the env ratchet enforces it (#11445).
- The live-corpus promotion guard now unlocks on drop instead of relying on close (#11872). A child process forked at the same moment held a copy of the descriptor until it ran its program, which kept the live `index.redb` locked after the guard was gone.
- The MCP `create_index` tool accepts `source_file_max_bytes` and `office_file_max_bytes` and forwards them to `search.index.create`. Before, the schema listed neither field and the tool dropped both, so the index got the default caps without a warning. An out-of-range cap is refused with `invalid_size_cap`, and re-registering an existing index with other caps answers `size_caps_applied: false` with the message, as over the socket. Omitting both fields keeps the defaults (#11903).

### Changed

- Removing chunks from an index served from its mmap view no longer copies the vector index to the heap. The removal writes the removed keys to `hnsw.tombstones.json` beside `hnsw.usearch`; `hnsw.keys.json` and the binary stay unchanged until the next save of a promoted index, which deletes the file. Search, `len` and membership checks skip tombstoned keys (#10303).
- A batch removal (`search.index.files.remove`) writes one tombstone file per slice instead of promoting the index. Its memory bound drops the "one copy of the vector index" for a view-mode index (#10303).
- A present but unreadable or corrupt `hnsw.tombstones.json` fails the snapshot load instead of reading as empty. A tombstone file written against another key sidecar is ignored. The reindex swap clears or carries the file, `migrate-storage` moves it, and the staging reaper removes its orphaned temp files. Older binaries ignore the file (#10303).
- `trusty-search setup` writes the Codex registration under the configured Codex home and refuses the write on a broken `install.toml`; `doctor` reads the same file and reports a broken `install.toml` as a warning (#11821).
- The allowlist reads the tm project registry from `<config_dir>/.trusty-mpm/project-paths.json` when the install paths move the config dir; `TRUSTY_MPM_ROOT` still wins (#11821).

## [1.1.0] — 2026-11-23

### Added

- `trusty-search status --json` carries `healthy` (`true` when the daemon answers) and a separate `unhealthy_indexes` list of held, degraded, failed or unreadable indexes. The not-running body is `{"daemon":"not_running","healthy":false}` and still exits non-zero.
- `index_status` (HTTP, MCP, socket) reports `skipped_files` (path, size_bytes, reason `exceeds_size_limit`; first 100) and `skipped_for_size_total` for files the walker refused for size, which were previously dropped with no record (#11651).

### Fixed

- `trusty-search doctor` checks the model cache at the path the live embedder uses (`~/.cache/fastembed`, or `FASTEMBED_CACHE_DIR`) and for the model it loads, so a cached model no longer reads as missing (#10590).
- `trusty-search doctor` reads the Claude Code MCP registration from `~/.claude.json`, `CLAUDE_CONFIG_DIR` and the trusty-mpm managed tier, so a managed-profile registration no longer reads as absent. A registration missing from every tier still warns (#10590).
- The reopen-versus-delete race test now waits on the queued DELETE instead of a fixed sleep, so it no longer flakes on a slow runner (#10938). Test-only; no runtime behavior change.
- docs.rs builds the trusty-search docs again: the `reads::IndexScoped` module-level intra-doc link now names its full path (#11451).
- A watcher rescan reconcile given its root through a symlink alias (macOS `/var` -> `/private/var`) now indexes the changed files; it returned Ok with zero stats and indexed nothing (#11456).

### Documentation

- Comments and examples use neutral `acme-*` index ids instead of a real organisation's repository names.

## [1.0.1] — 2026-11-16

### Fixed

- Linux: the known limit in the `restart` entry is fixed. A `start --foreground --data-dir X` sibling that runs without `TRUSTY_DATA_DIR` in its environment no longer blocks the default daemon: `stop` no longer refuses with `RunningUnserved`, and `restart` of a healthy default daemon stops it and starts a new one instead of leaving it down. `stop` and `restart` tell the sibling apart by its `--data-dir` argument, which names a directory other than the default data dir (#11085).
- Linux: `start` and `restart` pass `RUST_LOG_BUFFER` to the daemon they spawn, so its in-memory log buffer keeps the filter a shell-started daemon would use (#11085).
- `search.project.ensure` now re-activates a parked index it finds at the project root, instead of answering `created: false` and leaving it parked (#11417). A cold row or a project-map park whose root is present and is not a worktree is loaded through the same path as `search.project.unpark`, a map park row is cleared, `repo_identity` is recorded from `project_key` when the row has none, and a reindex is queued as an unpark queues one. The reply adds `unparked` (`true` when it re-activated the index) and `repo_identity_set`. A re-activation that cannot load the index is an error (`ensure_unpark_failed`), never a success. A worktree root or a missing root behaves as before.

### Changed

- The Linux lifecycle AC6 test scans an injected process table of its own processes plus a foreign-uid daemon entry, so a host trusty-search process no longer fails it with `InstanceUnreadable` (#11085). `restart` behaviour is unchanged.

## [1.0.0] — 2026-11-15

### Added

- `search.index.status` reports `identity: {instance_id, generation}` (#10738). `instance_id` is 128 random bits, kept across restarts, and replaced when the index is deleted and re-created. `generation` starts at 1 and rises after a force reindex, a reindex that resets the hash cache, a migration fault, a corpus that fails to open, a corpus created empty in place of the stored one (an old format moved aside, a deleted or pruned data dir), a staged reindex that discards its staging corpus (rollback, memory abort) or whose promotion does not land (a #7991 deferral), an incremental promotion that drops a write made during its carryover copy, a daemon restart during a staged reindex (the outgoing live corpus carries an `identity_bump_pending` marker for the run's length), or an incremental reindex whose prune removes a path, a pushed path not on disk included. A failed bump or retire makes replies carry `identity: null` and `identity_error` until a later one succeeds; the old value is never reported again, including after a restart: the corpus `_meta` records the identity it was attached under and an `identity_bump_pending` marker for a bump in flight, and an attach that finds the stamp absent or stale, or the marker present, bumps again. Both persist in `<data_dir>/index-identity/<id>.json`.
- The `search.index.file.put` reply adds `content_sha256` (SHA-256 of the indexed content) and `identity` (#10738). The hash is forgotten, the content written and the new hash recorded under the path's write lock by every writer (put, watcher, reconcile), so concurrent writes to one path leave the hash of the content whose chunks are committed.
- New socket method `search.index.file.status` takes `{index_id, body: {path}}` and returns `{path, present, content_sha256, chunk_count, identity}` (#10738). An unknown path answers `present: false` with a null hash; an unknown index answers not-found.
- `search.index.config.get` (and `GET /indexes/:id/config`) now report `include_paths` (relative to the index root) and `path_filter`, so a caller can prove from the reply alone which paths an index admits.
- `search.index.config.set` (and `PATCH /indexes/:id/config`) accept `include_paths`; `[]` clears the allowlist. Files the new list refuses are removed in place (`include_paths_purge` in the reply); files it newly admits are indexed by the next reindex. If an include path cannot be resolved (an I/O error), the in-place removal is skipped and reported as `include_paths_purge: {skipped: true, reason}`, and a pushed write the daemon cannot place answers 503 rather than removing chunks. A path outside the root, including a symlink whose target leaves the root, is `400 invalid_include_path`; no reindex, watcher event, rescan, prune or pushed write admits a file under an include path that resolves outside the root.
- New socket method `search.index.path.admits {index_id, path}` answers `{admitted, reason}` from the daemon's own admission policy. `admitted` is `null` when the daemon could not decide (`reason` `undetermined` or `index_held`), so only `false` proves a path is excluded.
- `search.project.park` takes an optional `decommission: true` (#10989). A decommission park unloads any registered index, a main checkout and its group's live index included, records it as `reason = decommissioned`, stops its file watcher and keeps its corpus and registration. If the unload is refused because a reindex runs, the park is rolled back and the call fails `-32009` with `data.error = "park_unload_refused"`, so it never answers parked while the index stays loaded. A plain park is unchanged.
- An unloaded parked index's file watcher is stopped even when the index was not resident (#10989).
- `search.project.unpark` restarts the index's file watcher after the reload and answers `watching` (#10989).
- Linux: `trusty-search restart [--data-dir DIR]` stops the daemon, confirms it stopped (the `daemon.lock` flock is free), then starts the binary in the install dir (`$CARGO_HOME/bin`) and returns once its new pid serves the socket (#11085). A daemon that is not running is started. While the `trusty-search.service` systemd unit is active it sends no signal, exits 1 and prints the `systemctl restart` command. macOS has no `restart` verb.
- Linux: `trusty-search stop` takes `--data-dir DIR`, resolved the same way `start` resolves it (flag, then `TRUSTY_DATA_DIR`), and signals only a `trusty-search` process proven to serve that data dir's socket (#11085). It never signals the pid written in `daemon.lock`, sends SIGKILL after the termination grace, and exits 1 when a process survives or when nothing runs.
- Linux: a detached `trusty-search start` now spawns the install-dir binary, with a cleared environment plus `TRUSTY_DATA_DIR` and the daemon's own non-credential settings (including the update-check opt-outs `TRUSTY_NO_UPDATE_CHECK` and `CI`), and exits 1 unless that pid serves the socket within 120 s; a child that never serves is killed (#11085). `OPENROUTER_API_KEY` is not passed to the daemon it spawns.
- Linux, known limit: `restart` respawns the daemon as `start --foreground [--data-dir DIR]` only. `--auto-discover` and `--no-auto-discover` from the original `start` are not carried over; `--device` and the fan-out cap survive through `daemon.env` (#11085).
- Linux, known limit: `stop` and `restart` cannot manage a daemon started with `--socket`; they fail closed with `Unidentified` and signal nothing (#11085).
- Linux, known limit, fixed in a follow-up PR: while a `start --foreground --data-dir X` sibling runs without `TRUSTY_DATA_DIR` in its environment, `restart` of a healthy default daemon stops it, then `start` refuses with `RunningUnserved` and the default daemon stays down. `restart` exits non-zero and names the sibling pids (#11085).

### Fixed

- A put (`search.index.file.put`, a watcher or reconcile write, or a batch from the watcher's dropped-event rescan) made while a staged reindex had the corpus detached is now refused with an error instead of answering `indexed: true` (#10738). The abort and the promotion take the corpus out and then delete, rename and reopen files with no lock held; a write in that span landed in memory only and was lost from the corpus. The refusal lasts until the swap re-attaches a corpus or quarantines the index; retry the put after it.
- A delete made in the same window (`remove-file`, the batch `remove-files` and its dry run, the reconcile, rescan and excluded-path purges, and the file watcher's removal, which keeps the file tracked for a retry) is refused the same way and changes nothing (#10738). Before, it removed the file from memory only and was acknowledged, and the re-attached corpus brought the file back.
- A staged reindex that panics or is cancelled mid-run, before it resolves its staging corpus, is now rolled back to the live corpus (#10738). Before, the staging corpus stayed attached: puts kept answering `indexed: true` under the old generation and were discarded at the next restart. Now writes are refused from the moment the run dies until the live corpus is re-attached, the staged HNSW snapshot is discarded, and the generation rises. When the live corpus cannot be reopened, the index is quarantined, as for any failed rollback; when the generation cannot be raised, writes stay refused until a restart. A delete issued during the rollback waits for it, and the rollback then leaves no data directory or identity behind for the deleted index. Retry a refused put after the rollback.
- An index whose delete did not go through while a dead reindex run was being rolled back now keeps its live corpus attached (#11022). The rollback skipped the live reopen when a delete had signalled cancel, but a delete that timed out, was refused on a root mismatch, or could not close the index's files kept the index registered with no corpus. Puts were then refused until a restart, and status did not report it. A delete that completes still removes the data directory and retires the index identity.
- `trusty-search start` no longer refuses to start when `daemon.lock` names a live process that does not hold the lock (#11060). After a container restart the lockfile on the volume names a pid from the old pid namespace, which is often a live, unrelated process in the new one, so every restart exited 1 with "daemon already running". The start pre-check now also requires the lock's flock to be held; a lock nobody holds is stale. A flock probe that fails still counts as held, and a running daemon is still refused.
- A changed file is no longer lost from search when the daemon stops in the middle of a staged reindex batch (#11087). Before, the batch deleted the file's old chunks in one write and its content hash in a later one, so a SIGTERM between them left a hash with no chunks; the resumed reindex treated the file as unchanged, skipped it, and the file stayed out of search results until its content changed. Now a file's chunks, symbol list and content hash leave the corpus in one write, in the batch and in the prune pass, so a resumed reindex indexes the file again. A failed delete keeps all three, and the batch still skips that file's insert.
- `remove-file` (HTTP, MCP and socket) and the single-file purge paths now delete a file's chunk rows and its content-hash row in one redb transaction (#11096). They used two, so a failure of the second left the chunks gone and the hash kept, and the next reindex skipped the unchanged file as unchanged. A failed delete now answers 500 with both the chunks and the hash still in place, and a retry removes both.

### Changed

- trusty-search 1.0.0: stability release; the public API surface, wire formats and on-disk formats are now covered by Semantic Versioning, so a breaking change needs a major version from here on (owner ruling Dnx)

## [0.63.1] — 2026-11-08

### Changed

- Requires trusty-embedderd-py 0.2.3: sidecar torch 2.10 (CVE-2026-24747, #10840)

## [0.63.0] — 2026-11-07

### Added

- `index_status` `embed_window.window` now reports the sidecar's real input window, and the embed pass counts truncation against it (#9284). A sidecar that sends no window leaves it `null`.
- Per-index searches report where their time went (#10195). The `search` log line and the new `meta.timings` reply object carry `resolve_ms` (index lookup, including a cold lazy load), `lock_ms`, `embed_ms`, `vector_ms`, `lexical_ms`, `ripgrep_ms`, `fusion_ms`, `rehydrate_wait_ms`, `total_ms`, and whether the query started a corpus rehydrate (`rehydrate_ran`) or ran while the vector index promoted its mmap view (`hnsw_promoted`).
- `latency_ms` now starts before the index is resolved, so a search that lazy-loads a cold index counts the load.
- A search cancelled at the query deadline logs `query_timeout` at WARN with `index_id`, the truncated `query`, the `stage` it was in and `elapsed_ms`.
- `search_all` writes one `info` line per call (`search_all`) naming its target index ids, the indexes searched, `embed_ms` and `latency_ms`; it logged only at debug before.
- The rehydrate log line adds `index_id` and the stage split `scan_ms`, `sort_ms`, `entities_ms`, `bm25_build_ms` and `commit_ms` beside `rehydrate_ms`.
- New and changed chunks that exceed the embedder window are now split into window-sized chunks before they embed (#10481). Each window is its own chunk with its own line-span id, vector, BM25 document and corpus row, so text past the window is visible to the vector lane and `embed_window.truncated` stays flat for new files. Only the inline embed paths split (`index_file` and the full-pipeline reindex of an index that opts out of `defer_embed`); existing chunks, the deferred catch-up pass and embedders that report no window or tokenizer are unchanged. `GET /indexes/:id/status` reports `embed_window.chunks_split`.
- The text sent to the embedder for those chunks starts with a deterministic `// path: <file> :: <Kind> <symbol>` header that counts against the window. The header is never stored and never reaches BM25. An index now holds headed vectors for new and changed files beside unheaded vectors for existing ones until it is reindexed with `force`.
- Each search hit the BM25 lane returned now carries `bm25_raw`, the BM25 engine's own score before fusion (#10498). The field is absent for a vector-only, KG-only or ripgrep-only hit, and `compact` mode drops it. `score` and the ranking are unchanged. A debug log line per query lists the top 10 BM25 hits with chunk id, raw score, BM25 rank and fused rank, keyed by a hashed query id, never the query text.
- The default deferred-embed path now splits new and changed chunks at the embedder window when it parses them (#10504), so a long function is stored as window-sized chunks from the first commit and `embed_window.truncated` stays flat for new files on a default index. The window is the embedder's reported one, else the MiniLM tokenizer's maximum length (256) from the model cache; with neither, nothing splits. Stored chunks are never rewritten, so existing indexes keep their whole chunks until a forced reindex. `index_file` and the inline reindex also split before a lazy sidecar has reported its window, using the same assumed 256. `TRUSTY_DEFERRED_WINDOW_SPLIT=0` is a full rollback to #10481's behaviour: no deferred split, no catch-up header, and no assumed window, so a split needs a reported window.
- The deferred catch-up now sends the `// path: <file> :: <Kind> <symbol>` header with each chunk it embeds for the first time, when header and chunk fit the window. The header is embed-only: stored text and BM25 never carry it.
- `search.project.ensure` (MCP `ensure_project`) finds or creates the one pinned index of a trusty-mpm project and queues its first reindex once; a repeat call returns the same id and queues nothing. A root that contains, or sits inside, a registered root is refused with `project_root_overlap` naming the overlapping index id (#10531).
- The `std-v1` exclude profile (#10532). An index created with no explicit `exclude_globs` skips record directories (`owner-queue`, `owner-queue-archive`), `archive/` and `_archive/` directories, `.worktrees`, `*.db`, `*.sqlite*`, `*.lock` and `dashboard*.log`. Logs, backups, checkpoints, `actions.md`, usage and dashboard JSON are scoped to a `local/` directory. The `archive/` rule also drops repo docs and any code module under such a directory; an explicit `exclude_globs` list or a `PATCH` overrides it. The resolved profile name and hash are stored on the index and `index_status` reports `profile: std-v1@<hash>` (`custom@<hash>` for a caller list, `null` for an index persisted before this release).
- `PATCH /indexes/:id/config` accepts `profile: "std-v1"`. A `PATCH` that carries `profile` or `exclude_globs` removes the indexed files the new list excludes, through the `search.index.files.remove` machinery, and runs no reindex; the reply carries `profile` and `profile_purge`. A repeat `PATCH` finishes a purge that failed part-way.
- `search.project.ensure` applies the profile on create (`.trusty-search.yaml` exclude list, then the new `exclude` argument, then `std-v1`) and answers `profile_applied: true`, `profile` and `profile_source`.
- `trusty-search index embed-missing`, the `search.index.embed_missing` socket method and the `embed_missing` MCP tool embed only the chunks that have no vector and settle the semantic stage, so an index left `degraded` by an embedder fault no longer needs a full reindex. `dry_run` reports the gap; a repeat run with nothing missing is a no-op; a dead embedder is refused before the stage is touched (#10551).
- The daemon retries a `Failed` semantic stage on its own: a ticker probes the embedder with a 30 s to 15 min doubling backoff and resumes the stage once it answers, giving up after 5 resumes that fail again (#10551).

### Fixed

- A graph compaction or precision backfill now searches every key with its own vector after every rebuild, single-threaded or not, and re-inserts any survivor the build left unreachable, so a rebuilt index never serves a stranded vector; the count is logged as `re-linked N stranded vectors after rebuild` (#9450).
- The `index_file` reply now counts the chunks committed after the window split (the windows), not the chunks the parser produced (#10504). A long function stored as 9 windows used to answer `chunks: 1`.

### Changed

- The create-index collision and allowlist tests now call `create_index_report`, the core the socket serves, through a `create_answer` test helper instead of the test-only `create_index_handler` shim (#9939, no runtime change).
- `exclude_globs` now match the path relative to the index root, for every index, not only `std-v1`. A checkout under a directory named `archive` or `.worktrees` no longer loses its files to a glob that named a directory above the root. A glob that starts with `/` still matches the absolute path. A relative glob that embeds the root's own directory name (`proj/src/**`) no longer matches.
- `PATCH /indexes/:id/config` with `profile` or `exclude_globs` now answers `409` while a reindex or deferred embed pass holds the index, and changes nothing. Retry once it completes.

### Removed

- Test-only HTTP handler shims for the index-file, remove-file, chunks, grep, call-chain and contributed-graph routes; their tests now call the `*_report` cores the socket serves (#9939, no runtime change).
- Test-only HTTP handler shims for the logs-tail, admin-stop, index-config get/patch and quantize routes; their tests now call the `*_report` cores the socket serves (#9939, no runtime change).
- Test-only HTTP handler shims for the index-status, graph, list-indexes and delete-index routes; their tests now call the `*_report` cores the socket serves (#9939, no runtime change).
- Test-only HTTP handler shim for the health route; its tests now call `health_report`, the core the socket serves (#9939, no runtime change).
- Test-only HTTP handler shims for the single-index and global search routes; their tests now call `search_report` and `global_search_report`, the cores the socket serves (#9939, no runtime change).
- Test-only HTTP handler shims for the create-index, relocate-index and reindex routes, the last of the #9939 shims; their tests now call `create_index_report`, `relocate_index_report` and `reindex_report`, the cores the socket serves (#9939, no runtime change).

### Security

- Spreadsheet extraction now uses calamine 0.37, which reads `.xlsx`/`.xlsm` packages with the patched zip 9.0.5. calamine 0.36 pulled zip 8.6.0, which is inside the range of GHSA-m665-v7pm-7grj (a zip parser differential, `zip <= 9.0.4`).
- Bump `calamine` 0.37 to 0.38 (RUSTSEC-2026-0436: panic and unbounded allocation in the CFB/OLE2 parser on malformed spreadsheets). Refs #10788.

## [0.62.1] — 2026-10-29

### Fixed

- Default hybrid `search` no longer drops files that carry a quoted string, identifier or issue reference when one file has several overlapping chunks carrying it. Inside the exact-match floor, each carrying file's best chunk now ranks before any file's second chunk, so every file ripgrep finds fits a page sized to its matching lines. The top hit is unchanged (#7675).
- A filename query (`session_mcp_scope.rs`) now also returns the chunks whose content names the file, as ripgrep would. They rank below every chunk of the file itself, which stays first, and are capped separately so the file's own hits are unchanged (#7675).
- Tests that write a stub executable and then run it write it through `trusty_common::exec_stub::write_executable`, so a sibling test's fork can no longer fail the run with "Text file busy" (ETXTBSY) (#10248).
- A deferred-embed pass now commits each embedding wave's vectors to the live store before the next wave starts, and it holds one wave of chunks in memory instead of a copy of every owed chunk. The semantic lane does not serve those vectors until the pass settles: unpinned queries stay lexical-only and a semantic-pinned query gets `stage_not_ready` until `semantic` is `ready`. The vector snapshot is written to disk every `TRUSTY_EMBED_CHECKPOINT_CHUNKS` embedded chunks (default 16384) or `TRUSTY_EMBED_CHECKPOINT_SECS` seconds (default 120), and on every exit, so a killed pass keeps every checkpointed wave and a restart does not embed them again. A snapshot that fails three times now fails the pass (`semantic: failed`, pending marker kept) instead of being logged while the pass settled `ready` (#10294).
- A kill between the two snapshot renames no longer leaves chunks without vectors until a forced reindex. On load, `hnsw.keys.json` entries whose key the HNSW graph lacks are dropped (one WARN line reports the count), so the next deferred or catch-up embed pass re-embeds those ids. The check is read-only on an mmap view and the sidecar format is unchanged. A sidecar that cannot cover the graph after the check (the graph holds keys no entry names) discards the snapshot; semantic search is unavailable (BM25 only) until a reindex. This happens when the interrupted publish also covered removed chunks, which any incremental edit (remove + upsert) in that window can cause (#10301).
- A start that is refused or stands by because another daemon holds the lock no longer rewrites that daemon's `daemon.env`, and a SIGTERM that arrives between a standby takeover and the daemon listening for it now drains and flushes instead of being swallowed.
- A launchd-started `trusty-search start --foreground` that finds a healthy daemon (one answering `search.health`) holding the lock now stands by instead of exiting 1 into a 30 s `KeepAlive` respawn loop. It logs the holder pid at info, retries the lock every 5 s before any embedder or model load, takes over when the holder exits, and exits 0 on SIGTERM. A manual `start --foreground` and an unhealthy holder keep the old refusal. The post-race duplicate exit now logs at info.
- `trusty-search start` no longer calls a healthy lock holder "the OLD image" or advises `kill -TERM` against it. It says another instance is already serving and exits; the old text stays only when the binary on disk is newer than the holder. The launchd respawn loop is a separate fix (#10358).
- A launchd-started `trusty-search start --foreground` no longer stands by forever behind a lock holder that predates the installed binary. It waits at most 10 minutes (so launchd retries at that rate, not every 30 s), then exits 1 with a message that the holder predates the installed binary and how to replace it (#10358).
- `AllowlistConfig::default_path` now honours `TRUSTY_DATA_DIR` (non-empty, absolute) and returns `$TRUSTY_DATA_DIR/allowlist.toml`; `load()` skips the legacy `indexes.toml` migration in that case, so an isolated daemon never touches the operator's files (#10366).
- The MCP `console_metrics` tool reports the serving daemon's version (from `search.health`) instead of the bridge binary's compile-time version, so it matches `search_health` after a restart (#10375).
- `remove_files` reports `removed_files` and `removed_chunks` for the chunk rows it deleted, not the rows it planned, so the counts match what `list_chunks` no longer returns (#10376).
- A CLI command that finds the daemon socket down no longer spawns its own `start --foreground` while launchd owns `com.trusty.search`. It runs `launchctl kickstart gui/<uid>/com.trusty.search` (no `-k`) when the unit is loaded and idle, waits when the job is running, and waits then errors naming the unit when the plist exists but the unit is not loaded (for example during a bootout window): up to 60 s. An isolated socket (`TRUSTY_SEARCH_SOCKET`, `TRUSTY_DATA_DIR`, `TRUSTY_DATA_DIR_OVERRIDE`) and an unsupervised host spawn as before.

### Changed

- `trusty-search index add` now names `--allow-sensitive-path` in its refusal for a path under a temp or app-support prefix (for example `/private/tmp`). Plain `index`, daemon start and restore keep the unchanged refusal, because the flag does not apply there. Refusals the flag cannot relax (`.ssh`, `.env`, home top-level directories) are unchanged.

## [0.62.0] — 2026-10-26

### Added

- `GET /indexes/:id/status` (socket `search.index.status`, MCP `index_status`) reports `embed_window`: `{window, truncated, unmeasured}`. An embed pass counts each chunk's tokens, special tokens included, with the tokenizer the embedder truncates with; `truncated` counts embed events for chunks longer than the embedder's input window, whose tail the vector does not cover; a forced reindex or a retry embeds a chunk again and counts it again. Each pass logs one WARN per affected file (index, file, chunk count, tokens, window) for at most 8 files, then one summary WARN. `unmeasured` counts embed events whose chunk length could not be counted (no tokenizer, a tokenizer error, or a failed count task), with one WARN naming the cause. `window` is `null` when no embed pass has run since the daemon started, or when the embedder reports no window (every sidecar embedder today, which counts nothing) (#9284). The counters are in memory only and restart at zero with the daemon; chunking, chunk ids, vectors and stored formats are unchanged (#9284).
- `search.index.files.remove` socket method and `remove_files` MCP tool: remove every file under a path prefix, or in a list of up to 10,000 paths, in one call. The call reads the selected rows by redb key range, so the removal path itself rehydrates no chunks; peak memory is baseline plus ONE copy of the vector index per batch call, not per file (the copy comes from a view-mode HNSW index promoted to the heap and is released at the write-cooldown demote, so the host needs free memory for one copy of the vector index); it stamps one graph-dirty mark, so the symbol graph rebuilds once and that one scheduled rebuild rehydrates the corpus (a rebuild whose corpus rehydrate outlasts the bounded wait is deferred with the mark kept, never built from empty maps); and it deletes chunk and entity rows in one transaction per slice of 500 ids. `dry_run: true` reports `matched_files` and `matched_chunks` and changes nothing. An empty prefix, `.`, a `..` segment and the index root are refused with 400; while a corpus rehydrate runs the call answers 503 `remove_files_busy` (retryable). A failed call reports `partial` and the counts removed so far, and a retry finishes it, including vectors and content hashes the failed call left behind. `remove_file` is unchanged (#10110).

### Fixed

- The idle-evict window now scales with the time of the whole corpus rehydrate (scan, sort, BM25 build, chunk and entity maps, commit), not the redb scan alone. The scan was 1-2 s of a 7 s rehydrate on a 123k-chunk index, so the window fell back to the base and the index was evicted again within minutes. A failed or panicked rehydrate stores no cost. The daemon logs the stored value as `rehydrate cost <N> ms recorded for idle-evict scaling` (#10192).
- A per-index query whose embed misses `TRUSTY_QUERY_EMBED_DEADLINE_MS` (default 5000 ms), because the embedder sidecar is cold or warm but busy, now answers from the lexical lane with `meta.vector_unavailable: true` and an `embedder_error` naming the deadline, instead of waiting out the embed and answering `408 query_timeout`. A query pinned to `stage: semantic` takes no deadline and skips the gate: it waits for the embed up to the query budget (`TRUSTY_QUERY_TIMEOUT_SECS`), so it answers once a cold sidecar is ready instead of `503 vector_unavailable`. The embed runs on a detached task, so the sidecar spawn finishes and later queries are hybrid; concurrent cold queries share one spawn, and while an abandoned embed runs later unpinned cache misses on that index degrade at once rather than queue behind it. The gate clears even if the embed task panics. `0` turns the deadline off (#10194).
- The graceful python bootstrap scales its readiness-probe timeout by host load the same way the embedder supervisor scales its startup probe (`1 + load1/ncpu`, capped by `TRUSTY_EMBEDDERD_STARTUP_LOAD_SCALE_MAX`), plus 5 s, so a cold python start on a loaded host is no longer cut off before the supervisor's own probe decides it (#10207). The timeout log line reports the scaled value.
- A write issued while an index rehydrates its evicted corpus is no longer lost. `remove-file` during a long rehydrate read the empty in-memory map, deleted nothing and answered `removed_chunks: 0`; it now reads the file's chunk ids from redb and fails visibly if that read fails. An update to an existing chunk, or a delete, that landed between the rehydrate's redb read and its publish was overwritten by the older scanned text; writes now wait for an in-flight rehydrate to publish, then apply. Queries still do not wait for a rehydrate. `search.index.files.remove` can answer `remove_files_busy` while a single-file write is committing, not only during a rehydrate (#10209).
- The index walker and single-file admission no longer skip hidden paths under the default `respect_gitignore: true`, so files such as `.github/workflows/ci.yml` and `.pre-commit-config.yaml` are indexed. Built-in skip dirs (`.git`, `.venv`, `.cache`, `.claude`, `.idea`, `.vscode`, ...) and `.gitignore` / `.ignore` / `.git/info/exclude` still exclude paths. An existing index adds these files on its next reindex; the watcher also adds a hidden file when it is saved (#10273).
- Credential directories stay excluded whatever `.gitignore` and `respect_gitignore` say: the walker, single-file admission, the watcher and reconcile never index files under `.ssh`, `.aws`, `.azure`, `.gnupg`, `.docker`, `.kube`, `.password-store`, `.config/gh` or `.config/gcloud`, nor a `secrets*` / `credentials*` file or directory that is hidden or has a hidden directory at any depth above it, such as `.streamlit/secrets.toml` or `.streamlit/prod/secrets.toml` (#10273).
- `path_prefix` on search and `list_chunks` now matches when the absolute prefix spells the index root through a symlink, such as `/var/...` against a root stored as `/private/var/...` on macOS, or the reverse. It used to match nothing. The prefix is relativized against the root as spelled, then its canonical form, then any ancestor that resolves to the root; the prefix itself is never resolved, so an in-root symlink keeps its own name. An absolute prefix that only shares the root's text (`<root>X/...`) no longer maps to `X/...` (#10282).

### Changed

- A query that arrives while an idle-evicted index rehydrates no longer waits for the BM25 rebuild. The rebuild now runs on the blocking pool beside the redb scan, and the live index is replaced in one short swap. A query waits at most 500 ms for the rehydrate (less when `TRUSTY_REHYDRATE_WAIT_MS` is lower), shared by all its lanes, then answers from the vector lane with `meta.bm25_lane_degraded: true`. A `stage: lexical` query in that window answers empty with the same flag, because the grep-fallback and exact-match lanes read the in-memory chunk map. The flag clears when the rehydrate commits. Writers keep the full `TRUSTY_REHYDRATE_WAIT_MS` wait, and a write that adds a new chunk to BM25 during the rebuild is kept (#10193).

## [0.61.1] — 2026-10-22

### Fixed

- Serial `index_file` calls no longer trigger a full symbol-graph rebuild per call when each embed takes longer than the 2 s quiet window. A write now counts as active from its start, embed included, and the quiet rebuild waits for it; the 60 s max-wait rebuild is unchanged ([#10159](https://github.com/bobmatnyc/trusty-tools/issues/10159))
- After the graph-refresh ticker runs a deferred rebuild, the daemon (at most once per 60 s) returns freed heap to the OS (`malloc_trim` on Linux) and logs `graph-refresh: heap trimmed after deferred rebuild (#10159)` with `rss_before_mb` and `rss_after_mb` at info ([#10159](https://github.com/bobmatnyc/trusty-tools/issues/10159))

## [0.61.0] — 2026-10-21

### Added

- `cargo install trusty-search` now also installs the `trusty-embedderd-py` Python/MPS sidecar launcher next to `trusty-search`, where the daemon looks for it first. Before this, no install path produced the launcher, so the Apple Silicon python bootstrap always failed and the daemon stayed on ort (#9468).
- Upgrading from a machine that ran `cargo install trusty-embedderd-py`: run `cargo uninstall trusty-embedderd-py` first, or cargo refuses the install because another package owns that binary name. `tctl` takes over the launcher with `cargo install --force` from the same release and never runs `cargo uninstall` (#9468).
- `/health` reports `embedder_recycle` (embed-sidecar recycles by trigger, failed footprint reads, the last recycle's trigger and pids, and the recycle back-off level, cause and end time), and the MCP `search_health` result now carries `embedderd_rss_mb` (`null` when no sidecar runs) and `embedder_recycle`. Both sidecar arms recycle by footprint, age and call count; see the `TRUSTY_EMBEDDERD_RECYCLE_*` rows in the embedder tables (#9828).
- Search responses name the embedder that served them. `meta.embedder` on `search.query` (the MCP `search`, `search_lexical`, `search_semantic` and `search_kg` tools) and a top-level `embedder` on the `search.query.all` fan-out carry `active`, `intended`, `bootstrap` (`n/a`, `bootstrapping`, `installing_venv`, `probing`, `retrying`, `failed`, `ready` or `fell_back_to_ort`) and `note`. While the python embedder installs, waits for a retry or has failed, `note` says the results come from the ort fallback and why; once python serves it is `null`. The same holds for explicit `TRUSTY_EMBEDDER=python` (or `TRUSTY_EMBEDDER_PYTHON_EAGER`): a startup failure reports `failed` with the cause, a later fallback to ort reports `fell_back_to_ort` with the cause, and `/health` reports both as `degraded` (#9970).
- `/health`'s `python_bootstrap` gains `phase` and `note`, the same step and note search responses carry (#9970).

### Fixed

- On Apple Silicon, the background python/MPS bootstrap now looks up the `trusty-embedderd-py` launcher before it touches the venv. With the launcher missing it creates no venv, runs no `uv` and downloads no torch (about 3 GB before); the daemon stays on ort and `search.health` reports `embedder_bootstrap: "failed"` with `python_bootstrap.last_error` naming the missing launcher (#9468).
- A permanent bootstrap failure (missing launcher, venv build error) now ends the bootstrap on its first attempt instead of repeating it for every startup attempt. A readiness-probe failure still retries as before (#9468).
- Tests that can write the index registry (reindex, reconcile, search, registration and router tests) now run in the `serial_test` group, and a test-build search waits for its last-queried stamp, so no registry write lands in the data dir a `#[serial]` test has pointed `TRUSTY_DATA_DIR` at. `create_refuses_a_data_dir_inside_the_work_tree` no longer finds a stray `indexes.toml.lock` in its work tree. A ratchet test fails on any new untagged test in a file that reaches the registry, or in a test module such a file mounts (#9684).
- `run_daemon` now subscribes to its stop channel before it binds the socket, so an in-process stop sent as soon as the socket accepts is never dropped. Only in-process callers such as the tests could reach that window; `a_normal_stop_leaves_every_corpus_openable_read_only` timed out at 20 s on a loaded CI shard for this reason (#9736).
- `search.health` reports `embedderd_rss_mb` for a lazily spawned embed sidecar (the `TRUSTY_EMBEDDER=python` arm) and follows it across a recycle, a crash restart and an idle shutdown. The daemon's pid forwarder used to stop at the first `0` pid, which a lazy sidecar reads before its first spawn; it now treats `0` as "no sidecar for now" and stops at daemon shutdown (#9828).
- A live `search.index.reindex.stream` now ends with an `end` frame after its terminal event. It used to stay open after `complete`, so the CLI hung up mid-stream and every live reindex logged `uds rpc connection failed ... the stream's peer closed the socket` (#9933).
- A reindex that panics or is cancelled now records its fatal `error` event in the replay buffer, under the same lock as its `Failed` status, when that lock is free, so a stream opened after the failure replays the error. A live stream ends on a fatal `error` frame it delivers, so it never ends without it or waits after it (#9933).
- On Apple Silicon, a python/MPS sidecar that starts too slowly for the startup attempts no longer pins the daemon to the ort sidecar for its whole uptime. The bootstrap keeps retrying in the background after 2, 5 and 10 minutes, then every 30 minutes, and switches to python on the first success; ort keeps serving throughout. Only a missing launcher or a venv build error is still a terminal `failed` (#9949).
- Each bootstrap attempt's budget now reaches the sidecar supervisor as its startup timeout, so attempt 2 really gets the 2x budget its log line names instead of being cut off at the flat `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS` (#9949).
- Only the first bootstrap attempt runs the full `import sentence_transformers` venv recheck (about 70 s on a busy host); later attempts use the cheap liveness check (#9949).
- `search.health` reports `embedder_bootstrap: "retrying"` (with `status: "degraded"`) while background retries run, and a new `python_bootstrap` object with `state`, `attempts`, `last_error` and `next_retry_at`. Existing fields are unchanged (#9949).
- Daemon shutdown stops the bootstrap retry task and tears down an attempt in flight, so no python sidecar outlives the daemon (#9949).
- On Apple Silicon with `TRUSTY_EMBEDDER` unset or `auto`, `trusty-search doctor` now runs the Python/MPS checks (`uv`, venv, launcher, device) instead of printing "not enabled". A missing `trusty-embedderd-py` launcher is a warning that names the path searched and the fix: `tctl install trusty-search` or `cargo install trusty-search --locked --force`. Linux and `TRUSTY_EMBEDDER=stdio` still print "not enabled" (#9968).
- `TRUSTY_EMBEDDER=python` now looks up the `trusty-embedderd-py` launcher before it builds the venv. With the launcher missing it builds no venv and downloads no torch, and falls back to ort as before (#9968).
- On Apple Silicon with `TRUSTY_EMBEDDER` unset or `auto`, `trusty-search doctor` reports an unusable uv (`TRUSTY_UV_FETCH=0` with no uv, a bad `TRUSTY_UV_BIN`) and an unresolvable venv layout as warnings, as it already did for a missing launcher: the daemon stays on ort. With `TRUSTY_EMBEDDER=python` they stay errors (#9970).
- On Apple Silicon, a network failure or timeout during the first python venv build (the ~3 GB torch install, the pinned uv download, or the first download of the embedding model) no longer ends the python bootstrap. The background loop retries it on the existing 2, 5, 10 and 30 minute backoff and switches to python on the first good build; while it waits, `embedder_bootstrap` and `meta.embedder.bootstrap` read `retrying` and the note names the error. Low disk space, `ENOSPC`, `TRUSTY_UV_FETCH=0` with no uv and a missing launcher still end it as `failed` (#9971).
- `rehydrate_dedupes_concurrent_callers_onto_one_scan` counts rehydrate scans through a `cfg(test)` per-indexer counter instead of asserting on elapsed time (test-only; no runtime change)

### Changed

- The `DELETE /indexes/{id}` regression tests (#4123, #6363, #6380, #8167, #8438, #8664) call the `delete_index_report` core instead of the test-only axum router, with the same assertions on status, body, registry and disk (#9535).
- Test-only: removed the HTTP halves of the socket stream tests, the HTTP-wire contributed-graph 503 test, and the `tests_3304` same-origin guard suite for the test-only axum router. The socket stream tests, `an_unmerged_contribution_is_refused_identically_and_stays_unqueryable`, and the shared guard tests in trusty-common and trusty-agents keep that coverage (#9535).
- The socket parity tests share one `http_body`, `http_refusal` and `params` in `service::rpc::test_support`, and the `search.logs.tail` parity tests decode `n` with the socket's own `LogsTail::into_report_params` instead of an HTTP-only decode (#9535).

### Removed

- The public HTTP items the deleted test router left without a caller: the `/ui` handlers (`ui_index_handler`, `ui_asset_handler`) and the `include_dir!` embed of `ui-dist/`, `chat_handler`, `list_chat_providers`, `registry_orphans_handler`, `metrics_handler`, `request_metrics_middleware`, `apply_limiter`, `apply_query_timeout`, and the `typeahead_handler_for_tests` / `TypeaheadParamsForTests` re-export. The socket methods are unchanged; each still serves the core these wrapped (#9535).
- The `include_dir` dependency, the `tower` dev-dependency, and trusty-search's request for trusty-common's `axum-server` feature. The Prometheus recorder (`install_recorder`, `MetricsState`) and `metrics-exporter-prometheus` stay: `start` still installs the recorder (#9535).
- The test-only axum router (`service::server::build_router`, `build_router_with_self_origins`, `build_router_on`) and the handlers only it called: `upgrade_handler` (it wrapped no core and has no socket method; use `trusty-search upgrade`), the two SSE handlers (`status_stream_handler`, `reindex_stream_handler` and its heartbeat constants), `get_config_handler`, `patch_config_handler`, `search_similar_handler`, `graph_stats_handler`, `warm_start_handler`, `warm_status_handler` and `add_index_roots_handler`. The socket serves each `*_report` core they wrapped (#9535).
- The unused `tower-http` dependency (#9535).
- The crate's UI pipeline: `build.rs`, the committed `ui-dist/` bundle, and the Makefile's `build-ui`, `sync-ui`, `release-prep` and `ui` targets. The published tarball no longer carries either file; the search dashboard is built, served and published by trusty-console (#9535).
- `SearchAppState::daemon_port`, `SearchAppState::openrouter_enabled` and `SearchAppState::with_daemon_port`, which had no reader once the `/ui` handlers were deleted. `with_openrouter_api_key` still sets the key that chat-provider detection reads (#9535).

### Security

- The `zip` crate that reads `.docx`, `.pptx` and `.xlsx` files and chat-attachment spreadsheets moves from 2.4.2 to 9.0.4, clearing RUSTSEC-2026-0367, RUSTSEC-2026-0368 and RUSTSEC-2026-0369 for this dependency. trusty-search never called the affected `extract()` API; extraction behaviour and the zip-bomb size caps are unchanged (#10019).
- A zip entry whose size header understates its real content is now refused by zip 9 itself, before the spreadsheet guard's own byte cap is reached. The file is still skipped; only the logged reason changes (#10019).

## [0.60.0] — 2026-10-10

### Breaking

- `trusty-search start` no longer accepts `--port` or `--no-http`. Both were ignored since the socket-only daemon (#9214); clap now rejects either as an unknown argument and exits 2. A launchd or systemd unit that still passes one fails to start: run `trusty-search service install` to regenerate a launchd unit, or delete the flag from a systemd `ExecStart=` line (#9536).
- `TRUSTY_SEARCH_NO_HTTP` is no longer read, and the deprecation warnings for all three inputs are gone (#9536).

### Added

- `project-map.toml`, the canonical project-to-index map, next to `indexes.toml` (refs [#9169](https://github.com/bobmatnyc/trusty-tools/issues/9169)). The first boot with no map pins each project to the index `search.project.resolve` returns today and parks nothing; `indexes.toml` and `projects.json` are not changed. After that, `search.project.resolve` answers from the map and reports `pinned_by`.
  - A map that cannot be parsed, has a newer schema or cannot be read fails closed: `search.project.resolve` and `search.project.map` return an internal error naming the file and the remedy, and the file is never rewritten. A resolve by an exact index id still works.
  - New socket methods `search.project.map`, `search.project.park`, `search.project.unpark` and `search.project.pin`, and the CLI `trusty-search project map|park|unpark|pin|rebuild-map`. `rebuild-map` moves the old file to `project-map.toml.corrupt-<unix>` first.
  - Only a worktree, an orphaned root or a same-root sibling can be parked; a second main checkout is refused. A parked index keeps its corpus and its registration, is not loaded at boot, watched, reindexed or searched by `search.query.all`, and is listed by `search.indexes.list` with `parked: true`. Prune, the boot orphan heal, the boot relocation salvage, the boot same-root dedup and the runtime orphan reaper never touch it, and none of them changes a registration while the map cannot be read. A search or reindex naming it answers `-32009` with `data` `{parked, canonical_index_id, key}`; `canonical_index_id` is the project's live index under the map, never a parked or unregistered id.
  - Parking a pinned index drops its pin, and `search.project.park` lists the dropped pins in `unpinned`. Deleting an index drops its park row and pins, so an index created again at the same root is not parked; a delete while the map cannot be read is refused with `500 project_map_unreadable`.
  - Unpark clears the row, reloads the index and queues a reindex. A new index for a project with no pin gets a `create` pin.

## [0.59.0] — 2026-10-10

### Breaking

- The daemon binds no TCP listener: `:7878` is gone and it serves only its Unix socket (#9214, ADR-0032). It writes no `daemon.port` or `http_addr` file, removes the ones an older build left, clears the default instance's shared discovery entry (an entry it cannot remove is logged as a warning naming its path, and the daemon keeps serving), and `search.health` reports `transport.http_addr: null`. Socket-only is the only behaviour.
- `start --port`, `start --no-http` and `TRUSTY_SEARCH_NO_HTTP` are accepted for this release and ignored, each with a warning on stderr; a later release rejects them. Remove them from launchd units and scripts.
- Affected outside this workspace: claude-mpm. Its setup health check, which probes the daemon over HTTP on `:7878`, now finds nothing there and must call `search.health` on the socket. Its launchd plist rewrite that adds `--port` still starts the daemon, with the warning above, until the flag is rejected.
- The public library API loses `service::DEFAULT_PORT`, `HttpListener`, `run_daemon_with`, `http_addr_path`, `write_http_addr_file`, `DaemonHandle` and `DaemonError::NoFreePort`. `run_daemon` now takes `(state, rpc_socket: Option<PathBuf>)`. The axum router (`service::server::build_router*`) compiles only under `cfg(test)` until it is deleted.
- `trusty-search serve` speaks MCP over stdio only. `--with-http`, `--http <addr>` and `--port` exit 1 naming #9542 and bind nothing; the MCP HTTP/SSE listener and its `~/.trusty-search/mcp_http_addr` file are gone (ADR-0032). There is no MCP over HTTP: trusty-console has no MCP endpoint. Use stdio (`trusty-search serve`) or the daemon's Unix socket.

### Added

- `search.health` and `GET /health` now carry `chat_available: bool`, true only when a chat provider (local Ollama / LM Studio, or an OpenRouter key) exists, so the console can hide a chat that would answer 503; it is false when no provider exists or resolution does not finish within 2 s ([#9030](https://github.com/bobmatnyc/trusty-tools/issues/9030))
- Search can now measure the BM25 lane alone (#9258). Two new optional request fields on the socket's `search.query` and `search.query.all` and on the MCP search tools: `ripgrep_fallback: false` stops the content-scan lanes (grep fallback and exact-match injection) from adding rows, so no hit is labelled `fallback:ripgrep`; `lexical_limit` sets each lexical lane's candidate depth (1..=10000, default `top_k × 4`). An out-of-range limit is refused with `invalid_lexical_limit` (JSON-RPC `-32602`) instead of being clamped.
- `~/.trusty-search/config.toml` accepts a `[search]` section with the same two keys as daemon defaults; a per-query value wins. A config without `[search]` behaves as before. A bad `[search]` value (wrong type, negative, `0`, above 10000, or a file that declares `[search]` but is not valid TOML) stops `trusty-search start` with an error naming the key; it never falls back to defaults. `service::load_user_config` now returns `Result<LoadedUserConfig, UserConfigError>` for this.

### Fixed

- `GET /health` and `search.health` no longer decide the chat provider: a poll made at boot, before a local model server is up, used to lock `search.chat` into a 503 (or into OpenRouter over local) until restart; health now reads the provider cell when filled and otherwise probes without writing it ([#9030](https://github.com/bobmatnyc/trusty-tools/issues/9030))

### Changed

- Auto-discovery runs on every start again, over the socket; it was withheld from a `--no-http` daemon (#9214).
- `trusty-search port` exits 1 naming the socket for every current daemon and no longer reads an old `http_addr` file; `dashboard` and `monitor web` fail naming the socket and trusty-console, which serves the search dashboard (#9214).
- `trusty-search doctor` warns when the running daemon still binds HTTP, which means an older build is running and needs a restart (#9214).
- `trusty-search service install` drops `TRUSTY_SEARCH_NO_HTTP` from the regenerated unit, and the unit carries no `--port` or `--no-http` (#9214).

## [0.58.0] — 2026-10-10

### Breaking

- `trusty_search::service::run_daemon_with` takes a third argument, `rpc_socket: Option<PathBuf>`, the socket to bind in place of `service::socket::socket_path()` (#9214). Pass `None` for the previous behaviour.
- Removed the unused public `trusty_search::service::client::SearchClient` HTTP client (#9214). Use `trusty_search::service::daemon_client::DaemonClient`, which speaks the daemon socket.

### Added

- `trusty-search start --socket <PATH>` binds the daemon's RPC socket at exactly that path (#9214). The path must be absolute; a relative one is refused before the daemon starts. Without the flag the daemon binds `<TRUSTY_DATA_DIR>/trusty-search.sock`, or the shared default socket, as before. The HTTP listener is unchanged.
- `start --socket` creates a missing parent directory at `0700` and never changes the mode of an existing one other than the data directory: such a parent not already at `0700` is refused, because clients refuse a socket outside a `0700` directory. The refusal names the remedy: `chmod 700 <dir>`, or a `--socket` path whose directory does not exist yet (#9214).

### Fixed

- `migrate-redb` reports a redb error reading the migrated corpus's `_meta` schema version and stops before it replaces the original. It used to read that error as schema version 0 and install the corpus anyway. trusty-search now builds against redb 4.3.0; its other redb table scans and lookups already propagated their errors and are unchanged (#8254).
- `get_call_chain` and other entry-point lookups now resolve `<path>::<method>` to a method defined inside an `impl Type` or `impl Trait for Type` block. The path suffix is matched against the defining file, so `src/a.rs::m` finds `src/a.rs::Foo::m` instead of answering "entry point not found".
- A command that auto-starts the daemon (`query`, `list` and the others that wait for it) now starts it on the socket the command polls (#9214). With `TRUSTY_SEARCH_SOCKET` naming a non-default path and no daemon running, the spawned daemon bound the data-dir socket instead, and the command waited 60 s and failed with "did not become ready within 60s on socket <path>".
- `index-file` (HTTP `POST /indexes/{id}/index-file` and the socket method `search.index.file.put`) now stores an absolute path under the index root by its root-relative key, the key the watcher and reindex use. Re-adding a file by its absolute path replaces its chunks instead of adding a second copy, and a `path_prefix` search finds them. An absolute path outside the root answers `400 index_file_path_outside_root`; a relative path is unchanged ([#9510](https://github.com/bobmatnyc/trusty-tools/issues/9510))
- An absolute `index-file` re-add, including one refused with `403 index_file_excluded`, also purges the chunks and content hash an earlier `index-file` stored under the verbatim absolute path, so that copy stops answering searches. A failed purge answers `500 index_file_failed` and nothing is written ([#9510](https://github.com/bobmatnyc/trusty-tools/issues/9510))
- The test-only commit-phase panic hook in the corpus rehydrate is now armed per indexer, so `warm_corpus_rehydrates_an_evicted_index` no longer fails when the rehydrate panic tests run in the same test process (#9513). Release builds are unchanged.
- The #767 denylist tests build their denylisted fixture explicitly under `/tmp`, so they no longer fail on a host whose `TMPDIR` is outside the sensitive-path denylist (EVO, `/var/tmp`). The denylist itself is unchanged. (#9527)

### Changed

- The daemon resolves its own socket through trusty-common's `search_rpc::search_socket_under`, the rule every client applies, so a client that exports the daemon's `TRUSTY_DATA_DIR` dials the same socket. The daemon's socket path is unchanged (#9214).
- `query`, `doctor`, `monitor status` and `monitor indexes`, and the daemon's auto-discovery now reach the daemon over its Unix socket only (#9214). With no daemon answering they fail with an error naming the socket, never a guessed `127.0.0.1:7878`.
- `doctor` reports the HTTP listener the daemon says it bound (or "socket-only") in place of a TCP probe of the port file's port.

## [0.57.3] — 2026-10-09

### Fixed

- A staged reindex that leaves the HNSW graph due for compaction now starts the background rebuild when it ends, so the graph is rebuilt once writes stop even with `TRUSTY_HNSW_DEMOTE_COOLDOWN_SECS=off` or `TRUSTY_HNSW_REVIEW_IDLE=off`. Before, nothing rebuilt it until a later write ([#9478](https://github.com/bobmatnyc/trusty-tools/issues/9478))

## [0.57.2] — 2026-10-09

### Fixed

- Heavy remove churn no longer strands surviving vectors where an unfiltered semantic search cannot reach them. The vector store now counts removals and replacements on every write path, keeps the count in the HNSW key sidecar, and rebuilds the graph at its current precision once churn reaches 10% of the live vectors; the rebuild runs at the idle write-cooldown persist, or in the background once writes stop after an incremental persist, never during a staged reindex ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- M005 now rebuilds the HNSW graph after it drops orphaned vectors, before it saves the snapshot ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- A snapshot written before this release is rebuilt once in the background when the daemon loads it, then stamped so later loads skip it. Rebuilds run one at a time across the daemon. A failed rebuild leaves the old graph serving and the churn count and stamp unchanged, so the next persist or load retries ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- A rebuild does not hold up index writes or searches. Writes wait only while the vectors are copied out and while the new graph is swapped in, not while it is built. A write during the build cancels the swap; the live graph keeps serving. A persist-triggered rebuild, inline or in the background, starts only after writes have been quiet for as long as the last rebuild took (at least 1 s). An incremental persist runs moments after a write, so when it finds writes still arriving it leaves one background task per index that rebuilds once they stop; this works with `TRUSTY_HNSW_DEMOTE_COOLDOWN_SECS=off` or `TRUSTY_HNSW_REVIEW_IDLE=off`, and the next save writes the rebuilt graph to disk. A cancelled rebuild, including a load-time one, runs again at the next idle persist, or once writes stop after the next incremental persist. The idle write-cooldown persist runs without holding the index lock ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- Repeated rebuilds of a growing index no longer raise the daemon's memory by about one vector copy each time; the copy is made in fixed 16 MiB pieces ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- The stamp records which HNSW file it describes, so a crash between writing the key sidecar and the HNSW file leaves the old graph to be rebuilt on the next load. A copied index is rebuilt once more ([#9450](https://github.com/bobmatnyc/trusty-tools/issues/9450))
- A normal stop (`trusty-search stop`, SIGTERM, admin stop) now closes every redb corpus before the daemon exits, so the next start no longer repairs each one and a read-only open of a stopped daemon's corpus succeeds instead of failing with `RepairAborted` (#9459).
- `search.project.resolve` keeps reading `reindexed_unix` after a graceful restart; it fell back to the corpus mtime because the read-only stamp read failed (#9477).
- The close waits at most 3 s. A corpus still held at that deadline is named in a `warn` log line and repaired on the next open, as before.
- An index whose reindex, relocate or embed pass is still running at the stop keeps its corpus attached, is named in the same `warn` line, and is repaired on the next open. Taking that corpus would let the reindex write its HEAD marker with its last batches unsaved.
- A boot or cold-load reconcile that is still running when the close takes a corpus now fails its file writes and deletes instead of answering success, so it does not record the new HEAD SHA and the next start retries the delta.
- A plain directory on its own filesystem (for example a tmpfs `/tmp`) is now
  classified as having no git repository. git reports
  `not a git repository (or any parent up to mount point <dir>)` when its
  discovery stops at a mount boundary, and the work-tree probe only recognised
  the `(or any of the parent directories)` wording, so the reconcile mtime
  path treated such roots as `Unknown` (#9475).

## [0.57.1] — 2026-10-08

### Fixed

- M005 no longer strips the vectors from chunks whose text duplicates another chunk's. Each copy keeps a vector of its own, the orphan sweep no longer deletes a vector it just re-pointed, and the reported `unembedded` count is read from the vector store, so it matches the real gap the embed backfill closes ([#9447](https://github.com/bobmatnyc/trusty-tools/issues/9447))
- `trusty-search migrate-redb` no longer replaces a live redb 4.x corpus with the stale 2.x snapshot in `<path>.v2-incompatible`. A second run after an in-place migration, or a run after the auto-recovery once the daemon has reindexed into the new corpus, deleted the live `index.redb` with no backup and installed the old snapshot. A 4.x corpus that holds any data now reports "nothing to migrate" and is left byte-identical. Only the empty corpus the auto-recovery creates is still filled from the backup (#9453).
- `migrate-redb` now refuses with an error when it cannot read the target's format, for example while a running daemon holds the file, or when the file is corrupt; a corrupt target is no longer treated as a redb 2.x file. A 4.x corpus that a stopped daemon left without a clean close is repaired in place, as the daemon's own open does, and then handled like any other 4.x corpus. Before, an unreadable target was treated as replaceable (#9453).

### Changed

- `trusty-search index`, `reindex`, `index-status`, `index remove`, `index relocate`, `add`'s per-file write and `init`/`discover` registration now reach the daemon over its Unix socket instead of HTTP, so they work against a `--no-http` daemon (#9214). There is no HTTP fallback; with no daemon answering they exit 1 with an error naming the socket. The reindex progress bar reads the socket's progress stream.
- `index`, `reindex` and the doctor repair now exit 1 when the progress stream ends, or breaks, before its `complete` event, naming why (#9214).
- `index-status` with no id, and `index relocate` with no `-i`, now exit 1 naming any index whose status could not be read, instead of skipping it and reporting "no index registered" or picking another index (#9214).
- Registering an index (`index`, `init`, `discover`) reports "daemon not reachable" only when nothing serves the socket; a daemon that answers and breaks the exchange is now an error carrying that failure (#9214).
- `index remove <PATH>` exits 1 without touching the allowlist or config when the daemon's index list carries no `indexes` array, a non-string id, a `parked` member that is not an array, or a parked row without `id` or `root_path`, instead of reading it as "not registered" and clearing PATH's rows as stale (#9214).
- `index remove` pins its delete to the root it resolved and showed the operator (`expected_root_path`); when the index was relocated in between, the daemon refuses and the command exits 1 with the allowlist and config untouched (#9214).
- `index --force`'s post-reindex check reports "could not verify" when it cannot read the index's status or run its sanity query, instead of "unhealthy index: 0 chunks" (#9214).
- `index-status <id>` reports "not found" only for the daemon's not-found refusal; an unreachable socket or any other refusal keeps its own message (#9214).

## [0.57.0] — 2026-10-07

### Added

- An index can cover more than one root directory (#7434). `POST /indexes` (and `search.index.create`) takes an optional `roots` list of additional absolute directories; `POST /indexes/:id/roots` (socket `search.index.roots.add`, MCP tool `add_root`) appends roots to a live index, persists them in `indexes.toml`, starts their file watches and queues a background reindex. Each root passes the same gates as `root_path` (denylist, allowlist, the #2336 exact-collision and #4289 overlap guards against every root of every other index), and a root that nests with one of the index's own roots is refused `409 index_root_overlap`. An add is refused `409 reindex_already_running` while a reindex runs, and `roots` on an already-registered id that names a root the index does not hold answers `409 roots_not_applied` instead of being dropped. `GET /indexes/:id/status` reports the full `roots` list (primary first), `missing_index_roots` (additional roots absent at the last walk) and `watcher.roots`, each root's own watch state (`watching` / `degraded` / `failed`). Files under an additional root are stored as `@root<n>/<path>`; the reindex walk, prune, search post-filter, grep, `remove-file` (absolute paths map to the `@root<n>/` key and its hash), project resolution, the per-root file watchers and the dropped-event rescan all honour every root. A pushed `index-file` path of the form `@root<n>/…` is admitted at its own root, so the additional root's ignore rules apply. The reindex prune and the dropped-event rescan both keep the chunks of an additional root that is absent at walk time instead of deleting them. A rescan from a watch spawned before a root was added keys files through the live root table. If `indexes.toml` cannot be read, an add answers `500 roots_not_persisted` and changes nothing. Single-root indexes are unchanged.
- `search.file.get` socket method: send `{"index_id", "path", "diff"?}` and get one indexed file's `content`, plus its diff against `HEAD` when `diff` is `"head"` (default `"none"`). The file must be one the index's walker admits under its root. A missing file, an excluded file, a path outside the root and a symlink that escapes it all answer the same `file_not_found` error; a `..` segment is refused as invalid params; a sops-encrypted file is refused with `reason: "sops_encrypted"`. Content is capped at 1 MiB and the diff at 256 KiB, each reported by `content_truncated` / `diff.truncated`. Each git run has a 10 s deadline; when git fails or times out, the content is still returned and `diff.status` is `"error"` with `git_failed`, `git_timed_out` or `git_unavailable`, never an empty diff. An index held for an unparsable exclude glob answers one non-retryable 503 (`reason: "index_held"`, `retryable: false`, socket code `-32012`) for every path, admitted, excluded or missing. At most 8 calls run at once; a ninth is refused immediately with the retryable 503 `server_busy` body (socket code `-32002`). Socket-only, in the free lane (#9029).
- `search.health` over the socket and `GET /health` now report the transport the daemon serves, as `transport: {socket_path, http_addr}`: the Unix socket path and the HTTP address the daemon actually bound. A field is `null` when that listener is not bound, never a guessed default. The field is additive; no existing key changes (#9030).
- `trusty-search start --no-http` (or `TRUSTY_SEARCH_NO_HTTP=1`) runs the daemon on its Unix RPC socket alone (#9214, ADR-0032). It binds no TCP port, writes no `daemon.port` or `http_addr` file and removes any an earlier run left, registers no address in the shared discovery registry, and `search.health` reports `transport.http_addr: null`. The background tickers still run, `trusty-search stop` still finds the daemon through its lockfile pid, and auto-discovery is skipped, with a log line naming `--no-http`, because it registers projects over HTTP. The HTTP-only routes (`/ui`, `/upgrade`, `/metrics`, `/api/chat/providers`) are unavailable in this mode. Without the flag nothing changes: HTTP binds, a failed bind is still fatal, and the discovery files are written.
- `GET /indexes/:id/status` (and the MCP `index_status` tool) and every search response's `meta` block now report BM25 corpus-cap truncation: `bm25_truncated`, `bm25_docs_dropped` (resident chunks absent from the lexical lane) and `bm25_corpus_cap`. The chunk cap exceeds the BM25 cap at the top of every memory tier, so a large index could hold chunks that only the vector lane can find, with no field saying so. This is separate from `bm25_lane_degraded`, which means the lane has not converged yet. When an evicted index's durable chunk count cannot be read, the three fields are `null` and `bm25_truncation_unavailable_reason` is `"corpus_count_unreadable"` (#9235).

### Fixed

- The embedder-fallback concurrency test now drives both supervisor crash-restart cycles itself and decides by spawn count, instead of polling for give-up under a 45 s ceiling. A first spawn whose startup probe timed out on a loaded host left the old mock unable to reach the supervisor, and the test timed out (#3569).
- A reindex prune whose redb delete is refused now keeps the deleted file's chunks, entity list and content hash in every store so the next reindex retries it, counts it in the `complete` event's `errors`, and leaves `indexed_head_sha` and `last_indexed_at` unstamped; it used to drop the file from memory only, and its rows came back at the next boot (#9212).
- A full-reindex batch whose pre-commit delete of a changed file is refused now keeps that file's old chunks in memory and redb, skips its new chunks, withholds its content hash and counts the failure in `errors`; the old chunks used to leave memory only and the new ones committed beside the surviving rows (#9212).
- Boot reconcile no longer stamps the HEAD SHA when any file in its delta fails. A partial failure used to stamp anyway, so a refused delete was never retried; the next boot now recomputes the delta and retries it (#9212).
- `CodeIndexer::remove_file` now fails closed: a refused redb delete is an error with the file's chunks left in memory, instead of `Ok` with the chunks gone from memory and still in redb (#9212).
- `search.project.resolve` now sees incremental updates: a committed `index-file` write (including a tombstone that removes rows, or a refused excluded path whose old chunks it purges), a `remove-file` delete (HTTP, socket or MCP), a watcher write or delete (including an edit whose new content lands no chunks), a watcher rescan batch or sweep, and a boot-reconcile file update or delete each stamp the corpus's `reindexed_unix`, as a full reindex already did. A refused, failed or no-op write does not stamp, nor does a write whose redb step failed and was only logged; a failed stamp write is logged and keeps the previous stamp (#9230).
- A delete whose redb step fails is now an error, with the file's chunks left in place, instead of a logged warning that dropped them from memory only. `remove-file` answers `500 remove_file_failed` (socket: internal error) and an excluded pushed `index-file` answers `500 index_file_failed`. Boot reconcile counts the file as failed, the rescan counts it in `files_failed` and retries the pass, and the watcher keeps tracking the file so its next event retries (#9230).
- A full-reindex batch whose redb corpus write failed is now reported as a failed batch, and its files' content hashes are withheld so the next reindex retries them; it used to count as indexed (#9230).
- `trusty-search start` under another HOME (a sandbox) without `--data-dir` no longer signals the live `com.trusty.search` daemon. The orphan reaper resolves a candidate's default data dir from the candidate's own `HOME`, not the reaper's, and spares a candidate whose `HOME` cannot be read (#9232).
- The reaper re-proves each orphan from a fresh process scan before SIGTERM and again before SIGKILL: same pid, same start time, still on this data dir. A reused or changed pid is not signalled and the reason is logged (#9232).
- `trusty-search service restart` applies the same per-candidate `HOME` resolution when it picks the daemons to terminate (#9232).
- Tests that read the data dir now run under `#[serial_test::parallel]`, so they never overlap a test that points `TRUSTY_DATA_DIR` at a scratch or invalid path. Two `create_index` tests intermittently answered `500` under a shared-process `cargo test`; a non-`200` there now prints the response body (#9233).
- `remove-file` (HTTP, socket `search.index.file.remove`, MCP `remove_file`) now accepts an absolute path inside the index root. The daemon maps it to the stored index-relative key by text against the root, so the absolute paths search returns remove the same chunks as their relative form, and an in-root symlink removes its own chunks, not its target's. An absolute path outside the root, the root itself, and a relative or absolute path that is empty, `.`, or climbs out with `..` answer `400 remove_file_path_outside_root`, whose message names both accepted forms; before, each answered `200 removed_chunks: 0` and removed nothing (#9236).
- A file removed with `remove-file` is indexed again by the next reindex. Before, its content hash stayed cached, so the reindex skipped the unchanged file and its chunks never came back (#9236).
- Stopping or dropping a file watcher no longer waits on fseventsd indefinitely. The OS watcher is now dropped on its own thread, and the stop waits at most 5 s for it. A teardown that outlasts the limit logs one warning naming the index and the limit, and its thread is left to finish on its own, so each stuck teardown leaks at most one thread. Index removal, the residency and idle sweeps, and daemon shutdown all stop watchers this way. Before, a silent `FSEventStreamStop` held the stop forever; one test hung for 28 minutes this way (#9315).
- Starting a file watcher no longer waits on fseventsd indefinitely. The start runs on its own thread, and the caller waits at most 5 s for it on tokio's blocking pool, so no runtime worker waits with it. A start that outlasts the limit logs one warning naming the root, returns an error, and the index keeps serving without a watcher: `GET /indexes/:id/status` reports `watcher.active: false`. When the late start finally returns, its watcher is shut down on that thread. A root is marked in flight from the moment its start thread is spawned until that thread ends, and any other start for the root fails at once without spawning, so a root never has more than one start thread. Before, a silent `FSEventStreamStart` held the caller forever; a lib test stalled at 0 CPU this way (#9339).
- A search with `exclude_archived` no longer returns a short or empty page when archived, deprecated or legacy chunks rank inside its `top_k`. The archive filter now runs while the page is filled, so matching non-archived chunks deeper in the candidate set take the freed slots; `meta.dropped.archived` counts the rows skipped while a slot was open. When only archived chunks match, the page stays empty and `archived` counts every row withheld. Kept chunks still carry the archive down-rank and `archive_reason` (#9404).
- A `Code`-mode search (a `BugDebt` query such as one containing "error") no longer returns an empty page when its `top_k` best candidates are all docstring chunks. The docstring filter now runs while the page is filled, so matching code deeper in the candidate set takes the freed slots; `meta.dropped.docstring_filtered` counts the docstrings skipped while a slot was open. When every candidate is a docstring, the docstrings are returned instead of `results: []`, and `docstring_filtered` reads `0` (#9404).
- A search with a file-type filter (`Code`, `Text` or `Data` mode, other than a short natural-language query in `Code` mode) no longer returns a short or empty page when files outside the mode rank inside its `top_k`. The filter now runs while the page is filled, so matching files deeper in the candidate set take the freed slots; `meta.dropped.mode_filtered` counts the rows skipped while a slot was open. When only excluded files match, the page stays empty and `mode_filtered` counts every row withheld (#9404).
- The vector lane no longer misses the true nearest neighbour on large indexes. The HNSW search beam now grows with index size: 64 up to 50K vectors, 256 up to 250K, 512 above. Searches on an index above 50K vectors ask usearch for at least that many candidates and keep the requested top-k, so an index built in the running daemon gets the same beam as a reloaded one. Existing indexes pick up the change on their next load, with no reindex. On a 150K-vector test corpus, recall@10 rose from 0.978 to 0.999 and no self-query missed rank 1 (#9414).

### Performance

- The memory guard's RSS sample on Linux now refreshes only the sampled pid, and only its memory. It used to load every host process's cmd, environ, exe, cwd and root first, on every memory-pressure tick (every 30 s by default). The reported RSS value is unchanged (#9371).

### Changed

- `RescanStats` is now `#[non_exhaustive]`, so a later counter is not a breaking change. Code outside the crate can no longer build it with a struct literal; start from `RescanStats::default()` (#9212).
- `trusty-search status`, `health`, `list`, `remove`, `watch`, and the daemon auto-start guard now reach the daemon over its Unix socket instead of HTTP (#9214). Output and exit codes are unchanged; `status` prints the daemon's HTTP URL when it binds one, else its socket path.
- The CLI no longer falls back to `http://127.0.0.1:7878` when the daemon published no address. Subcommands still on HTTP start the daemon over its socket, then fail with an error naming the missing `http_addr` and `daemon.port` files, for example against a `--no-http` daemon (#9214). A `daemon.port` file left by a daemon that crashed or was killed, naming a port nothing answers on, gets the same error instead of a dead URL.
- `trusty-search config get|set`, `cleanup`, `convert` and the index phase of `migrate` now reach the daemon over its Unix socket instead of HTTP, so they work against a `--no-http` daemon (#9214). `config` and `cleanup` do not start the daemon; with none running they exit 1 with an error naming the socket. `convert` and `migrate` still start it.
- `cleanup` deletes nothing and exits 1 when the daemon's index list has no readable `indexes` array or any index's status read fails or is refused (#9214). It used to read an unparseable list as "no indexes", and to delete the empty indexes whose status did answer while skipping the ones whose read failed.
- `config get` prints "not reported by the daemon" for a limit missing from the daemon's reply, instead of "unlimited" (#9214).
- `convert all` and the index phase of `migrate` now exit 1 when any project failed to convert, after printing the full table, and their summary line no longer leads with a success mark then (#9214). Both used to exit 0 even when every conversion failed. `migrate` still runs its MCP-settings phase first.
- `trusty-search port` asks the daemon over its socket which HTTP address it bound, instead of reading `http_addr` or `daemon.port`. Against a socket-only (`--no-http`) daemon it exits 1 with `no HTTP listener (socket-only daemon at <socket>)`; it reports "no daemon running" only when nothing answers on the socket, so a stale port file is never printed as the port. It never starts a daemon (#9214).
- `trusty-search dashboard` and `monitor web` open the address the daemon reports. Against a socket-only daemon they exit non-zero naming the socket and asking for a restart without `--no-http`, and open no browser; they never fall back to a discovery file or port 7878 (#9214).

### Removed

- `CodeIndexer::remove_chunk` is removed. It deleted from redb warn-only and rebuilt the whole symbol graph per call, and nothing outside the tests called it; the watcher already removes chunk ids through a fail-closed path (#9212).

## [0.56.0] — 2026-10-05

### Added

- The MCP read tools that take one index (`search`, `search_lexical`, `search_semantic`, `search_kg`, `search_all`, `grep`, `typeahead`, `index_status`, `list_chunks`, `get_call_chain`) accept an optional `project`: a project name, `owner/repo`, or path, resolved by the daemon's `search.project.resolve`. An explicit `index_id` still wins; `project` outranks the session pin. A miss returns `PROJECT_UNRESOLVED` (JSON-RPC `-32014` in the bare form) with the daemon's candidates. `index_id` is no longer listed as required on `list_chunks` and `get_call_chain`, so a schema-checking client can send `project` alone; a call with neither still errors as before (#9168).
- A tool outside that list (`delete_index`, `index_file`, `remove_file`, `reindex`, `create_index`, `chat`, and the rest) refuses a `project` argument with invalid params ("project is not accepted on <tool>; pass index_id") and sends nothing to the daemon. It no longer ignores `project` and acts on the session's pinned index (#9168).

### Changed

- `trusty-search serve` (the MCP bridge, stdio and `--with-http`) now reaches the daemon only through its Unix socket, never over `http://127.0.0.1:7878`. Every MCP tool calls its `search.*` socket method; tool names, input schemas and result shapes are unchanged. Stdio `serve` auto-starts the daemon and waits for the socket, not the HTTP address (#9168).
- Index-unavailable errors keep their structured fields (`index_id`, `retryable`, `restore_via`, `reason`, `transient`, `stages`, plus `error_code` and `http_status: 503`) from the socket refusal's `data`. MCP error text names the daemon socket instead of a URL (#9168).
- `search_health` reports the answering daemon as `daemon.socket` (was `daemon.base_url`). A daemon that answers badly reports `daemon.rpc_code` and `daemon.error` (were `http_status` and `body`) (#9168).
- `McpServer::new` takes a `DaemonClient`; `McpServer::with_client` and `McpServer::base_url` are removed, and `McpServer::daemon` returns the client (#9168).
- The bridge's client-side time limits follow the daemon's own. Index create/delete/reindex, `index_file`, `remove_file` and `chat` have no client-side limit, as over HTTP, because the daemon puts no deadline on them. Every other call is bounded by the daemon's query deadline (`TRUSTY_QUERY_TIMEOUT_SECS`) plus 30 s of admission headroom, never below 60 s, so a deadline set above 60 s is honoured. Startup pin confirmation keeps its 5 s limit (#9168).

## [0.55.0] — 2026-10-05

### Added

- Serve-only indexes. Set `serve_only = true` on an index's `indexes.toml` entry and restart the daemon: every reindex of that index is refused with `403 index_serve_only` (socket `CODE_FORBIDDEN`), naming the index, why, and how to lift it. HTTP, the socket, the MCP `reindex` tool and `trusty-search index --force` / `reindex` all get that answer, and nothing is queued. The daemon also starts no file watcher for it, skips it in the boot reconcile, and queues no boot deferred-embed or vector-gap backfill for it. Search is unaffected. A `POST /indexes` over an already-registered id, live or cold, keeps the mark. Indexes without the mark reindex as before (#8883).
- `IndexHandle::serve_only`, `PersistedIndex::serve_only` and `ReindexClaimError::ServeOnly` are new public items (#8883).
- `search.project.resolve` socket method: send `{"project": …}` with a project name or index id, an `owner/repo`, or an absolute path, and get back the one live index for that project (`index_id`, `root_path`, `repo_identity`, `kind`, `resident`, `reindexed_unix`, `corpus_modified_unix`, `matched_by`). An exact index id, or the index whose root holds the path, is returned itself unless it is a worktree or an orphaned root. Otherwise the main checkout wins, then the most recently indexed one; a worktree root never wins. "Most recently indexed" is a `reindexed_unix` stamp each committed reindex writes into the corpus; loading or opening an index never writes it. A stamped index beats an unstamped one, and an index not reindexed since this release falls back to its corpus file mtime. A subdirectory index (a root with no `.git` of its own) is grouped by its root, not its repo; when the repo has no main checkout, a single subdirectory index wins over its worktree, orphaned or `/Volumes` indexes, and several are ambiguous. Every other index of the group is listed in `duplicates`. A miss answers an error whose `data` carries `error` (`project_not_found`, `project_ambiguous` or `no_live_index`) and the nearest `candidates`. A resolve reads disk only for the matched group and the five nearest candidates, and never reads a `/Volumes` root, which reports `kind: "indeterminate"`. Socket-only, in the free lane (#9169).

### Fixed

- `index_file` (HTTP, socket, MCP and boot reconcile) now replaces a file's earlier chunks. Before, an edit that shifted lines or renamed a symbol left the old chunks searchable beside the new ones in the corpus, BM25, HNSW and the symbol graph (#8959).
- `index_file` and `remove_file` no longer rebuild the whole symbol graph on every call. They mark the graph stale, and the daemon rebuilds it once per burst of writes: after 2 s without a write, or after 60 s of continuous writes. On a 315K-chunk index one `remove_file` took over 60 s and allocated about 1.2 GB for that rebuild (#8959, #9179).
- A restart, park or crash before a deferred symbol-graph rebuild ran no longer boots the old persisted graph as current. Each write stores a stale mark in the index's corpus before it changes anything, and the next load schedules the rebuild (#8959).
- `index_file` now fails when the file's replaced chunks cannot be deleted from the durable corpus. Before, it answered success and a restart brought the old chunks back; a retry now removes them (#8959).
- A tombstone or sops-encrypted `index_file` write now fails when the file's chunks cannot be deleted from the durable corpus. Before, it answered success and a restart brought the old chunks back, for a sops file its plaintext; a retry now removes them (#8959).
- Concurrent `index_file` writes to the same path now end with only the last write's chunks on that path (#8959).
- `GET /indexes/:id/graph`, `call_chain` and `graph/neighbors` hold the index teardown guard while they flush pending graph writes, so a concurrent `DELETE` cannot remove the data directory during the rebuild (#8959).
- A file the watcher rescan or the git reconcile pass removes now stores the stale mark before its chunks leave. Before, a crash before that pass rebuilt the symbol graph booted the old graph, which still answered the removed file's symbols (#8959).

### Removed

- The `upgrade` MCP tool. Nothing in the workspace, the tm prompts and skills, or the docs called it. `trusty-search upgrade` and the daemon's `POST /upgrade` route are unchanged (#9169).

## [0.54.8] — 2026-10-05

### Breaking

- `service::daemon_client::DaemonCallError::Refused` gains a `data: Option<serde_json::Value>` field. Code that constructs the variant, or matches it without `..`, must add the field (#6285).
- trusty-search 0.54.7 ships a public-API break under the internal numbering
  policy (owner ruling 2026-09-26); recorded in `scripts/semver-accepted-breaks/trusty-search-0.54.7.txt` (Refs #8699).
- `core::classifier::QueryIntent` gains a `Keyword` variant. Code that matches the enum exhaustively must add an arm; giving it the `Unknown` arm keeps the previous behaviour (#9027).

### Added

- The `/ui` dashboard bundle (mirrored from trusty-console's search dashboard) gains search-box typeahead and a hit viewer with syntax highlighting.
- The daemon's Unix socket now serves `search.index.quantize`, the twin of `POST /indexes/{id}/quantize`, in the same bulk admission lane (#6285).
- `trusty-search quantize` reaches the daemon over its Unix socket instead of the loopback HTTP port. When no daemon answers the socket, the command fails and names the socket path; it never falls back to TCP (#6285).
- `service::daemon_client::DaemonClient`, the socket client the CLI and MCP bridge move onto, reports refusals with the daemon's own code: not found, conflict, invalid params, unavailable, and permanently unavailable (#6285).
- A 503 index-unavailable refusal on the daemon's Unix socket now carries its whole HTTP body (`index_id`, `retryable`, `restore_via`, `reason`, `transient`, `stages`) as the JSON-RPC error's `data`, so those fields survive the move off HTTP. Other refusals are unchanged (#6285).
- `service::daemon_client::DaemonCallError::data()` returns that detail from a refusal (#6285).
- `trusty-search service restart` (macOS) restarts the launchd-supervised daemon and verifies the result. It records the daemons serving the unit's data dir (`--data-dir` or `TRUSTY_DATA_DIR` in the installed plist, else the platform default), boots the unit out, terminates any of them that survived the bootout (a daemon detached from launchd, PPID 1), refuses to bootstrap while one is still alive, and then requires `/health` on the unit's own socket to report this binary's version with no old daemon left. Daemons on other data dirs are never signalled, and each signal goes only to a PID a fresh process scan still finds serving that data dir. A plist with no `ProgramArguments` (binary or malformed), or with a `--data-dir` that has no value, aborts the restart before anything is signalled instead of falling back to the platform default (#8686).
- The `index-file` response carries `chunks`, the number of chunks the write committed; a tombstone write also carries `removed: true`. The `index_file_failed` error body now carries `indexed: false`. Existing fields are unchanged (#8976).
- `CodeIndexer::index_file_outcome` returns an `IndexFileOutcome` (`Indexed`, `Empty`, `TooLarge`, `NoChunks`, `Removed`); `index_file` keeps its `Result<()>` signature (#8976).
- A `.json` file above 50 windows (10,000 lines) is not chunked; `index-file` answers `indexed: false` with `reason: too_large` (#8976).
- The `index_file` MCP tool description names `indexed: false`, its `reason` values, and the tombstone reply (#8976).
- `POST /search` applies one fan-out deadline (default 3000 ms; `TRUSTY_SEARCH_FANOUT_INDEX_DEADLINE_MS`, or `per_index_deadline_ms` in the request). The deadline starts when the per-index searches start, after the query embed and routing, and every index must answer by it. An index that misses it is skipped, and the response carries `deadline_indexes_skipped` (also as `rehydrating_indexes_skipped`), `deadline_skipped_index_ids` and `per_index_deadline_ms` (#9027).
- `POST /search` embeds the query once and passes the vector to every per-index search; it previously embedded once for routing, uncached, and again per index. A repeated query now costs no embedder call. The embed has its own timeout (default 1000 ms, `TRUSTY_SEARCH_FANOUT_EMBED_TIMEOUT_MS`); a slow or failed embed degrades every index to the lexical lane, and the response says so in `query_embed` and `embed_degraded` (#9027).
- `POST /search` returns `partial: true` when any index was skipped (cold, corpus failure, migration, deadline, or any other search error, counted in `errored_indexes_skipped`) or the query embed degraded (#9027).
- `POST /search` starts corpus rehydrates only for the indexes routing kept (#9027).
- `POST /warm` and `GET /warm/status` (socket: `search.warm.start`, `search.warm.status`) rehydrate every registered index in the background, with bounded concurrency (at most 16). A second start joins the running warm. An index is pinned against idle eviction and the residency cap from the moment it starts warming, for a window (default 30 min, at most 24 h, `TRUSTY_WARM_ALL_WINDOW_SECS`); a failed warm drops the pin, and a deleted index loses it. A `window_secs` above 24 h answers `400 invalid_warm_request` (socket: `invalid_params`). A start at or past the RSS ceiling (`TRUSTY_WARM_ALL_MAX_RSS_MB`, else the memory-pressure high-water mark) answers `503 warm_memory_ceiling`. With a ceiling but no RSS reading, a start answers `503 warm_rss_unreadable` and an index reached mid-run is skipped as failed, unpinned. With the ceiling disabled the warm runs and reports `ceiling_unenforced: true`. The orphan reaper drops a reaped index's pin. The status reports per-index state, totals, window expiry and RSS before and after (#9027).
- `QueryIntent::is_balanced()` reports whether an intent takes the balanced routing `Keyword` and `Unknown` share; the search pipeline now reads it at every site that treats the two alike (#9027).

### Fixed

- An index write-quarantined by a transient corpus open failure (`contention` or `open_timeout`) now recovers in the running daemon: the daemon re-attempts the open every 30 s, lifts the quarantine once the chunks read back, re-derives the stages, and re-runs a schema migration that had failed for lack of a corpus. The status text that promised the state "self-heals" is now accurate, and names the retry (#8085).
- The re-open holds the index's teardown guard and permit, so a `DELETE` waits for it and a reindex, relocate or catch-up in progress makes it skip that index. It never creates a missing corpus file, and it does not re-attach a handle that was deleted, relocated or parked meanwhile (#8085).
- A re-opened corpus that cannot be read back stays quarantined as `unclassified` and keeps its refused-write count. Retries of a held lock log at DEBUG (#8085).
- `POST /indexes` and `search.index.create` now honour `colocated: false`. The index keeps its store in the data dir even when `<root>/.trusty-search/` already holds a corpus, and registration writes nothing under the root. A read-only or root-owned root that holds such a corpus now registers, where it answered `500 corpus open failed`. An omitted `colocated` or `true` keeps the #8499 placement unchanged. The request type `CreateIndexRequest` gains a pub field `colocated: Option<bool>`, so external code that builds it with a struct literal must add `colocated: None` ([#8147](https://github.com/bobmatnyc/trusty-tools/issues/8147))
- Registering a root whose `.trusty-search/` corpus the daemon cannot write now answers `403 permission denied: …`, naming the directory and the `colocated: false` alternative, instead of `500 corpus open failed`. Nothing is registered or created ([#8147](https://github.com/bobmatnyc/trusty-tools/issues/8147))
- `colocated: false` for an id already registered colocated at the same root answers `409` with `registered_colocated` and `requested_colocated`, and changes nothing, even while the embedder is still loading. Before, the field was ignored and the request answered `200`. If `indexes.toml` cannot be read, the request answers `500` and registers nothing ([#8147](https://github.com/bobmatnyc/trusty-tools/issues/8147))
- A reindex after a root move now keeps or clears the file-hash cache by the index's registered layout, not by whether `<root>/.trusty-search/` exists, so a `colocated: false` index over such a root re-relativizes its keys ([#8147](https://github.com/bobmatnyc/trusty-tools/issues/8147))
- `trusty-search start --data-dir <dir>` now wins over an inherited `TRUSTY_DATA_DIR` on the foreground path too, so a second daemon derives its RPC socket, lockfile and registry from the directory it named instead of binding the first daemon's socket (#8149).
- A daemon started against an explicit data directory (`--data-dir` or `TRUSTY_DATA_DIR`) no longer runs the auto-discovery scan on any start, first or later (a value equal to the platform default data directory, including a symlink to it, is not explicit), so a throwaway instance never reindexes unrelated colocated repositories; the new `--auto-discover` flag opts that scan back in, and the machine's default data directory is unchanged (#8176).
- `trusty-search service --help` named `com.trusty.trusty-search.plist`, a launchd unit that does not exist; it now names the live `com.trusty.search.plist`, and a test fails if the help text drifts from the launchd label registry (part of #8253; the `trusty-console` help text is tracked separately)
- A schema migration queued behind a running reindex, deferred-embed pass or relocate is no longer silent. The daemon logs one INFO line naming the index, the pending migrations and the permit holder, logs the elapsed wait every 60 s, and logs the total once the permit arrives. `GET /indexes/{id}/status` reports the wait as `migration_waiting` (#8659).
- `POST /indexes` now stamps a newly created, empty corpus at the current schema version. An unstamped index read back as schema 0 and re-ran every migration on its first restart, including the M005 corpus clear and re-chunk (#8777).
- A schema migration that renamed two chunk ids onto one (M003 relativization, M005 re-chunk) no longer leaves the replaced id's vector in the HNSW graph. That orphan made the saved binary hold more vectors than its `hnsw.keys.json` sidecar, so every boot discarded the pair as torn and the index served BM25 only until it was re-embedded (#8778).
- `start --foreground` now honours the `TRUSTY_EXIT_WITH_PARENT` parent-death stamp, and a daemon the CLI auto-starts inherits it, so a daemon a test starts exits when that test run ends instead of running on with ppid 1. Without the stamp, as under launchd or a hand run, nothing changes (Refs #8900).
- Every ingest path now applies the walker's own admission decision: `index_file` (HTTP, socket, MCP), the file watcher, the dropped-event rescan and boot reconcile no longer index a file the reindex walk excludes (`exclude_globs`, `extensions`, include paths, ignore files, skip dirs, size caps). `index_file` on an excluded path answers `403 index_file_excluded` with `indexed: false` instead of `200`, and drops any chunks an earlier write left for it (#8922).
- sops-encrypted files are never indexed, whatever their extension: content carrying a sops encrypted value plus a sops metadata block (YAML `sops:`, JSON `"sops": {`, dotenv `sops_version=`/`sops_mac=`, INI `[sops]`) produces no chunks, and a file that becomes encrypted loses its old plaintext chunks on its next write, reindex or rescan (#8922).
- A file still on disk that the index now excludes is purged by the next non-force reindex and by the dropped-event rescan, instead of being served from the stale index (#8922).
- A pushed write or boot-reconcile file whose admission the filesystem cannot decide is refused or left untouched, never indexed (#8922).
- Every purge of an excluded or sops-encrypted file also drops the file's content hash, in memory and in the durable corpus, so a file that is admitted again unchanged is re-indexed instead of hash-skipped. Purges no longer rebuild the symbol graph once per file (#8922).
- An incremental reindex whose only changed files never reach the embedder (an empty file, over-ceiling JSON, sops content) no longer fails the zero-vector gate as an embedder crash (#8922).
- A walk error along a path (`EACCES`, `ESTALE`) during admission now leaves the file untouched instead of purging it as excluded (#8922).
- Known limit: the sops content check also matches a Markdown or other text file that quotes a complete sops document (an encrypted value plus a metadata block), so such a file is not indexed. It fails toward excluding (#8922).
- A reindex requested for an index whose durable corpus failed to open on a held lock now re-opens the corpus once the other holder has released it, instead of answering `409 index_write_quarantined` until a daemon restart. The reindex then writes the redb again, so per-file content hashes come back without a restart. While the lock is still held the `409` now carries `retryable: true` (#8958).
- A `.json` file of 500 lines or more is now indexed as 200-line chunks. It used to produce zero chunks, so it was missing from search while `index-file` answered `indexed: true` (#8976).
- `POST /indexes/{id}/index-file` (and the `index_file` MCP tool) answers `indexed: false` with a `reason` when a write produced no chunks: `empty_file` for blank content, `no_chunks` for non-blank content the chunker could not split. The non-blank case also logs a WARN (#8976).
- A reindex no longer records a file's content hash unless every chunk of that file reached the corpus. A file whose chunks were dropped (chunk cap, failed pre-commit removal, failed commit, zero chunks) has its hash cleared in memory and in redb, so the next reindex retries it, including after the file is reverted to content an earlier reindex had indexed. Blank files and over-ceiling JSON keep their hash. A batch logs one summary WARN for its withheld files (#8976).
- A blank or over-ceiling JSON file whose pre-commit removal failed no longer keeps its hash. Its old chunks are still in the corpus, so the hash is cleared and the next reindex retries the file (#8976).
- A one-word query such as `authentication` now reports intent `Keyword` instead of `Unknown` on `/search` and per-index search. `Keyword` keeps the balanced routing `Unknown` gave the query (alpha 0.6, beta 0.4, the same KG edge kinds, entity exact-match boost and doc handling), so ranking does not change. Identifier-shaped words keep their `Definition` routing, and a bare repo domain term still upgrades to `Definition` (#9027).
- The `/ui` dashboard's "Daemon details" panel shows only the transport facts the daemon injected or reported, and its chat hint names both chat providers (`OPENROUTER_API_KEY` or a local model server).

### Changed

- Warm-boot no longer loads indexes that have not been used recently. An index whose last query is older than `TRUSTY_WARMBOOT_MAX_AGE_HOURS` (default 24), or that was never queried, goes to the cold store and loads on its first query. The filter runs before the `TRUSTY_WARMBOOT_MAX_INDEXES` cut, so a stale index never takes a fresh one's slot. `0` disables the gate (#8275).
- After a restart, an index idle for 24 h or more stays cold until a per-index search names it. The global `POST /search` / `search_all` fan-out skips cold indexes, counting them in `cold_indexes_skipped`, and does not revive them (#8275).
- An exclude glob that does not parse is now rejected where it enters: `POST /indexes` and `PATCH /indexes/{id}/config` answer `400 invalid_exclude_glob`, and a `trusty-search.yaml` holding one fails to load. An index restored with such a glob already persisted keeps loading and keeps its chunks: the glob is skipped, as before. Restore now logs it at ERROR with the index id, and `GET /indexes/{id}/config` lists it under the new `invalid_exclude_globs` field. Its match-time error is logged once per pattern instead of once per path, and `trusty-search index` prints the daemon's message naming a refused pattern (#8922).

### Security

- An index restored with an exclude glob that does not parse is now held instead of indexing the paths that glob was meant to exclude, such as secrets. A held index indexes nothing: watcher saves defer, `index-file` and `POST /indexes/{id}/reindex` answer `409 index_held` naming the glob, and the dropped-event rescan and boot reconcile refuse. Existing chunks stay and search keeps serving them. `GET /indexes/{id}/status` reports `status: "held"` with the reason in `last_walk_error`, and `search_health` reports `index_held`. A `PATCH /indexes/{id}/config` with valid globs lifts the hold without a restart and starts a catch-up reindex for the changes refused while held; its response reports the reindex under `catch_up_reindex` (#9059).

## [0.54.7] — 2026-09-29

### Fixed

- A restart or lazy restore no longer demotes `semantic` or queues a backfill for chunks whose embedding the store refused as NaN or all-zero (#8884). Each refusal is now recorded in the index corpus with a fingerprint of the refused content. A restore whose only missing vectors are recorded refusals keeps `semantic` as it was and reports them as `stages.semantic.vectors_rejected`. A refused chunk whose content changes, a missing chunk with no refusal record, or a record that cannot be read is still treated as a real gap and backfilled. Indexes written before this change have no record and behave as before.
- A reindex that resumes a first walk killed before its promotion now embeds the chunks it adopted from the interrupted run (#8884). The resumed run left the in-memory chunk map and BM25 index holding only the files it walked, so the deferred-embed pass skipped the adopted chunks and `semantic` read `ready` with `vectors_present` below `chunk_count` until the next restart. The adopted corpus is now reloaded before the run commits.
- A deferred-embed pass that finishes with corpus chunks still lacking a vector now settles `semantic` as `failed`, naming the gap, instead of `ready`. The gap is measured by chunk id, and the settle waits for an in-flight file removal before it decides. A store whose size cannot be read also settles `failed`. The deferred-embed marker is kept, so the next boot re-arms the pass.
- A chunk whose embedding the store refuses as NaN or all-zero no longer counts as a gap for the deferred-embed pass. That pass settles `semantic` as `ready` and reports those chunks as `stages.semantic.vectors_rejected`.

## [0.54.6] — 2026-09-29

### Fixed

- At most one reindex runs per index (#8889). A second `POST /indexes/{id}/reindex` (and so the MCP `reindex` tool and the CLI) while one is running now answers `409 reindex_already_running`, naming the running job (`running.run_id`, `origin`, `started_unix_ms`, `force`) and its `stream_url`, instead of `queued: true`. The refused request no longer replaces the running job's progress entry, so its SSE stream stays live. Boot reconcile and library callers (`spawn_reindex`, `spawn_reindex_with_cleanup`, which now return `Result`) are refused the same way. If the guard itself cannot be checked, the reindex is refused with `503 reindex_guard_unavailable`. The guard is released when the run ends by success, error, panic, or cancellation.
- Each reindex stages into its own `index.redb.run-<pid>-<run>-<ms>.tmp` instead of the shared `index.redb.tmp`, so two runs can never swap each other's staging corpus. Earlier runs' leftover staging files are adopted for resume (#3979) or deleted; a leftover that cannot be deleted, such as a directory, no longer fails every later incremental reindex.
- The CLI prints the daemon's refusal message when a reindex kickoff is rejected.

## [0.54.5] — 2026-09-28

### Fixed

- `build.rs` no longer watches the `ui/` files #6155 deleted. Cargo treats a missing watched path as changed, so every `cargo build` re-ran the build script and recompiled trusty-search and its dependents. The script now watches `ui-dist/`, so a remirrored bundle still reaches the binary.
- Tests that write process env knobs (redb cache, idle timers, concurrency limits, `FASTEMBED_CACHE_*`, embedderd restarts, memory-policy limits, `TRUSTY_INDEX_DEVICE`, reaper intervals, `TRUSTY_EMBED_WORKERS`) and the denylist tests that read `HOME` now run in the one unnamed `#[serial]` group, replacing three private mutexes and a named key, so a parallel sibling can no longer change the value mid-test (#5937). Test-only.
- A source-scan ratchet fails the build when a `src/**` test writes the environment outside the unnamed `#[serial]` group (#5937). Test-only.
- `POST /indexes/{id}/reindex` on an index whose durable corpus failed to open no longer answers `queued: true` and embeds a run that can persist nothing, leaving `chunk_count` null and a completion poll that never ends. It now answers `409 index_write_quarantined` with `queued: false`, `retryable: false`, the corpus-open `failure_kind`, and a message that names the quarantine and the daemon restart that clears it. The socket transport and the MCP `reindex` tool report the same refusal (#8105).
- A search whose query embed fails, for example because the embedder sidecar cannot spawn, now answers `200` with lexical results instead of `500 internal search error`. The response sets `meta.vector_unavailable: true` and carries the embedder's error in `meta.embedder_error`. A query that pinned `"stage": "semantic"` gets `503 vector_unavailable` with `reason: "embedder_unavailable"` and `retryable: true` (#8348).
- `/health` now reports `embedder: "stalled"` after a failed query embed, including for a lazily spawned sidecar that was never flagged ready, and the `search_health` MCP tool reports `embedder_unavailable` with `healthy: false` instead of `ok` (#8348).
- Registering or indexing a repo no longer edits the repo's `.gitignore`. A
  new index now keeps its store in the data dir, outside the work tree, so
  `git reset --hard` followed by `git clean -fdx` no longer deletes a live
  index. A repo that already holds a `.trusty-search/` index keeps it. That
  directory now hides itself from `git status` and `git clean -fd` with its
  own `.gitignore` (`*`). Registration refuses with `409` when the store would
  land inside the repository. An earlier uncommitted `.gitignore` edit is left
  alone; revert it with `git checkout -- .gitignore`. To move an existing
  in-repo index out of the work tree, delete it with `delete_data=true` and
  register it again ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- Registration also refuses with `409` when the data dir itself sits inside
  the index root, for example `TRUSTY_DATA_DIR` set to a path in the repo, or
  a dotfiles repo at `$HOME` over the default data dir. Before, the whole
  store was written into the work tree in that case. `PATCH /indexes/:id`
  applies the same rule to the new root
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- `POST /indexes` no longer waits on every other registration in the daemon.
  Only registrations under the same id, or over the same or a nested root,
  wait for each other ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- The `409` also covers a data dir anywhere in the git work tree that holds
  the index root, not only under the root itself: an index at `<repo>/sub`
  with its data dir at `<repo>/data` is refused, because `git clean -fdx` at
  the repository top deletes it. A linked worktree or a submodule counts as
  its own work tree. An index already in `indexes.toml` keeps registering
  only while its store still exists there
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- No path creates a new data-dir store inside the work tree that holds the
  index root: re-registering an `indexes.toml` row whose store is missing, a
  warm boot, and a lazy restore now refuse (`409` on `POST /indexes`) instead
  of creating an empty store that `git clean -fdx` then deletes. An existing
  store keeps working. An unreadable `indexes.toml` exempts nothing
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- The `500` that `POST /indexes` answers when a new index's corpus cannot be
  opened now carries `failure_kind`, as the `503` does (`null` when the
  failure was not classified)
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- Re-registering an index whose store an earlier registration still holds
  open (a background embed pass, or a delete that has not closed the files
  yet) answers a retryable `503 index_corpus_unavailable` naming the index,
  instead of `500`. Retry once the earlier holder finishes
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- `PATCH /indexes/:id` (relocate) now waits for, and is refused by, a
  concurrent registration over the same or a nested root, and refuses a new
  root that overlaps another index's root, as `POST /indexes` does. Before,
  two relocates into one root could both succeed
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- `PATCH /indexes/:id` (relocate) answers `409` while a reindex,
  deferred-embed pass or component catch-up runs on that index, instead of
  moving the root under the running walk. Retry once it finishes
  ([#8499](https://github.com/bobmatnyc/trusty-tools/issues/8499))
- A shutdown that lands during a deferred-embed pass now ends the pass. The daemon drains every index's embedding gate when the stop signal arrives, the in-flight embed wave is abandoned, only fully completed waves are committed, and the pass is not re-queued. The semantic stage is never reported `ready` for an abandoned pass, and the pending-embed marker re-arms it on the next boot (#8600).
- An embed wave that makes no progress for `TRUSTY_EMBED_NO_PROGRESS_SECS` (default 600) now aborts the pass and marks the semantic stage `failed`, instead of holding the background permit indefinitely on an embedder that never answers (#8600).
- When a deferred-embed pass aborts on `TRUSTY_EMBED_NO_PROGRESS_SECS`, the waves it had already completed are now committed and snapshotted before the semantic stage is marked `failed`. The pending-embed marker is kept, so the next boot embeds only the remainder. Before, the abort discarded every vector the pass had computed (#8600).
- Warm boot now retries a corpus that is still locked (`DatabaseAlreadyOpen`) with backoff for up to 10 seconds instead of once after 50 ms, so a lock the previous process still holds briefly no longer forces a full cold start (#8600).
- `GET /indexes/{id}/status` and the `index_status` MCP tool now answer while a deferred-embed pass runs, even with a writer such as a component-toggle `PATCH` queued on the index. The pass holds the indexer lock only to snapshot the owed chunks and to commit them, never across embedding. Before, a queued writer blocked every later status read for the rest of the pass (#8600).
- A deferred-embed pass whose sub-batch returns an error, such as the sidecar's `TRUSTY_EMBEDDERD_CALL_TIMEOUT_SECS` per-call timeout, now commits and snapshots the waves it had already completed, marks the semantic stage `failed` with that error, and keeps the pending-embed marker. Before, the error discarded every vector the pass had computed (#8600).
- Two `trusty-search` daemons started together on one data dir can no longer both hold the daemon lock. A starter that found the lock held, with the file still naming a dead predecessor (the winner's window between its flock and its pid write), unlinked the live lock file and locked a new one. A held lock now always means `AlreadyRunning`; the pid in the file is diagnostics only and is written before `acquire_lock` returns, and a pid-write failure stops startup. A lock taken on an inode the path no longer names is retried (#8760).
- `trusty-search start`'s orphan reaper and `trusty-search doctor --fix` remove `daemon.lock` (and the reaper, `daemon.port`) only while holding the lock themselves, so neither can delete a live daemon's lock or port file (#8760).
- A file removed while a deferred-embed pass runs no longer gets its vectors back when the pass commits. The commit now keeps only the chunks the corpus still holds, and evicts the vector of any chunk removed while the upsert ran. Before, the removed file's vectors stayed in the HNSW store with no chunk behind them, and nothing removed them. This covers removals through `remove_file` and through the file watcher (#8761).
- A chunk edited while a deferred-embed pass runs no longer has its current vector replaced by the embedding of its pre-edit content. The pass skips it, and the next pass embeds the new content (#8761).
- A deferred-embed commit whose chunk map was evicted now waits up to 300 s for the map to reload, instead of the ~27 s a search waits. Before, a reload slower than 27 s, as measured on large NFS corpora, discarded the whole embed pass. The commit fails at once when the corpus read fails, and at the 300 s ceiling. The pending-embed marker is kept, so the next pass retries. An embed pass now also counts as index activity, so idle eviction no longer empties the chunk map while the pass runs (#8761).
- A deferred-embed commit no longer reads a chunk map that a memory-pressure reclaim or idle eviction emptied just after the commit's wait finished. Before, the commit read the emptied map as an empty corpus: it dropped every embedded chunk as removed, or evicted the vectors it had just written, and still reported success, so the pending-embed marker was cleared with the vectors missing. Eviction now marks the map evicted before other readers can see it empty, and the commit re-checks that mark after it takes the read lock and waits again when it is set (#8761).
- When several removed chunks need their vectors evicted after the upsert, one failed eviction no longer leaves the rest in place. Every eviction is attempted and the failures are reported together (#8761).
- The deferred-embed pass reports the number of vectors it kept, not the number of chunks it embedded (#8761).
- A deferred-embed catch-up job whose task was dropped before it claimed its turn — its runtime shut down, or it was aborted — stayed at the head of the size-ordered queue, and every later index's embed pass waited behind it forever. A dropped job now leaves the queue at any point, and the next job runs (#8770).
- `trusty-search start` (background) now starts the daemon in its own session, so a group kill or Ctrl-C aimed at the caller no longer takes the daemon down with it. The daemon auto-started by `tga audit` gets the same fix through `trusty-common` (#8783).
- An index restored with a missing or discarded HNSW snapshot (for example a torn binary/sidecar pair) no longer stays at `semantic: pending` with 0 vectors until a manual reindex. The restore now queues the embed backfill, and the stage reaches `ready` with a vector for every chunk. When the backfill cannot be scheduled, because no embedder is wired or the vector store's size cannot be read, the stage becomes `failed` and names the reason (#8863).
- A restored index whose semantic stage reads `ready` but whose vector store's size cannot be read is no longer reported as `ready`. The stage becomes `failed` with the same reason the `pending` case gives (#8863).

## [0.54.4] — 2026-09-27

### Fixed

- `index remove` no longer lets `TRUSTY_INDEX` silently outrank an explicit
  PATH argument, or resolve its target from the environment alone — either
  case now refuses and names the conflicting values (closes [#8175](https://github.com/bobmatnyc/trusty-tools/issues/8175))
  - `index-status`/`status` now honour `-i`/`--index` when the positional
    INDEX argument is omitted, instead of silently falling back to the
    current working directory's index
- `DELETE /indexes/{id}` on a cold-parked index now closes `index.redb` and the HNSW mapping that a queued deferred-embed job holds, and that job ends with `IndexDeleted` instead of running its embed pass against the deleted index. Several queued jobs on one index close its files once (#8664).
- `trusty-search index remove` no longer depends on other indexes' residency: a cold-parked target resolves from its parked row — by PATH, by `-i`, or both — and a PATH whose registration was already deleted has its stale `allowlist.toml` and config rows cleared instead of aborting. A registration whose status cannot be read (any error but `404`) still refuses, naming it (#8687).
- `trusty-search reindex` of a cold-parked index now refuses before sending anything, naming the index and saying it is parked, instead of failing on the status lookup (#8687).
- `GET /indexes`, `trusty-search list`, `trusty-search status` and MCP `list_indexes` now list parked registrations (`parked`: id, root, root state) — the same set the create-time overlap check consults. A `?repo_identity=` list carries only that repo's parked rows, in the flat and `?details=true` shapes alike. An overlap `409` reports the blocking root's state and, for a deleted root, the command that removes the stale registration; the CLI prints the blocking id and root (#8727).
- The semantic stage no longer reports `ready` while the vector store holds fewer vectors than the corpus holds chunks. After warm boot, lazy reload, and a successful boot migration chain, an index whose `vectors_present` is below `chunk_count` has its semantic stage set to `in_progress` and an embed backfill queued for the missing chunks through the serialized deferred-embed queue. The stage returns to `ready` only when the backfill finishes, or goes to `failed` if the backfill cannot embed. Before this fix, an index re-chunked by the M005 migration kept `semantic: ready` with hundreds of chunks unembedded and no backfill queued (#8726).

### Changed

- `reindex`, `quantize` and `index relocate` now refuse a target taken from
  `TRUSTY_INDEX` alone; pass `-i`/`--index` (or, for `reindex`, a PATH), or
  unset `TRUSTY_INDEX` and run from inside the project. Before, an exported
  `TRUSTY_INDEX` could re-point a live index at an unrelated PATH and
  overwrite its corpus (Refs [#8737](https://github.com/bobmatnyc/trusty-tools/issues/8737))
  - `reindex PATH` now reindexes the index registered at PATH, not the
    current directory's; PATH together with `-i`/`TRUSTY_INDEX` must name the
    same index, and a mismatch — or a daemon that cannot confirm the match —
    refuses before any reindex is sent
  - `reindex -i ID` now reindexes ID at its registered root instead of
    rebasing it onto the current directory
  - resolving a PATH to an index (`reindex PATH`, `index remove PATH`) now
    refuses when any registered index's status cannot be read, naming that
    index, instead of skipping it and matching another index at the same root

## [0.54.3] — 2026-09-26

### Added

- `PATCH /indexes/:id/config` with `vector: true` now runs the C2 embed catch-up when the vector lane is already enabled but the semantic stage is `Pending`/`Failed` — the embed-only trigger for a corpus registered with unembedded chunks, with no full reindex. The pass is queued on the deferred-embed queue, so it waits for the one background permit: re-arming many indexes at once runs their embed passes one at a time, not concurrently. It also sets the `deferred_embed_pending` marker, so a restart re-arms a pass it interrupted. It stays a no-op once the semantic stage is `Ready` or `InProgress`, and the response's `components.catch_up_started` says which happened. A `500` from a failed `indexes.toml` write still starts the catch-up the PATCH asked for, so the stage is never left `InProgress` with nothing running and a retry succeeds ([#8148](https://github.com/bobmatnyc/trusty-tools/issues/8148))

### Fixed

- `POST /indexes` now refuses a root that sits inside, or encloses, an existing index's root with a `409` naming the conflicting index id and root path (#4289). Containment is decided over `(dev, ino)` per path segment, so a symlink alias is caught and a sibling sharing a name prefix is not. A candidate that cannot be canonicalized is a `500`, never an implicit "no overlap".
- `search`: same-tier filename matches are ordered by their fused lane score instead of by chunk id, so a `src/lib.rs`-shaped query no longer floors the alphabetically-first eight files above everything the semantic lanes ranked; a strictly better path-suffix match still outranks a basename-only one (refs [#7775](https://github.com/bobmatnyc/trusty-tools/issues/7775))
- `config_over_the_socket_matches_the_http_body` no longer flakes under parallel runs: it pins both process-global memory limits through the daemon's own setter seam and is serialized against every writer of those cells (refs [#7665](https://github.com/bobmatnyc/trusty-tools/issues/7665))
- An index whose restore yields 0 corpus chunks no longer reports `ready` (#8134). The `chunks.json → index.redb` migration of a colocated index now reads `<root>/.trusty-search/chunks.json`, not only the global data-dir copy; a data-dir index still reads only its own global copy, so it never imports a colocated neighbour's snapshot that shares its root. An index already stamped past that migration over an empty corpus re-imports its own snapshot at boot, and records a `json_to_redb` migration fault when that import fails. When vectors restore over an empty corpus, `POST /indexes`, warm boot and lazy reload mark the semantic stage `failed` with a reason naming both counts, so `vector` is no longer advertised.
- The `chunks.json → index.redb` import never writes over rows already in redb (#8134). It refuses when the durable corpus holds rows the load could not restore, and runs no migration at all when the redb load fails; with a snapshot present, either case records a `json_to_redb` fault instead. A snapshot that seeded redb is renamed to `chunks.json.migrated`, so an index emptied by a later reindex stays empty across restarts. A snapshot found beside an already-populated redb at boot is retired the same way, since redb supersedes it; a rename that fails records a `json_to_redb` fault. A snapshot that cannot be imported is named in the fault text, which says to remove or rename it to clear the fault.
- `DELETE /indexes/{id}` now closes the index's `index.redb` before it returns, even while another handle to the index is still alive (a queued deferred-embed job, an in-flight request). A colocated root can be unmounted after the delete instead of failing with `EBUSY` (#8167). If a transient reference does not drop within 5 s, the delete changes nothing and answers `500` with `error: "index files not closed: …"`; re-issue it.
- A delete that lands during a detached corpus rehydrate now waits up to 30 s for the scan to finish without blocking searches on the index, instead of stalling them for 5 s and answering `500`. A scan still running after 30 s answers `500` with a `rehydrate` reason and nothing changed (#8167).
- A delete that answers `quiesced: false` (a writer outlived the 30 s wait, `delete_data=false`) now closes `index.redb` and `hnsw.usearch` in the background once that writer finishes, and logs `delete[<id>]: deferred close done`. Before, the files stayed open, and a second delete could not close them because it answers `404` (#8167).
- A snapshot write that reaches a deleted index is now skipped with an INFO line, instead of an ERROR that blamed a staged reindex swap (#8167).
- `search_health`: an unpinned session's working-directory fallback now confirms the derived index against the daemon's `root_path` list, the same check `serve`'s startup pin runs. Two checkouts that share a directory name each resolve to the index rooted at them (`resolved_from: "cwd_root_match"` when that index has another id), and an id served from a different tree reports `index_not_registered` naming that tree instead of `ok` (refs [#8229](https://github.com/bobmatnyc/trusty-tools/issues/8229))
- `DELETE /indexes/{id}` now unmaps the index's `hnsw.usearch` snapshot for every handle that outlived the delete. Before, truncating or replacing that file after the delete made the next search through a surviving handle crash the daemon with SIGBUS (#8232). A surviving handle now gets an "index was deleted" error from search, indexing and snapshot saves instead of an empty result. A delete that answers `quiesced: false` unmaps the snapshot once the writer that outlived it finishes; wait for `delete[<id>]: deferred close done` in the daemon log before replacing the file.
- `grep` over an idle-evicted index no longer rehydrates the whole corpus to learn which files to scan: it lists the file set straight from the durable corpus, decoding only each row's `file` field, and the index stays evicted. A one-file grep on a large cold index no longer pays the full rehydrate, and an unreadable corpus still answers `503 index_corpus_unavailable` (refs [#8266](https://github.com/bobmatnyc/trusty-tools/issues/8266))
- macOS `stderr.log` rotation works as a non-root user. The rotation LaunchAgent now runs `newsyslog -r`, which previously exited 1 with "must have root privs" on every run. After a rotation the daemon now reopens its log: about once a minute it compares the file its stderr writes to with the file at the log path, and when the path names a new file (or none), it reopens the path onto stderr. Before this, a rotated daemon kept writing to the renamed and deleted file, so every later log line was lost and no disk space was freed. Lines written between the rotation and the next check go to the rotated file. A reopen that fails keeps the old stderr and logs an error there. The newsyslog conf sends no signal and names no pidfile, so a stale pid can never be signalled. `doctor` reports a user-level install from before this fix as unconfigured, so `doctor --fix` rewrites it, and it accepts an `/etc/newsyslog.d/trusty-search.conf` only when that conf has the current entry ([#8270](https://github.com/bobmatnyc/trusty-tools/issues/8270))
- Every write path now resolves its target from the index registry's `colocated` flag instead of probing whether `<root>/.trusty-search/` exists: the incremental HNSW persist (and so `index_file` and watcher batches), reindex corpus staging, commit and abort, the HNSW swap, the shutdown flush, and the M003 and M005 migrations. A `colocated=false` index whose repository already holds a `.trusty-search/` directory no longer writes into it, and its chunks and HNSW snapshot stay in the data dir together (#8438).
- A resolution that would place a non-colocated index's storage inside `<root>/.trusty-search/` is refused with an error and the write is skipped, never redirected (#8438).
- A write for a colocated index whose root no longer exists is refused and logged at error instead of recreating the root; the incremental persist and the shutdown flush skip it and leave the index marked dirty. The incremental persist resolves its target on every coalesced save, so a root deleted between two saves is not recreated, and a refused staging path during a reindex skips the checkpoint instead of writing the live snapshot. The #484 missing-root guard at warm boot now sees the root is gone (#8438).
- Every refusal is logged at error, including the ones seen by the residency park and by reindex corpus and HNSW staging (#8438).
- The shutdown flush writes the legacy `chunks.json` snapshot to the data dir for every layout, where its only reader looks, instead of into a colocated index's `<root>/.trusty-search/` (#8438).
- `DELETE /indexes/:id?delete_data=true` on a colocated index removes trusty-search's own index files from `<root>/.trusty-search/`, and the directory only when nothing else is left in it, so the daemon's `config.toml`, `http_addr` and `mcp_http_addr` in `$HOME/.trusty-search/` survive. It never touches that directory for a non-colocated index (#8438).

### Changed

- `GET /indexes/{id}/status` has a third `status` value, `"degraded"`, beside `"indexing"` and `"ready"` (#8134). It is reported when a search stage has failed or a migration fault is outstanding; `stages` and `migration_error` name the cause. A client that treats every value other than `"ready"` as not-ready needs no change.

## [0.54.2] — 2026-09-18

### Added

- `GET /indexes?details=true` — and so the MCP `list_indexes` tool, which proxies it — carries per-index vector-lane health: `semantic_coverage` (`vectors_present`, `vectors_unavailable_reason`, `vector_quant`, `chunk_count`, `embedded_this_boot`), `stages`, `search_capabilities`, `chunk_count`, `lexical_only` and `skip_vector`. A zero-vector index reports `stages.semantic: ready` and so appears in neither `/health`'s `indexes_stage_failed_ids` nor the console's Indexes roster; the roster now has the same three inputs — a nonzero `chunk_count`, `vector` among the capabilities, and `vectors_present: 0` — that the per-index expanded panel already flags on (#6699, follows #6689). Every field is computed by `service::server::vector_health`, the one function `GET /indexes/{id}/status` calls, so the roster and the panel cannot disagree about an index. Additive: existing entry fields keep their names, types and presence rules, and the plain `GET /indexes` arm still returns a bare array of ids. Costs two O(1) reads per index (`Index::size()` on the wired store, one redb `table.len()`) beside the per-index directory walk the endpoint already pays for `size_bytes` — no corpus scan.
- `GET /indexes?details=true` also carries `last_indexed`, the same RFC 3339 timestamp `GET /indexes/{id}/status` reports. The endpoint's directory walk already produced it and this arm discarded it, so serving it costs nothing and lets a roster drop its per-row `/status` call (#6699).
- **`GET /health` reports `resident_index_cap` and `resident_index_cap_source`.** The cap is the acting number (`null` when it is off); the source is `"env"`, `"env (off)"`, or `"tier default"`. The same pair is logged once at startup. Without them the number that decides whether an index gets parked was only readable from the daemon's environment ([#6821](https://github.com/bobmatnyc/trusty-tools/issues/6821))
- **`SearchAppState::machine_tier`.** The residency sweep and `/health` both need the machine tier, and reading total RAM spawns `sysctl` on macOS — resolving it once per state keeps a process spawn off a per-poll endpoint ([#6821](https://github.com/bobmatnyc/trusty-tools/issues/6821))
- `trusty-search quantize` (and `POST /indexes/:id/quantize`) re-encodes an existing index's vectors at a different scalar precision in place. This is the only way an index built before the `f16` default becomes quantized, since a forced reindex upserts into the store built at warm-boot and therefore re-embeds at the old precision. It reports before it writes (`--dry-run` names the index, root, chunk count, vector count and snapshot bytes), prompts unless `--yes`, is a no-op when the index already holds the target precision, and refuses while a reindex is in flight.
- `GET /indexes/:id/status` reports `semantic_coverage.vector_quant`: the precision the LIVE index holds, which for any index built before the default flip differs from what `TRUSTY_VECTOR_QUANT` would suggest.
- **`TRUSTY_HNSW_DEMOTE_COOLDOWN_SECS`** — seconds of write-idle before a written HNSW store is persisted and demoted back to an mmap view. Default `300`; `0`, `off`, `false`, `no`, `disabled`, or `none` disables it; an unparseable value warns and falls back to the default. `TRUSTY_HNSW_REVIEW_IDLE` remains the kill switch for heap→view demotion as a mechanism and disables this path too; this knob turns off the write-cooldown path alone ([#6826](https://github.com/bobmatnyc/trusty-tools/issues/6826))
- The embedded dashboard (`ui-dist/`, mirrored from
  `crates/trusty-console/ui-search`) carries a stale-registration panel at
  `#/indexes/cleanup`. It lists this daemon's own `GET /registry/orphans` census
  and prunes a confirmed batch through `DELETE /indexes/{id}`, pinning each
  delete to the root the census reported so a path wiped and recreated in between
  is refused rather than deleted. No daemon-side change: the panel moved out of
  trusty-console (#6923, DOC-73 §13) onto the API this crate already served
  ([#6941](https://github.com/bobmatnyc/trusty-tools/issues/6941)).
- Expose bounded structured CSV, XLSX, HTML and TSV preparation for API chat attachments through the document extraction service.
- The eight result-returning MCP tools — `search`, `search_lexical`, `search_semantic`, `search_kg`, `search_all`, `list_chunks`, `grep`, and `get_call_chain` — enforce a 48 KiB ceiling on the serialized response. Over it, whole hits are dropped from the tail and `meta` reports `truncated`, `returned`, `withheld`, and a `truncation_notice` naming the arguments that fetch the rest. A per-call `max_bytes` overrides the ceiling up to 512 KiB, above which it is clamped and the clamp reported; `full: true` disables it for that call. A hit larger than the ceiling is returned alone rather than as an empty result, under a notice that says it exceeds the ceiling rather than claiming the response fits. A capped `list_chunks` page rewrites its cursor to the last chunk it returned so paging does not skip the withheld ones. A `max_bytes` that is not a byte count, and a `full` that is not a boolean, are rejected rather than ignored (#7493).
- All five search tools — `search`, `search_lexical`, `search_semantic`, `search_kg`, and `search_all` — take an optional `compact` flag (default false). A compact hit carries only `path`, `start_line`, `end_line`, `compact_snippet`, `score`, and `match_reason`; `content`, `id`, `file`, and the KG/ranking metadata are absent from the JSON. Measured at 63% fewer bytes on a 10-hit `search` (#7676).
- `list_chunks` takes an optional `path_prefix`, matched at a path-segment boundary, so one file or directory can be enumerated in a single call with no seed cursor. The filter runs before paging, so `total` and `next_cursor` describe the scoped set (#7677).
- `GET /indexes/:id/status` reports `migration_error`, the set of outstanding per-stage migration faults (`stage`, `detail`, `at`), and `search_health` returns a new `index_migration_failed` verdict instead of the `index_empty` one that prescribed a reindex. A failed `chunks.json` → `index.redb` migration, or a failed M001–M005 chain, was visible only as one WARN line while both endpoints rendered the index as ordinarily empty. Faults are keyed by stage, so a schema chain with nothing to do no longer clears a still-true JSON migration fault (#7979).

### Fixed

- A named chunk id now carries its end line — `{file}::{type}::{name}::{start}::{end}` (#6581). It used to stop at the start line, so two declarations sharing a name and a start line shared a primary key. A minified bundle is one physical line, so `app/hiring/static/assets/index.js` collapsed 2,299 declarations onto 225 ids and the #6571 dedupe dropped the other 2,070 — those symbols were absent from search entirely. Two declarations with an IDENTICAL span still build one base id; the second and later occurrences now take a deterministic `::dup::{n}` suffix instead of being dropped. Positional ids for unnamed chunks are byte-identical to before.
- Schema migration **M005** (schema version 4 → 5) clears each existing index's corpus and re-chunks it from source on daemon startup (#6581). Operators will see a one-time re-chunk per index in the daemon log; a large index logs the before/after chunk counts when it completes. It re-embeds nothing: a chunk's text is unchanged, so its stored vector is handed to the new id by re-pointing the HNSW key sidecar, and only text the corpus has never held is left to the ordinary embed catch-up. `TRUSTY_MAX_CHUNKS` applies exactly as it does on a fresh index; an index whose re-chunk exceeds the cap is logged as migrated but not fully re-chunked.
- The path filter accepts both the old and the new named chunk-id shape until an index's own M005 marker is set, then only the new one (#6581). Before this, `is_chunk_id_suffix` hard-coded a three-segment named shape, which also rejected every method chunk outright because a qualified method name is `Type::method` and the check required `name` to be colon-free.
- `get_call_chain` renders a named chunk id as `file:line` instead of mis-parsing it (#6581). An id like `assets/index.js::Function::e::1::74` came out as `assets/index.js::Function::e:` in the report.
- M005 is crash-recoverable and never advances an index's schema version over missing chunks (#6581). The pass clears the corpus before rebuilding it, so the corpus itself cannot say whether the pass finished: an interruption anywhere between the clear and the final flush left no pre-#6581 id to find, the idempotency guard read that as "already migrated", and the daemon stamped schema version 5 over a partial — or, if the crash landed before the first batch, an entirely empty — index, permanently and with no error. A recovery plan is now written durably into the corpus `_meta` table BEFORE the clear and removed only after the whole pass succeeds; its presence, not the corpus contents, is what says a pass is outstanding. An interrupted migration is resumed to completion on the next daemon start, and any failure leaves the version pinned at 4 so the pass retries rather than being recorded as done.
- A search that lands while a migration is rebuilding an index now returns `503 index_migration_in_progress` (`retryable: true`) instead of `200` with an empty result set (#6581). The re-chunk empties the corpus for the length of the pass while every read still succeeds, so a concurrent query was answered as a genuine miss — the same "outage rendered as nothing matched" failure `index_corpus_unavailable` covers for a corpus that cannot be read at all.
- A schema migration and an incremental reindex can no longer run at once on the same index (#6581). M005 now takes the same per-index mutual-exclusion permit a reindex holds for its whole run, so whichever starts first completes and the other waits. Without it, a reindex's `copy_all_from` — the #839 snapshot that carries hash-skipped unchanged files across the staged-corpus swap — could snapshot the corpus while M005 held it emptied, and the swap would then rename that staging file over the live one, discarding every unchanged file's chunks with no error and no distinguishable log. A `PATCH /indexes/:id/config` now refuses while a migration runs, as it already did during a reindex.
- The global search fan-out reports an index it dropped because a migration is rebuilding its corpus, as `migration_in_progress_indexes_skipped` (#6581). It previously fell through to the generic error arm and vanished from the payload with no counter at all, so the caller saw a complete-looking sweep. Present on every fan-out response, like its `corpus_failed_indexes_skipped` and `corpus_read_failed_indexes_skipped` siblings.
- Every corpus- and graph-backed endpoint now returns `503 index_migration_in_progress` while a migration is rebuilding that index, not only `search` (#6581). `GET /indexes/:id/chunks` reported a mid-rebuild page as the whole corpus, `total` included; `POST /indexes/:id/grep` and `POST /grep` reported `{matches: [], total: 0}`; `GET /indexes/:id/call_chain` reported `404 entry point not found` for a symbol that exists; `GET /indexes/:id/graph/neighbors` reported `count: 0` with an empty neighbour list; and `POST /indexes/:id/graph` merged a contribution into a graph the migration had emptied, then answered `200` with totals read from that emptied corpus. All six now refuse with the same body `search` already sent. The ingest refuses BEFORE it persists, so a caller never holds a durable contribution behind a 503 that says nothing about it. `GET /indexes/:id/status` and `GET /health` are deliberately unchanged — a caller polling them to learn why the others are refusing needs them to answer.
- A schema migration now stops at a checkpoint when the index it is migrating is deleted, instead of running to completion first (#6581). `DELETE /indexes/:id?delete_data=true` signals a cancel and then waits 30s for every writer to drain; M005 held the writer side for its whole re-chunk, so on a large index the wait always expired and the delete abandoned itself — telling the operator to re-issue a delete that would abandon again for as long as the migration lasted. M005 now polls the same cancel flag a reindex does, before its corpus clear and at every batch boundary. An index cancelled before the clear is left whole; one cancelled mid-pass keeps its recovery marker and its schema version, so the pass resumes from where it stopped if the index survives the delete.
- An unreadable M005 recovery marker now fails the migration loudly instead of being treated as no marker at all (#6581). The marker is only ever written before the corpus clear, so an unreadable one means a pass started and its recovery inputs are gone; treating it as absent fell through to the corpus-contents check over the corpus that pass had already emptied. The schema version stays at 4 and the log names the remedy (reindex).
- **A written HNSW index now returns to its mmap view after a write-idle cooldown, instead of holding its heap copy for the daemon's whole life.** `TRUSTY_HNSW_MMAP_SERVE` opens a snapshot as an `Index::view`, and the first write — `index-file`, a reindex, a file-watcher commit — promotes it to a heap copy. The #2164 demote could only reverse that for a store whose graph already matched disk, which a written store never does until something saves it, and nothing did: the 128 GB reference host measured 76 MB of mapped file against 9 GB of heap across 56 mostly-edited indexes. The idle sweep now saves such a store and re-views it once it has been quiet for `TRUSTY_HNSW_DEMOTE_COOLDOWN_SECS` (default 300 s; `0` / `off` disables). `id_to_key` / `key_to_id` stay heap-resident, exactly as they did in view mode before ([#6826](https://github.com/bobmatnyc/trusty-tools/issues/6826))
- **`save()` no longer marks a store clean when a write raced it.** The HNSW write lock covers only the FFI serialize, not the renames that follow, so a writer landing in that window had its mutation flagged as persisted; a later demote would then `Index::view` a snapshot without it, dropping the vector from the graph while it still sat in `id_to_key`. `save()` now compares a mutation epoch across the whole operation and leaves `dirty` set when one changed, costing at most a skipped reclamation cycle ([#6826](https://github.com/bobmatnyc/trusty-tools/issues/6826))
- `serve`'s working-directory auto-pin now scans the index listing it already
  fetched for an entry rooted at the working directory before refusing. A
  derived id served from another tree — or served by nobody — pins that entry
  instead of leaving the session UNPINNED, and the startup line names it
  (#6864).
- **Cold-parking an index no longer drops its unpersisted vector writes.** `cold_park_index` detached the handle and dropped the last reference to it without calling `save()`, so a heap-resident HNSW store holding writes the incremental persister had not yet checkpointed lost them; the next query rebuilt from the stale on-disk snapshot with the index reporting healthy. The park now saves the store first, through the same `save_vector_store` path the shutdown flush takes, and refuses to park when that save fails — the next sweep retries. `indexes.toml`, `roots.toml`, and the redb corpus are still untouched; the one durable write is to the index's own snapshot. This was rare while `TRUSTY_MAX_RESIDENT_INDEXES` shipped off by default and is the ordinary path now that #6821 turns it on ([#6870](https://github.com/bobmatnyc/trusty-tools/issues/6870))
- M005 re-reads each file through `core::extract::read_content`, the same seam the ingest and watch paths use, so `.docx`, `.pdf` and spreadsheet files are extracted rather than read as raw UTF-8. Reading them as text produced no chunks, and the orphan sweep then dropped every vector they had — one website index fell from 64,517 chunks to 3,526 on its first query after upgrading (#6910).
- A file that is still on disk but yields no chunks keeps its vectors instead of being swept as an orphan. That covers both an extraction error and an extraction that succeeds with no usable text — `extract::pdf` returns `Ok` with empty text for a scanned/image-only PDF, which reached the sweep by a different route and dropped the same vectors. Removal now needs affirmative evidence that the file is gone from disk; an existence probe that errors keeps the vectors (#6910).
- M005 reads each 64-file batch concurrently, as the reindex batch reader does. Sequential extraction cost the sum of the batch's files, so a pathological batch could hold the pass for ~32 minutes at the 30s per-file extraction timeout before reaching the next cancel checkpoint — long past the 30s an index delete waits for the pass to quiesce (#6910).
- `trusty-search index -n <name>` on a root carrying a `trusty-search.yaml` manifest no longer discards `-n` (#6920). A `-n` that names no declared index is now refused, with an error naming the manifest path, every declared index name, the conflicting value, and the two ways forward. It used to be dropped with only an informational line, so `index --force -n internal-monolith <root>` reindexed the manifest's `backend` instead and tore that index's HNSW snapshot during the #6910 recovery. A `-n` that matches one declared name now indexes only that index; it previously ran every declared index. Omitting `-n` still fans out over every declared index, and a root without a manifest is unchanged.
- `.pptx` decks are extracted and indexed (#6938). `pptx` was absent from both `EXTRACT_EXTS` and the walker's `SOURCE_EXTS` and no PowerPoint extractor existed, so every deck in an indexed tree produced zero chunks — 53 files under one measured corpus root yielded nothing. The new extractor reads `ppt/slides/slide<N>.xml` in numeric slide order (not entry order, where `slide10` precedes `slide2`), emits one paragraph per `<a:p>`, and appends a slide's speaker notes (`ppt/notesSlides/notesSlide<N>.xml`) directly after that slide's own text. A corrupt, truncated, or non-zip `.pptx` returns an `ExtractError::Pptx`, never a panic; a zip carrying no slide part is an error rather than a successful empty extraction. **An existing index gains no `.pptx` content until it is reindexed** (`trusty-search index <path>`, or `POST /indexes/:id/reindex`): the M005 re-chunk reads through the same `read_content` seam and so picks the extractor up automatically, but it re-chunks only files already in the corpus, and a `.pptx` was never walked into one.
- The `.docx` and `.pptx` extractors share one bounded zip-part reader and one run-text decoder (`core::extract::ooxml`), rather than parsing the OOXML container and its `<w:t>`/`<a:t>` runs two ways (#6938). Each caller passes its own error constructor, so a failure still names the format the caller handed in. No `.docx` behavior changed.
- **The residency sweep can no longer detach an index out from under a reindex that started mid-park.** The sweep read `reindex_progress` once and then called `cold_park_index`, which does a filesystem write (`persist_before_park`, #6870) before it removes the registry entry. A `POST /indexes/<id>/reindex` arriving during that write inserted its `Running` progress and spawned against the SAME `Arc<IndexHandle>`, so the #3995 `Arc::ptr_eq` identity guard saw an undisturbed handle and the detach succeeded anyway. The reindex task then kept writing `handle.stages` on an `Arc` no later request could reach, and the first query afterwards lazily rebuilt a fresh handle from the cold entry — the reindex completed into nothing and its status stayed wedged. The park now re-reads the caller's reindex state immediately before the detach and aborts when a reindex is `Running`, rolling its own cold-store insertion back identity-guarded so the index is left exactly as it was found: hot in the registry, absent from the cold store. The next sweep tick retries ([#6957](https://github.com/bobmatnyc/trusty-tools/issues/6957))
- HNSW snapshots now capture the graph and key maps at one completed mutation boundary, preventing concurrent indexing from producing a binary that warm boot rejects against its sidecar. Key rewrites stay dirty until persisted, and snapshot publication stages both files, restores the previous sidecar on binary rename failure, and preserves deletion accounting until publication succeeds ([#6961](https://github.com/bobmatnyc/trusty-tools/issues/6961)).
- Keep sidecar health PIDs current across restart gaps, and retire old PID forwarding tasks safely during shutdown and replacement (#6967).
- Preserve the corpus's applied migration version during a forced reindex so restarting does not replay completed migrations and change vector coverage (#6985).
- A forced reindex no longer leaves chunks for files that were deleted or that
  stopped matching the walker's include set. Force stages an empty corpus and
  skips the prune pass, so the promoted redb rows were already correct — but
  the warm chunk map, the BM25 index and the vector store kept the obsolete
  chunks, deferred embedding re-created their vectors, and the next graceful
  shutdown flush wrote them back into the promoted corpus. A confirmed force
  promotion now reconciles the warm state to the promoted corpus's chunk ids,
  re-confirming each candidate against the corpus immediately before dropping
  it so a concurrent `index-file` cannot lose its vector. Incremental
  reindexes are unchanged. (#7004)
- Apply each index's current subtree, extension, exclusion, and ignore rules to filesystem watcher updates and dropped-event reconciliation, so excluded metadata stays out of search after configuration changes.
- A filesystem error while resolving a saved file no longer deletes that file's chunks (#7396). `apply_modified` routed every negative answer from `admits` into the removal path, and `admits` answered negative when `path.canonicalize()` merely failed — so one `EACCES`, one network-mount hiccup, or a save landing inside an atomic-rename window purged the file from the index. Admission is now three-valued: only a definite policy exclusion, or a path confirmed absent by a second check, may remove anything. An undecidable answer leaves the index untouched, warns, and re-arms a rescan to settle the path from disk.
- A dropped-event rescan whose index has no registry handle now re-arms instead of being discarded (#7396). The watch loop answered an absent handle with a bare `continue` — no log line, no failure count, no retry — while the paths the OS dropped were already unrecoverable, so a handle missing for a moment cost the index an unknown set of file changes permanently. The registry lookup moved inside the pass: an absent handle is now `RescanError::UnregisteredIndex`, which flows through the same failure counting and backoff retry every other incomplete pass uses.
- A batch of undecidable live admissions now costs one full-tree reconcile rather than one per event (#7396). The causes are not per-file — a mount that answered with an error, a directory the daemon lost access to — so every file under them defers at once, and each defer armed its own detached timer and its own reconcile of the whole watched tree. Both the defer path and the failed-pass retry now arm through one `RescanGate` per watch task, which drops a defer while a rescan is already outstanding and re-opens as the watch loop takes that `Rescan` off its channel.
- Refuse a `TRUSTY_DATA_DIR` that names the operator's production data directory when the process is a `cargo test` binary, falling back to the isolated per-process test directory. The override was read before the #4255 test-harness guard, so anyone who exports it — the documented isolated-instance workflow — had no guard at all and every persisting handler under test wrote fixture indexes and roots into the live `indexes.toml` and `roots.toml`. Any other override is honoured unchanged (#7599).
- `grep`'s `glob` parameter no longer returns a silent zero for real indexed paths (#7674). A glob with no `/` now matches by basename at any depth (`rg -g` parity, so `savings.rs` reaches `a/b/savings.rs`), and an absolute glob is resolved against the index root so a `file` value copied out of a `search` result can be pasted verbatim. A request that supplies a `glob` now carries a `meta` object reporting the normalized glob, how many indexed files it selected, and the corpus size — `glob_matched_files: 0` states in words that the filter, not the pattern, produced the empty `matches` array. An unparseable glob remains a `400`, never an empty result.
- Hybrid `search` no longer ranks a semantic guess above a literal occurrence. A query naming an explicitly quoted string, an identifier carrying an underscore, `::` or a camelCase boundary (optionally behind `fn`/`struct`/`const`), a bare filename or path-shaped suffix (`session_mcp_scope.rs`, `indexer/search/exact.rs`, matched against each chunk's path), or an issue reference (`#7675`) now gets an exact-match floor: every chunk carrying that literal ranks above every chunk that does not — declaration first, live before archived, then the caller's branch preference — with the vector lanes ordering only the remainder. An unquoted multi-word phrase is a conceptual query and earns nothing. Candidates come from the BM25 postings rather than a scan of every chunk's content, so the lane stays sub-millisecond on a 100k-chunk index. A filename/path match's contribution to the floor is capped at a small constant (`FILENAME_HIT_CAP`) so a basename as common as `mod.rs` cannot flood the page with an arbitrary subset of unrelated files, and an exact path-suffix match ranks ahead of a same-basename-only one. `meta.exact_match_floor` and `meta.exact_match_literal` report which literal decided the top hit; `meta.exact_match_degraded` and `meta.exact_match_full_scan` report a lane that could not run and a postings prefilter that was unavailable, so an absent floor is never mistaken for an absent literal. A query naming no literal, or one that occurs nowhere in the corpus, ranks exactly as before (#7675).
- A non-boolean `compact` on `search`, `search_all`, `search_lexical`, `search_semantic`, or `search_kg` is now rejected with `InvalidParams` instead of being read as `false`. `compact: "true"` used to return full hits byte-identical to a call that never asked for compaction (#7676).
- Index `src/bin/**` and `src/coverage/**` sources again. `bin`, `coverage` — and the other names that mean build output in one ecosystem and source in another (`out`, `build`, `dist`, `classes`, `generated*`) — now prune only at a build-output location, never directly under `src/`, `tests/`, `benches/` or `examples/`. Matching on basename at any depth had hidden 301 tracked `.rs` files in this workspace, the whole `tm` CLI among them. The walk, the file watcher and the reconcile mtime walk share one predicate, so they cannot disagree about a path. An index built before this change is missing those files and needs one `trusty-search index <path> --force` to pick them up; `trusty-search doctor` says so (#7694).
- Exclude Terraform state blobs from indexing by default: `*.tfstate` (any stem — `terraform.tfstate`, `dev.tfstate`, `prod.tfstate`) and `*.tfstate.backup`, matched on file name/extension at any depth. A repo-wide grep for a common word once returned noise dominated by a large `.tfstate` blob instead of relevant source lines. A directory merely named `tfstate` is unaffected — only the basename is matched (#7722).
- `trusty-search index <root> --force` on a root already registered under another index id now reindexes that index instead of failing with `daemon returned 409 Conflict for POST /indexes`, which contradicted the flag's own `--help` ([#7758](https://github.com/bobmatnyc/trusty-tools/issues/7758)). Without `--force` the refusal is unchanged.
- The daemon's Unix socket path now honours `TRUSTY_DATA_DIR` / `--data-dir`, so a second instance no longer tries to bind the production daemon's socket and refuses to start ([#7801](https://github.com/bobmatnyc/trusty-tools/issues/7801)). `TRUSTY_DATA_DIR` is the authoritative override for isolating an instance end to end; a client reaches an isolated daemon by exporting the same value or by setting `TRUSTY_SEARCH_SOCKET`.
- `trusty-search index --no-kg` with no other filter set no longer drops `skip_kg` on the wire — the empty-filter fast path substituted default filters ([#313](https://github.com/bobmatnyc/trusty-tools/issues/313)).
- The shutdown flush and the incremental persister no longer overwrite a populated `chunks.json` with an empty in-memory corpus, or with a corpus this indexer never loaded from that file. The write is refused, logged at ERROR with a running refusal count, and returned as an error; the snapshot is left byte-identical (#7920)
- A reindex whose staged corpus swap cannot re-attach the durable corpus (for example because another daemon holds `index.redb`) now quarantines the index instead of leaving it detached and reporting healthy. The index reports its corpus unavailable, logs an ERROR naming the index, and the shutdown flush and incremental persister refuse to write `chunks.json` or the HNSW snapshot for it (#7920)
- That detached-corpus quarantine is now refused, in release builds too, when a corpus was re-attached between the swap's release and the quarantine call. Quarantining then would have left an index marked write-quarantined while holding a working corpus — a state no later corpus open clears — and only a `debug_assert!` stood against it (#7920)
- The M002/M004 absolute-to-relative path migrations no longer lose chunks. A chunk whose root-relative id is already held by another row keeps its absolute id and is reported as a warning with a count and a reason, instead of overwriting that row and deleting itself; a chunk whose id does not embed its file path has `file` rewritten in place instead of being upserted and then deleted under the same key. The rewrite runs in one redb transaction that re-checks each target id and the row count, so a crash, a concurrent write, or a count mismatch commits nothing and a row written after the migration started is never overwritten. A row whose content changed after the migration loaded it, even under the same id and path, keeps its new content and its absolute id, and is counted and logged as a warning (#7923)
- The `chunks.json` → `index.redb` migration no longer stamps schema v1 after a failure: a corrupt snapshot, a missing corpus store, a failed redb write, or a redb row count below the migrated count now fails the step so the next boot retries it, and the snapshot is left in place. Duplicate ids inside the snapshot are counted and logged instead of being folded away silently (#7923)
- The `core::memguard` RSS-liveness test no longer fails under parallel test load. It used to sample the whole test binary either side of its own 128 MB allocation, so a sibling test freeing memory inside that window drove the reading down and looked like a stale sampler. The growth pair is now sampled against a quiet child process, which also exercises the arbitrary-pid path the sampler exists for (#7926).
- Every MCP boolean flag now rejects a wrong-typed value with an `INVALID_PARAMS` error naming the parameter and the expected type, instead of silently reading it as the default. `exclude_archived`, `serial`, `full_content`, `include_source`, `follow_links`, `check`, `confirm`, and `grep`'s `case_insensitive` / `multiline` / `fixed_strings` / `files_with_matches` / `invert_match` / `word_regexp` used to map `"true"` (a string) onto `false` with nothing in the response to say the flag was dropped. An absent flag still means the documented default (#7927).
- The `chunks.json` overwrite guard no longer refuses every save from a store-less, non-quarantined indexer whose target file is unreadable. The unreadable bytes are renamed to a `.corrupt` sidecar (numbered `.corrupt.1`, `.corrupt.2`, … on collision, so a later occurrence never clobbers an earlier one) and the write lands; a write-quarantined or corpus-detached writer is still refused, a preservation that cannot run falls back to the refusal, and nothing is ever destroyed (#7980).
- A staged reindex promotion whose rename or re-open FAILED no longer reports `ReindexStatus::Complete`. That arm releases the staging store and quarantines the index, so the run ended holding no corpus while stamping `last_indexed_at` and a HEAD-SHA marker claiming the live corpus was current; the terminal status is now `Failed` and neither stamp is written. Only the refused-promotion arm was excluded before (#7991, #7920).
- The unreadable-snapshot sidecar now claims its `.corrupt[.N]` slot atomically with `create_new` instead of probing with `exists()` and renaming afterwards. Two writers preserving the same snapshot could compute the same free name between the probe and the rename, and `rename(2)` replaces its destination silently — destroying the copy the first writer had just preserved (#7980).
- Staged reindex promotion no longer renames over a live `index.redb` another process holds open. The commit takes redb's own advisory lock (`flock` on macOS and Linux, the same primitive `redb::Database` takes) on the live file and holds it across the rename; a held, unlockable, or unopenable live file defers the promotion with the staged corpus and the live corpus both intact. A deferred run reports the new `ReindexStatus::PromotionDeferred` terminal status instead of `Complete`, and `GET /indexes/:id/status` carries a `promotion_deferred` object saying why — before, a refused promotion looked like a healthy completed reindex while the live corpus stayed stale (#7991).

### Changed

- **`TRUSTY_EMBEDDER=http://…` is refused at startup instead of dialling a listener that no longer exists.** [#6289](https://github.com/bobmatnyc/trusty-tools/issues/6289) retired `trusty-embedderd --http` under ADR-0032, so the HTTP arm and its `RemoteEmbedderAdapter` are deleted; the error names ADR-0032 and points at `TRUSTY_EMBEDDER=unix:/path/to/trusty-embedderd.sock`, which reaches the same daemon over its hardened socket. Falling through to the auto-spawn default would have left an operator believing their manually managed daemon was in the loop when it was not
- An MCP read tool called with no `index_id` on an unpinned session now returns the registered indexes plus a retry hint as a successful result, instead of erroring. Applies to `search`, `search_lexical`, `search_semantic`, `search_kg`, `typeahead`, and `index_status`; `grep` and `search_all` already fanned out. `index_id` is no longer `required` in those tools' schemas. The mutating tools — `index_file`, `remove_file`, `delete_index`, `reindex` — keep the error (#6317).
- **A host below 16 GB now degrades instead of refusing to start.** `trusty-search start` used to `bail!` with "requires at least 16 GB of RAM", so a 12 GB laptop got no search at all rather than a smaller one. It now warns once and serves on the reduced `MemoryTier::Degraded` caps (embedding cache 500, BM25 corpus 50 000, KG nodes 75 000, batch-size hard cap 64 — half of Medium's row). `TRUSTY_SKIP_RAM_CHECK=1` still works: it silences the advisory now that there is no exit for it to bypass ([#6820](https://github.com/bobmatnyc/trusty-tools/issues/6820))
- **The tier primitives moved to `trusty_common::machine_tier` and are re-exported unchanged.** The RAM read, `MemoryTier`, and the proportional formulas were private to this crate, so trusty-memory could not read them and drifted. `core::memory_policy::{detect_total_ram_mb, MemoryTier}` still resolve, and `MemoryPolicy` now layers this daemon's own caps and env overrides on top of a shared `MachineBudget`. A 16/24/32/64/128 GB host resolves to exactly the numbers it did before — `MemoryTier` gained a `Degraded` variant and is now a re-export, which is why this is a MINOR bump
- **The `core::memory_policy::compute` module is renamed `core::memory_policy::coreml`; nothing a caller names moved, so there is nothing to change.** It holds only the CoreML batch-size and tripwire knobs, which are this daemon's embedding-pipeline concern rather than machine-tier policy; the proportional formulas that shared the file went to trusty-common. `resolve_coreml_batch_size`, `resolve_coreml_tripwire_mb`, and the four `COREML_*` constants keep their public paths
- **The resident-index cap is on by default and scales with the machine.** `TRUSTY_MAX_RESIDENT_INDEXES` shipped built and tested in #2161 and then sat disabled, so any index queried even once stayed resident for the daemon's whole lifetime — 56 resident indexes and 15 GB of heap on the 128 GB reporting host, 35 of them never queried. An unset value now resolves to the machine tier's default (`Degraded` 2, `Medium` 8, `Large` 12, `XLarge` 16) instead of to "off". A number is still honoured verbatim, `0` included, so a host that already sets the variable is unaffected ([#6821](https://github.com/bobmatnyc/trusty-tools/issues/6821))
- **`TRUSTY_MAX_RESIDENT_INDEXES=off` is the new way to turn residency off.** `0` could not take that role because it already means "park every resident index on the next sweep". An unparseable value warns and falls back to the tier default rather than silently restoring the unbounded pre-#6821 growth ([#6821](https://github.com/bobmatnyc/trusty-tools/issues/6821))
- **Warm-boot inherits the same cap when `TRUSTY_WARMBOOT_MAX_INDEXES` is unset.** Otherwise a boot eagerly loads every registered index and waits up to `TRUSTY_RESIDENCY_SWEEP_SECS` for the sweep to park them back down; it is that transient peak, not the steady state, that a 16 GB host cannot absorb. Ordering is unchanged — most-recently-used first, and an index that was never queried and never indexed is always in the deferred remainder ([#6821](https://github.com/bobmatnyc/trusty-tools/issues/6821))
- **New indexes store their vectors as `f16` by default; existing indexes keep the precision they were built with until `trusty-search quantize` is run.** `TRUSTY_VECTOR_QUANT` now defaults to `f16` instead of `f32`, so every index created from this version on stores half-precision vectors — half the vector bytes in RAM and on disk. Recall@10 measures 1.00, the same as f32, on the `ooc_quick_wins` fixture's query set. Set `TRUSTY_VECTOR_QUANT=f32` to keep full precision; `i8` is unchanged and stays opt-in. An empty value now means "unset" and resolves to the default rather than to `f32`.
- Existing indexes are untouched by the flip: usearch records the scalar kind in the snapshot header and rebuilds the metric from it on every open, so opening an f32 index under the new default reads it as f32 and rewrites no bytes. Converting one is the explicit `trusty-search quantize` backfill.
- Corrected the `TRUSTY_VECTOR_QUANT` memory-tuning entry, which claimed a forced reindex adopts a new precision. It does not — the vector store is built once at warm-boot and a reindex upserts into it, so `reindex --force` re-embeds at the old precision.
- **Internal: `lazy_loader::cold_park_index` takes a fifth argument.** No daemon behaviour, CLI flag or environment variable changes here — the effect an operator sees is the park/reindex race fix listed under Fixed above. `reindex_in_flight: impl FnOnce() -> bool` is the late reindex re-check the park now runs immediately before it detaches the handle (#6957). The caller supplies it as a closure so the residency module keeps depending on neither `SearchAppState` nor `ReindexStatus` — the same shape `root_gate::evaluate_root_move` uses for its registry read. A caller that tracks no reindex state passes `|| false` ([#6957](https://github.com/bobmatnyc/trusty-tools/issues/6957))
- **`VectorStore::search_filtered` takes a fifth argument, `shapes: ChunkIdShapes`.** An out-of-tree `VectorStore` implementation, or a caller invoking the trait method directly, must add it; every in-tree store and every daemon call site already pass it, so no CLI flag, MCP tool, HTTP endpoint or environment variable changes here. The filter needs the caller index's chunk-id shape policy to tell a pre-M005 index's legacy named ids from a migrated index's new-only ids while it parses them ([#6902](https://github.com/bobmatnyc/trusty-tools/issues/6902))

### Removed

- Delete `core/output.rs`, an orphaned module no `mod` declaration ever referenced, so it never compiled and none of its tests ran (#6053).

### Security

- The chat-attachment XLSX bounds validator now follows the package and workbook
  relationships to every sheet instead of scanning only `xl/worksheets/*.xml`, requires an
  explicit `r` coordinate on each cell, bounds `sharedStrings.xml` allocation hints, and
  rejects a package whose ZIP parts differ only by letter case or slash direction as
  ambiguous — a crafted workbook can no longer reach calamine's range allocation through a
  relationship target outside the conventional prefix (#7655).

### Documentation

- `service::rpc::streams`' module doc described the pre-#7217 transport, where
  the server learned of a disconnect only at its next write and an abandoned
  reindex producer could stay parked for a stall's duration or until the
  progress record's 60 s garbage collection. `write_stream` now reads the peer
  off the socket, so a closed client ends the handler within one poll interval
  and the dropped receiver reaches every producer through its
  `Sender::closed()` arm. `REINDEX_PROGRESS_TTL_SECS` still expires the progress
  record to bound daemon memory (#75); it is no longer what frees the producer.
  No behaviour change here — doc only.
  ([#7217](https://github.com/bobmatnyc/trusty-tools/issues/7217))

## [0.52.0] — 2026-09-02

### Added

- `GET /health` names the indexes behind `warmboot_summary.indexes_stage_failed`
  in a new top-level `indexes_stage_failed_ids` array (#6688). Until now the
  response carried counts only, so a consumer reading `indexes_stage_failed: 1`
  on a 41-index daemon had to poll `GET /indexes/:id/status` for every
  registration to find the broken one. The ids come from the same
  `IndexStages::any_failed()` predicate, in the same registry scan, as the
  counter, so the two can never disagree; they are sorted, because the registry
  iterates arbitrarily. The field is optional and omitted entirely when nothing
  is failing — every existing counter keeps its exact shape, and a consumer
  built against an older daemon needs no change. A consumer that mirrors the
  field must spell it `Option<Vec<String>>` or add `#[serde(default)]`; a bare
  `Vec<String>` hard-fails against a daemon that omits it.
- The Health page names the indexes with a failed lane, from the `indexes_stage_failed_ids` array [#6694](https://github.com/bobmatnyc/trusty-tools/pull/6694) added to `GET /health`, instead of leaving an operator to poll every registered index to find the one behind a count. The card says outright that a lane can report `ready` and still be empty, because `IndexStages::any_failed()` cannot see the zero-vector case ([#6689](https://github.com/bobmatnyc/trusty-tools/issues/6689))

### Fixed

- `detect_project` refuses to derive an index id from the home directory or the
  filesystem root instead of using their basename (#6550). Running a
  project-scoped command from `$HOME` derived an index named after the
  operator; it now returns `ProjectRootRefused`, which the CLI reports with the
  refused path and a pointer to `--index <id>`. `detect_project` and
  `index_resolve::resolve_index` are fallible as a result.
- An FSEvents-overflow rescan no longer re-parses and re-commits the whole corpus when nothing changed. Every walked file is still read and fingerprinted, so full-tree coverage is unchanged, but a file whose content matches what the index already holds now skips the tree-sitter parse, the embed, and the redb commit. Observed before the fix: 22 overflow passes in 48h, each reporting 17,284 files reindexed and 183,348 chunks committed on an untouched tree (#6570).
  - The fingerprint cache is warmed from the durable corpus when the process has not populated it, so the first overflow after a daemon restart is cheap too.
  - The daemon's own colocated `.trusty-search/` storage joins the walker's skip list. It sits inside the watched root and is rewritten by every commit, and the watcher's per-event filter reads that list and never consults `.gitignore`.
  - The reconcile log line adds `files_unchanged`, which is what says whether an overflow found real work.
- A file whose chunks collide on id is indexed and searchable again. `make_chunk_id` omits the end line, so a minified JS bundle — one line, many single-letter declarations — produced repeated ids. `UsearchStore::upsert_batch` resolved one key for all of them, added the first, failed every later one with usearch's "Duplicate keys not allowed in high-level wrappers", then rolled back the id-to-key mapping the successful add had installed, leaving a vector nothing could reach (#6571).
  - `chunk_ast` now drops a chunk whose id an earlier chunk in the same file already claimed, so the duplicates are never embedded.
  - `upsert_batch` collapses duplicate ids at the boundary that owns the one-vector-per-id contract.
  - The skip warning reports the error the add actually returned instead of asserting a NaN or zero vector it did not observe.
- `trusty-search start`'s "daemon already running" refusal now names the remedy,
  not just the pid (#6590). When a truncated shutdown leaves launchd respawning
  the old binary, every subsequent start refuses against that orphan — one
  reinstall looped 17 times on a message whose only advice was `trusty-search
  stop`, which the operator had already run. The text now gives the signal to
  send (`kill -TERM <pid>`), the seconds to allow for the index-snapshot flush,
  and a warning against SIGKILL. Under launchd it says `KeepAlive` starts the
  replacement, so the operator does not race it with a manual `start`;
  unsupervised, it names the re-run.
- A bare `trusty-search start` now refuses when a daemon is already running,
  instead of reporting success (#6590). Without `--foreground`, `start` forks a
  detached `--foreground` child with its stdio on `/dev/null` and returns — and
  the already-running check ran only inside that child. The child raised the
  refusal into `/dev/null` while the parent had already printed "Daemon starting
  in background (pid N)" and exited 0, so an operator was told a daemon started
  when none had. The parent runs the check before forking now and exits non-zero
  with the same remedy text (the pid, `kill -TERM <pid>`, and the flush window).
  The `--foreground` path is unchanged: launchd and systemd never fork here and
  reach the same check where they always did.
- **The dashboard showed an index with an empty vector store as green.** Expanding an index rendered its semantic lane straight from `stages.semantic.status`, and that status reports on the last embedding pass rather than on what the vector store holds — so `tm-trusty-tools-19` (58,415 chunks) and `tm-trusty-tools-21` (58,167 chunks) read `ready`, advertised `vector` in `search_capabilities`, and returned nothing for every vector query, while their `hnsw.usearch` files sat at 112 bytes against ~98 MB for healthy same-size siblings ([#6689](https://github.com/bobmatnyc/trusty-tools/issues/6689))
  - the lane badge is now computed from the stage, the advertised capability and `semantic_coverage.vectors_present` together; an index with a nonzero chunk count that advertises `vector` and holds zero vectors renders `Empty` in red, with the chunk count it should have covered
  - a `Healthy` / `Degraded` verdict sits above the three lanes, naming every failed lane and carrying the daemon's own failure string, so an operator reads one badge rather than combining three
  - the semantic lane also shows cumulative coverage (`0 / 58,415 vectors stored`) beside the existing per-boot `embedded/total`, which counts only this boot's pass and reads `0` on a healthy index whose snapshot was already current (#4787)
  - `skip_vector`, `lexical_only`, a `skipped` semantic stage and the daemon's own `no_vector_store` are all left alone — none of them is at fault for holding no vectors — and a lane still embedding has not yet been granted the `vector` capability the flag requires, so it is not flagged for being unfinished

### Changed

- `service::shutdown_budget::CLEANUP_RESERVE` is now an alias of
  `trusty_common::shutdown::CLEANUP_RESERVE`, and `ShutdownBudget` subtracts it
  through `shutdown::plannable_grace_from` instead of doing the saturating
  subtraction itself (#6601). The UDS serve loop reserves the same time from the
  same window for the same reason, so the policy has one definition. No number
  changes: the reserve is still 5 s and a window shorter than it still yields an
  immediately-exhausted budget.

## [0.51.0] — 2026-09-01

### Added

- Per-index embedding pause/resume over the socket: `search.index.pause_embedding` and `search.index.resume_embedding` take `{"index_id"}` and answer `{"index_id", "embedding_paused"}`. Both are idempotent and refuse an unknown index with `404`. A paused index stops embedding at its next batch boundary and keeps its pending work; BM25, KG and the file watcher are unaffected. The state is in-memory and does not survive a daemon restart (#6524).
- `search.index.status`'s `stages.semantic` carries `paused: bool` beside the existing `status`, so a consumer can tell a parked stage from a running one without a new status variant (#6524).
- Per-index file-change feed: `search.index.file_events` replays the last 200 watcher-observed changes — `{path, kind: "modified"|"removed"|"rescan", at_unix_ms}`, path relative to the index root — then streams live ones. In-memory only (#6524).

### Removed

- `CodeIndexer::embed_deferred_chunks` — folded into `embed_deferred_chunks_gated(progress_tx, pause)`, which does the same work and takes an optional pause gate. Pass `pause: None` for the previous behaviour. Keeping both left a second, unguarded entry point to a durable write, which `scripts/check_teardown_guard.sh` flags (#6524, #3049).

### Documentation

- Fixed a broken intra-doc link on `CodeIndexer::pending_embed_count`, and four
  stale prose references beside it. All named `embed_deferred_chunks`, which
  #6524 renamed to `embed_deferred_chunks_gated` (#6549).

## [0.50.0] — 2026-08-31

### Breaking

- `SearchAppState` gained a new public field, `allowlist_paths`, to carry the
  allowlist-gate configuration wired in this release. The struct is not
  `#[non_exhaustive]`, so any external struct-literal construction of
  `SearchAppState` no longer compiles — construct it via `SearchAppState::new`
  and `with_allowlist_paths` instead (#767).
- `PersistedIndex` is now `#[non_exhaustive]`, so future field additions stay non-breaking by construction. Construct it with `PersistedIndex::new(id, root_path)` (or `Default::default()`) and assign the fields you need — every field remains `pub`, so only the struct-literal syntax is withdrawn, not write access (#4390, #4391).
- `save_then_merge_contrib` returns `(Option<Arc<SymbolGraph>>,
  ContribMergeOutcome)` and `CodeIndexer::rebuild_symbol_graph_now` returns
  `ContribMergeOutcome`. Both were previously infallible-looking; callers that
  ignore the outcome are unaffected in behaviour, but this is a breaking change
  to the library API.
- `/health`'s `warmboot_summary.indexes_corpus_failed` now counts only indexes
  whose durable corpus failed to open. It was computed from
  `IndexStages::any_failed()`, so an index whose SEMANTIC lane died — corpus
  perfectly healthy — incremented a counter named for corpus-open failures.
  Two investigations in one day read the name literally, checked every index's
  `corpus_open_failure` (correctly `null`), found nothing, and dismissed a live
  count of `1` as a stale boot snapshot; the real cause was one index with
  `stages.semantic = "failed"`. The count is now read from
  `CodeIndexer::corpus_open_failed`, the same flag `GET /indexes/:id/status`
  reports, so the two surfaces can no longer disagree (issue #5927).
- A new `warmboot_summary.indexes_stage_failed` carries the any-lane count
  under a name that states what it measures. It is a strict superset of
  `indexes_corpus_failed` — a corpus-open failure fails every lane — and it is
  what forces `warm_boot_degraded` and the top-level `status: "degraded"`, so
  no daemon that used to report degraded stops doing so. A consumer that reads
  `indexes_corpus_failed` as "any lane failed" should move to the new key;
  monitors polling `warm_boot_degraded` or `status` need no change.

### Added

- **New regression tests guard the #4045 re-regressed fixes.** `tests_4045` (`commands::start`) asserts single-registration-per-corpus against the registry warm boot populates, driven through the colocated discovery scan that #3929 introduced — the path the #2305 / #2336 call-site guards do not sit on. No source behavior change; the crate's version was bumped only to keep main's version-parity gate green (`check-pr-version-bump.sh`).
- **`trusty-search serve`'s `TRUSTY_INDEX` precedence is now pinned by tests, so one argless `["serve"]` MCP declaration can be shared across projects** ([#4181](https://github.com/bobmatnyc/trusty-tools/issues/4181)). No behaviour change: `serve` already read `TRUSTY_INDEX`, with an explicit `--index` outranking it and the `--project` fallback of [#1373](https://github.com/bobmatnyc/trusty-tools/issues/1373) intact when neither is set. Verified end to end against the binary on all four combinations before anything was written
  - the source read as though it did not work, which is what earned the tests: `Serve` declares `#[arg(long)] index` with no `env`, looking like a second argument that shadows the `global = true, env = "TRUSTY_INDEX"` field on `Cli`. Both spell the same clap id, so clap propagates the one argument, environment value included
  - dropping `global` from `Cli::index`, renaming either field, or giving `Serve` an id of its own would break the argless declaration silently; `commands::serve::index_env_tests` now fails instead — confirmed by making that exact edit and watching `env_alone_pins_the_index` report `left: None`
  - the environment rows run in a child process, because clap reads `env` from the live process environment and mutating it in-process would race the rest of the binary's tests
  - `main`'s `Serve` arm now calls `commands::serve::resolve_pinned_index`, so the precedence is one function the tests can call rather than a match arm they would have to re-implement
- **A reindex now refuses a tree too large to index completely, instead of letting `TRUSTY_MAX_CHUNKS` truncate it into a corpus that reports success.** `create_index` accepted any `root_path`, and the only ceiling downstream dropped chunks past the cap and still emitted `complete` — a silently-partial index returns empty results a caller cannot tell from a legitimate miss. `service::index_budget::IndexBudget` checks the POST-FILTER walk (after `.gitignore`, `SKIP_DIRS`, `extra_skip_dirs`, `exclude_globs`, `extensions`, `path_filter`) against a file-count and total-byte ceiling before any staging corpus is opened, so a refusal leaves the existing index byte-identical. The refusal marks the reindex `Failed`, emits a fatal SSE frame, and sets `last_walk_error`, which `GET /indexes/:id/status` already reports and `/health` already reads as degraded (closes [#4356](https://github.com/bobmatnyc/trusty-tools/issues/4356))
  - defaults are `TRUSTY_MAX_INDEX_FILES=50000` and `TRUSTY_MAX_INDEX_BYTES=2147483648` (2 GiB); either set to `0` disables that dimension
  - **behaviour change:** an index whose walk exceeds either ceiling now fails where it previously completed (possibly truncated). The intended remedy is to narrow the index — `exclude_globs`, `extra_skip_dirs`, `include_paths`, `extensions` via `POST /indexes` or `PATCH /indexes/:id/config` — and the refusal message names both that and the env override
  - the ceiling is machine-wide daemon policy. The issue's literal ask — per-`create_index` `max_file_count` / `max_total_size` — is NOT delivered, so a caller who legitimately wants one oversized index must narrow it or raise the ceiling for every index on the box
  - the refusal fails every lane that was going to run (`mark_reindex_failed_before_lexical`) rather than reusing `mark_reindex_failed`, which leaves `lexical` alone under an invariant that only holds once the BM25 lane was genuinely built. Reusing it here stranded `lexical` at `InProgress` — an index stuck mid-walk with no reindex in flight
  - the refusal emits exactly ONE terminal SSE frame. It disarms `ReindexTerminationGuard` after pushing its own, so the guard's `Drop` no longer broadcasts a second `fatal` frame reading "exited unexpectedly (panic or cancellation)" — the CLI prints every error frame, so an operator who narrowed their index correctly was being sent to hunt a panic backtrace that did not exist
  - the tree walk and the budget check both run on the tokio blocking pool rather than a runtime worker. Both call `std::fs::metadata` over the same paths — `walker::should_skip_path`'s size guard stats every candidate, then `IndexBudget::check` sums the survivors — and on a network mount a stalled `stat()` blocks for as long as the kernel takes, so one `spawn_blocking` hop covers both and a stall costs a pool thread instead of freezing a worker. No wall-clock deadline: unlike `warm_boot::probe`, which needs only a yes/no about a volume and can abandon a frozen thread, this path needs the file list itself
  - test isolation: the two tests that set `TRUSTY_MAX_INDEX_FILES` live in their own test binary, `tests/index_budget_env.rs`. Every non-serial test in `service::reindex::tests` drives a reindex that reads that variable through `IndexBudget::from_env()`, so a process-wide override could refuse their walks as over-budget, and `#[serial]` does not order them against the non-serial majority ([#3769](https://github.com/bobmatnyc/trusty-tools/issues/3769)). The third env-touching test no longer writes env at all — `env_limit`'s parse branch is now a pure `parse_limit` it can call directly
- **The `create_index` MCP tool forwards `exclude_globs`.** `POST /indexes` has accepted the field since the repo-config work, but the tool only ever sent `id`, `root_path`, and `follow_links`, so an MCP caller could not narrow a large tree at registration time
  - one non-string entry rejects the whole array. `["**/a/**", 1]` used to forward just the string entries, narrowing the index by less than the caller wrote; `[1, 2]` was already rejected whole, so the two spellings now agree
- `trusty-search setup` now registers the MCP server with the Codex CLI as well as Claude Code, writing `[mcp_servers.trusty-search]` with `command = "trusty-search"` and `args = ["serve"]` into `~/.codex/config.toml`. Re-running it repairs a registration whose `args` is empty, a joined string, or a nested JSON string such as `["[\"serve\"]"]` — all three exec a process that prints help and exits before MCP initialization while Codex still lists the connection as enabled. Other tables and comments in the config are preserved (closes [#5264](https://github.com/bobmatnyc/trusty-tools/issues/5264))
- `search_health` now returns a structured diagnostic instead of forwarding `GET /health` verbatim. It names the daemon that answered — base URL, version, index and chunk counts — so a healthy daemon that is not yours is visible, and separates "nothing is listening" from "answered badly" from "healthy, but this project has no index" from "no index could be named, so nothing about this project was checked". Every non-ok verdict carries a `remediation` naming the command that fixes it, and callers branch on `healthy` rather than on the call succeeding. Optional `index_id` argument; otherwise the session pin, then the working directory, decides which index is checked (#5264).
- `trusty-search doctor` checks the MCP-client registrations `trusty-search setup` writes — Codex's `~/.codex/config.toml` and Claude Code's two global settings files — reporting each one's executable and version, effective arguments, selected project/index, daemon ownership, and remediation. A registration missing the `serve` argument, which launches the bare binary and never enters MCP mode, is now an error rather than something nothing on the machine reported. When neither global Claude settings file exists, doctor still emits a warning naming the project-local files it does not scan, so that case reads as a stated scope limit rather than silence (#5264).
- **A bare `trusty-search serve` now scopes its MCP session to the working directory, and says which index it chose and why** ([#5264](https://github.com/bobmatnyc/trusty-tools/issues/5264)). `setup` writes `args = ["serve"]` with no `--index`/`--project`, and ADR-0042 left the per-project index to `TRUSTY_INDEX` — which `tm launch` injects into each `claude` process. Codex is not launched by tm, so nothing injected it and every session `setup` created was unpinned: each `search`, `grep`, `chat`, or `index_status` call had to carry an explicit `index_id` or fail. The index is now resolved from the process's working directory instead, so one argless registration still works across every project and nothing is baked into `~/.codex/config.toml`
  - the pin reaches every project-scoped tool, not just one: they all resolve through the session pin already, so the working-directory tier is applied once at startup rather than added to each tool
  - **a derived index is confirmed against the daemon before it is pinned.** `derive_index_id` is a bare path basename, so two unrelated checkouts both named `api` derive the same id; pinning on the id alone would have served one project's code as the other's and looked healthy doing it. The daemon's `root_path` is compared against the root the id came from, and a mismatch refuses the pin and names the conflicting root
  - a working directory that is unindexed, that collides, or that cannot be confirmed because the daemon is unreachable leaves the session unpinned and prints why — the behaviour a bare `serve` already had, so a refusal costs nothing that previously worked, and explicit `index_id` calls keep working
  - an explicit `--index` (or `TRUSTY_INDEX`) or `--project` still wins outright and skips the working-directory probe entirely; the startup line now names the source, e.g. `pinned to index my-index (from working directory)` vs `(from --index / TRUSTY_INDEX)`
  - resolved once at startup, not per call: `serve` is a long-lived stdio process whose working directory cannot change after exec
  - the tier is stdio-only. An HTTP listener serves many clients, so scoping it to whichever directory launched it would apply one client's project to all of them
- `GET /health` reports `indexes_stuck_mid_walk` and `GET /indexes/:id/status` reports `stuck_mid_walk`: an index whose lexical walk started and was then abandoned (the reindex task panicked or was cancelled, leaving the stage frozen at `in_progress`) is now distinguishable from one that is genuinely mid-reindex, and forces `status: "degraded"`. Detection only — clear it with `POST /indexes/:id/reindex` ([#5336](https://github.com/bobmatnyc/trusty-tools/issues/5336))
- **`/health`'s `deferred_embed_queue_depth` field now has real end-to-end test coverage.** #5546 caught that the field's doc comment cited a test, `health_reports_the_deferred_embed_queue_depth`, that was never written — the only existing coverage (`tests_stall.rs`'s `HealthResponse` fixtures) hardcoded the field to `0` in a struct literal and asserted nothing about it. `health_reports_the_deferred_embed_queue_depth_end_to_end` (`service::server::tests_stall`) drives a real queued job through `spawn_deferred_embed_pass`, holding the background-reindex semaphore itself so the increment is observed deterministically, then releases it and polls `/health` until the depth drains back down — proving the field tracks the live queue in both directions. `health.rs`'s doc comment now cites this test by name.
- `WatchEvent::Rescan`, a new variant on the public `WatchEvent` enum, carrying
  the dropped-event signal to the watch loop. Breaking for exhaustive downstream
  matches, so this needs the 0.x minor position rather than a patch bump.
- `IndexedFiles::paths`, used by the rescan reconcile to find files deleted
  while the event queue was overflowing.
- The UDS RPC surface now serves `search.chat` (`POST /chat`) and
  `search.admin.stop` (`POST /admin/stop`), the last two routes with a named
  consumer — trusty-mpm's TUI stop key and the search UI's chat panel, which
  #6155 moves into `trusty-console`. Both run the same transport-free core their
  axum handler wraps, so the two doors answer identically (#6285).
- **The daemon binds a hardened Unix socket alongside its HTTP listener** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285), [ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md)). `trusty-search start` now binds `<data dir>/trusty-search.sock` through `trusty_common::uds::bind_singleton_hardened` and serves a framed JSON-RPC router on it, while `127.0.0.1:7878` keeps serving every route it did before. The path is derived, not published — the same `trusty_common::daemon_socket_path` entry point trusty-memory, trusty-review, trusty-analyze and trusty-mpm resolve — so there is no discovery file for a stale write to contradict
  - `search.health` is the first method served, and it answers the body `GET /health` answers: both call `service::server::health_report`, so the two transports cannot report a different index count, status, or version. `health_over_the_socket_matches_the_http_body` pins that
  - a method no slice has claimed answers `method_not_found` naming what is served, then closes cleanly — the contract every later slice inherits for the names it has not moved yet
  - a socket that cannot be bound FAILS startup with an error naming the path, before the port file or the shared discovery registry announce the daemon. There is no degrade to HTTP-only
  - one stop condition — SIGTERM, SIGINT, or the in-process `POST /admin/stop` — is awaited once and fanned out to both listeners through a cancellation token. Awaiting it separately in each works on SIGTERM and fails on Ctrl-C, where `tokio::signal` delivers to whichever waiter is registered. The socket file is unlinked before its listener is dropped
  - `service::server::build_router_on` takes the `Arc<SearchAppState>` the caller already holds, so the socket and the router are two doors onto ONE daemon: one registry, one set of tickers. `build_router` and `build_router_with_self_origins` are unchanged for every existing caller

Nothing was removed. The HTTP surface, its routes, the embedded SPA, and every consumer that dials `127.0.0.1:7878` are untouched by this change — the route families move onto the socket one slice at a time, and the retire slice deletes the axum surface and migrates the consumers.
- **The query surface is served over the Unix socket** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285), [ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md)). Slice 3 of the migration: six methods join the read surface on `<data dir>/trusty-search.sock`, and every HTTP route they mirror still answers exactly as it did
  - `search.query` (`POST /indexes/{id}/search`), `search.query.all` (`POST /search`), `search.grep` (`POST /indexes/{id}/grep`), `search.grep.all` (`POST /grep`), `search.similar` (`POST /indexes/{id}/search_similar`), and `search.typeahead` (`GET /indexes/{id}/typeahead`)
  - each method and its HTTP route call ONE function — `search_report`, `global_search_report`, `grep_report`, `global_grep_report`, `search_similar_report`, `typeahead_report`, which the axum handlers now wrap. A per-family parity test drives the real axum router and the real RPC router against one shared state over an index holding a real corpus, asserts a non-empty answer, then compares the bodies excluding only `latency_ms`, which both sides sample from the host clock
  - the five routes that take a request BODY carry it nested under `body` beside `index_id`, rather than flattened. `SearchQuery` and `GlobalSearchRequest` reject unknown fields because a misspelled filter returns too much data ([#3401](https://github.com/bobmatnyc/trusty-tools/issues/3401)), and an unmodified decode of the same JSON document is what keeps that refusal identical on both transports. `search.typeahead`, whose HTTP form is a query string, keeps slice 2's flattened shape
  - both guards that HTTP puts in front of these six routes cross with them: the admission limiter ([#2845](https://github.com/bobmatnyc/trusty-tools/issues/2845)) and the interactive query deadline ([#907](https://github.com/bobmatnyc/trusty-tools/issues/907)) now live on the shared daemon state, so the socket gates on the SAME semaphore and the SAME deadline instead of a second copy of each. Without this the daemon would have served twice the configured concurrency while both doors reported obeying it
  - an expired deadline answers a new code, `-32005` — the number `trusty-analyze` already uses for the same meaning. A busy daemon clears on its own, but a query that outran the deadline does it again unless the caller narrows it, so the two are not one class
- **The read surface is served over the Unix socket** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285), [ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md)). Slice 2 of the migration: nine methods join `search.health` on `<data dir>/trusty-search.sock`, and every HTTP route they mirror still answers exactly as it did
  - `search.indexes.list` (`GET /indexes`), `search.index.status` (`GET /indexes/{id}/status`), `search.index.config.get` (`GET /indexes/{id}/config`), `search.config.get` (`GET /config`), `search.chunks.list` (`GET /indexes/{id}/chunks`), `search.graph.get` / `search.graph.stats` / `search.graph.neighbors` (`GET /indexes/{id}/graph[/stats|/neighbors]`), and `search.call_chain` (`GET /indexes/{id}/call_chain`)
  - each method and its HTTP route call ONE function — `list_indexes_report`, `index_status_report` and their siblings, which the axum handlers now wrap. A per-family parity test drives the real axum router and the real RPC router against one shared state and compares the bodies, excluding only the fields sampled from the host clock at answer time (`graph`'s `generated_at`, the call-chain report's `# Generated:` line)
  - a route whose HTTP form splits its arguments across the path and the query string carries them as one `params` object: the `{id}` becomes an `index_id` field beside the query fields, under the same names. The one difference a caller sees is typing — a query string delivers `limit=100` as text and JSON-RPC delivers it as a number
  - a refusal keeps the classification HTTP gives it. 400 answers `invalid_params`, 404 answers `-32004`, and 503 splits by whether the condition can clear: `-32002` when it can, `-32012` when it cannot. `RpcError` carries no body, so the `retryable` field the index-scoped error contract names becomes the code — a cold-parked index and a permanently failed restore no longer read alike. `restore_via` does not cross, deliberately: it names an HTTP route that does not exist on this transport, and the retire slice replaces it with a method name
- **The two SSE surfaces are served over the Unix socket** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285), [ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md)). Slice 5 of the migration: `search.status.stream` (`GET /status/stream`) and `search.index.reindex.stream` (`GET /indexes/{id}/reindex/stream`) join the twenty-three one-shot methods on `<data dir>/trusty-search.sock`, and both HTTP routes still answer exactly as they did
  - the framing is `trusty_common::uds::server`'s multi-frame extension ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286), trusty-common 0.44.2) — `RpcRouter::typed_stream` and `write_stream`, the same mechanism trusty-memory's chat tokens ride. Nothing here re-implements SSE's `data: …\n\n` encoding; one stream item is the JSON document one `data:` line carries, parsed rather than prefixed
  - a stream method lives in the router's STREAMING table, never the unary one. A request without `"stream": true` against either name is refused with `CODE_STREAM_REQUIRED` rather than answered with one frame, so a consumer cannot silently read a truncated sequence as a complete one
  - `reindex_progress_events_match_the_sse_body_frame_for_frame` drives the real axum router and the real RPC router against one planted progress record and compares the sequences whole. The live half is pinned separately: events emitted after the subscription arrive in emission order, and a finished reindex ends its stream after the replay rather than idling on a broadcast nothing will send to again
  - `an_unknown_index_is_refused_before_the_reindex_stream_opens` pins the SSE route's `404` as a terminal error frame carrying `-32004`. A stream that opened and ended empty would read as "the reindex produced nothing"
  - two SSE-only frames have no socket counterpart, both deliberately: the 20 s `: heartbeat` comment, which exists so an idle TCP body is not torn down by the OS or a proxy (a Unix socket has neither, and no read budget applies between frames), and the `data:` framing itself
  - neither method takes an admission permit or a query deadline, matching the `free` group both HTTP routes are in. A stream runs as long as its reindex does, so a permit held for its lifetime would let two dashboards exhaust the semaphore `/health` and every query share
  - `a_client_that_drops_mid_stream_leaves_no_producer_subscribed` drives a REAL socket: a client that hangs up mid-stream releases the producer task and its broadcast subscription, and no admission permit is held at any point. The disconnect clears at the server's next write — the stream client half-closes its write side after the request frame, so read-EOF is not a hangup signal — and each producer additionally selects on `Sender::closed()` so it ends with that write rather than one event later
- The Unix-socket RPC surface serves the last four routes with a named consumer:
  `search.index.config.set`, `search.config.set`, `search.logs.tail` and
  `search.registry.orphans`. Each runs the same core its HTTP route runs, so a
  caller moving onto the socket gets the same body and the same refusals (#6285).
- **The write surface is served over the Unix socket** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285), [ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md)). Slice 4 of the migration: seven methods join the read and query surfaces on `<data dir>/trusty-search.sock`, and every HTTP route they mirror still answers exactly as it did
  - `search.index.create` (`POST /indexes`), `search.index.delete` (`DELETE /indexes/{id}`), `search.index.relocate` (`PATCH /indexes/{id}`), `search.index.file.put` (`POST /indexes/{id}/index-file`), `search.index.file.remove` (`POST /indexes/{id}/remove-file`), `search.index.reindex` (`POST /indexes/{id}/reindex`), and `search.graph.ingest` (`POST /indexes/{id}/graph`)
  - each method and its HTTP route call ONE function — `create_index_report`, `delete_index_report`, `relocate_index_report`, `index_file_report`, `remove_file_report`, `reindex_report`, `ingest_graph_report`, which the axum handlers now wrap. Every refusal is that one function's, so a socket write cannot land where the HTTP route would have refused it, nor report a landing that did not happen
  - the reindex TRIGGER is here; `GET /indexes/{id}/reindex/stream` and the other SSE routes stay on HTTP until slice 5
  - the two concurrency lanes are copied from the axum router rather than smoothed out. The four per-index writes are admission-limited on the same shared semaphore the query surface uses and are deliberately NOT deadline-bounded, because a reindex or a large ingest legitimately runs for minutes. The three registry-level routes have no limiter at all, so a delete does not queue behind a running reindex on one transport and sail past it on the other
  - every mutating method carries a failure-arm test that asserts the refusal on BOTH transports and then re-reads what must not have moved: the registry entry, the `indexes.toml` row, the handle's root path, the merged graph. A delete of a registration the [#767](https://github.com/bobmatnyc/trusty-tools/issues/767) allowlist gate excluded still removes the row over the socket, matching [#6363](https://github.com/bobmatnyc/trusty-tools/issues/6363) / [PR #6365](https://github.com/bobmatnyc/trusty-tools/pull/6365); a contribution that persisted but could not be merged is refused over the socket too, matching [#5505](https://github.com/bobmatnyc/trusty-tools/issues/5505), and a traversal confirms it really is unqueryable
  - a contributed graph over 8 MiB is refused on the socket where HTTP accepts up to 64 MiB, because the frame budget bounds a request as well as a response. The refusal is loud — the listener stops at the budget and nothing partial is stored — and a large ingest uses the still-mounted HTTP route until the retire slice raises the budget on the listener and the client together
- `GET /registry/orphans` lists registrations in `indexes.toml` whose root is
  gone, separately from the ones the daemon declined to judge. It reads the
  registry file rather than the in-memory registry, so it can see a registration
  the warm-boot allowlist excluded — which `GET /indexes` cannot (#6371, #6363).
  It removes nothing; `DELETE /indexes/{id}` stays the one deregistration path.
- `DELETE /indexes/{id}` and `search.index.delete` accept an optional `expected_root_path`. When present the delete is refused with `409` unless the registration's current root path is exactly that value, so a caller acting on a stale census cannot remove an index that was re-registered under the same id in the meantime. The comparison runs twice: once before any teardown, and again under the exclusive teardown lock the delete waits on — a relocate rewrites `root_path` while holding only that lock's shared side, so one landing inside the wait turns the delete into a refusal rather than a success against a moved, live root. A registration that is absent, and a registry file that cannot be read, are refusals too — a comparison that could not run never permits the delete. Absent, the delete behaves exactly as before (#6380).
- `GET /indexes?details=true` and the `console_metrics` tool report `last_used_unix` per index — `max(last_queried_unix, last_indexed_unix)` off `indexes.toml`, absent for an index never searched or indexed. The trusty-console index roster renders it as a Last Used column and sorts by it (#6424).

### Fixed

- The opt-in index allowlist is now enforced. `check_path` shipped in PR #789 with zero production call sites, so a root that was never approved was registered exactly as before the control existed. `POST /indexes`, the reindex `root_path` override, and `PATCH /indexes/:id` now refuse an unapproved root with `403` and a `remedy` field naming the command that approves it (#767).
- Warm-boot drops registry entries whose root the allowlist no longer approves, so removing a root actually stops it being indexed instead of only blocking new registrations. On-disk data is left alone; re-approving restores it on the next boot (#767).
- A root is approved when `allowlist.toml` lists it, when the `tm` project registry lists it, when it is a worktree provisioned under one of those, or when it sits inside one. A sibling of an approved root is not approved. The hard sensitive-path denylist runs first and wins over every one of them (#767).
- On first boot a daemon with no `allowlist.toml` seeds one from the roots it is already serving, so switching the gate on does not silently un-index a working install. The pass records a durable stamp so it runs once even if the file is later deleted, never rewrites an existing file, creates it with `create_new` so a concurrent `index add` wins rather than being clobbered, and re-checks the denylist so a sensitive root is not carried over (#767).
- Warm-boot relocation is gated. The salvage phase adopted a candidate root from `roots.toml`, persisted it, and started watching it without consulting either the allowlist or the denylist — so a leftover colocated index in a personal directory could be adopted by any approved-but-missing root with no operator action. Candidates are now filtered before anything is persisted (#767).
- `trusty-search index add` gains `--allow-sensitive-path`, which approves a root under an OS-temp or app-support prefix. The credential, secret-marker, and top-level-home denylist rows are never relaxed. This is the only way to approve such a root — `POST /indexes` with `allow_sensitive_path: true` relaxes the ephemeral-prefix denylist rows and nothing else, and a request that sets it still needs the root approved (#767, #2914).
- An empty, relative, or `/` entry in `allowlist.toml` or the project registry no longer approves every path. Containment is decided with `starts_with`, so one malformed row previously turned default-deny into a global allow (#767).
- Indexing no longer writes an allowlist entry. It used to create one after every successful registration, promoting derived approvals — provisioned worktrees, registered projects, sub-roots — into permanent hand-file entries, so removing the parent stopped stopping the child and every ephemeral worktree left a row behind. `index add` is the verb that approves; indexing only updates settings on an entry that already exists (#767).
- **A reindex whose parse/embed producer panicked reported `complete`.** The `JoinError` was logged and written to the termination guard's failure slot, but that slot is only read by the guard's `Drop` — and the normal path disarms the guard. The #601 gate reads counters only, so the batches committed before the panic left `vector_count > 0` and it stayed silent; SSE subscribers, `/health` and the status endpoint all saw a successful reindex over a file list that was never finished. The captured reason now becomes the run's terminal verdict (`validate::override_with_producer_failure`), which rolls the partial staged corpus back instead of promoting it over the complete live one and marks the index failed (closes [#1451](https://github.com/bobmatnyc/trusty-tools/issues/1451))
  - the fatal SSE frame and the `reindex[…]: FAILED` log line now report the real `vector_count` instead of a hardcoded `0`, which was only ever true on the zero-vector path
- **The reindex guard's SSE error frame named the empty string when it fired before the index id was known.** Only the log message branched on emptiness; the JSON payload serialized `"index_id": ""` unconditionally, so a consumer routing on that field acted on a value matching no index. The field is now omitted entirely until `with_index_id` stamps it
- **Search dropped candidates after fusion without telling the caller, so a short result set was indistinguishable from a small one.** `top_k: 10` returning 3 rows read exactly the same whether 3 chunks matched or 7 were deleted on the way out — the mechanism behind [#2203](https://github.com/bobmatnyc/trusty-tools/issues/2203), where users concluded search was broken on an intact corpus. The drops themselves may be correct; being unable to tell them apart from a genuine result count was the defect
  - `POST /indexes/:id/search` now returns `meta.dropped` — a per-site tally (`unresolved_corpus`, `mode_filtered`, `docstring_filtered`, `archived`, `out_of_root`) — plus `meta.dropped_total`. The reason travels with the count because the remedy differs per site: `unresolved_corpus` is a fault, the rest are the requested `mode` / `exclude_archived` / root scope working as asked
  - `CodeIndexer::search_with_drops` is the new entry point carrying the tally; `CodeIndexer::search` is unchanged in signature and now delegates to it
  - a fused id with no corpus row is counted, `warn!`ed, and incremented into `trusty_search_dropped_unresolved_corpus_total`. It used to be a `trace!` reading "likely race", which asserted a cause it never checked and is exactly wrong in the case that matters: when `fetch_chunks_for_ids`' durable read fails it falls back to an in-memory map that is empty after idle eviction, so every id misses and a healthy index returns nothing
  - `meta.stale_index_root` keeps its existing boolean meaning; `meta.dropped.out_of_root` adds the count it never carried
- **Orphaned `.usearch.tmp` staging files were never cleaned up.** `save` writes a staging file and renames it into place, and every failure path deletes its own; a process SIGKILLed between the write and the rename runs no cleanup at all. Since [#4395](https://github.com/bobmatnyc/trusty-tools/issues/4395) made staging names process-scoped (`hnsw.usearch.<pid>.tmp`) no later process overwrites the leftover either, so one file per (index, killed pid) accumulated beside the live snapshot forever — nothing in `core/store/` called `read_dir` (closes [#2936](https://github.com/bobmatnyc/trusty-tools/issues/2936))
  - `UsearchStore::load_from` now reaps first: a staging file is deleted when its embedded pid names a dead process, and pre-#4395 bare `.tmp` names go unconditionally
  - a staging file whose pid is ALIVE is left alone. Colocated snapshots sit in the project root outside every data directory, so two daemons can legitimately stage beside the same snapshot; deleting one mid-write is the cross-process corruption #4395 removed. Such a file is consumed by its own process's next successful save, since `staging_path` is deterministic per process
  - the reap is best-effort throughout — an unreadable directory or a failed unlink is logged at `debug` and skipped, never propagated, so a snapshot that loads fine is not refused because a leftover could not be tidied
  - part (b): a real `AbortHandle` abort against a real in-progress `save()`, swept across a spread of delays, now pins the "an aborted flush never reaches its rename" guarantee that was previously asserted only by inspection. The sweep straddles the rename in practice — some delays leave the old snapshot, some the new — and any torn state fails
- **`index_file` ignored `skip_vector`, so a BM25-only index kept embedding on every file save.** The batch reindex path has routed `skip_vector` through `parse_files_only` since #2984 Phase 1, but `CodeIndexer::index_file` — the choke point for the file watcher, the boot-time reconciler, and `POST /indexes/:id/index-file` — called `embed_chunks_in_batches` unconditionally. An index whose `/health` reported the semantic stage `Skipped` was still paying the embedder per save and still growing an HNSW graph nothing would serve (closes [#3048](https://github.com/bobmatnyc/trusty-tools/issues/3048))
  - the flag now mirrors onto `CodeIndexer` itself, as `skip_kg` already did. Reading `IndexHandle::skip_vector` at the call site would not work: the watch loop holds only an `Arc<RwLock<CodeIndexer>>` and never sees a handle, and `IndexHandle` is rebuilt on every `PATCH /indexes/:id/config`, so any snapshot a long-lived task took is permanently stale. The `indexer` `Arc` is preserved verbatim across those rebuilds
  - `apply_component_transition` syncs the indexer's copy on every vector turn-on and turn-off, so a `PATCH { "vector": false }` stops the watcher embedding immediately rather than at the next daemon restart
  - skip_kg parity on the same path: `index_file` ended with an unconditional `rebuild_symbol_graph`, which builds the petgraph AND persists it, so every watcher save paid the ~50-100 MB/index cost `skip_kg` exists to avoid. `finish::finish_reindex` had skipped it since #313. Gated at the `index_file` call site, not inside `rebuild_symbol_graph`, which is shared with reindex, `remove_file`, and contributed-graph ingest
  - both gates ship with a control test asserting the enabled case still embeds and still builds a graph, so the pair proves the flag decides rather than the code path
- **`DELETE /indexes/:id` neither awaited nor cancelled in-flight work, and reported `data_deleted` from the request rather than from the disk.** The delete removed the registration and `remove_dir_all`'d the data directory while a writer was still writing into it; recreating the same id immediately then let a new-epoch task interleave with the old one, because on-disk paths are keyed purely by sanitized id (closes [#3049](https://github.com/bobmatnyc/trusty-tools/issues/3049))
  - `unregister_index` signals a per-index cancel flag, then waits up to 30s for the EXCLUSIVE side of a new per-index teardown lock and holds it across teardown. Every path that mutates `handle.indexer` holds the SHARED side for the span of its write, so acquiring it exclusively means no writer of any kind is in flight
  - the guarded set is `index_file_handler`, `remove_file_handler`, `ingest_graph_handler`, `relocate_index_handler`, the filesystem watch loop, boot reconcile, `run_reindex`, the deferred-embed pass, and the component catch-up. The full table, including the paths deliberately left unguarded and why, is on `INDEX_TEARDOWN_LOCKS` in `service/reindex/semaphore.rs`
  - a read/write lock rather than the existing 1-permit `index_semaphore`: writers stay as concurrent with each other as before, so a single `index-file` call does not serialise behind a full reindex. `index_semaphore` keeps its unchanged mutual-exclusion role
  - `run_reindex` polls the cancel flag at its producer and consumer batch boundaries, so the wait costs one batch rather than one corpus
  - on timeout a `?delete_data=true` delete is ABANDONED and nothing at all is changed, so the retry its log advertises actually works. Refusing only the `remove_dir_all` while still removing the registration stranded the data directory permanently: the retry hit `removed=false` and never reached the removal branch again, and the orphan reaper covers registrations whose `root_path` vanished, not data directories with no registration. A `?delete_data=false` delete (the orphan reaper's mode) still deregisters — no data was going to be removed, so no orphan is possible. The response's `quiesced: false` alongside `removed: false` reports the abandonment
  - `POST /indexes` and `PATCH /indexes/:id/config` now take the teardown lock's shared side too. `create_index_handler`'s only guard was `state.registry.get(&id).is_some()`, and `unregister_index` removes that entry partway through teardown, so a create landing in the window registered a second generation over an index the delete was about to `remove_dir_all`. The PATCH path was listed as guarded and was not — it quiesced through `index_semaphore` before the primitive changed
  - writers acquire through `acquire_index_teardown_read`/`_write`, which re-validate the map entry with `Arc::ptr_eq` after acquiring. A writer parked on an entry that a teardown then evicted would otherwise hold a lock nothing else could reach, and the next delete would see no contention and report `quiesced: true` against a live writer. `unregister_index` also evicts while still holding the exclusive guard, so no destructive step can run after a racing caller has been handed a fresh lock
  - `data_deleted` is now assigned only when `remove_index_data_dir` returns `Ok`. It used to be computed as `removed && params.delete_data` — straight from the request — while a removal failure was downgraded to a `tracing::warn!`, so a delete whose data removal failed answered `data_deleted: true` and a caller recorded the corpus as reclaimed while every byte remained
  - three more writers were unguarded, and are now guarded: the startup schema migration (`spawn_index_migrations`, which loops `commit_parsed_batch` over 64-file batches at every boot), the filesystem watcher's stale-chunk removal in `handle_modified` (its guard existed but sat AFTER a `remove_chunk` loop that had already deleted from redb), and eviction on the timeout path
  - a `?delete_data=false` delete that TIMES OUT no longer evicts the index's teardown lock or its `INDEX_LOCKS` entry. That is the endpoint's DEFAULT mode, and evicting around a writer that outlasted the wait handed the next caller a fresh, uncontended lock: a later `?delete_data=true` then reported `quiesced: true` and destroyed the directory that writer was using. Eviction is now conditional on the quiesce wait having succeeded. The cancel flag is still evicted on both paths — the index is deregistered either way, so the in-flight writer must keep seeing `true` (it holds its own `Arc`), while a recreate under the same id must start uncancelled
  - which paths owe the guard is now enforced by `scripts/check_teardown_guard.sh`, not by a prose table. It fails when a durable-write call site neither acquires the guard earlier in its own scope nor is declared in `scripts/teardown-guard-manifest.tsv` with a reason, and refuses a scan that inspects fewer files, call sites, or guard acquisitions than its declared floors. The hand-derived table was wrong in each of the three preceding rounds
  - a scope, for that gate, is the innermost enclosing function or DEFERRED BODY — a spawn call, an `async` block, or a closure. The guard is a scope guard, dropped when the function that took it returns, so anything deferred past that return is unprotected by it. Matching only `spawn(` was not enough: `let fut = async move { idx.commit_parsed_batch(…).await }; tokio::spawn(fut);` shares neither a line nor a brace with the spawn, and the review defeated the gate's first version with exactly that. A call to the right of a deferred opener is now inside that body whether or not the brace balance ever revealed it. The disclosed cost is a manifest row for a write inside a body that is immediately awaited, which is safe but not textually visible as safe
  - not covered: `embed_deferred_chunks` has no interior cancel checkpoint, so a delete concurrent with an active deferred-embed pass waits for the whole pass rather than for a batch, and abandons itself if that outlasts 30s. Retrying it succeeds once the pass finishes
- **Publishing can no longer ship an admin dashboard built from source the crate no longer carries.** `cargo publish` packages the committed `ui-dist/` verbatim — `SKIP_UI_BUILD=1` short-circuits `build.rs` on every release path, and the mirror step that refreshes the bundle (`make -C crates/trusty-search sync-ui`) is human-remembered. Skip it and every existing gate still passes: clean tree, right tag, free version, unchanged public API. That shipped three times, most recently 0.37.0, whose dashboard had no dark mode because [#3509](https://github.com/bobmatnyc/trusty-tools/issues/3509)'s `tokens.css` / `theme-bootstrap.js` rewrite never reached `ui-dist/`. `scripts/preflight-publish.sh` now runs a seventh check, `scripts/check-ui-bundle-freshness.sh` (closes [#3606](https://github.com/bobmatnyc/trusty-tools/issues/3606))
  - each bundle carries `ui-source-hash.txt`, a digest of the UI source it was built from, written by `scripts/stamp-ui-bundle.sh` during the build; the gate recomputes that digest and fails on a mismatch. It rebuilds nothing, because `ci.yml`'s `ui-checks` job had already rejected rebuild-then-diff — Vite's content-hashed filenames are not byte-stable across toolchain patch versions
  - the first version compared commit ancestry and a review laundered it in three commits: a real source change was caught, then one unrelated line appended to the bundle's `index.html` flipped the same stale bundle to pass, because any commit touching the bundle directory read as "rebuilt after the source". An edit to the bundle does not move the source digest
  - a byte-identical rebuild still moves the digest, since the digest is over the source rather than the output — so `make release-prep` always leaves a changed `ui-source-hash.txt` to commit. That is why there is no override flag
  - a green run states the counts it inspected — source files, bundle files, blob hashes, resolved asset references — and zero of any of them is a failure. A missing or digest-less stamp, an absent or empty `scripts/ui-bundle-manifest.tsv`, a manifest row whose bundle tracks nothing, a source tree with no build inputs, and a crate shipping a bundle without a manifest row all fail rather than pass quietly
  - `ASSET-MISSING` covers what a digest match cannot see: a mirror that copied `index.html` and stopped, leaving it pointing at hashed assets that are not in the tree
  - `.github/workflows/ui-bundle-freshness.yml` runs the same script at merge time, closing the day-long window the incident used — drift merged 2026-07-20, published 2026-07-21
- **Deleted `crates/trusty-search/.github/`, three workflow files GitHub has never once run.** `CLAUDE.md` cited a `ui-dist-check` job that fails on a stale bundle, and that job was real — a full rebuild-then-diff, present since the initial monorepo import (`13f9fa2c0`, 2026-05-19). GitHub Actions only discovers workflows under the repo-root `.github/workflows/`, so a nested copy is inert whatever it contains. The directory also held a `publish.yml` triggering on `v*` tags (this repo tags `trusty-search-v*`) that ran `cargo publish --no-verify --allow-dirty`. Deleted rather than hoisted: hoisting would reintroduce the byte-diff `ci.yml` had already rejected and duplicate the gate above. `CLAUDE.md` now says CI never checked this and names the gate that does
- Test isolation: the two tests that mutate `TRUSTY_HNSW_REVIEW_IDLE` moved out of the lib test binary into their own integration binary, so they can no longer make `hnsw_idle_demotion_reviews_clean_promoted_store` fail by holding the process-global gate at `0` while it runs (#3769).
- The `grep` MCP tool's description and its `index_id` parameter description no longer contradict each other. Both said an omitted `index_id` fans out across every registered index; the dispatcher actually resolves the session-pinned project index first and only sweeps every index when the session has no pin, so a pinned caller following the old text got zero matches with no explanation. Text only — `grep`'s behaviour is unchanged (closes [#3805](https://github.com/bobmatnyc/trusty-tools/issues/3805))
- **A genuinely corrupt durable corpus was recreated empty and served as healthy, so a live watcher rebuilt a partial corpus over it.** `open_corpus_db_or_recreate` treated `Storage(Corrupted(_))`, `RepairAborted` and `Storage(Io(InvalidData))` the same as a stale redb-2.x file: move it aside, return `Ok` with a fresh EMPTY corpus. Because that was an `Ok`, `build_indexer_from_entry` took its success arm and wired the empty store with `corpus_open_failed` left false — and the #4122 write quarantine, the #4087 query-surface `503`s, and `/health`'s degraded signal all key on that flag, so none of them could fire. The index came up reporting healthy with 0 chunks and an active watcher, and ordinary file saves then persisted a fresh partial corpus over the recreated one. Corruption now backs the file aside and returns a typed `CorpusCorrupted` error, which quarantines the index (closes [#4227](https://github.com/bobmatnyc/trusty-tools/issues/4227))
  - `UpgradeRequired` is deliberately excluded and still recreates silently: it names a known old on-disk format with a data-preserving recovery tool (`trusty-search migrate-redb`), so quarantining it would turn every redb major upgrade into an outage. The split lives in the new `is_genuine_corpus_corruption`, beside the existing `is_incompatible_corpus_format` that decides only whether the file is moved aside
  - the damaged bytes are still renamed to the `.v2-incompatible` sibling before the error returns, so failing closed never destroys the operator's recovery source; no replacement file is created, so the next boot opens a clean corpus and boot reconcile reindexes from source
  - `CorpusOpenFailure::classify` recognises the new marker as `FormatIncompatible`, so the status surfaces say "rebuild" rather than the `Unclassified` "diagnose first" wording — `FormatIncompatible` was previously unreachable from the real open path, since corruption never propagated as `Err`
  - the `LOAD-BEARING INVARIANT` in `core/indexer/quarantine.rs` (`corpus_open_failed == true` implies `corpus == None`) is preserved by construction: the corrupt path wires no store at all rather than wiring one alongside the flag
  - `incompatible_corpus_is_backed_up_and_recreated` claimed to simulate a redb-2.x file but wrote garbage bytes, which produce `Storage(Io(InvalidData))` — the corruption bucket — so the `UpgradeRequired` path it named was never exercised. Replaced with `old_format_is_backed_up_and_recreated_without_error`, which builds a real redb 2.x database through the `redb2` dependency the `migrate-redb` subcommand already links
- Boot reconcile can now see commits made while the daemon was down. `indexed_head_sha` is persisted in `indexes.toml` and restore reads it instead of re-deriving it from live git, which previously made the stored and current SHA equal by construction so every git-backed index reported up-to-date on every boot (#4391).
- An interrupted deferred-embed pass no longer leaves a silently under-embedded index. The pass is recorded as outstanding in `indexes.toml` before it is queued and cleared when it commits, and warm boot re-arms the catch-up for any index still carrying the marker (#4390).
- `/health` now reports `deferred_embed_queue_depth`, which its own doc comment already claimed was exposed (#4390).
- `service::SearchClient` no longer routes its loopback daemon calls through an
  exported `HTTP_PROXY`. It builds through
  `trusty_common::http_client::loopback_client_builder` (#4392).
- Test stabilization: the six filesystem-watcher tests no longer depend on a fixed startup sleep plus a single save landing inside a 2–3 s deadline. Each now re-applies its save once per debounce window and polls the condition until it holds, so a save lost to a macOS FSEvents queue overflow — which arrives as a `MustScanSubDirs` event naming a directory to rescan rather than the file that changed, and is never redelivered — is retried instead of stranding the test (#4731).
- `daemon.env` is now sourced before the command line is parsed on the `trusty-search start` path, so a variable in it that backs a CLI flag (`TRUSTY_NO_AUTO_DISCOVER`, `TRUSTY_INDEX`) actually takes effect. It used to be read after parsing, which made every such setting a silent no-op — the file advertised itself as a working configuration mechanism and was not one for that class of setting, and `#767`'s auto-discovery suppression never took effect on machines that configured it there. Precedence is unchanged: shell env still beats the file, and the file still beats compiled-in defaults. `TRUSTY_DATA_DIR`, `TRUSTY_DEVICE`, and `TRUSTY_SEARCH_FANOUT_CONCURRENCY` deliberately stay on the post-parse pass so `--data-dir` / `--device` / `--fanout-concurrency` keep winning, and so a `daemon.env` cannot redirect the data dir that decides where `daemon.env` itself lives. Only `start` sources the file; client subcommands do not (closes [#4827](https://github.com/bobmatnyc/trusty-tools/issues/4827))
- `daemon.env` read failures and malformed lines are reported at `warn` instead of being swallowed. An unreadable file used to be indistinguishable from an absent one, and a line missing its `=` was dropped without a word while startup continued on compiled-in defaults
- `trusty-search service install` now writes `RUST_LOG=info` into the generated launchd unit. launchd exec's the daemon with no shell environment, so `RUST_LOG` arrived unset, tracing filtered at `warn`, and every `tracing::info!` the daemon writes about its own boot — including the lines that confirm auto-discovery suppression — was dropped. A `RUST_LOG` the installed unit already carried, or one exported in the installing shell, still wins over the new default (closes [#4829](https://github.com/bobmatnyc/trusty-tools/issues/4829))
- **The docx extractor discarded every table and heading boundary, so a 5x4 table indexed as 20 anonymous paragraphs and a heading was indistinguishable from body text.** `docx::extract` streamed `<w:t>` run text and flushed on `</w:p>`, which is the only structure marker it recognised — a `<w:tr>`/`<w:tc>` carried none, and `<w:pStyle>` was never read at all (closes [#4879](https://github.com/bobmatnyc/trusty-tools/issues/4879))
  - a `<w:tbl>` now emits one `| cell | cell |` line per row with a markdown `| --- |` delimiter after the first, so the column boundary survives into `chunk_text`, which sees extraction output as plain lines. Cell text is whitespace-collapsed and literal `|` is escaped, so the delimiter cannot be confused with content
  - a heading paragraph is prefixed with markdown `#` markers at its outline depth, resolved from `word/styles.xml` (`<w:name>` / `<w:outlineLvl>`) with a fallback to the style ID itself for documents that ship no stylesheet. `w:outlineLvl` 9 means "body text" in OOXML, so Word's built-in `TOC Heading` is correctly not reported as a heading
  - nested tables render inside the enclosing cell instead of escaping to the body and desynchronising the outer row; a multi-paragraph cell stays one column
  - a document that ends inside an open `<w:tbl>` emits its table content instead of dropping it. `</w:tr>` and `</w:tbl>` are the only paths that flush a table, so without an EOF unwind a `.docx` read mid-write — which the file watcher does routinely, since Word and LibreOffice write in place — indexed with no error and no warning while every cell was missing. The unwind replays the same close helpers the well-formed path uses, so its output is byte-identical to the closed document's rather than an approximation
  - `<w:tbl>` nesting is capped at 16 deep. The parse allocates one context per open table, so a crafted `document.xml` under the 50 MiB cap could otherwise drive millions of them from ~19 bytes of markup each. Past the cap a table is not tracked and its text degrades to plain prose rather than being lost
  - `word/styles.xml` is read under the same `MAX_DOCUMENT_XML_BYTES` bound and `Read::take` hard cap as the body, so the added part is not a new zip-bomb surface. An unreadable stylesheet degrades to the style-ID fallback and logs, rather than failing the extraction
  - on this repo's own `docs/trusty-analyze/research/code_search_analysis.docx` the recovered outline goes from 0 headings to 9 (1 title + 8 numbered sections); on a 6-heading/4-table fixture, from 0 headings and 0 table delimiters to 6 and 4 — the numbers the #4875 spike measured `anydoc` reaching, without adopting it
- **The dashboard reported itself offline on every reload of a hash-routed URL (`/ui/#/`).** `computeBase()` in `ui/src/lib/base.js` ran its `$`-anchored `index.html` / `ui/` strips against the raw `document.baseURI`, which includes the URL fragment, so the `ui/` mount segment was never stripped and every API call resolved under `/ui/` — onto the SPA catch-all, which answers `200 text/html` with `index.html` (closes [#4980](https://github.com/bobmatnyc/trusty-tools/issues/4980))
  - nothing failed at the HTTP layer, which is why this went unnoticed for ~18 minor versions: `request()` in `api.js` falls back to `res.text()` for non-JSON and handed callers an HTML string, while `EventSource` hard-failed on the wrong Content-Type
  - `router.svelte.js` writes the hash on the first sidebar click, so a first visit to bare `/ui/` worked and every reload, restored tab, or bookmark afterwards did not — the steady state after a minute of use. A query string (`/ui/?tab=1`) misrouted identically
  - the strips now run against `new URL(document.baseURI).pathname`, which carries neither fragment nor query, re-joined to `origin`. The `window.__SEARCH_BASE__` override branch and the non-browser guard are unchanged, and the proxy case still resolves `https://console/proxy/search/ui/#/` to `https://console/proxy/search/`
  - latent since v0.24.10 (introduced in d087b888); the same fix is applied to the KEEP IN SYNC copies in trusty-memory and trusty-analyze
  - three `hash-routed load` cases added to `ui/src/lib/base.test.js`, verified to fail against the unfixed code and pass after; the committed `ui-dist/` bundle is regenerated, since CI and release set `SKIP_UI_BUILD=1` and ship whatever is committed
- **Reindex teardown no longer waits out a poll tick to stop the RSS pollers.** Both pollers tested their stop `AtomicBool` only at the top of their loop, so a poller parked in `Interval::tick()` could not see the flag until the tick expired; `stop_pollers` then made it worse by not signalling the sidecar poller until the daemon poller had already joined, so the two waits ran back to back instead of together. The pollers now park on a shutdown `Notify` alongside the tick, and `stop_pollers` signals both before awaiting either (closes [#5047](https://github.com/bobmatnyc/trusty-tools/issues/5047))
  - measured on the same fixture, `stop_pollers` end to end: **1399–1401ms before, 0.14–0.97ms after**
  - sampling cadence is unchanged (1s daemon / 500ms sidecar) — the fix is a wakeup, not a shorter interval, so RSS is sampled exactly as often as before
  - nothing is skipped: the pollers already did no work between the flag being set and their exit (they re-check the flag at the top of the loop and break before sampling), and `finish_reindex` still takes its own synchronous post-teardown sample for both peaks
  - the stop flag remains the source of truth, so a lost wakeup degrades to the old wait-out-the-tick behaviour rather than to a poller that never exits
  - covered by `pollers_tests.rs`. The two halves are pinned separately: reverting the wakeup takes `stop_pollers_returns_without_waiting_out_the_tick` to 1401ms against its 750ms ceiling, and reverting the signalling order fails `stop_pollers_signals_both_before_awaiting_either`, which observes the order directly rather than timing it — once the wakeup exists that reordering costs ~100µs, below anything a wall-clock assertion could catch without flaking
- **A declared semantic search from a `tm` worktree had nowhere to go.** [#5060](https://github.com/bobmatnyc/trusty-tools/issues/5060) registers session worktrees `skip_vector`, and [#5068](https://github.com/bobmatnyc/trusty-tools/issues/5068) turned a pinned `"stage": "semantic"` against such an index into a permanent `503 vector_unavailable`; [#5579](https://github.com/bobmatnyc/trusty-tools/pull/5579) then registered the repo's base checkout with the vector lane on, but nothing sent the query there. `POST /indexes/:id/search` now resolves that refusal against the sibling index carrying the same `repo_identity` whose vector lane is ready, and answers from it — `meta.routed_from_index`, `meta.served_by_index` and `meta.served_root_path` name both indexes and the tree the returned paths are relative to, since the base checkout sits on a different commit than the worktree (part of [#5069](https://github.com/bobmatnyc/trusty-tools/issues/5069))
  - the routing is triggered by the caller's own declaration of the semantic lane and by nothing else: an unpinned query still degrades to lexical unchanged, and a vector-carrying index of a DIFFERENT `repo_identity` is never substituted
  - when no sibling qualifies — no stored identity, none built with vectors, none loadable, corpus unreadable — the original `503` is returned untouched
- `trusty-search integrate cursor` no longer writes a Cursor rules file telling agents to call `search_code`, a tool the MCP dispatcher has never had. The rules now name the real tools (`search`, `search_lexical`/`search_semantic`/`search_kg`, `grep`, `search_similar`, `get_call_chain`, `reindex`, `index_status`, `search_health`), and the test pins them against `tool_descriptors()` instead of a literal string — the old assertion was wrong in the same way the rules body was, so a green suite proved nothing. The root `README.md` tool list was corrected to the full 21-tool set at the same time (closes [#5138](https://github.com/bobmatnyc/trusty-tools/issues/5138))
- `indexes.toml` writes now take a cross-process advisory lock, not just the
  process-wide mutex added in
  [#5335](https://github.com/bobmatnyc/trusty-tools/pull/5335)
  ([#5344](https://github.com/bobmatnyc/trusty-tools/issues/5344)). `prune`,
  `prune-orphans` and `migrate storage` run as separate processes from the
  daemon, so nothing ordered their whole-file overwrites against its writes —
  a session on 2026-08-05 observed five daemons against one registry with
  last-writer-wins. Every write now blocks on an `indexes.toml.lock` sidecar
  via the shared `trusty_common::file_lock` entry point.
- `prune`, `prune-orphans` and `migrate storage` no longer republish the
  survivors of the snapshot they loaded. They remove or patch BY ID, re-reading
  the current file under the lock, so an index registered while the operator was
  reading the report — or while the migration was copying data directories — is
  no longer deleted with the command reporting success.
- The `daemon.env` malformed-line warning no longer logs the offending line verbatim. `daemon.env` is an operator file holding live provider credentials, and a typo'd assignment — `OPENROUTER_API_KEY sk-…` written with a space instead of an `=` — is exactly the shape that reaches this arm, so the secret was landing in the daemon log in cleartext. The warning now reports the line number, the line's character count, and its leading token only when that token has the shape of a conventional environment-variable name; a bare secret on its own line degrades to the length alone. This matches the success path, which has always logged loaded key names and never values
- `POST /indexes/{id}/index-file` and `POST /indexes/{id}/remove-file` now load a
  cold-parked index and apply the write, instead of answering
  `503 index_not_resident` and pointing the caller at
  `POST /indexes/{id}/search` to warm the index as a side effect (#5349). Both
  handlers route through the same resolve-or-lazy-load function `search` uses, so
  a write and a read against identical daemon state can no longer disagree about
  whether an index is reachable — which mattered most for network-mounted roots
  (#3408), where these two endpoints are the only thing keeping the index
  current. A load that genuinely fails still refuses the write: the caller gets
  the residency verdict (`index_restore_failed` / `index_loading` / `404`), never
  a `200` for a write no index received. `index_not_resident` is now unreachable
  from these two endpoints, so a caller branching on it should branch on
  `index_restore_failed` instead; `status`, `chunks`, and `grep` still report it
  and still name `search` as the way to clear it.
- MCP tools now surface a daemon `503` as a structured error instead of a prose
  string (#5350). A cold-parked, restore-failed, corpus-unavailable, or
  vector-unavailable index used to reach an MCP client as
  `POST <url> returned 503 Service Unavailable: {…}`, so the `error` code,
  `retryable` flag, and `restore_via` hint added in #5345 survived only as text.
  `tools/call` now carries the daemon body verbatim in `_meta` under
  `error_code: "INDEX_UNAVAILABLE"`, and the bare-method form carries it in
  `error.data` under the new JSON-RPC code `-32012`. Applies to every verb
  (`search`, `index_status`, `list_chunks`, `index_file`, `remove_file`,
  `get_call_chain`, `delete_index`). A 503 with no JSON body, or any other
  status, is unchanged.
- `POST /indexes/{id}/graph` no longer reports success for a contribution that
  is not queryable (#5505). When the contributed-overlay merge failed, the
  endpoint answered `200` with `replaced: true` and graph totals that excluded
  the contribution just ingested, while queries silently returned incomplete
  results. It now answers `503 contrib_not_merged` with `persisted: true` — the
  contribution is durable, so the next successful rebuild restores it.
- That 503's `retryable` is earned rather than assumed. One unreadable
  `kg_contrib` row fails the whole load, so the response now names it in
  `blocking_producer` and reports `retryable: false` when the blocker is
  ANOTHER producer's row — retrying that ingest would fail identically forever.
  It stays `true` when the blocker is the caller's own row (a re-send replaces
  it) or when no single row is implicated.
- A reindex whose contributed-overlay merge fails no longer reports the graph
  stage `Ready`. The rebuild installs no graph in that case, so `Ready` would
  have described the pre-reindex graph as the run's product; the stage is now
  `Failed` with the reason, and `kg_complete` / `complete` carry
  `kg_contrib_merge_error`. The lexical and semantic stages are untouched.
- A failed contributed-overlay load no longer replaces the serving symbol graph
  with a derived-only one, and a lost (panicked or cancelled) save/merge worker
  no longer replaces it with an EMPTY graph. Both now install nothing and keep
  serving the previous graph until a rebuild succeeds.
- A failed derived-KG persist keeps merging (the in-memory graph is complete)
  but is now reported: the ingest response carries
  `derived_graph_persist_degraded` instead of only writing a log line.
- **A reindex destroyed every contributed graph and reported success.** The staged corpus swap opened a fresh `index.redb.tmp`, seeded it with chunks, entities, file hashes and `_meta`, and renamed it over the live corpus — `kg_contrib` was in neither the fresh file nor the seeding copy, so the promotion deleted it. A force reindex skipped seeding entirely and lost it the same way. Nothing rebuilt it afterwards: `kg_nodes` / `kg_edges` are derived from the chunk corpus and genuinely regenerated, but `kg_contrib` is written only by `POST /indexes/{id}/graph`, which a reindex never calls. The overlay is now carried into staging on both paths before any batch writes, restoring the ADR-0009 contract that contributed data survives restart *and* reindex ([PR #5527](https://github.com/bobmatnyc/trusty-tools/pull/5527))
  - the loss was silent because `load_contrib_graphs()` on an empty table returns `Ok(vec![])`, which reads identically to "nothing was ever contributed" — not an error path, so the run reported `Complete` and the graph stage `Ready` while every contributed edge was gone
  - a force reindex carries the overlay too. Starting empty is right for chunks, which the run rebuilds; it is wrong for externally-supplied data no part of the daemon can regenerate
  - `copy_all_from`'s doc comment claimed all KG tables are rebuilt at the end of every reindex. That is true of the derived pair and false of the contributed table, and the sentence is what made the defect invisible to a reader; it now distinguishes the two
- **`corpus_corruption_quarantine_4227.rs` used a `PersistedIndex` struct literal that no longer compiles.** #5523 marked `PersistedIndex` `#[non_exhaustive]` and converted every struct-literal construction site that existed at the time of its sweep; the #4227 quarantine test file landed in parallel and was never visited, so `cargo check -p trusty-search --tests` failed with `E0639` once both were on `main`. The test now builds through `PersistedIndex::new()`. `finish_reindex`'s teardown helpers (`stop_pollers`, `resolve_corpus_swap`, `resolve_hnsw_swap`, `rebuild_kg`) are also extracted into a new `finish_teardown` module, bringing `finish.rs` back under the 500-SLOC cap after #5514 and #5527 combined pushed it over
- **14 dangling `Test:` doc-comment pointers repointed to the tests that actually cover the claimed behavior.** #5510, #5514, and #5523 merged with `Test:` citations naming test functions that either landed under a different name or were never written, tripping `scripts/check_test_pointers.sh` on main. Most were renames (`restore_*` → `resolve_*` in `boot_markers.rs`/`persistence.rs`; `registration_with_serve_is_ok` → `registration_with_serve_is_ok_and_reports_the_five_facts`; `real_redb_2x_file_is_old_format_not_corruption` → `old_format_is_backed_up_and_recreated_without_error`) or pointed at the wrong module for an end-to-end test that actually lives in `commands::start_restore`'s `markers_tests` submodule. `degraded.rs`'s citation of `ingest_503_is_not_retryable_when_another_producers_row_is_the_blocker` was a duplicate of an already-cited test's coverage and is consolidated rather than repointed. `health.rs`'s citation of `health_reports_the_deferred_embed_queue_depth` named a test that was never written — no test exercises the live `deferred_embed_queue_depth()` wiring end to end — so the doc now states that gap honestly instead of citing a nonexistent test.
- **The `Teardown guard` CI gate reported ten unguarded durable writes in `core/corpus/contrib.rs` that do not exist.** Every flagged site is a `#[cfg(test)]` unit test over its own `tempfile::tempdir()` `CorpusStore`, unreachable from any live index a `DELETE` could race; the one real production writer, `ingest_graph_handler`, was already declared. The gate skips test regions through `scripts/lib/sloc_awk.sh`'s `#[cfg(test)] mod` matcher, which balanced braces over text with no notion of string literals — so the unmatched `{` in `b"{ not a contrib graph"` left the whole module reading as unterminated and its test code was scanned as production. Region detection now reads a string-aware re-strip of the raw lines, closing three mechanisms: a brace inside any literal form, a `//` inside a string (a URL) that made the comment stripper eat a closing brace, and an unmatched `/*` inside a string — a glob like `"**/*.rs"` — that blanked every line to EOF including the `#[cfg(test)]` attribute itself
  - `commands/integrate.rs`, `core/repo_config.rs`, and `service/grep.rs` were primed for the same false report by the glob mechanism and are fixed by the same change; they were silent only because their tests happen not to call a method in `teardown-guard-methods.tsv`
  - the gate now names a file whose `#[cfg(test)] mod` region it could not close and tells the reader not to add a manifest row. Two independent investigations of this failure both proposed `EXEMPT` rows, because the message named call sites and nothing pointed at the classifier — and an exemption bought to clear a false red outlives the mistake
  - that diagnostic asks the shared matcher whether a region was opened (`emit_opener`) instead of re-scanning the raw file. Its first version used a second, string-blind awk, so a file that merely quoted `#[cfg(test)] mod` inside a string read as a failed close: a genuine unguarded write there would have been answered with "do NOT add a manifest row, fix the parser", which is the exact inversion of the correct fix
- The file watcher no longer silently drops the OS "you missed some, re-scan"
  signal. On a kernel or user event-queue overflow `notify` raises
  `Flag::Rescan`, but `notify-debouncer-mini`'s `DebouncedEvent` has no field
  for the flag, so it was destroyed before the watcher saw it — on macOS the
  surviving path names a directory, which `handle_modified` discarded at its
  `is_dir()` guard, and on Linux the event carries no path at all. The daemon
  never learned about any change in the dropped batch, so searches over those
  files answered as though the edits had never happened.
- Raw events are now tapped ahead of the debouncer, and a rescan triggers a full
  re-walk of the watched tree: every walked file is re-indexed in bounded
  batches, chunks for tracked files that no longer exist on disk are dropped,
  and the symbol graph is rebuilt once.
- A reconcile that does not fully reconcile the tree is retried with backoff
  instead of being reported as success. That covers both ways a pass falls
  short: it returns an error, or it returns successfully having skipped files it
  could not read. The partial case previously cleared the consecutive-failure
  count and scheduled nothing, so a transiently unreadable file was left stale
  behind a single WARN until some unrelated event happened to touch it. Files
  that could not be read are counted into `RescanStats::files_unreadable`.
- `POST /indexes/:id/index-file` no longer answers `"indexed": true` for a write the per-index `TRUSTY_MAX_CHUNKS` cap discarded. It now returns `500 index_file_failed` naming the cap and how many of the file's chunks were dropped. Previously an index that had reached its cap reported success for every subsequent write, permanently, while accepting nothing — and a search over the discarded content was indistinguishable from a correct empty result. Re-indexing a file already in the corpus still succeeds at cap, since the cap only rejects new chunk ids.
- `CommitTimings::chunks_dropped_by_cap` now also counts chunks dropped by the corpus write-lock cap re-check, which a concurrent commit can reach even when the pre-filter let them through; `CommitTimings::chunks` counts only what was committed.
- The file watcher no longer orphans chunks when a file lands only partly at the chunk cap. `index_file` raises its refusal after committing whatever fit, and the watcher used to record nothing on that error — so a later delete found no tracked chunk ids and left the committed chunks in the corpus, BM25 and HNSW for the index's lifetime, with a later edit's stale-chunk removal skipped the same way. It now records the ids the corpus actually holds for the file, read from the corpus rather than from the id set the file parsed into.
- The M001 schema migration now reports how many chunks the cap discarded while re-chunking `pub const`/`pub static` declarations. A chunk id embeds its chunk type, and M001 only visits files with no `Constant` chunks, so every chunk it splits out is new to the corpus and subject to the cap — a legacy index near its cap could complete the migration having silently indexed less than it claimed. The count is a warning, not an error: failing the migration would re-run the whole pass at every boot and drop the same chunks again.
- The `search_health` MCP tool no longer reports an index whose chunk count is UNREADABLE as one holding zero chunks. The daemon's `chunk_count` is optional and `GET /indexes/:id/status` deliberately sends `null` under a 200 when the durable corpus failed to open, so reading it with `unwrap_or(0)` turned "I could not measure this" into "it is empty" — and prescribed `trusty-search index` / `doctor --fix`, a reindex, against a write-quarantined corpus whose chunks are intact on disk. An absent, null, or non-numeric count now reports `index_unknown` and forwards the `corpus_open_failure` block that arrives in the same body and was previously discarded, with remediation keyed to the daemon's own `transient` classifier: retry when it says the failure is transient, operator action when it does not. A genuine count of `0` still reports `index_empty` with its existing reindex remediation.
- `/health`'s `warm_boot_degraded` recompute no longer clears a real degraded signal because it could not read an index's stages. A contended `try_read` was folded into "this stage did not fail" and the result written to the sticky flag; the identical idiom in the `/health` poll is justified by a re-scan two seconds later, which this one-shot recompute does not have, so an unreadable handle cleared the flag until the daemon restarted. Contention is not hypothetical here — the deferred-embed catch-up that triggers the recompute takes the same write lock, and tokio's fair `RwLock` fails `try_read` on a merely queued writer. An unreadable handle now blocks only the CLEARING of the flag and never manufactures a failure, and the recompute reports whether its scan was conclusive so an inconclusive one leaves the deferred-embed drain edge armed for the next poll instead of spending it.
- **`neither_source_leaves_the_project_fallback_intact` read the invoking shell's `TRUSTY_INDEX` instead of the clean environment it asserts.** Two of its rows parsed in-process, and clap resolves `env = "TRUSTY_INDEX"` from the live process environment during `try_parse_from`. The first row failed outright under any shell that exports the variable. The second masked more than it reported: it asserts that `--project` still derives an index id when nothing else pins one (#1373), and with the variable set it passed on the environment value, so the derivation it names was never exercised. Both rows now spawn the clean child process the module's other rows already use (closes [#5709](https://github.com/bobmatnyc/trusty-tools/issues/5709))
- Stopped `memguard`'s doc comment from linking to
  `trusty_common::sys_metrics::physical_footprint_mb`, which is macOS-gated and
  so unresolvable on Linux. The link is cross-crate, which is why repairing
  trusty-common's own six links did not fix it.
- **Merge-base resolution compared two commits, so it never saw uncommitted work.** `core::git::resolve_branch_files` ran `git diff --name-only <base>..HEAD`; on a four-change fixture it reported 1 of the 4 real differences, missing the uncommitted edit, the untracked file, and the deletion. A live worktree is mostly uncommitted work, so [ADR-0050](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/adr/0050-colocated-path-tied-identity-with-delta-indexed-worktree-facets.md)'s delta-indexed worktree facets cannot be built on that answer. First increment of that ADR; it adds no indexing behaviour of its own
  - `core::git::resolve_merge_base_delta` is the new entry point. It diffs the merge-base against the **working tree**, adds untracked files via `ls-files --others --exclude-standard`, and returns `changed` and `deleted` separately — a deletion means "drop the base facet's chunks", which the old single list could not express
  - a failed untracked-file step returns `None` rather than a partial delta. A partial delta reads as a complete answer while silently omitting files that exist in the tree, and the caller cannot tell the two apart
  - both git calls use `-z`, so paths containing spaces or non-ASCII bytes arrive verbatim instead of in git's quoted form
  - `resolve_branch_files` delegates and keeps its signature, so the [#122](https://github.com/bobmatnyc/trusty-tools/issues/122) branch boost now covers a file being edited before it is committed. Deletions stay out of it — a deleted file has no chunks to boost
- `POST /indexes` now refuses with `409` when the requested `root_path` names a different directory tree than the one already registered under that id. Registration was asymmetric: a second id claiming a registered tree was rejected and hardened three times over, but the same id over a new tree was accepted with `200 {created: false}` while the previously registered tree went on answering every query. Live (resident) handles only — an id whose only claim is a stale cold record still re-registers at the new tree, which is how an index whose tree moved gets recreated at all (#3993 round 3's recreate-after-move path); that reap is now logged at `warn` naming both roots. A genuine re-registration of the same tree — including a differently-cased spelling of one inode — stays idempotent, and the `already exists` response now names the tree it joined so a client can verify rather than infer ([#5827](https://github.com/bobmatnyc/trusty-tools/issues/5827))
- `DELETE /indexes/{id}` no longer releases its teardown guard while the index's
  file watcher still holds the indexer. `WatcherTask::stop` only called
  `JoinHandle::abort()`, which reaps an idle task inline but not a running one,
  so the watcher's `Arc<RwLock<CodeIndexer>>` — and the open redb corpus it owns
  — could outlive the delete. Recreating the same id then hit
  `DatabaseAlreadyOpen`, set `corpus_open_failed`, and answered `500`. `stop`
  now awaits the consumer task's termination (issue #3049).
- `POST /indexes/{id}/search` no longer answers an index whose durable corpus
  cannot be read with an empty result set at HTTP 200. The in-memory chunk map
  and BM25 corpus are a cache of that corpus; idle eviction empties them, the
  rehydrate that would refill them read the same broken corpus and reported its
  failure only to the log, and `fetch_chunks_for_ids` did the same before
  falling back to those now-empty maps. An index holding 85,269 chunks returned
  `results: []` with `bm25_lane_degraded: true` — a flag that means "still
  warming up", which is the one thing this state is not — and the workaround was
  to delete and recreate the index. A failed durable read is now recorded on the
  index and the search refuses with `503 index_corpus_unavailable`, naming the
  index and the underlying fault. The record clears on the next successful read,
  so a transient failure does not wedge the index. Refs #5917.
- The sibling surfaces that read the same corpus refuse it too, instead of
  answering. `POST /indexes/{id}/grep` and `POST /grep` derive their file set
  from the chunk corpus, so an unreadable one answered
  `{"matches": [], "total": 0}` — "this literal is nowhere in your code" for a
  corpus that was never scanned. `GET /indexes/{id}/call_chain` resolves its
  entry point against the same snapshot and answered
  `404 entry point not found` for a symbol that exists. All three now return the
  same `503 index_corpus_unavailable`. The global `POST /search` fan-out still
  answers `200` so one broken index cannot fail the sweep, but now reports the
  index it dropped as `corpus_read_failed_indexes_skipped`. Refs #5917.
- The two producers of `index_corpus_unavailable` carry one field set: the
  open-failure body (#4087) gained `retryable` beside its `transient`, and the
  read-failure body (#6043) gained `failure_kind: "read_failed"` and `transient`
  beside its `retryable`. Refs #5917.
- **An upgrade onto the #767 allowlist gate dropped 103 of 121 registered indexes from warm boot.** The one-time grandfather pass ran only when `allowlist.toml` was ABSENT, so a box whose file already held ~24 hand-added entries never got the migration and `retain_approved_entries` excluded every registered root that file did not list — `warm-boot DEGRADED: only 11/37 indexes loaded` with `skipped_tcc: 0`. Before #5686 nothing read `allowlist.toml` at registration time, so a pre-upgrade copy is a partial record of `index add` calls, never a curated policy (closes [#5926](https://github.com/bobmatnyc/trusty-tools/issues/5926))
  - the pass now keys on the durable `.grandfathered` stamp alone and MERGES the registered roots the allowlist union does not already approve into whatever file is there. It creates the file when absent, exactly as before
  - the stamp is what separates "never approved because the gate is new" from "explicitly de-approved": it is written only by a pass that has had its turn, so once it exists a root the operator pruned stays pruned (`grandfather_does_not_resurrect_a_root_removed_after_the_pass_ran`). The buggy early return never wrote it, so an affected install is still distinguishable and the fix reaches it on the next start
  - an `allowlist.toml` that does not PARSE is left untouched and does not burn the one-time pass — the merge is a read-modify-write, and overwriting an unreadable file would discard every approval in it
  - each root is still re-checked against the hard denylist before it is written, so a sensitive root that predates the gate is refused rather than laundered into a standing approval

- **Nothing observed the exclusion.** It existed only as one `warn` line per entry, so the drop surfaced on `/health` as `skipped_tcc: 0` beside a "< 80% of prior" error whose remedy text was re-granting Full Disk Access — the one explanation those counters ruled out
  - `GET /health`'s `warmboot_summary` gains `indexes_skipped_unapproved`. Any non-zero value forces `warm_boot_degraded` on its own, so an allowlist exclusion is degraded even on a box with no prior count recorded, and `recompute_warm_boot_degraded` will not heal the flag while indexes stay excluded
  - the allowlist exclusion now emits its own `error!` naming the cause and the remedy, and the "< 80% of prior" line drops the Full Disk Access instruction when that counter already explains the drop
- **The `clustering` feature did not compile.** `concept_cluster`'s `chunk_with` test helper builds a `CodeChunk` literal and predates the `on_branch` and `archive_reason` fields; `#[serde(default)]` on those two covers deserialization only, so the literal failed `E0063`. The module sits behind the off-by-default `clustering` feature and no CI job passes that flag, so its 7 tests had never run. The helper now names both fields (closes [#5931](https://github.com/bobmatnyc/trusty-tools/issues/5931))
- `GET /indexes/{id}/chunks` no longer reports a failed corpus read as an empty
  index. Both enumeration paths absorbed the failure: the cursor path turned a
  redb read error into an empty page with `next_cursor: null`, which a paging
  client reads as "corpus exhausted", and the offset path reported the in-memory
  chunk map's length as `total` even when a rehydrate had not committed. An
  index holding 50,929 chunks exported zero of them at HTTP 200, and
  trusty-analyze scored the empty corpus and published
  `complexity_distribution total: 0`. Both paths now return
  `503 index_corpus_unavailable` with `retryable: true`. The offset path waits
  out a slow rehydrate first, retrying on the same `REHYDRATE_RACE_RETRIES`
  budget the BM25 and grep lanes use (~27s at the defaults), so a large cold
  index that simply takes 27-40s to rehydrate serves its corpus rather than
  erroring. Refs #6043, #5917.
- `build.rs` keeps the committed `ui-dist/` bundle instead of running `make release-prep` on every cold build. That target rebuilds the UI and re-mirrors `ui/dist/` into `ui-dist/`, rewriting files git tracks on a build that had no UI change to ship. Freshness is decided by `scripts/check-ui-bundle-freshness.sh`, the same check `preflight-publish.sh` runs as CHECK 7, and an unreadable answer keeps the committed bundle rather than rebuilding it. `FORCE_UI_BUILD=1` rebuilds unconditionally, and the pnpm fallback path re-stamps the bundle only when a build actually ran. Backported from trusty-memory ([#6060](https://github.com/bobmatnyc/trusty-tools/pull/6060), [#5078](https://github.com/bobmatnyc/trusty-tools/issues/5078))
- **The symbol graph keyed every node by bare `function_name` and resolved every callee to whichever definition registered first, so call chains were confident and wrong.** On the 85k-chunk dogfood index a probe over 15 entry points found 99 callee edges of which 12% were same-file and 74% pointed into an unrelated crate; `HnswStore::upsert` anchored to trusty-common's method while its callers were all trusty-search's, and `self.index.write()` bound to an arbitrary workspace `write`. Every consumer of `get_call_chain` (HTTP and MCP) and of KG expansion read those edges as fact — [#6167](https://github.com/bobmatnyc/trusty-tools/issues/6167)
  - node identity is now `<file>::<symbol>`, so two files defining the same name get two nodes. Registration used to keep the first and silently drop the rest: a four-definition corpus built three nodes
  - a callee becomes an edge only when the resolver has grounds — the caller's own file, then its directory, then its package, then a name with exactly one definition in the whole corpus. A name that is ambiguous at the narrowest scope that matched produces no edge at all, rather than an arbitrary one. Cross-file resolution additionally requires a matching file extension, and `CallsFunction` targets must be callable, so a Rust call no longer binds to a `.ts` method or to a module
  - `<path>::<symbol>` now anchors an entry point instead of returning 404, matching a full qualified key or any path suffix of one. `Type::method` and bare names are unchanged
  - a bare entry-point name matching several definitions still anchors to the most-connected one, but the report now names the alternatives instead of hiding the choice
  - `SymbolGraph::resolve_symbol` returns the new `SymbolMatch`; `symbol_for_chunk` and `degrees` are keyed by qualified identity; `callers_keyed` / `callees_keyed` traverse by it. `resolve_entry_point` returns `EntryAnchor` rather than a `(symbol, chunk)` tuple
  - a persisted graph written before this change loads unchanged, with the old one-node-per-name behaviour, until the index is rebuilt
- **A symbol graph persisted before the #6169 fix kept loading, so `get_call_chain` answered with the old bare-name semantics on every index built before the upgrade.** #6169 changed how call edges are constructed; it invalidated nothing already on disk, and the previous release note said so — an existing index kept its stale graph until someone reindexed by hand. The persisted rows carried no marker separating the two formats, so nothing could tell them apart — [#6171](https://github.com/bobmatnyc/trusty-tools/issues/6171)
  - `save_kg_graph` now stamps a KG format version into `_meta`, in the same redb transaction as the rows it describes, so the stamp and the graph can never disagree
  - `SymbolGraph::load_from_corpus` checks that stamp before hydrating anything and returns `Ok(None)` when it does not match. Every caller already reads `Ok(None)` as "rebuild from the chunk corpus", so a stale graph is replaced on the next warm-boot with no manual reindex and nothing to delete
  - the check fails closed: a missing stamp (every pre-#6169 index), a truncated one, an unreadable `_meta` table, and a version from a newer daemon all force the rebuild. A version mismatch logs which format was found and how many nodes were discarded; a corpus that has simply never saved a graph stays silent
  - **upgrade cost:** every index that already exists pays one full symbol-graph rebuild on its first load after upgrading — on a large corpus that is the dominant non-embedding part of a warm boot, and it is paid per index, not once. The rebuild re-stamps the corpus, so every boot after it loads from disk as before. No reindex or embedding work is triggered
- Resolved 12 broken rustdoc intra-doc links in `service::rpc`'s module-level
  docs (`queries`, `writes`, `streams`, `chat`) — private helper names (`guarded`,
  `bulk_guarded`, `unguarded`) are now plain code spans rather than dead links,
  and public items (`register`, `IndexBody`, `SearchAppState`, `METHOD_CHAT`)
  resolve through fully-qualified reference-style links — unblocking the
  rustdoc intra-doc-link publish gate. No behavior change (#6285).
- **A cold-parked index reports the retryable `-32002` end to end, proved through both transports** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285)). Slice 2 proved only the permanent half of the 503 split against a live daemon; the retryable half is the one a consumer acts on, because such an index is registered, built, and one search away from serving.
- **A daemon that cannot bind its socket is now proven to exit rather than serve HTTP alone** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285)). The behaviour shipped in slice 1; what was missing was a test driving `run_daemon()` itself. `run_daemon_refuses_a_socket_another_process_is_serving` starts a real listener on the isolated socket path first, then calls `run_daemon`, and asserts both that it returns an error naming the path and that no `http_addr` file was written — so a half-bound daemon can never announce itself to the consumers the retire slice will move.
- A reindex could leave an index unable to accept any further vector write for
  the life of the daemon. Each reindex checkpoint saved to a staging file and
  recorded it as the store's snapshot source; an idle or memory-pressure
  demotion then re-viewed the store from that file; resolving the swap renamed
  or deleted it without telling the store, so every later write failed
  `usearch failed to promote view → mutable load: No such file or directory`,
  and a failed promote never clears `is_view`, so the store could not heal
  itself. Committing the swap now re-points the store at the live path, and
  aborting it restores the store from the live snapshot. As a backstop for a
  recorded snapshot that vanishes for any other reason, promoting a view whose
  file can no longer be read rebuilds the graph from the mapping still held in
  memory instead of failing forever (#6299).
- `trusty-search setup --client chatgpt` prints the registration a GUI MCP
  client can actually spawn: this binary's absolute path, the `serve` argument
  vector, and a working directory that exists (#6307). Configured with the bare
  command `trusty-search`, ChatGPT desktop failed the spawn with exit 127 —
  launchd starts GUI apps with `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, which
  contains no directory any trusty-* binary installs into — and reported only
  that no tools were found. The path is read from `current_exe`, so it is right
  wherever the binary was installed rather than assuming `~/.cargo/bin`, and the
  working directory replaces the client form's `~/code` default, which does not
  exist on every machine and fails the spawn on its own. ChatGPT desktop keeps
  no local MCP config file that a tool may write, so the command prints the
  three values to paste and changes nothing on disk.
- **Two `commands/start/restore.rs` tests left 6 empty directories in `$HOME` on every run.** `warmboot_counts_every_entry_the_allowlist_excluded` and `a_partial_pre_gate_allowlist_does_not_cost_indexes_on_upgrade` built their fixture roots with `tempdir_in(dirs::home_dir())` inside a `.map()` and then called `std::mem::forget(dir)` to keep each guard alive past the closure. `mem::forget` skips `TempDir::drop`, so `~/ts-warmboot-count*` and `~/ts-upgrade-partial*` accumulated one pair of triples per `cargo test -p trusty-search` — 120 of them on the reporter's machine over nine days (refs [#6333](https://github.com/bobmatnyc/trusty-tools/issues/6333))
  - the guards now `unzip` out of the same `map` into a `Vec<TempDir>` bound in the test body, so the roots still exist while `retain_approved_entries` canonicalizes them and `Drop` removes them at return. The sibling `warmboot_drops_unapproved_entries` already held its guards this way
- **`DELETE /indexes/{id}` was a silent no-op for a registration the #767 allowlist excluded at warm boot.** `retain_approved_entries` drops an unapproved root before it reaches the hot registry or the cold store, and `unregister_index` decided "does this index exist?" from those two stores alone — so the row was neither deletable nor unknown: the handler skipped the whole durable-cleanup branch and answered `200 {"removed": false, "data_deleted": false}` with the `indexes.toml` row and the on-disk data dir untouched. A live 0.49.4 daemon accumulated 60 such rows, each keeping `warm_boot_degraded` true on every boot and clearable only by stopping the daemon and hand-editing the file; the console delete (#6360) reads `removed: false` as a failure and calls the same handler, so it could not clear them either (refs [#6363](https://github.com/bobmatnyc/trusty-tools/issues/6363))
  - a registration-only id is now removed like any other: the `indexes.toml` row is dropped through `persistence::remove_index_registry_entry`, the data dir goes when `?delete_data=true` asks for it, the root is scrubbed from `roots.toml`, and the response reports `removed: true` with the real `data_deleted`
  - an id in NO store and no `indexes.toml` row now answers `404 {"error": "unknown index: <id>"}`. It used to answer `200 {"removed": false}` — the same body a real-but-undeletable registration produced, which is what let 60 of them go unnoticed
  - a delete whose durable cleanup FAILED now answers `500` with `ok: false` and an `error` naming the failed step. The `indexes.toml` rewrite failure was a `warn!` with no representation on the wire, so a delete that changed nothing durable was indistinguishable from one that succeeded. A registration-only delete that fails this way reports `removed: false`, because nothing was removed
  - `persistence::find_index_registry_entry` / `…_at` look one registration up by id. A registry that cannot be PARSED propagates the error rather than reading back as "absent" (#4317/#4871), so an unreadable file can never produce a 404 for an index that is really there
- **The per-index chunk cap is now a property of the index, not of the process.** `CodeIndexer` resolves `TRUSTY_MAX_CHUNKS` once at construction and stores it, and `CodeIndexer::with_chunk_cap` pins a cap on one instance. The cap was previously re-read from the environment on every insert, so the `chunk_cap` tests — which needed a cap of two or three — pinned that value across the whole test process and silently truncated every other index alive at that moment. `#[serial_test::serial]` did not contain it: that attribute excludes only other `#[serial]` tests, and the tests it corrupted were not tagged. `cargo test -p trusty-search -- chunk_cap tests_cursor eviction_kg_paths` failed 6 runs in 8 before this change and 0 in 10 after ([#6369](https://github.com/bobmatnyc/trusty-tools/issues/6369)).
- A reindex progress stream opened while a reindex was running could lose an
  event or deliver one twice. `ReindexProgress::push` appended to the replay
  buffer under a lock and broadcast after releasing it, while a stream opened by
  snapshotting the buffer under that lock and subscribing after releasing it — so
  an event appended after the snapshot and broadcast before the subscribe reached
  neither path, and one appended before the snapshot but broadcast after the
  subscribe reached both. A dashboard silently skipped a batch, or showed one
  twice, with no error anywhere. `push` now broadcasts while still holding the
  lock, and both transports open through one new
  `ReindexProgress::subscribe_with_replay`, which takes the replay buffer, the
  status, and the subscription under that same lock. Every event emitted through
  `push` or `push_terminal` now lands on exactly one path. Refs #6386.
- A stream opened while a reindex was FINISHING could end without its terminal
  frame. The six terminal transitions in the reindex runner stored the status and
  pushed the terminal event as two separate unlocked steps, and on the `Complete`
  path an RSS poll, a git subprocess, a marker-file write and two `RwLock` writes
  sat between them. A stream opening in that window read a terminal status while
  the replay buffer still lacked the terminal event, and both transports stop
  reading the live channel once the status is terminal — so the stream ended
  silently and the client waited on a completion that had already happened. A new
  `ReindexProgress::push_terminal` stores the status and emits the event under one
  hold of the replay-buffer lock, and every terminal transition routes through it.
  `ReindexTerminationGuard::drop` remains the one emission outside that rule,
  because `Drop` cannot await the lock. Refs #6386.
- `GET /indexes/{id}/reindex/stream` (SSE) and `search.index.reindex.stream`
  (Unix socket) shared the bug because each had its own copy of the two-step
  open. Both now call the one method, so the two transports cannot drift apart
  again. Neither route's observable frame sequence changes for a client that was
  not hitting the race. Refs #6386.
- `trusty-search cleanup` re-reads each index's registration immediately before its own delete, instead of deleting straight from the listing an operator confirmed minutes earlier. An index id is derived from its `root_path`, so a root wiped and recreated inside that window named a live, freshly-reindexed index under the same id — and this command deletes with `delete_data=true`. The delete now proceeds only when the fresh `GET /indexes/{id}/status` succeeded, still reports `chunk_count: 0`, and still reports the root the listing showed; it carries that root as `expected_root_path` so the daemon repeats the comparison under the teardown lock. Every re-check failure — unreachable daemon, non-2xx, an unparseable body, a missing count or root, a populated index, a moved root — refuses that id, reports why, and exits non-zero. The listing step no longer reads an unanswered status as zero chunks either: those indexes are counted and left alone rather than offered for deletion (#6410).
- A reindex halted by the background memory poller reported `"status":
  "complete"` and `"memory_limit_hit": false` on its terminal SSE frame, while
  the daemon recorded the same run as `AbortedMemory`. The frame derived those
  two fields from the batch loop's own `mem_limit_hit` flag, and the enum status
  derived from `mem_limit_hit || mem_abort` — the poller sets `mem_abort` on its
  own tick and the producer then halts at the next batch boundary, so a run can
  end with `mem_abort` set and `mem_limit_hit` never set. A consumer reading the
  wire string, which is what `trusty_common::monitor::search_client` does, saw a
  memory-aborted reindex as a success and would retry straight into the same
  ceiling. Both fields now come from the terminal status the frame already
  carries, so the payload and the enum cannot disagree. `RunTotals::mem_limit_hit`
  is gone with them. Refs #6415, #6386.

### Changed

- `trusty-search index relocate` approves the destination before calling the daemon, and withdraws that approval if the call fails. Approving afterwards meant the now-gated `PATCH /indexes/:id` refused every destination that was not already approved — the normal case for a moved repo (#767).
- `SearchAppState` is `#[non_exhaustive]`. It gains fields regularly and each one was a breaking change purely because an external struct literal could name them all; taken alongside the `allowlist_paths` break so the next field costs nothing (#767).
- `service::daemon::pid_alive` is now `pub` and is the crate's single implementation. `commands::stop` carried a byte-identical private copy; the new staging reaper would have made a third. `pub` rather than `pub(crate)` because `commands::stop` lives in the binary crate and reaches this through the library's public `service` module. Additive only — no existing signature changed
- `core::corpus_recovery::is_incompatible_corpus_format` and
  `backup_incompatible_corpus` now delegate to
  `trusty_common::redb_open::is_incompatible_format` and
  `backup_incompatible_file`, and `INCOMPATIBLE_CORPUS_SUFFIX` aliases
  trusty-common's constant (#5063). Same verdict and same quarantine path —
  suffix plus numbered anti-clobber fallback — for every input. The corpus
  recovery policy is unchanged and stays here: it fails CLOSED on genuine
  corruption (#4227) via `is_genuine_corpus_corruption`, which remains
  trusty-search's own predicate, and it opens with a tuned page-cache size.
- Daemon-address resolution now runs through
  `trusty_common::daemon_guard::DaemonAddrLayout::TRUSTY_SEARCH`
  ([#5670](https://github.com/bobmatnyc/trusty-tools/issues/5670)). The private
  copy in `commands::daemon_utils` is deleted: `daemon_base_url()`,
  `daemon_port_path()`, `service::http_addr_path()`, and
  `service::write_http_addr_file()` are now thin bindings to the shared
  implementation, and `service::DEFAULT_PORT` reads its value from the same
  layout. Every discovery path, fallback, probe timeout, and refresh write is
  byte-for-byte what it was — the change exists so `tga`, which cannot depend on
  this crate, stops needing a second copy of the rules that #117 and #3545 were
  fixed in.
- **MCP protocol primitives now come from the `trusty-mcp` crate instead of `trusty_common::mcp`** — imports move from `trusty_common::mcp::…` to `trusty_mcp::…`, and the `trusty-common/mcp` feature is replaced by a direct `trusty-mcp` dependency. No behaviour change: the types and functions are byte-identical, only their home crate moved (ADR-0040, [#5803](https://github.com/bobmatnyc/trusty-tools/issues/5803))
- **`core::bm25` now exposes a trusty-search domain type instead of re-exporting the shared scorer.** The module was a 16-line `pub use trusty_common::bm25::{tokenize, BM25Index as Bm25Index}`, while trusty-memory already wrapped the same scorer in its own `PalaceBm25Index`. The two subsystems share one BM25 implementation but differ in persistence and lifecycle — search keys documents by chunk id against redb/usearch, memory keeps per-palace snapshots — so search-specific behaviour had nowhere to live except inside the shared core that memory also depends on. `CodeBm25Index` is a newtype over `trusty_common::bm25::BM25Index` exposing the eight operations the code indexer actually performs; every method delegates straight through, so scoring, tokenization, and the per-document term cap are unchanged. `trusty_common::bm25::BM25Index` itself was not modified
- **Breaking: `trusty_search::core::bm25::Bm25Index` and `trusty_search::core::bm25::tokenize` are removed.** `core` is re-published from `lib.rs`, so both were public API. Keeping the alias would have left one module exporting two names for BM25 when trusty-search called neither the alias nor `tokenize` anywhere in its own source. A caller that wants the raw scorer should depend on `trusty-common` and name `trusty_common::bm25::BM25Index` directly, which is what trusty-memory already does
- The dashboard's Svelte source moved out of this crate to `crates/trusty-console/ui-search/`, where trusty-console builds it and serves it at `/tools/search/`. `/ui` still serves the same bytes: the crate-root `ui-dist/` bundle stays committed and embedded, now mirrored from the console's build by `make -C crates/trusty-search sync-ui`. `build.rs` no longer builds anything and reports a stale bundle instead of rebuilding it (#6155, #6284).
- `POST /admin/stop` now answers `503 shutdown_unavailable` (`retryable: false`)
  when no shutdown driver is listening, instead of reporting `ok: true` for a
  daemon that will keep running. A live daemon subscribes before it serves, so
  the refusal fires only when the stop genuinely cannot happen (#6285).
- The Unix socket accepts frames up to 64 MiB instead of the shared 8 MiB
  control-plane default, matching the `DefaultBodyLimit` that
  `POST /indexes/{id}/graph` already carried — which now names that constant
  rather than restating the literal. A client reads its own responses under its
  own budget, so a consumer dialling these names must use
  `trusty_common::uds::send_framed_request_capped` with the same figure (#6285).
- **Every socket method's lane is now pinned, not one representative per lane** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285)). Slice 4's review recorded that its two lane tests each covered a single method, so moving one between `bulk_write!` and `free_write!` by mistake changed behaviour under load with nothing failing — the `*_over_the_socket_matches_the_http_body` tests compare bodies and say nothing about admission. `lanes_tests.rs` now carries a row per method, checked against `service::socket::METHODS` first so a method that reaches the socket without a row fails rather than going untested. All twenty-five are asserted against a saturated limiter; the deadline axis is asserted against a subject that genuinely pends, because `tokio::time::timeout` polls its inner future before its deadline and a fast handler answers identically in either lane.
- **Three refusal classes get their own JSON-RPC codes instead of `internal_error`** (refs [#6285](https://github.com/bobmatnyc/trusty-tools/issues/6285)). The write surface is the first to refuse for reasons a caller can act on but did not cause by malforming its request, and all three read as "file a bug" under the old mapping: `403` (root not approved for indexing) answers `-32003`, `409` (a registry collision) answers `-32009`, and `429` (the reindex cooldown) answers `-32013`. The first two are the numbers `trusty-mpm` already uses for the same meanings. `500` is unchanged and still `internal_error` — a corpus that would not open is not something the caller could have sent differently.
- Deleting an index now deletes its on-disk data by default, and keeping the data is the explicit opt-out (owner ruling, #6422).
  - `trusty-search index remove` sends `?delete_data=true` and asks "This cannot be undone." before it runs. `--keep-data` deregisters only and leaves the corpus; `--yes` answers the prompt for a script. A non-interactive run without either is refused rather than prompted into a hang.
  - `index remove` now reads the daemon's answer instead of its status code. `200 {"removed": false}` is a failure, and a delete whose registration went while `data_deleted` came back `false` is a failure too — it used to print a tick, recording the corpus as reclaimed while every byte was still on disk (#3049). The local config and allowlist rows are still cleared in that case, because the registration really is gone.
  - The `delete_index` MCP tool takes a new `delete_data` argument, absent ⇒ `true`. A present-but-non-boolean value is `InvalidParams` rather than a coerced guess. **Breaking for remote callers that wanted deregister-only**: there was no way to ask for it before, so nothing that worked stops working, but the tool's schema and description now advertise the choice.
  - `DELETE /indexes/{id}` itself is unchanged: absent `delete_data` still means preserve (#4123). Every surface above sends the flag explicitly, so the two defaults never have to agree.
- Each `indeterminate` row of `GET /registry/orphans` now carries `colocated` and `repo_identity`, the same registration metadata an `orphans` row already carried. A caller offering a per-row review of a root the daemon could not check needs to show what the registration is before an operator settles it.

### Security

- **A failed read of either input to the reindex root-move trust gate let an untrusted root override through.** Both inputs degraded to "trusted": `handle.read_indexed_root().await.unwrap_or(None)` turned a redb error into "this index has no prior root", which skips the #2178 gate entirely, and `load_index_registry(…).ok()` turned an unparseable `indexes.toml` into "no persisted entry", which `root_move_is_trusted` answers `true` for. The gate now refuses on either read failure — `409` from `POST /indexes/:id/reindex`, `mark_reindex_failed` plus a fatal SSE `error` event from the runner (closes [#5357](https://github.com/bobmatnyc/trusty-tools/issues/5357))
  - refusing costs a retry; proceeding walks an unvalidated root and lets the finish-phase prune pass delete every chunk it does not find there — the #402 root-hijack incident's ending, reproduced in `reindex_refuses_when_the_corpus_indexed_root_read_fails`
  - `Ok(None)` still means "nothing to relativize against" and still skips the gate, so BM25-only and never-stamped indexes are unaffected; only a genuine `Err` refuses
  - a third fail-open sat inside the read itself: `read_indexed_root_sync` returned `Ok(None)` when the stored `indexed_root` bytes failed UTF-8 decode, so a CORRUPTED root read back as "never indexed" and skipped the gate before any of the above could see it. Only `write_indexed_root_sync` writes that key and it always writes valid UTF-8, so the corrupt case is now an error
  - the decision moved into `service/reindex/root_gate.rs`, so the runner's spawn-time gate and `reindex_handler`'s request-time mirror of it are now one function instead of two copies that had already drifted
  - a root MOVE now applies `set_root_path` in the runner, after its own gate, instead of in the handler at request time. One read of `indexes.toml` drives both the decision and the mutation, so a registry write landing between the two reads can no longer strand the indexer on a root the corpus was never relativized against — dangling paths that pass the lexical `file_is_within_root` filter and report `stale_index_root: false`. An override where the corpus already agrees with the new root still syncs in the handler; nothing there needs deciding. Until the runner's gate passes, the handle's new root and the indexer's old one disagree, which fails closed: empty results with `stale_index_root: true`
  - a refusal also points the indexer back at the root the corpus is actually relative to, for the routes to that divergence the deferral does not cover (a stale in-memory handle)

### Documentation

- **The module `Test:` pointer in `commands/daemon_utils.rs` now names in-crate tests.** It cited `trusty_common::daemon_guard::addr_tests`, which `scripts/check_test_pointers.sh` can never resolve because it scopes a pointer to the citing file's own crate — so the pointer broke the `Test pointers` CI gate on `main`. It now leads with `daemon_base_url_falls_back_when_http_addr_dead` and `daemon_base_url_prefers_isolated_instance_over_stale_default_cache`, the two regression tests in that file that exercise the delegation, and keeps the trusty-common reference as prose.
- Repaired every broken rustdoc intra-doc link in this crate and added
  `#![deny(rustdoc::broken_intra_doc_links)]` to its crate root(s), so a new
  one fails the build instead of shipping as dead text on docs.rs (#5744).
- **Module docs render once instead of twice.** 11 modules carried both an outer `///` on their `mod x;` declaration and their own inner `//!`; rustdoc concatenates the two, so each module page showed two summary lines and two Why/What/Test triples. The outer is gone and the inner `//!` is now the single module doc, per the `//!` convention in `documentation-style` and DOC-38 §3.1 ([#5754](https://github.com/bobmatnyc/trusty-tools/pull/5754))
  - no prose was lost: each pair was read on both sides and the outer removed only where every fact already appeared in the inner
  - `service_unit::launchd_unit_tests` was the one place the two sides were byte-identical — its macOS-gating paragraph appeared verbatim twice
  - links in the merged doc used to resolve against the parent module's scope, which is what broke 452 of the 852 intra-doc links repaired in #5744; inner-only removes that trap rather than working around it
- Fixed the stale doc comment on `SHRINK_GUARD_RATIO_DIVISOR`
  (`core::store::usearch_store`), which still described the periodic HNSW
  persister's checkpoint race as open work tracked by #3970. #3970 is closed;
  #3975 shipped the staged-write-then-swap the comment cited as a
  recommendation, and the comment now describes that fix (#6202).
- The `service::rpc` module headers link their own items again. `error` and
  `reads` each carry a `///` doc on their `pub mod` line, which merges with the
  module's `//!` header and makes rustdoc resolve the whole doc in
  `service::rpc` — so `rpc_error_from_http`, `RpcError`, `CODE_UNAVAILABLE`,
  `CODE_UNAVAILABLE_PERMANENT` and `register` rendered as dead literal text and
  denied `cargo doc`. Each header now ends with fully-qualified reference
  definitions.

## [0.44.0] — 2026-08-10

### Added

- Reindex now reports a per-stage wall-clock breakdown — hash-cache load, corpus
  carryover copy, batch pipeline, prune, HNSW commit, corpus commit, KG, and an
  explicit unattributed remainder — in the `reindex phase timings` log line and
  in the `complete` SSE event's `timings` object. This replaces the derived
  `model_load_approx_ms` residual, which folded five distinct stages into one
  number computed by subtraction, leaving the cost of a corpus carryover copy
  unmeasurable. Adds `tests/reindex_stage_profile.rs`, an `#[ignore]`d harness
  that prints cold and warm breakdowns against a throwaway temp corpus (#5024).

### Fixed

- Updated doc comments, `Cargo.toml`, and `CLAUDE.md` that still named
  `open-mpm` as a consumer/orchestrator to say `trusty-agents` (renamed in
  #831), and removed an orphaned `.open-mpm/agents/` fixture directory
  (2 stray `.toml` files, unreferenced by any code) that was left behind in
  the crate tree.
- `cargo test -p trusty-search` compiles again. #5345 gave `index_status` and
  `chunks` a JSON body, changing their error type from `StatusCode` to
  `(StatusCode, Json<Value>)`, but two `assert_eq!` calls in
  `deleted_cold_parked_index_is_404_not_a_permanent_503` still compared the
  whole tuple against a bare `StatusCode`, so the lib-test target failed to
  build and took every gate on `main` with it. The three guards that test pins
  now destructure the response and assert both the 404 and the
  `unknown index: <id>` body, so a regression that returns 404 while still
  advertising `restore_via` is caught rather than passing on the code alone.
- A write-quarantined index (#4122) no longer performs any durable write. Its
  shutdown flush used to write its deliberately-empty in-memory corpus over the
  legacy `chunks.json` snapshot — a file the warm-boot `chunks.json →
  index.redb` migration still reads — while the quarantine's own ERROR
  diagnostic claimed the on-disk corpus was untouched. The gate now sits on the
  whole snapshot-write family (`save_chunks_to_disk`, `flush_corpus_to_disk`,
  `save_vector_store`, `spawn_incremental_persist`), so the HNSW graph is
  protected on the same path, and the diagnostic's claim is true of every
  on-disk artifact.
- Warm boot no longer spends a full tracked-root relocation walk on every registry entry whose `root_path` was deleted. The walk (measured 9.5–10.5 s over 248 tracked roots) was recomputed per dead entry even though its result is identical for all of them within a boot; 55 dead entries on the reporting machine kept a live 70k-chunk index unreachable for the better part of an hour. Entries are now triaged with a single `stat`, live indexes are restored first, and the dead cohort shares one walk under a global `TRUSTY_WARMBOOT_SALVAGE_SECS` ceiling (default 30 s, `0` disables). No registration is removed and no index data is deleted by a failed or skipped probe. (#4846)
- An index skipped by a warm-boot restore timeout is now retried on a backoff instead of staying dark until a human restarts the daemon. Parking it in the cold store (#4087) made it reachable only by a query naming its id verbatim — `list_indexes` omits cold entries and boot reconcile walks registered handles only, so PR #4717's never-walked guard could never see it. The cold store now records why an entry is parked, and a recovery pass drains the timeout cohort (never the deliberately deferred one) every `TRUSTY_WARMBOOT_RETRY_SECS` (default 60 s, `0` disables), giving up after 5 attempts into the existing `indexes_failed` state. (#4250)
- `warm_boot_degraded` and `warmboot_summary.indexes_skipped_timeout` now report the live timeout cohort rather than a counter frozen at boot completion, so a daemon that got its indexes back stops reporting degraded and one that did not keeps a signal of its own. (#4250)
- A cold index whose corpus open lost a race (`DatabaseAlreadyOpen`) or ran past
  its deadline is no longer deregistered for the daemon's lifetime. The restore
  ran to completion without registering a handle, so the loader consumed the
  cold entry anyway and the index became a 404 with no way back — one client
  retry against a slow ~20s cold-start open was enough. Registration is now the
  only evidence a restore succeeded; a transient failure keeps the entry and
  returns a retryable 503 so the next query recovers it.
- No test process can resolve the operator's live data directory any more, so the test suite can no longer register fixture roots in `indexes.toml` (closes [#4255](https://github.com/bobmatnyc/trusty-tools/issues/4255))
  - issue #4094 guarded this with `#[cfg(test)]`, which is set per compilation unit: the `tests/` integration targets and the `[[bin]]` unit tests link the library built without it and kept resolving the real location. `default_data_dir` now branches on the runtime check `trusty_common::running_under_test_harness()` instead
  - `tests/registry_isolation.rs` proves it from the non-`cfg(test)` linkage the old guard missed: it performs a real `upsert_index_registry_entry` and asserts the operator's `indexes.toml` is byte-identical afterwards
  - `TRUSTY_DATA_DIR` still wins over both branches, so tests that set it are unchanged
- The shutdown flush can now actually finish. Its per-index budget floors at
  30 s and ceilings at 20 min, while every window that terminates the daemon
  granted 3–5 s: launchd's `ExitTimeOut` default (measured 5 s on macOS, not
  the documented "system-defined" anything), `trusty-search stop`, and the
  orphan reaper. A flush with real work to do was SIGKILLed mid-sweep on every
  path, losing HNSW vectors committed since the last checkpoint. Two changes:
  every generated LaunchAgent plist now declares `ExitTimeOut`, and `stop` and
  the reaper wait the same window. **An already-installed LaunchAgent keeps
  launchd's 5 s default until its plist is regenerated** — re-run the
  installer's service setup to pick it up (#4393)
- A per-index flush deadline can no longer outlive the process that granted it.
  Deadlines are now minted by a `ShutdownBudget` counting down from the instant
  SIGTERM landed, so a sweep that runs out of window stops cleanly at an index
  boundary — logging how many indexes kept their last incremental checkpoint —
  instead of being cut off partway through a write (#4393)
- `trusty-search start` no longer SIGKILLs healthy daemons that merely share
  its executable name. Its orphan reaper matched on process name plus `start`
  in argv, so any lock-visibility asymmetry — a second instance under
  `--data-dir`/`TRUSTY_DATA_DIR`, a daemon restarted without the override it
  started with, a deleted lockfile — turned a routine `start` into the
  destruction of a live production daemon, with 3 s to shut down. The reaper
  now reaps only processes it has positively identified as sharing its own data
  directory, read from the candidate's own `--data-dir` argument or
  `TRUSTY_DATA_DIR`; a process whose argv or environment cannot be read is
  spared and reported, never killed. `trusty-search stop` keeps its explicit
  stop-everything contract (#4395)
- Two daemons indexing the same repository can no longer splice each other's
  HNSW snapshot. Both staged through the same `hnsw.usearch.tmp` before
  renaming, and colocated indexes keep that file in the project root — outside
  every data directory, so even fully data-dir-isolated daemons collided there.
  The staging name is now scoped to the writing process (#4395)
- `list_indexes?details=true`'s `size_bytes` and `GET /indexes/:id/status`'s `disk_bytes` now sum BOTH storage layouts — the legacy global `<data_dir>/indexes/<id>/` and the colocated `<root_path>/.trusty-search/` introduced by #403. They previously measured only the global directory, which for a colocated index holds metadata and no corpus; because that directory exists, the metric returned `0` rather than `null`. A healthy 527 MB / 71,433-chunk index reported `0`, and an operator diagnosed 11 such indexes as broken and considered deleting them. The field keeps its name and its documented contract ("sum of all file sizes under the index data directory") — reading one of the two locations was the bug, not the contract (#4706).
- `null` now means what it says: neither layout exists. It is no longer reachable for an index that holds data (#4706).
- `last_indexed` gained the same repair. It probed only the global directory for `index.redb`/`chunks.json`, so a colocated index reported `null` freshness — the gap `IndexHandle.last_indexed_at` (#878) was added to paper over, and which still read `null` for a warm-booted handle that had not reindexed in this daemon's lifetime. The newer mtime across the two layouts now wins, so a stale global copy cannot shadow a live colocated write (#4706).
- A `<root_path>/.trusty-search/` with no `index.redb` is no longer counted as an index corpus. That directory name is also the daemon's own runtime directory (`$HOME/.trusty-search/` holds `http_addr` and `mcp_http_addr`), so an index rooted at `$HOME` would have reported the daemon's runtime files as its corpus (#4706).
- `POST /indexes/:id/search` no longer walks both storage directories on every query to compute a byte count it discarded — the freshness field it actually uses now takes a `stat`-only path (#4706).
- MCP `search`, `search_lexical`/`search_semantic`/`search_kg`/`search_all`, `grep`, `index_status`, and `list_chunks` against a worktree that has never been indexed now return a retryable `INDEX_NOT_READY` error carrying the state, reason, and a `grep`/`find` fallback, instead of the daemon's permanent-sounding `404 unknown index` (#4715).
- `GET /indexes/:id/status`, `GET /indexes/:id/chunks`, and `POST /indexes/:id/grep` now return `503` rather than `404` for an index that is registered but not resident (cold-parked after a timed-out warm-boot restore, or permanently restore-failed). A `404` from these endpoints now means the same thing it has always meant on the search endpoint: no such index anywhere (#4715).
- `POST /indexes/:id/grep` now reports a permanently restore-failed index as `index_restore_failed` with the operator remedy (`restart the daemon or re-register`), matching the search endpoint, instead of telling the caller to retry after a restore that will never happen (#4715).
- `GET /indexes/:id/status` gained `semantic_coverage`, carrying `vectors_present` read from the live vector store alongside the per-boot `embedded_this_boot` delta. `stages.semantic.embedded` counts only what the current boot's embed pass computed, so it reads `0` on a fully-working index whose HNSW snapshot was already current — indistinguishable from the dead-lane signature of #2178, and enough to get three healthy indexes flagged during an estate audit. `stages.semantic.embedded` keeps its name and value for wire compatibility (#4787).
- `semantic_coverage.vectors_unavailable_reason` distinguishes `no_vector_store` (BM25-only or `skip_vector` — healthy, nothing to count) from `count_unreadable` (a vector store is attached but its count errored — a fault). A single `null` reported the fault as "not applicable", which is this issue's own defect one level down (#4787).
- `GET /health` gained `indexes_populated`, `indexes_empty`, and `total_chunks`. `indexes` and `warmboot_summary.indexes_loaded` count registration slots, so a deployment where 220 of 222 indexes held zero chunks reported `indexes_loaded: 222/222`, `indexes_failed: 0`, `status: ok` while a consuming application returned empty context on 913 consecutive operations across 44 days. Counts come from the durable corpus (the in-memory map reads `0` after idle eviction) and exclude corpus-failed indexes, whose real count is unknown rather than zero (#4839).
- A durable chunk-count READ error no longer falls back to the in-memory map when counting populated indexes. That map reads 0 after idle eviction (#681), so an unreadable corpus on a populated index would have been counted as empty — manufacturing the exact false signal this issue exists to remove. Such an index is now excluded from `indexes_populated`, `indexes_empty`, and `total_chunks` and logged at warn, so `indexes_populated + indexes_empty <= indexes` and the shortfall is visible (#4839).
- `service install` reads operator tunables from the LEGACY unit when the
  canonical plist does not exist yet. On the host this issue describes — one
  whose live agent still carries the old label — the read returned nothing, so
  `TRUSTY_NO_AUTO_DISCOVER`, `TRUSTY_DEVICE` and `TRUSTY_BM25_CORPUS_CAP` were
  silently dropped moments before eviction deleted the plist holding the only
  record. That defeated #4823 precisely on the migration path this change
  introduces (#4868)
- `service install --force` reloads even when the rendered unit is unchanged,
  and `make deploy` uses it. A deploy changes the BINARY behind a byte-identical
  plist, so without it the install reported the unit already current and launchd
  kept running the old image. `deploy` also boots the job out before
  `cargo install` — the unit is `KeepAlive::Always` (#4113), so a SIGTERM'd
  daemon is relaunched into the middle of the install and gets its binary
  swapped underneath it, which is #87 (#4868)
- `service install` no longer destroys environment variables the live unit
  carried. Before this issue, install wrote a differently-named plist and never
  touched the running agent, so anything the template failed to reproduce was
  merely absent from a file nobody read. Once install began overwriting the LIVE
  unit, the same gap became data loss: the plist on the owner's host carried
  `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS`, `TRUSTY_EMBEDDERD_CALL_TIMEOUT_SECS`,
  `FASTEMBED_CACHE_DIR`, `FASTEMBED_CACHE_PATH` and `RUST_LOG`, none of which the
  named-tunable allowlist mentioned. The first is the hand-patch from an incident
  where a restart cost a 200k-chunk index to a 30 s redb open timeout under
  warm-boot contention — dropping it re-arms that incident, invisibly, until the
  next restart. Every key the installed unit carried is now carried forward
  unless the template computes it itself (`HF_HOME`, `PATH`), so extending an
  allowlist is no longer what stands between an operator and a lost setting
  (#4868)
- The regenerated unit keeps a `WorkingDirectory` the installed one had. The
  template never emitted the key, so regeneration silently changed the daemon's
  working directory (#4868)
- `make deploy` boots out the LEGACY label as well as the canonical one. On a
  mid-migration host the loaded unit is still `com.trusty.trusty-search` with
  `KeepAlive::Always`, so booting out only the canonical label left that daemon
  running into the binary swap — the #87 hazard the bootout exists to prevent,
  and which the old `unload $(PLIST_LEGACY)` line had covered (#4868)
- `trusty-search service install` now installs the unit launchd actually has
  loaded. `LAUNCHD_LABEL` was `com.trusty.trusty-search`; the live agent is
  `com.trusty.search`. So install wrote a plist under the wrong name,
  bootstrapped a SECOND daemon contending for :7878 and the index locks, booted
  out nothing, and left #4393's `ExitTimeOut` fix in a file launchd never reads
  — the corrected plist was written but never activated. The label now comes
  from `trusty_common::launchd_labels::SEARCH`, and install evicts the labels
  earlier installers registered (`com.trusty.trusty-search`,
  `com.bobmatnyc.trusty-search`) so #2938's stranded duplicate is cleaned up
  rather than resurrected (#4868)
- Re-running `service install` with no configuration change no longer restarts
  the daemon: the unit is reloaded only when the rendered plist differs from
  what is installed or the label is not loaded. A failed activation restores and
  re-bootstraps the previous plist instead of leaving search down (#4868)
- The log-rotation agent's label is derived from the daemon's rather than
  restated, and install evicts the orphaned
  `com.trusty.trusty-search.logrotate` a prior version left loaded (#4868)
- `make deploy` no longer declares `com.bobmatnyc.trusty-search` canonical — a
  third label family that has never existed on a host. Every deploy therefore
  unloaded a missing file, killed the daemon, failed to load it back, and fell
  through to `trusty-search start`, leaving it unsupervised and CLI-detached for
  the whole `cargo install`. The target now defers to `service install` (#4868)
- An unparseable `indexes.toml` is now an error rather than an empty registry.
  It previously read back as "no index was ever registered", and the next write
  published that view — overwriting a whole registry with a single entry, which
  is the mass-deregistration both #4317 (73 → 31, then 42 → 5) and #4871
  recorded. The corrupt file is left intact for recovery.
- Registry mutations are serialized process-wide and stage through a
  per-write temporary file instead of one shared `indexes.toml.tmp`. Concurrent
  writers previously interleaved: a registration landing between another task's
  load and its save was silently discarded (the observed 80 → 88 → 80 revert),
  and two writers racing on the shared temp file could publish a spliced,
  unparseable registry.
- The boot orphan-reaper removes orphans by id instead of republishing a
  pre-boot snapshot of the survivors, so an index registered while the sweep
  was deciding is no longer erased by the cleanup.

Known limitation: the fail-closed parse guarantees the WRITE path only. Every
read-only caller still swallows the load error and treats a corrupt registry as
empty — `reindex/runner.rs`, `warm_boot/mod.rs`, `server/tickers.rs`,
`reconcile.rs`, `server/indexes.rs`, `server/indexes_relocate.rs`,
`server/index_config.rs`, `persistence_timestamps.rs`, and
`commands/start/restore.rs`. That is unchanged behaviour, not a regression, but
the guarantee does not extend to them. See #4871.
- A crafted spreadsheet can no longer force unbounded decompression: xlsx/xlsm packages are now capped at 256 MiB of total uncompressed content and 16384 entries before calamine opens them (closes [#4894](https://github.com/bobmatnyc/trusty-tools/issues/4894))
  - a 511 KB adversarial workbook used to extract *successfully* in 143 ms while peaking at 529.8 MiB RSS. `MAX_OFFICE_FILE_BYTES` (10 MiB) bounds the container rather than the decompressed payload, and `EXTRACT_TIMEOUT` (30 s) is a time bound the attack never approaches — so neither existing mitigation applied
  - calamine exposes no size limit and the zip layer bounds an entry read by its *compressed* length, so the check runs outside calamine: declared sizes are summed from the central directory first (rejecting a declared bomb with zero decompression), then every entry is drained through `Read::take` into a sink so a lying size field is caught too. The guard itself allocates O(1) regardless of the cap
  - the document is read into memory once and both the guard and calamine parse those same bytes. Validating a path and then reopening it let an attacker with write access to a watched directory swap a benign workbook for a bomb between the two opens, with the watcher supplying unlimited retries
  - an entry-count cap covers what the byte caps cannot: a package of empty entries declares and decompresses to nothing, yet 200 000 of them in a 16.6 MiB container cost 142.8 MiB of zip metadata before either byte pass ran
  - measured on the same fixture: peak RSS 529.8 MiB before, 11.7 MiB after
  - the cap is package-wide rather than per-part like the docx path because calamine reads the whole package, and because a dense workbook at the container cap decompresses to ~190 MiB almost entirely within one sheet entry — a 50 MiB per-part cap would reject legitimate files
  - `.xls` is unaffected: CFB has no stream compression, so the container cap already bounds it
  - one visible consequence: a file that is not a workbook in any format is now logged as `spreadsheet extraction failed: Cannot detect file format` rather than as the xlsx reader's zip failure, because format detection now sniffs content instead of trusting the extension
  - the guard now fails CLOSED on a zip it cannot open. It reads with `zip` 2.x while calamine parses the same bytes with its own `zip` 8.x, so "our reader gave up" was never evidence that calamine would; treating it as nothing-to-bound let a package crafted to trip the older reader skip every cap and reach calamine unbounded. A container starting `PK` that fails to open is now refused; `.xls` (CFB) and non-workbook input still pass through so calamine keeps owning that diagnosis
- `POST /indexes/:id/reindex` with a `root_path` override no longer makes every
  search return nothing. The override rebuilt the index handle around the same
  indexer, leaving the indexer's own `root_path` on the old value — so the
  absolute `file` on each result was built against the old root while the search
  post-filter (#64/#541) checked it against the new one, dropping 100% of
  matches. Callers saw `results: []` with `stale_index_root: true` on an index
  whose `/status` read `ready` with a full chunk count.
- `GET /indexes/:id/status` and `GET /indexes/:id/chunks` now return a JSON body with their `503`/`404` instead of a bare status code. An MCP caller previously saw `returned 503 Service Unavailable: ` with empty text and could neither tell a cold-parked index from a permanently restore-failed one nor learn how to clear it (#5061).
- The cold-parked `503` from `status`, `chunks`, and `grep` now carries `restore_via: "POST /indexes/{id}/search"`, naming the one endpoint that reloads the index. These three cannot reload it themselves, so without the hint a caller polled a `503` that nothing else would clear while a plain `search` on the same id self-healed (#5061).
- `status`, `chunks`, and `grep` now render the not-resident / restore-failed / unknown verdict through one shared builder, so the three can no longer report the same daemon state three different ways (#5061).
- `POST /indexes/:id/index-file` and `POST /indexes/:id/remove-file` join that contract. Both did a bare hot-registry lookup and returned a bodyless `404` for a cold-parked index, which under the #4715 rule asserts the index exists nowhere. These two are the supported incremental-indexing path for network-mounted roots (#3408), where the OS watcher cannot fire and the caller is the only thing keeping the index current — so a caller told "unknown index" stops pushing and the index silently stops being updated. They now return `503 index_not_resident` with the `restore_via` hint (#5061).
- A failed `index-file` / `remove-file` now returns a JSON body naming the failure and the path instead of a bodyless `500`, so a caller can tell which push did not land (#5061).
- `POST /indexes/:id/search` now renders its residency verdicts through the same builder as every other index-scoped endpoint. It previously hand-rolled them, omitting `retryable` and `index_id` — and it is the endpoint the other bodies' `restore_via` hint points at, so a caller that followed the hint into a restore failure met the one body that did not carry the field it was told to branch on. `index_loading` and `embedder_initializing` gained the same two fields (#5061).
- `POST /indexes/:id/search` with `stage: "semantic"` against an index whose vector lane is unavailable now returns `503 vector_unavailable` instead of `200` carrying BM25 rows. `reason` separates `skipped_by_config` (permanent — the index was built with the vector component disabled, which #5060 made the default for worktree indexes) from `stage_not_ready` (transient — the embed pass has not finished), and `retryable` carries the same split as a boolean. This mirrors the `503 kg_unavailable` contract `get_call_chain` already uses for `skip_kg` indexes (#5068).
- The search response `meta` block gained `vector_unavailable` and `vector_disabled_by_config`, the counterparts to the existing `bm25_lane_degraded` flag. An unpinned hybrid query still succeeds and still degrades to the ready lanes, but the caller can now see that no vector lane contributed without diffing `search_capabilities` (#5068).
- `DELETE /indexes/:id` now clears the index's cold-store records. Deleting a
  cold-parked or restore-failed index left them behind, so `/status`,
  `/chunks`, and `grep` answered 503 forever for an id that no longer existed —
  inverting #5057's rule that 404 means "absent from every store". A
  cold-parked-only index is also removed from `indexes.toml` now, instead of
  being resurrected by the next warm boot.
- The two #4846 warm-boot budget regression tests now assert the NUMBER of tracked-root relocation walks a boot performs instead of how many milliseconds it took, ending a false CI red that fired at ~6% and reproduced crate-scoped at 1-in-20. Widening the ceiling was not available as a fix: a contended post-fix boot measured 416–435 ms (once 833 ms) while the pre-fix cost is 24 walks ≈ 340–400 ms, so any floor that cleared the false reds also cleared the regression the tests exist to catch. A count has no such overlap — post-fix a boot walks the tracked roots once, or not at all with salvage disabled, against 24 times before the fix. Both tests also print `boot`, `one_walk`, and the retired ceiling on a PASSING run (`cargo test -- --nocapture`), so cost erosion in the boot path is visible before it becomes anyone's red gate. (#5084)
- Auto-discovery excludes the configured worktree base, not just a hardcoded `.worktrees`, so session worktrees under a retargeted base are no longer indexed as duplicate content (#5204).
- The MCP `INDEX_NOT_READY` payload gained `next_steps.discover`, pointing at `list_indexes`, and `fallback_scope`, which names the circular-advice trap explicitly. `suggested_fallback: ["grep", "find"]` was previously the only actionable field; an agent read "grep" as trusty-search's own index-backed `grep` tool, which reports the same failure under the same session pin (#5213).
- An unresolvable `index_id` on `search`, the per-lane search tools, and every index-management tool now errors with a message naming `list_indexes` rather than the bare "missing required string field: index_id" (#5213).
- `search_all`'s tool description no longer contradicts its `index_id` parameter description. Both now state the actual three-tier precedence — explicit id, then the session pin (#1373), then cross-project fan-out only in an unpinned session — and the stale "issue #10" reference is gone (#5213).

### Changed

- The write-quarantine module docs no longer list genuine corruption among the
  conditions that trigger it. Corruption is absorbed before `corpus_open_failed`
  can be set: `open_corpus_db_or_recreate` classifies it as recoverable, moves
  the file aside, and returns a fresh empty corpus. Only lock contention and
  transient I/O reach the quarantine, so its population is transient-dominated —
  which the docs now say, along with the recreate-to-empty gap it does not cover.
- The signed-install script prints `trusty-search service install` as the
  restart step instead of a hand-run `launchctl bootout`/`bootstrap` pair
  against a plist path it guessed. Its path resolver had picked
  `com.trusty.trusty-search.plist` as canonical and labelled the live
  `com.trusty.search` a drifted alias — the reverse of the truth (#4868)
- **The embedder UDS socket path moves into a per-uid directory**
  ([#5099](https://github.com/bobmatnyc/trusty-tools/issues/5099)).
  `embedder_supervisor::default_socket_path` resolved to `$TMPDIR`, falling back
  to `/tmp` on headless Linux — world-writable, and unable to be narrowed to
  `0700`. It now resolves under `trusty_common::uds::scratch_socket_dir()`
  (`<$TMPDIR or /tmp>/trusty-<uid>/`), keeping the PID suffix that separates
  concurrent daemons. Affects the `TRUSTY_EMBEDDER=unix:/path` transport only;
  the default auto-spawn path uses stdio and is unchanged.
- The MCP tool section of `README.md` and `CLAUDE.md` is now generated from
  `tool_descriptors()` by `tests/generated_docs.rs`, from one render call that
  feeds both files, so the roster and count can no longer drift or disagree
  between them. The table gains an `Arguments` column derived from each tool's
  JSON Schema. Regenerate with
  `UPDATE_DOCS=1 cargo test -p trusty-search --test generated_docs` (#5205)

## [0.42.3] — 2026-08-05

### Fixed

- **Warm boot paid a full tracked-root relocation walk per dead registry
  entry, starving live indexes for the better part of an hour** (issues
  [#4250](https://github.com/bobmatnyc/trusty-tools/issues/4250),
  [#4846](https://github.com/bobmatnyc/trusty-tools/issues/4846)). Measured on
  the reporting machine's own registry (248 tracked roots, 55 dead entries):
  9.5-10.5s per dead entry, recomputed from scratch even though the walk's
  result is identical for every entry in a boot. Entries are now triaged with
  one stat into separate live/dead vectors; the dead cohort runs after both
  live phases under one global salvage budget, and the tracked-root walk runs
  once for the whole cohort instead of once per entry. A timeout-skipped index
  is no longer permanently parked in the cold store with nothing able to see
  it again — a recovery pass now retries the timeout cohort on a backoff (5
  attempts) while leaving deliberately deferred entries alone. No
  registration is removed and no index data is deleted by a failed or skipped
  probe (#4883).

- **The shutdown flush's own window was unreachable — every real termination
  deadline in the system was shorter than the flush's 30s floor** (issues
  [#4393](https://github.com/bobmatnyc/trusty-tools/issues/4393),
  [#4395](https://github.com/bobmatnyc/trusty-tools/issues/4395)). launchd's
  `ExitTimeOut` default (5s), `trusty-search stop` (5s), and the orphan
  reaper's SIGKILL window (3s) all fired before a flush with real work could
  finish. The plist now emits an explicit `ExitTimeOut` of 60s from a shared
  constant, and a per-index flush deadline can only be minted from the actual
  SIGTERM-to-now budget, so it is structurally incapable of outliving the
  process. Separately, the startup orphan reaper identified victims by
  process name plus `start` in argv — any lock-visibility asymmetry could
  make it SIGKILL a healthy production daemon; it now identifies a candidate
  by the data directory the process itself declares, and a candidate whose
  argv/environment cannot be read is spared rather than assumed guilty
  (#4868).

- **A write-quarantined index (the #4122 corpus-open-failed guard) still
  performed a destructive write on shutdown**
  ([#4226](https://github.com/bobmatnyc/trusty-tools/issues/4226)). The
  quarantine gated the incremental-ingest family only; the snapshot-writer
  family (`save_chunks_to_disk`, `flush_corpus_to_disk`, `save_vector_store`,
  `spawn_incremental_persist`) shared the same `corpus.is_none()` enabling
  condition quarantine guarantees, so a shutdown flush wrote the
  deliberately-empty in-memory corpus over the legacy `chunks.json` recovery
  snapshot — while the refusal diagnostic told the operator the on-disk
  corpus was untouched. All four snapshot writers are now gated on
  `corpus_open_failed` directly, closing the same hole for the HNSW graph
  file (#4866).

- **The test suite could reach and pollute the operator's live index
  registry** ([#4255](https://github.com/bobmatnyc/trusty-tools/issues/4255)).
  `cfg(test)` is set per compilation unit and does not cover a crate's
  `tests/` integration targets or `[[bin]]` unit tests, so
  `persistence::default_data_dir` kept resolving the operator's real data
  directory for them; separately, `trusty_common::search_index`'s mutating
  entry points POST to whatever daemon is discoverable, which under `cargo
  test` is the operator's own, running in a different process no
  compile-time guard could reach. This is how the live registry accumulated
  five stray `.tmpXXXXXX` roots and, over time, reached 396 entries. Both
  paths now gate on a single runtime check that reads the running
  executable's own path (cargo test binaries always live under a `deps/`
  directory); `TRUSTY_ALLOW_PRODUCTION_STATE=1` is the explicit, narrowly
  scoped opt-in for the one test that deliberately drives a real daemon
  (#4864).

## [0.42.2] — 2026-08-04

### Fixed

- The daemon no longer aborts from its disk-size metrics ticker. The shared
  `trusty_common::sys_metrics::dir_size_bytes` walk could raise a non-unwinding
  panic out of a directory-handle destructor, killing the process with no
  graceful shutdown — 40 self-aborts (`SIGABRT`) in one week, roughly every
  7 minutes under load, each relaunching via launchd `KeepAlive` into the same
  full auto-discover sweep that recreated the condition. The walk is now
  panic-safe; see the `trusty-common` entry for the mechanism (#4764)
- `trusty-search` now installs a panic hook at startup that logs the panic
  payload, location, thread, and backtrace through `tracing` before the default
  hook runs. macOS `.ips` crash reports do not carry the panic message, so
  daemon aborts previously reached the operator with the one datum that names
  the cause missing (#4764)
- **Issue #4823 — `service install` no longer discards a deliberate
  `--no-auto-discover`.** `trusty-search service install` regenerated the
  launchd unit from a fixed template, so an operator who disabled the
  auto-discovery scan lost that setting on the next install and could not make
  it durable by any supported means. Three changes:
  - `service install` accepts `--no-auto-discover`, which writes the flag into
    the generated unit's `ProgramArguments`. Re-running `service install`
    **preserves** the setting and says so; re-enabling the scan now requires an
    explicit `service install --auto-discover`, so a capability change is never
    a silent side effect of reinstalling.
  - Operator tunables (`TRUSTY_DEVICE`, `TRUSTY_MEMORY_LIMIT_MB`, and the rest
    of `PERSISTED_ENV_VARS`) that the installed unit already carried now survive
    regeneration instead of being blanked whenever `service install` runs from a
    shell that exports none of them. An exported value still wins.
  - `--no-auto-discover` / `TRUSTY_NO_AUTO_DISCOVER` accepts `1`/`true`/`yes`/
    `on` and `0`/`false`/`no`/`off` (case-insensitive). Previously the env var
    went through clap's strict `FromStr<bool>`, so the `=1` spelling documented
    in the README and the #314 changelog — and already present in many
    `daemon.env` files — was **rejected** and aborted daemon startup:

        error: invalid value '1' for '--no-auto-discover': [possible values: true, false]

    An unrecognised spelling is still an error rather than a silent `false`, so
    a typo fails loudly instead of quietly re-enabling the scan. The suppression
    itself travels as a CLI flag, never as a `TRUSTY_NO_AUTO_DISCOVER` entry in
    the generated plist, so a generated unit can never carry a value the daemon
    would refuse to parse.

### Changed

- The `disk_bytes` health metric is recomputed every 60 s instead of every 10 s.
  Walking a multi-GB, actively-mutating data directory six times less often
  cuts exposure to the reindex/prune race behind #4764 by the same factor, at
  no user-visible cost for an at-a-glance footprint figure (#4764)

## [0.42.1] — 2026-08-04

### Fixed

- `/health` now reports `status: "degraded"` when the embedder permanently
  failed to reach its configured backend — `embedder_bootstrap: "failed"` (the
  graceful Python/MPS bootstrap gave up for this daemon's lifetime) or
  `"fell_back_to_ort"` (the swap-back watchdog abandoned a dead sidecar). Both
  previously sat next to `status: "ok"` forever, so a silent MPS → CPU
  performance regression was invisible to every monitor. `embedder: "ready"` is
  unchanged and still describes the currently-active backend (#4125)
- The graceful Python bootstrap's readiness probe now gets a larger budget on
  each retry instead of the same flat `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS`
  twice. A cold torch import + model load, racing the daemon's own warm-boot,
  could exceed the flat 30 s on both attempts and permanently abandon a healthy
  sidecar (#4125)
- Reindex resume-from-checkpoint (#3979, shipped in 0.42.0): four review findings on the live reindex data path.
  - The checkpoint's config fingerprint concatenated fields without unambiguous framing, so distinct walk configurations could hash identically (`exclude_globs = ["a", "b"]` collided with `["a,b"]`) and a checkpoint could be adopted for a configuration it was not built under. Fields and list elements are now length-prefixed, and paths are hashed as raw `OsStr` bytes rather than a lossy UTF-8 rendering.
  - `CHECKPOINT_SCHEMA_VERSION` bumped 1 → 2 so every checkpoint written by 0.42.0 invalidates on the version gate and falls back to a full reindex — never misread as valid under the new fingerprint.
  - The staging corpus was opened twice (once to validate the checkpoint, once to adopt it). redb locks the file exclusively, so the second open could fail and silently abandon the resume; the probe now hands its open handle to the adoption, so the file is opened exactly once.
  - "A promoted corpus never carries an in-progress checkpoint" was upheld only by the order two statements happened to appear in. Clearing the record and releasing the staging handle are now one operation that yields the token the promotion rename requires, with a fallback clear on the released file when the in-store clear cannot be confirmed.
- The graceful Python bootstrap's per-retry readiness-probe budget is now
  capped at 3x the configured `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS` (90 s at
  the default). It previously scaled by attempt number with no ceiling, so a
  raised `TRUSTY_PY_BOOTSTRAP_RETRIES` grew a single probe's budget without
  limit — attempt 100 would have held one live Python child on one probe for 50
  minutes — and a pathologically large base could panic on `Duration` overflow.
  A capped probe now says so in its timeout log line, so it is distinguishable
  from an uncapped one (#4125)

## [0.42.0] — 2026-08-04

### Added

- An interrupted reindex now resumes from where it stopped instead of redoing
  the entire walk/parse/embed. Every non-`force` reindex stamps a versioned
  checkpoint record into the staging corpus it is building; after a crash the
  next reindex validates that record and adopts the staged corpus, so the
  batches already committed — and the hours of embedding they represent on a
  large index — survive
  ([#3979](https://github.com/bobmatnyc/trusty-tools/issues/3979)).
  - The resume unit is the file, and the skip stays content-verified: an adopted
    file is still re-read and re-hashed against its current bytes before it can
    be skipped, so a file edited, deleted, or created during the interruption is
    handled exactly as on a clean run.
  - Every ambiguous case falls back to a full reindex, never a partial one — an
    unopenable staging corpus, a missing or corrupt record, a schema-version
    bump, a different index id, a moved walk root, a daemon upgrade, a changed
    walk config, or a record past its adoption window. The live corpus is never
    read, written, or deleted by the resume path.
  - New optional knobs: `TRUSTY_REINDEX_RESUME` (set to `0` to restore the
    previous always-rebuild behaviour) and
    `TRUSTY_REINDEX_CHECKPOINT_MAX_AGE_SECS` (default `86400`; `0` disables the
    age gate).
  - `--force` reindexes deliberately neither write nor consume a checkpoint, and
    a resumed run always runs the vector catch-up pass so semantic search is not
    short the chunks it inherited.

### Changed

- **BREAKING (HTTP API): `DELETE /indexes/:id` no longer destroys on-disk data
  by default** ([#4123](https://github.com/bobmatnyc/trusty-tools/issues/4123)).
  The handler hardcoded `delete_data=true`, so every `DELETE` destroyed the
  index's data directory and the HTTP surface offered NO way to merely
  deregister. Registry hygiene was therefore impossible through the API: an
  operator clearing 49 stale entries had to stop the daemon and hand-edit
  `indexes.toml`, because one mis-typed id would have destroyed a real corpus.
  A bare `DELETE` now deregisters only (the same safe path the orphan-reaper
  has always used); destroying data requires an explicit
  `?delete_data=true`. The response gained a `data_deleted` field so callers
  can confirm which semantics ran. An unparseable `delete_data` value is
  rejected with `400` rather than guessed at.

  This also makes three long-standing pieces of documentation true rather than
  false — all of them already promised the preserving behaviour that did not
  exist: the API reference (`crates/trusty-search/CLAUDE.md`, "On-disk redb data
  is preserved"), `trusty-search index remove`'s `--help` ("The on-disk redb /
  HNSW snapshot is preserved — re-registering with the same path reuses it"),
  and the UI's delete confirmation ("On-disk data is preserved.").

  **Action required for callers that relied on `DELETE` reclaiming disk** —
  they will silently stop reclaiming it and leave orphaned data behind. The
  in-tree ones are updated in this change to pass `?delete_data=true`: the
  `delete_index` MCP tool (its descriptor promises "and all its data"),
  `trusty-search cleanup`, trusty-mpm's decommission + orphan-sweep index GC,
  and the benchmark harnesses that require a clean slate. `trusty-search index
  remove` and the UI are deliberately left on the new preserving default,
  because that is what they already told users they did.
- Credential resolution now imports from `trusty_common::credentials` instead of
  `trusty_common::inference::credentials`, which was deprecated in the same
  change (see [#4564](https://github.com/bobmatnyc/trusty-tools/issues/4564)).
  Import-path churn only — no behaviour, precedence, or credential surface
  changes in this crate.

- **BREAKING:** `service::lazy_loader::store`'s public `register_cold_entries` changed its return type from `()` to `Vec<Arc<()>>` (it now hands back the per-entry residency tokens that `mark_loaded_if` needs to detect a reindex that raced a cold restore).
- `trusty-common` requirement raised to `^0.27` (was `^0.26`): 0.27.0 makes
  `ChatEvent` `#[non_exhaustive]`, which a `^0.26` requirement cannot express.
  `service::ui`'s `ChatEvent` match gained a wildcard arm accordingly.

### Fixed

- The generated LaunchAgent plist now sets `KeepAlive` to `true` instead of
  `{ SuccessfulExit: false }`, so launchd restarts the daemon after a **clean**
  (exit 0) shutdown as well as a crash. Previously a plain SIGTERM or orderly
  drain left trusty-search down indefinitely with no automatic recovery and no
  alarm, silently degrading every search-backed consumer
  ([#4113](https://github.com/bobmatnyc/trusty-tools/issues/4113)).
  - Deliberate "stop it and leave it stopped" is now expressed through launchd's
    unload path — `launchctl bootout gui/$(id -u)/com.trusty.trusty-search` or
    `trusty-search service uninstall` — which removes the job and therefore
    outranks any `KeepAlive` setting.
  - `trusty-search stop` now says so: on a host where the LaunchAgent is loaded
    it prints that launchd will restart the daemon shortly and names the
    `bootout` command that keeps it stopped.
  - An already-installed plist keeps the old policy until it is regenerated —
    re-run `trusty-search service install` to pick up the change.
- Test integrity: four test-only defects that let the suite report green
  without proving what it claims.
  - The `#2178` P0 root-hijack data-loss guard
    (`reindex_refuses_untrusted_root_move_and_preserves_corpus`) no longer
    isolates `indexes.toml` with a process-global
    `std::env::set_var("TRUSTY_DATA_DIR", …)` behind `#[serial]`. `#[serial]`
    excludes only other serial tests, so a non-serial sibling could still
    clobber the variable mid-test; `load_index_registry` then found no
    persisted entry, the gate trusted the hijacked root, and the assertion
    flipped `Failed` → `Complete`. Both tests in that file now run alone in a
    child process whose data dir is supplied at spawn time — deterministic
    isolation with the assertions unchanged
    ([#4213](https://github.com/bobmatnyc/trusty-tools/issues/4213)).
  - Unit tests no longer register index entries in the developer's real
    daemon registry. `data_dir()`'s un-overridden fallback resolves to an
    isolated per-process directory in test builds, so a test that forgets to
    set `TRUSTY_DATA_DIR` can no longer write throwaway fixtures pointing at
    `~/.trusty-search-test-roots/…` into the live `indexes.toml` — the debris
    that kept `search_health` reporting `degraded`
    ([#4094](https://github.com/bobmatnyc/trusty-tools/issues/4094)).
  - `test_trim_heap_never_increases_rss_after_bulk_free` no longer asserts an
    invariant that concurrent test execution can break. It sampled
    whole-process RSS either side of `trim_heap()`, so any sibling test
    allocating in that window failed the bound with `malloc_trim` behaving
    perfectly (observed 181 MB → 194 MB on an unrelated PR). Following the
    `#3705` precedent, the bound is now a sanity band plus a calibrated
    concurrency-noise budget, and the raw before/after MB numbers are always
    printed ([#3954](https://github.com/bobmatnyc/trusty-tools/issues/3954)).
  - The `#2847` legacy-path regression tests now force their failure at
    `index_data_dir()`'s own `create_dir_all` (`ENOTDIR`) rather than one
    layer above at `data_dir()`'s, matching the precision of their colocated
    counterpart, which blocks the immediate dispatch target
    ([#3963](https://github.com/bobmatnyc/trusty-tools/issues/3963)).
- **An index whose durable corpus failed to open kept accepting watcher
  writes, permanently destroying the corpus (issue #4122, P0 data loss).**
  When `CorpusStore::open` failed at load time the loader set
  `corpus_open_failed` but left the handle fully live, watcher included, so
  ordinary unrelated file saves rebuilt a fresh PARTIAL corpus over the
  never-opened original — in production `chunk_count` climbed `0 → 68 → 1334`
  and the index came back "healthy" on the next restart holding the wrong
  content. A `corpus_open_failed` index is now **write-quarantined**: every
  incremental write path (`service::watch_loop`, `service::reconcile`, and
  `POST /indexes/{id}/index-file`) is refused at the shared
  `CodeIndexer::index_file` choke point, and the watcher additionally bails
  before it reads and chunks the saved file. Refusals are emitted at ERROR
  (the only level `trusty_common::error_capture` persists to `errors.jsonl` /
  `list_recent_errors` / `tm doctor`), throttled to the 1st and every 100th,
  and counted on `CodeIndexer::refused_incremental_writes`. **Recovery is a
  daemon restart** — only a successful `CorpusStore::open` lifts the
  quarantine and it is attempted solely at load time, so the ERROR text says
  so explicitly and warns that a reindex neither clears the state nor
  persists anything (with no corpus wired it skips staging entirely). The
  clean-restart path (the incident's index, restored at its full
  200,090 chunks) is unaffected. Bulk reindex is deliberately not gated,
  which is safe because a quarantined index holds no `CorpusStore` — an
  invariant now documented and pinned by `debug_assert!`s, since boot
  reconcile auto-fires reindexes with no quarantine check. Reads are
  unchanged; corpus-failed indexes still return empty results (that is issue
  #4087, not fixed here).

- **`POST /indexes` reported every stage `Pending` even when a colocated corpus
  restore succeeded** ([#4110](https://github.com/bobmatnyc/trusty-tools/issues/4110)).
  `create_index_handler` doubles as the "adopt an existing colocated corpus"
  door — `build_indexer_from_entry` synchronously restores the redb corpus, the
  HNSW snapshot and the symbol graph — but the handler then set
  `lexical: pending(), semantic: pending()` unconditionally and threw that
  outcome away. Since `search_capabilities` is derived from `stages`, a fully
  intact index came up advertising no vector lane: semantic search hard-errored
  with "requires Stage 2 (embeddings), which is not yet ready" and `search_all`
  silently degraded to BM25-only, every hit reporting `match_reason="bm25"` —
  indistinguishable from a genuinely dead vector lane. Only a daemon restart
  cleared it, because the warm-boot path already classified correctly from the
  same signals. The registration path now derives stages with
  `derive_warm_boot_stages`, the same pure classifier warm-boot and
  lazy-restore use, over the same signals read the same way, so the two can no
  longer disagree about an identical on-disk state. A genuinely new index still
  reports `created` (lexical `Pending`), not warm-boot's `walking`.

---
- **An index that was never populated was recorded as needing nothing, forever
  — 221 of 222 production indexes served zero results for 44 days while
  `/health` reported fully healthy (issue
  [#4680](https://github.com/bobmatnyc/trusty-tools/issues/4680)).** Boot
  reconcile only ever asked "has the source drifted?", never "does this index
  hold any data at all?". Both of its staleness markers answer "no drift" for
  an empty index: the git path compares a HEAD SHA that restore re-derives from
  live git (so `stored == current` unconditionally — issue
  [#4391](https://github.com/bobmatnyc/trusty-tools/issues/4391)) and counted
  the index `up_to_date`; the mtime path reads `last_indexed_unix`, whose
  writer has no production callers, got `None`, and counted the index
  `skipped_no_data`. Neither branch ever re-drove the walk, on that boot or any
  later one.
  - `reconcile_one_index` now checks, *before* consulting either marker,
    whether an index claims lexical work is underway (`lexical: in_progress`,
    which the warm-boot classifier stamps for every restored empty corpus)
    while no walk has ever been driven for it in this daemon's lifetime. Such
    an index is stuck, not current, and gets a full **non-force** background
    reindex — the incremental hash cache and staged-corpus carryover both
    apply, so recovery re-walks and re-adds and never clears or rebuilds a
    corpus from scratch.
  - The retry is bounded to at most one walk per index per daemon lifetime (it
    keys off `last_walk_started_at`), so a walk that legitimately finds zero
    indexable files — everything gitignored or filtered out — is never
    re-driven in a loop. "Walk found nothing" and "walk never completed" are
    now distinguishable rather than both presenting as `chunk_count: 0`.
  - New `boot_reconcile.stuck_retried` counter on `GET /health` reports how
    many indexes were recovered this way, instead of the recovery hiding inside
    `up_to_date` / `skipped_no_data`.
- **`GET /health` reported `status: "ok"` while indexes were stuck at zero
  chunks (issue [#4680](https://github.com/bobmatnyc/trusty-tools/issues/4680)).**
  Every existing signal was structurally blind to this: `indexes` and
  `warmboot_summary.indexes_loaded` count registered index *slots*, not
  populated ones, and `indexes_corpus_failed` keys off `stages.any_failed()` —
  which a stuck index never trips, because it reports no failed lane at all,
  only an indefinite, false `"walking"`. A new `indexes_stuck_empty` field
  counts registered indexes whose lexical stage claims a walk is underway that
  has never been driven, and a non-zero count forces the top-level `status` to
  `"degraded"` so existing `status != "ok"` monitors catch it. The count is
  derived from the same predicate boot reconcile uses to decide what to
  recover, so the reported number and the recovery can never disagree.
- **Two more index-registration paths had no `root_path` collision guard —
  fourth occurrence of the #2305/#2336 `DatabaseAlreadyOpen` class (issue
  #3993).** An audit prompted by #3929 found `find_root_path_collision`
  (issue #2336) unreached from two call sites that can reproduce the same
  hazard: two index ids claiming one physical `<root>/.trusty-search/index.redb`
  corpus. **Gap E:** `POST /indexes/:id/reindex` with a `root_path` override
  (`reindex_handlers.rs`) registered the new root with no collision check at
  all — now rejected with `409 Conflict` naming the existing owner, same as
  `create_index`/`relocate_index`. **Gap F:** `find_root_path_collision` scanned
  only LIVE handles, so a cold (unloaded) index entry parked in
  `state.cold_store` was invisible to it; a colliding cold entry's later
  on-demand restore (`restore_index_on_demand`, `lazy_restore.rs`) opened the
  same redb with no guard at all, a third source of the hazard.

  **Adversarial re-review (first round BLOCK) found the Gap F fix incomplete:**
  checking only live handles from `restore_index_on_demand` closes the crash
  from the cold entry's OWN restore, but the write side
  (`create_index_handler`, `relocate_index_handler`, and Gap E's reindex
  override) still never consulted `state.cold_store` — so a brand-new
  registration could silently claim a pre-existing cold entry's root_path
  with **no race required at all**, and the resulting live collision would
  later mark the *pre-existing, legitimate* cold entry failed instead of
  rejecting the interloper — inverting first-claimant-wins. Fixed for real
  this round: `find_root_path_collision` now takes both `handles` (live) and
  `cold_entries` (`state.cold_store.snapshot()`), and all three write-side
  call sites pass both — still one shared primitive, no fourth (or fifth)
  collision mechanism. `restore_index_on_demand` also gained a
  `corpus_open_failed` ground-truth backstop mirroring
  `create_index_handler`/`relocate_index_handler`, closing the residual
  genuine race (two different cold entries sharing one root_path only through
  pre-existing on-disk corruption, restored concurrently) that the best-effort
  guard alone cannot. A colliding cold entry — live or cold on the losing
  side — is marked permanently failed (existing #1106 semantics) instead of
  silently registered broken. Not gated on #1681 or #2611 (neither addresses
  collision safety).

  **Adversarial re-review (third round WARN) found the round-2 fix itself
  introduced a HIGH-severity availability regression:** `create_index_handler`
  never cleared a stale `state.cold_store` record for the id being
  (re)created. Repro: park cold `foo` → `root_old`; `create_index(foo,
  root_new)` succeeds and `foo` goes live at `root_new`, but the cold store
  still claims `root_old` for `foo` forever — nothing ever triggers cleanup,
  since `foo` now always resolves via the live registry path. A later,
  wholly unrelated, legitimate `create_index(bar, root_old)` was then falsely
  rejected with `409` even though nothing live or cold genuinely depended on
  `root_old` any more. Fixed by reaping any cold-store record for the exact
  id just (re)registered — `ColdIndexStore::mark_loaded`, keyed strictly by
  `IndexId`, so it can only ever clear the record for that one id, never a
  record that merely happens to share a root_path with someone else (the
  existing collision guard still protects every other id's legitimate
  claim). `relocate_index_handler` and the reindex `root_path` override gained
  the identical reap call for consistency and to self-heal any pre-existing
  residue, though neither can itself *create* the hole — both require the id
  to already be live to reach the write, so under correct operation a stale
  cold record for that same id cannot coexist with it. The reindex override's
  narrower, pre-existing TOCTOU window (two concurrent overrides racing onto
  one still-unclaimed root, the same accepted-race shape as #2519) is left as
  a follow-up rather than fixed here — reindex has no synchronous fresh-corpus
  open to hang a `corpus_open_failed` ground-truth backstop on the way
  create/relocate do, so closing it properly needs a registration-wide
  mutex/lock, a materially larger change than this collision-guard fix.

  **Adversarial re-review (fourth round WARN) found the round-3
  `ColdIndexStore::mark_loaded` reap was itself an uncoordinated SECOND
  writer of `cold_store.entries`, racing the opt-in
  `TRUSTY_MAX_RESIDENT_INDEXES` residency-sweep's `cold_park_index`
  (`lazy_loader::residency`) — both mutate the same map with no `.await`
  between their two `DashMap` ops, so a relocate (or reindex-override) racing
  a residency-park of the SAME id could leave it in NEITHER the live
  registry NOR the cold store (unreachable until an operator manually
  re-registers it).** Fixed by having `cold_park_index` snapshot the handle
  it intends to park (`registry.get(id)`) *before* inserting the cold entry,
  then comparing that snapshot against whatever `remove_and_get` actually
  removes via `Arc::ptr_eq`. On a match (the common case), parking proceeds
  as before. On a mismatch — a concurrent write swapped in a different
  handle in the interim — the swapped-in handle is handed straight back via
  a new identity-preserving `IndexRegistry::restore` (no new `Arc`, so no
  other holder's `Arc::ptr_eq` breaks) and the park's own cold-store
  insertion is undone, so the id is never left in neither store. Only the
  feature's default-off, sub-microsecond window is affected; the fix is
  proven against a deterministic (synchronization-based, not timing-based)
  reproduction of the exact race.

  **Adversarial re-review (fifth round BLOCK) found the round-4 fix itself
  incomplete: `ColdIndexStore::mark_loaded` — the reap called by
  `create_index_handler` / `relocate_index_handler` / `reindex_handler`'s
  override, and internally by `cold_park_index_inner`'s own rollback path —
  remained an unconditional `entries.remove(id)` with no identity/generation
  check analogous to the `Arc::ptr_eq` guard round 4 added on the registry
  side.** Of the 10 possible interleavings between `cold_park_index_inner`'s
  three sequential steps and a concurrent handler's register+reap pair, round
  4 correctly closed 6 (5 where the registry-side `Arc::ptr_eq` mismatch
  triggers a rollback, plus 1 already-safe ordering) but left 2 of the
  remaining 4 — where the handler's `register` lands entirely before the
  park's `expected` snapshot, so the registry-side identity check trivially
  matches — still able to orphan the index: the handler's later unconditional
  `mark_loaded` reaps whatever is CURRENTLY parked under `id`, which by then
  is the park's own freshly-and-legitimately-inserted cold entry, not the
  stale leftover it believes it's cleaning up. Reproduced by execution
  (`cold_park_index_handler_naive_reap_before_park_orphans_index`): `parked =
  true, hot = false, is_cold = false` — reachable in neither store. Fixed by
  giving `ColdIndexStore` the identical identity discipline
  `IndexRegistry::restore` already applies: every cold-store insertion
  (`register_cold_entries`) is now stamped with a fresh, `Arc::ptr_eq`-
  comparable identity token (`ColdEntry.token`); `entry_token(id)` lets a
  caller snapshot "the entry I observed" immediately before its own write;
  and the new `mark_loaded_if(id, expected_token)` — the guarded counterpart
  to `mark_loaded` — only removes the entry when the CURRENT token still
  matches what was snapshotted (or both are `None`), leaving a mismatched
  reap as a safe no-op instead of deleting an entry it doesn't recognize. All
  three handler call sites and `cold_park_index_inner`'s own rollback now
  snapshot-then-guard via this pattern instead of calling `mark_loaded`
  unconditionally; `mark_loaded` itself is unchanged and remains correct for
  `get_or_load_index`'s call site, which is already serialized by the
  per-index `loading_gate` mutex and `cold_park_index`'s in-flight guard.
  `cold_park_index_handler_reap_guarded_before_park_never_orphans` proves the
  fixed counterpart of the same interleaving no longer orphans the id (it
  degrades to the pre-existing, disclosed "stale but present" residual
  instead).

- **Test-side remediation for `create_index`/`relocate_index` tests spuriously
  denied by the sensitive-path denylist (issue #3955).** `SENSITIVE_PATH_PREFIXES`
  denies `/tmp/`, `/private/tmp`, and `/var/folders` — which on macOS is where
  `std::env::temp_dir()` resolves by default, and on Linux CI it's `/tmp`
  outright. A dozen-plus `create_index_*`/`relocate_index_*` tests allocated
  their index roots via `tempfile::tempdir()`, so they intermittently got
  HTTP 400 from the very denylist they weren't testing. The denylist itself is
  correct and unchanged; the fix is a new shared test helper,
  `service::server::test_support::allowlisted_index_root`, that roots test
  index directories under `$HOME/.trusty-search-test-roots` — safe regardless
  of `$TMPDIR` or where the checkout itself lives (unlike the ad hoc
  `target/`-relative workaround some of these tests already had, which still
  fails if the checkout is placed under a denylisted prefix). RAII `TempDir`
  cleanup plus a best-effort 24h staleness sweep keep `$HOME` tidy.
- **Staged-write-then-swap for the periodic HNSW incremental persister closes
  a crash-safety hole independent of shutdown (issue #3970).**
  `spawn_incremental_persist` used to checkpoint the in-memory HNSW graph
  straight to the LIVE snapshot every `HNSW_SNAPSHOT_BATCH_INTERVAL` batches
  during EVERY reindex. Reindex progress is monotonic, so any reasonably
  large reindex crossed `UsearchStore::save`'s shrink guard threshold as
  ordinary healthy progress — from that checkpoint on, the complete
  pre-reindex snapshot was already overwritten by a partial, still-growing
  one, and an ungraceful termination (SIGKILL, OOM-kill, process abort, power
  loss) at any later point permanently stranded the index. This was the same
  vulnerability class as #1717 but reached through a different, far more
  frequently exercised path, and was NOT fixed by PR #3968 (which closes only
  the graceful-shutdown flush path). The periodic persister now redirects
  every checkpoint during a reindex to a staging path
  (`service::reindex::hnsw_swap`, mirroring the redb corpus's existing
  atomic staged-swap, #603/#839) and publishes to the live path in one
  atomic rename only when the reindex reaches a terminal `Ready` outcome;
  any other outcome (failure, memory-abort) discards the staged snapshot and
  leaves the live one untouched. Incremental crash-safety checkpointing
  during the reindex is fully preserved — the periodic persister is never
  skipped, only its destination changes, deliberately avoiding a
  skip-while-`Running` gate (which would have traded this hole for the loss
  of ALL in-reindex progress instead of just the tail).
  Round-2 adversarial review found and fixed two further issues in the swap
  itself: (1) the staging→live swap is two renames, not one — the sidecar is
  now renamed BEFORE the binary so an interruption between them can only
  leave a live pairing whose `next_key` sits ahead of (never behind) actual
  usage, which cannot collide on a subsequent write, and `UsearchStore::load_from`
  now additionally refuses to load a binary reporting MORE vectors than its
  paired sidecar describes, as defense-in-depth against a torn pairing from
  any source; (2) `CodeIndexer::end_reindex_staging` is no longer called
  before the swap (or abort cleanup) fully resolves — both now wait for any
  still-running periodic-persist task to quiesce first
  (`CodeIndexer::wait_for_incremental_persist_drain`), closing a race where a
  detached task that outlived the reindex's batch loop could otherwise
  observe the flag clear early and write partial state straight to the live
  path.
  **Scope correction:** what this fix buys is (a) bounded memory, by
  flushing vectors out of RAM during a long reindex, and (b) a safe,
  complete crash-recovery baseline — the live snapshot always reflects the
  last complete pre-reindex state, never a partial one. It does NOT enable
  resuming an interrupted reindex from its partial progress; after any
  crash mid-reindex, the next reindex attempt redoes the entire
  walk/parse/embed from scratch. That pre-existing gap is NOT #3969 (which
  is the different problem of a reindex never automatically restarting at
  all for non-HEAD-driven runs) — it is tracked separately as **issue
  #3979**.
- **Shutdown no longer publishes a partial in-flight reindex over a complete
  on-disk HNSW snapshot, closing the residual data-loss race the #1711 guard
  left open (issue #1717).** The #1711 guard (PR #1716) only catches an
  in-memory index with exactly 0 vectors; a background reindex that is only
  partially complete when SIGTERM lands (e.g. 5,000 of 312,000 vectors
  upserted into a freshly promoted, not-yet-restored store) is non-zero, so
  that guard did not fire — the shutdown flush silently overwrote a complete
  on-disk HNSW snapshot with the partial one. Two changes close this:
  1. `flush_one_index_on_shutdown` now checks `SearchAppState::reindex_progress`
     and skips the flush entirely — exactly, at any completion percentage —
     whenever a reindex for that index is still `ReindexStatus::Running`.
     This is the fix that actually closes the reported race, but it is
     scoped to the GRACEFUL shutdown flush path specifically (mirroring the
     identical guard the residency-park sweep already used for the same
     reason) — it does not run at all on an ungraceful termination
     (SIGKILL/OOM-kill/process abort/power loss).
  2. `UsearchStore::save()` additionally refuses a save whose in-memory vector
     count falls below half of what tracked `remove()` calls since the last
     save can explain, relative to the on-disk sidecar's count. This is
     defense-in-depth for callers with no reindex-progress signal available.
     Deliberate deletions (single-file removal, prune passes, bulk corpus
     reduction) are tracked via a per-store `removed_since_save` counter,
     incremented only when a vector is actually dropped from the HNSW graph,
     and are therefore never blocked no matter how large the reduction.

  Two known residual gaps, tracked separately, not fixed in this change:
  - **Issue #3970**: the periodic incremental HNSW persister
    (`spawn_incremental_persist`, called every 16 batches during EVERY
    reindex, independent of shutdown entirely) is guarded only by the ratio
    guard above — and that guard provides essentially NO protection there,
    on any reindex large enough to matter, because ordinary healthy progress
    is guaranteed to cross its 50% threshold before finishing. Once it does,
    the complete pre-reindex on-disk snapshot has already been overwritten
    by a partial, still-growing one; an ungraceful crash at any later point
    permanently strands the index at whatever fraction was last
    checkpointed. The recommended fix is a staged-write-then-swap for the
    HNSW snapshot, mirroring what the redb corpus already has via
    #603/#839 — explicitly NOT a skip-while-`Running` gate on the periodic
    save, which would defeat incremental persistence's entire purpose.
  - **Issue #3969**: a reindex triggered by something OTHER than a HEAD
    change (e.g. `--force` on an unchanged HEAD, or an embedding-model
    upgrade) that is interrupted before completion is not automatically
    retried on the next boot — `indexed_head_sha` is only re-stamped on
    successful completion, and boot-time reconcile only retries when the
    stored SHA is stale relative to HEAD. The index is left at its
    pre-reindex state (not corrupted, not silently smaller — just not
    caught up) until an operator triggers another reindex.
- **A legacy/colocated index whose storage path could not be resolved at
  warm-boot no longer silently restores as a healthy 0-chunk store (issue
  #2847).** `build_indexer_from_entry` / `build_store_for_entry` previously
  only logged a WARN when `corpus_redb_path_for_entry` / `hnsw_path_for_entry`
  failed (e.g. a colocated `.trusty-search` shadow path that could not be
  created — missing/broken symlink, permission denied) and otherwise
  proceeded as if the index had simply never been populated —
  `corpus_open_failed` stayed `false` and `hnsw_load_failed` stayed `false`,
  so the daemon reported the index as healthy while it served zero results.
  Both resolution failures now flag `corpus_open_failed` / `hnsw_load_failed`
  so the existing warm-boot stage classifier reports the index as degraded
  instead — a genuinely empty, never-indexed index is unaffected and still
  reports as pending, not failed.
- **Warm-boot's colocated-root discovery scan now honors `--no-auto-discover`
  / `TRUSTY_NO_AUTO_DISCOVER` (issue #3929).** Previously the flag only gated
  the unrelated `auto_discover_and_index()` git-repo scan; `restore_indexes`
  called `collect_colocated_entries` unconditionally on every boot, so a
  restart with the flag set still walked every tracked root in `roots.toml`
  and re-registered already-tracked indexes under a second, differently
  derived id — both pointing at the same `<root>/.trusty-search/index.redb`.
  redb is single-open, so the second registration failed with
  `DatabaseAlreadyOpen` (188/222 indexes on the reporter's production box).
  The scan is now gated by a new `collect_colocated_for_warmboot` helper in
  `commands/start/restore.rs`.
- **Hardened the warm-boot corpus dedup guard with file-identity (device,
  inode) matching, on top of the existing root-path canonicalization (issue
  #3929).** Two colocated entries whose `root_path` strings do not
  canonicalize to the same value (e.g. two different mount-point aliases of
  one backing NFS/EFS export) but whose resolved `index.redb` is the same
  physical file are now still collapsed to one survivor — closing a gap in
  `corpus_dedup_key` (`service/warm_boot/mod.rs`) where "same `colocated`
  corpus" was determined purely by root-path string equality.
- **`GET /health`'s top-level `status` now reflects the FULL
  `warm_boot_degraded` signal, not just corpus-open failure (issue #3706).**
  `overall_status` previously downgraded to `"degraded"` only when
  `indexes_corpus_failed > 0` or a watcher was network-degraded, ignoring
  the other three conditions `warmboot_summary.warm_boot_degraded` itself
  aggregates (per its own doc comment in `state.rs`): a TCC/FDA denial, a
  scan timeout, and mass index loss (loaded < 80% of the prior-known
  count). A daemon that was genuinely warm-boot-degraded purely from one of
  those three still reported `status: "ok"` on `/health` — exactly the
  silent-degradation gap `warm_boot_degraded` exists to close, and the
  reason trusty-review's `is_serving()` (#3693/#3704) never got a chance to
  catch it, since it only consults `warm_boot_degraded` once `status`
  itself already reads `"degraded"`. `overall_status` now checks
  `warmboot_summary.warm_boot_degraded` directly (a strict superset of the
  old `indexes_corpus_failed > 0` check, since that count is already
  folded into `warm_boot_degraded`), so all four conditions now flip the
  top-level status.
- Corpus-open failures are now classified rather than collapsed into one string.
  A transient open timeout or lock contention no longer reports "incompatible or
  corrupted format" and no longer prescribes `trusty-search index <path> --force`
  — wording that had already cost one healthy 200k-chunk index to a destructive
  rebuild. Transient states say the on-disk corpus is presumed intact and
  explicitly forbid a reindex; only a redb-reported format incompatibility or
  corruption keeps the rebuild instruction. `GET /indexes/:id/status` gains a
  `corpus_open_failure` object (`kind`, `transient`, `reason`) and reports
  `chunk_count: null` instead of a partial-looking in-memory count while the
  corpus is unopened (see
  [#4333](https://github.com/bobmatnyc/trusty-tools/issues/4333)).
- An index whose durable corpus failed to open no longer answers searches with
  `HTTP 200` and an empty result set — a total per-index outage that was
  indistinguishable from "no matches". `POST /indexes/:id/search` now returns
  `503 index_corpus_unavailable` carrying the failure classification, and
  `POST /search` excludes such indexes from the fan-out and reports them in a new
  `corpus_failed_indexes_skipped` field. An index whose eager warm-boot restore
  **times out** is now parked in the cold store — recoverable by lazy load on the
  next query — instead of being dropped from both the registry and the cold store
  for the rest of the boot. A restore that **panics** is deliberately not parked:
  it is broken rather than slow, so it keeps failing loudly instead of being
  reported as lazy/recoverable, and panics are now counted separately from
  timeouts in the warm-boot summary (see
  [#4087](https://github.com/bobmatnyc/trusty-tools/issues/4087)).
- The orphan reaper no longer defers indefinitely on ambiguous relocation
  candidates. The first ambiguous observation is stamped and logged at ERROR (so
  it reaches `errors.jsonl` / `tm doctor` rather than only the log file), and
  after a grace period — 7 days by default, tunable via
  `TRUSTY_AMBIGUOUS_ROOT_GRACE_SECS`, disabled with `0` — the stale *registration*
  is removed with a logged warning. On-disk index data is never deleted, so the
  entry stays recoverable with `trusty-search index <path>` (see
  [#4095](https://github.com/bobmatnyc/trusty-tools/issues/4095)).
- An index whose vector layer warm-booted empty is no longer left permanently
  broken while still self-reporting `ready`. Two defects combined: the vector
  layer never recovered, and the status surface never admitted it
  ([#4707](https://github.com/bobmatnyc/trusty-tools/issues/4707)).
  - **Recovery.** When warm-boot's `UsearchStore::load_from` discards a snapshot
    (the `#2922` size floor, a corrupt sidecar, the `#3970` torn-pairing guard)
    the store falls back to a fresh empty one. Every later save of that empty
    store was then correctly refused by the `#1711` data-loss guard — and
    nothing further happened, so the index served zero vectors forever with an
    intact snapshot sitting on disk. After refusing the write, `save()` now
    adopts that on-disk snapshot, so the vector lane recovers without a reindex.
    The `#1711` guard is unchanged and nothing is ever written on that path;
    adoption only moves in-memory state towards what is already durable, and
    reuses `load_from`, so a truncated or torn snapshot is rejected by exactly
    the code that rejects it at warm-boot. The `#1717` shrink refusal
    deliberately does not recover this way — a partial in-memory index may hold
    vectors disk does not.
  - **Honest health.** The semantic stage is no longer published as `ready`
    when the live vector store holds zero vectors, a corpus exists, and an
    embedder is wired. An all-hash-skipped incremental reindex legitimately
    embeds nothing (`#868`), and both the fast pass and the deferred-embed pass
    marked `ready` on that basis without ever consulting the store they were
    vouching for. The stage now reports `failed` with an actionable reason, so
    `search_capabilities` stops advertising `vector` and the search handler
    keeps down-shifting queries to the working lexical lane instead of routing
    them through a query-embed step whose failure surfaced as
    `500 internal search error` on every query.

### Security

- boot reconcile no longer indexes gitignored files when a git probe fails (closes [#4733](https://github.com/bobmatnyc/trusty-tools/issues/4733))
  - `head_sha()` returns `None` for a repo git merely declined to read — a stale worktree gitlink, `detected dubious ownership`, an unreadable `.git` — and reconcile dropped into the mtime catch-up walk meant for genuinely non-git roots. That walk honours `SKIP_DIRS` but not `.gitignore`, so previously-excluded files entered the corpus and became retrievable through the `search` and `grep` MCP tools
  - a new three-state `core::git::probe_work_tree` gates it: the mtime path now requires a CORROBORATED "no repository here". A work tree that has commits but was never stamped gets a full background reindex instead — safe regardless of git's health, because the reindex walk drives the `ignore` crate with `require_git(false)` and so applies `.gitignore` even when git cannot read the repository
  - a work tree with NO usable HEAD (an unborn `git init`, or a repo git declined to read) is left untouched and counted under a new `skipped_unresolvable_git` field on `GET /health`'s reconcile summary. A reindex there could not converge — `finish_reindex` re-stamps `indexed_head_sha` from the same `head_sha` that returned `None`, so it would re-walk the whole tree on every boot forever. Reporting it distinctly keeps a security refusal from reading as ordinary emptiness
  - the exit code is not a classifier (git exits 128 for every fatal, and a bare repo exits 0 printing `false`), so the probe matches only the parenthesised `not a git repository (or any of the parent directories)` stderr and corroborates it against an ancestor `.git` witness on a canonicalised path

---
## [0.39.1] — 2026-07-26

### Fixed

- **Interactive search queries now preempt background catch-up embeds at
  wave granularity via the previously-dormant `EmbedPool` priority lanes
  (issue #3748 slice B PR 1).** The two-lane `EmbedPool` (Interactive/
  Background, biased select, built for issue #41) was constructed and
  installed at boot but had zero callers — both the query path
  (`core::indexer::search::lanes::{embed_text, embed_query}`) and the
  catch-up path (`core::indexer::ingest::embed::embed_chunks_in_batches`)
  called the raw shared embedder directly, so a large catch-up pass could
  still starve interactive `/search` for its full duration. `CodeIndexer`
  now carries an optional `Arc<EmbedPool>` (wired at every production
  construction site — `restore_one_index`, `restore_index_on_demand`,
  `create_index_handler`, and the relocate handler — once the daemon's pool
  finishes warming up); queries route through the Interactive lane and
  catch-up sub-batches route through the Background lane, one pool request
  per wave, so a queued interactive request now waits at most one in-flight
  wave rather than the whole reindex. No pool installed (tests, CLI paths)
  falls back to the pre-#3748 direct-embedder call unchanged. Second
  dedicated catch-up sidecar (PR 2) deferred pending measurement.
  **Code-critic review round (PR #3784) fixed 4 issues before merge:**
  (1) *boot-race self-heal* — `install_embedder` unblocks request handlers
  strictly BEFORE `install_embed_pool` completes, so an index constructed in
  that window used to stay poolless for the daemon's lifetime; `CodeIndexer`
  now registers the daemon's own pool slot (`set_embed_pool_source`, an
  `Arc<RwLock<..>>` clone of `SearchAppState::embed_pool`) rather than a
  one-time snapshot, and `resolve_embed_pool` lazily re-checks + self-heals
  a lock-free `ArcSwapOption` cache on the next embed call once the pool
  comes online; (2) *observability* — `set_embed_pool`/`set_embed_pool_source`
  now `warn!` when a daemon path installs an empty pool, self-heals log at
  `info!`, and `GET /health` gained `indexes_embed_pool_missing` (same
  registry-scan pattern as `indexes_kg_disabled`); (3) *inflight collapse* —
  `EmbedPool::with_autotune` now floors its worker count at
  `resolve_embed_inflight()` so a ≤16 GB host (autotune=1 worker) doesn't
  silently serialize the `TRUSTY_EMBED_INFLIGHT` (default 2) concurrent
  sub-batches issue #753's ANE-idle fix relies on; (4) the priority-ordering
  regression test now uses a deterministic channel-send rendezvous instead of
  fixed sleeps and loops 20x to reliably catch a dropped `biased;`.
- **Deferred-embed catch-up queue is now size-ordered; `warm_boot_degraded`
  recomputes instead of staying sticky until restart (issue #3748 slice A).**
  The warm-boot deferred-embed (C2) catch-up queue was strictly serial and
  size-blind: one oversized repo (e.g. 94k chunks) that finished its fast
  pass before smaller repos would head-of-line-block every other index's
  semantic readiness for hours, and the boot-time `warm_boot_degraded` flag
  never re-evaluated once catch-up finished. `service::reindex::defer_embed_queue`
  (new module) now dispatches catch-up jobs ascending by the PENDING
  (un-embedded) chunk delta — not total corpus size, so an incremental
  reindex with one changed chunk in a 94k-chunk repo sorts by its real,
  near-instant embed cost — with FIFO tiebreak for equal sizes. An
  anti-starvation gate prevents a large job from being starved indefinitely
  by a steady trickle of newer, smaller arrivals, WITHOUT reverting an
  entire same-burst arrival (the warm-boot shape this fix targets — dozens
  of repos enqueuing within milliseconds of each other) back to raw arrival
  order just because the burst takes a while to fully drain by size: only a
  job that arrives a full `MAX_WAIT` (5 minutes) LATER than the oldest
  still-pending job counts as a genuinely later wave and can force a
  promotion. `GET /health`'s `warmboot_summary.warm_boot_degraded` now
  recomputes when the catch-up queue fully drains, folding in a live scan
  for any index with a `Failed` stage (so a genuinely failed embed pass
  still counts as degraded) instead of remaining frozen at its boot-time
  value forever. No embedder-concurrency or worker-pool changes (tracked
  separately as slice B).
- **`doctor_data_dir_returns_non_empty_path` deflaked at the source (issue
  #3697).** An audit confirmed every `TRUSTY_DATA_DIR` mutation site in the
  `--bin trusty-search` test binary already carried the crate's `#[serial]`
  convention (from #3673/#3686), so the flake persisted for a different
  reason: the test itself still read/wrote the shared process env var.
  Split `doctor_data_dir()` into a pure, parameter-injectable
  `doctor_data_dir_from(Option<String>)` core (mirrors the
  `SearchAppState::with_registry_path` fix for the same flake class, issue
  #2717) and pointed the test at it directly — it no longer touches process
  env at all, so it can't race any sibling test regardless of tagging.
- **`commands::start::embedder_fallback::tests::fallback_logs_build_failure_exactly_once`
  deflaked (issue #3689).** This test counts `tracing` events via a
  thread-local subscriber (`tracing::subscriber::with_default`); `tracing`'s
  per-callsite interest cache is process-global, not per-thread, so a
  concurrently-scheduled sibling test hitting the same `tracing::error!` call
  sites with no subscriber installed could leave a call site cached as
  "never interested," silently dropping an event this test expects to count.
  All 7 tests in the module share those call sites and are now `#[serial]`,
  matching the crate's existing isolation convention (#3629/#3673/#3608).
- **`core::memguard_enforce::tests::test_anon_rss_for_self_pid_on_linux` deflaked
  (issue #3762, recurrence of #3716's flake class).** The test compared two
  genuinely independent, non-atomic `/proc` reads taken microseconds apart
  (`anon_rss_mb_for_pid` parses `/proc/<pid>/status` directly;
  `current_rss_mb_for_pid` re-reads via `sysinfo`), so concurrent
  `cargo test --workspace` allocation churn could transiently make the anon
  sample larger than the already-stale total sample (observed in CI: "anon RSS
  (185 MB) must never exceed total RSS (116 MB)", passed on rerun). Mirrors
  #3716's fix: replaced the strict `anon <= total` bound with a one-directional
  structural check plus a generous sampling-skew headroom, rather than
  tightening/loosening an exact-equality bound.
- **Panic on non-char-boundary truncation of free-form text in 4 sites
  (issue #3685).** The `search` / `search_lexical` / `search_semantic` /
  `search_kg` / `search_all` MCP tool handlers and the HTTP `search` endpoint
  logged the query text truncated with a raw byte-index slice
  (`&query_text[..query_text.len().min(80)]`), which panics with "byte index
  is not a char boundary" whenever byte 80 lands mid-way through a
  multi-byte UTF-8 character (e.g. an emoji or CJK query), crashing the
  request instead of just logging it. `commands::index_status::truncate_reason`
  had the same bug (`&msg[..79]` on free-form, non-ASCII-guaranteed
  `JoinError`/embedder failure-reason text). Replaced all four sites with a
  new `trusty_search::truncate_at_char_boundary` helper that backs off to the
  nearest valid char boundary (mirroring the existing backward-scan pattern
  in `core::extract::extract_text`'s byte-cap truncation), plus regression
  tests covering an emoji split and a CJK split at the query-log 80-byte
  boundary and a separate emoji split at `truncate_reason`'s 79-byte
  boundary.
- **`core::memguard_enforce::tests::enforcement_rss_mb_for_pid_matches_chosen_measure`
  deflaked for good (issue #3716).** Three successive rounds of calibrating a
  "two live RSS samples of the same measure agree" tolerance on this test
  (10 MB, then 60% relative) all failed under `cargo test --workspace` CI
  churn — the 60% bound was itself exceeded twice on an unrelated release PR.
  The assertion is restructured to noise-immune single-sample checks (both
  measures resolve to `Some` and land in a sane band) plus a genuinely
  structural, Linux-only anon-subset-of-total check with generous headroom,
  instead of comparing two independently re-sampled live readings. Dispatch
  correctness stays pinned by the existing behavioral tests
  `run_memory_pressure_tick_respects_total_override_env` (cross-platform) and
  `run_memory_pressure_tick_gate_uses_anon_not_total_rss_on_linux`
  (Linux-only, since anon and total are defined to be equal off-Linux).

---
## [0.39.0] — 2026-07-23

### Changed

- **Cost-scaled idle-eviction threshold + oldest-idle-first sweep ordering
  (issue #3683 slice 2).** The idle-chunk/BM25/entity-eviction window is
  raised from a flat 60s (issue #2166) to a 300s floor, now scaled per-index
  by that index's own measured (or, before its first rehydrate, on-disk
  chunk-count-estimated) rehydrate cost — an expensive-to-rehydrate index
  (the i-0076 production incident's 315K-chunk / 27-40s-scan corpus) earns
  proportionally more idle time before eviction than a cheap one, directly
  addressing the #3683 RCA's thrash-eviction root cause. The idle sweep
  itself now processes indexes oldest-idle-first rather than the registry's
  arbitrary iteration order. New env override `TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS`
  (default 1000ms per extra base-window multiple; `0` disables cost-scaling).
  `TRUSTY_CHUNKS_IDLE_EVICT_SECS` continues to set the base window.
- **Budgeted, oldest-idle-first, recency-exempt memory-pressure sweep (issue
  #3683 slice 2 — critic-review follow-up).** The pressure sweep
  (`TRUSTY_MEMORY_ENFORCE_SECS` / `TRUSTY_MEMORY_HIGH_WATER_PCT`) no longer
  unconditionally clears every registered index the instant RSS crosses the
  high-water mark. It now: (1) processes indexes oldest-idle-first (here the
  ordering is load-bearing, unlike the idle-eviction ticker's cosmetic use of
  the same sort); (2) stops once it has (estimatedly) freed enough to reach
  the high-water mark, instead of sweeping the whole fleet; (3) exempts
  recently-queried (hot) indexes from the first pass — new env
  `TRUSTY_MEMORY_PRESSURE_EXEMPT_IDLE_SECS` (default 30s; `0` disables the
  exemption) — falling through to a "desperation" second pass that clears
  hot indexes too if the exemption-respecting pass can't reach the target
  (avoiding an OOM kill outweighs a hot index's warm cache). The sweep's
  stop-early budget reports whether it actually visited every candidate
  (`Exhausted`) or stopped on its (uncalibrated) freed-bytes estimate while
  candidates remained (`EarlyStop`); `run_memory_pressure_tick` only trusts
  the post-sweep RSS as the next hysteresis baseline on `Exhausted` — an
  `EarlyStop` resets the baseline instead, so a steady-state RSS plateau
  never wedges the sweep from re-attempting the untouched indexes (round-2
  critic-review follow-up).
- **Anonymous-RSS memory-pressure enforcement gate (issue #3683 slice 3 —
  final slice, Defect 3).** The steady-state memory-pressure ENFORCEMENT
  decision (`over_high_water`, its hysteresis baseline, and the sweep's
  `target_freed_mb` budget) now reads anonymous RSS (`/proc/<pid>/status`'s
  `RssAnon`) by default on Linux instead of total RSS — on the #3683
  production workload, file-backed redb mmap pages (kernel-reclaimable on
  their own) dominated total RSS, reading the daemon as permanently over its
  ceiling even when a sweep freed almost nothing durable. New env
  `TRUSTY_MEMORY_ENFORCE_MEASURE=anon|total` lets operators pick the
  enforcement measure explicitly (default `anon` on Linux, `total` on
  macOS, where `current_rss_mb` already reads `phys_footprint` — itself
  already anon-equivalent in spirit). Total RSS stays visible in `/health`
  and this ticker's log lines for operator context regardless of which
  measure gates enforcement; every comparison in the enforcement chain uses
  the same measure end to end so the slice-2 hysteresis baseline is never
  compared against a different measure than the one that set it. If `anon`
  is selected but `RssAnon` is permanently unavailable (pre-4.5 kernel,
  hardened/restricted container), enforcement now degrades to total RSS
  automatically (once, with a `tracing::warn!`) instead of silently
  disabling the enforcement ticker forever (critic-review HIGH finding).
  **Upgrade note:** since anon RSS is always `<=` total RSS, the same
  `TRUSTY_MEMORY_LIMIT_MB` now trips the sweep and the hard-limit restart
  LATER (at a higher real footprint) on Linux than before — re-validate a
  limit tuned as an OOM backstop, or set `TRUSTY_MEMORY_ENFORCE_MEASURE=total`
  to preserve the prior trip point exactly.

### Fixed

- **Deflake `test_rss_for_self_pid` under `cargo test --workspace` (issue
  #3702).** The test asserted two RSS samples of the same process (which
  delegate to the exact same sampling call) agree within a fixed 10MB —
  fine in isolation, but under the workspace test run's shared-process
  parallel execution, concurrent sibling-test allocation churn shifted the
  readings by up to 30MB across 3 consecutive CI runs, blocking green-only
  merges on unrelated PRs. Replaced the fixed bound with sanity-band,
  relative-agreement, and deliberate-allocation-growth checks that keep
  catching a genuinely broken/stale RSS reading without depending on a
  quiet process.
- **Detached, deduplicated corpus rehydrate — stops the 408 livelock (issue
  #3683 slice 1).** BM25/chunk rehydration after idle eviction used to run
  the redb scan AND the map-publish/flag-clear inline inside the caller's
  own awaited future — including interactive query handlers wrapped in
  `apply_query_timeout`'s `tokio::time::timeout`. On expiry that whole
  future was cancelled, discarding completed rehydrate work and leaving the
  index cold, so the next query paid the full O(corpus) scan again
  (self-sustaining livelock under repeated timeouts on a large corpus — 27s+
  observed on a 315K-chunk NFS-backed index). Rehydration now runs as a
  detached, per-index-deduplicated `tokio::spawn` task (mirroring the
  #3659 `open_guard` pattern) that commits regardless of how many callers
  time out waiting for it; `ensure_chunks_loaded` / `ensure_bm25_entities_loaded`
  are now thin, bounded-wait wrappers around one consolidated scan (also
  killing a pre-existing double `load_all_chunks()` scan for queries that
  touch both lanes).
- **Deterministic BM25 corpus-cap selection across evict/rehydrate cycles
  (issue #3684).** The rehydrate scan (and warm-boot restore) now sort
  chunks by their stable id before the cap-truncated BM25 upsert loop, so
  which subset of an over-cap corpus is lexically searchable no longer
  shifts with redb's B-tree iteration order between cycles. Cap drops during
  a rehydrate now log a per-rebuild dropped-count (via
  `Bm25Index::upsert_document_reporting`) and emit a
  `trusty_bm25_docs_dropped` gauge, instead of relying on trusty-common's
  process-wide log-once latch.
- **Detached rehydrate hardening — code-critic review round 2 (issue
  #3683).** Three follow-up fixes to the detached rehydrate task above:
  - Panic-safe gate clearing: the per-index rehydrate-in-flight gate is now
    cleared by a real `Drop` guard (`RehydrateGateClearOnDrop`), constructed
    before any fallible work, so a panic anywhere in the commit phases can no
    longer wedge the gate at `Some(dead_notify)` forever (the exact
    #3659/#3666 "opposite-polarity" bug recurring in a new guard).
  - Evict-vs-rehydrate commit race: a new per-index `rehydrate_generation`
    counter, bumped by every real idle-evict/`reclaim_memory_now` clear, is
    snapshotted before a rehydrate spawns and checked before its commit — a
    concurrent evict/reclaim landing mid-rehydrate now invalidates the
    pending commit instead of silently overwriting `*_evicted` back to
    `false`.
  - The bounded per-query rehydrate wait was silently guaranteed to lose
    against the 27-40s cold-scan latency measured in production; raised to
    9s (~27s total across retries) and made the degrade observable instead
    of silent — a sticky `lane_degraded` flag, `trusty_bm25_lane_degraded`
    gauge, `trusty_bm25_lane_degraded_total` /
    `trusty_grep_fallback_lane_degraded_total` counters, and a new
    `meta.bm25_lane_degraded` field on the search HTTP response (mirroring
    `WarmBootSummary.warm_boot_degraded`) now distinguish "degraded, corpus
    still rehydrating" from a genuine empty result.
  - The `trusty_bm25_docs_dropped` gauge above now always reports the
    current dropped count (including zero), instead of only when nonzero,
    so it can't hold a stale reading from a prior rehydrate.
- **Detached rehydrate hardening — code-critic review round 3 (issue
  #3683), the remaining HIGH.** The evict-vs-rehydrate race fix above still
  had a narrower load-then-store window: reading `rehydrate_generation` via
  a bare atomic load, then separately storing the `*_evicted` flags, left a
  gap in which a concurrent evict's own bump-and-set could land and get
  silently clobbered by the commit's flag-clear. `rehydrate_generation` is
  now a `std::sync::Mutex<u64>`; both the evict side (bump generation + set
  flag `true`) and the commit side (read generation + conditionally clear
  flags) hold that same lock across their entire sequence, making the two
  critical sections mutually exclusive with no window left to race.

---
## [0.38.1] — 2026-07-22

### Fixed

- **Panic-safe, serialized redb corpus open on concurrent warm-boot (issue
  #3659).** Warm-boot (eager restore), lazy-load, `POST /indexes`
  create/relocate, and the reindex atomic-swap re-open could all reach
  `CorpusStore::open` for the SAME `index.redb` at once before an index is
  registered — nothing serialized them. A torn concurrent read of a
  half-written file doesn't always surface as a classified `DatabaseError`
  (the #702/#703 guarantee); it can trip an internal assertion inside redb's
  `page_manager` and panic. `core::corpus::open_guard::open_serialized` now
  serializes every corpus open per-canonical-path (at most one opener in
  flight for a given file) and converts any panic into a typed `Err` via
  `spawn_blocking` + `catch_unwind`, so the existing migration/rebuild retry
  ladder always sees a normal `Result`. A wedged opener (e.g. a TCC-denied
  volume, issue #718) times out instead of hanging its caller forever, and
  the path is then marked permanently refused so later callers fail fast
  rather than queue behind it.
- **Idle-evicted chunk/BM25/entity caches now actually return memory to the
  OS (issue #3657).** Production saw RSS climb 20.3 → 26.4 GiB over ~5 hours
  toward an OOM-kill while the daemon repeatedly logged `evicted N in-memory
  chunks after 60s idle` — the maps were genuinely emptied (every value is
  owned data, never `Arc`-aliased elsewhere), but the Linux release binary's
  default glibc allocator never handed the freed small-object heap back to
  the OS. Both the idle-eviction ticker and the issue #2846 memory-pressure
  reclaim sweep now call `libc::malloc_trim(0)` on a `spawn_blocking` task
  (Linux-only; no-op elsewhere — and moved off the tokio worker thread since
  a trim over a many-GiB fragmented heap can hold the malloc arena lock for
  tens to hundreds of milliseconds) right after a bulk clear, and log the
  observed RSS before/after so "evicted N chunks" claims are independently
  verifiable instead of assumed.
- **`TRUSTY_MEMORY_LIMIT_MB` auto-tune now respects cgroup memory ceilings
  on Linux, including NESTED systemd/Docker/Kubernetes cgroups (issue #3657
  follow-up on #2846).** RAM detection previously read only `/proc/meminfo`
  (the HOST's total physical RAM), so on a host with far more RAM than a
  cgroup allows this one process, the 25%-of-RAM auto-tuned soft ceiling
  could land ABOVE the actual enforced cgroup limit — silently defeating the
  #2846 memory-pressure enforcement ticker before the kernel's cgroup
  OOM-killer fires. Detection now resolves this process's own cgroup path
  from `/proc/self/cgroup` (not just the cgroupfs root — a systemd-managed
  service like `trusty-search.service` lives at a nested path such as
  `/system.slice/trusty-search.service`, which the root's own `memory.max`/
  `memory.limit_in_bytes` does not reflect) and reads the ceiling at that
  nested location for both cgroup v2 (`memory.max`) and v1
  (`memory.limit_in_bytes`), using whichever ceiling (cgroup or host RAM) is
  smaller.

---
## [0.38.0] — 2026-07-21

Ships the epic #3524 slice 6 default flip. Depends on trusty-embedderd-py
0.1.1 (drift-closed in this same release) for the `/health` provider
readback used to verify the flip below.

### Changed

- **Graceful-Python embedder is now the DEFAULT on Apple Silicon (epic #3524
  slice 6, PR 5/5 — the default flip).** `trusty-search start` with
  `TRUSTY_EMBEDDER` unset/`auto` on aarch64 macOS now serves on the ort
  stdio sidecar immediately while bootstrapping the python/MPS sidecar in
  the background and hot-swapping to it once proven — previously this
  required opting in via the now-retired `TRUSTY_PY_DEFAULT` ship-gate.
  Validated by the epic #3524 slice 2-4 spike (numerically identical
  results, ~2.4x faster end-to-end) and soaked per PR #3610 before this
  flip. Every other platform (Linux, Intel mac, CUDA) is completely
  unaffected — the flip is scoped to `cfg!(all(target_arch = "aarch64",
  target_os = "macos"))` only. `TRUSTY_EMBEDDER=stdio` remains, and is now
  the sole, permanent per-invocation escape hatch back to the unchanged ort
  path on Apple Silicon.

### Fixed

- **Daemon stack-overflow crash from deep recursion in the AST chunker/entity
  walk (issue #3537).** `walk_for_chunks` (`core/chunker/walk.rs`) and
  `walk_rust` (`core/entity.rs`) were native recursive descents whose stack
  depth tracked raw tree-sitter parse-tree depth — attacker-influenced, since
  it comes directly from file content being indexed. A deeply nested
  global-scope construct (e.g. deeply templated C++ headers, or any deeply
  nested expression/type outside a function body, which is already pruned)
  could exceed the process stack and abort the whole daemon with `fatal
  runtime error: stack overflow`, taking every other index down with it.
  Both walks are now iterative (explicit heap-allocated work stack, matching
  the pattern `collect_calls` already used), which removes the crash
  regardless of nesting depth, plus a bounded max-walk-depth guard (logged,
  not silent) so a single pathological file degrades to "partially chunked"
  rather than either crashing or — since `classify_node`'s per-node
  `Node::parent()` lookups are not O(1) — hanging the indexing worker on
  superlinear traversal cost.

## [0.37.2] — 2026-07-21

Patch release closing unpublished source drift under the already-published
0.37.1 (issue #3366 defect class). 0.37.1 was published to crates.io (from
`831103dd`) containing only the `ui-dist` regeneration below; every other
entry in this section — the #3545 CLI daemon-discovery fix and the epic
#3524 slice 5/6 embedder work — landed on `main` in later commits that
never bumped the version, so none of it is in the live 0.37.1 tarball. This
release carries all of it.

### Fixed

- **CLI daemon discovery (`index`/`list`/`reindex`/`search`/`port`/`serve`)
  now honors `TRUSTY_DATA_DIR` (issue #3545).** These subcommands resolved
  the daemon's address via a generic `trusty_common` resolver keyed only to
  the test-only `TRUSTY_DATA_DIR_OVERRIDE` env var and a file location
  distinct from the one `start`/`run_daemon()` actually wrote
  (`$HOME/.trusty-search/http_addr`, hardcoded regardless of
  `TRUSTY_DATA_DIR`) — so an isolated instance's clients could silently
  reconnect to a stale, cached production-daemon address instead of the
  isolated instance, even with `TRUSTY_DATA_DIR` and a non-default port set.
  This caused an accidental production-daemon index mutation during PR
  #3529. `service::daemon::http_addr_path()` now honors `TRUSTY_DATA_DIR`
  (mirroring `daemon_dir()`), and every CLI call site reads/writes through
  that single resolver instead of the generic one, so `start` and every
  client subcommand always agree on which daemon they mean.
  - **Follow-up (code-critic review):** the first cut of this fix removed
    the only writer of the generic `trusty_common::write_daemon_addr`
    registry without replacing it, silently breaking two other consumers
    that still read it exclusively — `trusty_common::monitor::search_client`
    (`trusty-search monitor status`/`monitor indexes`/`monitor tui`, whose
    `[r]` hotkey reindexes via that resolved address) and trusty-installer's
    `ensure` (register-index + readiness-poll stages). `run_daemon()` now
    also populates that registry, but **only for the default
    (`TRUSTY_DATA_DIR`-unset) instance** — an isolated instance still never
    writes it, preserving the original fix's isolation guarantee. The CLI's
    reachability-probe refresh write also now goes through the same atomic
    tmp+rename helper the daemon itself uses, instead of a bare
    `std::fs::write` that could race a torn read.

### Added

- **Swap-BACK watchdog: python/MPS → ort on confirmed sidecar death (epic
  #3524 slice 6, PR 4/5) — ships DEFAULT OFF (unchanged behind
  `TRUSTY_PY_DEFAULT`).** PR-3 hot-swaps ort→python once the sidecar proves
  itself, then stops watching. This PR adds the other half: once hot-swapped,
  a new detached watchdog task (`commands/start/swap_back_watchdog.rs`)
  watches the python sidecar's pid slot and the existing
  `EmbedderStallTracker`, and swaps `SwitchableEmbedder` back to a fresh ort
  backend if the python sidecar is ever confirmed dead beyond recovery —
  search never degrades permanently, with no daemon restart required.
  - **The swap-back predicate uses a DEFINITIVE supervisor signal, not a
    heuristic (post-merge-review fix — code-critic BLOCK on PR #3584).** The
    first version of this predicate fired on `active.kind == Python &&
    pid_slot == 0 && recent_timeout_count > 0`, debounced across 2 polling
    ticks. Code-critic caught a real false-positive window before merge: an
    ordinary idle-shutdown ALSO zeros the pid slot, and a stale non-zero
    `recent_timeout_count` left over from an earlier TRANSIENT failure is
    never cleared by idle-shutdown (only a subsequent successful embed clears
    it) — so a quiet period with zero further embed traffic after an
    idle-shutdown could satisfy the heuristic and PERMANENTLY swap away a
    perfectly healthy sidecar. Fixed by adding
    `trusty-common`'s new `EmbedderSupervisor::terminated_signal()` (see that
    crate's changelog) — an `Arc<AtomicBool>` the supervision loop sets ONLY
    at the instant it exhausts `max_restarts` / a wedge-restart storm, never
    on a clean exit or an intentional shutdown. `LazyEmbedderHandle::is_confirmed_terminated()`
    exposes this (via the extended `PythonAdapterTeardown` trait), and the
    predicate is now simply `active.kind == Python &&
    is_confirmed_terminated()` — no debounce needed, since the flag is
    monotonic and unambiguous the instant it's observed. The regression test
    `swap_back_does_not_fire_on_stale_timeout_count_plus_idle_shutdown`
    reproduces the exact scenario code-critic named and fails against the
    pre-fix heuristic.
  - On confirmed death: builds a fresh ort backend via the same
    `build_ort_stdio_sidecar()` the daemon's default path uses, hot-swaps
    `SwitchableEmbedder` to it (`ActiveBackend { kind: Ort, bootstrap:
    FellBackToOrt }`), reinstalls the ort pid slot, and cleanly shuts down the
    dead python handle via `LazyEmbedderHandle::shutdown()` (no orphan). Logs
    a loud `warn`: "python/MPS sidecar unrecoverable — fell back to ort;
    search unaffected". `/health`'s `embedder_bootstrap` already reports
    `"fell_back_to_ort"` for this state (wired in PR-2/PR-3).
  - **CAS upgrade (code-critic LOW follow-up from PR-3 review)**:
    `SwitchableEmbedder::set_bootstrap_state` was a non-atomic
    read-modify-write on `active`, safe only because PR-3's orchestrator was
    the sole writer. PR-4 introduces a second writer (the watchdog's own
    `swap_to`), so `set_bootstrap_state` now uses `ArcSwap::rcu` — a real
    compare-and-swap retry loop — so a concurrent `swap_to` and
    `set_bootstrap_state` can never lose either side's update.
  - Bounded and quiet: polls every 15s (not a tight loop), and stops
    permanently once it either acts (swaps back) or notices the active
    backend already moved away from python — never watches a backend it no
    longer owns.
  - New file: `commands/start/swap_back_watchdog.rs`. `drive_bootstrap`
    (`graceful_bootstrap.rs`) now returns the python adapter's teardown
    handle on success so `run_graceful_python_bootstrap` can hand it to the
    watchdog — a pure return-type addition; no existing call site needed to
    change.

- **Graceful Apple-Silicon default gating + background bootstrap→hot-swap
  orchestrator (epic #3524 slice 6, PR 3/5) — ships DEFAULT OFF.** On Apple
  Silicon, once `TRUSTY_PY_DEFAULT` is enabled, `trusty-search start` now
  serves on the ort stdio sidecar IMMEDIATELY (identical to today's default)
  while a new background task bootstraps the python/MPS sidecar (venv +
  launcher discovery), proves it with one real readiness-probe embed call,
  and hot-swaps the running `SwitchableEmbedder` (epic #3524 PR-1) over to it
  — with zero HTTP-listener or startup delay. On any bootstrap or
  readiness-probe failure (after `TRUSTY_PY_BOOTSTRAP_RETRIES` attempts,
  default 2, with a linear backoff between attempts) the daemon stays
  permanently on the still-installed ort backend for that daemon's lifetime
  and `/health`'s `embedder_bootstrap` reports `"failed"` instead of
  `"bootstrapping"` forever.
  - **`TRUSTY_PY_DEFAULT`** (env, default OFF): the ship-gate for this PR.
    Unset/falsy leaves Apple-Silicon unset/`auto` resolution completely
    unchanged (ort) — this PR is a no-op for real users until a later slice
    (PR-5) flips the default on after a soak period. `TRUSTY_EMBEDDER=stdio`
    remains the permanent per-invocation opt-out even after that flip.
  - **`TRUSTY_EMBEDDER_PYTHON_EAGER`** (env, default OFF): reaches the
    existing eager, blocking `python` arm (identical to explicit
    `TRUSTY_EMBEDDER=python`) via unset/`auto` instead of an explicit value;
    not platform-gated. Takes precedence over the ship-gate flag being off,
    but the ship-gate flag wins outright when both are set (no reason to
    block startup when the background path is available).
  - **`TRUSTY_PY_BOOTSTRAP_RETRIES`** (env, default `2`): number of
    bootstrap→probe attempts the background orchestrator makes before giving
    up and marking the bootstrap `Failed`. A malformed or `0` value falls
    back to the default rather than disabling retries.
  - Linux/CUDA/Intel-mac hosts are completely unaffected: the new
    `DefaultEmbedderMode::GracefulPython` resolution is unreachable off
    Apple Silicon regardless of env — `ensure_venv`/`uv`/torch are never
    invoked there.
  - This PR is swap-in only: detecting a live python sidecar dying after a
    successful hot-swap and falling back to ort is epic #3524 slice 6 PR-4's
    scope (seam left in `commands/start/graceful_bootstrap.rs`'s
    `drive_bootstrap` doc comment).
  - New files: `commands/start/graceful_bootstrap.rs` (the orchestrator).
    Extended: `SwitchableEmbedder::set_bootstrap_state` (updates only the
    bootstrap status, leaving the live backend untouched — used to mark
    `Failed` without disturbing the still-serving ort backend).
  - **Fix (code-critic HIGH, pre-merge review): no more orphaned python
    child on a bootstrap-probe failure/timeout.** The readiness probe forces
    a REAL `trusty-embedderd-py` child to spawn (torch+MPS, hundreds of
    MB-GB); previously, dropping the adapter on a failed/timed-out probe left
    that child alive until the idle watchdog reaped it up to 1800s later —
    with retries, up to `TRUSTY_PY_BOOTSTRAP_RETRIES` such orphans
    concurrently on the memory-constrained Apple-Silicon machines this
    targets. Added `LazyEmbedderHandle::shutdown()`
    (`service/embedder_supervisor/mod.rs`) — an eager, cooperative
    counterpart to the existing idle-shutdown watchdog's own teardown
    (`SupervisorHandle::shutdown()`, issue #2979) — and a
    `PythonAdapterTeardown` seam so `try_bootstrap_once` calls it
    immediately on every probe failure/timeout path, before ever dropping
    the handle.

### Changed

- **`/health` reports the true active embedder backend + MPS provider (epic
  #3524 slice 6, PR 2/5, closes #3530, #3493 P1)** — `GET /health` now sources
  `embedder_info` (`provider`, `quantized`, new `model` and `backend` fields)
  from the REAL installed `ActiveBackend` via
  `SearchAppState::current_switchable_embedder()` (epic #3524 PR-1's
  `SwitchableEmbedder`) instead of inferring: the previous `quantized:
  dimension == 384` check was always `true` regardless of the actual model,
  and the Python/MPS sidecar reported `provider=CoreML` even though it never
  touches ONNX Runtime. A new top-level `embedder_bootstrap` field
  (`"n/a"`/`"bootstrapping"`/`"ready"`/`"failed"`/`"fell_back_to_ort"`) mirrors
  `ActiveBackend::bootstrap`. Falls back gracefully to the old
  prediction-based path when no `SwitchableEmbedder` handle is installed yet
  (e.g. very early boot) — never panics or 500s.
  - Fixed an ordering gap from PR-1: `commands/start/daemon.rs`'s init task
    now installs the `SwitchableEmbedder` handle BEFORE flipping embedder
    readiness, so `/health` can never observe `is_embedder_ready() == true`
    while the switchable handle is still absent.
  - `LazySlotEmbedderAdapter::provider()` (`commands/start/embedder.rs`) now
    distinguishes the ort stdio sidecar from the Python/MPS sidecar (both use
    the same adapter type) and predicts through the matching resolver —
    `trusty_common::embedder::resolve_expected_python_provider` for the
    Python arm — instead of always using the ORT-oriented resolver.
  - `ActiveBackend::quantized` is no longer set from `TRUSTY_EMBEDDER_MODEL`
    for every backend: only the ort/in-process `FastEmbedder` path actually
    honours that env var (see `backend_respects_quantized_env`); the Python
    sidecar and a manually managed remote sidecar always report `false`
    rather than inheriting an unrelated `int8` setting.
  - Fixed the `(Q)` startup-log hardcode (`embedder initialized:
    model=AllMiniLML6V2(Q) ...`) to report the real resolved model name via
    the new `FastEmbedder::model_name()` (trusty-common).
  - `SearchAppState::switchable_embedder` is now backed by
    `arc_swap::ArcSwapOption` instead of `tokio::sync::RwLock` — `/health`
    reads it wait-free (`load_full`), matching the non-blocking-`/health`
    invariant from issue #1006.
  - Forward-note (low priority, not implemented here): `BackendKind::Remote`
    still collapses HTTP and UDS into one `"remote"` `/health` tag — see
    `backend_kind_str`'s doc for the split-out path if a consumer ever needs
    to distinguish them.

- **`SwitchableEmbedder` plumbing (epic #3524 slice 6, PR 1/5)** — pure
  refactor, no behavior change. `build_embedder()` now wraps whatever backend
  it constructs (ort stdio sidecar, opt-in Python/MPS sidecar, in-process,
  remote HTTP/UDS, candle) in a new `SwitchableEmbedder`
  (`service/embedder_supervisor/switchable.rs`) that holds the live backend
  behind `arc_swap::ArcSwap` and implements the crate-local `core::Embedder`
  trait itself, delegating every call to whichever backend is currently
  installed. This closes a real gap the embed-pool workers had: each worker
  captures its own `Arc::clone` of the embedder at construction
  (`service/embed_pool.rs`), so writing a fresh `Arc` into
  `SearchAppState::embedder_slot` could never reach an already-running
  worker. Every existing owner (the slot, the pool workers, warm-boot
  restore) now transparently holds the same `SwitchableEmbedder` and will
  observe a future hot-swap (`SwitchableEmbedder::swap_to`, wired up by a
  later slice) with zero further call-site changes. Nothing calls `swap_to`
  yet in this PR — every code path behaves identically to before.
  `SearchAppState` gained a `switchable_embedder` field (populated alongside
  `embedder_slot` by the same background init task) so a later hot-swap
  orchestrator and `/health` work can reach it without an `Any`-downcast.
  New workspace dependency: `arc-swap`.

### Added

- **Runtime fallback to the Rust ort sidecar + doctor/health readback for
  the Python/MPS embedder (epic #3524 slice 5).** Bootstrap-time fallback
  already existed (slices 2-4); this adds the missing runtime half: a new
  `FallbackEmbedderAdapter` (`commands/start/embedder_fallback.rs`) wraps the
  Python sidecar and latches (one-way, logged once at ERROR) to the Rust ort
  path once the sidecar's own supervisor permanently gives up respawning it
  (a real, non-blocking readback of the supervisor's own give-up decision,
  not an independently-counted request-failure proxy) — so a wedged or
  crash-looping Python sidecar degrades gracefully instead of failing every
  subsequent search forever. `trusty-search doctor` gained a `python_embedder`
  check (uv presence/version, venv + lockfile-hash-current `.ready` state,
  launcher discoverability) with a `--fix` repair that re-runs the eager venv
  bootstrap. `GET /health`'s `embedder_info.provider` now prefers a REAL
  device readback from the live embedder (`Embedder::resolved_provider_label`)
  over the build-features prediction when one is available — fixes the
  sidecar reporting `CoreML(ANE)` while torch actually selected `mps` (issue
  #3493 P1).

## [0.37.1] — 2026-07-21

### Fixed

- **Regenerated the `ui-dist` bundle** (#3590, `b76e08ea`): the published
  0.37.0 tarball shipped a stale prebuilt dashboard bundle that predated the
  Foundry v2 dark-mode migration, so the installed dashboard was missing the
  dark-mode feature entirely. The bundle under `ui-dist/` is rebuilt from the
  current `ui/` source so a fresh install/upgrade gets the dark-themed
  dashboard. No Rust source changes.

## [0.37.0] — 2026-07-20

Minor release: opt-in Python/MPS embedding sidecar (`TRUSTY_EMBEDDER=python`),
a new default-off capability that embeds ~2.4x faster than the Rust ort path on
Apple Silicon with numerically identical results, and falls back to ort on any
failure. Unset/`auto`/`stdio` behaviour is unchanged. Epic #3524 (refs #3498,
#3493); paired with the first release of the `trusty-embedderd-py` launcher
crate (v0.1.0).

### Added

- **Opt-in Python/MPS embedding sidecar (`TRUSTY_EMBEDDER=python`)** — epic
  #3524 slices 2-4 (refs #3498, #3493). A new `TRUSTY_EMBEDDER=python` arm in
  `commands/start/embedder.rs` eager-bootstraps a pinned Python venv (via the
  new `trusty-embedderd-py` launcher crate) and arms the existing
  `LazyEmbedderHandle` against it — reusing `EmbedderSupervisor` /
  `StdioEmbedderClient` with **ZERO changes** to the supervisor/stdio/protocol
  wire code. On Apple Silicon the torch/MPS sentence-transformers sidecar
  embeds ~2.4x faster than the Rust ort path with numerically identical
  results. **DEFAULT-OFF and fully backward-compatible**: unset / `auto` /
  `stdio` behaviour is unchanged, and on ANY bootstrap or launcher-discovery
  failure the daemon logs a loud warning and **falls back to the Rust ort
  embedder** so search never hard-fails. The Rust build does not require
  torch/venv. Default-on-Apple-Silicon is a later slice.
- **`TRUSTY_EMBEDDERD_PY_IDLE_SHUTDOWN_SECS`** (epic #3524 fast-follow) — a
  python-arm-only idle-shutdown override in `commands/start/embedder.rs`,
  defaulting to **1800s (30 min)** instead of the shared
  `TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS` 300s default. Rationale: the
  Python/MPS sidecar's cold restart is cheap (~2.5–3s) but still worth
  avoiding mid-session, so the longer default keeps it warm through a normal
  ~30 min work session while still reclaiming its ~500 MB after genuine
  extended idle (matters on the 16 GB minimum-spec tier). Resolution
  precedence preserves operator intent: the new var (if set, including `0`)
  always wins; else an explicitly-set shared var (any value, including `0`)
  is honoured; else the python-specific 1800s default applies. `0` disables
  idle-shutdown entirely (always-warm) for higher-RAM machines. **Zero impact
  on the ort/default arm**, which still calls `SupervisorConfig::from_env()`
  directly.

### Documentation

- CLAUDE.md's "Embedder Configuration" table now documents the `python`
  `TRUSTY_EMBEDDER` value, plus a new "Python/MPS sidecar tuning" reference
  block for `TRUSTY_UV_BIN`, `TRUSTY_EMBEDDERD_PY_BIN`,
  `TRUSTY_PY_BOOTSTRAP_TIMEOUT_SECS`, `TRUSTY_DEVICE`, `TRUSTY_PY_EMBED_FP16`,
  `TRUSTY_PY_EMBED_BATCH_SIZE`, and `TRUSTY_EMBEDDERD_PY_IDLE_SHUTDOWN_SECS`
  (epic #3524 fast-follow).

## [0.36.1] — 2026-07-20

### Changed

- Rebuild against `trusty-common` 0.23.6 / `trusty-embedderd` 0.3.9 to pick up the
  two embedding-performance fixes ([#3500](https://github.com/bobmatnyc/trusty-tools/pull/3500),
  [#3511](https://github.com/bobmatnyc/trusty-tools/pull/3511); refs #3486 / #3493):
  platform-conditional ORT intra-op thread default and a non-quantized (fp32)
  default embedding model. `trusty-search` bundles the `trusty-embedderd` binary,
  so this republish is what carries the faster/more-accurate embedder into the
  single-install `cargo install trusty-search`. `TRUSTY_ORT_INTRA_THREADS` and
  `TRUSTY_EMBEDDER_MODEL=int8` remain available to restore prior behaviour.

### Changed

- **UI tokens now CI-enforced against the canonical Foundry source** (refs [#3486](https://github.com/bobmatnyc/trusty-tools/issues/3486)): flipped from the `scripts/check_token_drift.mjs` allowlist to ENFORCED. The `token-drift` CI job now compares `ui/src/lib/styles/tokens.css`'s plain-CSS `--trusty-*: #hex` values directly to `docs/design/UI/design-system/tokens.css` on every push/PR (light `:root`, dark `[data-theme='dark']`), so a hand-edit that drifts this crate's palette from canonical fails the build.
- **Migrated the admin UI to Foundry v2 design tokens** ([#3487](https://github.com/bobmatnyc/trusty-tools/issues/3487)):
  `ui/src/lib/styles/tokens.css` now sources its palette, fonts, radii, and
  shadows from the canonical `docs/design/UI/design-system/tokens.css`
  (rust-on-paper light theme) and ships a full `[data-theme='dark']` block
  ("Night Shift") — this UI previously had no dark theme at all. Existing
  `--trusty-*` custom-property names are unchanged; a few components that
  referenced tokens the old palette never actually defined (a bare
  `--trusty-text`, `--trusty-font-mono`) now resolve to real values instead
  of silently falling through to their inline fallback, and `--trusty-primary`
  / `--trusty-primary-soft` / `--trusty-surface-raised` /
  `--trusty-surface-hover` — already referenced by `Indexes.svelte` and
  `TagListInput.svelte` with the same problem — are now defined tokens too.
  Dark-mode activation follows OS `prefers-color-scheme` via a new
  `lib/theme-bootstrap.js`, wired from `main.js` before the shell mounts.

## [0.36.0] — 2026-07-20

### Changed

- **BREAKING: unknown search-filter fields now error instead of being
  silently ignored.** `SearchQuery` (`/indexes/:id/search`) and
  `GlobalSearchRequest` (`/search`) both now derive `#[serde(deny_unknown_fields)]`.
  A misspelled or unsupported filter field (e.g. `path_prefx` instead of
  `path_prefix`) previously deserialized successfully and silently returned
  an unscoped/unfiltered result set; it now fails deserialization with a
  clear error. Any client sending fields the schema doesn't recognize —
  intentionally or by typo — will start seeing request failures after this
  upgrade. Check request payloads against the current `SearchQuery` /
  `GlobalSearchRequest` field set before upgrading.

### Added

- **Network-mount detection for the file watcher** ([#3408](https://github.com/bobmatnyc/trusty-tools/issues/3408)):
  the daemon now detects when a registered index's root is a network-mounted
  filesystem (EFS/NFS/SMB/CIFS — via `statfs` on macOS/Linux) and refuses to
  start the file watcher for that index instead of silently starting one that
  can never observe another host's writes (inotify/FSEvents are local-host-only
  kernel mechanisms — an OS-level limitation, not a bug). The condition is
  surfaced on `GET /health` (`indexes_watcher_network_degraded`) and
  `GET /indexes/:id/status` (`watcher.network_mount_degraded` +
  `watcher.degraded_reason`), naming `POST /indexes/:id/index-file` and
  `POST /indexes/:id/remove-file` as the actionable next step. Detection is
  conservative (fails open to "local") so it never blocks a legitimate local
  watcher. Also officially documents those two endpoints (and their `index_file`
  / `remove_file` MCP equivalents) as the supported incremental-indexing path
  for network-mounted and build/serve-split deployments, with a worked example —
  see `README.md` and `CLAUDE.md`'s endpoint catalogue.
- Server-side `path_prefix` / `repos` search scoping, applied during candidate
  selection BEFORE `top_k` truncation in every retrieval lane — vector/HNSW,
  BM25/lexical, grep-fallback, and KG expansion (closes #3401). Lets
  consumers scope a query to a repo/path subtree within the single unified
  index instead of building a separate physical index per repo.
  **Recall guarantee:** the vector/HNSW lane pushes the filter predicate
  directly INTO HNSW graph traversal via `usearch::Index::filtered_search`
  (already available in the pinned usearch 2.25) — no over-fetch
  approximation, though a highly selective filter does mean real added
  traversal latency, since the search visits more of the graph to find
  `top_k` passing candidates. BM25 gets a new `Bm25Index::
  score_query_all_with_filter` (trusty-common, additive — existing callers
  are unaffected) that evaluates the filter before its internal `top_k`
  truncate, not after; grep-fallback evaluates it before its early-exit
  cutoff. `path_prefix` matches at a path-segment boundary (so `"foo"`
  cannot also match a sibling `"foobar"` directory) and is normalized
  against the index's `root_path`, so a caller can pass either the
  root-relative or the absolute form (`CodeChunk::file` in results is always
  absolute). Surfaced on `SearchQuery` (HTTP `/indexes/:id/search`) and the
  fan-out `POST /search`'s `GlobalSearchRequest` — both now reject unknown
  fields (`deny_unknown_fields`), and the MCP `search` / `search_lexical` /
  `search_semantic` / `search_kg` / `search_all` tool schemas. Composes with
  `exclude_archived` and the branch fields (`branch`/`branch_files`/`branch_boost`).

## [0.35.0] — 2026-07-19

### Security

- **Document-extraction DoS advisories fixed** ([#3367](https://github.com/bobmatnyc/trusty-tools/issues/3367)):
  bumped `pdf-extract` 0.9 → 0.12 and `calamine` 0.26 → 0.36 (both now pull
  patched `lopdf` ≥0.42 / `quick-xml` ≥0.41) to close RUSTSEC-2026-0187
  (`lopdf` stack-overflow DoS via deeply nested PDF objects, CVSS 7.5) and
  RUSTSEC-2026-0194/0195 (`quick-xml` DoS, CVSS 7.5 each), reachable via the
  default-on native pdf/docx/xlsx text extraction added in #2932. Also adds a
  self-defending file-size cap directly in `core::extract::extract_text`
  (independent of the walker's existing gate) and regression tests covering
  pathological deeply-nested/high-attribute-count inputs for all three
  formats.
  **Intentional behavioral side effect:** the calamine 0.36 upgrade also
  changes xlsx/xls cell-text extraction — shared/inline string cells now have
  leading/trailing ASCII whitespace trimmed (unless `xml:space="preserve"` is
  set) and embedded `\r\n` normalized to `\n`, per upstream calamine's own
  `Changelog.md` for 0.31–0.36. This is upstream, not a bug in this crate; it
  means re-indexed `.xlsx`/`.xls` content may differ slightly (whitespace,
  line endings) from what was indexed pre-bump, which is worth knowing when
  diffing search results across this change. Covered by
  `xlsx::tests::test_cell_whitespace_trimmed_and_eol_normalized`. The
  quick-xml 0.41 upgrade also changed how the docx path receives XML entity
  references (`&amp;`, `&#233;`, ...): they now arrive as standalone
  `Event::GeneralRef` events instead of being inlined into `Event::Text`,
  which this PR now handles explicitly in `docx::paragraphs_from_document_xml`
  (previously unhandled references were silently dropped from extracted
  text). Covered by
  `docx::tests::test_paragraphs_from_document_xml_unescapes_entities`.
  ([#3373](https://github.com/bobmatnyc/trusty-tools/pull/3373))
- **Router-wide same-origin (CSRF) write guard** ([#3304](https://github.com/bobmatnyc/trusty-tools/issues/3304)):
  destructive write routes (`POST /admin/stop`, `POST /indexes`,
  `DELETE /indexes/{id}`, `POST /upgrade`, reindex) are now guarded against
  cross-origin browser requests via the shared
  `trusty_common::server::with_guarded_middleware`. Method-gated (GET reads and
  SSE streams unaffected) and fail-open on a missing `Origin` (the console
  reverse proxy, `curl`, and the MCP stdio bridge keep working); the daemon's
  own resolved bind address is trusted so a non-loopback bind still serves its
  UI. ([#3317](https://github.com/bobmatnyc/trusty-tools/pull/3317))

## [0.34.1] — 2026-07-18

### Added

- skip_vector flag + runtime component toggle with catch-up (#2984 Phase 1) ([#3024](https://github.com/bobmatnyc/trusty-tools/pull/3024)) ([`0fe2b81`](https://github.com/bobmatnyc/trusty-tools/commit/0fe2b8160eb62e8ee265d0970555e67fec537a72))

### Fixed

- restore crates.io installability against trusty-common 0.23.3 — wedge_reset_secs field now set in all SupervisorConfig initializers (closes #3131) ([#3148](https://github.com/bobmatnyc/trusty-tools/pull/3148))
- EmbedderSupervisor shutdown reachable + no respawn on intentional shutdown ([#3023](https://github.com/bobmatnyc/trusty-tools/pull/3023)) ([`dd5f212`](https://github.com/bobmatnyc/trusty-tools/commit/dd5f212900abff69573121e826028e941188b79a))
- warm-boot honors skip_kg — no graph load/rebuild for skipped indexes ([#2988](https://github.com/bobmatnyc/trusty-tools/pull/2988)) ([`cdf998e`](https://github.com/bobmatnyc/trusty-tools/commit/cdf998eadf92a42e924e770ce45b8f616d172448))
- migrate off archived serde_yml/libyml to serde_yaml 0.9 ([#2992](https://github.com/bobmatnyc/trusty-tools/pull/2992)) ([`6a67317`](https://github.com/bobmatnyc/trusty-tools/commit/6a673178d8e9db98b901ad43872f003bc81d0f40))
- set fd_limit in LaunchAgent plist for large index fleets ([#2967](https://github.com/bobmatnyc/trusty-tools/pull/2967)) ([`8658780`](https://github.com/bobmatnyc/trusty-tools/commit/86587803794b1d048d64fd209a49bc8304edecfd))
- embedder reader-death detection + wedged-sidecar restart ([#2978](https://github.com/bobmatnyc/trusty-tools/pull/2978)) ([`25c56d0`](https://github.com/bobmatnyc/trusty-tools/commit/25c56d0564a281e42719cdd0ea18f03099c47749))
- correct launchd plist names in signed-install restart hints ([#2959](https://github.com/bobmatnyc/trusty-tools/pull/2959)) ([`e05680d`](https://github.com/bobmatnyc/trusty-tools/commit/e05680de80790291dc044f80115150a375073135))

## [0.32.4] — 2026-07-13

Note: `trusty-search-v0.32.3` was published without a corresponding git tag,
so `git-cliff`'s `--unreleased` window (scoped to the `trusty-search-v*` tag
series) walked all the way back to `trusty-search-v0.32.2`. This section
therefore includes commits already shipped in 0.32.3 in addition to the
actual new content for this release — the AL2023 CI-gate / glibc-probe fix
(#2525, refs #2222). Tag `trusty-search-v0.32.4` when publishing to close
this gap going forward.

### Added

- credential resolver + secure KeyStore (closes #2401) ([#2427](https://github.com/bobmatnyc/trusty-tools/pull/2427)) ([`98d0eb9`](https://github.com/bobmatnyc/trusty-tools/commit/98d0eb993cdaf640842761aaf9299d7013d2ee01))
- add follow_links symlink policy to indexer ([#2355](https://github.com/bobmatnyc/trusty-tools/pull/2355)) ([`4b95ccc`](https://github.com/bobmatnyc/trusty-tools/commit/4b95ccc45662cdce87367dc708d2a0dbec4a7a09))

### Fixed

- AL2023 close-out — CI gate + startup glibc probe + docs (refs #2222) ([#2525](https://github.com/bobmatnyc/trusty-tools/pull/2525)) ([`db59ebe`](https://github.com/bobmatnyc/trusty-tools/commit/db59ebeb4a4a5148f57ac7a47243247c3bd8c337))
- index-registry integrity — runtime collision guard + dedup follow-ups (closes #2336, #2337) ([#2519](https://github.com/bobmatnyc/trusty-tools/pull/2519)) ([`1c609cf`](https://github.com/bobmatnyc/trusty-tools/commit/1c609cfbae2d9ca12ca22ab06d90c2cb449bba8f))
- launchd-aware bridge no-spawn + /health supervised flag (closes #2486) ([#2491](https://github.com/bobmatnyc/trusty-tools/pull/2491)) ([`e993c18`](https://github.com/bobmatnyc/trusty-tools/commit/e993c18ace1fe9a86f4b5315be7887ed767da710))
- dedup warm-boot entries sharing one redb corpus path (closes #2305) ([#2335](https://github.com/bobmatnyc/trusty-tools/pull/2335)) ([`f0a48cc`](https://github.com/bobmatnyc/trusty-tools/commit/f0a48cc127b8631bc4297a8f7574392b02d5cec2))
- enable embedder idle-shutdown by default and guard in-flight requests (closes #2315) ([#2320](https://github.com/bobmatnyc/trusty-tools/pull/2320)) ([`0531e9d`](https://github.com/bobmatnyc/trusty-tools/commit/0531e9d944918b1b6eb408dc2c3c08d5e90bd746))
- warm-boot health reports degraded when corpus fails to open (closes #1870) ([#2307](https://github.com/bobmatnyc/trusty-tools/pull/2307)) ([`9c3e88f`](https://github.com/bobmatnyc/trusty-tools/commit/9c3e88f652ec03a7ee03a266e85862c9c15ac03a))
- return doc hits for Unknown-intent queries instead of empty (Closes #2203) ([#2287](https://github.com/bobmatnyc/trusty-tools/pull/2287)) ([`89ea057`](https://github.com/bobmatnyc/trusty-tools/commit/89ea05763330a56beb4b90876f27c7c3a5b7f6af))

### Changed

- split 3 files under SLOC caps ([#1195](https://github.com/bobmatnyc/trusty-tools/pull/1195)) ([#2289](https://github.com/bobmatnyc/trusty-tools/pull/2289)) ([`60a58e3`](https://github.com/bobmatnyc/trusty-tools/commit/60a58e326c23b211f93b36d50c603982593e1bb1))
- split doctor_checks/ruby/review under 500-SLOC cap ([#1195](https://github.com/bobmatnyc/trusty-tools/pull/1195)) ([#2283](https://github.com/bobmatnyc/trusty-tools/pull/2283)) ([`eeabe56`](https://github.com/bobmatnyc/trusty-tools/commit/eeabe562c20172c8b6f4c9d63618a4bcd8838868))
- release trusty-common 0.22.2 + trusty-mpm 0.19.1 ([#2241](https://github.com/bobmatnyc/trusty-tools/pull/2241)) ([`f7ab5f4`](https://github.com/bobmatnyc/trusty-tools/commit/f7ab5f43c8a5cc41ed4d821e2a53800974e74207))

### Documentation

- add trusty-mpm package metadata + repoint trusty-search CI badge to monorepo ([#2292](https://github.com/bobmatnyc/trusty-tools/pull/2292)) ([`cba43a5`](https://github.com/bobmatnyc/trusty-tools/commit/cba43a5698c03ea611f731b6a5bef0809547a93f))

## [0.32.3] — 2026-07-09

### Changed

- Add crates.io package metadata (keywords/categories/homepage/readme).
- Repoint CI badge to trusty-tools monorepo.

## [0.32.2] — 2026-07-08

### Changed

- re-cut so bundled trusty-embedderd is 0.3.6 (carries #1633 watchdog); no trusty-search source changes vs 0.32.1

## [0.32.1] — 2026-07-07

### Fixed — re-cut with P0 corpus-identity fixes (supersedes 0.32.0)

- **0.32.1 = 0.32.0 versioning + 0.31.1's P0 fixes.** Version 0.32.0 was
  published out-of-band (PR #2209) without corpus-identity hardening. This
  re-cut applies the essential P0 fixes from 0.31.1 to the 0.32.0 version
  line, becoming the latest published version. Consume 0.32.1 instead of 0.32.0.
  
  P0 fixes included (from 0.31.1):
  - **Issues #2203, #1870 (corpus open failure):** failed durable-corpus open no
    longer leaves `semantic`/`graph` falsely reporting `"ready"` (#2203).
  - **Issue #2211 (`defer_embed` premature ready):** `stages.semantic.status`
    no longer flips to `"ready"` prematurely during deferred embedding.
  - **Issue #2179 (HNSW key-migration):** `rewrite_keys_to_relative` (M003
    one-time migration) now genuinely promotes a view-mode store to mutable.

---

## [0.31.1] — 2026-07-07

### Fixed — corpus/status desync bug cluster (issues #2203, #1870, #2211, #2179)

- **#2203 / #1870 (joint root cause): a failed durable-corpus open no longer
  leaves `semantic`/`graph` falsely reporting `"ready"`.** `derive_warm_boot_stages`
  previously threaded `corpus_open_failed` into the `lexical` stage only;
  `semantic` and `graph` were classified purely from `hnsw_snapshot_ready` /
  `graph_node_count` — signals entirely independent of the redb corpus. A
  restored HNSW mmap snapshot (or symbol graph) can load successfully even
  when the redb corpus failed to open (`DatabaseAlreadyOpen` or any other
  open error, #1870), so `/health` and `GET /indexes/:id/status` kept
  reporting `semantic.status: "ready"` while the query hot path's
  `fetch_chunks_for_ids` could never resolve any HNSW hit against the
  unwired corpus — every result was silently dropped at materialisation
  (`search/materialize.rs`), producing HTTP 200 + `results: []` for
  essentially every query (#2203). A corpus-open failure now fails all three
  stages together, and `search_capabilities` correctly advertises no lanes.
- **#2211: `stages.semantic.status` no longer flips to `"ready"` prematurely
  when `defer_embed` is active.** `finish_reindex` called
  `mark_semantic_ready_graph_in_progress` unconditionally right after the
  fast pass, before the deferred background embed pass had even started —
  reporting `"ready"` for the entire duration of the real embedding job.
  Semantic now stays `InProgress` until the deferred pass actually
  completes and marks it `Ready`.
- **#2179 (tech debt): `rewrite_keys_to_relative` (M003's one-time HNSW
  key-migration path) now genuinely promotes a view-mode store to mutable
  instead of just flipping the `is_view` flag**, keeping the flag truthful
  relative to the underlying `usearch::Index` mode.

---

## [0.31.0] — 2026-07-06

### Added — idle watcher suspension (stop watching projects nobody is using)

- **A live index's FSEvents watcher is now suspended after it goes idle, and
  resumes on the next query.** Previously, once an index was warm-booted or
  registered, its OS filesystem watch ran until the index was *deleted* — so a
  host tracking hundreds of registered projects kept hundreds of live watches
  regardless of use, a standing CPU / `fseventsd` cost. Now:
  - A background ticker releases the watcher of any index whose in-memory
    `idle_duration()` exceeds `TRUSTY_WATCH_IDLE_SUSPEND_SECS` (default 900 s;
    `0` disables). This sits above the 300 s chunk-eviction window, so an idle
    index first sheds memory, then — if still dormant — sheds its watcher.
  - The query path re-establishes the watcher on the next query to a suspended
    (or lazily cold-restored) index, then runs a background reconcile
    (git-diff / mtime catch-up, the same logic used at boot) so any edits made
    while the watcher was off are picked up. The query itself is served
    immediately from current in-memory state; suspension is invisible to an
    active user.
- **Side fix:** lazily cold-restored indexes (issue #993) previously never
  started a watcher at all; the wake path now gives them one too.

### Notes

- Memory for idle indexes was already reclaimed by the chunk-eviction ticker
  (`TRUSTY_CHUNKS_IDLE_EVICT_SECS`); this change adds the CPU/watch half.
- No behaviour change when `TRUSTY_DISABLE_WATCHER=1` (watchers never spawn) or
  `TRUSTY_WATCH_IDLE_SUSPEND_SECS=0` (watchers stay hot).

---

## [0.30.0] — 2026-07-06

### Added — self-managed orphan reaping (daemon no longer leaks dead registrations)

- **The daemon now removes orphaned index registrations automatically.**
  Previously, an ephemeral MPM worktree (`.worktrees/<uuid>/`) that was
  registered and then deleted left a dead entry in `indexes.toml` forever:
  warm-boot *detected* the missing `root_path`, logged "run
  `trusty-search prune-orphans`", and skipped it — but nothing ever removed it.
  Over a long-lived daemon these accumulated without bound (a real machine
  reached **485 dead registrations over 26 days**), each holding an idle
  FSEvents watch that pinned macOS `fseventsd` at ~100% CPU / 8 GB RSS.
  Three complementary mechanisms now keep the registry self-healing:
  - **Boot self-heal** — `heal_boot_orphans` runs at warm-boot start and drops
    legacy (non-colocated) registrations whose `root_path` was deleted, so they
    stop being re-read on every boot. Colocated entries are still left to the
    relocation scan.
  - **Runtime reaper ticker** — an hourly background sweep unregisters live
    indexes whose root vanished mid-run. Cadence is tunable via
    `TRUSTY_ORPHAN_REAP_SECS` (`0` disables it).
  - **Ephemeral-dir ignore** — auto-discovery and the colocated rescan now skip
    the `.worktrees/` component, so throwaway worktrees are never
    auto-registered (or FSEvents-watched) in the first place. Explicit
    `trusty-search index <path>` is unaffected.

### Safety

- Orphan reaping only fires when a `root_path` is missing **and its immediate
  parent still exists** — a deleted worktree leaves `.worktrees/` behind (reap),
  while an unmounted external volume takes the whole parent chain with it (spared).
- The automatic reaper **never deletes on-disk index data**, only the
  registration, so a false-positive detection is always recoverable by
  re-registering the path. (The interactive `DELETE /indexes/:id` still removes
  data as before.)

---

## [0.29.1] — 2026-06-25

### Fixed (closes #1711)

- **HNSW shutdown data-loss guard: prevent empty in-memory index from
  overwriting a populated on-disk snapshot.**
  A graceful-shutdown race (background reindex from `reconcile_stale_indexes`
  / commit `fe4c0b28` flushed mid-run on SIGTERM) could cause a
  just-promoted but not-yet-populated `UsearchStore` to call `save()` and
  overwrite a fully-populated on-disk snapshot with 0 vectors.
  The guard now runs **under the same write-lock scope** that owns the save
  (eliminating the TOCTOU window), refuses to proceed when `index.size()==0`
  and the on-disk file is larger than 100 KB, and returns `Ok(())` so
  callers complete shutdown gracefully. A follow-up issue (#1717) tracks
  draining/cancelling in-flight background reindex tasks on SIGTERM and
  guarding catastrophic partial-snapshot shrinks.
- `POPULATED_SNAPSHOT_THRESHOLD_BYTES` promoted to module-level `pub(super)
  const` so tests can reference it without hard-coding a magic literal.
- Regression test `test_save_refuses_to_overwrite_populated_snapshot_with_empty_index`
  rewritten to actually trigger the guard (writes a filler file above the
  threshold, asserts byte-for-byte preservation after `save()` on an empty
  store).

---
## [0.29.0] — 2026-06-24

### Added

- boot-time stale-index reconciliation via git-diff delta reindex (closes #1670) ([#1671](https://github.com/bobmatnyc/trusty-tools/pull/1671)) ([`fe4c0b2`](https://github.com/bobmatnyc/trusty-tools/commit/fe4c0b28d340b19d3ada390925b17305412f96b2))

### Added

- auto-fresh reindex file watcher (closes #1621, refs #1619) ([#1635](https://github.com/bobmatnyc/trusty-tools/pull/1635)) ([`80e247f`](https://github.com/bobmatnyc/trusty-tools/commit/80e247fa8e64f2f701a83500e778cfb4bf5522b5))
- reindex-on-commit git hooks + hook install/uninstall (closes #1620) ([#1622](https://github.com/bobmatnyc/trusty-tools/pull/1622)) ([`6b70579`](https://github.com/bobmatnyc/trusty-tools/commit/6b705792512bc1c7a2d7ef26ba03c470d4c9fc97))
- typeahead endpoint + MCP tool (lexical default, opt-in blended) (closes #1557) ([#1559](https://github.com/bobmatnyc/trusty-tools/pull/1559)) ([`db16554`](https://github.com/bobmatnyc/trusty-tools/commit/db16554bbfb6d5bc1f42f3aeb29bf0c7b71b9510))

### Fixed

- harden WatcherManager spawn (TOCTOU) + real env-gate test (closes #1640, closes #1641) ([#1644](https://github.com/bobmatnyc/trusty-tools/pull/1644)) ([`cd5fd91`](https://github.com/bobmatnyc/trusty-tools/commit/cd5fd91ef6eb7040cc5633e64dff655db15dbc9c))
- make publish.sh monorepo- and redb2-aware (closes #1539) ([#1544](https://github.com/bobmatnyc/trusty-tools/pull/1544)) ([`495dd92`](https://github.com/bobmatnyc/trusty-tools/commit/495dd926b8bcef2834aba725a991d1cd96b59047))
- anchor Makefile sync-ui paths to makefile dir so it works from workspace root (closes #1540) ([#1543](https://github.com/bobmatnyc/trusty-tools/pull/1543)) ([`a54c6aa`](https://github.com/bobmatnyc/trusty-tools/commit/a54c6aa42bb84a45878d9b1225a9635688dd76bf))

---

## [0.26.1] — 2026-06-18

### Fixed (closes #1428)

- **Surface silent reindex failures — termination guard now always logs the
  underlying cause at `error!` to stderr (incl. GPU-OOM) and emits an SSE
  error frame with `fatal:true`.** Previously, any error that caused the
  reindex task to terminate early was swallowed silently: the SSE stream
  closed without an `error` event, leaving the client with no indication of
  what went wrong. Producer `JoinError` is now captured and surfaced;
  `RUST_LOG=debug` tracing added around batch flush/commit for diagnostics.


## [0.26.0] — 2026-06-17

### Added (closes #1373)

- **`trusty-search serve --index <id>` / `--project <path>` pin an MCP session
  to one index.** When pinned, every tool handler defaults an omitted
  `index_id` to the pinned id, and fan-out tools (`search_all` / `grep` without
  `index_id`) scope to the pinned index instead of sweeping every registered
  index. The pinned index is advertised in `tools/list` (its `index_id` becomes
  optional and its description names the default) so the LLM never has to call
  `list_indexes` and guess. `--index` wins over `--project`; `--project`'s id is
  derived via the shared `trusty_common::derive_index_id` (git-root basename).
  Without either flag, behaviour is unchanged — callers must supply `index_id`
  and fan-out sweeps all indexes.

### Changed

- **Index-id derivation is now the single source of truth in `trusty-common`.**
  `detect_project` delegates to `trusty_common::derive_index_id` so trusty-mpm's
  register-and-pin and trusty-search's CLI/MCP paths always agree on the id.

## [0.25.0] — 2026-06-17

### Added (closes #1372)

- **Configurable per-index indexing hygiene + dashboard config API.** Indexing
  hygiene is now per-project config defaults that are overridable per index
  (and editable via the dashboard), rather than hardcoded constants:
  - **Walker** gains `DATA_EXTS` (json/xml/txt/log), a 64 KiB
    `DEFAULT_DATA_FILE_MAX_BYTES` cap for data-ish files, and
    `DEFAULT_EXTRA_SKIP_DIRS` (data/exports/output/reports/snapshots/results).
    `WalkOptions` carries `extra_skip_dirs` + `data_file_max_bytes`; data files
    get the tighter cap while everything else keeps the 1 MiB global cap.
  - **Config + persistence:** `IndexConfig` (`trusty-search.yaml`),
    `ProjectConfig` (`.trusty-search.yaml`), and `PersistedIndex`
    (`indexes.toml`, serde-default for backward compat) all gain the two
    hygiene fields, threaded through `CreateIndexRequest` → handle →
    `WalkOptions`.
  - **New per-index config API:** `GET /indexes/{id}/config` returns the hygiene
    config; `PATCH /indexes/{id}/config` updates the in-memory handle and
    persists to `indexes.toml` (validates inputs, rejecting
    `data_file_max_bytes == 0`).

## [0.24.10] — 2026-06-16

### Added (closes #1365)

- **`trusty-search status [INDEX] --watch`.** `status` now accepts an optional
  positional `INDEX` argument to scope the overview to a single index, plus a
  `--watch` flag that refreshes the status view on an interval for live
  monitoring of daemon + index state.

## [0.24.9] — 2026-06-16

### Fixed (closes #1325)

- **Deep `GET /indexes/{id}/chunks` pagination no longer times out / 502s on
  large indexes.** The endpoint's offset path materialized the entire corpus
  and re-sorted it on every page request (O(N log N) per page), so a deep
  offset (`offset=304000` on a 300k-chunk index) blew past the client / proxy
  timeout and surfaced as a 502 Bad Gateway after ~120 s. Chat / search were
  unaffected.

### Added (closes #1325)

- **Cursor-based pagination for `GET /indexes/{id}/chunks` and the
  `list_chunks` MCP tool.** A new, additive, non-breaking `after` query param
  (the `list_chunks` tool gains a matching `after` arg) pages by chunk `id`
  using an indexed redb B-tree seek (`CorpusStore::chunks_after`) instead of an
  O(offset) scan — each page is O(page) regardless of depth. Send `after=`
  (empty) to start from the first chunk and pass the response's `next_cursor`
  back as `after` to walk forward; `next_cursor` is `null` once the corpus is
  exhausted. The legacy `offset`/`limit` mode is unchanged for back-compat
  (its `next_cursor` is always `null`, since offset ordering — by
  `(file, start_line)` — differs from cursor ordering — by `id`; a cursor walk
  must not be seeded from an offset page). Consumers doing bulk enumeration
  (e.g. trusty-analyze's PR-review static-analysis context) should switch to
  the cursor mode.

## [0.24.8] — 2026-06-16

### Changed (closes #1326)

- **Bumps `trusty-common` to 0.15.3**, which down-levels the benign `timed_out_id=None` embedder-stall WARN to `debug!`, eliminating ~2,800 spurious log lines/day during normal operation.

## [0.24.7] — 2026-06-16

### Changed (closes part of #1318)

- **De-bundled `trusty-console`.** Removed the bundled `trusty-console`
  `[[bin]]` shim and dependency. `cargo install trusty-search` now produces
  `trusty-search` and `trusty-embedderd` only. The console is its own
  single-owner crate — install it with `cargo install trusty-console`. This
  resolves the cargo binary-ownership collision that forced `--force` on
  install / self-`upgrade` (#1262). `trusty-embedderd` is still bundled here
  (single-owner: search is its sole producer).

## [0.24.4] — 2026-06-09

### Fixed

- **Embed-pool sidecar calls isolated from the async executor to prevent
  accept-loop starvation (#1017)** — `embed_batch` calls to the stdio sidecar
  are now dispatched via `tokio::task::spawn_blocking` so they cannot occupy
  async worker threads. Under sustained embed load the executor no longer
  starves the axum accept-loop, eliminating the class of request-timeout
  failures seen in issue #1017.

- **Graceful `admin_stop` without corpus corruption (#829)** — the admin-stop
  endpoint now flushes in-flight writes and closes redb handles before
  signalling the daemon to exit. Previously a `POST /admin/stop` could race
  with an ongoing reindex commit and leave the corpus in an inconsistent state.

- **Non-blocking `canonicalize` in index registration path (#829)** —
  `std::fs::canonicalize` is now wrapped in `tokio::task::spawn_blocking` so
  a slow or unreachable filesystem path no longer stalls the async acceptor
  while resolving symlinks.

- **PID-slot reclamation (#829)** — stale PID lockfiles from previously crashed
  daemon instances are now detected and removed at startup, preventing spurious
  "daemon already running" errors after an unclean shutdown.

---

## [0.24.3] — 2026-06-09

### Fixed

- **#1006 — accept-loop starvation under embed backpressure**
  — Two complementary mitigations close the liveness gap when the embed
  thread pool saturates:

  - **Worker-thread floor raised to 16** — the Tokio runtime is now built
    with an explicit `Builder::new_multi_thread()` using
    `max(available_parallelism, 16)` worker threads. On a 4-core host the
    default `num_cpus` count (≈8) was too low: once eight slots were occupied
    by 30-second sidecar-blocking embed calls the axum accept-loop stalled,
    causing short-timeout `/health` and `/context` connections to fail.

  - **Non-blocking `/health` handler** — `try_current_embedder()` (a new
    `try_read()` accessor on `state_impl.rs`) replaces the previous
    `current_embedder().await`; `sys_metrics.try_lock()` replaces the
    `lock().await` for CPU/RSS sampling. Both fall back gracefully on lock
    contention: embedder info is omitted, last-sampled RSS/CPU atomics are
    returned instead of zeros. Eliminates the 30-second blocking window that
    paralysed the handler when the write lock was held by an active embed run.

  - **Health-metric cache** — `AtomicU64`/`AtomicU32` caches on
    `SearchAppState` store the last-sampled `rss_mb` and `cpu_pct`; the
    fallback path reads these instead of reporting zeros, preventing
    false-alarm monitors that alert on `rss_mb=0` during the rare
    contention window.

  Unit tests added: `health_non_blocking_when_embedder_slot_write_locked`,
  `health_includes_embedder_info_when_ready`,
  `worker_thread_count_at_least_16` (non-tautological: asserts the floor
  formula, not just `max(N,16)>=16`).

---

## [0.24.1] — 2026-06-06

### Fixed

- **#868 — zero-vector guard misfires on all-hash-skipped incremental reindex**
  — `reindex_outcome` now accepts a `skipped_files` count and computes
  `newly_submitted = walked_files - skipped_files`. The `Failed` guard only
  fires when files were actually submitted to the embedder AND produced zero
  vectors. On a warm no-change reindex (all files hash-skipped), zero vectors
  is the expected outcome and the corpus is correctly promoted to `Ready`
  instead of being rolled back to the previous snapshot (closes #868).
- **F2 — deleted-file prune now persists** — the staging corpus was previously
  rolled back whenever the zero-vector guard misfired, discarding the
  deleted-file prune performed earlier in the reindex. With the guard fixed,
  the staging corpus is promoted correctly and the prune result survives.
  No behavior change for genuine embedder failures: those still trigger
  rollback and mark the index `Failed`.

---

## [0.24.0] — 2026-06-06

### Fixed

- **#839 — incremental reindex data-loss carryover** — unchanged chunks are now
  carried from the durable corpus into the staging corpus on every non-force
  reindex, so files that were not re-parsed do not disappear from search results
  after a reindex completes (closes #839, PR #844).
- **#840/#849 — warm-boot opens durable redb corpus** — on daemon restart the
  existing on-disk redb corpus is opened and chunk-hashes loaded immediately,
  so the first reindex after a restart is incremental (only new/changed files)
  rather than a full re-embed; the SSE `start` event now includes a
  `hashes_loaded` field reporting the number of pre-loaded hashes (PR #849).
- **#848 — prune deleted files on non-force reindex** — files that have been
  removed from disk are now pruned from the corpus during a standard (non-force)
  reindex, so the index no longer accumulates stale chunks for deleted files
  (closes #848, PR #854).

### Changed

- **#826 — concurrent CHUNK+EMBED progress bars** — the reindex CLI now shows
  the CHUNK and EMBED phases concurrently with live CPS stats, fixes the
  spurious "Embed 0/1" display, and un-sticks the embedder-ready indicator
  (closes #823, PR #826).
- **#828 — server.rs split** — `service/server.rs` refactored into focused
  submodules under the 500-line cap (closes #799, PR #828).
- **#805 — watcher path normalization** — file-watcher paths are now normalized
  to repo-root-relative before comparison, fixing spurious "file not in index"
  warnings on macOS (PR #805).

---

## [0.23.6] — 2026-06-04

### Changed

- **Finer indexing progress — advance every ~32 chunks** — the reindex
  embed phase now emits `chunk_progress` SSE events at per-wave granularity
  (every `PROGRESS_CHUNK_INTERVAL = 32` chunks minimum) rather than once per
  128-file file-batch. The CLI stats line now shows continuous chunk-count
  movement and live CPS during embedding. Implemented via a new
  `parse_and_embed_files_tracked` API that threads an mpsc channel into
  `embed_chunks_in_batches`; the reindex orchestrator drains per-wave
  notifications and emits intermediate `chunk_progress` events before the
  per-batch `batch` commit event fires. The CLI adds a `chunks_embed_preview`
  atomic that shows in-flight embed progress between authoritative `batch`
  events, reset to 0 on each commit so counts stay correct.

---

## [0.23.5] — 2026-06-04

### Changed (closes #753)

- **Multi-flight pipelined embed feed** — `embed_chunks_in_batches` now
  dispatches up to `TRUSTY_EMBED_INFLIGHT` (default 2, max 4) sub-batches
  concurrently via `futures::stream::buffered` (ordered), eliminating the
  round-trip gap between response-receipt and next-request-send. ANE
  utilisation rises from ~22% to ~60–75%+ at INFLIGHT=2 (~1.4× throughput
  vs single-flight baseline). Zero search-quality impact — same model, same
  vectors, order guaranteed by `buffered`.
- **`DEFAULT_COREML_BATCH_SIZE` raised 32 → 64** — empirical M4 Max sweep
  showed batch=64 peaks at ~83 cps vs ~77 at 32 with no OOM or tripwire
  activity (RSS 369 MB vs 285 MB — both safely under the 4 GB tripwire).
- Requires `trusty-common` 0.14.0 and `trusty-embedderd` 0.3.2.

---

## [0.23.4] — 2026-06-04

### Fixed (closes #747 Fix C + Fix D, closes #750)

- **Per-index endpoints return clean 404 JSON for unknown index id** (closes
  #750) — `/indexes/{id}/search`, `/indexes/{id}/status`,
  `/indexes/{id}/search_similar`, `/indexes/{id}/index-file`,
  `/indexes/{id}/remove-file`, `/indexes/{id}/chunks`,
  `/indexes/{id}/graph`, `/indexes/{id}/graph/stats`, and
  `/indexes/{id}/reindex/stream` previously returned a bare HTTP 404 with
  no body when the index id was not registered, causing clients to fail with
  `error decoding response body`. All per-index routes now return a
  structured `{"error":"unknown index","index_id":"<id>"}` JSON body
  alongside the 404 status so clients can surface "index not found — create
  it with `create_index`" instead of an opaque decode error. A shared helper
  (`unknown_index_response`) ensures every route is consistent.

### Fixed (closes #747 Fix C + Fix D)

- **Forward resolved ONNX batch size to sidecar** (Fix C) — `do_spawn` in
  `LazyEmbedderHandle` now resolves the parent's auto-tuned batch size
  (`TRUSTY_MAX_BATCH_SIZE` / memory-tier autosizing) and forwards it to
  `trusty-embedderd` as `TRUSTY_EMBED_BATCH_SIZE`. On the CoreML path the
  value is capped at `TRUSTY_COREML_BATCH_SIZE` (default 32) to prevent
  oversized unified-memory tensor allocations from triggering macOS jetsam
  SIGKILL. Previously the sidecar always coalesced ONNX calls at its own
  default of 32 regardless of the parent's resolved value.

- **Startup warning for stale `TRUSTY_DEVICE=cpu` on Apple Silicon** (Fix D) —
  After `load_daemon_env()`, the daemon now emits a `tracing::warn!` on stderr
  if `TRUSTY_DEVICE=cpu` is set on an `aarch64-apple-darwin` host. This setting
  disables CoreML ANE acceleration and is almost always a stale workaround from
  the resolved issue #24 (fixed in v0.3.55). The warning includes the
  remediation step (remove the env var from `daemon.env`). No auto-removal.

## [0.23.3] — 2026-06-04

### Fixed (closes #744)

- **Progress UI: correct Files N/total denominator and ETA** — the ticker
  previously read `embed_bar.length()` (initialised to 1) as the total-files
  denominator; ETA was therefore "?" for the entire model-load stall. A new
  shared `AtomicU64 total_files_now` is set from the `walk_complete`/`start`
  SSE events so the denominator is correct from the very first tick.

- **Progress UI: ETA shows "loading model…" during InitializingEmbedder** —
  instead of the misleading "?" during the ONNX/CoreML cold-start, the ticker
  now emits "loading model…" as the ETA string while the `InitializingEmbedder`
  phase is active.

- **Progress UI: cps relabelled "embed/s"** — the per-batch embed throughput
  from `chunk_progress` events is now labelled `N embed/s` to distinguish it
  from a cumulative cold-start rate.

- **Concurrent embedder warm-up** — `spawn_reindex_with_cleanup` now fires a
  background task immediately after the file walk that calls `warm_embedder` on
  the indexer. This triggers the lazy `trusty-embedderd` spawn + ONNX/CoreML
  session init CONCURRENTLY with the hash-cache load and staging setup, so the
  30–60 s model-load cost overlaps with file chunking instead of serialising
  with the first batch. The warm-up is a no-op on already-live daemons and is
  skipped for `lexical_only` indexes. Double-spawn is prevented by
  `LazyEmbedderHandle`'s existing `Arc<Mutex<…>>` single-flight guard.

- **Phase instrumentation** — `spawn_reindex_with_cleanup` now records
  `walk_ms` (time to complete the file scan) and emits a concise per-phase
  timing summary at `tracing::info!` level at the end of every reindex:
  `walk / parse / model_load_approx / embed / bm25 / vector_upsert / kg`.
  `walk_ms` is also included in the SSE `complete` event's `timings` object
  and in the CLI timing breakdown printed after a successful `trusty-search
  index` run.

---

## [0.23.2] — 2026-06-04

### Fixed

- **Shared-channel probe collection — no fast-volume starvation** (review #727
  pass-3 HIGH, issue #723) — `probe_all_volumes` previously iterated pending
  per-volume receivers SEQUENTIALLY: if the first volume's `recv_timeout`
  consumed the full deadline budget, every subsequent receiver got
  `Duration::ZERO` and was wrongly classified as inaccessible — even if its
  probe thread had already finished and sent a result. Fixed by replacing the
  per-volume channel design with a SINGLE shared `mpsc::channel`: all probe
  threads send tagged `(vol_key, sample_path)` results into one channel;
  the collector pulls results in ARRIVAL ORDER until all N volumes report or
  the shared deadline elapses. Fast volumes are now collected immediately
  regardless of spawn order. Total wait ≈ ONE deadline regardless of N;
  `LEAKED_PROBE_THREAD_COUNT` is still incremented once per timed-out volume.
  Regression test: `probe_all_volumes_multi_volume_no_fast_starvation`. (PR #727)

- **Multi-volume starvation regression test** (review #727 pass-3, issue #723)
  — added `probe_all_volumes_multi_volume_no_fast_starvation`: uses injected
  probe delays (2 fast volumes at 5 ms, 1 slow at 250 ms, deadline 50 ms) to
  assert fast volumes are Accessible, only the slow volume is Inaccessible,
  total elapsed < 2 × deadline, and `LEAKED_PROBE_THREAD_COUNT` increments by
  exactly 1. (PR #727)

- **Health-test TOCTOU fix** (review #727 pass-3, issue #723) —
  `health_includes_warmboot_leaked_probe_threads` in `server.rs` previously
  read `leaked_probe_thread_count()` AFTER calling the handler; a concurrent
  serial test incrementing the counter between the handler return and the read
  could produce `expected > resp.field`, causing a spurious failure. Fixed by
  reading the counter BEFORE the handler call and marking the test
  `#[serial_test::serial]` to prevent concurrent counter mutations. (PR #727)

- **Parallel volume probing — bounded warm-boot time** (review #727 finding 1,
  issue #723) — `probe_all_volumes` now spawns ALL per-volume probe threads
  simultaneously and collects their results under a SINGLE shared wall-clock
  deadline. Total warm-boot stall is bounded at ≈ONE deadline regardless of
  how many distinct volumes are being probed (previously N × deadline). Each
  blocked volume still leaks exactly one OS thread; the
  `LEAKED_PROBE_THREAD_COUNT` counter is incremented once per timed-out volume
  as before. (PR #727)

- **Deterministic probe counter tests** (review #727 finding 2) —
  `probe_timeout_increments_leaked_thread_count` no longer restores the global
  `LEAKED_PROBE_THREAD_COUNT` counter via `store(before, ...)` at the end of
  the test. The restore was racy: it could silently roll back increments from
  a concurrent serial test that also touches the counter. The test now asserts
  `after >= before + 1` (monotone growth) which is the correct invariant and
  is deterministic under a multi-threaded runner. (PR #727)

- **Linux volume-key false-positive guard** (review #727 finding 3) —
  `volume_key` now uses an exact string match (`== "Volumes"`) instead of
  `eq_ignore_ascii_case("Volumes")`, and the `/Volumes/<label>` special-casing
  is fully gated behind `#[cfg(target_os = "macos")]`. On Linux, paths like
  `/volumes/...` (lowercase) were previously mis-classified as external macOS
  volume keys, producing spurious warm-boot `TIMED_OUT` warnings. macOS
  behavior is unchanged. (PR #727)

- **Probe deeper index path for TCC detection** (review #727 finding 2, issue
  #723) — the per-volume warm-boot probe now calls `stat` on the representative
  sample index path inside the volume (e.g.
  `/Volumes/SSD1/Projects/myrepo`) instead of the bare volume mount-point root
  (`/Volumes/SSD1`). On macOS, `stat` on the volume root can succeed even when
  TCC denies access to files inside the volume; probing the deeper path is what
  actually detects the TCC-blocked-inside-volume scenario that issue #723
  targets. The once-per-volume design (at most one leaked thread per blocked
  volume) is preserved.

- **Surface leaked probe-thread count in `/health`** (review #727 finding 3,
  issue #723) — a timed-out volume probe now increments a process-global
  `LEAKED_PROBE_THREAD_COUNT` counter and emits a `tracing::warn!` with the
  running total. The counter is exposed in `GET /health` as
  `warmboot_leaked_probe_threads` (integer, always present, zero on healthy
  machines), giving operators visibility into probe thread accumulation on
  launchd-managed daemons that restart repeatedly.

---

## [0.23.0] — 2026-06-03

### Changed

- **redb 4.x + incompatible-corpus backup/rebuild on open** (#702) — index.redb
  and kg.redb are upgraded to redb 4.x. Existing redb 2.x files are detected as
  incompatible, backed up to `*.v2-incompatible`, and rebuilt (reindex triggered
  automatically). Possible multi-minute reindex window on first start after upgrade.

- **TRUSTY_HNSW_MMAP_SERVE (default on)** (#709) — warm-booted HNSW snapshots
  are now served directly from the mmap page cache, significantly reducing RSS.
  Promotion to a heap-resident copy is deferred until the first write. Disable with
  `TRUSTY_HNSW_MMAP_SERVE=0` on NFS/EFS-backed storage where cold page-fault
  latency matters more than RSS.

- **TRUSTY_VECTOR_QUANT (f16/i8)** (#712) — optional vector quantization for new
  HNSW indexes: `f16` (≈2× smaller, small recall cost) or `i8` (≈4× smaller,
  larger recall cost). Requires a forced reindex to take effect on existing indexes.

- **Persistent reindex hash cache** (#662) — content-hash cache for incremental
  reindex is now stored on disk and survives daemon restarts, avoiding unnecessary
  re-embedding on startup.

- **Dashboard auto-start** (#686) — the web UI dashboard auto-starts on first
  daemon launch without requiring a manual `trusty-search ui` invocation.

- **Bulk select/delete/reindex + Documents=0 fix** (#683) — UI and API support
  bulk operations; fixed a regression where new indexes incorrectly reported 0
  documents.

- **GET /indexes?details=true root_path** (#661) — the index list endpoint now
  accepts `details=true` to include `root_path` for each index.

- **Portable-paths fix + migration M004 schema 3→4** (#674) — index paths are
  now stored in a platform-portable form; M004 migration runs automatically on
  first start (non-destructive and idempotent).

> **OPERATOR NOTES:**
> 1. Existing `index.redb` and `kg.redb` files are redb 2.x and will be backed up
>    to `*.v2-incompatible` and rebuilt (reindex) on first start after upgrade.
>    Expect a multi-minute reindex window for large indexes.
> 2. Migration M004 runs automatically, is non-destructive, and is idempotent.

## [0.22.3] - 2026-06-02

### Fixed

- **CUDA arena VRAM OOM prevention (issue #600)** — via trusty-common 0.11.1:
  ORT's BFCArena is now configured with `arena_extend_strategy = kSameAsRequested`
  and an explicit `gpu_mem_limit` (default 12 GiB, tunable via
  `TRUSTY_GPU_MEM_LIMIT_BYTES` / `TRUSTY_GPU_MEM_LIMIT_MB`). Eliminates VRAM OOM
  on 16 GB Tesla T4 GPUs without requiring the `TRUSTY_MAX_BATCH_SIZE=32` workaround.

- **Accurate `/health` provider reporting (issue #604)** — the `provider` field in
  `/health` responses now reports the actual ORT execution provider in use (CUDA,
  CoreML, CPU) rather than always reporting CPU.

- **Non-destructive reindex with atomic swap (issue #603)** — `POST
  /indexes/:id/reindex` now builds a new corpus in a temporary database and swaps
  it atomically on completion, so the existing index stays fully searchable while
  the rebuild runs. Partial or failed reindex jobs no longer corrupt the live index.

- **Portable data paths and migration (issue #602)** — data-directory paths stored
  in persisted index metadata are now normalised at restore time so indexes survive
  machine renames, home-directory changes, and cross-machine copy. A forward
  migration updates stale absolute paths automatically.

- **Non-empty index validation (issue #601)** — the daemon now rejects a reindex
  swap if the freshly built corpus contains zero chunks, preventing an accidental
  wipe of a healthy index caused by a transient file-system or embedder failure.

---

## [0.18.0] - 2026-05-28

### Changed

- **Reduced default redb page-cache ceiling from 512 MB to 64 MB** (#329).
  Empirical profiling showed the actual redb working set for the trusty-tools
  corpus (23,513 chunks) is ~87 MB: a 512 MB cap run peaked at 557 MB RSS while
  an 8 MB cap run peaked at 470 MB — a difference of exactly 87 MB. The 512 MB
  ceiling was massively over-provisioned. The new 64 MB default captures the full
  working set with ~27 MB of headroom for B-tree internal nodes and future corpus
  growth, without the 33% indexing speed penalty observed at 8 MB (where I/O
  pressure becomes the bottleneck). Peak RSS during `--force` reindex of the
  trusty-tools corpus drops from 571 MB (v0.17.0 baseline) to 518 MB median
  (3-run distribution: 515/518/522 MB) — a 53 MB / 9.3% reduction with
  negligible timing impact (+1.6%, within noise). Override via
  `TRUSTY_REDB_CACHE_MB=<MB>` env var if needed.

### Performance

- See `docs/trusty-search/regression-testing/v0.18.0-redb-cap-reduction-cert-2026-05-28.md`
  for full cert numbers (3-run peak RSS distribution and reindex time comparison).

### Notes

- This is the B.2 quick-win from #329. The deferred B.1 (eliminate doc_terms),
  B.3 (lazy chunk LRU), and B.5 (posting compression) optimizations are tracked
  in the #329 follow-up work.
- Warm reindex is unchanged (empirically free — see profiling doc §9 M2).
- The `TRUSTY_REDB_CACHE_MB` env var override was already present; no API change.

---

## [0.17.0] - 2026-05-27

### Added

- **Issue #313 — Stage-1-minimal (`skip_kg`) mode.** A new additive flag
  `skip_kg: bool` on `PersistedIndex`, `IndexHandle`, and `IndexConfig` lets
  operators permanently suppress the Phase 3 Knowledge Graph rebuild for a
  specific index without disabling the embedder / vector search.

  **Three surfaces (D3):**
  - CLI: `trusty-search index --no-kg`
  - YAML: `skip_kg: true` in `trusty-search.yaml`
  - Env: `TRUSTY_NO_KG=1` (machine-wide default applied at `POST /indexes`)

  **Orthogonality (D1):** `skip_kg` and `lexical_only` are independent flags.
  Both can be set simultaneously. `lexical_only` suppresses Stages 2 and 3;
  `skip_kg` suppresses Stage 3 only, leaving vector embeddings intact.

  **503 contract (D2):** `GET /indexes/:id/call_chain` returns a structured
  503 JSON error `{ "error": "kg_unavailable", "reason": "skipped_by_config",
  "index": "…" }` when `skip_kg=true`. Callers must handle this status and
  not treat it as an index-absent 404.

  **Warm-boot:** on daemon restart, indexes with `skip_kg=true` have their
  graph stage initialised as `Skipped` rather than `Pending`, so no spurious
  KG-rebuild attempt is triggered.

  **Performance savings (per index):** ~50–100 MB heap (symbol graph), ~400 ms
  per reindex (tree-sitter extraction pass). Recommended for large
  documentation-only or generated-code sub-indexes in polyrepos.

---

## [0.16.0] - 2026-05-27

### Changed

- **Issue #315 — Lazy `trusty-embedderd` spawn with single-flight + optional
  idle shutdown.** `trusty-search start` no longer spawns the `trusty-embedderd`
  subprocess at daemon boot. Instead, a `LazyEmbedderHandle` is armed at
  startup and the child process starts on the first call to `embed` or
  `embed_batch` (reindex, hybrid search, `context_inference`). For
  `lexical_only` deployments with no semantic workloads the sidecar is never
  spawned, saving ~123 MB RSS.

  **Startup log change:** the boot log now contains
  `"embedderd supervisor armed, deferred spawn enabled"` instead of the
  previous "spawning sidecar" message. The first embed request logs
  `"LazyEmbedderHandle: first embed request — spawning trusty-embedderd"`.

  **Single-flight guarantee:** concurrent first callers serialise on an
  internal `Mutex`; exactly one spawn attempt is made regardless of how many
  embed calls arrive simultaneously.

  **Optional idle shutdown** (`TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS`, default
  `0` = disabled): when set to a non-zero value, the sidecar is killed after
  that many seconds of inactivity and the spawn gate is reset so the next
  embed request triggers a fresh spawn. Useful for `lexical_only` deployments
  that occasionally run a reindex.

  **Escape hatches unaffected:**
  - `TRUSTY_EMBEDDER=in-process` — no supervisor, no change.
  - `TRUSTY_EMBEDDER=http://...` or `unix://...` — no spawn, no change.
  - Binary discovery (`TRUSTY_EMBEDDERD_BIN`, PATH) still runs at daemon boot
    and fails fast if the binary is missing, preserving the existing install-hint
    error for misconfigured deployments.

  ```bash
  # Arm idle-shutdown for a lexical_only deployment:
  TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS=300 trusty-search start
  ```

---

## [0.15.1] - 2026-05-27

### Added

- **Issue #314 — `--no-auto-discover` flag and `TRUSTY_NO_AUTO_DISCOVER` env
  var for `trusty-search start`.** When either is set, the post-hydration
  auto-discovery scan (which walks `scan_paths` and indexes any unregistered
  project) is skipped entirely. The daemon starts with only the indexes already
  present in `indexes.toml` or registered at runtime.

  Precedence: CLI flag > env var > default (auto-discover enabled).

  Useful for CI/CD environments that must not discover arbitrary repositories,
  when the scan-paths tree is very large, or when reproducible startup
  behaviour is required.

  ```bash
  # Suppress auto-discovery via flag:
  trusty-search start --no-auto-discover

  # Suppress via env var (e.g. in a systemd unit or launchd plist):
  TRUSTY_NO_AUTO_DISCOVER=1 trusty-search start
  ```

---

## [0.15.0] - 2026-05-27

### Added

- **Issue #317 — Three-phase reindex progress bar (Walking → Chunking →
  Embedding).** The CLI reindex progress bar now shows file enumeration
  explicitly instead of several silent seconds before the first bar appeared.
  A single `ProgressBar` is reused across all three phases — the bar resets
  its position to 0 and updates its label at each phase boundary, "quickly
  filling to 100% then restarting" exactly as requested:

  - **Walking files…** — the daemon emits a new `walk_complete` SSE event
    after the file-system walk finishes. The bar fills instantaneously (the
    walk is synchronous on the daemon; the event arrives the moment it's done).
  - **Chunking…** — the `start` event (emitted immediately after
    `walk_complete`) triggers this brief label while the daemon begins the
    parse/embed pipeline. On large repos this handoff is visible for a fraction
    of a second before the first `batch` event arrives.
  - **Embedding chunks…** — the first `batch` event flips the bar into this
    phase and it fills as batches arrive, exactly as the old `ParseEmbed` phase
    did. For `lexical_only` indexes the embed phase is skipped; the bar stays
    on **Chunking** (there are no `batch` events for BM25-only indexes).

  **Daemon side:** a new `walk_complete` SSE event is emitted before the
  existing `start` event. Shape: `{"event":"walk_complete","total_files":1155}`.
  Old CLI clients that don't recognise `walk_complete` simply ignore it and
  wait for `start` — fully backward-compatible. New CLI clients talking to an
  old daemon (no `walk_complete`) fall back to the legacy two-phase flow
  (`start` → Embedding) automatically.

  **Decision on chunk+embed split (3 phases vs 2):** the daemon's pipelined
  orchestrator fuses parse+embed per batch — there is no clean "all chunks,
  then all embeds" split. `Chunking` is therefore a synthetic brief phase
  (the label shown between `walk_complete` and the first `batch` event, which
  is typically under one second). `Embedding` covers the rest of the pipeline
  exactly as the old `ParseEmbed` variant did. This matches Option 2 from the
  design spec and delivers the three visible phase labels the user asked for.

- **Bundled install** — `cargo install trusty-search` now produces **both**
  `trusty-search` and `trusty-embedderd` binaries from a single command.
  A second `[[bin]]` entry in `trusty-search/Cargo.toml` delegates to the
  `trusty-embedderd` library crate (`trusty_embedderd::run()`), so the
  sidecar binary is built and installed alongside the search daemon with
  zero extra steps. The standalone `cargo install trusty-embedderd` still
  works for advanced users who want only the embedding daemon.

  **Upgrade action (users coming from Phase 2):** simply run:
  ```
  cargo install trusty-search --locked --force
  ```
  No separate `cargo install trusty-embedderd` required.

### Changed (BREAKING)

- **#110 Phase 2 — `trusty-embedderd` is now a required runtime dependency.**
  When `TRUSTY_EMBEDDER` is unset, `trusty-search start` auto-spawns
  `trusty-embedderd --stdio` as a supervised child process and communicates via
  piped stdin/stdout (JSON-RPC 2.0). The child is restarted automatically on
  crash (up to `TRUSTY_EMBEDDERD_MAX_RESTARTS`, default 5) and is killed when
  the parent exits (via `kill_on_drop`).

  **BREAKING:** If `trusty-embedderd` is not found on PATH and
  `TRUSTY_EMBEDDERD_BIN` is unset, `trusty-search start` now **exits with an
  error** rather than silently falling back to in-process embedding. This is a
  deployment error — the sidecar architecture is a core design commitment, not
  an optional feature.

  **Upgrade action required:** install both binaries in one command:
  ```
  cargo install trusty-search --locked
  ```
  `cargo install trusty-search` now installs `trusty-embedderd` automatically —
  no second install command needed (bundled install, see above).
  To run without the sidecar (CI, debugging), set `TRUSTY_EMBEDDER=in-process`
  explicitly. The in-process path is an escape hatch, not a default.

### Added

- New `service/embedder_supervisor.rs` façade module: `SupervisorConfig` (with
  `from_env()` / `into_common()`), `locate_embedderd_binary()`, and
  `default_socket_path()`.
- Four `TRUSTY_EMBEDDER` modes: `auto`/unset (default stdio-sidecar),
  `in-process`, `http://...`, `unix:/path`.
- New `UdsEmbedderAdapter` for the `unix:` transport mode.
- New `SlotEmbedderAdapter` for the stdio-sidecar default: reads through the
  supervisor's `Arc<RwLock<Arc<dyn EmbedderClient>>>` slot so crash-restart
  swaps are transparent to all call sites.
- Integration test file `tests/embedder_supervisor_e2e.rs` with 7 `#[ignore]`-
  tagged lifecycle tests (spawn, batch, concurrency, crash-restart, empty batch,
  bit-identical, bad-path).
- New environment variables:
  - `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS` (default 30)
  - `TRUSTY_EMBEDDERD_RESTART_BACKOFF_MAX_SECS` (default 60)
  - `TRUSTY_EMBEDDERD_MAX_RESTARTS` (default 5)
  - `TRUSTY_EMBEDDERD_BIN` — explicit path to the binary (overrides PATH search)

- **Schema migration framework.** Daemon startup now auto-migrates existing
  redb indexes when the schema version changes between releases. Migrations are
  non-blocking — the daemon serves queries at the pre-migration schema quality
  while each per-index task runs in the background. The schema version is
  persisted in a new `_meta` redb table after each successful migration step
  (crash-safe: a crash before the version write triggers a retry on next
  startup; idempotent `apply` implementations make retries safe).
  Set `TRUSTY_DISABLE_MIGRATIONS=1` to skip auto-migrations (debugging /
  one-off restore scenarios).

- **Migration M001: per-`pub const`/`pub static` Rust re-chunking (issue #143).**
  Indexes created before v0.11.1 had one `ChunkType::Code` chunk per Rust file
  instead of one `ChunkType::Constant` chunk per `pub const`/`pub static`
  declaration. M001 re-indexes every affected Rust file on first startup after
  upgrade, bringing those indexes up to v0.11.1 search quality. Idempotency is
  guaranteed by a "has Constant chunks?" pre-check; a regex pre-filter
  (`\bpub\s+(const|static)\b`) skips files that have no qualifying declarations
  without incurring the ~10 ms/file tree-sitter parse cost.

---

## [0.14.0] — 2026-05-27

### Added

- **`--data-dir <PATH>` flag on `trusty-search start`** (with `TRUSTY_DATA_DIR` env
  var) — overrides the platform default data directory for redb index storage,
  PID/port lockfiles, and `indexes.toml`. Enables multiple isolated daemon
  instances on the same machine; each instance gets its own data dir, binds its
  own port, and has no knowledge of the others.

  This flag was the key enabler for the Stage-1 cert methodology (issue #281):
  launching a fresh isolated daemon with `--data-dir /tmp/ts-stage1-cert` and
  a `HOME` override to suppress auto-discovery let us measure a clean reindex
  against a known-empty data dir without touching the production daemon on 7878.

  ```bash
  # Launch isolated cert daemon on a different port with its own data dir
  HOME=/tmp/ts-cert-home RUST_LOG=info trusty-search start \
      --data-dir /tmp/ts-stage1-cert \
      --port 7980 \
      --foreground
  ```

  The env var form is convenient for CI and container deployments:
  ```bash
  TRUSTY_DATA_DIR=/ci/search-data trusty-search start
  ```

  See `docs/trusty-search/regression-testing/v0.14.0-stage1-cert-2026-05-27.md`
  for the Stage-1 certification run that motivated this feature (issue #281).

---

## [0.12.1] — 2026-05-26

### Changed

- **Internal dep refactor (no behaviour change).** The `trusty-embedder-client`
  crate dependency has been removed. `EmbedderClient`, `RemoteEmbedderClient`,
  `EmbedRequest`, and `EmbedResponse` are now re-exported from
  `trusty_common::embedder_client` (feature `embedder-client`). All call sites
  updated from `trusty_embedder_client::` to `trusty_common::embedder_client::`.
  The remote-embedder opt-in path (`TRUSTY_EMBEDDER=http://...`) is fully
  functional and unchanged.

---

## [0.12.0] — 2026-05-26

### Added

- **#110 Phase 1** **Optional remote embedder via `TRUSTY_EMBEDDER` env var.**
  Set `TRUSTY_EMBEDDER=http://127.0.0.1:7890` to route all embed calls to a
  running `trusty-embedderd` instance instead of running ONNX in-process.
  Default behaviour (unset, `local`, or `in-process`) is unchanged.
  The startup log now always prints `embedder: in-process` or
  `embedder: remote <url>` so operators can confirm the active mode.

  New companion crates (v0.1.0, MIT):
  - `trusty-embedder-client` — `EmbedderClient` trait + JSON/HTTP wire types,
    `InProcessEmbedderClient` (default), and `RemoteEmbedderClient`
  - `trusty-embedderd` — standalone daemon that loads `AllMiniLML6V2(Q)` once
    and serves `POST /embed` + `GET /health` (clap CLI + axum HTTP, stderr logging)

---

## [0.11.1] — 2026-05-26

### Added

- **#143** `ChunkType::Constant` chunks per `pub const` / `pub static` Rust declaration.
  The Rust tree-sitter chunker now emits one `Constant` chunk per top-level public
  constant/static, with `function_name = Some(<identifier>)` (e.g. `BRUSILOV_EPOCH`).
  Previously a file containing only `pub const` declarations produced a single whole-file
  `Code` chunk with null `function_name`, making every constant invisible to symbol-name
  queries and the Definition-intent boost. Phase 1 covers Rust only; Python /
  TypeScript / Go / Java follow-up noted via TODO comment in the chunker.
- **#142** SCREAMING_SNAKE_CASE pattern in `QueryClassifier` — queries that are a
  single ALL_CAPS_WITH_UNDERSCORES identifier (e.g. `MAX_BATCH_SIZE`, `BRUSILOV_EPOCH`,
  `KIKUCHI_MAX_DEPTH`) now classify as `Intent::Definition` instead of `Unknown`.
  This was a gap in the priority chain: `SNAKE_IDENT_RE` matched lowercase snake_case
  but not SCREAMING_SNAKE; `ACRONYM_HINT_RE` fired on ALL_CAPS tokens *inside*
  multi-word queries but not on a whole-query constant name.

### Fixed

- **#142 + #143** Together these two fixes unblock the Definition-intent boost (#122)
  for constant lookups: the classifier correctly recognises SCREAMING_SNAKE queries,
  and the corpus now has per-constant chunks with non-null `function_name` for the
  structural lane to surface.

---

## [0.11.0] — 2026-05-26  **BREAKING**

### Removed

- **#152 / #145 PROVENANCE-ONLY decision** — Louvain community detection and
  `community_cohesion` ranking have been deleted. Empirical data showed the KG
  ranking lane lost Hit@1 by 16.7 pp vs semantic-only on KG-targeted queries
  (7/18 vs 10/18). The symbol-graph infrastructure is preserved — `get_call_chain`
  and `search_kg` MCP tools continue to work.

  BREAKING CHANGES:
  - `CodeChunk.community_id` field removed from schema (read tolerance preserved
    via `#[serde(default)]` — existing serialised chunks are tolerated on
    deserialise).
  - Post-RRF reranker no longer applies `community_cohesion` blending. The
    `meta.graph_scoring` and `meta.community_cohesion` fields are gone from
    search response JSON.
  - `GET /indexes/:id/communities` and `GET /indexes/:id/communities/:symbol`
    endpoints return 404 (removed, not deprecated).
  - `spawn_community_detection` removed from the reindex pipeline.

  Deleted components:
  - `src/core/community.rs` — entire Louvain implementation (673 lines)
  - `src/core/indexer/graph_score.rs` — `GraphScorer` / centrality bonus table (309 lines)
  - `SearchAppState::graph_scorer()` and `invalidate_graph_scorer()` methods
  - `GraphScorerCache` type alias and `spawn_community_detection` reindex task
  - `CodeChunk::community_id` field
  - `GET /indexes/:id/communities` and `GET /indexes/:id/communities/:symbol` endpoints
  - `meta.graph_scoring` and `meta.community_cohesion` fields from search response

  Migration notes for callers:
  - `CodeChunk` serialisations with `community_id` are tolerated (ignored on
    deserialise via `#[serde(default)]`). No schema migration required.
  - Old redb community tables (`KG_COMMUNITIES_TABLE`, `kg_symbol_community`)
    remain defined in `corpus.rs` for migration tolerance; they are no longer
    written or read by the active search path.
  - Remove any code polling `meta.graph_scoring` or `meta.community_cohesion`
    from search responses.
  - Remove any calls to the `/communities` or `/communities/:symbol` endpoints.

---

## [0.10.0] — 2026-05-25

### Added

- **#138** **Per-lane MCP tools — push intent classification to the LLM.**
  Four new MCP tools — `search_lexical`, `search_semantic`, `search_kg`,
  `search_all` — let the calling LLM pick the right lane combination
  instead of relying on the server-side regex intent classifier.
  - `search_lexical` — BM25 + grep only, ripgrep-equivalent latency.
    Always available.
  - `search_semantic` — BM25 + HNSW via RRF, no KG. Requires Stage 2
    (`vector`) on the index.
  - `search_kg` — BM25 + HNSW + KG expansion, forced ON. Requires Stage 3
    (`kg`).
  - `search_all` — full hybrid (lexical + semantic + KG), adaptive
    routing. Polymorphic: with `index_id` it's per-index hybrid (ticket
    spec); without, it falls back to legacy cross-project fan-out
    (issue #10) for back-compat.

  The legacy `search` tool stays as a back-compat alias for the
  per-index full hybrid. The MCP `tools/list` response now surfaces
  five lane-related search tools.

  When a per-lane tool is called against an index whose prerequisite
  stage isn't `Ready`, the daemon returns a structured `STAGE_NOT_READY`
  error (JSON-RPC code `-32010` or, via `tools/call`, `isError: true`
  with `_meta.error_code = "STAGE_NOT_READY"`). The error carries the
  full `current_stages` snapshot and a `suggested_tools` retry hint so
  the LLM can pick a fallback without a second status probe.

  `SearchStage` gains `Semantic` and `Graph` variants alongside the
  existing `Lexical`. The search dispatcher routes each variant to its
  fixed lane combination: `Lexical` skips HNSW + KG; `Semantic` runs
  BM25 + HNSW but skips KG; `Graph` forces KG expansion even on
  Definition-intent seed queries. `stage = None` keeps the legacy
  adaptive routing.

  Tool descriptions follow the ticket's authoring guide (when-to-use
  hook, fit/don't-fit examples, cost class, failure-mode hint) and
  carry `examples` arrays in their JSON schemas to nudge LLM tool
  selection. The classifier and per-stage gating remain in place as
  defensive fallbacks for non-MCP HTTP callers.

### Changed

- The `search_all` MCP tool is now polymorphic: when invoked with an
  `index_id`, it dispatches the per-index full hybrid (matching the
  #138 spec); when invoked without one, it preserves the legacy
  cross-project fan-out behaviour. Callers using either form keep
  working without code changes.

---

## [0.9.2] — 2026-05-25

### Fixed

- **#122** Definition boost regresses Hit@1 on function-name queries with
  descriptor / string-literal matches. The struct-definition boost added in
  v0.8.x (#117) covered `Struct`/`Enum`/`Class`/`Trait`/`TypeAlias` chunks
  but deliberately excluded `Function`/`Method` because we assumed the
  `inject_entity_exact_match` lane would carry function-name queries. The
  synthetic-corpus baseline (#123) reproduced a clean failure for Q04
  `BRUSILOV_EPOCH`, where a usage site (`calibration.rs`) out-ranked the
  canonical declaration (`constants.rs`) across all three search modes.

  The fix extends `apply_score_adjustments` to also apply
  `STRUCT_DEFINITION_BOOST` (2.0×) to `Function`/`Method` chunks whose
  `function_name` matches a query token. The chunk_type filter is the
  natural defense against the JSON-descriptor false-positive case (a
  `Constant` chunk containing `"get_call_chain"` as a string literal in an
  MCP tool descriptor): JSON-descriptor chunks are typed `Constant` or
  `Statement`, not `Function`, so they are never boosted.

  Four regression tests pin the new behavior:
  `test_function_definition_boost_surfaces_function_over_string_literal_usage`,
  `test_method_definition_boost_fires`,
  `test_function_boost_skipped_on_conceptual_intent`, and
  `test_function_boost_no_op_when_function_name_missing`.

---

## [0.9.1] — 2026-05-25

### Fixed

- **#135** Warm-boot stages restoration — fixes silent BM25-only fallback on
  existing indexes. The v0.9.0 staged-pipeline refactor introduced a regression
  in the daemon's warm-boot path: every index restored from `indexes.toml`
  came back with `stages = Pending` for lexical / semantic / graph, regardless
  of what was on disk. Because the search handler now derives
  `search_capabilities` from `stages` (not the legacy top-level `status`), the
  hybrid pipeline was silently disabled on every fully-indexed registered
  project until the operator force-reindexed.

  The fix inspects each index's on-disk artifacts after warm-boot:
  `corpus.chunk_count()` (lexical readiness), `hnsw.usearch` presence
  (semantic readiness), and the rehydrated symbol graph's `node_count()`
  (graph readiness). A `lexical_only` index forces semantic + graph to
  `Skipped` regardless of on-disk state. An index with `chunk_count == 0`
  but a registered entry is treated as mid-reindex recovery (lexical →
  `InProgress`) so the next reindex resumes via the hash-skip path.

  No schema change: the existing on-disk artifacts are authoritative, so
  `indexes.toml` did not need a `stages_marker` field. Existing daemons
  pick up the fix on the next restart with no migration step.

---

## [0.9.0] — 2026-05-25

### Added — staged-pipeline (Phase 1)

- **#109 (Phase 1)** Staged indexing pipeline — initial cut. The reindex
  pipeline now exposes per-stage progress so searches can run as soon as
  the lexical lane (Stage 1) is ready, without blocking on the embedder
  (Stage 2) or symbol-graph build (Stage 3).

  - **Status surface.** `GET /indexes/{id}/status` gains two additive
    fields (back-compat preserved):
    - `stages: { lexical: …, semantic: …, graph: … }` carrying per-stage
      `status` (`pending` | `in_progress` | `ready` | `skipped`),
      timestamps, and counters.
    - `search_capabilities: ["bm25", "literal", "exact_match", …]`
      growing as each stage flips to `ready` (`+ ["vector"]` when
      semantic ready, `+ ["kg"]` when graph ready).
    The legacy top-level `status` field is unchanged for existing API
    consumers.

  - **Search handler graceful degradation.** The handler now consults
    `search_capabilities` (not the top-level `status`) to decide which
    lanes to run. Searches during a reindex hit only the BM25 lane until
    the embedder catches up — the response carries
    `meta.search_capabilities` so clients can show "lexical-only" badges
    or retry once the semantic lane lands.

  - **`?stage=lexical` query param.** Per-query opt-in to Stage-1-only
    routing even on a fully-indexed index. Useful for
    grep-replacement use cases that don't want semantic noise.

  - **`--lexical-only` CLI flag and `lexical_only: true` API field.**
    Permanent opt-out from Stage 2 and Stage 3 at index-create time.
    The index stays at `status: indexed_lexical` forever; the reindex
    pipeline skips the embedder entirely. Persisted to `indexes.toml`
    so the choice survives daemon restarts. Useful for callers who
    explicitly want a "daemonized ripgrep" without the embedder
    overhead.

  - **Backpressure stub.** Search calls ping a per-index
    `tokio::sync::Notify` so the background Stage-2 task can yield
    briefly. Phase-2 work will tune the policy.

  Out of scope for Phase 1 (deferred to Phase 2): Stage 3 (Louvain) /
  KG-edge resolution async split — they remain in the synchronous
  reindex tail; file-watcher debouncing; full backpressure tuning.

  Pinned by `service::reindex::tests::stage_1_completes_and_search_works_before_embedding`,
  `lexical_only_index_never_runs_stage_2`,
  `search_capabilities_grows_as_stages_complete`, and the per-stage
  registry tests in `core::registry::tests::stage_status_*`.

### Changed

- **`CodeIndexer`** gains a `parse_files_only` method that mirrors
  `parse_and_embed_files` but skips the ONNX embed step entirely. Used
  exclusively by the `lexical_only` reindex path so a BM25-only index
  never pays the embedder's session-arena cost. Existing callers are
  untouched.
- **`SearchQuery`** gains an optional `stage: Option<SearchStage>`
  field. Defaults to `None` so existing callers see no behaviour
  change; setting `Some(SearchStage::Lexical)` forces the
  Stage-1-only lane routing.
- **`PersistedIndex`** gains a `lexical_only: bool` field with
  `#[serde(default)]` so legacy `indexes.toml` files load as `false`
  (full pipeline). Only explicit-`true` is written to disk to keep
  the on-disk format compact.

---

## [0.8.3] — 2026-05-25

### Fixed
- **#118** `mode=text` searches no longer return silently empty result
  sets. The walker's `include_docs` default flipped from `false` to
  `true`: prose docs (`*.md`, `*.mdx`, `*.rst`, `*.txt`, `*.adoc`) and
  `CHANGELOG*` / `LICENSE*` / `NOTICE*` files (with extensions) are now
  indexed alongside source. The per-mode hard filter
  (`is_allowed_for_mode`) is the single source of truth for which file
  types each mode returns — code-mode results never include `.md` chunks
  because the post-RRF filter rejects them, regardless of what the
  walker indexed.

  Migration: an `indexes.toml` entry written by v0.8.2 (where
  `include_docs = false` was the default and omitted via
  `skip_serializing_if`) now deserialises as `true` under v0.8.3 —
  `mode=text` searches start working on the next daemon restart with no
  explicit migration step. Indexes that PERSISTED an explicit
  `include_docs = false` (e.g. via `trusty-search.yaml`) keep their
  opt-out. Pinned by
  `service::persistence::tests::include_docs_defaults_true_and_round_trips`.

  The file watcher (`watch_loop`) follows the new default so live `.md`
  edits flow into the index too; the v0.8.2 `is_default_doc_excluded`
  guard there was removed.

  Acceptance pinned by
  `service::walker::tests::test_issue_118_acceptance_walks_both_source_and_docs`
  (walk side) plus the existing
  `core::indexer::tests::test_mode_filter_code_returns_only_source` /
  `test_mode_filter_text_returns_only_prose_and_named_docs` (search side).
- **#117** Definition-intent searches now surface struct/enum/class/trait
  declarations above usage sites. On the v0.8.1 benchmark the query
  `HNSW vector similarity search` placed `hnsw_store.rs` at rank 8 behind
  `retrieval.rs` and `mmr.rs` because the BM25 lane couldn't distinguish
  "file mentions HNSW many times" from "file IS the HNSW declaration". Two
  layered fixes:
  - #119's classifier upgrade routes the query to `Definition` (was
    `Unknown`), which already demotes docs and runs the grep lane.
  - The post-RRF reranker (`apply_score_adjustments`) now multiplies the
    score of any `Struct`/`Enum`/`Class`/`Trait`/`TypeAlias` chunk by
    `STRUCT_DEFINITION_BOOST = 2.0` when the chunk's `function_name`
    contains (case-insensitive) at least one query token. Substring
    rather than exact match so `HnswStore`/`hnswstore` matches the
    `hnsw` token; `is_struct_definition_chunk_type` enforces that only
    declaration-shaped chunks qualify (free code and methods don't).

  Acceptance pinned by `test_struct_definition_boost_surfaces_struct_over_usage`:
  a corpus with one Struct declaration (`HnswStore` in `hnsw_store.rs`)
  and three usage chunks now ranks the declaration in top-3 for the
  canonical query.
- **#119** `QueryClassifier` now recognises three additional query shapes
  that were silently returning `intent: "Unknown"` on the v0.8.1
  grep-equivalency benchmark — keeping the existing intent-aware lane
  weighting, RRF balance, and effective-mode override dormant on 12 of
  14 real queries. The new rules:
  - **Single `snake_case` identifier** (e.g. `apply_archive_downrank`,
    `is_default_doc_excluded`, `get_call_chain`, `bm25_search`) →
    `Definition`. Token must be the whole query and must contain at
    least one underscore so a bare `foo` is not pulled into the rule.
  - **ALL-CAPS acronym hint** (e.g. `HNSW`, `BM25`, `RRF`, `ORT`, `API`,
    `LRU`) anywhere in the query → `Definition`. These almost always
    refer to a struct, module, or type name in the codebase, so routing
    them to Definition lets the structural lane surface the canonical
    declaration over usage sites. This also closes #117 (see below).
  - **≥4-word natural-language query with no identifier tokens** (e.g.
    `axum middleware concurrency limiter`,
    `Louvain community detection modularity`,
    `redb persistence write transaction`,
    `embed batch async worker pool`) → `Conceptual`. Lower bar than the
    existing 6-word `LONG_NL_RE` so short concept queries also route to
    the vector lane.

  Benchmark impact: ≥13/14 of the canonical queries now classify as
  non-`Unknown` (was 2/14). Pinned by
  `core::classifier::tests::test_canonical_benchmark_at_least_12_of_14_classified`.

---

## [0.8.2] — 2026-05-25

### Fixed
- **#100 follow-up** Clarified the `reindex complete:` daemon log line so a
  hash-skip-only run no longer looks like a walker → chunker regression. The
  log now includes `indexed_new=` (files that actually re-chunked this run,
  derived as `indexed - skipped`) alongside the existing counters. Previously
  a second reindex of an unchanged workspace logged `files=N chunks=0` —
  textually identical to a hypothetical walker bug that yields paths but
  drops them — so operators kept misreading the fast path as a failure
  (extensive investigation in the v0.8.1 issue thread). The same
  `indexed_new` field is now surfaced on the reindex `complete` SSE event so
  external callers (CLI, dashboard, open-mpm) read the same signal.

### Added
- New end-to-end integration test `reindex_persists_chunks_end_to_end` in
  `service::reindex::tests` that runs the FULL pipeline (walker → chunker →
  corpus) twice against a staged tempdir. The first reindex asserts
  `total_chunks > 0`, `chunk_count() > 0`, and that a search for a unique
  function name returns a chunk whose `file` field equals the canonical
  `lib.rs` path. The second reindex asserts `total_chunks == 0` AND
  `skipped == 1` — pinning the hash-skip fast path so the next bisection
  doesn't waste another round chasing a non-existent walker bug. The
  walker-only unit tests added in v0.8.1 catch the walker yield but not the
  chunker / corpus end of the pipeline; this test closes that gap.

### Internal
- `apply_successful_commit` and `emit_complete_event` derive `indexed_new`
  from the existing `indexed` and `skipped` counters — no new tracked state.

---

## [0.8.1] — 2026-05-25

### Fixed
- **#100** Walker now honours `.gitignore`. Previously the walker used
  `walkdir` directly, which ignores all VCS-aware ignore files; combined with
  the per-index chunk budget (`TRUSTY_MAX_CHUNKS`, auto-tuned from the memory
  policy), this caused silent partial-index failures where a gitignored
  subtree (e.g. `claude-mpm-patch/` full of minified bundles) dominated or
  exhausted the budget before the walker reached the actual project source.
  The walker now delegates to the `ignore` crate — the same engine ripgrep
  uses — and respects `.gitignore`, `.git/info/exclude`, the global git
  ignore, `.ignore`, `.rgignore`, and parent-directory ignore files. The
  hardcoded `SKIP_DIRS` / `should_skip_path` filters still apply as
  defence-in-depth for projects without a `.gitignore` (closes #100).

### Added
- **#100** `respect_gitignore` opt-out for indexes that intentionally walk a
  gitignored / vendored subtree. The flag rides on `WalkOptions`, `IndexConfig`
  (`trusty-search.yaml`), `IndexHandle`, `PersistedIndex` (with serde default
  for back-compat with existing `indexes.toml` files), and the
  `POST /indexes` `respect_gitignore` request field. Default `true` so every
  existing caller picks up the fix automatically without a wire change.
- **#100** `walk_truncated_by_budget` (boolean) and `chunks_dropped_by_cap`
  (count) surfaced in `GET /indexes/:id/status` and the reindex `complete` SSE
  event. Non-zero ⇒ the index is incomplete because the per-index chunk cap
  was reached during the walk; operators previously had no way to distinguish
  a clean index from one whose tail was silently dropped. Defaults to
  `false` / `0` for indexes warm-booted from disk that haven't been reindexed
  since the daemon started.

### Internal
- New `ignore = "0.4"` direct dependency in `crates/trusty-search/Cargo.toml`
  (previously a transitive dep via globset / notify).
- `CommitTimings.chunks_dropped_by_cap` plumbs the per-batch cap-drop count
  from `core::indexer::ingest` up through `service::reindex` to
  `ReindexProgress`.
- 4 new walker unit tests pin the behaviour:
  `test_walker_honors_gitignore`, `test_walker_respects_disable_flag`,
  `test_walker_honors_dot_ignore`, `test_walker_still_skips_hardcoded_dirs`.

---

## [0.3.57] — 2026-05-21

### Changed
- Granular per-phase progress for `trusty-search index` / `reindex`. The live
  progress display now carries a phase label on its header line
  (`Connecting → Parsing & embedding files → Done`) and the stats line shows
  embedding throughput (`<N> cps`) and a file-derived ETA. The post-reindex
  timing breakdown is reorganised into five named phases — Parse/chunk, Embed,
  Upsert vectors, BM25 index, Knowledge graph — and now includes the
  vector-upsert timing. Progress draws to **stderr** only and is suppressed
  entirely when stdout is not a TTY (piped / redirected output).

---

## [0.3.56] — 2026-05-21

### Fixed
- **#127** `TRUSTY_INDEX_MEMORY_LIMIT_MB` auto-tune raised from 40% to 75% of system RAM. The old 40% fraction yielded only a ~52 GB ceiling on a 128 GB host, but large repos (e.g. 114k chunks) peak at ~76 GB RSS during reindex on Apple Silicon — the pipeline hit the limit and skipped batches, leaving the index incomplete. 75% of RAM gives the transient indexing pipeline enough headroom while still reserving 25% for the OS and other processes. The `TRUSTY_INDEX_MEMORY_LIMIT_MB` env override is unchanged; the startup log now reports "75% of RAM".
- **#128** Batch HNSW upsert no longer silently drops a whole 128-file batch when one embedding fails. `UsearchStore::upsert_batch` now screens each vector for NaN / infinity / all-zero (degenerate-for-cosine) components and isolates per-item `add` failures: the offending chunk id is logged at `warn`, its key-map entry is rolled back, and the remaining vectors index normally. The call only returns `Err` when *every* vector fails (a systemic problem).

---

## [0.3.36] — 2026-05-15

### Added
- **#122** Branch-aware scoring: `branch_files` request field boosts chunks from the current branch by a configurable multiplier (default 1.5×, clamped to `[1.0, 3.0]`); results carry `on_branch: bool`; when `branch_files` is absent, the daemon shells out to `git merge-base` + `git diff --name-only` to derive the file list automatically

### Fixed
- **#121** Embedder init hang: ORT initialization now runs on a blocking thread with a configurable timeout (`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS`); a timeout surfaces as an error state rather than hanging forever
- **#120** `MEMORY_LIMIT_MB` recomputed as 25% of system RAM instead of a fixed tier cap; `TRUSTY_MEMORY_LIMIT_MB` still overrides

### Changed
- Makefile: `CLOSES` variable support in `patch` target; surgical daemon stop in `deploy` (PID lockfile + `pkill -x`) instead of broad pattern match; `kill` before deploy prevents OOM during compile; `launchctl unload` in deploy target prevents dual-daemon OOM
- Workflow: `closes #N` now required in all resolution commits

---

## [0.3.35] — 2026-05-14

### Fixed
- **#119** CoreML jetsam crash on Apple Silicon (via trusty-embedder v0.1.5 bump)
- **#118** `DELETE /indexes/:id` now persisted to `indexes.toml` so removals survive daemon restart
- Daemon now detaches from terminal when started without `--foreground`, fixing crash when the parent tmux session is killed
- ORT batch size default lowered from 200 MB/slot estimate; clamp changed to `[8, 64]` to prevent 94 GB reindex spikes

### Changed
- `TRUSTY_DEVICE` persisted to `daemon.env` so `--device cpu` survives daemon restarts
- Makefile: `deploy` target added with `CARGO_BUILD_JOBS=2` to prevent OOM kills; `cargo install` removed from `patch` target

---

## [0.3.34] — 2026-05-13

_(version bump only; internal release pipeline fix)_

---

## [0.3.33] — 2026-05-13

### Added
- OpenRPC `rpc.discover` endpoint exposed via trusty-mcp-core helpers
- `SearchMcpService` implements `ServiceDescriptor` (#115)
- Migration script for mcp-vector-search → trusty-search

### Fixed
- **#117** `serve --http` no longer clobbers the daemon's `http_addr` discovery file
- **#116** tree-sitter upgraded to 0.26 for direct linking compatibility with open-mpm
- **#114** glibc 2.34 compatibility for CUDA builds on Amazon Linux 2023
- Test flakiness in file-watcher test on macOS (stray tmpdir events)

### Changed
- trusty-mcp-core bumped to v0.1.1 for OpenRPC support
- trusty-embedder bumped to v0.1.4 for bundled-ort support

---

## [0.3.32] — 2026-05-12

### Fixed
- **#117** `serve --http` flag no longer overwrites the daemon's HTTP address discovery file, preventing the CLI from connecting to the wrong process

---

## [0.3.31] — 2026-05-12

### Added
- **#112** Index context inference and smart fan-out routing: queries against unknown or multi-index contexts are routed to the best-matching indexes automatically
- **#113** Runtime CUDA auto-detection with GPU batch size tuning: when a CUDA-capable GPU is detected, `TRUSTY_MAX_BATCH_SIZE` is auto-bumped to 512; set `TRUSTY_MAX_BATCH_SIZE_EXPLICIT=1` to keep a manually configured value

---

## [0.3.30] — 2026-05-12

### Added
- **#110** `POST /search` fan-out endpoint: search across all registered indexes in a single call, results merged by RRF score
- **#111** `path_filter` field on index registration: restrict which file paths are indexed for a given `IndexId`
- **#91** Classifier extended to match leading-acronym identifiers (`BM25Index`, `IOError`, `URLParser`)

---

## [0.3.29] — 2026-05-12

### Fixed
- `colored::Colorize` import gated to macOS only, fixing compilation on Linux

---

## [0.3.28] — 2026-05-12

### Changed
- **#97** Extracted 52 functions from `main.rs` into `commands/` modules for improved maintainability
- **#98, #109** Extracted helpers in `build.rs` and `spawn_reindex` into focused async helpers
- **#98** Reindex phases extracted into focused async helpers
- **#103** `symbol_graph` helpers extracted to reduce cyclomatic complexity
- **#101, #104** Replaced `unwrap`/`panic`/`process::exit` with proper error handling throughout

### Tests
- **#99** Unit tests added for CLI command handlers and daemon-guard paths

---

## [0.3.27] - 2026-05-12

### Fixed
- **#87** macOS SIGKILL on binary replace: `trusty-search start` now exits with an error if a daemon is already running; `make install` and `make patch` stop the daemon before reinstalling the binary
- **#82** Memory limit enforcement during reindex: tier-based hard caps on `TRUSTY_MAX_BATCH_SIZE` env-var overrides (Medium=64, Large=128, XLarge=256) prevent RSS spikes from misconfigured batch sizes; existing background RSS poller confirmed active
- **#89** ORT ONNX arena pre-allocation: confirmed mitigated by `with_arena_allocator(false)`; tier hard caps add defense-in-depth

### Improved
- **#88** Intent classifier now recognises domain-term Definition queries: PascalCase/CamelCase identifiers, and standalone "definition"/"interface"/"schema"/"type"/"enum"/"model" trigger Definition intent
- **#91** Compound noun classifier: CamelCase compound noun queries (e.g. "QueryClassifier intent classification") now route to Definition intent instead of Unknown
- **#92** Definition-intent ranking: `.md`/`.toml`/`.json`/`.yaml` files scored at 0.5× in RRF fusion for Definition intent only; source files rank first for symbol lookups
- **#94** KG expansion: results merged by score before `take(top_k)`; `hybrid+kg` match_reason now surfaces on large indexes

---

## [0.1.46] — 4 indexing speed optimizations

### Performance
- **INT8 quantized model**: switch fastembed model to `AllMiniLML6V2Q` (INT8 quantized); same 384-dim output, ~30% faster ONNX inference
- **Batch upsert**: accumulate HNSW vectors across all chunks in a reindex pass and call a single `UsearchStore::upsert_batch` instead of N individual inserts; eliminates per-chunk lock overhead
- **Split lock** (`parse_and_embed_files` / `commit_parsed_batch`): parsing + embedding now runs outside the write lock; the write lock is held only for the final redb + HNSW commit, enabling higher concurrency
- **Batch size 512**: increase ONNX batch size 256 → 512 for better GPU/NEON/AVX2 saturation
- Combined target: **< 2 min on a 14k-file repo** (down from ~2–4 min after v0.1.34)

---

## [0.1.45] — multi-line progress + blue-green verify + incremental index

### Added
- **Multi-line progress display**: `indicatif::MultiProgress` shows concurrent bars — one per active reindex stream — plus a summary line with aggregate `chunks/s`
- **Blue-green verify**: after a reindex completes, a lightweight verification pass confirms the new HNSW index answers a canary query before swapping the live handle; prevents silent corruption on large repos
- **Incremental index flag** (`--incremental`, default on): skips files whose sha2 fingerprint matches the stored value even across daemon restarts; `--force` still triggers a full rebuild

---

## [0.1.44] — async HTTP server in trusty-common

### Added
- `trusty-common`: `server` module with `with_standard_middleware` (axum-server feature) and `daemon_http_client` helper
- `trusty-search-service`: `build_router` uses `with_standard_middleware`
- `main.rs`: all daemon HTTP call sites use `trusty_common::server::daemon_http_client`

---

## [0.1.43] — HTTP timeouts (fix status hang)

### Fixed
- Add 2s connect / 5s request timeouts to all daemon HTTP calls via `daemon_client()` helper; `status`, `health`, `doctor`, `query`, and `reindex` now fail fast with a clear error instead of hanging when the daemon is not running

---

## [0.1.42] — status/health unified + doctor command

### Added
- `status` and `health` are now aliases for the same `run_status()` handler; output shows daemon version, port, and per-index chunk counts
- `trusty-search doctor`: 6-check diagnostic (daemon liveness, model cache, data-dir writability, stale lockfile, empty indexes, port reachability) with colored ✓/⚠/✗ output
- `doctor --fix`: auto-repairs stale lockfile and empty indexes via `run_reindex` with progress bar; exits 1 on any error

---

## [0.1.41] — `index` primary command + indicatif progress bar

### Added
- `trusty-search index [PATH] [--name <id>] [--force]`: auto-registers the index if absent, skips if already indexed, `--force` triggers full reindex; replaces the awkward `init` + `reindex` two-step
- `indicatif` progress bar during reindex: `⟳ Indexing {id} [████░░] {pos}/{len} files — {eta} remaining`; updates on each SSE batch event, finishes with chunk count and elapsed time
- `register_index_with_daemon()` and `fetch_chunk_count()` helpers shared between `Init` and `Index` commands
- `init` and `reindex` preserved as backward-compatible aliases

---

## [0.1.40] — wire shared crates throughout

### Refactored
- `ui.rs`: replace inline OpenRouter HTTP client with `trusty_common::openrouter_chat` (~50 lines removed)
- All three shared crates (`trusty-mcp-core`, `trusty-embedder`, `trusty-common`) fully wired into every consumer
- Pin shared crates to public git tags on `bobmatnyc/trusty-common` (v0.1.0); remove in-tree copies (net −985 LOC)

---

## [0.1.39] — exclude minified JS/build dirs from indexing

### Added
- `should_skip_path()`: skips `*.min.js/css`, `*.bundle.js`, `*.chunk.js`, hashed bundles, binary extensions, files > 1 MB
- `should_skip_content()`: heuristic minification detection for `.js/mjs/cjs` (< 5 lines with any line > 500 chars)
- `SKIP_DIRS`: `node_modules`, `dist`, `build`, `target`, `.git`, `__pycache__`, `.next`, `.nuxt`, `.svelte-kit`, `vendor`, `.gradle`, `.m2`, `coverage`, `.nyc_output`
- Reindex emits SSE `"skip"` event with `reason:"minified"` for content-skipped files
- 14 new tests covering all skip patterns

---

## [0.1.38] — shared crates (trusty-mcp-core, trusty-embedder, trusty-common)

### Added
- `trusty-mcp-core`: `McpRequest`/`McpResponse`/`JsonRpcError`, error code constants, `run_stdio_loop` generic async stdio handler, CORS/Trace axum helpers
- `trusty-embedder`: `Embedder` trait, `FastEmbedder` with LRU cache + persistent model cache dir, `EMBED_DIM=384`, `MockEmbedder` for tests, `embed_one` helper
- `trusty-common`: `bind_with_auto_port`, `resolve_data_dir`/`cache_dir`, `ConcurrentRegistry<K,V>`, `init_tracing`, `maybe_disable_color`
- All three registered in workspace; 163 tests passing

### Refactored
- Adopt shared crates and delete inlined equivalents; `trusty-search-core::embed` becomes a thin facade over the shared `Embedder` trait
- Daemon port binding goes through shared async helper; `main.rs` uses `init_tracing`/`maybe_disable_color`

---

## [0.1.37] — daemon early-exit + model cache

### Fixed
- `is_already_running()` checks lockfile before `FastEmbedder::new()` so "another daemon running" exits in < 1 ms instead of after an 86 MB model download

### Added
- `model_cache_dir()` resolves `~/Library/Caches/trusty-search/models/`; model downloads once and loads from disk on all subsequent daemon starts
- `serial_test` on embed tests prevents `hf_hub` lock-file races in parallel test runs

---

## [0.1.36] — HTTP ↔ MCP functional parity

### Added
- Four missing MCP tools added for full HTTP endpoint coverage:
  - `delete_index` ← `DELETE /indexes/:id`
  - `reindex` ← `POST /indexes/:id/reindex`
  - `index_status` ← `GET /indexes/:id/status`
  - `chat` ← `POST /chat` (OpenRouter proxy)
- `test_tools_list_complete` asserts HTTP/MCP parity; 151 tests passing

---

## [0.1.35] — Svelte admin UI + MCP stdio server

### Added
- **Web management UI** served at `GET /ui`:
  - Collections panel: list/create/delete indexes, reindex with live SSE progress
  - Search panel: single and cross-collection hybrid search, `match_reason` badges, compact/full snippet toggle
  - Chat panel: OpenRouter-backed conversational Q&A (gated by `OPENROUTER_API_KEY`)
  - Admin panel: daemon info, per-file index/remove ops, danger zone
  - Static assets embedded at compile time via `include_dir`
- `POST /chat` endpoint proxies to OpenRouter with search context injection
- `DELETE /indexes/:id` endpoint
- `trusty-search ui` subcommand: start daemon + open browser
- **MCP stdio JSON-RPC server** (full JSON-RPC 2.0 over stdin/stdout, protocol 2024-11-05):
  - `initialize` handshake, `notifications/initialized` suppressed correctly
  - `tools/list`: all 6 tools (`search_code`, `index_file`, `remove_file`, `list_indexes`, `create_index`, `search_health`)
  - `tools/call`: MCP-spec content envelope with `isError` flag
  - Graceful shutdown on stdin EOF; errors to stderr only

---

## [0.1.34] — 4× faster indexing

### Performance
- Eliminate 452 symbol-graph rebuilds per reindex: `index_files_batch_no_rebuild` defers graph rebuild to once at completion
- `resolve_callee` O(N×S) linear suffix scan replaced with O(1) hash lookup using precomputed simple-name → `NodeIndex` map
- Batch size 32 → 128 for better ONNX saturation
- `drain` RawChunk corpus instead of cloning (saves ~115k allocations per reindex)
- Expected reduction on large monorepos: ~46 min → 2–4 min

---

## [0.1.33] — hot BM25/HNSW/LRU fixes + CLI stubs

### Fixed
- **Bug A**: Wire `FastEmbedder` + `UsearchStore` in `create_index_handler`; HNSW now actually stores and returns vector results
- **Bug B**: Replace per-query BM25 rebuild with persistent `Arc<RwLock<Bm25Index>>` maintained incrementally at index time; search is O(df_i) not O(corpus)
- **Bug C**: LRU embedding cache now deduplicates across requests (was masked by Bug B)

### Added
- `status` CLI: daemon health + per-index chunk counts
- `query` CLI: `POST /indexes/:id/search` with ranked output or `--json`
- `init` now calls `POST /indexes` on the daemon (fixes misleading "Registered" message)

---

## [0.1.32] — convert command

### Added
- `trusty-search convert project|all`: migrate indexes from mcp-vector-search by reading `.mcp-vector-search/config.json` files
  - `convert project`: git-style upward discovery from CWD
  - `convert all`: scans `~` at depth 6, skipping noise dirs
  - `--dry-run`: preview without contacting the daemon
  - `--concurrency`: bounds parallel migrations via `tokio::Semaphore`
  - Idempotent: existing indexes detected via daemon `{created: false}` response

---

## [0.1.31] — large codebase performance

### Performance
- `CodeIndexer::index_files_batch`: parses N files in parallel via rayon, embeds all chunks in 256-chunk ONNX batches, takes corpus write lock once per batch
- Incremental hash skip: files whose content hash matches the previous reindex are skipped; new SSE events: `"skip"`, `"batch"` (with `chunks_per_sec`), `"complete"` now carries skipped count
- `UsearchStore::with_capacity_hint`: tunes HNSW (connectivity=32, expansion_add=128, expansion_search=64) when expected chunk count > 50k
- `.gradle`/`.groovy`/`.kts`/`.mjs`/`.cjs` added to `SOURCE_EXTS`; Java/Gradle build dirs pruned from walker

---

## [0.1.30] — start/stop CLI

### Added
- `trusty-search start`: starts the HTTP daemon (replaces `daemon`)
- `trusty-search stop`: reads PID from fs4 lockfile, sends SIGTERM, polls up to 5s for port file to disappear

---

## [0.1.29] — reindex + SSE progress streaming

### Added
- `walker::walk_source_files`: walkdir-based, skips `.git`/`target`/`node_modules`/etc.
- `POST /indexes/:id/reindex`: spawns background reindex task with optional `{root_path}` body
- `GET /indexes/:id/reindex/stream`: SSE endpoint emitting `start`/`progress`/`complete`/`error` events with replay buffer for late subscribers
- `trusty-search reindex [PATH]` CLI: connects to SSE stream, renders live percentage/file progress
- `trusty-search add <PATH>`: walks directories and indexes every source file match
- `trusty-search remove <FILE>`: calls `/indexes/:id/remove-file`
- `trusty-search list`: calls `/indexes` and renders registry

---

## [0.1.28] — SCIP ingest interface

### Added
- SCIP ingest interface with `CodeEntityIndex` trait and `from_refs` constructor ([#24])

---

## [0.1.27] — ONNX NER gated

### Added
- ONNX NER for doc comment NLP entity extraction, gated by model file presence ([#23])

---

## [0.1.26] — ConceptCluster k-means

### Added
- `ConceptCluster` entities via fastembed + linfa k-means ([#22])

---

## [0.1.25] — complexity metrics

### Added
- Complexity and code quality metrics per chunk ([#32])

---

## [0.1.24] — search_similar

### Added
- Code-to-code similarity search and `search_similar` MCP tool ([#31])

---

## [0.1.23] — git blame integration

### Added
- Git blame integration per-chunk with temporal decay scoring ([#30])

---

## [0.1.22] — benchmark harness

### Added
- Benchmark harness: MRR@5 and Recall@10 evaluation ([#25])

---

## [0.1.21] — canonical facts table

### Added
- Canonical facts table with provenance tracking and HTTP query API ([#26])

---

## [0.1.20] — MMR diversity

### Added
- MMR (Maximal Marginal Relevance) diversity pass after RRF fusion ([#28])

---

## [0.1.19] — entity-match RRF lane

### Added
- Entity-match RRF lane for exact symbol name queries ([#20])

---

## [0.1.18] — KG rich edge types

### Added
- Knowledge Graph CALLS/IMPORTS/INHERITS/CONTAINS edges derived from chunk AST data ([#33])

---

## [0.1.17] — virtual_terms in BM25

### Added
- Populate `virtual_terms` from entities and append to BM25 documents for enriched lexical matching ([#19])

---

## [0.1.16] — intent-gated KG traversal

### Added
- Intent-gated KG traversal with `EdgeKind` score multipliers ([#18])

---

## [0.1.15] — EntityExtractor Phase A

### Added
- `EntityExtractor` Phase A: structural entities (functions, classes, imports) ([#17])

---

## [0.1.14] — CodeChunk extended fields

### Added
- Extend `CodeChunk` with `chunk_type`, `calls`, `inherits_from`, `complexity_score`, `chunk_depth` ([#29])

---

## [0.1.13] — BM25 three-pass tokenizer

### Added
- Three-pass BM25 tokenizer with camelCase and snake_case splitting ([#27])

---

## [0.1.12] — QueryClassifier entity keywords

### Added
- Extend `QueryClassifier` with entity-type keyword recognition ([#21])

---

## [0.1.11] — RawEntity + EdgeKind schema

### Added
- Canonical `RawEntity` schema and `EdgeKind` enum ([#16])

---

## [0.1.10] — CI + Dependabot

### Added
- GitHub Actions CI workflow and Dependabot config ([#9])

---

## [0.1.9] — daemon + graceful shutdown

### Added
- Daemon with PID lockfile (fs4), auto-port binding, graceful shutdown ([#8])

---

## [0.1.8] — MCP server

### Added
- MCP server with stdio and HTTP/SSE transport ([#7])

---

## [0.1.7] — FileWatcher

### Added
- `FileWatcher` with notify-debouncer-mini, 500ms debounce, fsevent backend ([#6])

---

## [0.1.6] — SymbolGraph KG expansion

### Added
- Build `SymbolGraph` from tree-sitter parse output; wire KG expansion (callers_of/callees_of) into the query pipeline ([#5])

---

## [0.1.5] — AST chunker + entity extraction

### Added
- Replace sliding-window chunker with tree-sitter AST-aware chunker ([#4])
- Initial `EntityExtractor` ([#17])

---

## [0.1.4] — search pipeline

### Added
- `CodeIndexer::search` end-to-end: HNSW + BM25 + RRF fusion ([#3])

---

## [0.1.3] — CLI redesign with auto-detection

### Added
- Project auto-detection and clean CLI help structure ([#14])

---

## [0.1.2] — UsearchStore HNSW wiring

### Added
- Wire `UsearchStore` to real usearch HNSW `Index` for add/search/remove ([#2])

---

## [0.1.1] — FastEmbedder implementation

### Added
- `FastEmbedder` with fastembed-rs + LRU cache ([#1])

---

## [0.1.0] — initial scaffold

### Added
- Workspace scaffold: `trusty-search-core`, `trusty-search-service`, `trusty-search-mcp`, CLI binary
- Query classifier (regex-based intent detection)
- BM25 lexical index (ported from open-mpm)
- `IndexRegistry` with `DashMap` + `Arc<RwLock<CodeIndexer>>`
- axum router skeleton

[Unreleased]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.36...HEAD
[0.3.36]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.35...v0.3.36
[0.3.35]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.34...v0.3.35
[0.3.34]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.33...v0.3.34
[0.3.33]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.32...v0.3.33
[0.3.32]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.31...v0.3.32
[0.3.31]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.30...v0.3.31
[0.3.30]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.29...v0.3.30
[0.3.29]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.28...v0.3.29
[0.3.28]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.27...v0.3.28
[0.3.27]: https://github.com/bobmatnyc/trusty-search/compare/v0.3.26...v0.3.27
[0.1.46]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.45...v0.1.46
[0.1.45]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.44...v0.1.45
[0.1.44]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.43...v0.1.44
[0.1.43]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.42...v0.1.43
[0.1.42]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.41...v0.1.42
[0.1.41]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.40...v0.1.41
[0.1.40]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.39...v0.1.40
[0.1.39]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.38...v0.1.39
[0.1.38]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.37...v0.1.38
[0.1.37]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.36...v0.1.37
[0.1.36]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.35...v0.1.36
[0.1.35]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.34...v0.1.35
[0.1.34]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.33...v0.1.34
[0.1.33]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.32...v0.1.33
[0.1.32]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.31...v0.1.32
[0.1.31]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.30...v0.1.31
[0.1.30]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.29...v0.1.30
[0.1.29]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.28...v0.1.29
[0.1.28]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.27...v0.1.28
[0.1.27]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.26...v0.1.27
[0.1.26]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.25...v0.1.26
[0.1.25]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.24...v0.1.25
[0.1.24]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.23...v0.1.24
[0.1.23]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.22...v0.1.23
[0.1.22]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.21...v0.1.22
[0.1.21]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.20...v0.1.21
[0.1.20]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.19...v0.1.20
[0.1.19]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.18...v0.1.19
[0.1.18]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.17...v0.1.18
[0.1.17]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.16...v0.1.17
[0.1.16]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.15...v0.1.16
[0.1.15]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.14...v0.1.15
[0.1.14]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.13...v0.1.14
[0.1.13]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.12...v0.1.13
[0.1.12]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.11...v0.1.12
[0.1.11]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.10...v0.1.11
[0.1.10]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.9...v0.1.10
[0.1.9]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.8...v0.1.9
[0.1.8]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/bobmatnyc/trusty-search/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/bobmatnyc/trusty-search/releases/tag/v0.1.0
