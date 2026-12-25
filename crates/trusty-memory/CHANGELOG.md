# Changelog

All notable changes are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

---

## [1.2.0] — 2026-12-27

### Breaking

- This minor release breaks the public API of 1.1.3. The project's internal numbering policy allows that (docs/reference/semver-gate.md). The changes that can affect your code are listed here (Refs #14232).
- `HealthResponse` has two new public fields, `embedder` and `text_index`. A struct literal that names every field, or a pattern without `..`, no longer compiles.
- `PromptLogEntry` has a new public field, `recut_previews`. A struct literal that names every field, or a pattern without `..`, no longer compiles.
- `ErrorKind` has a new variant, `UnauditedRemoval`. An exhaustive `match` on `ErrorKind` must handle it.
- The chat tool `recall_memories` returns an object with `results` instead of a bare list.

### Added

- `memory_list` takes an optional boolean `hide_retired` (default `false`). When `true`, the list leaves out every drawer a later write to its Tier C slot retired (the drawer carries a `superseded-by` marker), applies the filter before `limit`, and the reply carries `hide_retired: true`. A daemon without the argument ignores it and omits that field, so the echo tells a caller the filter ran. Without the argument the list is unchanged and still shows retired drawers, which stay stored and readable by id (Refs #13432).
- The daemon socket serves `memory.drawer_get {palace_id, drawer_id}`, which reads one drawer by id from the palace's durable store, so a drawer past `memory_list`'s page limit is still found. It answers `{palace_id, drawer_id, found, drawer}`: `found: false` means the palace opened and holds no such drawer, for example after a forget. An unparsable id (`-32602`), an absent palace (`-32004`) and any failure to read the palace or the row are errors, never `found: false`. It is not an MCP tool, so `tools/list` is unchanged (Refs #13438).
- Every `memory_recall` and `memory_recall_deep` hit now carries `palace_id`, the palace that holds the drawer: the searched palace for its own hits, and the rulings palace for a ruling folded in from `TRUSTY_MEMORY_RULINGS_PALACES`. The field is on every row, superseded rows and `max_bytes`-truncated responses included, and uses the same name as `memory_recall_all` rows. A hit whose source palace cannot be established is left out of the response and logged, never labelled with the searched palace (Refs #13536).
- `memory_recall` and `memory_recall_deep` responses now carry `resolved_palace`, the canonical id of the palace searched after alias resolution. It is the `palace_id` the searched palace's own hits carry. `palace` still echoes the name the caller sent (Refs #13550).
- `load-dynamic` feature: the binary dlopen()s ONNX Runtime from `ORT_DYLIB_PATH` instead of linking the prebuilt archive (glibc 2.38+). Release builds it as the `x86_64-linux-al2023` and `aarch64-linux-al2023` assets, which run on glibc 2.34. The default build is unchanged (#13712).
  - The `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` release assets are unchanged: they bundle ONNX Runtime and need no `ORT_DYLIB_PATH`.
- `engine::retrieval::exact_lookup_configured` says whether `TRUSTY_MEMORY_EXACT_LOOKUP` turns exact lookup on in this process, so a program that opens a palace itself decides as the daemon does (Refs #14232).
- `memory.health` reports `embedder`, the model and precision that are loaded (`null` while none is), and `text_index`, whose state is `off`. Reading them loads no model. `trusty-memory doctor` has a "recall state" row with both, taken from the running daemon, and warns when an open palace has memories that could not be read (Refs #14232).
- The memory engine can look up an exact issue number (`#5290`, `PR 5290`) or name (`fuse_bm25_into_recall`, `x86-64`) in every live memory of a palace, so the memory that holds it reaches the answer even when the vector search misses it. It is off by default. Set `TRUSTY_MEMORY_EXACT_LOOKUP=1` for the daemon, call `PalaceHandle::set_exact_lookup` for one opened palace, or set `RecallRequest::exact` for one call. The new functions `recall_with_report` and `recall_with_report_across_palaces` also say how many memories hold each term and whether anything could not be checked. With the switch off, recall is unchanged (Refs #14232).
- With exact lookup on, `memory_recall`, `memory_recall_deep`, `memory_recall_all`, the chat and the prompt hook return the memory that holds a number or name of the question, also after demotion, the rulings, `min_score` and the size limit. Such a row carries `exact_match` and is exempt from `min_score`. A new `text_search` field gives the state (`ok`, `partial` or `failed`), the counts for each number or name, and a `note` in one sentence, so "the search found no memory that holds it" and "not every memory could be checked" are never the same answer. `memory_recall_all` that could search no palace says `failed`. A name of more than 128 bytes is not looked up, and `skipped` names it. `memory_recall` and `memory_recall_deep` take an optional `literals` list. With the switch off these answers do not change (Refs #14232).
- The prompt hook looks up the numbers and names of the full prompt, cuts the preview of a match around it, and prints one line when it has something to say. With `TRUSTY_MEMORY_EXACT_LOOKUP` on in the hook's own environment, that line is "Memory search did not answer this turn." after a failed or late search; with it off the hook prints what it printed before (Refs #14232).
- The hook log keeps the usual preview of a memory that was shown cut around a match, so the backfill report counts it (Refs #14232).

### Fixed

- A drawer removed by `memory_forget`, `memory.drawer_delete`, a library `forget`, `palace reclaim --apply`, the health probe or a dream pass now gets an audit record that names its caller (`mcp`, `http`, `hook`, `health_probe`, `maintenance` or `library`) beside the drawer id, palace, time and reason, and `trusty-memory palace deletions <palace>` lists user forgets with a `caller=` field. For these removals, nothing is removed when the record cannot be written; see the entry for #14232. Two cases are not covered. The sweep of expired memories at palace open removes first and records afterwards, so a failed record leaves a removal without one. A stored row that is missing from the palace's memory table is removed without a record, and the answer is "not found". User-forget records hold no drawer content (Refs #13235).
- A forget whose deletion record cannot be written no longer loses the memory. For a memory in the palace's memory table, the daemon now writes the record to `maintenance_deletions.jsonl` before it removes anything, for `memory_forget`, `memory.drawer_delete`, `palace reclaim --apply`, the health probe and the dream passes; for a split memory it writes the records of all parts first. If the record cannot be written, nothing is removed and the error starts with "nothing was removed". So when the record is refused, `tm memory import --refresh` is right to say that nothing changed, and a new run after the repair works. After a timeout, a lost reply or an error that comes after the removal, it can still say that nothing changed although the old memory is gone. While the journal cannot be written, no memory can be forgotten. If a removal fails after its record was written, `palace deletions` lists a memory that still exists (Refs #14232).
- `palace reclaim` no longer selects trusty-code turns. It chose them by their prompt text (for example "say hi"), and a user's own turn is saved in the same shape. `palace reclaim --apply` reports a `fixture_drawer` item on an older reviewed list and does not touch it (Refs #14285).
- The drawer removal step of `palace reclaim --apply` never deletes a complete export. After an error it reads the store back, and the printed report and the trash manifest say whether the drawer is removed, still there or unknown, and where the export is. Before, an error after the removal deleted the only copy (Refs #14285).
- The drawer removal step exports the parts of a split memory too, each to `<part id>.json` beside the export of the head, before it asks for the removal. Before, it exported the head only, and the daemon removed all parts. If a part cannot be read, nothing is removed (Refs #14285).
- `palace reclaim` lists a palace that has drawer rows it cannot decode as unreadable. Before, it did not count such rows, so an idle palace that held nothing else was listed as empty, and `--apply` moved it to the trash (Refs #14294).

### Known issues

- An installation from crates.io can hang while a palace opens and its vector index is rebuilt. The cause is a deadlock in the dependency `hnsw_rs`, up to and including 0.3.5 (https://github.com/bobmatnyc/trusty-tools/issues/10682). Version 1.1.3 from crates.io is affected too. This repository builds with a patched copy, which Cargo does not use for an installation from crates.io. To avoid the hang, install from git at the release tag: `cargo install --git https://github.com/bobmatnyc/trusty-tools --tag trusty-memory-v1.2.0 --locked trusty-memory`. The limit ends when a corrected `hnsw_rs` is released and used here.
- `trusty-memory palace reclaim` no longer removes saved turns, and an older reviewed list cannot remove them either. Saved data has no reliable mark that separates a real turn from an old test turn. Old test turns stay in the store until a safe selection exists (https://github.com/bobmatnyc/trusty-tools/issues/14293). The command still reclaims files.
- On a large palace, the background maintenance (dream) cycle can use much CPU: it reaches its time limit, does not settle, and runs again (https://github.com/bobmatnyc/trusty-tools/issues/14290).
- The first call right after the service starts can fail with a message that the palace is locked by another live trusty-memory instance, although only one service runs. A retry a few seconds later has worked (https://github.com/bobmatnyc/trusty-tools/issues/14308).
- When a long memory that is stored in parts is replaced by a newer one in the same slot, only the first part is marked as replaced. The other old parts can still appear as current in recall, as in 1.1.3 (https://github.com/bobmatnyc/trusty-tools/issues/14312).
- `trusty-memory palace reclaim --purge-trash` deletes everything in a reclaim folder older than 7 days, including exports of memories whose removal ended with an error. Do not run it while the folder's `manifest.json` lists a memory whose outcome is failed, pending or unknown.
- `trusty-memory palace reclaim --apply` can move the `kg.redb` backup file of a palace that it lists as unreadable, if the reviewed list names that file. The backup can be the only readable copy. Take such files off the list first; a moved file can be put back from the reclaim folder until a purge (https://github.com/bobmatnyc/trusty-tools/issues/14296).

## [1.1.3] — 2026-12-07

### Breaking

- trusty-memory 1.1.3 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-memory-1.1.3.txt` (Refs #8699).

### Added

- The palace room `prompts` is write-only for agents. `memory_recall`, `memory_recall_deep`, `memory_recall_all` (and so the prompt-context hook), dream consolidation, dedup, the `palace_dream` fading list and KG extraction (on write and in `kg-rebuild`) never read a drawer stored there, even when a call names `room: "prompts"`. Writes, `memory_list` and `memory_forget` still reach it. When the room registry cannot be read, recall serves no room rather than risk serving a prompt (#9389).
- Each palace records the embedder that built its vectors (model, dimension and precision) in its vector store, and each vector row records its precision. The first vector write into a new palace writes the stamp, and a full re-embed rewrites it, each in the same transaction as the vectors. A palace that already held vectors before this release stays unstamped (#12271).
- When the running embedder's model or dimension differs from a palace's stamp, vector recall for that palace is turned off and a background re-embed replaces all its vectors; lexical and KG recall keep working. A failed re-embed leaves the old vectors and the block in place, and the next recall or write after a 10-minute wait starts another. The re-embed runs under the vector store's operation budget, so a stuck store fails it instead of holding it. A precision-only difference logs a warning; a palace with no stamp is not blocked (#12271).
- The `palace_reembed` MCP tool gains a new optional `force` parameter (boolean). `force: true` re-embeds every drawer, not only missing ones, and writes the stamp. Every `palace_reembed` reply carries an `embedder_identity` block with the stamp status and the per-precision vector counts (#12271).
- `trusty-memory doctor` reports each palace's embedder status (`match`, `mismatch`, `unstamped`, `unreadable`) and flags a palace whose vectors mix precisions, including rows with a recorded precision beside rows with none (#12271).
- `trusty-memory audit hygiene [--palace ID] [--json]` counts stale and duplicate drawers per palace, with rates, for the memory checkup. Stale means expired (`expires_at` passed) or superseded (a `superseded-by:` retirement tag, or a `superseded_by` edge to another drawer of the palace), the two records recall hides a drawer by; duplicate means an extra drawer with the same normalized-content hash. It reads a private copy of each palace store, writes nothing, and prints counts only (#12742).

### Fixed

- `trusty-memory stop` now stops only the daemon listening on the socket this environment resolves, found by the kernel's peer pid. A `trusty-memory` daemon on another socket or data dir keeps running. With nothing bound to the socket, `stop` signals nothing, exits non-zero and names the socket. On macOS the `com.trusty.memory` unit is still stopped by label when it runs that daemon (#12227).
- After one test's 300 s wait on the crate's env lock times out, every later test that finds the lock still held panics at once, naming the stalled holder, instead of waiting its own 300 s. A stalled run now reports in minutes rather than outlasting the CI job (#12275).
- An embedder-identity rebuild or forced re-embed that ran out of its operation budget while it waited on a busy vector store no longer writes anything when the store frees later. Before, the caller got the error and was told the old vectors were unchanged, but the abandoned re-embed could still replace every vector and the stamp afterwards (#12398).
- `trusty-memory upgrade` and the MCP `upgrade` tool no longer report "already up to date" when the crates.io lookup fails; the command exits non-zero and the tool returns an error naming the failure (#12480).
- When `~/.trusty-tools/trusty-mpm/config.yaml` has an `archive:` section, the prompt-log retention prune deletes a file past retention only when `.archive-ledger.jsonl` in the prompt-log directory has a line naming that file with the sha256 of its current bytes. A missing, unreadable, malformed or mismatched ledger keeps the file, and a warning says so at most once a day. Without an `archive:` section the age-based prune is unchanged; a config that exists but cannot be read or parsed counts as having one (#12739).
- The `trusty-memory` daemon runtime now runs at most 64 blocking-pool threads instead of tokio's default of 512; further blocking work queues. A burst of redb reads and writes no longer starts hundreds of threads. Threads parked behind a stalled write (#8314) are not freed by the cap, so other blocking work waits until that write ends. The user-scope rulings search no longer holds a blocking thread while it waits on more blocking work, so a full pool cannot deadlock it (#12757).
- Every multi-thread tokio test now runs on 2 worker threads instead of one per core, so a parallel test run no longer starts cores² runtime workers and saturates the host. A source-scanning test fails on any new multi-thread test that leaves `worker_threads` unset (#12757).

## [1.1.2] — 2026-11-30

### Fixed

- The `inbox-check` handler tests no longer read the test binary's stdin. Under a gate whose stdin is a pipe that stays open, the read never returned, the test held the crate's env lock, and every later env-locked lib test waited behind it until the run was killed (#11949).
- A test that holds the crate's env lock and stalls no longer hangs the test binary. When the lock does not change hands for 300 s, each waiting test panics with a message naming the bound and the holding test (#11949).

### Documentation

- `serve --stdio`: a test now pins that a `memory_remember` the daemon accepts and never answers comes back as an error after the bridge's 60 s request timeout, so one call is bounded. A caller that seeds many drawers one call at a time still waits up to 60 s per call (#11965).

## [1.1.1] — 2026-11-27

### Changed

- The kuzu-review masked export root stays fixed under `$HOME`, and the path-literal checker now carries an explicit waiver citing ruling Q4 of #8624 (comment-only, no behaviour change) (#11821).

## [1.1.0] — 2026-11-27

### Fixed

- `palace_create` (MCP and `MemoryService::create_palace`) now accepts exactly the palace name the shared resolver gives the client's project — the pin, else git `owner-repo`, else `parent-dir` — instead of the folder name, and ignores the daemon's own `TRUSTY_MEMORY_PALACE` and working directory. A project create without `cwd` is rejected, and a malformed pin is reported, never replaced by a fallback name (#11823).
- Creating a palace that already exists, or whose name is a live alias, no longer rewrites its `palace.json`; it answers `{"palace_id", "status": "exists", "alias_of"?}`. When the resolved name is missing but the project's folder-named palace exists, the create registers the alias instead of making an empty palace and answers `"status": "aliased"` (#11823).
- `trusty-memory link` pins the resolver's name unless `--slug` is given, `project_slug_at` no longer writes a pin file, and `doctor --fix-palaces` matches palaces by the resolver's name (#11823).

### Changed

- `trusty-memory setup` writes the Codex registration under the configured Codex home and refuses the write on a broken `install.toml`; `doctor` reads the same file and reports a broken `install.toml` as `Unknown` (#11821).

## [1.0.2] — 2026-11-23

### Fixed

- A palace open in a build from git can no longer hang while it rebuilds the vector index. The workspace now builds a patched `hnsw_rs` 0.3.4 that releases a lock before it updates neighbouring points, so parallel replay stays fast and cannot deadlock (#10682). An installation from crates.io does not use the patched copy and can still hang; see the known issues of 1.2.0.
- The idle-evict sweep keeps a palace whose last open took 1 s or more, so the first call after an idle period no longer re-opens it past the client's 5 s exchange and fails with a broken pipe (#11613).
- Every per-palace tool (`memory_remember`, `memory_note`, `memory_recall`, `memory_list`, `memory_forget`, the `kg_*` and `task_*` tools) now waits at most 3 s for a palace that is not resident, then answers `-32007` (`palace_opening`) while the open continues in the background. The handler has not run, so a refused write is safe to re-send (#11613).

### Documentation

- Comments and examples use neutral `acme` org names.
- Comments and the README name `trusty-assistants`, the new name of the `trusty-agents` consumer; the workspace discovery test pins `ta` to the trusty-assistants binary (#11632).

## [1.0.1] — 2026-11-16

### Fixed

- Linux: `start` and `restart` pass `RUST_LOG_BUFFER` to the daemon they spawn, so its in-memory log buffer keeps the filter a shell-started daemon would use (#11085).

### Changed

- The Linux lifecycle restart tests scan an injected process table of their own processes, so a host trusty-memory daemon no longer changes their result (#11085). `restart` behaviour is unchanged.

## [1.0.0] — 2026-11-15

### Fixed

- `memory_recall` and `memory_recall_deep` open a cold palace on the blocking pool and wait at most `TRUSTY_RECALL_OPEN_WAIT_SECS` (15 s); past that they answer a retryable `palace_opening` error (JSON-RPC code `-32007`, `error.data` with `kind`, `retryable`, `palace`, `waited_ms`) while the open goes on, so a retry finds the palace (Refs [#11255](https://github.com/bobmatnyc/trusty-tools/issues/11255))
- a `memory_recall_all` `scope: "all"` walk stops at `TRUSTY_RECALL_ALL_DEADLINE_SECS` (20 s) and returns the results gathered so far; every response carries `deadline_exceeded` and `palaces_not_reached`, unreached palaces count under the `deadline` reason, and no detached reopen runs after a deadline hit (Refs [#11255](https://github.com/bobmatnyc/trusty-tools/issues/11255))
- the chat `recall_memories` tool and the per-message chat context use the same bounded open: the tool answers `{error, kind: "palace_opening", retryable: true, palace, waited_ms}`, and the context says the palace is still opening (or that the recall failed) instead of reading as "no relevant memories" (Refs [#11255](https://github.com/bobmatnyc/trusty-tools/issues/11255))
- recalls of one palace that miss the cache together share one open, so callers and retries no longer each park a blocking thread on it; a failed open reaches every caller waiting on it and the next call tries again, and a caller whose shared open hit the open-queue bound waits out its own open wait and answers `palace_opening` instead of an internal error (Refs [#11255](https://github.com/bobmatnyc/trusty-tools/issues/11255))
- a zero, negative or non-numeric `TRUSTY_RECALL_OPEN_WAIT_SECS` / `TRUSTY_RECALL_ALL_DEADLINE_SECS` falls back to its default; the open wait is capped at three quarters of `TRUSTY_OPEN_QUEUE_TIMEOUT_SECS` and the deadline at 3600 s, so no value can panic the daemon (Refs [#11255](https://github.com/bobmatnyc/trusty-tools/issues/11255))

### Changed

- trusty-memory 1.0.0: stability release; the public API surface, wire formats and on-disk formats are now covered by Semantic Versioning, so a breaking change needs a major version from here on (owner ruling Dnx)

## [0.36.8] — 2026-11-14

### Added

- `memory.palace_unload {palace_id}`, a socket method (not an MCP tool) that releases one palace's open handles and caches and keeps its data on disk (#10989). It waits up to 10 s for an in-flight write, flushes the palace's BM25 index, drops its session store and registry handle, and answers `{palace_id, canonical_id, exists, was_resident, unloaded, data_kept}`. A busy palace is refused (`-32006`) and nothing is released; a palace not on disk answers `exists: false`. The next use reopens the palace from disk. tm's project decommission calls it.
- `memory.palace_unload` answers unloaded only after the palace's redb files are closed, waiting up to the same 10 s (#10989). The next use then reopens the palace writable, never on a read-only snapshot. A file still open after the wait is refused (`-32006`).
- On Linux, `trusty-memory start`, `stop` and a new `restart` run on the shared Linux lifecycle (#11085): `stop` stops only the daemon serving this data dir's socket and fails while a process survives SIGKILL; `restart` stops, confirms the stop, then starts the installed binary, and starts a daemon that is not running. The daemon they start gets a cleared environment that keeps every non-credential setting it reads (multi-tenant mode, embedder model and caches, BM25, timeouts) and leaves API keys out. A non-UTF-8 or blank `TRUSTY_DATA_DIR_OVERRIDE` is refused. macOS is unchanged.

### Fixed

- the room-counts console metrics test waits for the evicted palace's KgWriter task before it reads the disk, which removes a flaky failure (Refs [#11080](https://github.com/bobmatnyc/trusty-tools/issues/11080))

## [0.36.7] — 2026-11-10

### Changed

- Requires trusty-common 0.69; no library source change (Refs #10735).

### Fixed

- The `umask_000_end_to_end_export_is_owner_only_and_leaks_nothing` test no longer flakes: its 4-char leak scan now ignores the random characters of temp-dir names, which could match a token window by chance (#10549).

## [0.36.6] — 2026-11-09

### Security

- Bump `rusqlite` to 0.41 so the bundled `libsqlite3-sys` is 0.39 or later, which fixes RUSTSEC-2026-0459.

## [0.36.5] — 2026-11-07

### Fixed

- the uncached-palace console metrics test waits for the aborted KgWriter task before it reads the disk, which removes a flaky failure (Refs [#10515](https://github.com/bobmatnyc/trusty-tools/issues/10515))
- `memory_note` and `memory_remember` no longer skip a `fact_key` slot rewrite as a near-duplicate. A new value that differs from the slot's occupant by a few characters, such as a step number, now replaces the occupant instead of leaving the stale value in recall. Writes without an admitted slot keep the 5-minute near-duplicate window (#10643).
- A malformed `expires_at` on either tool is now an error even when the content would also trip a content gate; it no longer returns a "skipped" success envelope (#10643).
- An HNSW operation abandoned at its budget is now counted before the store's breaker trips, so any reader that sees the breaker tripped also sees `abandoned_ops` at least 1. Before, a health read or test could catch the tripped breaker with a count of 0 (#10707).

### Documentation

- The ignored test `engine::retrieval::chunk_backfill_measure_tests::slice_defaults_and_recall_contention_measured` was not run in the 1.12.0 release gate. It exceeds 16 GB RSS and exhausts the gate host's memory ([#10802](https://github.com/bobmatnyc/trusty-tools/issues/10802)).
  - The owner chose to ship without it (decision Dec, 2026-11-07).
  - All other trusty-memory tests, including ignored ones, passed in the gate.

## [0.36.4] — 2026-10-31

### Changed

- Default recall (`memory_recall`, `memory_recall_deep`, `memory_recall_all`, and the in-process `MemoryService` recall used by the chat tools) now leaves out superseded drawers, so a retired `fact_key` slot occupant no longer appears at a halved score with no marker ([#10609](https://github.com/bobmatnyc/trusty-tools/issues/10609), [ADR-0074](docs/adr/0074-exclude-superseded-drawers-from-default-recall.md), owner ruling D83)
  - Retire-on-write stamps a `superseded-by:<id>` tag on the incumbent in the same atomic commit, so a slot retiree is excluded from its own row even when the KG edge lookup fails or runs late
  - A supersession known only from a `superseded_by` KG edge is excluded when the lookup answers; when it fails or exceeds its budget the response carries `supersession_unverified: true`
  - New optional `include_superseded: true` on the three recall tools is the historical search: it returns the superseded drawers, each tagged `superseded: true` and `superseded_by`, below their replacement
  - Dream dedup merges no longer copy a retirement marker onto the surviving drawer
  - The in-memory drawer table now carries the marker as well as the stored row, so a running daemon excludes a retired occupant at once rather than after the palace reopens, and a later rewrite of the drawer (chunk split, dream merge) keeps it
  - `superseded-by:*` is a reserved tag namespace: writes (`memory_remember`, `memory_note`, `task_add` and the engine write pipeline) strip a caller-supplied one and log a WARN, and recall and `memory_list` no longer show the marker among a drawer's tags (a historical search reports it as `superseded_by`)
  - A share-file import that merges into an existing drawer never imports a `superseded-by:*` tag, so a crafted file cannot hide a live drawer

## [0.36.2] — 2026-10-30

### Performance

- An upsert into a vector index at or below the exhaustive-scan threshold (24,576 points) no longer re-tests stranded graph points, which cost 3.5-4.5x the insert and is unread at that size. The upsert that takes the index past the threshold rebuilds the stranded set as open does; above it nothing changes ([#10271](https://github.com/bobmatnyc/trusty-tools/issues/10271))

## [0.36.1] — 2026-10-30

### Added

- `memory_recall`, `memory_recall_all` and `memory_list` rows now carry `access_count`, `accumulated_boost` and `last_accessed_at` (#9881). The fields are additive. A recall row shows the count as of before its own access.

### Fixed

- `memory_remember` and `memory_note` accept a file reference with a `:line` or `:line:column` suffix, such as `architect/.claude/skills/instance-evo/SKILL.md:38`. The digits-only suffix is removed and the rest of the path is judged by the same rules as any path, so a credential-shaped file name is still refused. `SECRET_FILTER_VERSION` is now 3, so a kuzu-import review verdict recorded under version 2 refuses its row until the row is exported and reviewed again. Memories already stored are untouched ([#9748](https://github.com/bobmatnyc/trusty-tools/issues/9748))
- The secret gate no longer overflows the stack on a token with thousands of `=`, such as a 100 KB `a=b&a=b&...` query string. Past 64 `=` the token is judged by the entropy rules instead of the key=value rule ([#9748](https://github.com/bobmatnyc/trusty-tools/issues/9748))
- A palace loaded from disk (restart, idle evict and reload, restore) now builds its closet keyword index on open. Before, the index stayed empty until the next write or dream cycle, and every recall lost the 0.15 closet tag boost in that window (#10377).

### Changed

- The HNSW op-budget watcher reads its start time from tokio's clock instead of `std::time::Instant` (#10335). Behaviour is unchanged: tokio's clock is the system clock unless a test pauses it. The op-budget progress tests now run on a paused clock and no longer trip a progressing group when the host is under load.

### Security

- The secret gate refuses a URL that carries a credential in its userinfo (`https://user:pass@host/path?x=1`, including a password holding a raw `#` or `?`), its query string or its fragment. A parameter is a credential by name, matched after lowercasing and reading `-` as `_`: a name ending in `token`, `signature` or `credential` (value of 8 bytes or more), a name ending in `password`, `passwd`, `pwd` or `secret` (any value, so `?password=hunter2` is refused), or `sig`, `key` or `auth` as a whole word (`x-api-key`, `secret_key`, and the camelCase and dotted spellings `clientKey` and `api.key`; `key` and `auth` need 16 or more letters and digits, so `?sort_key=asc` and `?keyword=rust` stay accepted). Any parameter value that is itself credential-shaped is refused too. Before, a `?`, `&` or `#` in the URL let these through ([#9748](https://github.com/bobmatnyc/trusty-tools/issues/9748))

## [0.36.0] — 2026-10-26

### Breaking

- Every public error enum is now `#[non_exhaustive]`, so a later variant is not a semver break. A `match` on one of these from outside trusty-memory needs a `_` arm. Newly marked in `trusty_memory::engine`: `ChatSessionStoreError`, `ChunkCommitError`, `FilterReject`, `L1CacheError`, `OpBudgetError`, `PalaceNotEmpty`, `PayloadStoreError`, `RecordError`, `WriteTimeout`, `WriteTxnError`; elsewhere in the crate: `commands::kuzu_import::KuzuImportError`, `kg_write::KgWriteError`, `service::rename::RenameError`, `service::types::ServiceError`, `transport::methods::kg::TripleIdError`. `scripts/check_non_exhaustive_errors.sh` fails CI on a new unmarked one ([#9273](https://github.com/bobmatnyc/trusty-tools/issues/9273))
- Every public enum of the `trusty_memory` no-default-features API is `#[non_exhaustive]`. Nine engine enums gain the attribute: `engine::palace::RoomType`, `engine::retrieval::{ChunkCheck, ForgetOutcome}`, `engine::semantic_consolidation::ConsolidationAction` (also `engine::ConsolidationAction`), `engine::share::import::ImportOutcome` (also `engine::share::ImportOutcome` and `engine::ImportOutcome`), `engine::store::concurrent_open::OpenIntent` (also `engine::store::OpenIntent`), `engine::store::kg_redb::copy_swap::CompactStep`, and `engine::store::kg_redb::{BatchWriteOp, BatchOpResult}`. On the default `server` build, `tools::recall_rulings::DegradedReason` gains it too. A `match` on any of them outside trusty-memory needs a `_` arm; building a variant, comparing with `==`, and the serde wire shapes of `RoomType`, `ConsolidationAction` and `DegradedReason` are unchanged. New variants can then land without a further breaking change ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- 25 public structs of the `trusty_memory` no-default-features API are `#[non_exhaustive]`: `engine::palace::Palace`, `engine::store::kg::{Triple, KgEdge}` (also `engine::store::Triple`), `engine::store::chat_sessions::ChatMessage`, `engine::store::vector::{VectorHit, ChunkShape}`, `engine::retrieval::{RememberOptions, RecallResult, VerifyNotStored, EmbedHealth, VectorBackfillOptions, VectorBackfillReport, PalaceHandle}`, `engine::dream::{DreamConfig, DreamStats, FadingParams}`, `engine::filter::FilterConfig`, `engine::semantic_consolidation::SemanticConsolidationConfig` (also `engine::SemanticConsolidationConfig`), `engine::share::import::ImportSummary` (also `engine::share::ImportSummary` and `engine::ImportSummary`), `engine::share::supersede::Supersession` (also `engine::share::Supersession`), `engine::community::KnowledgeGap` (also `engine::KnowledgeGap`), `engine::content_hash::ContentHashParseError`, and `engine::git::{ConventionalCommit, CommitEntities, GitFact}` (marked only; whether the git structs stay public is a separate owner decision). Outside trusty-memory a struct literal, a functional update (`..Default::default()`) and a pattern without `..` no longer compile: use `Palace::new`, `Triple::new`, `ChatMessage::new` or `VerifyNotStored::new`, or build `RememberOptions`, `DreamConfig` and `VectorBackfillOptions` from `Default` and assign fields. Reading fields, calling methods and the serde shapes are unchanged. `engine::palace::PalaceId` stays exhaustive: its newtype shape is the contract ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- The struct-like variants `engine::semantic_consolidation::ConsolidationAction::{Alias, Merge, Flag}` (also `engine::ConsolidationAction::{Alias, Merge, Flag}`) and `engine::store::kg_redb::BatchWriteOp::Retract` are `#[non_exhaustive]`. Outside trusty-memory a literal of any of these variants no longer compiles, and a pattern on one needs `..`. Matching the variant, reading its fields and the serde shape of `ConsolidationAction` are unchanged ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- The knowledge-graph store modules of `trusty_memory::engine::store` expose only what a caller outside the library uses. `kg_writer` is no longer public, `kg_store` is `#[doc(hidden)]`, and in `kg`, `kg_redb` and `KnowledgeGraph` every item with no outside consumer is now `pub(crate)`: 340 of the 463 public paths in these modules leave the API (329 narrowed, 11 hidden), including the `kg_redb` root re-exports of the `copy_swap`, `snapshot` and `stats` items, `kg_redb::Drawer` and `kg_redb::Triple`. The kept surface is `KnowledgeGraph` and its 17 methods that tests or trusty-mpm call, `Triple`, `KgEdge::predicate`, the `AdjacencyDesync` error those methods document for downcasting, `KgStoreRedb` with 9 methods, `BatchWriteOp`, `BatchOpResult`, `READ_ONLY_ERROR_MSG`, and the `CompactFaultHook`, `CompactStep`, `PalaceSnapshot`, `SnapshotError`, `SnapshotManifest` and `KgRedbStats` types that other public signatures name. Every disposition is recorded in `docs/reference/trusty-memory-engine-api-audit.tsv` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- The rest of `trusty_memory::engine::store` (every module and store-root re-export outside the knowledge-graph modules A3a covered) exposes only what a caller outside the library uses: 505 of its 663 public paths leave the API: 437 are narrowed to `pub(crate)`, none hidden, and 68 are deleted with `payload_store`. The `l1_cache`, `redb_open`, `room_backfill`, `room_plan` and `wings` modules are crate-only, and so are the store-root re-exports of their items, `ChatSession`, `ChatSessionMeta`, `OpenMode`, `ReadOnlyRedb`, `EmbedFailure`, `PalaceStoreError`, `RoomRecord`, `RoomSummary`, `VectorHit`, `DeadlinedWrite`, `WriteTxnError` and the room functions. In `chat_sessions`, `concurrent_open`, `embed_ledger`, `format_backup`, `hnsw_store`, `palace_format`, `palace_store`, `rooms`, `vector` and `write_deadline`, every item with no outside caller is `pub(crate)`. Three methods with no caller anywhere are deleted: `rooms::resolve_or_create_room`, `hnsw_store::HnswStore::is_empty` and `vector::UsearchStore::path`. The 158 kept paths are what trusty-agents (`chat_sessions::ChatMessage`), trusty-mpm (`OpenIntent`, `PalaceStore::metadata_present`, `palace_format::{MIGRATION_RECORD, PALACE_FORMAT_SUPPORTED}`), the integration tests and other public engine signatures name. Every disposition is recorded in `docs/reference/trusty-memory-engine-api-audit.tsv` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `trusty_memory::engine::store::payload_store` is deleted, with its store-root re-exports `PayloadStore`, `PayloadRow` and `PayloadStoreError`. Nothing in or outside the library calls it: its only consumer was the retired open-mpm `TrustyBackedMemoryStore`, and dead API stays out of the 1.x contract. No palace open path, format check, migration or backup reads or writes its table, so existing palaces open unchanged ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `trusty_memory::engine::retrieval`, `engine::registry`, `engine::palace` and `engine::palace_emptiness`, with their engine-root re-exports, expose only what a caller outside the library uses: 348 of their 510 audited public paths leave the API. 261 are narrowed to `pub(crate)`, 17 that only unit tests call move behind `#[cfg(test)]`, 24 are deleted, and 46 go with the removed engine-root re-exports; none are hidden. Most of the retrieval layer functions (`recall`, `recall_scoped`, `retrieve_l2`, `recall_across_palaces*` and the rest), the alias-repair and Tier C types, `RecallScope`, the relevance floor, `CrossPalaceRecall`, `ForgetOutcome::as_str`, the rename option and outcome types, and every `PalaceRegistry` and `PalaceHandle` method and field no outside caller names are crate-only. `PalaceHandle::compact_vector_orphans` and `EmbedHealth::recorded_failures` are crate-only, so no public A4 item returns a value whose fields a caller cannot read; no field is made public again. The deleted items have no caller anywhere: the `palace::Room` and `palace::Wing` structs and their `engine::Room` / `engine::Wing` re-exports (wings and rooms are palace-store rows), the `retrieval::RetrievalLayers` stub with `L0Identity` and `L1Essential`, and `PalaceHandle::with_decay_config`. Ruling 2026-10-14 (ADR-0066 narrow-first): the chunk backfill surface (`PalaceHandle::reembed_slice`, `SliceBounds`, `SliceReport`, `SliceStop`, `ChunkMarker`, `ChunkProgress`, `ChunkState`, `CHUNK_MARKER_FILE`, `MARKER_RESCAN_AFTER`, `EmbedHealth::chunk_progress`) is crate-only until its background caller lands in #9735 PR 2. Ruling 2026-10-14: the engine-root re-exports `engine::Drawer`, `engine::DrawerType`, `engine::Palace`, `engine::PalaceId`, `engine::RoomType` and `engine::PalaceHandle` are removed, so each type has one path before 1.0; name them as `engine::palace::{Drawer, DrawerType, Palace, PalaceId, RoomType}` and `engine::retrieval::PalaceHandle`. The 162 kept paths are what trusty-mpm (`PalaceRegistry`, `PalaceHandle`, `Palace`, `PalaceId`, `RoomType`, `RecallResult`, `RememberOptions`, `VerifyNotStored`, the default-embedder recall functions), the integration tests and other public signatures name. Every disposition is recorded in `docs/reference/trusty-memory-engine-api-audit.tsv` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `trusty_memory::engine::palace_not_found` (`PalaceNotFound`, `ExistingPalaces`, `MAX_LISTED_PALACES`) and their engine-root re-exports are crate-only. `PalaceNotFound` is the path-free form of `engine::store::palace_store::PalaceStoreError::NotFound`, and the not-found text every surface relays is unchanged ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- The remaining fifteen `trusty_memory::engine` modules (`dream`, `semantic_consolidation`, `share`, `filter`, `community`, `embed`, `maintenance_log`, `maintenance_lease`, `timeouts`, `analytics`, `decay`, `git`, `content_hash`, `room_identity`, `wing_identity`) and their engine-root re-exports expose only what a caller outside the library uses: 334 of their 634 audited public paths leave the API, and nothing is deleted. 322 are narrowed to `pub(crate)` (30 of them are removed re-export names) and 12 are hidden. `engine::embed` is crate-only: name `trusty_common::embedder::{Embedder, FastEmbedder, EMBED_DIM, embed_one}`. `engine::maintenance_log` and `engine::maintenance_lease` are crate-only, with the `engine::LeaseStatus` and `engine::MaintenanceLease` re-exports. The `engine::{ConsolidationProvider, ConsolidationResult, OllamaInference, OpenRouterInference, resolve_consolidation_provider}` re-exports are removed and the items are crate-only, as are most `dream`, `semantic_consolidation`, `filter`, `timeouts`, `analytics` and `decay` items. `MockInference` (`engine::MockInference`, `engine::semantic_consolidation::MockInference`) is compiled only for the crate's tests and under the `memory-core-test-support` feature, and `share::assert_superseded_by` is `#[doc(hidden)]` (ruling D3). `store::embed_ledger`, `store::vector::AliasScan` and `store::vector::CompactionResult` are crate-only, as the A4 signatures that named them are. On the default `server` build, `commands::kuzu_import::screen::SecretRule` and `service::DreamStatusPayload::fading` are crate-only too; the `dream_status` wire shape is unchanged. The 300 kept paths are the share export/import format, the content hash and the room and wing id helpers (ADR-0067, ADR-0027), `Dreamer::{new, dream_cycle, with_after_cycle}`, `DreamConfig` with every field (until A2) and the public fields of its `FadingParams`, `SemanticConsolidationConfig` and `FilterConfig` members, so a caller can still tune it, `DreamStats::{merged, pruned}`, `AfterCycle`, `FilterConfig`, `find_communities`, `partition` and `KnowledgeGap`, the types those signatures name, and the items no non-test code calls, which stay public until the owner rules on deleting them. Every disposition is recorded in `docs/reference/trusty-memory-engine-api-audit.tsv` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- With the #9748 secret gate: `engine::filter::{check_secret, find_secret_spans}` stay crate-only, and the crate-only `find_secret_token`, whose preview no refusal carries since `FilterReject::PotentialSecret` names only `offset` and `rule`, is compiled for the crate's tests only ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::store::kg_redb::KgStoreRedb::{open, assert, query_active, count_active_triples, upsert_drawer, load_drawer_ids, list_rooms, import_all, apply_batch}` and `engine::store::rooms::resolve_or_create_room_sync` return `Result<_, engine::store::kg::KgError>` instead of `anyhow::Result`, and a `kg_redb::copy_swap::CompactFaultHook` closure returns `Result<(), KgError>`. A caller that uses `?` into `anyhow` or `.context()` is unaffected, and `{e}` and `{e:#}` print the same text, except that a deadline or palace-format error prints only its typed message. `{e:?}` (Debug) now prints the `KgError` enum shape instead of anyhow's `Caused by:` list. `downcast_ref::<WriteTxnError>()` or `<PalaceStoreError>()` on the returned error no longer matches: use `KgError::as_write_deadline()` or `as_palace_store()`. A read-only snapshot store now raises `KgError::ReadOnly`, whose text is `READ_ONLY_ERROR_MSG` as before. `KgError` is `#[non_exhaustive]`; `Closed` and `Other` are message-only and not a stable match target. The struct-like variants `kg::AdjacencyDesync::{CommittedButStale, HandleStale}` and `write_deadline::WriteTxnError::DeadlineExceeded` are `#[non_exhaustive]`, so outside trusty-memory a literal of one no longer compiles and a pattern needs `..` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::store::kg::KgError::Closed` is removed; it had no producer. The palace-format refusal check and the open-absence check now also recognise a `PalaceStoreError` carried by a `KgError::Palace`, so a refused or absent palace behind a typed KG error is no longer reported as an internal error. `KgError::{Storage, Codec, Other}` promise no source type ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::store::kg::KnowledgeGraph::{open, assert, retract, query_active, list_subjects, count_active_triples, neighbors, shortest_path, reachable, incoming, connected_components, astar_path, upsert_drawer, upsert_drawer_sync}` return `Result<_, engine::store::kg::KgError>` instead of `anyhow::Result`. A caller that uses `?` into `anyhow` or `.context()` is unaffected, and `{e}` and `{e:#}` print the same text, except that a deadline, adjacency-desync or palace-format error prints only its typed message. `{e:?}` (Debug) now prints the `KgError` enum shape instead of anyhow's `Caused by:` list. Any downcast of the root of an error from these paths now meets `KgError`, so a root `downcast_ref` to `WriteTxnError`, `AdjacencyDesync`, `PalaceStoreError`, `io::Error` or a redb error no longer matches: use `KgError::as_write_deadline()`, `as_adjacency_desync()` or `as_palace_store()`. A write on a read-only graph raises `KgError::ReadOnly`, whose text is the full `READ_ONLY_ERROR_MSG` with its routing advice, not the shorter text the coalescing writer used to return ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::store::ChatSessionStore::{open, create_session}` return `Result<_, engine::store::chat_sessions::ChatSessionStoreError>`, now public, with a new `Palace(PalaceStoreError)` variant for a palace-format refusal at open. `HnswStore::run_bounded` (its closure too) and `UsearchStore::{new, chunk_shapes, upsert_chunks}` return `HnswStoreError`, which gains `Palace(PalaceStoreError)` and an opaque `Other`. A caller that uses `?` into `anyhow` or `.context()` is unaffected; a root `downcast_ref::<PalaceStoreError>()` on a chat-store open error no longer matches, so match `ChatSessionStoreError::Palace`. A typed `HnswStoreError` from `new` or `upsert_chunks` prints only its own message, without the internal context prefix. `op_budget::op_budget_error` takes `&(dyn Error + 'static)`: pass an `anyhow::Error` as `&*err`. The struct-like variants of `ChatSessionStoreError`, `HnswStoreError`, `OpBudgetError` and `PalaceStoreError` are `#[non_exhaustive]`, so a pattern outside the crate needs `..` and cannot build them ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::share::{export_palace_jsonl, export_palace_records, write_jsonl, import_palace_jsonl, import_palace_records, supersede_drawer}` (and their `engine` re-exports) return `Result<_, engine::share::ShareError>` instead of `anyhow::Result`. `ShareError` has `ReadOnly`, `Hnsw(HnswStoreError)`, `Palace(PalaceStoreError)` and an opaque `Other`. A caller that uses `?` into `anyhow` or `.context()` is unaffected. An import or supersede into a read-only palace now fails with `ShareError::ReadOnly` before any work, and its text is `READ_ONLY_ERROR_MSG` without the palace id. A vector-store error from `supersede_drawer` comes back as `ShareError::Hnsw` and prints only its own message, without the context prefix. The struct-like variants of `SnapshotError`, `PalaceRenameError` and `RecordError` are `#[non_exhaustive]`, so a pattern outside the crate needs `..` and cannot build them ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `git2` moved from `[dependencies]` to `[dev-dependencies]`; `cargo tree -e normal` no longer lists it, because its only user, `engine::git`, is `cfg(test)` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::retrieval::PalaceHandle::{open, open_with_intent}` return `Result<_, engine::EngineError>` instead of `anyhow::Result`. `EngineError` is `#[non_exhaustive]` with `Palace(PalaceStoreError)` and an opaque `Other`; a later release may move a case out of `Other` into a new variant. A format refusal from the open gate (a newer, unmigrated or too-old palace) is `EngineError::Palace`. `?` into `anyhow` still compiles, but `downcast_ref::<PalaceStoreError>()` on the resulting error now returns `None`: downcast to `EngineError` and match `EngineError::Palace` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- A palace-store error that the open path wraps in a context message is `EngineError::Palace` and prints only its own text; the context prefix is dropped, as for `HnswStoreError` and `ShareError` ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- A KG, vector-store or verify-record error that a `PalaceHandle` write path wraps in a context message is its own `EngineError` variant (`Kg`, `Hnsw` or `VerifyNotStored`) and prints only its own text; the context prefix is dropped, as for `EngineError::Palace`. For example, a `KgError` from the drawer-metadata delete in `forget` is `EngineError::Kg` and no longer says `drawer NOT deleted`. `store::hnsw_store::op_budget::op_budget_error` also finds an op-budget error inside `EngineError::Hnsw`. ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::retrieval::PalaceHandle::{flush, remember, remember_with_options, forget}` return `Result<_, engine::EngineError>` instead of `anyhow::Result`. `EngineError` gains three variants: `Kg(KgError)`, `Hnsw(HnswStoreError)` and `VerifyNotStored(retrieval::VerifyNotStored)`. A Tier C slot that committed without its verify command is `EngineError::VerifyNotStored`, which names the drawer. A KG or vector-store error that the write path raises with no context message is `Kg` or `Hnsw`. A filter refusal, a write timeout, a read-only handle and every other failure are `Other`, which keeps the whole text. `?` into `anyhow` still compiles, but `downcast_ref::<VerifyNotStored>()`, `downcast_ref::<KgError>()` or `downcast_ref::<HnswStoreError>()` on the resulting error now returns `None`: downcast to `EngineError` and match the variant ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `engine::retrieval::{shared_embedder, embed_chunks, recall_with_default_embedder, recall_deep_with_default_embedder}`, `PalaceHandle::backfill_missing_vectors` and `engine::dream::Dreamer::dream_cycle` return `Result<_, engine::EngineError>` instead of `anyhow::Result`. `EngineError` gains the variant `Embed`, which carries an embedder that could not be built or failed to embed; like `Other`, its payload is message-only and `{e:#}` prints the whole cause. A failed embedder init in the two recall functions and in the backfill is `Embed` and no longer starts with `acquire shared embedder for ...`. A recall, backfill or dream-cycle fault that is not an embedder failure maps as the write paths do (`Palace`, `Kg`, `Hnsw` or `Other`). `?` into `anyhow` still compiles, but a `downcast_ref` to a trusty-memory store error on the resulting error returns `None`: downcast to `EngineError` and match the variant ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- A `remember` or `remember_with_options` whose embedder cannot be built now fails with `Embed` instead of `Other`, and its text no longer starts with `acquire shared embedder for remember:`. `Embed` is only a failed build or init, or an input over the chunk limit; an inference or query-embed failure during recall or dream dedup stays `Other`.
- `engine::analytics::RecallLog::{record, hit_count, miss_rate, top_drawers, missed_queries}` and the whole `engine::git` module (`GitExtractor`, `GitFact`, `ConventionalCommit`, `CommitEntities`, `parse_conventional_commit`, `classify_file_path`, `score_importance`, `extract_entities`, `build_narrative`) are no longer public. They had no caller outside trusty-memory's own unit tests and now compile only for them. The `RecallLog` and `RecallEvent` types stay public ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))

### Added

- `trusty-memory import kuzu --dry-run --export-refusals` writes the rows the secret screen refuses, masked, to `~/.trusty-tools/kuzu-review/<run>/masked.jsonl` for review. The run directory is created 0700 and the file 0600, and the export refuses a destination inside a git work tree or the palace data root. Each line carries the store, the memory id, the masked content, each span's rule and shape, the secret filter version and a sha256 ledger key; the raw secret is never written or printed. Rows of the `provider_prefix`, `aws_key_id`, `private_key_block` and `jwt` rules, rows with a secret-shaped id, and refusals no span locates are counted and never exported. The flag requires `--dry-run` ([#8624](https://github.com/bobmatnyc/trusty-tools/issues/8624))
- `trusty-memory import kuzu review record|status|finish` reviews a `--export-refusals` run. `record --run <run> --key <key> --verdict admit|admit-redacted|keep-refused [--op redact_span:<i>|delete_span:<i>|drop_line:<i>]` appends one agent verdict per exported row to `<run>/ledger.jsonl`, created 0600. Each line carries the row's ledger key, the secret filter version and a digest of the verdict. `record` refuses any admit for a row holding an auto-refuse span, a verbatim `admit` outside the carve-out, an op naming a span the row lacks, and a second verdict for one row. `status` counts reviewed and pending rows; `finish` seals the ledger, after which nothing more can be recorded ([#8624](https://github.com/bobmatnyc/trusty-tools/issues/8624))
- `trusty-memory import kuzu --review-ledger <path>` applies a sealed review ledger. A redacted row is screened again and imported through the normal write path; a row still flagged after its ops stays refused. A verbatim `admit` covers only `mixed_case_alnum` spans and `base64_blob` spans below 4.5 bits/char or shorter than 24 chars, and the drawer is tagged `kuzu-review:override` so it can be retracted. A key, filter-version or digest mismatch, a duplicate verdict, or an auto-refuse row leaves the row refused; an unsealed ledger, one changed after its seal, or one with an unreadable line aborts the run before any store is read ([#8624](https://github.com/bobmatnyc/trusty-tools/issues/8624))
- New test-only features `embedder-test-support` (the engine's mock-embedder seam, `engine::retrieval::seed_shared_embedder_with_mock`) and `memory-core-test-support` (the format-0 and format-1 palace fixtures under `engine::store`), formerly trusty-common features. Enable them from `[dev-dependencies]` or a test-only feature, never in a production build ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- Public constructors for four engine structs other crates build: `engine::palace::Palace::new(id, name, data_dir)` with `with_description`, `engine::store::kg::Triple::new(subject, predicate, object)`, `engine::store::chat_sessions::ChatMessage::new(role, content)` with `with_attachments`, and `engine::retrieval::VerifyNotStored::new(drawer, reason)`. A caller can build each without a struct literal, which a later `#[non_exhaustive]` will forbid outside trusty-memory ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))
- `palace_backup` MCP tool: a consistent backup of a palace while the daemon serves it, under the palace's backup root, `<data root>/.trusty-memory/backups/manual/` (flat layout) or `<data root>/backups/manual/` (legacy `palaces/` layout), at `<palace>/<UTC>/` or at the relative name given as `dest`. `dest` takes plain names only: an absolute path, `..`, `.`, an empty segment and a symlinked segment are refused and no backup is written. It reuses the daemon's cached chat store, returns the backup directory, the manifest counts and the file list, and leaves the vector index out (#9282).
- `trusty-memory palace backup <id> [--dest NAME]`: backs up through the running daemon, or opens the palace directly when no daemon serves the data root; that open takes the exclusive redb lock on `kg.redb` for the length of the backup. `--dest` is a name under the backup root, never resolved against the current directory; a refused name exits 1 on both paths. A failed daemon call is an error, never a fallback (#9282).
- `trusty-memory palace restore <snapshot-dir> [--palace <id>]`: offline restore into an empty palace root, `<data root>/palaces/<id>` in the legacy layout or `<data root>/<id>` in the flat one. It refuses a backup of another palace, a daemon serving the data root, and a probe that cannot tell, before writing anything, and prints the `palace_reembed` step that rebuilds the vector index (#9282).
- The daemon re-embeds drawers stored before chunking in the background, with no operator command. A ticker started with the other maintenance loops runs one bounded `reembed_slice` per tick on the next palace whose `chunk_backfill.json` marker is not complete, rewrites the marker from progress recomputed from the index, and stops on shutdown, mid-slice included. An embed error, store error or ledger error backs off and is retried later; after an embed timeout no slice starts until a probe embed succeeds. Only the process holding maintenance runs it, and it records no recall access. Tune with `TRUSTY_CHUNK_BACKFILL_TICK_MS`, `_BUSY_SECS`, `_ERROR_BACKOFF_SECS`, `_IDLE_SECS`, `_PROBE_SECS`; set `TRUSTY_CHUNK_BACKFILL_DISABLED` to turn it off (#9735).
- `palace_embed_sweep` reports each palace's backfill progress as `chunk_backfill` (`total`, `done`, `pending`, `failed`, `state`) (#9735).
- `trusty-memory palace migrate [<palace> | --all] [--dry-run | --verify] [--yes]` migrates a palace to this binary's format through the daemon's own migration chain: a verified backup under `<data root>/backups/format-migration/<palace>/`, each format step, then a check that the format is current, the `kg.redb` marker and the `palace.json` mirror agree, no `format_migration.json` remains and, when this run migrated, the drawer and triple counts read under the migration's exclusive hold are unchanged. A failed check exits non-zero and names the backup; nothing is deleted. An interrupted migration resumes; a current palace is left alone with no backup and its counts are reported, not compared ([#10094](https://github.com/bobmatnyc/trusty-tools/issues/10094))
- `--dry-run` prints each palace's found and target format, the planned backup, its size and the free space, and writes nothing; `--verify` reports each marker as present, missing or mismatched and whether a backup exists, to check a palace converted by hand; `--all` prints the dry-run table first, checks the total free space, refuses without `--yes` when more than one palace would change, continues past a palace that fails, and reports every palace as migrated, failed or not attempted ([#10094](https://github.com/bobmatnyc/trusty-tools/issues/10094))
- The `palace_migrate` MCP/RPC tool (`palace`, `all`, `mode`, `yes`); the CLI calls it when a daemon serves the data root and runs in-process when none does. A daemon from an older release that has no `palace_migrate` is reported as such, with the restart and offline routes ([#10094](https://github.com/bobmatnyc/trusty-tools/issues/10094))
- The `FormatNeedsMigration` error names `trusty-memory palace migrate <palace>` and `--dry-run` for a palace in trusty-memory's data root, beside the owning-daemon restart (`tm daemon run` for tm-owned palaces); `FormatTooOld` keeps starting the older release's daemon as the route; the `trusty-memory doctor` needs-migration line names the command and shows the backup root ([#10094](https://github.com/bobmatnyc/trusty-tools/issues/10094))

### Fixed

- `memory_recall` and `memory_recall_deep` with a `wing` no longer return another wing's drawer from the essential layer (L1), on the ready path and while the embedder warms (#9719). The `wing` argument's schema description now says L1 is scoped.
- While the embedder warms, a BM25 hit on a drawer already in L1 now replaces its layer-1 copy, as on the ready path, so the hit reports the lexical layer and its query score (#9719).
- `memory_remember` accepts `content` as an alias of `text`, and `memory_note` accepts `text` as an alias of `content`. A call that sends both names with different values fails and writes nothing; a call that sends neither gets an error naming both. Both tool schemas list the alias as an optional property (#9746).
- The `memory_remember` and `memory_note` schemas no longer mark `text` or `content` as required, so an alias-only call passes a client that validates against the schema. Both descriptions state that one of `text` or `content` is required, and the handler enforces it (#9746).
- `memory_remember` and `memory_note` accept content naming a GitHub Projects v2 project id (`PVT_` + 16 characters) or project item id (`PVTI_` + 23 characters). Only those exact shapes, with their measured tail headers, are exempt; every other token keeps its verdict. `SECRET_FILTER_VERSION` is now 2, so a kuzu-import review verdict recorded under version 1 refuses its row until the row is exported and reviewed again ([#9748](https://github.com/bobmatnyc/trusty-tools/issues/9748))
- A write naming a palace that does not exist no longer reports the daemon's filesystem path. `memory_remember` and `memory_note`, the wire method `memory.palace_get`, and the service calls that rename, delete, describe or read the dream status of a palace answer `palace not found: <id>; existing palaces (<n> of <total> shown): …`, listing at most 20 palace ids (reserved `__` system palaces are never listed or counted). Reads that run on every prompt (`memory_recall`, `memory.kg_all`, `memory.drawers_list` and the other palace-scoped reads) answer `palace not found: <id>` with no list, so a miss does not decode every palace's metadata. `memory_send_message` gives no list and `palace_delete` keeps its internal-error code. Every surface keeps the not-found code where it had it, nothing is created, and a palace listing that fails still yields not-found. The server log keeps the path at debug level (#9751).
- `memory.health` no longer reports `wedged` while a `memory_remember` holds the palace write lock inside its bounds. The wedge line is now the write's acquisition budget plus its pipeline ceiling plus the old wait line (`TRUSTY_WRITE_OP_BUDGET_SECS` + `TRUSTY_WRITE_PIPELINE_TIMEOUT_SECS` + 2 x max(open-queue, write-lock timeout)), 420 s at the defaults instead of 120 s. Raising any of those bounds raises the line; `TRUSTY_WEDGE_THRESHOLD_SECS` still overrides it, and a lock held past the line still reads as wedged (#9783).
- `memory_recall`, `memory_recall_deep` and `memory_recall_all` (MCP and HTTP JSON-RPC) now record an access on each drawer a retrieval lane served (layer 2 or deeper, plus user-scope rulings), in the palace that owns it. The count rises in memory at once and is written in one redb transaction 5 s later, before a dream cycle, and when the palace handle drops; a read-only handle records nothing, and a failed write is logged and retried without failing the recall. Recalled drawers now carry the access boost into rank, dream prune and fading. The counts live in a new `drawer_access` table in `kg.redb`; an older binary (0.35.0) still reads its drawers as before, but it refuses the unknown `drawer_access` table in both KG compaction and palace backup, failing closed with no data change, so after a downgrade those two operations fail on any palace that was recalled ([#9881](https://github.com/bobmatnyc/trusty-tools/issues/9881))
- A format-0 palace (0.32.x or older) is no longer refused `FormatTooOld` after an upgrade that skipped a format bump. The first writer-intent open, the daemon's startup, migrates it 0 -> 1 -> 2 behind one verified backup taken before the first step; drawers and facts are unchanged. A read-only or observer open of an older palace is still refused until the daemon migrates it. An interrupted chain resumes from its last committed step, and the record of a 0 -> 1 migration that 0.33.x left interrupted is resumed instead of refused ([#9918](https://github.com/bobmatnyc/trusty-tools/issues/9918))
- `palace_rename` waits until the old palace's `kg.redb` and vector redb files are closed before it moves the directory, including a `replace_empty` target it opened for the emptiness check and a vector store still held by a detached blocking job; a file still open after the wait is `Busy` with nothing changed. On a busy runtime the renamed palace could reopen on a read-only snapshot (or serve the trashed target's store), and the next write failed with "HTTP daemon holds the write lock" although no daemon was running ([#9945](https://github.com/bobmatnyc/trusty-tools/issues/9945))
- The background chunk backfill slice and the vector backfill repair send at most 8 chunks per `embed_batch` call and yield between calls, so the shared model lock is released between calls. A recall query embed no longer waits behind a whole drawer's embed; on EVO in the release profile its p95 beside a running backfill had risen about 70x over idle ([#10008](https://github.com/bobmatnyc/trusty-tools/issues/10008))
- A build with only the `mcp-schema` feature (`--no-default-features --features mcp-schema`, as trusty-agents uses) is clippy-clean again: the recall access-tracking items whose only caller needs `server` no longer raise `dead_code`, and CI now lints that feature set ([#10013](https://github.com/bobmatnyc/trusty-tools/issues/10013))
- `palace_rename` now waits until redb has released the file lock on the palace's `kg.redb` and vector redb file, not only until the last in-process reference to the store is gone. redb unlocks the file at the end of `Database::drop`, after a trim commit and a flush, so on a loaded host the renamed palace could still reopen on a read-only snapshot. A lock still held when the wait expires, including one held by another process, is `Busy` with nothing changed ([#10035](https://github.com/bobmatnyc/trusty-tools/issues/10035))
- Above the exhaustive-scan threshold, a drawer could go missing from a search for its own text after an upsert elsewhere, until the palace reopened. The upsert re-tested only the point it evicted from a neighbour list, not the points the graph reached only through that one; it now walks on from every evicted point its search misses and scans each point behind it that the graph no longer reaches ([#10186](https://github.com/bobmatnyc/trusty-tools/issues/10186))

### Changed

- The kuzu import reads each refusal's rule from trusty-common's `find_secret_spans` instead of guessing it from the token's shape with its own copy of the prefix lists. The `refusals by rule` line can now show `jwt` and `private_key_block`; a provider key written after `=` or `:` is counted as `provider_prefix` rather than `base64_blob` or `mixed_case_alnum`; the `other` label is gone ([#8623](https://github.com/bobmatnyc/trusty-tools/issues/8623))
- `trusty-memory audit secrets` classifies the hits trusty-common reports for each refused drawer instead of re-tokenizing the drawer itself, so a PEM private-key block counts as one hit ([#8623](https://github.com/bobmatnyc/trusty-tools/issues/8623))
- trusty-memory now builds as Rust edition 2024, the workspace edition, so the storage engine can move into this crate without being rewritten for edition 2021. No behaviour change: every 2024 migration-lint hit was audited and none alters what the crate does; no public `impl Trait` return changes the lifetimes it captures; and the source is reformatted under the 2024 style ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- trusty-memory's own code now names the storage engine as `crate::engine` (library) or `trusty_memory::engine` (binaries, tests, examples) instead of `trusty_common::memory_core`. No behaviour change; the `trusty_memory::engine` re-export is unchanged, and `scripts/check_engine_import_path.sh` now scans trusty-memory too, so the engine can move into this crate without another import sweep ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- trusty-memory now owns the storage engine: `trusty_memory::engine` is a module of this crate, compiled under every feature set including `--no-default-features`, instead of a re-export of `trusty_common::memory_core`. Item paths under `trusty_memory::engine` are unchanged. Two visible effects: a palace backup's `manifest.json` `writer_version` is now trusty-memory's version (the number `--version` prints) rather than trusty-common's, and the engine's log events carry the `trusty_memory::engine::…` target, so `RUST_LOG=trusty_common=…` no longer selects them ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- `FilterReject::PotentialSecret` now carries `offset` (the byte offset of the hit in the caller's content) and `rule` (a `SecretRule`) instead of `token`, a preview holding the first four characters and the length of the flagged value. The error message names the offset and the rule label, and each refusal logs one WARN line with the same two fields; neither carries any part of the value or its length ([#9748](https://github.com/bobmatnyc/trusty-tools/issues/9748))
- The `FormatNeedsMigration` and `FormatTooOld` error messages say what to do next. `FormatNeedsMigration` no longer says "one behind": it names the palace's format and tells the operator to restart the daemon that owns the palace (the trusty-memory daemon, or `tm daemon run` for the Session Manager and portfolio palaces), which migrates it behind a verified backup, then retry, and says `trusty-memory doctor` lists palaces still awaiting migration. `FormatTooOld` tells the operator to install a release that migrates the palace's format, start its daemon once, then retry with this release ([#9918](https://github.com/bobmatnyc/trusty-tools/issues/9918))
- The palace format migration runs one `kg.redb` step per format, from the format `kg.redb` holds up to the supported one, and the 0 -> 1 triple-key rewrite that 0.35.0 removed is restored as the first step. Each step refuses a KG whose markers do not name the format it moves from, or that holds an undecodable legacy row, and commits nothing when it refuses ([#9918](https://github.com/bobmatnyc/trusty-tools/issues/9918))

## [0.35.0] — 2026-10-12

### Breaking

- Picks up palace format 2 from trusty-common: the daemon migrates each format-1 palace to format 2 at startup, a format-0 palace is refused `FormatTooOld`, and a migrated palace is refused by trusty-memory 0.33.x. `doctor` reports a format-1 palace as needing migration. Rollback: restore the backup, delete `index.usearch.redb`, run `palace_reembed` with `dry_run: false` (0.33.0 defaults it to `true`, which re-embeds nothing). trusty-memory 0.32.0 and 0.32.1 already refuse a format-2 palace; binaries older than 0.32.0 have no format gate and must not open one (#9275).

### Added

- `trusty_memory::engine` re-exports the memory storage engine (`trusty_common::memory_core`) under every feature set, including `--no-default-features`. Each item has the same type through both paths, so a consumer can switch its imports to `trusty_memory::engine` now (#9270).
- `palace_verify_embedded` answers `chunk_check`, `chunk_check_error`, `embedder_ready`, and `embedder_state` (`ready`, `warming` or `failed`) with `embedder_error` naming a failed startup warm-up, so a caller can tell a warm-up in progress from one that failed (#9275).
- `memory_remember` and `memory_note` accept an optional `verify`: the command that re-reads a Tier C slot's fact, e.g. `gh pr view 123 --json headRefOid`. It needs `fact_key`; a `verify` without one, or an empty one, is an error and nothing is written. `memory_list` reports `verify` per drawer (null when none, and always null for a drawer with no `fact_key`). If the command fails to record after the drawer commits, the drawer is still indexed for BM25 and announced, and the call then returns the error. A later write to the same slot closes the retired drawer's command. Palace export does not carry the command, since export already skips Tier C slots (#9390).

### Fixed

- `memory_recall`, `memory_recall_deep` and `memory_recall_all` no longer return a drawer past its `expires_at` while the embedder is warming. The BM25 lexical lane hydrated its hits without the expiry check the other recall layers apply, so an expired Tier C slot matching the query came back. The drawer is skipped, not deleted; `memory_list` still lists it (#9390).
- While the embedder is warming, `memory_recall`, `memory_recall_deep` and `memory_recall_all` fetch more BM25 hits when expired Tier C slots fill the lexical window, up to the same 1024-hit cap as the vector lanes. Before, 20 or more expired slots matching the query hid the live slot. Nothing is deleted (#9390).
- A tool call or service request against a palace refused over its on-disk format (`FormatTooNew`, `FormatNeedsMigration`, `FormatTooOld`, `FormatMarkerMismatch`, `FormatMarkerUnreadable`, `FormatMigrationFailed`) now answers JSON-RPC `-32006` (refused) instead of `-32603` (internal error). The message still leads with the variant name. Backup, disk-space and I/O failures stay `-32603` (#9665).

### Changed

- `palace_verify_embedded` reports a drawer with missing chunk rows under `missing`, and `verified` is false while the chunk-count check could not run. `palace_reembed` reports and repairs short drawers (`short`, `still_short_ids`, `chunk_check`), and `palace_embed_sweep` rows carry `short` and `chunk_check`. The kuzu import rewrites a drawer's whole chunk group (#9275).
- Version 0.34.0 was skipped on purpose and never published or tagged; 0.35.0 follows 0.33.0 on crates.io (owner ruling Dfa).

## [0.33.0] — 2026-10-10

### Added

- `memory_remember` accepts an optional `type` (`Ruling`, `Decision`, `Status`, `Turn` or `Reference`, any case). The drawer is stored with that type and `memory_list` reports it as `drawer_type`; without `type` the heuristic classifier runs as before. Any other value, including `UserFact` or a non-string, is an error and nothing is written. `memory_note`, `memory.remember_async` and HTTP create-drawer are unchanged (#9144).
- `trusty-memory doctor` reports a palace the daemon has yet to migrate to this binary's format as "needs migration by the daemon" (a warning), apart from a palace it refuses (#9274).
- `doctor` warns that a palace's format could not be verified when its `kg.redb` is held by a running daemon or needs crash repair, instead of reporting it current (#9274).
- The daemon now warns once per alias when a chat store written before the alias redirect (#9544) still sits in the alias's own directory (`<root>/<alias>/chat_sessions.redb`). The warning names the file, its size and the target palace, and tells the operator to back the file up, then merge it by hand or delete it. The file is never opened or changed. Refs [#9612](https://github.com/bobmatnyc/trusty-tools/issues/9612)

### Fixed

- Recall now treats an unkeyed drawer tagged `checkpoint` as a session snapshot: a stale one loses score by age like a `status` drawer, composing with the Status/Turn type factor, and a live fact key still exempts it. Tag matching stays exact (#9391).

### Changed

- Recall ranking reads the drawer type. A `Ruling` or `Decision` drawer counts as a ruling, like a ruling tag, for snapshot demotion and the cross-palace rulings leg. A `Status` drawer's score is multiplied by 0.8 and a `Turn` drawer's by 0.7, on top of any snapshot decay; a drawer holding a live `fact_key` slot is exempt (#9144).

## [0.32.1] — 2026-10-10

### Breaking

- `DaemonEvent` is now `#[non_exhaustive]` and gains the `PalaceRenamed` variant. An exhaustive `match` on it outside trusty-memory no longer compiles; add a `_` arm. Shipped as a patch release by owner ruling (VERSIONING 2026-09-26) (#9544).

### Added

- `palace_rename` (MCP tool and raw RPC method): move a palace to a new id. Drawers, vectors, triples, rooms, wings and chat sessions move with it and their counts are verified unchanged; the old id becomes an alias of the new one. Refuses an alias source, a target that is an alias of another palace, and an existing target unless it is empty and `replace_empty` is set (the empty target moves to `<data root>/.trash`). Refusals answer `-32006`, a missing source `-32004`, a path-shaped id `-32602` (#9544).
- A `palace_renamed` daemon event announces each rename (#9544).

### Changed

- `palace_update` now takes the palace write lock. It waits for an in-flight `palace_rename` instead of recreating the old palace directory, and an old id relabels the renamed palace. A lock still busy at its bound is an error; the update is never saved unlocked (#9544).

## [0.32.0] — 2026-10-10

### Added

- `memory_list` reports a read-only `fact_key` on every drawer: the ADR-0028
  Tier C slot the drawer holds, or `null` when it holds none. A drawer that a
  later write to the same slot displaced reads `null`, so a client can resolve
  a slot to its one current drawer id from the listing (#9340).

### Fixed

- Under redb 4.3, a table iterator keeps returning an error after its first one. Five trusty-memory readers discarded that error and now report it (#8254).
- `ActivityLog::list` no longer spins forever or returns a truncated feed as success when a row cannot be read.
- `ActivityLog::prune` no longer collects an empty eviction batch on a read error, which left its loop spinning on an unchanged row count.
- `backfill-report` records a palace whose room registry cannot be read as failed, instead of listing every drawer under a short id.
- The no-palace index marks a palace `unreadable` when its wing or room registry cannot be read, instead of reporting zero wings or no rooms.
- A palace alias and the palace it points at now share one write lock and one chat-session store, so concurrent identical writes through both no longer slip past the duplicate gate, and a chat call through an alias no longer creates a second session database under the alias name (#9544).
- Creating a palace whose name is a live alias now answers JSON-RPC code `-32006` (refused) instead of `-32603` (internal error); the service layer reports it as a conflict (#9544).
- Dream status for a palace alias reads the target palace's dream stats instead of answering not-found (#9544).

### Changed

- Opening a palace by id over MCP now reports a palace-format refusal (for example a palace written by a newer release) as a refused error whose message names the variant, such as `FormatTooNew`, instead of an internal error (#9274).

## [0.31.0] — 2026-10-09

### Breaking

- `HealthResponse` gains `hnsw_wedged_palaces` and `hnsw_abandoned_ops_in_flight`, and `PalaceLock` gains the `Hnsw` variant; consumers that construct `HealthResponse` or match `PalaceLock` exhaustively must update.

### Added

- A CLI contract snapshot test pins the trusty-memory clap tree (subcommand paths, flag names and short aliases, positional arity, value types, binary names and the usage-error exit code) and fails on a rename, a removal or an optional argument turning required (ADR-0066 D4, #9277). Refresh deliberately with `UPDATE_CLI_CONTRACT=1`.
- The daemon answers `memory.protocol` with a monotonic `protocol_version`
  (`transport::methods::protocol::PROTOCOL_VERSION`, now 1), pinned to its
  wire surface by a test. The CLI, the hooks and the `serve --stdio` bridge
  check it before calling the daemon and refuse a daemon from another release
  with `MemoryProtocolError`. A daemon that predates the handshake is still
  called, so a client installed before the daemon restarts keeps working
  ([#9288](https://github.com/bobmatnyc/trusty-tools/issues/9288)).
- `/health` lists open palaces whose HNSW vector store tripped its op breaker as `hnsw_wedged_palaces` (id plus abandoned-operation count), reports `hnsw_abandoned_ops_in_flight` (HNSW operations abandoned at their budget whose task still runs, across every palace), and reports `status: "wedged"` while either is non-empty or above zero (#9487). The gauge keeps `/health` from going back to `ok` when a palace with a stuck operation is evicted from the handle cache.

### Fixed

- `write_project_pin` re-reads the pin on disk first. It refuses to overwrite a
  pin with a newer `schema_version`, or one it cannot read or parse, and it
  keeps the unknown fields of the pin it replaces, so `trusty-memory link
  --force` no longer drops a field a later release added (ADR-0067 D2, #9274).
- `memory.health` now reports a wedge when an HNSW `upsert` or `search` has been blocked past the wedge threshold, naming the palace and `stalled_lock.lock: "hnsw"`. Before, a graph call left blocked after its timed-out future was dropped read as healthy with 0 in flight (#9487).
- `trusty-memory doctor` names the restart for an HNSW wedge: `launchctl bootout gui/$(id -u)/com.trusty.memory`, then `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.memory.plist` (#9487).

## [0.30.0] — 2026-10-09

### Breaking

- The daemon, the CLI and every server module now sit behind a default `server` feature; `daemon` stays as its alias for all of 1.x. A `default-features = false` build no longer compiles `MemoryMcpService`, `AppState`, the tool handlers or any `commands::*` item, and its dependency tree carries no trusty-mcp, clap or rusqlite. Both binaries, `trusty-memory-mcp-bridge` included, now have `required-features = ["server"]`. Breaking: `default-features = false` builds no longer include the daemon/server API, so enable `server` or `mcp-schema` (#9269).

### Changed

- Requires trusty-common 0.55.1, so a locked install carries the HNSW exact-scan deadlock fix ([#9487](https://github.com/bobmatnyc/trusty-tools/issues/9487), [#9492](https://github.com/bobmatnyc/trusty-tools/pull/9492)).

### Added

- New `mcp-schema` feature: compiles only the MCP tool schema (`tools::tool_definitions*`, `openrpc`) and `MemoryMcpService`, for a host that merges the schema into its own `rpc.discover` without linking the daemon. `server` implies it. The default build and its generated README tool table are unchanged (#9269).

## [0.29.6] — 2026-10-08

### Changed

- Requires trusty-common 0.54.5, so `memory_remember` writes a `superseded_by` edge when it retires a fact_key incumbent and recall ranks the replacement above the retired fact ([#9433](https://github.com/bobmatnyc/trusty-tools/issues/9433), [#9470](https://github.com/bobmatnyc/trusty-tools/pull/9470)).

## [0.29.5] — 2026-10-08

### Changed

- `memory_recall_all` now searches only the palaces already loaded in memory by default and opens none (ADR-0071, #9299). This reverses the #4637 rule: a drawer in an idle palace is found only with the new optional `scope: "all"`, which keeps the old full search over every non-empty palace on disk, with no time budget. An unknown `scope` is an error.
- Every `memory_recall_all` response, on the MCP tool, the chat tool and `MemoryService::recall_all`, reports `scope`, `coverage` (`"complete"` or `"partial"`), `palaces_total`, `palaces_searched`, `palaces_skipped`, `palaces_not_searched`, `not_searched_by_reason`, `open_failed` and `search_failed` (#9299). `palaces_total` always equals searched plus skipped plus not searched. The chat tool and `MemoryService::recall_all` move from a bare array to an object with `results`; `MemoryService::recall_all_scoped` takes the scope.
- A palace that fails to open during `scope: "all"` is listed in `open_failed` and no longer counted in `palaces_searched`, which used to count attempted opens (#9299).
- A palace whose recall errors after it opened, in either scope, is listed in `search_failed` and no longer counted in `palaces_searched`, so `coverage` reads `"partial"` instead of `"complete"` while its results are missing (#9299).
- A recall_all search no longer resets the idle clock of the palaces it searches, so it no longer keeps the resident set from idle eviction (#9299).
- `not_searched_by_reason` names `not_resident`, `open_failed`, `filter_failed` (the default scope's empty-palace check failed, so its cold palaces stay unclassified), `search_failed` (the palace opened but its recall errored) and `top_k_zero` (`top_k: 0` searches nothing). Only non-zero reasons appear (#9299).
- Both scopes demote a drawer superseded through a `superseded_by` edge below its replacement before the cut, as every other recall surface does (#9299, #9421).

### Fixed

- Recall no longer halves a drawer whose `superseded_by` edge names a drawer that does not exist in the palace. An edge counts only when its replacement is in the in-memory drawer table or has a redb drawer row (ADR-0028 C9). When that existence read fails, the edge is not honoured and a WARN names the palace and both drawers; recall still answers. Existing dangling edges are left in place (#9462).

## [0.29.4] — 2026-10-08

### Added

- Recall ranks a drawer that another drawer superseded through a `superseded_by` KG edge below its replacement, on every recall surface. The superseded drawer keeps half its score when its replacement is not in the result window, so it stays recallable as history. A drawer with no edge keeps its score and rank. If the edge lookup fails or takes longer than 200 ms, recall logs a warning and answers without this demotion (#9421).
- A ruling that `memory_recall` or `memory_recall_deep` folds in from a user-scope rulings palace is demoted the same way: each rulings palace reads the edges among its own hits from its own KG, inside the rulings leg's time bound. A failed or late read logs a warning naming that palace and skips demotion for that palace only. A superseded ruling no longer takes a reserved rulings-floor slot, so the floor cannot lift it above its replacement (#9421).

### Fixed

- BM25 recall no longer serves stale text for a drawer whose content changed under the same id. The coverage probe compared drawer ids only, so the startup sweep and the repair sweep reported an edited drawer as indexed and never re-indexed it. The probe now compares each drawer's current text with the indexed text, and re-indexing replaces the old postings. Existing snapshots load and serve unchanged, with no migration or full rebuild (#8246).
- A dream cycle that merges near-duplicate drawers or adds consolidated drawers now queues its palace for BM25 repair, so the merged text is searchable after the next repair pass (default 300 s) instead of after a daemon restart. A dream cycle that fails also queues its palace, because merges it persisted before the failure have changed drawer text (#8246).
- The rulings rank floor lifts a ruling on a query of three or fewer content terms only when the ruling holds every term. Before, two incidental matches out of three (for example "live" from "live-check" and "version" from a `--version` flag) lifted an unrelated ruling to rank 3. A four-term query now needs three shared terms, up from two (#9143).
- The rulings rank floor keeps two-character query terms, so "ruling e1" lifts only a ruling that mentions E1. Before, `e1` was dropped and every ruling that says "ruling" answered the query. Common two-letter words (`am`, `go`, `id`, `vs`, `hi`, `oh`, `is`, `to` and others) stay stop words (#9279).
- `memory_recall` and the other recall surfaces rank a drawer first when the query names a rare id with a digit, such as `e1`, `v2` or `#42`. A two-letter word without a digit, such as `pm` or `pr`, does not change the ranking (#9279).
- Recall ranks tied drawers by score, then layer, then drawer id, in both the BM25 fusion sort and the stale-snapshot demotion sort. Before, tied drawers kept the vector lane's order, which a reopened palace could change (#9280).
- The daily drawer-count snapshot no longer records palaces the daemon itself holds open as unavailable (#9283). The snapshot and the idle-evict sweep now share a gate, so a sweep cannot take a resident handle out of the registry mid-count, and an unreadable palace is re-tried three times before it is recorded. On the reporting host this was 61 of 102 palaces, which could never turn the check red.
- A resident palace is counted from its store's `DRAWERS` rows through the daemon's own handle, the figure a disk read gives (#9283). Its in-memory list can also hold deleted L1-snapshot drawers, so a palace counted resident one day and from disk the next showed a drop no journal explains.
- A palace whose count is still unavailable is logged at `warn` with its reason, the reason is stored on its `drawer_counts.jsonl` line, and `trusty-memory doctor` warns with `N palace(s) uncountable: <palace>: <reason>` instead of passing (#9283).
- The drawer-count check also warns, naming the palace and the error, when a palace's deletion journal cannot be read; it used to pass with the palace listed only in a trailing note (#9283).
- `trusty-memory doctor` no longer exits 1 on the first day of drawer-count history: one snapshot per palace is now a `baseline pending` warning, not an undetermined check (#9283).

## [0.29.3] — 2026-10-06

### Fixed

- `memory_recall_all` opens the palaces of each batch up to four at a time instead of one after another. Batch size, the empty-palace skip, and the release of every palace the call opened are unchanged (#9141).

## [0.29.2] — 2026-10-06

### Added

- `doctor` checks drawer-count stability (#9283). The daemon records one drawer count per palace per UTC day in `<data_root>/drawer_counts.jsonl` (90 days kept; a palace it cannot read is recorded as unavailable, never zero). The check turns red when a palace's newest drop exceeds the deletions its `maintenance_deletions.jsonl` journals, and warns when a palace disappears.
- `trusty-memory doctor --drawer-report [--days 7] [--json]` prints each palace's daily counts, net delta, journaled deletions by reason and unexplained drops, with a `N/7 clean` footer; it exits 1 on any unexplained drop (#9283).
- `trusty-memory doctor --ack-drop <palace> --count N --reason TEXT [--ack-day YYYY-MM-DD]` records an operator acknowledgement that explains a drop the journal cannot (#9283).

## [0.29.1] — 2026-10-06

### Fixed

- `memory_recall` and `memory_recall_deep` now keep a user-scope ruling that answers the query inside `top_k`, even when many project drawers outscore it. After the score sort, each folded ruling whose content holds at least half of the query's content terms (and at least two) is lifted to rank 3 or better, in a reserved slot inside the cut. The leg still adds at most `ceil(top_k / 3)` rulings, and a ruling the query is not about keeps its score rank (#9143).

## [0.29.0] — 2026-10-06

### Added

- `trusty-memory doctor` warns when the daemon reports a palace lock held past a stall threshold, naming the lock, the palace and how long it has been held. The threshold defaults to the write-lock timeout (60 s) and is set with `TRUSTY_DOCTOR_LOCK_STALL_SECS`; below it the "N in flight, oldest Ns" line is unchanged, and a held-lock report doctor cannot read is "undetermined", not a pass ([#8751](https://github.com/bobmatnyc/trusty-tools/issues/8751))
- `trusty-memory palace reclaim [--dry-run] [--json]` lists what a reclaim would remove, with path, size, mtime, palace and reason: `*.v2-incompatible` files, `kg.redb.*.bak` backups, empty palaces idle 30+ days, directories without `palace.json`, a stale `uds_addr`, and trusty-code e2e fixture turn drawers. The dry run is read-only: drawer tables are read from private copies (#9140).
- `trusty-memory palace reclaim --apply --manifest <FILE>` acts only on the items in a reviewed `--json` dry run that a fresh scan still lists unchanged (same path, size and mtime, or same palace and drawer id). Each item moves by rename to `<palace-root>/.trash/<UTC-date>-reclaim/` at its relative path, recorded in that dir's `manifest.json`. A palace whose store the live daemon holds open is skipped; fixture drawers are exported to the trash as JSON and then removed through the daemon's `memory.drawer_delete`. Any item left in place makes the exit non-zero. The command help documents a manual restore from `manifest.json` (#9140).
- `trusty-memory palace reclaim --purge-trash` deletes reclaim trash dirs more than 7 days old. It removes only real directories directly under `<palace-root>/.trash/` that are named `<YYYY-MM-DD>-reclaim` and hold a `manifest.json`, and refuses a root that is `/`, the home directory, or an ancestor of it (#9140).
- `TRUSTY_MEMORY_RULINGS_PALACES` (optional, comma-separated palace ids, e.g. `<palace>,<palace>`) names user-scope palaces whose ruling-tagged drawers (`bob-ruling`, `owner-ruling`, `ruling`, `bob-decision`, `decision`, `standing-rule`, exact match) join `memory_recall` and `memory_recall_deep` at layer 1. Only those two MCP tools, on their ready path, get this leg; the warming path, `memory_recall_all`, the `MemoryService` methods and the chat surfaces do not. The leg runs only for an unscoped recall (no `room` or `wing`) and never in multi-tenant mode. The daemon reads the variable at startup; an `AppState` built any other way has no leg. Each palace is searched on the blocking pool, with the same BM25 fusion as the project hits, under a 500 ms bound: a third of the prompt hook's 1.5 s budget, so a stalled rulings palace never times the hook out. A failed palace is skipped for 60 s. Overlapping recalls each search a palace. A search that outlives the bound keeps running; while it runs, later recalls report that palace as `in_flight` and start no new search, and its own outcome, success or failure, is what the next recall sees. Rulings are de-duplicated by drawer id and content hash and contribute at most `ceil(top_k / 3)` hits. A palace that is absent, unreadable, failing or slow is reported in a `rulings_degraded` list of `{palace, reason, cached}` in the recall response, where `reason` is a fixed code (`absent`, `unreadable`, `search_failed`, `task_failed`, `timed_out` or `in_flight`) and `cached` is `true` when a recent failure was repeated without trying the palace; the error detail goes to the log only, and the project hits are still returned; the field is absent when nothing failed. Unset or blank, the variable changes nothing: no extra palace is opened and the response has no new field (Refs [#9143](https://github.com/bobmatnyc/trusty-tools/issues/9143))

### Fixed

- Recall demotes stale session snapshots below current rulings: a drawer tagged `status`, `resume-target`, `snapshot` or `session-snapshot` (exact tag match), or typed `SessionEvent`, keeps `0.5 + 0.5 * 0.5^(age_hours / 24)` of its score; a future `created_at` counts as age zero. Ruling-tagged drawers and live `fact_key` slots are exempt; nothing is deleted. Surfaces that demote: the MCP tools `memory_recall`, `memory_recall_deep` and `memory_recall_all` (ready and embedder-warming paths, and the daemon RPC methods that forward to them), `MemoryService::recall`, `MemoryService::recall_all` and the new `MemoryService::recall_ranked`, the chat tools `recall_memories` and `memory_recall_all`, and the chat context injection, which now route through those service methods; the chat recall tool and the chat context injection now also get the BM25 fusion MCP recall applies, while chat recall-all, like `MemoryService::recall_all`, has no BM25 lane. Each surface fetches about `2 * top_k` candidates (capped at 200) before demoting, so a hit just past `top_k` can be lifted; a hit ranked below that window is not. The score sort uses a total order, so a NaN score cannot unorder the others (Refs [#8246](https://github.com/bobmatnyc/trusty-tools/issues/8246), [#9142](https://github.com/bobmatnyc/trusty-tools/issues/9142))
- `palace legacy-kg --apply` holds back every legacy drawer the dream dedup pass would merge: a verbatim repeat inside the import, or a drawer scoring at least the dream threshold (0.95 cosine) against a live drawer or one already kept. Live drawers that have no vector are embedded before the screen, so the screen sees them too; any it still cannot embed are counted in the report as not screened. The report lists the first 20 held-back drawers with the drawer each duplicates and the score, then "… and N more". A screen that cannot embed fails the apply before any write. With `--no-embed` or `--include-content-duplicates` the screen does not run; the dry run and the apply report both name the flag and say the dream pass may merge the imported drawers (#8729).
- `kg-rebuild --purge-stale-subjects` and `--merge-punctuated-twins` now take the data root's maintenance lease before the rebuild step and hold it until both passes finish. While another process holds the lease, the command refuses, names the holder's pid, and writes nothing. A lease file that cannot be opened also refuses. `--dry-run` still needs no lease (#8744).
- `trusty-memory stop` now asks the `com.trusty.memory` LaunchAgent for its pid first and stops a running unit by label (`launchctl kill SIGTERM`), waiting the shared termination grace for it to drain. It no longer reports "No daemon running" while launchd runs a daemon the process-table scan missed. The unit stays loaded; `service stop` still unloads it. A failed `launchctl kill`, a daemon still alive after the grace, or a unit launchd cannot report on fails the stop. Only launchd's not-found answer to `launchctl print` (exit 113, "Could not find service") counts as "not loaded"; any other failure is an error (#8750).
- `trusty-memory service start` now kickstarts a loaded unit that has no running process, such as the one `stop` leaves behind. Before, the unchanged unit was left as is and the daemon stayed down. A kickstarted unit that still has no process after 10 seconds fails the command. The `stop` message names `trusty-memory service start` as the command that brings the daemon back (#8750).
- `trusty-memory doctor` no longer reports a running daemon's `maintenance.lock` lease as a stale lock to remove. The `palace locks` row probes the pid the lease holder recorded: a live holder is named and never offered for removal, a dead holder is still reported as stale, and an unreadable lease or failed probe reports "cannot determine" instead of "stale" ([#8751](https://github.com/bobmatnyc/trusty-tools/issues/8751))
- `trusty-memory stop` with `TRUSTY_DATA_DIR_OVERRIDE` set no longer stops the live `com.trusty.memory` launchd unit. It stops only the daemon serving the override's own socket, identified by the kernel's peer pid and confirmed as a `trusty-memory` daemon in the process table. When no daemon can be proven to own the override's data dir, or the override is blank, it exits non-zero and signals nothing (#9140).
- `trusty-memory service install`, `service start` and `service stop` refuse to run while `TRUSTY_DATA_DIR_OVERRIDE` is set, because each acts on the live launchd unit (#9140).
- `memory_recall_all` skips palaces that hold no drawer without opening them, and its response reports `palaces_searched` and `palaces_skipped`. On a 104-palace sandbox copy of the live estate, 61 palaces are skipped and the median call drops from 29.4 s to 7.9 s with the same top 5 (#9141).
- The dream scheduler reaches every palace on disk. Per-palace loops still cover the palaces open at startup (at most `TRUSTY_MEMORY_MAX_OPEN_PALACES`, default 64); a rotation task now dreams the rest, one palace per dream interval, when a palace has not dreamed for an hour. It opens a closed palace through the LRU cache, so the open-handle count stays within its bound, and releases it afterwards (#9173).

### Changed

- A user-initiated forget (`memory_forget` over MCP, or the drawer delete on the service API) now logs one `info` line when a drawer is actually removed. The line names the resolved palace id (`palace`), the palace name the caller used (`requested`), the drawer id and the caller (`mcp`, `http`). It is written before the lexical-index delete, so a forget that fails there still logs the removal. A forget of an id that is not stored logs nothing (#8729).
- A tool method called over the socket against a palace that has no `palace.json` now answers JSON-RPC `-32004` (not found) instead of `-32603` (internal error). Any other tool failure keeps `-32603`. Callers such as the catch-up digest can now tell "this project has no palace yet" from a daemon fault (#9026).

## [0.28.2] — 2026-09-28

### Breaking

- trusty-memory 0.28.2 ships a public-API break under the internal numbering
  policy (owner ruling 2026-09-26); recorded in `scripts/semver-accepted-breaks/trusty-memory-0.28.2.txt` (Refs #8699).

### Fixed

- Tests that write process env (bm25 knobs, `FASTEMBED_CACHE_*`, `TRUSTY_DATA_DIR_OVERRIDE`, `TRUSTY_MEMORY_PALACE`, `TRUSTY_DREAM_DISABLED`, the idle-evict and bm25-lane knobs) and the tests that read those paths now share one lock, so a parallel sibling can no longer point a test at the wrong data dir or palace (#5937). Test-only.
- A source-scan ratchet fails the build when a lib test writes the environment without `commands::env_test_lock()`; known exceptions are listed with a reason (#5937). Test-only.
- Two `trusty-memory serve --foreground` daemons started at the same moment on one data root no longer both serve. Previously both could prove the socket free, bind it and run, with one stranded on a socket nothing could reach; now exactly one binds and the other exits with an error naming the socket (refs [#8759](https://github.com/bobmatnyc/trusty-tools/issues/8759))
- `discovers_trusty_git_analytics_alias` and `dispatch_discover_aliases_inserts_new_and_dedupes` build their `tga` → `trusty-git-analytics` workspace in a tempdir instead of reading `crates/trusty-git-analytics`, which left this workspace (#8824). Test-only.

### Removed

- The unused `commands::daemon_lock` module (`acquire_lock`, `DaemonLock`, `read_lock_pid`, `pid_alive`, `lock_file_path`). Nothing has called it since the daemon moved to a Unix socket (#6286), and its empty-file window let two callers both take the lock; the socket's bind lock is the daemon lock now (refs [#8759](https://github.com/bobmatnyc/trusty-tools/issues/8759))

## [0.28.1] — 2026-09-27

### Breaking

- trusty-memory 0.28.1 ships a public-API break under the internal numbering
  policy (owner ruling 2026-09-26); recorded in `scripts/semver-accepted-breaks/trusty-memory-0.28.1.txt` (Refs #8699).

### Added

- `trusty-memory palace deletions <palace> [--drawer <uuid>] [--limit N] [--json]` lists the drawers the dream and purge passes deleted, with the reason, the pid of the deleting process and, for a dedup, the surviving drawer and its similarity score. It is read-only and safe with the daemon up. A pass that deletes drawers now also logs a one-line summary at `warn`, so it shows at the daemon's default log level (#8732).

### Fixed

- A writer (`serve --foreground`, `kg-rebuild`) runs dream and TTL-purge maintenance only while it holds its data root's maintenance lease; a second writer on the same root keeps serving reads and writes but deletes nothing, and a manual dream run there answers `Conflict`. The holder's pid is logged at warn on acquisition and kept in `maintenance.lock` (#8733).
- The CLI one-shots respect the same lease. `palace legacy-kg --apply` and `rooms backfill --apply` still import or register while another process holds it, but their open deletes no expired row; `palace compact` refuses and names the holder's pid. A `--dry-run` open never purges (#8733).
- The MCP tools `palace_dream`, `dream_consolidate_room` and `palace_compact` refuse, with the same message as a refused dream run, in a process that does not hold the maintenance lease, and change nothing (#8733).

## [0.28.0] — 2026-09-26

### Added

- `trusty-memory palace legacy-kg <palace>` reports the drawers a pre-redb SQLite `kg.db` still holds that `kg.redb` lacks, plus unreadable rows, legacy triples, missing drawers whose content a live drawer already holds, and `.v2-incompatible` files. It reads a private copy of `kg.db` and its WAL, so rows only in `kg.db-wal` count; a copy taken while either file changed is retried once, then refused. It is a dry run by default; `--apply` imports the missing drawers with their original id, room and timestamps, then embeds them so recall finds them. A missing drawer whose content a live drawer already holds under another id is skipped and reported as `content_duplicates`; `--include-content-duplicates` imports it anyway. A drawer held only in the L1 snapshot counts as missing and is imported, and the imported copy replaces the L1 entry in memory. `--apply` refuses a `kg.redb` or vector index it cannot open read-only rather than let the write open recreate it, and prints its report before failing on an embed error. It never deletes or rewrites `kg.db`, and a re-run imports nothing ([#8434](https://github.com/bobmatnyc/trusty-tools/issues/8434))

### Fixed

- A write parked in redb no longer keeps `trusty-memory` alive after a graceful shutdown (#8314). The binary tears its runtime down within what the termination grace window (launchd's `ExitTimeOut`) has left since the shutdown signal, less 1 s, instead of waiting for every blocking task. A slow but finite KG commit that fits in that window finishes and closes the store cleanly; a stuck one is abandoned and logged, and the process exits so the palace's file locks are released. redb commits are atomic, so the next start opens the last committed state.
- `palace_delete` without `force` now refuses a palace whose legacy `kg.db` holds drawers `kg.redb` lacks, holds legacy triples, or cannot be read, or which still has a `.v2-incompatible` file. This check runs before the has-drawers check, so a palace with live drawers and unimported legacy data gets the legacy-data refusal, which carries no hint to pass `force`. It also refuses a palace it cannot open or whose drawer table loaded degraded, instead of deleting it unchecked. Before, it deleted that data with no copy left. The `palace_delete` tool schema now states that `force` also destroys unimported `kg.db` data ([#8434](https://github.com/bobmatnyc/trusty-tools/issues/8434))
- `palace legacy-kg` now screens every drawer it would import with the same secret check and quality gates a live `memory_remember` write runs, including the 8-token minimum. A refused drawer is not imported; the report counts refusals as `rejected_secret` and `rejected_noise=N (too_short=M)` and lists each refused id with its reason, never its content. The dry run prints the same counts, so they are visible before `--apply` ([#8434](https://github.com/bobmatnyc/trusty-tools/issues/8434))
- New `palace legacy-kg --allow-short` flag skips the 8-token minimum alone, as `memory_note` does, so short drawers can be imported on purpose. The secret check, blocklist, word-count and noise-pattern gates still apply; no flag bypasses the secret check. The flag works on a dry run too, and a dry run without it says how many `too_short` drawers `--allow-short` would import ([#8434](https://github.com/bobmatnyc/trusty-tools/issues/8434))
- `palace legacy-kg --apply` now copies `kg.redb`, `index.usearch.redb`, `kg.db` and its `-wal`/`-journal` sidecars into `<palace>/legacy-kg-backup-<timestamp>/` before it writes, and checks each copy's size and SHA-256 against the original. It writes a `MANIFEST.sha256` and prints the backup path and each verified file. If any copy fails or does not verify, `--apply` writes nothing and exits non-zero ([#8434](https://github.com/bobmatnyc/trusty-tools/issues/8434))

## [0.27.2] — 2026-09-26

### Added

- `trusty-memory audit secrets --count-only [--palace <id>] [--json]` re-screens every stored drawer with the current `check_secret` filter and prints counts only: drawers scanned, drawers refused, a per-`FilterReject` breakdown, and two `KEY=value` counters (`key_value_first`, `key_value_only`) for the value half #8589 started screening. No drawer text, id or token preview is printed. Each palace store is read from a private temporary copy, so the scan writes nothing to any palace, takes no lock, and is safe while the daemon runs. A scan that could not see everything fails: each palace line carries `store=read|absent|error` and an `unreadable=` count of undecodable drawer rows, and the command exits non-zero when any palace could not be read — including a denied stat or a torn copy — or held unreadable rows. Store copies left by a killed run are swept after an hour, and Ctrl-C deletes the current run's copies (#8645).

## [0.27.1] — 2026-09-25

### Fixed

- kuzu-import no longer refuses identifier paths, Google doc URLs and common
  identifier shapes as secrets, picking up the trusty-common 0.52.3 filter fix
  (Refs [#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))

## [0.27.0] — 2026-09-25

### Added

- `trusty-memory import kuzu` runs the palace's secret check on every string a kuzu store supplies that would become a tag or a triple, not only on memory content: user, session and other column values, metadata keys and values, `content_hash`, entity ids, names and types, relationship types, and `Memory.id`. A refused value is dropped and counted; a refused `Memory.id` refuses the whole memory, and the memory is listed as `(secret-shaped id)`.
- Each store line and the run totals tally the refusals by detector rule class (`provider_prefix`, `aws_key_id`, `base64_blob`, `mixed_case_alnum`, `other`) and never print the refused token.
- `import kuzu --update` retracts a kuzu-imported MENTIONS or RELATES_TO triple that the store no longer carries, and prints one line per retraction with its memory id; `--update --dry-run` counts the retractions without making them. Triples from other writers are never retracted, and neither are the edges of a drawer whose recorded store is another store that still exists.
- The store line and the totals count memories skipped for empty content, and count the edges in relationship tables the import does not map (`HAS_KEYWORD`, `CO_OCCURS_WITH`, `CONSOLIDATED_INTO`, `BELONGS_TO_SESSION`) by table.
- A palace locked by another process is refused with a message that names both possible holders, a daemon or another trusty-memory command.
- `trusty-memory import kuzu` discovers kuzu-memory stores (`<project>/.kuzu-memory/memories.db`, walking `$HOME` to depth 5 with `--discover`, plus any `--root`) or takes one with `--from`, and imports their memories and knowledge-graph edges (Entity nodes, MENTIONS, RELATES_TO) into the palace `resolve_palace` names for each project; every store line names the palace and the rule that chose it. A walk refuses to run while `TRUSTY_MEMORY_PALACE` is set, since that variable would send every store into one palace. The store is read read-only through kuzu-memory's own Python interpreter (`--python` overrides it; `--bridge-timeout-secs` bounds each export). Re-running is idempotent: each drawer carries the store's `Memory.id` as its identity plus its content hash, so a moved or re-cloned store imports nothing new; unchanged memories and already-active triples are skipped, a memory changed in kuzu since import is reported and rewritten in place only with `--update`, a secret-shaped memory is refused and its id reported, and an id another live store holds with other content is skipped and reported. A palace whose metadata or drawer table cannot be read is left untouched. `--dry-run` reads each palace from a temporary copy, so it writes nothing to the palace and leaves no export file behind. A real run refuses to start while the trusty-memory daemon is running: stop the daemon first.

### Fixed

- `trusty-memory stop` finds the running daemon again. The process scan never loaded each process's command line, so it matched no process at all and `stop` always reported "No daemon running". The scan now reads the command line and matches only daemon-mode processes (`serve --foreground`, `serve --http`); it no longer counts the `serve --stdio` bridge that each MCP client session runs, so `stop` does not cut a session off from its memory tools.
- `trusty-memory import kuzu` now refuses to run while the daemon is running, as documented; the same broken scan let it start while the daemon was still loading palaces and not yet listening on its socket.
- `trusty-memory stop` exits non-zero when a daemon is still alive after SIGKILL. It used to print a warning and exit 0, so a script that stopped the daemon before an import went on against a live daemon.

### Changed

- `trusty-memory migrate kuzu-data` is deprecated: it prints a warning and forwards to `import kuzu --from <path> --palace <name>`. `--limit` is refused, because `import kuzu` has no limit and ignoring the flag would turn a trial run into a full import; use `--dry-run` to preview.

### Removed

- The `commands::kuzu_migrate` redb reader (`KuzuEntity`, `KuzuRelation`, `entity_uuid`, `entity_to_drawer`, `relation_to_triple`, `discover_schema`, `read_entities`, `read_relations`, `ENTITIES_TABLE`, `RELATIONS_TABLE`). It read a `store.redb` layout real kuzu-memory stores never had; `commands::kuzu_import` replaces it.

## [0.26.2] — 2026-09-23

### Fixed

- `serve --stdio` answers `initialize` and `tools/list` from its own process, so a daemon that is unreachable during the MCP handshake no longer costs a client session its memory tools. The client marks a server that fails its handshake dead and never re-spawns it, which is how ten seconds of daemon downtime ended memory for a whole session (#8351).
- `serve --stdio` no longer exits when the daemon cannot be started. The failure is reported on stderr and the bridge keeps serving: tool calls answer with an error naming the socket while the daemon is down, and succeed on the next call once it returns, with no restart. This deliberately replaces the exit-on-unreachable-daemon behaviour of #1152, whose no-spawn half is unchanged — the bridge still never starts an unmanaged daemon (#8351).
- `serve --stdio` re-resolves the daemon socket for every forwarded request instead of trusting the path resolved at startup, so a bridge that resolved a stale path heals on the next call (#8351).

## [0.26.1] — 2026-09-18

### Added

- **`memory.palaces_list` takes `counts`, so a caller that wants NAMES no longer pays for the opens.** Counting is the whole cost of this method: it opens every palace on disk, which on a 93-palace install took 8.5-11 s and repeatedly exceeded the console bridge's 30 s budget, leaving `/tools/memory`'s Palaces view on "Loading palaces…" and its KG palace selector empty. `counts: false` answers from `PalaceRegistry::peek` instead — ids, names, `created_at` and the `cached` flag, with no cold opens. Those rows carry `cached: false` and zeroed counts, which #4637 defines as UNKNOWN rather than empty; `memory.palace_get` still opens one named palace for its real numbers ([#6155](https://github.com/bobmatnyc/trusty-tools/issues/6155))
  - `counts` defaults to `true`, and `{}` and `null` both still deserialise, so `trusty-common`'s monitor and trusty-mpm's health TUI — which send `{}` and want measurements — are unchanged
  - `rpc_palaces_list_without_counts_does_not_open_a_cold_palace` proves it is a different code path rather than the same sweep with the numbers dropped: the fixture's palace cannot be opened at all, so under `counts: false` it must report no error and leave the registry empty, while the default still opens it and reports why the open failed
- **The daemon now detects what machine it is on.** `AppState` gained a public `machine: trusty_common::machine_tier::MachineBudget` — the cgroup-clamped RAM reading, the tier band, and the two proportional soft limits, resolved through the same shared module trusty-search reads. Before this trusty-memory detected nothing: `max_open_palaces` stayed at `DEFAULT_MAX_OPEN_PALACES` (64) whether the host had 12 GB or 128 GB, and nothing in the log said which machine the daemon had sized itself for ([#6820](https://github.com/bobmatnyc/trusty-tools/issues/6820))
  - `serve --foreground` logs the tier and both limits at startup, and warns once when the host is below the documented 16 GB minimum
  - **No cap is retuned here.** #6820 is scoped to detect, expose, and document; [#6823](https://github.com/bobmatnyc/trusty-tools/issues/6823) is what makes `TRUSTY_MEMORY_MAX_OPEN_PALACES` RAM-proportional by reading this field
  - Adding a public field to a struct with public fields and no `#[non_exhaustive]` breaks a downstream struct literal, which is why this is a MINOR bump
- `console_metrics` reports this daemon's own usage at schema version 5: `ram_bytes` (physical footprint), `disk_bytes` (the palace store's allocated size, matching `du -s`), `data_root`, an optional `ram_heap_bytes` / `ram_file_backed_bytes` / `ram_compressed_bytes` split where the OS supplies one, and a per-palace `disk_bytes`. Additive — a console built against schema 4 reads unchanged.
- Store validated chat image assets and attachment references in trusty-memory, scoped to the owning palace and session.
- MCP results fold to a 48 KiB serialized byte ceiling on the seven result-returning tools — `memory_recall`, `memory_recall_deep`, `memory_recall_all`, `memory_list`, `kg_query`, `chat_session_recall`, `list_prompt_facts` ([#7493](https://github.com/bobmatnyc/trusty-tools/issues/7493))
  - whole entries are dropped from the tail, never one cut mid-object, and the response carries `truncated`, `returned`, `withheld`, and a `truncation_notice` naming the knobs that fetch the rest
  - a recall's L0 identity and L1 essential drawers are never dropped; L2 hits go first
  - `max_bytes` overrides the ceiling up to 512 KiB, with the clamp reported in the response; `full: true` disables it. A non-integer `max_bytes` or a non-boolean `full` is rejected, not coerced
  - a response whose smallest foldable form still exceeds the ceiling ships anyway, under a notice that says so rather than one claiming it fits

### Fixed

- **`min_score` rejects a present non-numeric value instead of failing open, and a floored recall fetches a wider candidate set** (owner ruling 2026-09-14, review follow-up). A `min_score` that arrived as a string or bool used to resolve to "no floor" — indistinguishable from omitting it, and reported as `dropped_below_floor: 0`, which reads as "nothing was below the floor". A caller could not tell a floor that matched everything from one that never ran. It is now an invalid-argument error naming the tool, with no string coercion: `"0.4"` is rejected, not parsed. An absent key or an explicit `null` still means no floor
  - The retrieval lanes truncate to the count they are handed, so applying the floor to exactly `top_k` candidates dropped hits with nothing to backfill them — `top_k: 10` with four below-floor hits returned six. With a floor set, the vector, deep and lexical lanes are now asked for `top_k * 4` candidates (capped at 200) and the floor truncates that set to `top_k`. Fewer than `top_k` still comes back when the widened window holds fewer qualifying drawers; the descriptor and docstring say so rather than promising a full page
- **`memory.health` now sees a write stalled on a palace write lock.** On 2026-09-13 a `memory_remember` held the `trusty-tools` palace lock and never finished. Later writers timed out after 60 s while health reported `ok` with 0 in flight, so both `tm doctor` and `trusty-memory doctor` read HEALTHY. `memory_remember`, `memory_note` and `task_add` now count in `worker.in_flight` from the start of their lock wait until they release the lock, so a stalled holder turns `status` to `wedged` once it passes the wedge threshold ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- **`memory.health` now sees a palace handle lock held by a dream cycle, forget, or import.** On 2026-09-13 a dream cycle held the palace's inner write lock, and no holder of that lock is tracked. Writers queued behind it gave up below the wedge threshold, so health stayed `ok`. The daemon now sweeps each open palace's write and commit locks every quarter of the threshold (at most 30 s) and probes a held lock until it frees. A lock unavailable past the threshold sets `status` to `wedged`, and `worker.stalled_lock` names the palace, the lock, and its age. `trusty-memory doctor` fails and names the lock. If the sweep ticker stops or its state is poisoned, `status` reads `degraded` ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- The wedge threshold is now twice the larger of `open_queue_timeout` and `write_lock_timeout`, so raising `TRUSTY_WRITE_LOCK_TIMEOUT_SECS` cannot make a writer queued inside its bound read as wedged ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- `trusty-memory doctor` no longer ends a run green with exit 0 when a check is undetermined. A health probe that times out against a daemon that accepts the connection but never answers now makes the run exit 1. The rule covers every check, not only the health probe: a Tier S check against a daemon predating #4890, and an MCP-registration check on a machine where `$HOME` will not resolve, now exit 1 on an otherwise clean run ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- `worker.stall_tracking_ok` in the `/health` payload reports whether the palace-lock stall detector is running at all. A stopped sweep ticker or a poisoned stamp table used to reach doctor only as `status: degraded`, which read as a warning and left the run green — the detector's own failure hiding the wedge it was added to catch. Doctor now reports it as UNKNOWN and exits 1. An absent field means a daemon with no stall detector at all — the 2026-09-13 build, which reports `worker.wedged` and so was never caught by the pre-#4001 arm — and is equally UNKNOWN ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- `worker.wedged_reason` names which observation crossed the threshold, `lock` or `pool`. `worker.stalled_lock` is reported below the threshold too, so doctor used to describe any worker-pool wedge as a wedged palace, naming the wrong palace and a harmless 3 s age. Doctor's wedged-palace message now reads "for at least Ns" and prints the palace and lock unquoted ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- A stall stamp is keyed to the handle mutex it was taken against, so a palace that is idle-evicted and reopened no longer inherits the superseded handle's stall — a probe queued on a lock nobody can reach again used to keep a healthy palace reading as stalled ([#4001](https://github.com/bobmatnyc/trusty-tools/issues/4001))
- **The two full-estate palace sweeps no longer stall the async executor.** `MemoryService::list_palaces_with_counts` (`memory.palaces_list`) and `palace_embed_sweep` both open every palace on disk, and both ran those opens inline on a tokio worker thread. Opening a palace is cold disk I/O, so on a many-palace install the sweep parked the executor for its whole duration and every other request the daemon was serving stopped until the last palace was open. Each per-palace open now runs on `tokio::task::spawn_blocking`, which also gives the executor a yield point between palaces rather than one uninterruptible block ([#6836](https://github.com/bobmatnyc/trusty-tools/issues/6836))
  - Per-palace error handling is unchanged: a palace that will not open still gets its own row carrying the failure — an `Err` entry from `list_palaces_with_counts`, an `error` row plus the same `embed sweep could not open palace` warning from the sweep. A `spawn_blocking` join failure is reported the same way, so a palace can still never vanish silently
  - `list_palaces_with_counts_opens_palaces_off_the_executor` and `embed_sweep_opens_palaces_off_the_executor` pin it: on a single-threaded runtime a concurrent task samples the registry's open-handle count and must observe the sweep part-way through, which is impossible while the opens run on the executor thread
- A `serve --foreground` daemon spawned by a test no longer survives a SIGKILL of the test process, whether it is the test's direct child or a detached daemon a stdio bridge auto-started on its behalf. The daemon arms `trusty_common::parent_death` when the spawner stamped `TRUSTY_EXIT_WITH_PARENT` and shuts down within a second of that process disappearing; 102 orphaned debug-build daemons holding 12.6 GB had accumulated because `DaemonGuard`'s `Drop` never runs when the parent is killed outright. Launchd-supervised and hand-run daemons are untouched — nothing arms unless the env var is set, and arming announces itself on stderr (#7085).
- Startup work now holds at most four palaces open at once across every job that opens one (#7106, epic #6802). Hydration and both BM25 sweeps each walk the whole estate, and each open hydrates a drawer table, an HNSW graph and a KG adjacency (~90 MB) plus three redb page caches; three jobs each bounding themselves separately multiply, so the bound has to be a property of the process. All three now draw on one `startup_budget::StartupOpenGate` carried on `AppState`, sized by `TRUSTY_MEMORY_STARTUP_OPEN_LIMIT` (default 4), and the gate reports its high-water mark so the bound is observable rather than merely intended. An unparsable override keeps the bounded default and logs a warning naming it. The gate is a ceiling, never added concurrency: hydration still opens one palace at a time, because hydrating four at a time raised `phys_footprint_peak` over a 94-palace copy of the reporting host's store from 336 MB to 409 MB.
- Both BM25 sweeps hand each palace back to the LRU when they are done with it, rather than leaving every palace they touched resident for the life of the process (#7106). This matters most for the periodic repair sweep: its queue is fed by the write path's drop-on-full arm, so it runs under sustained writes rather than only at boot, and every palace it opened used to stay hydrated until a restart. It releases only what it brought in itself: a palace already resident is left alone, a palace whose persisted `last_used` stamp is inside fifteen minutes stays warm per the residency ruling in #7087, and a handle anything still references is never dropped.
- `community_count` no longer runs on an async worker. `palace_info` enrichment, `kg_graph` and `kg_graph_seed` read the graph counts under `spawn_blocking`, so the first Louvain partition after a write cannot park the executor for its duration (#7106).
- `spawn_dream_scheduler` staggers each palace's first dream tick instead of starting every loop's clock at the same instant (#7106). Palace k of n now waits `idle_secs * k / n` past its first interval, so the 61 loops on the reference host no longer wake in the same second — 61 `dream_stats.json` writes landed inside one 31-second window, and a 43 GB transient came with them. The startup log line records each loop's offset and the process-wide cycle cap.
- A recall-all no longer holds every palace on disk open at once (#7125, epic #6802). `MemoryService::recall_all`, the `memory_recall_all` MCP tool and the chat dispatcher's `execute_recall_all` all walked the whole estate into one `Vec<Arc<PalaceHandle>>` and held it for the duration of the query, so peak residency scaled with the palace count — on a 94-palace estate roughly 13x the on-disk bytes — and when that `Vec` dropped the 64-slot LRU was left holding its most recent victims, a multi-GB floor until the idle sweep ran. The 64-slot cap bounded the cache, never the peak and never the residue. All three now share one bounded walk that opens eight palaces at a time, searches them, and hands back every handle the query itself brought in, so the daemon's open-handle count after a recall-all matches its count before one. Every palace is still opened and still searched — answering from cache-resident palaces only would silently drop most of the corpus (#4637).
- A recall-all leaves the operator's working set alone (#7125). Palaces the registry already held when the query arrived are never released, and a handle another task still references is never dropped, so the fan-out cannot trade a residency leak for a cold reopen on the next request. Release runs before a failing search's error propagates, so an erroring batch cannot leak either.
- Intra-doc links in `startup_budget` (`StartupOpenGate`, `release_after_sweep`, `DEFAULT_KEEP_RECENT_SECS`) now resolve under `cargo doc`. The module's own inner `//!` doc referenced its items bare, which resolves against the declaring module's scope rather than the module's own — fixed with `[`name`]: crate::path::to::name` link-reference definitions (#7157).
- **The three `chat_asset_*` tools now appear in the scope map, the tool count and the generated README table.** #7370 registered `chat_asset_capabilities`, `chat_asset_put` and `chat_asset_get` in `tools::definitions` but changed nothing that enumerates the tool surface, so `rpc.discover` emitted them with an empty `x-scopes` array — an orchestrator enforcing least privilege had no rule to apply — and seven tests failed on `main` from the day it merged. `scopes_for_tool` now classifies capability discovery and an owned asset read as `memory.read` and the asset store as `memory.write`; the count assertions read 52; the roster contract in `tools::tests` lists all three ([#7654](https://github.com/bobmatnyc/trusty-tools/issues/7654))
  - The README's generated `mcp-tools` region was refreshed from the code, which also picks up the `attachments?` argument #7370 added to `chat_session_add_turn` and `chat_turn_append`
  - `read_write_classification` pins the split so a later change cannot quietly make the asset write a read
- The `messaging` slug tests now take the crate-wide `commands::env_test_lock`
  alongside `#[serial]`, so `TRUSTY_MEMORY_PALACE` is guarded by one lock
  instead of two disjoint ones and `cwd_palace_slug_at_env_override_wins` can
  no longer lose the override to a concurrent `remove_var` (#7995).

### Changed

- **`memory_recall` hides `creator:*` attribution tags and takes an optional `min_score` relevance floor** (owner ruling 2026-09-14, token savings). Every drawer this daemon writes carries about four `creator:*` tags — client, version, source, cwd — and recall returned all of them on every hit, so most of a response's `tags` bytes were provenance no caller reads. They are now omitted by default via the same `attribution::is_creator_tag` predicate the prompt-context renderer already filters with; `include_creator_tags: true` returns them. Nothing is deleted: the tags stay in redb and stay queryable through `memory_list`'s `tag` filter
  - `min_score` drops query-scored hits (L2, L3, and the lexical lane) below the floor BEFORE `top_k` is applied, so a filtered-out hit never consumes a slot. L0/L1 identity and essential drawers are never filtered — L0 scores a flat 1.0 and L1 scores by importance, neither comparable to a similarity. The default is no floor, so existing callers see no change; the descriptor recommends 0.4 for PM-context recall, where the L2 lane returns loosely related drawers in the 0.38-0.46 band
  - The response gains `dropped_below_floor`, always present, so a short result list is no longer ambiguous between "the corpus had no more" and "the floor removed them"
  - `memory_recall_deep` takes both arguments on the same terms (ADR-0027 D4.1: two spellings of one option is how these two drift). `memory_recall_all` takes `include_creator_tags` but no floor — one threshold across heterogeneous per-palace corpora would mean a different thing in each
  - `serialize_recall` moved from `tools::bm25` to the new `tools::recall_projection`; the lexical lane was never its subject
- **`serve --stdio` forwards through the shared `trusty_mcp::daemon_bridge_json_rpc`.** `commands::serve_stdio_bridge` kept its own framed client, `jsonrpc` normaliser, streaming-method refusal, notification check and reply mapper; all five were a second copy of what trusty-analyze also had, and #6286 showed how quietly they drift — a streaming method added to the daemon and not to the bridge's list left an MCP client waiting for a frame that was never coming. The module now builds a `UdsBridgeConfig` and supplies only what is trusty-memory's: the `--palace` default and the DOC-53 §4.3 caller-identity stamp, both through `with_request_rewriter` ([#6316](https://github.com/bobmatnyc/trusty-tools/issues/6316))
  - Behaviour is unchanged for a client. The daemon readiness guard still runs here before the loop starts — `run_stdio` deliberately probes and starts nothing — so `serve --stdio` still takes the same `StartLock` on the same lock file `trusty-memory start` uses (#5267)
  - The transport-failure message now reads `the trusty-memory daemon at <socket> could not be reached: <cause>` rather than `trusty-memory daemon unreachable: …`. It still names the socket and still carries the failing request's own id, which is what keeps an unreachable daemon from reading as a hang (#6309)
- **A palace-scoped READ tool called with no palace now returns an index instead of an error.** `memory_recall`, `memory_recall_deep`, `memory_list`, `room_list`, `wing_list`, `kg_query`, `kg_gaps`, `kg_list_subjects`, `task_list`, `palace_info`, `chat_session_get`, `chat_session_list` and `chat_session_recall` answer a call with no `palace` argument and no `--palace` default with a successful, structured index — every palace on the host, ordered most-recently-used first, with drawer / room / wing counts, a row per room, and a `hint` naming the retry. Before this each returned `Err("<tool>: missing 'palace' (no --palace default configured)")`, which told a caller who did not know a palace nothing about which ones exist (owner ruling 2026-08-27, [#6318](https://github.com/bobmatnyc/trusty-tools/issues/6318))
  - **Writes are unchanged and still refuse.** `memory_remember`, `memory_note`, `memory_forget`, `room_create`, `kg_assert`, `task_add`, `chat_session_create` and every other mutating tool keep the error: an index is a truthful answer to "what can I read", never a target for a write
  - A palace that was NAMED but does not exist still errors, and a session with a resolvable `--palace` default is unaffected — the index is the last resort, not a new precedence step
  - The affected tools' `inputSchema` no longer lists `palace` in `required`, so a compliant MCP client can actually omit it; their descriptions document the success path
  - The index describes at most 24 palaces in full (each full row opens that palace's redb file); every palace past that is still listed, marked `detail: "omitted"`
- **`palace_verify_embedded` called with no palace now returns the same palace index the other read tools return.** It was the one palace-scoped READ tool left out of the first wave, because `embed_audit.rs` was being changed concurrently; it now calls the same `resolve_palace_or_index` helper and answers a call with no `palace` argument and no `--palace` default with a successful, structured index — every palace on the host, ordered most-recently-used first, with drawer / room / wing counts, a row per room, and a `hint` naming the retry. Before this it returned `Err("palace_verify_embedded: missing 'palace' (no --palace default configured)")` (owner ruling 2026-08-27, [#6318](https://github.com/bobmatnyc/trusty-tools/issues/6318))
  - The index is decided before `drawer_ids` is validated, so a caller who does not yet know which palace to name is told which palaces exist rather than that its ids are missing
  - `palace` is gone from the tool's `inputSchema` `required` list on both schema branches, so a compliant MCP client can omit it; `drawer_ids` stays required
  - Behaviour with an explicit or a defaulted palace is unchanged, and `palace_embed_sweep` — which never took a palace — is untouched. A `verified: true` gate cannot be passed by an index, so `tm memory import --refresh` still fails closed
- **`memory.palaces_list` keeps its `counts: true` default, and the doc now says why.** It is a published UDS/MCP method, so an external caller sending `{}` asked for the #6286 contract and still gets it. What changed in #7125 is who sends `{}`: the two periodic pollers named in that doc — `trusty-common`'s monitor client and trusty-mpm's health TUI — send `counts: false` now, so a poll no longer opens every palace on disk to count it ([#7125](https://github.com/bobmatnyc/trusty-tools/issues/7125))
  - `palaces_list_poll_residency.rs` pins both halves against a real daemon: `monitor_client_poll_leaves_closed_palaces_closed` drives the shared monitor client and asserts the registry's open-handle count is unchanged, and `palaces_list_without_counts_opens_nothing_on_the_daemon` names the daemon side directly so a future regression is attributable to one side or the other

### Removed

- The embedded admin UI is gone from this crate: `src/ui_assets.rs` (the
  `rust_embed` bundle and its `asset` lookup), `build.rs` and its Vite step, the
  `rust-embed` and `mime_guess` dependencies, and the committed `ui/dist/`
  bundle. The Svelte source moved to `crates/trusty-console/ui-memory`, and the
  console serves the dashboard at `/tools/memory/` over the daemon's existing
  `memory.*` socket methods. Nothing had served these assets since #6286
  deleted this crate's HTTP listener — the removal takes the public
  `ui_assets::WebAssets` and `ui_assets::asset` items with it, which is a
  breaking change and owes a MINOR bump at release under Cargo's 0.x rule
  ([#6155](https://github.com/bobmatnyc/trusty-tools/issues/6155)).

## [0.25.6] — 2026-09-02

### Added

- `trusty-memory palace stats <name>` (#6652) — read-only report of a palace's `kg.redb`: file size, per-table row counts and byte usage, the active-vs-history triple split, superseded-drawer count, and a reclaimable estimate. Safe against a live palace with the daemon running.
- `trusty-memory palace compact <name> [--dry-run]` — prune stale history rows and rewrite `kg.redb` to reclaim disk.
- `palace_dream` accepts `compact: true` (and `dry_run: true`), returning a `compaction` object with before/after byte counts and pruned-row counts.
- `trusty-memory doctor` reports the largest `kg.redb` on disk: warns at 100 MB, fails at 500 MB.
- `[dream]` config keys `compact`, `prune_history_after_days`, `compact_min_bytes`, `compact_keep_backup` in `~/.trusty-memory/config.toml`.

### Fixed

- `transport::uds::serve_with_shutdown` awaits the BM25 exit flush under
  `trusty_common::shutdown::CLEANUP_RESERVE` (#6601 review). The reserve is the
  time `serve_until`'s drain holds back so the work after it can run, and
  `bm25_lane::shutdown` claimed there was "no window in which a SIGKILL can land
  mid-flush" — but `flush_all` takes the residency mutex and flushes every
  resident palace with no deadline. A slow flush spent the whole reserve, the
  socket unlink after it never ran, and the SIGKILL left behind the stale socket
  file `bind_singleton_hardened` exists to work around.
- An abandoned flush warns, naming the budget, and costs nothing a SIGKILL would
  not have: `BM25Index::flush` renames a temp file into place, so every palace
  keeps the snapshot its last coalescing tick published.
- The stdio bridge no longer spawns an unsupervised daemon onto the production
  socket while launchd is restarting the unit. `ensure_daemon_running`'s
  single-flight `flock` (#5267/#6286) coordinates bridges with each other and
  cannot see launchd, so a bridge that probed during a `bootout`/`bootstrap`
  window read the transiently unserved socket as "nothing is running" and started
  its own daemon — without the plist's `FASTEMBED_CACHE_DIR` /
  `FASTEMBED_CACHE_PATH` — on the path launchd's own instance wanted. launchd's
  process then found the socket held and exited 0 ("another instance is already
  running"), reporting success while a misconfigured orphan owned the socket
  (#6619). The guard now asks whether a launchd unit owns the path and waits for
  it, bounded by the termination grace, erroring with the unit's label instead of
  spawning.
- A daemon startup refuses the production socket outright when a launchd unit is
  registered for it and launchd positively reports it does not run this process.
  This is the callee-side half, and it holds for a daemon started by anything —
  by hand, by a script, by an older bridge. It refuses only on a positive
  `NotSupervised`: `Unknown` means launchd could not be asked, and refusing on
  that would take the daemon down on every host with an unreadable `launchctl`.
- Both guards apply only to the canonical production socket. A daemon under a
  `TRUSTY_DATA_DIR_OVERRIDE` sandbox, or on a host that never installed the
  service, keeps the on-demand spawn unchanged.

### Changed

- `palace_compact`'s description now states outright that it is vector-index-only and does not touch `kg.redb` (#6652).

## [0.25.5] — 2026-08-31

### Added

- `palace_verify_embedded` answers whether a caller's own drawer ids are vector-findable. A migration or deletion workflow had no way to ask about exactly its ids: `palace_reembed` reports a palace's entire missing set, so the caller had to fetch that dump and diff it, and `memory_recall` is no substitute because it can hit lexically and pass on a drawer no vector search will ever return. Gate on the single `verified` boolean — true only when every requested id is embedded and the alias audit is clean, so a drawer lost to an id collision cannot pass it. `unknown` separates "not a drawer here" from "here but unfindable", and a malformed id is refused rather than skipped ([#5000](https://github.com/bobmatnyc/trusty-tools/issues/5000))
- `palace_embed_sweep` reports vector coverage for every palace on disk, uncapped. `console_metrics` could not serve as a health sweep: it caps at 20 palaces and reads an uncached palace as 0/0, which looks healthy — a fully unembedded palace was invisible to it, and three palaces reporting zero drawers went unexplained. The sweep enumerates from disk rather than the handle cache and opens each palace, reporting the missing-vector set plus the alias audit's key-rows-versus-distinct-ids pair. It never compares `drawer_count` to `vector_count`, which #5005 disproved in both directions ([#5000](https://github.com/bobmatnyc/trusty-tools/issues/5000), [#4786](https://github.com/bobmatnyc/trusty-tools/issues/4786))
- `GET /health` carries `drawer_degraded_palaces`, naming every open palace whose drawer table loaded only partially. `PalaceHandle::open_with_intent` fails open on drawer-load trouble — a corrupt `DRAWERS` table or an unreadable row does not stop the palace opening, it just yields fewer drawers than the palace holds — and #6201 recorded that on the handle without wiring it to a reader, so the only trace an operator got was a `warn!` line at open time while recall kept answering from a corpus with holes. `status` deliberately stays `"ok"`: a partial corpus is durable state an operator must repair, not an outage a restart can clear, and `status: "degraded"` already means the round-trip probe just failed. The check reads the handle cache via `PalaceRegistry::peek`, so `/health` still does no I/O; the cost is that an idle-evicted palace drops out of the report until it is next opened. The key is omitted entirely when nothing is degraded ([#6217](https://github.com/bobmatnyc/trusty-tools/issues/6217))
- **`memory.activity_stream`** — every daemon event as it happens, streamed. It is what `/sse` was: the first pass at this migration retired that listener with nothing in its place, leaving the monitor TUI polling `memory.activity` on a 2-second tick, so an event showed up to two seconds late and one evicted from the activity log between two ticks was never shown at all. This subscribes to the same `broadcast::Sender<DaemonEvent>` the SSE handler used and forwards each event as one stream item carrying the same `type`-tagged body the `data:` lines carried ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
  - history is NOT replayed. The stream begins at the subscription, exactly as `/sse` did; a reader that wants what came before asks `memory.activity`
  - a reader that falls behind gets a `{"type":"lagged","lagged":N}` frame rather than a silent gap. A `broadcast` receiver drops what it missed, and a feed with an invisible hole reads as a continuous one
- **`memory.palaces_list`** — one row per palace with REAL counts, and a per-palace error field. It is the contract the retired `GET /api/v1/palaces` carried, with the counts that route could not supply: it used `PalaceRegistry::peek` since #4640, so it reported `cached: false` and placeholder zeros for any palace not already resident. Neither that nor `palace_list` (bare ids) is a roster with counts, which is why consumers were fanning out one `memory.palace_get` per id ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
  - a row carries `id` always, and exactly one of `palace` and `error`. A palace the daemon could not open is a row saying so — never an omission, and never a row of zeros a reader would take for a measurement. That is the shape the fan-out could not express: it dropped a failed palace at `debug!`, so a panel could report more palaces than it had rows for
  - it opens every palace, which is the same cost as the fan-out it replaces (the same opens, one round trip instead of N) rather than a new one. `MemoryService::list_palaces` stays the cheap approximate roster
- **`AppState::write_pipeline_budget` and `with_write_pipeline_budget`** — the daemon-wide ceiling on one write's critical section, mirroring the existing `write_op_budget` pair that bounds only the waits before the mutex is acquired ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- Each palace records when a recall, remember or note last touched it, in a `last_used` file beside its data, written at most once per minute per palace. `palace_info` and `console_metrics` report it as `last_used_unix`, null for a palace never used since the stamp shipped (#6424).

### Fixed

- `palace_create`'s format gate reads `trusty_common::palace_id::palace_id_is_valid` instead of restating the slug shape. The two statements had drifted — the deriving side had no length cap — so a derived id could be one this gate refused. `project_slug_from_basename` clamps to `PALACE_ID_MAX_LEN` for the same reason: it is the name `validate_palace_name` tells a caller to use, and an over-long basename named a palace the format gate then rejected ([#2443](https://github.com/bobmatnyc/trusty-tools/issues/2443))
- `memory_remember`, `memory_note` and `task_add` now bound the whole operation instead of each wait inside it. Each took the per-palace write mutex under `write_lock_timeout` (60 s) and then opened the palace under `open_queue_timeout` (60 s), so a caller that exhausted both waited ~123 s before seeing an error. They now stamp one `OpBudget` from the new `AppState::write_op_budget` (`TRUSTY_WRITE_OP_BUDGET_SECS`, 60 s) and pass its remainder to every later leg. An uncontended write is unaffected — the budget caps waiting, not work ([#4002](https://github.com/bobmatnyc/trusty-tools/issues/4002))
- The daemon's recall route and `memory_recall_deep` now run the lexical lane alongside the vector lane, reusing the RRF fusion `memory_recall` has had since #156. The path the `UserPromptSubmit` hook actually takes — `prompt_context` → the recall route → `MemoryService::recall` → `memory_core::retrieval::layers` — had no BM25 anywhere on it, so a prompt was answered by vector centroid with no lexical counterweight: a one-word prompt returned unrelated drawers at full confidence, and short keyword-bearing curated facts retrieved poorly. Both paths key the lane on the resolved palace id, so an aliased palace reads the corpus the backfill wrote. The fusion only boosts drawers the vector lane already returned, so it has no scaling constant that can degenerate when the surviving set is empty ([#5036](https://github.com/bobmatnyc/trusty-tools/issues/5036))
- Raw JSON-RPC callers can reach `palace_verify_embedded` and `palace_embed_sweep` again. Both were registered in `tools/list` but missing from the `TOOL_METHODS` allowlist, so a bare-method call — the path `tm memory import --refresh` takes — answered `Method not found (-32601)` while `tools/call` served the same tool. A new test partitions every registered tool across the allowlist and an explicit unforwarded list, so the next added tool cannot drift the same way (#5044).
- `build.rs` no longer rebuilds the Svelte UI when the committed `ui/dist/` bundle already matches the UI source, so a plain `cargo build` or `cargo test -p trusty-memory` leaves the working tree clean. It used to run the package manager's install and a full `vite build` on every cold build: the install rewrote the tracked `ui/package-lock.json` with the host platform's optional-dependency set (39 deletions on macOS), and `vite build` emptied `ui/dist/`, deleting the tracked `ui-source-hash.txt` the publish-time freshness gate reads. Freshness is decided by `scripts/check-ui-bundle-freshness.sh`, the same check `preflight-publish.sh` runs, and an unreadable answer keeps the committed bundle rather than rebuilding it. `FORCE_UI_BUILD=1` rebuilds unconditionally and re-stamps the bundle afterwards, which is what a UI change now needs ([#5078](https://github.com/bobmatnyc/trusty-tools/issues/5078))
- **The daemon no longer uses Ollama unless asked to.** `~/.trusty-memory/config.toml` gains a `[semantic_consolidation]` table (`enabled`, `model`) — the dream cycle's LLM phase had no config key at all, so `dream_config_from_user_config` hardcoded it on and a `[semantic_consolidation]` block in the file was parsed and discarded. `[local_model] enabled` now defaults to `false`, and so does the value `load_user_config` returns when the file is absent; it was `true`, which is how a daemon with no config file decided a local model was available and drove a 45 GB `qwen3:30b` into a crash loop the scheduler retried every ~2 minutes. `[local_model] model` no longer leaks into `semantic.model`: name a local server explicitly with `model = "ollama/llama3.2"`. `dream_consolidate_room` / `palace_dream` report zero counts rather than calling a model the operator never configured ([#5188](https://github.com/bobmatnyc/trusty-tools/issues/5188))
- **Integration tests no longer orphan the daemons they spawn.** `serve_stdio_concurrent_e2e`, `serve_stdio_e2e` and `codex_stdio_e2e_5265` each returned a raw `std::process::Child` and killed it at the end of the test body, so any assertion in between — including the readiness-poll assert inside the spawn helper — left a `serve --foreground` behind. An orphan re-parents to PID 1 and keeps its dream loop running against the temp data dir; six accumulated from one `cargo test` run and went on calling a local model. The new `tests/common::DaemonGuard` kills and reaps on `Drop`, which runs on the panic unwind ([#5188](https://github.com/bobmatnyc/trusty-tools/issues/5188))
- `trusty-memory setup` now registers the Codex CLI as well as Claude Code, writing `[mcp_servers.trusty-memory]` into `~/.codex/config.toml` with the real argument vector `["serve"]`. Codex previously had no registration written by trusty-memory at all, so whatever an operator had hand-edited — an empty vector, a joined `"serve --stdio"` string, or a whole vector serialized as one JSON-looking string — stayed in place while Codex listed the connection as enabled and exposed no tools. Re-running setup repairs each of those shapes, and every other table and comment in the config survives byte-for-byte (#5265).
- Both registrations now carry bare `serve` instead of `serve --stdio`. Bare `serve` has spoken MCP over stdio since #5267, so the flag selects nothing; a legacy `["serve", "--stdio"]` entry in a Claude settings file or a Codex config is rewritten on the next setup run (#5265).
- `trusty-memory doctor` reports one verdict per MCP client: the registered executable and its own `--version`, the effective argument vector, the stdio transport contract, and the palace and data directory the session will bind to. A vector that never reaches `serve` fails the check, a legacy `--stdio` vector warns, and a missing global Claude settings file says which project-local files were not scanned rather than reporting nothing (#5265).
- `cwd_palace_slug_at` and the `project_root` pin helpers now route through `trusty_common::palace_resolve` instead of inlining their own four-step order and their own `git rev-parse` probes. A pin file that exists but cannot be parsed or read no longer falls through to the directory basename — `project_slug_at`, `project_slug_at_readonly` and `pinned_slug_at` return `None` and `cwd_palace_slug_at` returns an error, so a typo in a committed pin can no longer redirect a project's memory to a palace nobody chose. An ABSENT pin still falls through as before ([#5811](https://github.com/bobmatnyc/trusty-tools/issues/5811))
- The `UserPromptSubmit` injection header and the `SessionStart` inbox header now name the palace that resolves, not the derived slug an alias redirects away from. The printed name can be pasted into `memory_recall`, `palace_info`, and `memory_remember`.
- `trusty-memory prompt-context` now emits nothing when nothing is relevant, instead of a paragraph explaining that nothing cleared the relevance floor. The `EMPTY_PLACEHOLDER` fallback and the all-withheld notice are both gone; the partial "N further memories withheld" line stays, appended only to a drawer section that already has content.
- The injected "Relevant KG facts" section admits hot predicates only (ADR-0028 D7) and is capped at 256 bytes. Storage plumbing — `tag:creator:client=… **tags** drawer:…`, `room:General **contains** drawer:…`, `topic:<commit-sha> **mentioned-in** drawer:…` — is no longer rendered to the model as knowledge. Measured against the live `trusty-tools` palace, 54 of 54 stored triples carry a structural or extraction predicate, so that section was 100% noise by count.
- Recalled drawers whose `creator:cwd` provenance tag places them in a different repository are dropped before composition. The filter fails open on an absent tag, an absent session root, or an empty path.
- That filter resolves the session's project root through `trusty_common::palace_resolve::main_worktree_root`, the same probe `resolve_palace` uses to name the palace it is filtering. It previously used a project-marker walk that counts `Cargo.toml` and stops at the first hit, so in a Cargo workspace a session working inside `crates/trusty-memory` resolved its root to that crate while recall ran against the workspace palace — and every drawer written from the repo root or a sibling crate was discarded, uncounted and unlogged. Because `--git-common-dir` names the main repo from inside a linked worktree, an agent worktree under `.claude/worktrees/<name>` and the main checkout resolve to one root without any path-string special-casing. A recorded cwd that lands outside that root is canonicalised and retested before the drop, so a symlinked path is no longer read as another project.
- Inside a submodule, or any repo created with `--separate-git-dir`, that resolver used to answer `<outer>/.git/modules` — the parent of the common dir, which is git internals rather than a checkout. No drawer's recorded cwd can sit under it, so every provenance-tagged drawer failed the containment test and was dropped while the untagged ones survived, degrading recall instead of emptying it. `main_worktree_root` now declines that answer (see the trusty-common fragment for the same issue number), which disables the filter rather than pointing it at an unreachable root.
- `filter_drawers_by_project_scope` now returns what it kept alongside how much it dropped, and logs both numbers plus the resolved session root at `debug`. Two fail-closed defects shipped through this function unobserved because it dropped silently while the relevance floor beside it reported `withheld`; a drop count alone would not have helped either, since it says nothing about the denominator.
- The injected "Relevant KG facts" section no longer reprints a fact the Tier S block above it already showed. Tier S gathers hot predicates across every palace and the KG section gathers them from the current one, so the second was a subset of the first and every overlapping fact was rendered twice on every prompt of every session. It cost nothing only while no palace held a hot triple — the first `kg_assert` with a hot predicate started the bill. Both sides now render a bullet through one `prompt_facts::hot_fact_bullet`, so the comparison cannot drift, and the section is kept rather than dropped because the two sources genuinely disagree when a palace's KG fails to read or the global fetch fails ([#5879](https://github.com/bobmatnyc/trusty-tools/issues/5879))
- The BM25 lane no longer loses a palace's writes when the eviction flush fails. Both eviction sites removed the index from the LRU first and only then flushed it, logging a failure and dropping the owned index at the end of the arm — so an unwritable snapshot directory took the palace's unflushed documents with it, invisibly beyond one `warn!` line. Eviction now flushes in place and removes an index only once its snapshot is on disk; a palace that cannot be persisted stays resident and the next-coldest is evicted instead. When nothing can be flushed, the budget sweep stays over budget and retries on the next tick, and a cold load fails rather than buying its slot with another palace's writes ([#5887](https://github.com/bobmatnyc/trusty-tools/issues/5887))
- The budget sweep no longer re-flushes a palace it has already failed to flush. An unflushable palace stays resident and therefore stays coldest, so every later eviction in the same sweep retried it from the top — and the flush clones the whole corpus and serialises it before the write that fails, so each retry was O(corpus) wasted while holding the lane lock. The sweep now carries the failures across its evictions and skips them; the set is per-sweep, so the next tick still retries a directory that has since become writable ([#5887](https://github.com/bobmatnyc/trusty-tools/issues/5887))
- `Bm25Lane::loaded_count` no longer counts a load that was discarded because no slot could be freed, so the diagnostic stops over-reporting in exactly the degraded state an operator reads it in ([#5887](https://github.com/bobmatnyc/trusty-tools/issues/5887))
- A corrupt BM25 snapshot is now renamed to `bm25_index.json.corrupt-<millis>` before `PalaceBm25Index::load_or_create` hands back an empty index. It used to log one warning and leave the unparseable file where it was, so the first write after the failed load marked the index dirty and the next `flush` renamed a one-document snapshot over the palace's last-known corpus — silent, permanent, and reported nowhere. Serving empty stays the behaviour, because the corpus is rebuilt from redb by the startup backfill; what changes is that the bytes survive long enough for that to matter. A quarantine rename that fails now fails the load instead of proceeding to an index whose first flush would destroy the file ([#5909](https://github.com/bobmatnyc/trusty-tools/issues/5909))
- `build.rs` no longer writes `ui/dist/ui-source-hash.txt` when no UI build ran. The #5078 freshness guard called `restamp_bundle` unconditionally, so on a checkout whose committed bundle was already stale, a plain `SKIP_UI_BUILD=1 cargo check -p trusty-memory` rewrote the stamp with the current source digest — turning `check-ui-bundle-freshness.sh`'s `BUNDLE-STALE` finding green while the stale bundle stayed on disk. `build_svelte_ui` now reports whether the package manager's build actually ran, and the stamp is written only then. The guard itself moved into the canonical block `scripts/check_buildrs_sync.sh` polices, so trusty-analyze, trusty-console, and trusty-search share it byte-for-byte instead of carrying three copies that can drift ([#6060](https://github.com/bobmatnyc/trusty-tools/pull/6060))
- `ui/package-lock.json` is untracked and ignored. Nothing read it — CI and every `build.rs` install run pnpm against `pnpm-lock.yaml` — and its only writer was the pnpm-absent `npm install` fallback, which rewrote it with the host platform's optional-dependency set ([#5936](https://github.com/bobmatnyc/trusty-tools/issues/5936))
- `palace_compact` now routes through `PalaceHandle::compact_vector_orphans`, which holds the palace write lock across the orphan snapshot and reclaim — closing a race where a concurrent `remember` could have its just-upserted vector reclaimed as a false orphan before its drawer record was pushed (#6208).
- **The MCP stdio bridge would have hung on `memory.activity_stream`.** Its `STREAMING_METHODS` list is a second copy of the daemon's `STREAM_METHODS` — the bridge refuses a streaming method before it dials, so it cannot ask the router what was registered — and the new method was added to the daemon and not to the list. A method the daemon streams and the bridge does not know is forwarded as an ordinary call, leaving the client waiting for a single response frame that never arrives. `bridge_streaming_methods_match_the_daemon` now pins the two equal ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
- **`trusty-memory note` wrote nothing and exited 0.** It still resolved `read_daemon_addr` and POSTed `/api/v1/remember`, a route ADR-0032 retired — and every failure arm printed a warning and returned `Ok(())`, so an agent that lost its memory saw a clean exit and had no way to learn it. It calls `memory.remember_async` over the socket now, and a write the daemon did not accept exits non-zero. Fire-and-forget describes what the daemon does after it accepts the write, not what the CLI reports about whether it was accepted ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
- **Hook activity rows stopped being recorded.** `hook_emit::post_hook_event` POSTed `/api/v1/activity/hook` and returned silently on a miss, so `prompt-context` and `inbox-check` — the only daemon traffic in a normal Claude Code session — populated nothing and the activity feed stayed empty. It calls the `hook_fired` dispatcher method over the socket now. The emit stays best-effort, deliberately unlike `note`: an activity row is telemetry alongside output the user is waiting for
- **`trusty-memory port` reported "no daemon running" whether or not one was.** There is no TCP port and nothing writes `http_addr`, so its resolver answered `None` on every machine forever. It reports the Unix socket the daemon binds, and exits non-zero only when nothing is serving it — the `$(trusty-memory port)` contract is unchanged
- **`cargo test -p trusty-memory -- --include-ignored` could only fail.** The four `concurrent_perf` tests still POSTed `/rpc` and `GET /health` at `http://127.0.0.1:7070` and panicked when nothing answered, so ADR-0032 left them red by construction. They stand up their own daemon on a temp socket now: deterministic, off the operator's real palaces, and measuring one machine's daemon rather than whatever was already running on it ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
  - the burst test gets its own 120s per-request budget. Every write in a 500-way simultaneous burst serialises behind redb's exclusive write lock, so the tail is the queue: at 30s, 49 of 500 requests hit the wall and were counted as DROPS by an assertion that is about drops. The latency distribution the test prints is where the queue depth is reported
- **The MCP stdio bridge would have started refusing requests that omitted `jsonrpc`.** `trusty_mcp::Request` serialises the field as `null` when a client omits it; `POST /rpc` never checked it, and `RpcRouter` refuses anything that is not exactly `"2.0"`. The bridge normalises it before forwarding, so a client that worked before the migration works after it
- **A `tools/call` naming a streaming method is refused with a reason.** MCP stdio writes one response per request, so a token stream had no shape to arrive in — the two silent outcomes were returning the first token as the answer, or hanging
- `trusty-memory setup --client chatgpt` prints the registration a GUI MCP
  client can actually spawn: this binary's absolute path, the `serve` argument
  vector, and a working directory that exists (#6307). Configured with the bare
  command `trusty-memory`, ChatGPT desktop failed the spawn with exit 127 —
  launchd starts GUI apps with `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, which
  contains no directory any trusty-* binary installs into — and reported only
  that no tools were found. The path is read from `current_exe`, so it is right
  wherever the binary was installed rather than assuming `~/.cargo/bin`, and the
  working directory replaces the client form's `~/code` default, which does not
  exist on every machine and fails the spawn on its own. ChatGPT desktop keeps
  no local MCP config file that a tool may write, so the command prints the
  three values to paste and changes nothing on disk.
- `serve --stdio`'s error for an unreachable daemon now carries the id of the request that caused it. It was built with `id: None`, and `mcp::Response` omits an absent id when it serialises, so the frame reached the client belonging to no pending call — a JSON-RPC client matches by id, so it kept waiting and the session read as hung with no response or progress. That is what a session saw after its daemon was upgraded underneath it: the bridge had answered, and nobody could tell. The error also names the socket it could not reach, and a gone endpoint answers well inside the 30 s cap ([#6309](https://github.com/bobmatnyc/trusty-tools/issues/6309))
- **A slow commit no longer stalls every writer on the palace.** `memory_remember`, `memory_note`, and `task_add` hold the per-palace write mutex across the whole write; nothing bounded the pipeline that ran while they held it, so one slow commit blocked the queue behind it indefinitely — three `memory_note` calls got no response for 1800 s and were aborted by the MCP client while the daemon stayed healthy, `memory_recall` kept answering, and the writes landed server-side later. `write_drawer` now passes `AppState::write_pipeline_budget` (`TRUSTY_WRITE_PIPELINE_TIMEOUT_SECS`, default 240 s) into the write, so an over-budget write fails with a named reason and releases the mutex instead of holding it ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- `console_metrics` now reports real drawer, vector, room and KG-triple counts
  for every palace on disk, not only the ones resident in the open-handle LRU
  cache. On a host with 94 palaces and 2 resident the dashboard showed 92 rows
  of zeros, which reads as "those palaces are empty". A closed palace is counted
  by reading four redb B-tree lengths under a shared lock — no palace is opened,
  so #1924's cache-thrashing fix stands. A palace whose files cannot be read
  (another process holds them) reports null counts with a reason rather than a
  zero (#6372)
- `console_metrics` now carries per-palace `room_count` and a `total_rooms`
  aggregate. Rooms were absent from the payload entirely, so the dashboard had
  nothing to render (#6372)
- `console_metrics`'s cached-palace arm no longer reports `room_count`, `kg_triple_count`, or `vector_count` as `0` when the underlying read actually failed. It previously read rooms via `list_room_summaries(...).unwrap_or_else(|_| 0)` and KG triples via the deliberately-degrading `kg_triple_count_or_zero` helper, and had no fallible accessor at all for the vector count — three different ways the same failure collapsed to a silent zero, indistinguishable from a genuinely empty palace. Any one of the three failing now marks the whole entry `unavailable` with null counts and a `stats_error`, the same contract the disk-read arm (#6372) already gives an uncached palace ([#6376](https://github.com/bobmatnyc/trusty-tools/issues/6376))
- Fourteen more tools answer a bare JSON-RPC method name instead of `Method not found (-32601)`: `kg_list_subjects`, `kg_retract_triple`, `palace_update`, `palace_dream`, `dream_consolidate_room`, the room surface (`room_list`, `room_create`, `room_rename`), the wing surface (`wing_list`, `wing_create`, `wing_rename`), and the task surface (`task_add`, `task_list`, `task_complete`). All were registered in `tools/list` and reachable through `tools/call`; the `TOOL_METHODS` allowlist was written by #149 and only ever extended by targeted fixes, so every tool added afterwards was absent for no reason. `chat_*` stays off the raw path — a contract test pins it to the `tools/call` envelope — and `palace_delete` and `upgrade` are held there pending an owner decision, each with the open question written beside it (#6397).

### Changed

- **MCP protocol primitives now come from the `trusty-mcp` crate instead of `trusty_common::mcp`** — imports move from `trusty_common::mcp::…` to `trusty_mcp::…`, and the `trusty-common/mcp` feature is replaced by a direct `trusty-mcp` dependency. No behaviour change: the types and functions are byte-identical, only their home crate moved (ADR-0040, [#5803](https://github.com/bobmatnyc/trusty-tools/issues/5803))
- Every read of a drawer's body goes through `Drawer::content()` instead of the `Drawer.content` field, which `trusty-common` made private so a derived content hash cannot be desynced by assignment. Behaviour is unchanged (#5902).
- **The daemon serves one hardened Unix socket instead of a TCP port.** `127.0.0.1:7070`, the `7070..=7079` walk, the OS-assigned fallback, both `http_addr` discovery files, the same-origin write guard and the `/sse` broadcast are all gone; the daemon binds `trusty_common::daemon_socket_path("trusty-memory")` and every consumer derives the same path ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286), ADR-0032)
  - `transport::rpc::dispatch` already routed ~75 method names, so it mounts whole as the router's `RpcFallback` rather than being re-listed method by method. `transport::uds::FOLDED_METHODS` is only what the fallback does not cover — the ~20 endpoints that existed as axum routes and nothing else
  - `memory.chat` streams. It is what `trusty-common`'s multi-frame UDS extension was built for: the chat handler pushes LLM tokens as the model produces them, and a mid-stream provider failure now ends the stream with the terminal ERROR frame instead of a `data: {"error"}` line followed by a normal end, which a reader could not tell from a finished answer
  - a stale `http_addr` from a pre-#6286 install is deleted at every start, so `tctl`'s bootstrap guard cannot refuse an install over a port nothing binds. The deletion skips the `$HOME` dotfile when `TRUSTY_DATA_DIR_OVERRIDE` is set, for the reason #880 gave for skipping the write
- **`serve --http` is accepted and ignored.** A launchd plist installed before ADR-0032 passes it, and under `KeepAlive` a clap usage error would crash-loop the daemon rather than start it. Any address given is discarded with a warning
- **`monitor web` no longer opens a browser.** It pointed at this crate's own SPA at `http://<addr>/ui`; the dashboard mounts on `trusty-console`, and the subcommand now says so rather than opening a URL nothing answers. The embedded assets stay in the binary for that mount
- **The `axum-server` feature is renamed `daemon`.** It gated the same thing it always did — the serving surface a slim library consumer does not want — but named a dependency this crate no longer has. `default-features = false` is unchanged, so `trusty-agents` needs no edit
- `transport::uds`'s serving half is gated behind the `daemon` feature. It registers `memory.chat`, whose handler lives in the `daemon`-gated `crate::chat`, so a `default-features = false` library build (the one `trusty-agents` links `MemoryMcpService` through) did not compile at all. `socket_path`, `METHOD_HEALTH`, `FOLDED_METHODS` and `STREAM_METHODS` stay ungated — that is what a client needs
- The `console_metrics` payload adds `counted_palace_count`, `total_rooms`, and
  per-palace `room_count`, `stats_source` (`cache` / `disk` / `unavailable`) and
  `stats_error`; `metrics_schema_version` is now 3. `cached_palace_count` and
  the per-palace `cached` flag keep their meaning — how many palaces were
  resident — so an older console still reads the report (#6372)

### Removed

- `run_http`, `run_http_dynamic`, `run_http_on`, `bind_dynamic_port`, `http_addr_path`, and the `web` and `foreground` modules. `transport::uds::serve` and `transport::uds::socket_path` replace them
- The `/api/v1/recall`, `/api/v1/kg/prompt-context`, `/api/v1/kg/aliases`, `/api/v1/kg/prompt-facts`, `/api/v1/kg/gaps`, chat-session CRUD and `POST /api/v1/activity/hook` routes retired without a folded equivalent: every one duplicated a method `transport::rpc::dispatch` already served
- `DEFAULT_HTTP_PORT`. It survived pass A only as a compile-time stub for `trusty-agents`' REST client; that client dials the socket now, so the constant goes with it and nothing in the workspace names 7070

### Documentation

- Two broken intra-doc links in the `tools::embed_audit` module doc, which
  failed the pre-publish rustdoc gate (`scripts/check_rustdoc_links.sh`).
  `EmbedHealth` is not imported here, so the link now names its full path,
  `trusty_common::memory_core::retrieval::EmbedHealth::missing_vector_ids`. The
  reference to `MAX_PALACES_IN_REPORT` is now plain code text and the link
  points at `console_metrics` instead: the constant is private to that module,
  so no link to it can resolve from public documentation.

## [0.23.1] — 2026-08-15

### Breaking

- `triple_id` in `DELETE /api/v1/palaces/{id}/kg/triples/{triple_id}` is now the base64url encoding of `subject + "\0" + predicate + "\0" + object`. An id in the old two-field form is rejected with `400` and a message naming the new format — it cannot identify a single triple, and accepting it is what closed every object at the pair. Ids are derived from the fields, never persisted or returned by any endpoint, so a caller rebuilds one by adding the object.
- `MemoryService::kg_retract_triple` takes an `object` and returns the number of rows closed (`usize`) instead of `bool`.
- Bare `trusty-memory serve` now speaks MCP over stdio instead of detaching an
  HTTP daemon, matching `trusty-search serve`. Use `trusty-memory start` for the
  background daemon. Every flagged form is unchanged: `serve --stdio`,
  `serve --http <ADDR>`, `serve --foreground`, and `start`. A human running bare
  `serve` at a terminal gets a one-line stderr notice explaining the move; MCP
  clients (piped stdin) see nothing.

### Added

- **`kg_retract_triple` MCP tool — the inverse of `kg_assert`.** A triple
  asserted over MCP could not be taken back over MCP: `remove_prompt_fact` is
  scoped to hot predicates and closes the whole `(subject, predicate)` pair,
  and re-asserting adds an object rather than replacing it for any predicate
  outside the functional set. The tool takes the full
  `(subject, predicate, object)` key, closes exactly that triple, and leaves
  every sibling object at the pair active. It returns
  `{palace, subject, predicate, object, closed, retracted}` — `closed` is 1 for
  a retraction and 0 when nothing matched, so a miss is a legible no-op rather
  than a silent one, and a repeat call is safe. `object` is required: omitting
  it is an error, not a pair-wide retraction. Retracting a hot-predicate triple
  rebuilds the prompt cache so the fact stops being injected.
- **`/health` now reports live worker-pool occupancy (issue #4001).** The
  payload carries a `worker` block — `in_flight`, `oldest_age_secs`, and a
  `wedged` verdict — and the top-level `status` becomes `"wedged"` when the
  oldest in-flight palace operation has outlived
  `TRUSTY_WEDGE_THRESHOLD_SECS` (default: twice `open_queue_timeout()`).
  Backed by a new `worker_liveness` module: a fixed-size, lock-free slot table
  of operation start timestamps, registered from `open_palace_handle` (the
  choke point every `memory_recall` / `memory_remember` passes through, and
  where the #3992 wedge actually occurred). One CAS in and one store out per
  operation, no allocation and no syscall on the hot path, so the gauge cannot
  become the load problem it exists to detect. Registration is RAII, so the
  `?` and panic paths release it as reliably as the success path.
- **Progressive (seed + expand) loading for the palace knowledge-graph view
  (issue #4670).** The view used to fetch the entire graph in one call and lay
  it out with a hand-rolled O(n²) force simulation explicitly budgeted for
  "<500 triples"; the `trusty-tools` palace is now 8,266 triples / 9,311 nodes,
  16.5x that budget. Two new read endpoints back a bounded first paint plus
  click-to-expand:
  - `GET /api/v1/palaces/{id}/kg/graph/seed?limit=N` — the `N` highest-degree
    nodes and the edges among them, computed over the already-resident
    `petgraph` adjacency (no new storage, no new dependency). `limit` defaults
    to 75 and is clamped to `[1, 200]`. Measured 5.9 ms / 7.2 KB against the
    live 8,266-triple palace, versus 11.5 ms / 1.06 MB for the full graph.
  - `GET /api/v1/palaces/{id}/kg/graph/neighbors?node=X&direction=in|out|both&max_hops=N`
    — direction-aware, hop-bounded expansion around one node. `max_hops`
    defaults to 1 and is clamped to `[1, 4]`; an unparseable `direction` is a
    400. Parameter names and clamping mirror `trusty-search`'s
    `graph_neighbors_handler` so the two crates share one traversal vocabulary.
    Measured 0.5–0.8 ms on the live palace. **`direction=in` is the first HTTP
    route that can reach a node's incoming edges at all** — `GET /kg?subject=X`
    is a subject prefix scan and never reads the object side, so on the live
    palace the highest-degree node (48 edges, all inbound) returned *nothing*
    through the old route.
  - The graph view now loads the seed on mount, merges expansion results
    deduplicated by node id and by `(subject, predicate, object)`, and pins
    existing node positions during re-layout so an expansion grows outward
    instead of reshuffling the canvas. Nodes are sized by degree and carry a
    dashed halo when they still have unfetched edges. Full-graph load remains
    available as an explicit, size-warned opt-in.
- **`kg-rebuild --purge-stale-subjects`** deletes auto-extracted subjects the
  new filter would now reject. The forward filter only stops new garbage:
  `rebuild_one` re-asserts and never retracts, and the four pattern predicates
  are not in `FUNCTIONAL_PREDICATES`, so an `assert` supersedes only an
  identical object and every triple already in the graph would otherwise stay
  there permanently. The flag is off by default, prints every subject it
  removes, and takes `--dry-run` to report the list while writing nothing at
  all. Selection is deliberately narrow — a subject is skipped if it sits under
  the `drawer:`/`tag:`/`topic:`/`room:` namespaces, or if any of its active
  triples was not stamped `auto:remember`, so one hand-asserted fact protects
  the whole subject. A subject whose delete fails is reported as `[purge-FAILED]`
  on stderr, kept out of the deleted count, and makes the command exit non-zero —
  a failure is never printed as a deletion. `--dry-run` reaches the graph without
  hydrating any palace, so the preview cannot trigger the issue-#61 expired-drawer
  reclamation sweep that `PalaceHandle::open` performs; it genuinely writes
  nothing.
- **`kg_list_subjects` MCP tool — discover a palace's KG subjects instead of
  guessing at them** (closes [#4776](https://github.com/bobmatnyc/trusty-tools/issues/4776)).
  `kg_query` needs a subject the caller already knows, and a subject that does
  not exist returns the same empty result as an empty graph, so a guess was
  indistinguishable from a miss. The enumeration already existed at the HTTP
  layer (`GET /api/v1/palaces/{id}/kg/subjects`); this exposes it over MCP.
  Returns `{palace, subjects, with_counts, truncated}` — bare subject strings,
  or `{subject, count}` pairs under `with_counts: true` — alphabetically, with
  `limit` defaulting to 50 and clamped to `1..=200`. `truncated` is set when
  the page filled to the effective limit, so a partial view is never mistaken
  for the whole graph. The two page-size bounds moved to
  `service::core_kg` so the tool and the HTTP routes read one definition; they
  previously lived in `web::kg_routes`, which is not compiled without the
  `axum-server` feature.
- `memory_note` accepts an explicit `room` (ADR-0027 T5). It was hard-pinned to
  `General`, so a curated fact could not be filed anywhere else. The argument is
  optional, goes through the same single `RoomType::parse` as `memory_remember`,
  and still defaults to `General` — a caller that passes nothing is unaffected.
- MCP room surface: `room_list`, `room_create`, and `room_rename` (ADR-0027 T6).
  `room_list` is the discovery primitive the product never had — before it, a
  caller could not learn that a palace had a `decisions` room without already
  knowing the word. `room_create` is idempotent and matches names
  case-insensitively. `room_rename` is the repair path for rooms the migration
  could only name `unresolved-<id>`; it changes a room's NAME and nothing else —
  no drawer is moved, reassigned, or rewritten — and refuses a name already
  owned by another room.
  - `palace_info` gains `room_count`.
  - The `wing` argument is declared on `room_list` / `room_create` so its name is
    stable, and is validated strictly: anything other than the palace's default
    wing is an explicit error rather than a silently ignored argument, because
    wings are not implemented until ADR-0027 T9.
- `memory_recall` and `memory_recall_deep` accept a `room` scope (ADR-0027 T7).
  The filter has worked in the retrieval layer since #3274, but the MCP schema
  carried only `palace`/`query`/`top_k`, so room-scoped recall was reachable
  only through `memory_list` or the HTTP `/recall` route. While the embedder is
  still warming, the lexical fallback lane is filtered too, so a room-scoped
  recall never returns another room's drawer because of daemon state.
- `trusty-memory rooms backfill --dry-run | --apply` (ADR-0027 T10) — the
  operator audit path for a migration that runs against live palaces. `--dry-run`
  prints the label each room would be given, by which confidence step, and how
  many drawers sit behind it, then exits WITHOUT writing; `--apply` is required
  to write. It opens palaces directly rather than through the registry,
  deliberately: every registry open path runs the backfill itself, so going
  through it would have written the very rows the dry run exists to preview.
- Wing MCP surface — `wing_list`, `wing_create`, `wing_rename` (ADR-0027 D2, ticket T9, closes [#4809](https://github.com/bobmatnyc/trusty-tools/issues/4809))
  - `wing_list(palace)` is the discovery primitive: every wing with its label,
    description, room count, and whether it is the default
  - `wing_create(palace, label)` is idempotent — case-insensitive matching, first-seen
    spelling kept for display, and creating `default` returns the palace's existing
    default wing rather than a second one
  - `wing_rename(palace, wing, new_label)` retires the old label (a rename, not an
    alias) and provably touches no room and no drawer, since rooms reference a wing
    by id
  - `memory_remember` gains an optional `wing`, so a write can place its room in a
    named scope; `memory_recall` and `memory_list` gain an optional `wing` that
    restricts results to the rooms that wing owns
  - omitting `wing` everywhere is the pre-wing behaviour exactly — the argument is
    never required, and wing-less writes land in the palace's default wing
  - an unknown `wing` is a loud error naming `wing_list`, never a silent empty
    result; `memory_list` likewise rejects `wing` and `room` together rather than
    honouring one and dropping the other
  - `memory_recall_deep` takes `wing` too, so no recall path silently ignores a scope
  - the `room`/`wing` scope is resolved BEFORE the embedder-warming short-circuit, so a
    scoped recall issued while the daemon is warming is filtered rather than returned
    unscoped
- `memory_remember` and `memory_note` take ADR-0028 Tier C arguments: `fact_key` (a namespaced slot, `pr:4818/state`) and `expires_at` (RFC 3339). Writing an occupied slot retires its prior occupant, which is what stops a point-in-time fact being asserted for weeks after it stopped being true — the estate's most-injected drawer today is a 19-day-old session checkpoint reaching 44.8% of turns. The response envelope now reports `tier` (`"C"` or `"E"`) and, when a slot was requested and refused, `tier_c_refused` naming the reason, so a writer whose slot never took effect is told rather than left guessing. A malformed `expires_at` string is an error (a caller typo, not a degradation); a malformed key or an already-elapsed timestamp degrades to an ordinary drawer (closes [#4886](https://github.com/bobmatnyc/trusty-tools/issues/4886))
- Tier S write-time admission control — a hard cap of 20 standing facts and an 80-character form constraint (ADR-0028 D2/D8, closes [#4888](https://github.com/bobmatnyc/trusty-tools/issues/4888))
  - the four hot predicates (`is_alias_for`, `has_convention`, `is_fact`,
    `is_shorthand_for`) feed the always-injected prompt surface, which is paid for on
    every turn of every session; the 21st fact is now REJECTED at write time rather
    than silently dropped or truncated at read time
  - the rejection is actionable: it names all 20 facts currently occupying the surface
    with their `subject`/`predicate`, and names `remove_prompt_fact` as the tool that
    retires one, so the caller can choose what to trade away
  - an object longer than 80 characters is rejected with its actual length and the
    limit; a rule that does not fit is a document and belongs in `CLAUDE.md` with a
    pointer
  - both rejections are fail-closed — the write does not reach storage
  - enforced on every path that can create a hot triple, not just the two obvious
    ones: the `kg_assert` and `add_alias` MCP tools, the `discover_aliases`
    auto-discovery loop, the **chat assistant's `kg_assert` tool** (`POST /api/v1/chat`),
    `POST /api/v1/palaces/{id}/kg`, `POST /api/v1/kg/aliases`, and the offline
    `kuzu-migrate` relation import. Two of these were live bypasses rather than
    hypothetical ones: the chat tool takes `predicate`/`object` straight from the
    model on a surface users hit every turn, and the HTTP KG endpoint is where
    `trusty-mpm`'s provisioner seeds its identity fact
  - the cap cannot be raced past: counting active facts and then writing is two
    steps, and nothing else serialized them — the KG's single-writer actor orders
    writes only within one palace while the count spans all of them. A new
    admission mutex is held from the count through the write. Measured before the
    fix: 16 concurrent writers contending for 1 free slot were all admitted,
    landing the surface at 35
  - the offline `kuzu-migrate` import refuses hot predicates outright rather than
    counting free slots. A bulk legacy import is not a deliberate act of authoring
    a standing rule, which ADR-0028 D8 point 3 requires, so legacy relation data
    never reaches Tier S no matter how much room is left. Refusals join the
    existing warn-and-skip path and name `kg_assert` as the way to author the fact
    deliberately, where the real gate applies. This removes the cap arithmetic
    from that path entirely, and with it any way for the offline gate to be off by
    one or to fail open
  - `discover_aliases` is the one bulk writer, and it stops at the cap instead of
    aborting: aliases that fit are written, the rest come back in a new `rejected`
    array with a single `rejected_reason`, alongside a `complete` flag so a caller
    reading only `new`/`already_known` cannot mistake a partial batch for a whole
    one. A workspace with more crates than Tier S has slots is ordinary — this one
    has — so aborting would both make the tool unusable there and strand the
    aliases written before the refusal
  - the cap counts ACTIVE facts only: retracting a fact frees its slot immediately,
    since retraction closes the interval rather than deleting the row
  - re-asserting an already-active `(subject, predicate)` in the same palace is a
    replacement, not an addition, and stays admitted at the cap — otherwise an author
    who filled the surface could never correct an existing rule
  - cold (non-hot) predicates are untouched: neither limit applies to ordinary
    knowledge-graph writes, which never reach the injected surface
- **Quarterly re-affirmation for Tier S standing rules, and a `trusty-memory
  doctor` check that reports overdue ones (issue #4890, ADR-0028 D8 point 4).**
  The write-time cap of 20 landed in #4895 and stops the always-injected surface
  from *growing*; it does nothing about a rule that was true when written and
  quietly stopped being true. Such a rule keeps its slot forever and is
  re-transmitted on every turn of every agent session.
  - Every Tier S fact now carries `affirmed_at`, surfaced on both read paths:
    the `list_prompt_facts` MCP tool and `GET /api/v1/kg/prompt-facts`. The
    field is additive — pre-#4890 clients decode both responses unchanged.
  - `affirmed_at` is **derived** from the active KG row's `valid_from` rather
    than stored as a second column. `assert` already rewrites `valid_from` on
    every assertion, so the value is correct by construction on all 93 existing
    palaces with no migration, and no write path can forget to set it.
    Re-asserting a rule **verbatim counts as re-affirmation** — that is the
    deliberate choice, since retyping a rule is exactly the human review the ADR
    asks for.
  - `trusty-memory doctor` gains a fifth check, "Tier S re-affirmation". It
    names every rule unaffirmed for more than 90 days, its age in days, and both
    the re-affirmation path (`kg_assert`) and the retirement path
    (`remove_prompt_fact` with the row's `subject` and `predicate`) — the same
    way the cap's refusal message names the current 20.
  - **The check never retires anything, and never returns `Fail`.** Promotion
    and retirement of a standing rule are deliberate human acts (D8 point 3); a
    `Fail` would flip `doctor`'s exit code and let a stale rule break a scripted
    health gate, pressuring someone into deleting it unreviewed. A stale rule is
    unreviewed, not broken, so the strongest verdict is `Warn`. When the daemon
    is unreachable the check reports `Unknown`, never `Pass`.
- `trusty-memory backfill-report` — the read-only triage list for ADR-0028's human-gated
  backfill (Migration step 3, closes [#4891](https://github.com/bobmatnyc/trusty-tools/issues/4891))
  - ranks existing drawers by how many turns they actually reached, so the worst
    offenders are triaged first — the ADR's motivating case is a 19-day-old session
    checkpoint reaching 44.8% of turns, and a stale drawer nobody retrieves costs nothing
  - each row carries what a single triage decision needs: drawer id, content excerpt,
    age, injection count and share of that palace's turns, stored importance and its
    decayed value, whether `expires_at` is already set, and room/palace
  - injection frequency is recovered from the enriched-prompt hook logs, which record the
    rendered injection but no drawer id. The join re-renders each drawer's preview with
    the same `drawer_preview` the injection pipeline uses and counts matching bullets;
    against the live estate it reproduces ADR-0028 §C7's table — the top drawer measures
    45.1% of `trusty-tools` turns where the ADR measured 44.8%, and the second measures
    20.7% against its 21.2%. The share is quoted rather than the raw count because the
    count climbs with every logged turn; only the ratio is stable enough to cite
  - two drawers in one palace whose content truncates to the same 220-char excerpt are
    indistinguishable in the logs and receive one combined count. Such rows are marked
    `⚠ SHARED` with a content digest that separates them, and counted in the header, so a
    combined count can never be mistaken for a per-drawer one. The live estate has no
    collisions today
  - a drawer created before the scanned log window carries `predates-log-window`, so a
    reading of 0 injections is distinguishable from "genuinely never retrieved" — the two
    warrant opposite decisions
  - no tier is suggested. §C4 measured why: `resume-target` splits 71/26 across tiers, so
    a tag-derived verdict would be wrong for a quarter of rows while looking exactly as
    confident as the rest. Rows carry checkable observations instead
  - with no hook log present the report says the counts are missing data rather than
    presenting estate-wide zeros as an absence of stale drawers
  - `--json` for scripted triage; `--palace`, `--limit`, `--min-injections`, `--logs-dir`
  - the command writes nothing, by construction: it never opens a `PalaceHandle` (that
    path deletes expired drawers at open, and expired drawers are exactly what a human
    triages), and it reads a private copy of each palace's redb store rather than the live
    file, because `OpenIntent::ReadOnlyClient` only snapshots when the file is already
    locked and otherwise reaches `Database::create` — which runs an init write
    transaction and can rename an incompatible-format store aside
- `palace_reembed` MCP tool — reports drawers that have no vector and optionally re-embeds them ([#4906](https://github.com/bobmatnyc/trusty-tools/issues/4906))
  - defaults to a dry run: it returns the exact set of vectorless drawer ids without touching the embedder
  - `dry_run: false` repairs them; it lives in the daemon because the daemon holds the palace's writer lock, so a CLI would only ever get a read-only snapshot it cannot write vectors into
- `GET /health` reports `unopenable_palaces` — the id and reason for every palace present on disk that startup hydration refused. The key is omitted when there are none, so a healthy daemon's payload is unchanged (#4911).
- `bm25_backfill` — a lossless feeder that indexes a palace's existing drawers.
  The live write path (`bm25_index_enqueue`) holds a 256-slot channel written
  with `try_send` and drops on full, so a backfill routed through it would have
  dropped roughly 80% of the largest palace's 1311 drawers and left it answering
  lexical queries from a fifth of its content. The feeder awaits each document's
  ack instead, so nothing is ever offered to a full queue. Idempotent, bounded
  by a per-op and a per-palace deadline, and it reads coverage back from the
  daemon rather than trusting its own submission count. Runs as a serial startup
  sweep over palaces that have drawers; `TRUSTY_BM25_NO_BACKFILL=1` defers it.
- `palace_unalias`: free drawers whose vector was destroyed by an id collision, so a `palace_reembed` run can make them findable again ([#5005](https://github.com/bobmatnyc/trusty-tools/issues/5005))
  - dry-run by default, like `palace_reembed`. It reports the drawer id SET (`freed_ids`), never a bare count — a count-based all-clear is the defect #5005 is about
  - callers branch on `outcome` (`clean` | `planned` | `repaired` | `partial` | `unavailable`) or `success`; `partial` and `unavailable` carry ids and neither is a success. `reembed_required` says outright when a `palace_reembed` run is still owed
  - reports `unnameable_keys`: keys in a collision group that name no drawer, so `aliased_before_ids` can be empty over a real collision. Branch on `outcome`, never on the id counts
  - `palace_reembed`'s tool description now states the guard: `missing: 0` is not a complete account of what is retrievable, so read `alias_audit` — and act only on `is_clean: true` — before deleting a drawer on the strength of that report
- Periodic BM25 coverage repair sweep (`bm25_repair`). The write path drops on a
  full queue, and the only thing that repaired a drop was the next daemon
  restart. A dropped enqueue, a failed index call, and an unverified startup
  sweep now queue the palace, and the sweep re-runs the lossless backfill on an
  interval (`TRUSTY_BM25_REPAIR_INTERVAL_SECS`, default 300s, `0` disables). A
  palace whose coverage is still unverified stays queued.
- The startup sweep enumerates palaces from disk (`list_palaces` + `open_palace`)
  instead of `registry.list()`, which snapshots only currently-open handles and
  is capped at 64. On a ~99-palace host at least 35 were never probed, never
  queued, and the sweep still logged `all coverage verified`. Palaces that
  cannot be enumerated, opened, or verified are now counted and queued, and a
  sweep that enumerated nothing can no longer read as complete.
- The repair pass resolves palaces with `open_palace`, which hydrates. A dirty
  palace that went idle and was evicted was previously dropped from the queue
  permanently, so its gap waited for a restart.
- Sweep enumeration reads palace ids off the data root rather than
  `PalaceStore::list_palaces`, which returns `Ok` while silently dropping any
  palace whose `palace.json` will not decode. Such a palace was absent from the
  count and from the repair queue while the sweep still logged clean; it is now
  seen, recorded as unopenable, and queued.
- A closed BM25 index queue marks its palace dirty, matching the full-queue
  arm. Both lose the write identically.
- **`kg-rebuild --merge-punctuated-twins`** folds a pre-#4678 punctuated entity
  node onto its cleaned twin, so `` `redb` `` and `redb` stop being two nodes for
  one thing. #4678's edge trim fixed extraction going forward and split every
  entity already in the graph; nothing removed the old node, because the four
  pattern predicates are absent from `FUNCTIONAL_PREDICATES` (an `assert` adds
  the cleaned spelling beside the punctuated one) and `--purge-stale-subjects`
  only selects subjects `is_stop_token` rejects, which a real entity never trips.
  Each rebuild over the same drawer content widened the split.

  This is a merge, not a delete: every auto-extracted triple is re-asserted under
  the cleaned identity and only then retracted at the punctuated one, in BOTH the
  subject and the object position, so the merged node keeps its own pre-existing
  triples and gains the re-pointed ones. Object-position re-pointing is what
  needed #5396's `retract_triple` — closing the whole `(subject, predicate)` pair
  would have taken the punctuated object's correct siblings with it.

  Off by default, prints every move, and takes `--dry-run` (which now gates on
  either maintenance flag rather than on `--purge-stale-subjects` alone) to
  report the list while writing nothing. Selection is as narrow as the purge's: a
  term under the `drawer:`/`tag:`/`topic:`/`room:` namespaces never moves, only
  triples stamped `auto:remember` are rewritten, and a triple carrying a
  punctuated stopword at EITHER end is left alone — so `is_stop_token` partitions
  the two passes in the object position too, and the merge cannot hang a `("the`
  off the cleaned node where the subject-selecting purge could never reach it.
  Re-running is a no-op.

  A re-point that cannot write is reported as failed rather than merged and
  exits non-zero, the cleaned node is written before the punctuated row is
  closed so a failure mid-way leaves the fact readable at one node or the other,
  and a data root that cannot be listed fails the run instead of reporting an
  empty one.
- `kg_triple_count_or_zero`'s degrade now has in-crate test coverage ([#5489](https://github.com/bobmatnyc/trusty-tools/pull/5489))
  - The degrade rule moved into its own `triple_count_or_zero(palace, read)` helper that takes the already-performed read as a parameter, so `triple_count_or_zero_degrades_a_failed_read_to_zero` can pin the arm #5384 cares about — a failed count must become a *logged* `0`, never a silent one. `KgStoreRedb::db()` is `pub(super)` to `trusty-common`, so the failure cannot otherwise be induced from this crate, and the error arm was unexecuted here.
  - Behaviour at every call site is unchanged.

### Fixed

- `DELETE /api/v1/palaces/{id}/kg/triples/{triple_id}` closes the one triple named, not every object at its `(subject, predicate)` pair.
  - The id encoded only `subject + "\0" + predicate` and the service called the pair-level retract, so deleting `alpha is thing-a` also closed `alpha is thing-b`. Retraction is a soft close, so triples lost this way are still readable through `dump_all_triples`.
- Retracting a hot-predicate triple over HTTP rebuilds the prompt cache, matching the `kg_retract_triple` MCP tool. Previously a retracted Tier S fact kept being injected until the next write.
- **`kg_list_subjects`' tool description told callers two things that stopped
  being true.** It claimed a `kg_query` miss "returns the same empty result as
  an empty graph, so a guess tells you nothing" — but since
  [#5385](https://github.com/bobmatnyc/trusty-tools/issues/5385) a miss carries
  `graph_state: subject_not_found` or `graph_empty` plus a hint. It also
  claimed `truncated: true` means "the page filled to `limit` and more subjects
  may exist" — but since
  [#4810](https://github.com/bobmatnyc/trusty-tools/issues/4810) the handler
  over-fetches one row, so `truncated` is set only when a further subject was
  actually seen, and a page that exactly fills `limit` reports `false`.
- Updated doc comments, `Cargo.toml`, and `README.md` that still named
  `open-mpm` as a consumer of the library-only (`--no-default-features`)
  build path to say `trusty-agents` (renamed in #831).
- two `tools::tests` no longer depend on an environment variable another test
  happened to leak (closes [#4413](https://github.com/bobmatnyc/trusty-tools/issues/4413); refs [#4407](https://github.com/bobmatnyc/trusty-tools/issues/4407), [#3451](https://github.com/bobmatnyc/trusty-tools/issues/3451)).
  `add_alias_round_trip_through_prompt_cache` and
  `dispatch_discover_aliases_inserts_new_and_dedupes` build `AppState` inline
  (they need `with_default_palace`) and so never ran `test_state()`'s
  `TRUSTY_SKIP_PALACE_ENFORCEMENT` write — they passed under `cargo test` only
  because a sibling test in the same process had set it first. In isolation they
  verified nothing, failing at `palace_create` before reaching any assertion.
  Both now call a named `skip_palace_enforcement()` helper, which
  `test_state`/`test_state_warming` share. `cargo nextest run -p trusty-memory`
  (per-test process isolation) goes from 2 failures to 527/527 passing.
- **`trusty-memory doctor` no longer reports HEALTHY while the daemon is
  wedged (issue #4001).** During the #3992 incident six threads sat parked in
  `concurrent_open::backoff_sleep_ms` with a `memory_remember` hung ~1800 s,
  and doctor reported healthy throughout — it checked HTTP liveness, fastembed
  cache state, and lock-file staleness, none of which can observe a wedged
  worker pool. The daemon-health check now reads the `/health` body and fails
  on a reported wedge, naming the age and in-flight count.

- **`trusty-memory doctor` distinguishes "could not determine" from "down"
  (issue #4005).** New `CheckStatus::Unknown`, rendered `❔` and counted in its
  own summary column rather than folded into `passed`. A probe that times out
  now reports Unknown instead of a hard failure, and a 2xx whose body carries
  no worker observation (an older daemon, or an unreadable body) is Unknown
  rather than a pass doctor cannot support. The `/health` probe budget also
  rose from 2 s to 10 s: the default handler samples RSS/CPU behind a mutex and
  enumerates open file descriptors, work the MCP request path never does, so
  under load it could miss a 2 s budget that real traffic never approached.

---
- **`trusty-memory monitor web` no longer reports a healthy daemon as down
  (issue #4635).** `commands::daemon_guard` probed `{base}/api/v1/health` in
  two places — `probe_health()` and the `health_url` field it handed to
  `spin_until_ready` — but `web::router` registers only `GET /health`
  (`src/web/mod.rs:190`). Against a live daemon on :7070, `/health` answers 200
  and `/api/v1/health` answers 404, so the guard always took the cold path: it
  printed `◉ Starting trusty-memory daemon…`, spawned a duplicate daemon (which
  self-exited via `single_instance_check`), then spun on the dead URL for the
  full 30 s startup budget and errored out, leaving the dashboard unreachable
  from its documented entry point. Both probe sites now derive the URL from a
  single `health_url()` helper — the drift between them is what allowed the two
  to disagree — matching the `/health` path already used by
  `commands::single_instance`, `commands::start`, and
  `trusty_common::monitor::memory_client`.

- **`trusty-memory port` help text no longer instructs a 404 route
  (issue #4635).** The `--help` example and two `commands::port` doc comments
  told users to `curl http://127.0.0.1:$(trusty-memory port)/api/v1/health`;
  they now name `/health`.
- Bounded the per-palace chat-session store cache, closing an unbounded
  file-descriptor leak that would have hit `EMFILE` in ~3-4 weeks (#4639)
  - `AppState::session_stores` was a `DashMap` with no `remove`, TTL, or cap, so
    every palace the daemon ever touched leaked one `chat_sessions.redb` handle
    for the process lifetime — a live daemon was measured holding 844, all of
    them pinning files already unlinked from disk, growing ~250-300/day against
    an 8 192 fd ceiling
  - it is now an LRU cache capped at 32 resident handles
    (`TRUSTY_MEMORY_MAX_OPEN_SESSION_STORES`), mirroring the `PalaceRegistry`
    LRU that already bounds kg/usearch/recall handles; evicted stores reopen
    from disk transparently on the next request
  - eviction never closes a store a caller still holds, so an in-flight chat
    stream cannot be interrupted and no second open of a live redb file can
    occur
  - `delete_palace` now drops the palace's cached handle, so deleting a palace
    actually releases its fd instead of pinning the deleted inode
- **The palace graph view no longer presents a truncated graph as complete
  (issue #4670).** `GET /api/v1/palaces/{id}/kg/graph` capped `triples` at
  `KG_GRAPH_MAX_TRIPLES` (5,000) while `node_count` / `edge_count` /
  `community_count` in the same payload were computed over the FULL in-memory
  adjacency. On the live `trusty-tools` palace that meant the UI rendered 5,000
  triples under a badge reading "9,311 nodes", with nothing in the response
  indicating a partial view — and because `list_active` orders by `valid_from`
  DESC, the 3,266 dropped triples were silently the OLDEST ones. The payload now
  carries `returned_triple_count`, `active_triple_count`, and a derived
  `truncated` flag, and the graph view's header always states what is rendered
  versus what exists ("75 of 9,311 nodes shown — click a node to expand").
- **KG pattern extraction no longer turns function words into entities
  (issue #4678).** A `PATTERN_TABLE` marker hit (`is a`, `works at`, `uses`,
  `depends on`) took the token on each side as subject and object with no test
  applied, so "calling them is a no-op" asserted `them --is-a--> no-op` into the
  live graph. Tokens are now screened by `is_stop_token`: a closed-class
  function word (article, pronoun, preposition, conjunction, copula, auxiliary,
  discourse adverb) or anything shorter than three characters is refused, and
  refusing either side drops the whole triple rather than half of it. Short
  names this workspace actually discusses — `Go`, `C`, `C#`, `AI`, `KG`, `PR`,
  `CI`, plus the crate aliases `tm`/`ts`/`tc`/`ta` — are allowlisted past the
  length floor, so the filter costs no recall on them. The filter is lexical
  and judges one token at a time, so it does not reach a bad triple whose two
  tokens are both ordinary words (`squash --is-a--> ancestor`); that residue is
  pinned by a test rather than left unstated.
- **Entity tokens no longer keep the punctuation wrapped around them
  (issue #4678).** `first_token` trimmed a TRAILING run of punctuation while its
  doc promised it stripped the leading one, and the set both token helpers used
  omitted backticks, brackets and asterisks — the characters drawer content
  actually wraps names in. So "trusty-memory uses `redb` for persistence"
  asserted the object as `` `redb` ``, a second node for an entity that already
  had one. Both helpers now strip punctuation from both edges through one shared
  `clean_token`, and interior characters are untouched so `no-op`, `c#` and
  `src/main.rs` survive whole.
- palace counts that are UNKNOWN no longer render as a bare `0` (closes [#4682](https://github.com/bobmatnyc/trusty-tools/issues/4682))
  - the /ui Palaces view showed `0 wings / 0 drawers / 0 vectors` directly above a "Drawers (1)" list, because the header badges came from the peek-based `GET /api/v1/palaces` while the drawer list came from a route that opens the palace
  - expanding a palace now also fetches `GET /api/v1/palaces/{id}` (~0.1s) and merges its live counts into that row; `api.getPalace()` had existed and been dead code
  - `monitor palaces <id>` reads `GET /api/v1/palaces/{id}` instead of filtering the bulk list, so its counts no longer depend on whether the palace happened to be LRU-resident
  - wherever the daemon reports `cached: false`, the UI and CLI render `—` (JSON: `null`) rather than `0`
  - the peek-based list route from #4640/#4637 is unchanged — this was entirely caller-side
- The daemon inherits the #4764 panic-safety fix for its disk-size metrics
  ticker, which calls the same shared `trusty_common::sys_metrics::dir_size_bytes`
  walk that self-aborted `trusty-search` 40 times in a week. `trusty-memory` had
  produced no crash reports of its own, but shared the vulnerable code path
  exactly (#4764)
- `trusty-memory` now installs a panic hook at startup that logs the panic
  payload, location, thread, and backtrace through `tracing` before the default
  hook runs, so a future abort arrives with its cause in the log stream rather
  than only as a symbol-mangled macOS `.ips` report (#4764)
- **`kg_query` no longer reports an empty graph when only the subject is
  missing (issue #4775).** Any subject with no active triples got the hint
  "Knowledge graph is empty. Run kg_bootstrap …", including on a graph holding
  thousands of triples — the handler never consulted a whole-graph total, so it
  asserted something it could disprove, and sent callers to re-seed an
  already-seeded graph. The response now always carries `kg_triple_count` (the
  whole-graph active total, on hits and misses alike), and a miss adds a
  `graph_state` of `subject_not_found` or `graph_empty` with the matching hint —
  the `subject_not_found` hint names `kg_list_subjects` so the recovery step is
  a tool call rather than a second guess. A hit carries neither field, so their
  absence means the subject was found. The MCP tool schema is unchanged.
- The test that pinned the old behavior (`kg_query_emits_hint_when_palace_empty`)
  asserted the falsehood and passed: `palace_create` auto-bootstraps at least two
  triples, so the graph it called empty never was. It is replaced by one test per
  outcome, each establishing its own precondition.
- MCP and HTTP now agree on which room a `room` argument names. The MCP tools
  carried their own exact-case, alias-free parser while HTTP used
  `RoomType::parse`, so `room="backend"` stored into `Backend` over HTTP and
  into `Custom("backend")` over MCP — two different rooms with different ids,
  each invisible to the other's filter. There is now one parser
  (`RoomType::parse`), per the common-entry-point rule (ADR-0027 T3).
  - **Behaviour change:** a *new* MCP write with `room="backend"` now resolves
    to `Backend` rather than `Custom("backend")`, and custom room names are
    lower-cased the way HTTP has always lower-cased them. Existing drawers are
    untouched, so a palace can legitimately hold both a legacy
    `Custom("backend")` room and `Backend`; both are now enumerable, and room
    merging is designed but deferred (ADR-0027 D5). Where the legacy room was
    backfilled, the shared canonical key means the new write lands on the
    legacy room's id rather than creating a second one.
- `PalaceInfo.wing_count` stopped reporting a room count (closes
  [#4811](https://github.com/bobmatnyc/trusty-tools/issues/4811), ADR-0027 T8).
  Since the day it shipped, the field rendered as "N wings" in the palace UI and
  the TUI health panel while actually carrying the number of distinct rooms. A
  truthful `room_count` is now reported alongside it, read from the `ROOMS`
  registry so it agrees with `room_list`, and both readers were migrated to it.
  `wing_count` is retained as a deprecated wire field reporting `1` — there is
  exactly one wing (`DEFAULT_WING_ID`) in every palace until ADR-0027 T9 adds the
  Wing entity — and `0` when the palace is not resident, matching the
  unknown-vs-empty contract of every other count on the row.
- `PalaceInfo.wing_count` reports the real number of wings (ADR-0027 T9, [#4809](https://github.com/bobmatnyc/trusty-tools/issues/4809))
  - #4811 replaced the old room-count-under-a-wing-label with a hardcoded `1`,
    correct while `DEFAULT_WING_ID` was the only wing the model could hold. T9's
    `wing_create` made more than one possible, so the constant became the same
    category of lie the field carried before
  - it is now read from the `WINGS` registry — the same source `wing_list` uses —
    so the number and the tool surface cannot disagree
  - `0` still means unknown for an uncached palace (#4637); an open palace whose
    registry cannot be read degrades to `1`, never to `0`
  - `palace_info` gains `wing_count` alongside the `room_count` #4807 added
- Membership-style knowledge-graph facts are recorded correctly ([#4810](https://github.com/bobmatnyc/trusty-tools/issues/4810))
  - A predicate that names several things — a room's drawers, a project's dependencies — used to keep only the most recently asserted object; all of them are now retained.
  - `/kg/graph`, `kg_gaps`, and neighbour expansion report the real edge set instead of one edge per `(subject, predicate)`.
- Expect `kg_count` totals to RISE on existing palaces after the one-time migration at first open. That is previously-hidden data becoming visible, not a regression.
- Alias and convention predicates (`is_alias_for`, `has_convention`, `is_fact`, `is_shorthand_for`) are unaffected — they remain single-valued, so prompt-fact injection does not grow.
- `memory_recall` and `memory_recall_deep` no longer return the same drawers for every query (closes [#4836](https://github.com/bobmatnyc/trusty-tools/issues/4836))
  - the daemon readiness flag was written once, by the startup embedder warm-up; a single failed attempt pinned it at `Warming` for the daemon's whole life, and the MCP recall handlers read it to pick a degraded fallback that ignores the query. Resolving the embedder now clears the flag, and recall consults the embedder itself rather than trusting a flag that cannot be refreshed from the path that reads it.
  - `AppState` no longer carries a second embedder cell independent of `retrieval::shared_embedder()`. Startup latched readiness off one cell while every recall used the other, so the flag described an embedder the request path never touched — and the daemon loaded two ~90 MB ONNX sessions instead of one.
  - `/health` no longer reports `daemon_state: "warming"` on a daemon whose embedder is live — the HTTP path never touches the readiness latch, so that field could contradict the results the same daemon was serving.
- `make deploy` no longer declares `com.bobmatnyc.trusty-memory` canonical — a
  label no host has ever had — nor unloads a `com.trusty.trusty-memory` the
  daemon does not use. The real unit is `com.trusty.memory`. The target now
  defers to `trusty-memory service install`, which evicts old labels under
  launchd with a rollback, instead of a shell `unload`/`load` pair that could
  fail silently and leave the daemon running CLI-detached (#4868)
- `service install` evicts the launchd labels earlier installs registered.
  Removing the Makefile's `launchctl unload` + `rm -f` of
  `com.trusty.trusty-memory` without moving that job into the installer would
  have LOST an eviction this crate already had, leaving a stale unit for a later
  bootstrap to find. `deploy` also boots out the legacy label before
  `cargo install` (#4868)
- Startup palace hydration now opens each palace with the registry's configured `OpenIntent` instead of the zero-arg `PalaceHandle::open` default. `AppState::load_palaces_from_disk` is the path a restarting daemon takes for every palace it already has on disk — the common case — and it was hardcoded to `ReadOnlyClient`, so `main.rs`'s `with_writer_intent()` reached only palaces created after startup. The daemon consequently refused every palace whose store needed the #702 incompatible-format recovery, despite being the writer that owns those files (#4911).
- A palace that startup hydration cannot open is now recorded on the registry rather than only logged. It was absent from the handle cache and absent from `palace_list`, so a refused open read to an operator exactly like deletion even though the bytes were intact (#4911).
- `kg-rebuild`'s applying pass now opens palaces with `OpenIntent::Writer`. It asserts triples through the handles it opens, but built its registry with the default `ReadOnlyClient` intent, so when the daemon held the write lock it silently received a snapshot and every `kg.assert` failed into the non-fatal warn arm — the run reported success having written nothing. It now fails loud against a running daemon instead, matching what the purge pass in the same command already did. The redundant `load_palaces_from_disk` pre-open it replaces also defeated the intent, since that path opens every palace with the zero-arg `PalaceHandle::open`; palace enumeration reads from disk, so nothing observable changes for a rebuild that was already writing correctly (#4911).
- **The `prompt-context` recall query is shaped to the embedder's window instead
  of being cut inside it (closes [#4972](https://github.com/bobmatnyc/trusty-tools/issues/4972)).**
  The raw user prompt went to `/recall` verbatim and `all-MiniLM-L6-v2` truncated
  it at 512 tokens with no warning, no metric and no signal to the caller, so the
  vector represented a prefix. Over the logged corpus 52.0% of prompts exceed
  that window, and 65.3% arrive wrapped in a `<task-notification>` envelope whose
  task ids and absolute paths spend a median 253 of the 512 tokens before any
  payload begins. The hook now strips that envelope to its `<summary>` and
  `<result>` — which alone raises the share of prompts that fit whole from 46.1%
  to 55.3% — and, when the remainder is still over budget, keeps whole leading
  lines (falling back to whole words) rather than letting the cut land mid-word.
  Every reduction is recorded: a `recall_query` object on the enriched-prompt log
  line (`original_tokens`, `sent_tokens`, `sent_tokens_max`, `budget_tokens`,
  `envelope_stripped`, `units_dropped`) plus a `tracing::warn!`. The budget is
  overridable with `TRUSTY_MEMORY_PROMPT_QUERY_TOKENS`; setting it well above the
  real window restores the previous behaviour.

  The token estimate charges ASCII-letter runs 1 token per 2 characters rather
  than per 3. The old divisor was calibrated on English and underestimated every
  compound-word language measured against the model's own tokenizer — Hungarian
  342 against a true 372, Finnish 362 against 392, Dutch 332 against 362 — which
  let those prompts pass through as fitting and be cut inside the embedder while
  the new metric reported no loss. The cost is paid by English: a prompt now
  delivers ~189 true tokens of the 512-token window rather than ~291.

  No divisor above 1 token per character can bound a run of ASCII letters, so
  `recall_query` also carries `sent_tokens_max`, a true ceiling on what was sent.
  `sent_tokens <= budget_tokens` is an estimate clearing a budget, not a proof;
  `sent_tokens_max > budget_tokens` marks the sends whose fit could not be
  proven, so the log stops reporting a clean pass on a query the embedder may
  still have cut.
- **`apiBase()` returned a fragment-bearing string on a hash-routed load.** `computeBase()` in `ui/src/lib/base.js` ran its `$`-anchored strips against the raw `document.baseURI` rather than its pathname, so at `…/#/` the returned base still carried the fragment (closes [#4980](https://github.com/bobmatnyc/trusty-tools/issues/4980))
  - trusty-memory serves its SPA at the ROOT (`src/web/static_assets.rs`), not under `/ui/`, so the `ui/` strip is a no-op here and `apiUrl()` stayed correct — relative URL resolution discards the fragment. Nothing in the SPA calls `apiBase()` directly, so there was no user-visible failure in this crate
  - trusty-search and trusty-analyze mount under `/ui/` and were genuinely broken by the same code; the fix is applied identically here to honour the KEEP IN SYNC contract and to stay correct if memory ever moves to a `/ui/` mount
  - the strips now run against `new URL(document.baseURI).pathname`, re-joined to `origin`; the `window.__MEMORY_BASE__` override branch and the non-browser guard are unchanged
- `Bm25Supervisor` now bounds the daemon population. Nothing but `shutdown` ever
  removed an entry from its map, so one cross-palace `memory_recall_all` over
  ~99 palaces left 99 child processes resident for the daemon's lifetime — and
  each one's memory scales with its palace's drawer text. Two limits now apply
  on every `ensure_running`: a cap on concurrently-live daemons with
  least-recently-used reaping (`TRUSTY_BM25_MAX_DAEMONS`, default 3), and a
  per-daemon RSS ceiling compared against a real measurement rather than merely
  declared (`TRUSTY_BM25_RSS_LIMIT_MB`, default 512, `0` disables). Spawns are
  serialised so a burst fan-out cannot satisfy the cap per-caller and violate it
  in aggregate. An unmeasurable RSS never reaps.
- `palace_reembed` no longer gives a false all-clear for drawers whose vector was overwritten by another drawer's (closes [#5005](https://github.com/bobmatnyc/trusty-tools/issues/5005))
  - it now returns `alias_audit` (`clean` | `aliased` | `unavailable`), `alias_audit_error`, `vector_key_rows`, `distinct_vector_ids`, `aliased`, and `aliased_ids` alongside `missing`; `missing` counts drawers with no vector key, and an aliased drawer HAS a key, so `missing: 0` was reported for a palace with four unretrievable drawers
  - a failed audit reports `unavailable` with null in EVERY count-shaped field — `aliased` and `aliased_ids` included, never zeros or empty arrays — a deletion-bearing workflow must require `alias_audit == "clean"` as well as `missing == 0` ([#5000](https://github.com/bobmatnyc/trusty-tools/issues/5000) resolution item 3)
- **The BM25 lexical lane addressed the wrong palace, for reads and for writes
  (part of issue #5036).** Two independent keying faults compounded.
  `AppState::bm25_client` was built once as `Bm25Client::for_palace(default_palace)`
  (`src/lib.rs:767`) and holds one fixed socket path, so every search and every
  live index write went to the DEFAULT palace's socket no matter which palace
  was being queried. And the recall handlers passed the palace slug the caller
  REQUESTED while the vector lane used the handle `open_palace` had resolved —
  which differ whenever an alias is involved. `palace_aliases.json` maps
  `bobmatnyc-trusty-tools → trusty-tools`, and the alias directory holds no
  `palace.json`, so `palace_ids_on_disk` (`src/bm25_backfill.rs:667`) never
  enumerates it: the backfill wrote the canonical palace's corpus, reported full
  coverage, and the search read a corpus nobody had written to. On the write
  path the drawer landed in another palace's corpus and the call SUCCEEDED, so
  nothing marked the palace dirty and the repair sweep never ran. Search and
  index now resolve a client bound to the palace's own socket
  (`bm25_client_for_palace`), and every call site keys on `handle.id`.
  `recall_without_embedder` no longer takes a `palace` parameter at all — it
  reads the id off the handle, so the two lanes cannot disagree by construction.
  With `TRUSTY_BM25_DAEMON` unset the lane is off and behaviour is unchanged.
- **`prompt-context` no longer injects drawers that did not match the prompt
  ([#5037](https://github.com/bobmatnyc/trusty-tools/issues/5037)).** The hook asked for `top_k` drawers and rendered whatever came
  back. A probe of "what is the capital of France" against the live palace
  returned five drawers all scoring exactly `0.15` — the L1 no-similarity
  penalty — formatted identically to a genuine `0.56` hit, so the reader could
  not tell noise from signal. Four changes:

  - **Relevance floor.** `RecalledDrawer` now parses the `score` the recall
    endpoint has always sent, and drawers below the floor are dropped via
    `trusty-common`'s `apply_relevance_floor` (default `0.35`; set
    `TRUSTY_MEMORY_PROMPT_MIN_SCORE=0` to restore the old behaviour). It runs
    after the deny-tag filter so a tag-excluded drawer is never also counted as
    withheld.
  - **Withheld notice.** When the floor drops drawers the injection says so and
    points at `memory_recall`, with distinct wording for a partial drop and for
    a recall that kept nothing. Zero candidates still renders nothing — an empty
    palace has nothing to announce. Without this the floor would have swapped a
    visible wrong answer for an invisible one.
  - **Larger budget.** `DEFAULT_TOP_K` 5 → 12 (override ceiling 20 → 30) and
    `INJECTION_BYTE_CAP` 4 KB → 8 KB. Both were sized when nothing distinguished
    a good recall from a bad one, so extra room only bought more noise; with the
    floor active the extra slots can only fill with candidates that cleared it.
    Measured over 80 real logged prompts, `K=12` renders a drawer section of at
    most ~2.7 KB.
  - **Whole-input query, pinned.** The recall query was already the entire user
    prompt; `recall_query_is_the_whole_prompt` now pins that against the
    truncating `hook_prompt_excerpt` helper sitting next to it. Truncation at
    the embedder's 512-token window is a separate layer and remains
    [#4972](https://github.com/bobmatnyc/trusty-tools/issues/4972).
- **The injected drawer preview no longer renders storage provenance or an
  uncapped tag list (closes [#5038](https://github.com/bobmatnyc/trusty-tools/issues/5038)).**
  `compose_injection` walked every tag on every recalled drawer, so
  `creator:client`, `creator:version`, `creator:source` and `creator:cwd` — the
  last a ~90-character absolute path — rendered on each of ~12 drawers per
  firing, alongside a median 17-tag topical list. Measured over 17,176 real
  firings in the enriched-prompt log, the `_(tags: …)_` suffix was **53.0% of
  every byte the hook injected**, outweighing the content preview it labels on
  82.3% of drawers. `INJECTION_BYTE_CAP` never fixed that — it only meant the
  noise evicted real drawers instead of growing the block. Rendering now drops
  the `creator:*` namespace (via `attribution::is_creator_tag`, the predicate the
  TUI and dashboard already hide those tags with) and caps the rest at 4 with a
  `+N more` marker, returning 40.1% of the injection to content. The tags are
  untouched in storage and still returned by `memory_list` / `memory_recall`.
- The rendered tag suffix is now bounded in characters as well as count. The
  4-tag cap was argued from "a label must never outweigh the payload it labels"
  (220 characters) but enforced only a count, and four long hyphenated tags —
  `slate-prioritization-in-flight` and friends, both real tags from the live
  palace — exceed that budget while satisfying the cap.
- BM25 backfill establishes coverage by drawer id, not by document count.
  `stats.doc_count >= drawer_count` was satisfied by a corpus carrying documents
  for drawers the palace no longer has, so `fully_indexed()` returned `true` and
  the startup sweep logged `incomplete=0` over a palace it had never indexed.
  `BackfillReport::fully_indexed()` is now `missing_after == Some(0)` — a
  verified, empty missing set — and no status can satisfy it on its own. A
  coverage probe that could not run reports `None` and logs at `error!`.
- The BM25 supervisor waits 5s after SIGTERM before escalating to SIGKILL,
  up from 2s. The daemon allows itself 2s for its shutdown snapshot flush and
  needs signal delivery, socket cleanup and exit on top, so an equal budget let
  the SIGKILL land inside the flush and lose the open write window.
- Corrected two doc-comment test pointers that named tests which did not exist,
  which failed `scripts/check_test_pointers.sh`. The restart path they pointed at
  now has a real test.
- `memory_forget` now deletes the drawer's BM25 document, so a forgotten drawer
  stops being findable on the lexical lane (#5053)
  - forget removed the drawer from redb and the vector store and never called
    `Bm25Client::delete`, so the drawer's full text stayed in the palace's BM25
    corpus — matching lexical queries, contributing to RRF fusion, and staying
    resident in the daemon's memory and its on-disk snapshot
  - the delete is awaited rather than queued behind the bounded index channel:
    a dropped index request is repaired by the backfill, but the backfill only
    adds, so nothing anywhere would re-attempt a dropped delete
  - when the lane is armed and its daemon cannot be reached, `memory_forget`
    now returns an error naming the drawer instead of reporting `deleted` —
    a caller must be able to tell "deleted everywhere" from "deleted where we
    could look". With the lane off (`TRUSTY_BM25_DAEMON` unset) nothing changes
  - the HTTP `DELETE /palaces/{id}/drawers/{drawer_id}` path deletes the same
    document, since the backfill indexes a drawer however it was written
- BM25 supervisor: a daemon that had stopped serving its socket could be handed
  back to callers instead of respawned. `ensure_running`'s liveness check
  trusted `try_wait()`, which reports whether a child has been reaped rather
  than whether it is serving, so a killed daemon read as alive for the window
  between closing its listener and becoming reapable. Liveness is now backed by
  the socket the caller is about to use, and eviction fires only when the kernel
  proves nothing is listening (ENOENT/ECONNREFUSED) so a busy daemon is never
  mistaken for a dead one. A daemon evicted this way is still running, so it is
  now given a SIGTERM and time to flush its acked writes before the replacement
  takes over its socket, rather than being SIGKILLed on the spot.
- `creator:workstream=` / `ws:` tags resolve against the configured worktree base, so retargeting it no longer silently drops workstream attribution from every memory written afterwards (#5204).
- `memory_forget` returns `status: "not_found"` for a drawer id that does not exist, instead of reporting `status: "deleted"` for a delete that never happened, and no longer emits a `DrawerDeleted` activity event for it. A cleanup loop could report N deletions having made zero (closes [#5231](https://github.com/bobmatnyc/trusty-tools/issues/5231))
  - `DELETE /api/v1/palaces/{id}/drawers/{drawer_id}` answers `404` for an unknown drawer id instead of `204 No Content`, matching the `delete_palace` behaviour established in #180. A malformed id is still a `400`
- 64 tests no longer depend on a mock embedder another test happened to seed
  ([#5378](https://github.com/bobmatnyc/trusty-tools/pull/5378); same defect
  class as [#4413](https://github.com/bobmatnyc/trusty-tools/issues/4413)).
  `retrieval::shared_embedder()` is a process-wide `OnceCell`, so under
  `cargo test` — one process per binary — whichever sibling seeded it first
  satisfied every other test for free. Under nextest's process-per-test
  isolation each test got a virgin cell, reached for the real ONNX model, and
  failed on the HuggingFace download (HTTP 429 in CI), which is what reddened
  CI run 31438217228 shard 1. Every test that embeds now calls
  `seed_shared_embedder_with_mock()` itself — from the shared fixture where one
  exists (`tools::tests::test_state`/`test_state_warming`,
  `web::tests::test_state`, `messaging::tests::fresh_palace`,
  `prompt_context::tests::spin_up_test_daemon_with_palace`,
  `mcp_stdio_tools`'s `Fixture::new`/`seed_palace`) and inline in the eight
  tests that build `AppState` directly. CI reported 17 failures, but that was
  the subset that lost the HuggingFace lottery on one run rather than the
  population; measuring with the embedder made deterministically unavailable
  found 64. With the embedder unavailable, `cargo nextest run -p trusty-memory`
  goes from 655 passed / 64 failed to 719/719, so the suite no longer needs a
  model download at all.
- `kg_query` no longer reports `graph_state: "graph_empty"` when the whole-graph triple count could not be read ([#5384](https://github.com/bobmatnyc/trusty-tools/issues/5384))
  - The count failed open to `0` in `trusty-common`, and #4775's classifier reads `0` as an empty graph — so a redb read failure produced the exact false claim #4775 exists to prevent. `kg_query` now returns the error.
  - `GET /api/v1/palaces/{id}/kg/count` answers 500 instead of `{"active": 0}`, and `kg_graph`'s `truncated` flag no longer computes against a `0` that would make every payload look complete.
  - The status, console-metrics, and palace-info roll-ups still degrade to `0` — they have no field for "unknown", per #4637 — but do it at a single named call site (`kg_triple_count_or_zero`) that logs the palace and the error. The chat prompt prints `unknown (read failed)` rather than a `0` the model would repeat.
- KG pattern extraction now takes the head noun of a noun phrase rather than the
  token nearest the marker, using part-of-speech membership from a vendored
  WordNet 3.1 projection. `match exhaustiveness is a hard requirement` yields
  `exhaustiveness --is-a--> requirement` instead of the adjective `hard`, and
  `the squash is an ancestor of origin/main` yields nothing instead of
  truncating a relation into the type `ancestor` — the residue #4678 could not
  reach (#5399).
- A phrase terminator hidden behind markdown emphasis no longer lets extraction
  run into the next sentence: `**MCP is a thin proxy.**` asserted
  `mcp --is-a--> sessions` because the raw token `proxy.**` ends in `*` and only
  its last character was checked.
- The KG noun-phrase walk no longer crosses a line break. Production hands the
  extractor whole multi-line drawer bodies (`memory_remember`, `kg-rebuild`), so
  a walk with no newline boundary took its head from the next sentence:
  `trusty-search is a daemon\ncargo builds it` asserted
  `trusty-search --is-a--> builds`. Because the KG keeps one active triple per
  `(subject, predicate)`, a rebuild rewrote a correct stored object with the
  wrong one (#5399).
- A participle no longer heads a noun phrase. `WordNetPos::mask` now retries a
  regular `-s` / `-es` / `-ies` / `-ing` / `-ed` inflection against its base
  form, so `containing` resolves to the verb `contain` and
  `Each skill is a directory containing:` yields `skill --is-a--> directory`
  instead of `containing`. Plurals keep their noun sense, so `parsers` is still
  a valid head (#5399).
- `inside` and `outside` join the closed-class preposition list; WordNet records
  both as nouns, so without it they passed the part-of-speech check and
  continued a phrase they actually close. This is what ends the phrase in
  `tree is a comment inside crates/…/tests.rs`, which yields `comment` (#5399).
- A plural of a word ending in `e` resolves to that word rather than to the stem
  left by chopping `es` off it. `-es` was tried unconditionally before `-s`, so
  `notes` answered the adverb `not` and `sites` the verb `sit`, both of which
  end a noun phrase — `notes is a drawer` and `sites is a directory` yielded
  nothing at all. The order now follows English spelling: `-es` first only when
  the stem ends in a sibilant, so `attaches` still answers `attach` and not the
  noun `attache` (#5399).
- `kg_triple_count_or_zero`'s doc comment cited `count_active_triples_surfaces_read_failure` as a backtick span, which `check_test_pointers.sh` only resolves within the citing file's own crate — the test lives in `trusty-common`, so the lint reported it dangling. Rephrased the citation to name the crate in prose per the lint's documented convention for cross-crate references; no behavior or test change ([PR #5506](https://github.com/bobmatnyc/trusty-tools/pull/5506))
- **`kg-rebuild`'s registry reads no longer fail open.** `purge_palaces` and
  `rebuild_palaces` both read the palace list through
  `PalaceRegistry::list_palaces(...).unwrap_or_default()`, so a failed read
  became zero palaces and each pass reported a clean, empty run over data it had
  never opened. A macOS TCC denial on the data dir reaches that arm —
  `read_dir` returns EPERM — so the exit-0 was reachable, not theoretical. Both
  now propagate the registry error with the path they could not read.

  What each one was costing differs, and the fix is worth the same weight for
  different reasons. `--purge-stale-subjects` is destructive: it printed a
  zero-count summary and exited 0 while the operator believed subjects had been
  deleted, and the next thing they would do is trust that the graph was cleaned.
  The plain back-fill only asserts, so nothing was destroyed — it just reported
  `0 drawers, 0 triples` about a rebuild that never opened a palace, and an
  operator watching for a triple count would see a real-looking zero.

  This completes the pattern #5401 started in `merge_palaces`; all three passes
  over the palace registry now fail the run rather than reporting an empty one.
- A standing rule written over HTTP or from chat now reaches the prompt context instead of being stored and ignored (closes [#5524](https://github.com/bobmatnyc/trusty-tools/issues/5524), closes [#4905](https://github.com/bobmatnyc/trusty-tools/issues/4905))
  - `POST /api/v1/palaces/{id}/kg` and the chat assistant's `kg_assert` tool both
    stored a hot-predicate triple and never rebuilt the prompt cache, so the fact
    stayed invisible to every later turn while both surfaces reported success.
    Which client a user happened to reach for silently decided whether their fact
    took effect
  - the cause was duplication, not two independent oversights: six surfaces each
    carried their own copy of the admission → assert → refresh sequence, and the
    refresh step drifted out of two of them. All six now route through one entry
    point, `kg_write::assert_triple`, so a new write surface gets the whole
    sequence by construction and a behaviour fix lands once
  - a failed prompt-cache rebuild is now reported as `KgWriteError::CacheRefresh`
    instead of being swallowed as a `warn!` on four separate paths. "Stored but
    invisible" is the exact defect this change removes, so it is no longer a
    condition a caller can mistake for success. Behaviour change: an HTTP assert
    whose rebuild fails answers 500 rather than 204 — the triple is in storage
    either way, and the arm is unreachable today (see below)
  - the Tier S admission gate (#4888) is unchanged in effect on every path, and
    the refusal text still names the occupying facts and `remove_prompt_fact`
  - known limitation, unchanged by this fix and now documented at the call site:
    `gather_hot_facts` logs and skips a palace it cannot read, then returns `Ok`.
    A transient read failure therefore truncates the rebuilt cache — and the
    Tier S occupancy count that gates admission — without reporting anything
- `kg-rebuild` no longer prints `[ok]` for a palace whose triple assertions all failed. `rebuild_one` hardcoded `error: None`, so every failed `kg.assert` lived only in a `tracing::warn!` line and the summary read the same whether all triples landed or none did — the state a running daemon produces, since a read-only snapshot open rejects every assert. Failures are now counted and the summary carries `N of M extracted triple(s) failed to assert; first: <subject> --<predicate>-->: <error>` (#5531).
- The HTTP surface no longer answers 404 when it cannot determine whether a palace exists. Both `open_handle` helpers — `web::error::open_handle` and `MemoryService::open_handle` — mapped every `PalaceRegistry::open_palace` failure to "palace not found", so a denied or transient read of `palace.json`, undecodable metadata, an open-queue timeout, or a redb write-lock conflict all told the client the palace does not exist. A genuine absence is still 404; anything else is now 500 and says the palace could not be loaded. This reaches every `/api/v1/palaces/{id}/kg*` route, the drawer CRUD and per-palace recall routes, `/api/v1/kg/gaps`, `/api/v1/kg/aliases`, and the three `/api/v1/messages` endpoints (#5549, ADR-0045).
- `PATCH /api/v1/palaces/{id}` no longer answers 404 when it cannot determine whether the palace exists. Both rename paths mapped every `PalaceStoreError` through `not_found`, so a denied or transient stat of `palace.json` told the client the palace does not exist — erasing, at the caller, the distinction `load_palace` draws. A genuine absence is still 404; anything else is now 500 and says it could not load the palace (#5549, ADR-0045).
- The startup migration `migrate_default_palace_name` no longer skips silently when it cannot stat `localLLM/palace.json`. Its `exists()` pre-check read a denial as "no default palace on this host" and no-op'd every boot without reaching the propagation below it; the pre-check is gone and only a genuine `NotFound` is a no-op (#5549).
- Stopped the doctor `checks` module doc from linking to the macOS-gated
  `check_launchd_plist`, which rustdoc cannot resolve on Linux. docs.rs builds
  on Linux once per release and never rebuilds.

### Performance

- **`GET /api/v1/status` and `GET /api/v1/palaces` no longer force-open every
  palace on disk (issue #4637).** Both handlers looped over the whole registry
  calling `PalaceRegistry::open_palace` — a synchronous, blocking per-palace
  load (usearch vector index, KG redb, full drawer table, recall-log redb) —
  inline on the async axum executor, with no `spawn_blocking`, no timeout and
  no pagination. Against the live daemon's 5,794 palaces and the 64-slot LRU
  (`DEFAULT_MAX_OPEN_PALACES`), ~98.9% of those were cold opens at ~0.9–1.1 s
  each: roughly 87–106 minutes of disk I/O per request. Measured before the
  fix, `/api/v1/status` did not respond within 90 s while `/health` returned in
  36 ms. Both routes now read counts through `PalaceRegistry::peek` — a
  cache-only, zero-I/O, non-promoting lookup — carrying the fix from issue
  #1924 (which fixed the same anti-pattern in the MCP `console_metrics`
  handler) across to the HTTP handler path, where it had never been applied.
  The same conversion lands on the chat-surface twins `list_palaces` and
  `get_status`, and the `PalaceRegistry::list_palaces` directory walk that
  feeds them now runs on the blocking pool.

- **Cross-palace recall and the dream cycle no longer park a tokio worker
  thread (issue #4637).** `recall_all` (`GET /api/v1/recall`), its chat and MCP
  twins, and `dream_run` (`POST /api/v1/dream/run`) genuinely need every palace
  open — a recall answered from cache-resident palaces only would silently omit
  ~98.9% of the corpus, and a dream cycle that skipped uncached palaces would
  silently stop maintaining them — so these are deliberately *not* converted to
  `peek()`. Their blocking open loops moved to `spawn_blocking` instead, which
  keeps the semantics intact while taking the multi-minute stall off the async
  executor. Three byte-identical copies of that loop collapsed into one shared
  `open_palaces_blocking` helper. These routes are still slow by nature; making
  them fast needs a cross-palace index or an explicit palace scope, not a
  cache-only read.

### Changed

- **`/api/v1/status` totals now cover cache-resident palaces only, and say so
  (issue #4637).** `total_drawers`, `total_vectors` and `total_kg_triples` are
  summed across the palaces resident in the open-handle cache rather than every
  palace on disk — that is what makes the endpoint answer at all at 5,794
  palaces. `palace_count` is unchanged and still reports the true on-disk
  total; a new `cached_palace_count` reports how many of those the three totals
  actually cover. The chat-surface `get_status` tool gained the same field.

- **`/api/v1/palaces` rows carry a `cached` flag (issue #4637).** When `cached`
  is `false` the row's `drawer_count` / `vector_count` / `kg_triple_count` /
  `wing_count` / `node_count` / `edge_count` / `community_count` are `0` because
  they are *unknown*, not because they are empty — the list route no longer
  opens a palace just to count it. Fetch `GET /api/v1/palaces/{id}` for live
  counts on a specific palace; the single-palace route still opens it and is
  unaffected. Both new fields are `#[serde(default)]`, so older clients that do
  not know them are unaffected.
- The `disk_bytes` health metric is recomputed every 60 s instead of every 10 s,
  matching `trusty-search`. Walking the data root six times less often cuts
  exposure to the concurrent-mutation race behind #4764 by the same factor, at
  no user-visible cost for an at-a-glance footprint figure (#4764)
- `LAUNCHD_LABEL` is read from `trusty_common::launchd_labels::MEMORY` rather
  than restated. The value is unchanged; a correct-but-duplicated literal is the
  state trusty-search's label was in before it drifted (#4868)
- the `list_drawers_creates_desc_paginates` fixture builds its drawers with `Drawer::new` plus field assignment instead of a struct literal (refs [#4884](https://github.com/bobmatnyc/trusty-tools/issues/4884)). The literal named all twelve `Drawer` fields while the test only cares about `importance` and `created_at`, so every field added to `Drawer` in trusty-common broke this crate's build for no behavioural reason — `fact_key` was the third such break. No production code or behaviour changed.
- `Bm25Supervisor` is now a thin face over `trusty-common`'s
  `uds::supervisor::UdsServiceSupervisor` (#5089). Its public API is unchanged —
  same constructors, same `ensure_running(palace, data_dir)`, same counters —
  and every behaviour it had is preserved by the shared implementation. What
  stays here is what is genuinely BM25's: the `TRUSTY_BM25_*` knobs, the socket
  path convention, the daemon's argv, and its two timing numbers. Those two are
  now passed in as a `ServiceTimeouts` value rather than being module constants:
  the 3 s spawn budget is justified by BM25 having no model to load, and the 5 s
  SIGTERM patience by the daemon's own 2 s `SHUTDOWN_FLUSH_TIMEOUT`. The
  compile-time guard on that relationship survives as the `BM25_TIMEOUTS` const
  item — `ServiceTimeouts::new` is a `const fn` that asserts it, so lowering the
  patience below the daemon's flush budget still fails the build
- The daemon binary is now located lazily, inside the spawn-spec closure, so the
  external-mode, already-running and socket-adoption paths no longer require
  `trusty-bm25-daemon` to be installed at all
- Unit coverage for the shared machinery — the LRU cap, the RSS ceiling, the
  three-state socket probe, the eviction bookkeeping — moved to
  `trusty-common`'s `uds/supervisor/tests.rs` with the code it covers. Every
  assertion has a counterpart there; nothing was dropped
- The MCP tool section of `README.md` is now generated from
  `tool_definitions()` by `tests/generated_docs.rs`. It replaces five
  hand-maintained category tables that between them listed 20 of the 45 tools,
  with a complete roster and a derived count. Regenerate with
  `UPDATE_DOCS=1 cargo test -p trusty-memory --test generated_docs` (#5205)
- `tool_definitions_lists_all_tools` no longer asserts a hardcoded tool count.
  The count is derived from the same function the README renders from, so the
  test now asserts its hardcoded roster and the served set are exactly equal in
  both directions instead (#5205)
- The `serve --stdio` bridge now starts the HTTP daemon when it is not running
  instead of hard-erroring with "run `trusty-memory start`". The start is
  single-flight: it takes an exclusive `flock` covering probe, spawn, and
  readiness wait, so N concurrent bridges produce exactly one daemon (#1152).
  `trusty-memory start` now waits for the daemon to answer `/health` before
  returning, which is what keeps that exclusion honest.
- BM25 lexical recall runs in-process. The `trusty-bm25-daemon` per-palace subprocess, its bundled `[[bin]]` shim, and `Bm25Supervisor` are gone; `bm25_lane::Bm25Lane` owns an LRU-bounded map of per-palace `bm25_index::PalaceBm25Index` values instead, the same way trusty-search has always run this index. `cargo install trusty-memory` produces one fewer binary. Existing snapshots are read in place — the path (`<data_root>/<palace>/bm25/bm25_index.json`) and the JSON format are unchanged, so no migration step is needed and a downgrade still reads what this writes. The gate keeps its name, `TRUSTY_BM25_DAEMON=1`, so an operator who set it does not silently lose the lane. Two env knobs were renamed with the thing they bound: `TRUSTY_BM25_MAX_DAEMONS` became `TRUSTY_BM25_MAX_PALACES` (resident indexes, default 3) and `TRUSTY_BM25_RSS_LIMIT_MB` became `TRUSTY_BM25_TEXT_BUDGET_MB` (retained corpus text, default 512). `TRUSTY_BM25_EXTERNAL` is gone — there is no external process to defer to. What this costs: a runaway BM25 index can no longer be SIGKILLed independently of the recall path. Closes #5329.
- `AppState`'s `bm25_client` and `bm25_supervisor` fields are replaced by a single `bm25: Option<Arc<Bm25Lane>>`, and `with_bm25_client_from_env` is now `with_bm25_lane_from_env`. `BackfillStatus::DaemonUnavailable` is now `IndexUnavailable` — same meaning to a caller, different cause. `tools::Bm25IndexRequest` loses its `data_dir` field; the lane derives the path.

### Documentation

- `kg_triple_count_or_zero`'s `Test:` pointer now names its cross-crate coverage in prose ([#5489](https://github.com/bobmatnyc/trusty-tools/pull/5489))
  - The citation of `count_active_triples_surfaces_read_failure` sat in the leading backtick run, where `scripts/check_test_pointers.sh` resolves names only against the citing crate. The test is real and lives in `trusty-common`, so the pointer lint read it as dangling and went red on main.
- Repaired every broken rustdoc intra-doc link in this crate and added
  `#![deny(rustdoc::broken_intra_doc_links)]` to its crate root(s), so a new
  one fails the build instead of shipping as dead text on docs.rs (#5744).
- **Module docs render once instead of twice.** 14 modules carried both an outer `///` on their `mod x;` declaration and their own inner `//!`; rustdoc concatenates the two, so each module page showed two summary lines and two Why/What/Test triples. The outer is gone and the inner `//!` is now the single module doc, per the `//!` convention in `documentation-style` and DOC-38 §3.1 ([#5754](https://github.com/bobmatnyc/trusty-tools/pull/5754))
  - six modules had the outer merged forward rather than deleted, because it held a fact the inner did not: `dream_scheduler` (the `make_shutdown_watch` / `spawn_shutdown_bridge` exports), `idle_evict` (wired in `spawn_startup_tasks`), `events` and `http_server` (issue #1195, and the crate-root re-export that keeps `trusty_memory::DaemonEvent` paths working), `foreground` (launchd needs loud failure on port collision, not silent port-walking), and `wordnet_pos` (the `NOUN`/`VERB`/`ADJ`/`ADV` bitmask constants)
  - `palace_id_derive`'s outer doc was stale — it still described the pure derivation core that moved to `trusty-common` in #1605 — so deleting it removed wrong information rather than a duplicate

## [0.22.0] — 2026-07-27

MINOR, not the patch 0.21.3 this was originally staged as (#4177). This crate
publicly re-exports `trusty-common` items — `src/palace_id_derive.rs:19`:

```rust
pub use trusty_common::palace_id::{
    derive_palace_id, owner_repo_from_git_remote, palace_override_from_env,
    parent_dir_slug, PALACE_OVERRIDE_ENV,
};
```

The module is declared `pub mod palace_id_derive;` at `lib.rs:140` with no
`cfg` gate and no feature guard, so the whole shim is unconditional public API.
Raising the `trusty-common` requirement from `^0.26.2` to `^0.27` changes the
identity of publicly re-exported items, which at patch level would let `^0.21.2`
re-resolve already-published consumers onto the new identity — the same shape
that forced the trusty-analyze 0.7.3 yank. `^0.21` excludes 0.22.0, so
published consumers keep resolving to 0.21.2 and stay installable.

Consumer pin updated in the same change: `trusty-agents` required
`trusty-memory = "0.21.1"`, i.e. `^0.21.1` = `>=0.21.1, <0.22.0`, which 0.22.0
does **not** satisfy — left alone it would have traded one red for another. It
is now `"0.22"`. `trusty-agents` is unpublished (0.38.6), so this is a
requirement edit only and its own version is untouched.

### Changed

- `trusty-common` requirement raised to `^0.27` (was `^0.26.2`): 0.27.0 makes
  `ChatEvent` `#[non_exhaustive]`, which a `^0.26` requirement cannot express.
  Because the re-exports above are public, this requirement change is itself
  the reason for the MINOR level.

### Fixed

- **Post-publish source drift — the SSE chat handler did not compile against
  the `ChatEvent::Usage` variant.** `src/chat/handler.rs` gained its
  `ChatEvent::Usage(_)` arm in #4112, *after* 0.21.2 was published, so the
  published 0.21.2 artifact cannot build against any `trusty-common` carrying
  that variant. This release ships the arm. The match also gained a wildcard
  arm now that `ChatEvent` is `#[non_exhaustive]`, so the next variant
  addition is no longer breaking here.

---

## [0.21.2] — 2026-07-26

### Fixed

- slim build (`--no-default-features`) now compiles: `tools::dream_ops` reached
  the user-config loader through the `axum-server`-gated `crate::web::` re-export,
  breaking any dependent that opts out of `axum-server` (e.g. `trusty-agents`,
  which uses `default-features = false`). Now routes through the axum-free
  `crate::service::load_user_config` like `chat_provider()` already does
  (closes #2049).
- decouple recall/remember from embedder warm-up (closes #1970) ([#1972](https://github.com/bobmatnyc/trusty-tools/pull/1972)) ([`bb322d4`](https://github.com/bobmatnyc/trusty-tools/commit/bb322d4678f8e167691688e77190b44d9c08627a))
- palace-level alias resolution for claude-mpm parity (owner-repo -> bare palace) ([#1945](https://github.com/bobmatnyc/trusty-tools/pull/1945)) ([`af7f904`](https://github.com/bobmatnyc/trusty-tools/commit/af7f90499402971ac65aed5b104cde251e182599))
- stop console_metrics force-opening every palace on poll (closes #1924) ([#1926](https://github.com/bobmatnyc/trusty-tools/pull/1926)) ([`74e9e54`](https://github.com/bobmatnyc/trusty-tools/commit/74e9e54243efc6de3778d7c43d938add2ab7b676))

---

## [0.21.1] — 2026-07-24

### Fixed

- **`trusty-memory service install` wrote the LaunchAgent plist but never
  loaded (bootstrapped) it** (#3832, demo-critical): every sibling daemon's
  `service install` (`trusty-search`/`trusty-analyze`/`trusty-review`) both
  writes AND loads the agent in one step, and `trusty-installer`'s
  post-install bootstrap step depends on that uniform contract — it shells
  out to `<binary> service install` for every launchd-managed member and
  treats a clean exit as "installed and bootstrapped". trusty-memory alone
  split "install" (write-only) from "start" (write+load), so a fresh-machine
  `tctl install` reported success while `~/Library/LaunchAgents/com.trusty.memory.plist`
  sat on disk unbootstrapped and absent from `launchctl list` — and the
  installer's later `launchctl kickstart -k` recovery retry then failed
  outright (kickstart cannot force-start a label that was never bootstrapped),
  surfacing as a bare, undiagnosed `down` with no `(kickstarted)` qualifier.
  `service install` now calls `LaunchdConfig::bootstrap()` after writing the
  plist, exactly like its siblings; a bootstrap failure now propagates as an
  `Err` (never swallowed) instead of being silently skipped. `service start`
  is kept as an idempotent alias of `service install` for backward
  compatibility with existing scripts/docs. Verified manually (`cargo run -p
  trusty-memory -- service install` + `launchctl list`); there is no trait
  seam in `trusty_common::launchd::LaunchdConfig` yet for unit-testing
  install-then-bootstrap sequencing in isolation — tracked as a follow-up in
  `trusty-installer`'s CHANGELOG. `trusty-installer` 0.4.8 adds an
  independent installer-side defensive fallback (verifies `launchctl list`
  itself and force-bootstraps if needed) so this fix is not the only thing
  standing between a demo and #3832 recurring.
- **`serve --stdio --palace <default>` never reached real MCP tool calls**: `inject_default_palace` (`commands::serve_stdio_bridge`) only wrote the default into top-level `params.palace`, but a real MCP client (Claude Code) sends the standard `tools/call` envelope (`method: "tools/call"`, `params: {name, arguments}`) and tool handlers read `arguments.palace` — so every real `tools/call` request reached the handler with no palace at all, surfacing as `-32603: memory_recall: missing 'palace' (no --palace default configured)` even with `--palace` supplied on the CLI. `inject_default_palace` now mirrors the sibling `inject_caller_context`'s dispatch-shape branching: it injects into `params.arguments` for `tools/call` requests, and keeps the pre-existing top-level `params.palace` injection for legacy direct method-per-tool requests. Caller-supplied palace values are never clobbered either way.

## [0.21.0] — 2026-07-23

Folds in the never-published 0.20.0 (see below — version bumped in source but
no tag/crates.io release was ever cut for it) plus the new DOC-53 workstream
attribution work.

### Added

- **Workstream-attributed drawers** (DOC-53, part of the workstream claim-drawer coordination convention): `crates/trusty-memory/src/attribution.rs`'s `creator:*` namespace gains `creator:workstream=<name>`, plus a bare `ws:<name>` tag for ergonomic `memory_list`/`memory_recall` filtering — both rendered by `CreatorInfo::into_tags()` alongside the existing four attribution tags, and both omitted cleanly (no placeholder) when the workstream name isn't resolvable. New `X-Trusty-Client-Workstream` HTTP header and MCP `args["workstream"]`/`args["cwd"]` fields (mirroring the existing `args["cwd"]` precedent on `palace_create`) let a caller self-report its identity; the MCP stdio bridge (`commands::serve_stdio_bridge`) auto-injects its own resolved identity into every forwarded request, mirroring the existing `--palace` default-injection mechanism.

### Fixed

- **Daemon-vs-caller mis-attribution in DOC-53's workstream stamping** (code-critic BLOCK round, same day as the feature landed): the initial cut resolved workstream identity via `CreatorInfo::new_self`, which reads `std::env::current_dir()`/`TM_WORKSTREAM_NAME` from the *daemon process itself* — since `trusty-memory` serves every concurrently-attached MCP/HTTP session from ONE shared process, every caller's writes were stamped with the SAME (daemon's own) identity, a worse failure mode than no attribution (a plausible-looking-but-wrong tag). `tools::helpers::attach_mcp_attribution` and the HTTP path (`web::rpc::creator_info_from_http`) now use a new `CreatorInfo::new_for_caller` constructor that trusts ONLY per-request caller-supplied `cwd`/`workstream` (from MCP `args` or the new `X-Trusty-Client-Workstream`/`X-Trusty-Client-Cwd` HTTP headers) and never falls back to the daemon's own env/cwd; `CreatorInfo::merge_into_deduped` prevents a hand-written claim drawer's own `ws:<name>` tag (DOC-53 §3.1) from being duplicated by the auto-stamp. Regression-tested end-to-end over the real `/rpc` HTTP surface with two simulated concurrent callers (`mcp_writes_carry_distinct_ws_tags_per_caller_over_rpc`).

## [0.19.2] — 2026-07-09

### Changed

- Add crates.io package metadata (keywords/categories/homepage/readme).

## [0.20.0] — 2026-07-21

### Changed

- **UI tokens now CI-enforced against the canonical Foundry source** (refs [#3486](https://github.com/bobmatnyc/trusty-tools/issues/3486)): flipped from the `scripts/check_token_drift.mjs` allowlist to ENFORCED. The `token-drift` CI job now compares `ui/src/lib/styles/tokens.css`'s plain-CSS `--trusty-*: #hex` values directly to `docs/design/UI/design-system/tokens.css` on every push/PR (light `:root`, dark `[data-theme='dark']`), so a hand-edit that drifts this crate's palette from canonical fails the build.
- **Migrated the admin UI to Foundry v2 design tokens** ([#3487](https://github.com/bobmatnyc/trusty-tools/issues/3487)):
  `ui/src/lib/styles/tokens.css` now sources its palette, fonts, radii, and
  shadows from the canonical `docs/design/UI/design-system/tokens.css`
  (rust-on-paper light theme) and ships a full `[data-theme='dark']` block
  ("Night Shift") — this UI previously had no dark theme at all. Existing
  `--trusty-*` custom-property names are unchanged; several components that
  referenced tokens the old palette never actually defined
  (`--trusty-bg-subtle`, `--trusty-border-light`, `--trusty-font-mono`, a bare
  `--trusty-text`) now resolve to real values instead of silently falling
  through to their inline fallback. Dark-mode activation follows OS
  `prefers-color-scheme` via a new `lib/theme-bootstrap.js`, wired from
  `main.js` before the shell mounts.

### Security

- **Router-wide same-origin (CSRF) write guard** ([#3304](https://github.com/bobmatnyc/trusty-tools/issues/3304)):
  destructive write routes — `DELETE /api/v1/palaces/{id}` (palace deletion),
  `DELETE …/drawers/{drawer_id}` (drawer deletion), `POST /api/v1/admin/stop`,
  `POST /rpc` (the full JSON-RPC tool surface), `POST /api/v1/dream/run`, KG
  asserts/deletes — are now guarded against cross-origin browser requests via
  the shared `trusty_common::server::with_guarded_middleware`. Method-gated (GET
  reads and `/sse` unaffected) and fail-open on a missing `Origin` (the console
  proxy, the `serve --stdio` bridge, and `curl` keep working).

### Fixed

- **`open_activity_log_with_fallback_returns_discard_when_unwritable` no longer mutates the process-global `TMPDIR` env var (issue #3434).** The test used to point `TMPDIR` at an unwritable directory for its duration to force the tempdir-fallback path — but `cargo test` runs every test in this crate's lib binary as threads of ONE process, so any concurrently-running test that called `tempfile::tempdir()` (which respects `$TMPDIR`) during that window failed with `PermissionDenied` for a reason entirely unrelated to its own code. `open_activity_log_with_fallback` now delegates to a new `open_activity_log_with_fallback_in(data_root, fallback_root)` that takes the fallback root as an explicit parameter; the test calls it directly with the unwritable dir, so no env var is touched and no other test can be corrupted by it.
- idle-to-disk palace eviction + unpin dream scheduler + configurable max-open ([#2276](https://github.com/bobmatnyc/trusty-tools/pull/2276)) ([`0e8e504`](https://github.com/bobmatnyc/trusty-tools/commit/0e8e50440cea09a8f5eedf2c7bba9613f96cd8a8))

### Changed

- release trusty-common 0.22.2 + trusty-mpm 0.19.1 ([#2241](https://github.com/bobmatnyc/trusty-tools/pull/2241)) ([`f7ab5f4`](https://github.com/bobmatnyc/trusty-tools/commit/f7ab5f43c8a5cc41ed4d821e2a53800974e74207))

---

## [0.17.0] — 2026-06-25

### Added

- `task_add` MCP tool — creates a `DrawerType::Task` drawer that is never evicted or
  consolidated by the dream cycle (`is_protected() = true`); bypasses content filters
  via `force=true` (spec-001 issue #1722)
- `task_list` MCP tool — returns all Task drawers in a palace; open tasks only by
  default, `include_completed=true` includes tasks with a `completed_at` timestamp
  (spec-001 issue #1722)
- `task_complete` MCP tool — sets `completed_at` on a Task drawer and persists via
  `kg.upsert_drawer`; errors if drawer does not exist or is not a Task drawer
  (spec-001 issue #1722)
- `palace_create` `force=true` flag — bypasses project-slug gate for arbitrary-slug
  palace creation (e.g. per-app/per-tenant chat session stores); slug format validation
  (`[a-z0-9][a-z0-9-]{0,62}`) still runs unconditionally (closes #1719)
- `chat_turn_append` MCP tool — appends a prompt+response pair as two messages (user
  then assistant) to an existing chat session in one call (closes #1720)
- `chat_session_recall` MCP tool — alias for `chat_session_get`; returns ordered turn
  history for a session (closes #1720)
- `chat_session_delete` MCP tool — removes a chat session by ID; idempotent for unknown
  IDs (closes #1720)
- `palace_dream` MCP tool — on-demand, room-filtered LLM compaction; gracefully returns
  a no-op result when `OPENROUTER_API_KEY` is absent (closes #1721)
- chat session manager MVP — force palaces, chat-session MCP tools, room-scoped consolidation, Task drawers (closes #1700, #1701, #1702, #1703) ([#1710](https://github.com/bobmatnyc/trusty-tools/pull/1710)) ([`dcb31f7`](https://github.com/bobmatnyc/trusty-tools/commit/dcb31f7e6743dda227e79cb8d8a7116440868d10))
- pin trusty-memory palace slug in managed-session MCP injection (closes #1605) ([#1652](https://github.com/bobmatnyc/trusty-tools/pull/1652)) ([`d15c96d`](https://github.com/bobmatnyc/trusty-tools/commit/d15c96dc846e805f2ddf6549d157d2719afd4e9a))

### Fixed

- serialize env-mutating cwd_palace_slug_at tests to stop CI flake ([#1624](https://github.com/bobmatnyc/trusty-tools/pull/1624)) ([`3660bcd`](https://github.com/bobmatnyc/trusty-tools/commit/3660bcd20ca0ff4b726fffce80b846eaa08f2afc))

### Documentation

- correct stale SQLite references to redb in comments and README ([#1704](https://github.com/bobmatnyc/trusty-tools/pull/1704)) ([`63645b3`](https://github.com/bobmatnyc/trusty-tools/commit/63645b3d3028940299dd6f9a4b09310ac5ee5f00))
# Changelog — trusty-memory

## [0.15.5] — 2026-06-16

### Changed (closes part of #1318)

- **De-bundled `trusty-console`.** Removed the bundled `trusty-console`
  `[[bin]]` shim and dependency. `cargo install trusty-memory` now produces
  `trusty-memory` and `trusty-bm25-daemon` only. The console is its own
  single-owner crate — install it with `cargo install trusty-console`. This
  resolves the cargo binary-ownership collision that forced `--force` on
  install / self-`upgrade` (#1262). `trusty-bm25-daemon` is still bundled here
  (single-owner: memory is its sole producer).

## [0.15.2] — 2026-06-09

### Fixed

- **Lock TOCTOU hardening (#797)** — palace and store operations now acquire
  the advisory lock before any stat/open sequence, eliminating the window in
  which a concurrent writer could observe a partially-written file between the
  existence check and the open.

- **`libc::kill` replaces unsafe `set_var` in tests (#797)** — test helpers
  that previously used `std::env::set_var` (unsound in multi-threaded tests)
  now signal the daemon via `libc::kill`, making the test suite safe to run
  with `--test-threads > 1`. Test isolation improved.

- **Module documentation corrected (#797)** — doc comments that referenced
  internal implementation details now reflect the current architecture.

---

## [0.15.1] — 2026-06-05

### Fixed

- Minor stability fixes after the redb 4.x migration; no user-visible API changes.

---

## [0.15.0] — 2026-06-03

### Added

- **redb 4.x + graceful recovery for activity/store** (#702) — all embedded redb
  stores upgraded to redb 4.x. Existing redb 2.x activity and memory stores are
  detected as incompatible, backed up to `*.v2-incompatible`, and recreated on
  first start.

- **Dashboard auto-start** (#687) — the web UI dashboard auto-starts on first
  daemon launch without requiring a manual invocation.

- **add_alias/discover_aliases optional palace param** (#664) — the
  `add_alias` and `discover_aliases` MCP tools now accept an optional `palace`
  parameter to scope alias operations to a specific palace.

- Bundled `trusty-bm25-daemon` as a second binary target. One
  `cargo install trusty-memory` now produces three binaries:
  `trusty-memory`, `trusty-memory-mcp-bridge`, and `trusty-bm25-daemon`.
  Users who set `TRUSTY_BM25_DAEMON=1` no longer need a separate
  `cargo install trusty-bm25-daemon` step.

- `locate_bm25_daemon_binary()` in `trusty-common::bm25_client` (behind
  the `bm25-client` feature flag). Discovery order: `TRUSTY_BM25_DAEMON_BIN`
  env var, sibling of `current_exe()` (bundled-install path), then PATH.
  The `current_exe().parent()` fallback ensures the bundled-install case
  works without `~/.cargo/bin` on PATH globally.

> **OPERATOR NOTE:** Existing redb stores are backed up to `*.v2-incompatible`
> and recreated empty on first start after upgrade.
