# DOC-96 — trusty-search name-only entries for online-only files

**Status:** Draft
**Subsystem:** trusty-search (walker, reindex hydrate and prune, search result schema, CLI, HTTP, MCP)
**Owner:** owner
**Last-updated:** 2026-12-12
**Spec ID:** `SPEC-NAMEONLY-01~draft` … `SPEC-NAMEONLY-08~draft` (DOC-96)
**Builds on:** [DOC-38](./spec-linked-documentation.md#SPEC-SLD-01~draft) (spec grammar). The opt-in download mode of [#13170](https://github.com/bobmatnyc/trusty-tools/issues/13170).
**Cross-ref:** tracked under [#13428](https://github.com/bobmatnyc/trusty-tools/issues/13428). Build starts after 2.0.0 ships.

"MUST" and "MUST NOT" mark testable requirements. Interface names in section 6 are proposals. Source line numbers are on `main` at 50a3057dac and will drift.

## 1. Problem and goal {#SPEC-NAMEONLY-01~draft}

**ID:** SPEC-NAMEONLY-01~draft

A cloud provider (Google Drive, iCloud) can evict a file's content and leave a dataless stub on disk. The walker skips such a file without reading it (`stat_admission`, `crates/trusty-search/src/service/walker.rs:648-656`) and lists it in `WalkResult.cloud_only` (`walker.rs:830-832`). [#13170](https://github.com/bobmatnyc/trusty-tools/issues/13170) added an opt-in download: `--download-cloud-docs=<bytes>` stores a per-index budget in the allowlist (`allowlist/mod.rs:218`), and the hydrate phase downloads files within that budget, above a disk floor and under a 5-minute per-file stall deadline (`service/reindex/hydrate.rs:33-37`). Every file it does not download only increments `skipped_cloud_only_total` (`service/server/status.rs:521`). Those files are invisible to search.

Goal: every online-only file the walk skips is findable by path and name, is marked as online-only in every result surface, and can be downloaded on demand within the same safety limits.

## 2. Scope {#SPEC-NAMEONLY-02~draft}

**ID:** SPEC-NAMEONLY-02~draft

In scope:

1. A name-only index entry for each online-only file the walk skips.
2. An online-only marker on results: CLI, JSON/HTTP and the MCP result schema.
3. An on-demand download command for one file by path, or for the online-only files among one query's results.
4. The lifecycle of an entry across hydrate, eviction and reindex, and the resume-record key.
5. The prune WARN fix.

## 3. Name-only entries {#SPEC-NAMEONLY-03~draft}

**ID:** SPEC-NAMEONLY-03~draft

A name-only entry is one chunk for one file. Its text is the root-relative path and the file name split into words. It holds no file content and carries `chunk_type = NameOnly`.

- The walker MUST report a dataless file that passes the extension and filter checks as a name-only candidate, whatever the reason it is not downloaded: download mode off, root not opted in, budget spent, disk floor, or over the size cap. A file the filters exclude gets no entry.
- Indexing a name-only entry MUST NOT open, read or stat-with-materialise the file. The file state stays dataless. The walker already decides from one `stat`.
- Name-only chunks are lexical only (BM25 and exact-match lanes). They get no vector. A semantic query finds a file by name only through the lexical lane of hybrid search.
- Name-only entries add no bytes to the index byte ceiling. They count in a new `name_only_total` status field next to `skipped_cloud_only_total`.

## 4. Result marker {#SPEC-NAMEONLY-04~draft}

**ID:** SPEC-NAMEONLY-04~draft

Each result that comes from an online-only file carries two fields. The names are a proposal.

| Field | Meaning |
|---|---|
| `online_only` | `true` when the file is dataless on disk at the last walk. |
| `content_indexed` | `true` when content chunks exist. `false` for a name-only entry. |

- The field lives on the shared result struct beside `match_reason` (`crates/trusty-search/src/core/indexer/types.rs:43`), so HTTP JSON and MCP inherit it. Both fields default to `false` and are omitted from JSON when `false`, so existing clients see no change.
- CLI text output prints `[online-only, content not indexed]` after the path for a name-only entry, and `[online-only]` for an evicted file whose content is still indexed.
- The MCP result schema in the tool descriptions documents both fields. This is a rung 6 surface change.

## 5. Lifecycle {#SPEC-NAMEONLY-05~draft}

**ID:** SPEC-NAMEONLY-05~draft

**Name-only to full.** The entry becomes full when content is indexed: the file turns local (the user downloaded it, or the opt-in hydrate fetched it) or the on-demand command downloaded it. The walk then admits the file; its name-only chunk is replaced by the content chunks in the same write.

**Full to name-only on eviction: keep the content chunks (decided).** An evicted file keeps its chunks and only gains `online_only = true`. Reasons:

- The #13170 prune guard already keeps the chunks of an evicted file, and the live check confirmed that (416 chunks kept).
- Eviction is the provider's cache decision. It does not change the content, so dropping the chunks destroys searchable data for no gain.
- A downgrade would force a later re-download that spends the budget twice.
- Drive eviction keeps mtime. The (mtime, size) stamp still equals the indexed content, so the chunks are not stale.

If an evicted file's stamp differs from the record, the provider synced a newer version the index never read. The chunks are stale and cannot be refreshed without a download. The entry then downgrades to name-only: the content chunks are removed and a name-only chunk is written. The opt-in hydrate may download it again within budget, as today (`select`, `service/reindex/hydrate_root.rs:227-263`).

**Reindex.** A reindex MUST NOT download a name-only file and MUST NOT drop its entry while the file stays online-only. The opt-in hydrate remains the only automatic download. It runs from `walk_bound.rs:147` and is unchanged. A name-only entry leaves the index only when the file is deleted from disk, or newly excluded by the index filters.

**Resume-record key.** `cloud_hydrate.json` keeps its key, the corpus-relative path, and its value `(mtime, size)` (`hydrate_root.rs:30-48`). Because eviction keeps mtime, the key needs no new component. The record gains one field per file, `state`: `full` or `name_only`. `update_record` (`hydrate_root.rs:288`) writes a stamp for every online-only file, not only for files already on record, so a name-only file's change is detected. A record written before this change has no `state`; it reads as `full`.

**Prune.** The walk lists an evicted file in `cloud_only`, not in `files`, so the prune set-difference sees it as deleted and the guard at `service/reindex/prune.rs:222-231` keeps it with the WARN "likely a path-normalisation mismatch". Prune MUST treat every path in `walk.cloud_only` as present. The guard keeps its stat check for the real mismatch case. When the guard keeps a file because it is dataless, it MUST log at `debug`, not `warn`, with the reason `online-only; chunks kept`. The WARN text is kept only for a file that exists, is not dataless and is still unexplained.

## 6. On-demand download {#SPEC-NAMEONLY-06~draft}

**ID:** SPEC-NAMEONLY-06~draft

Proposed interfaces. All three call one service function that builds a candidate list and runs `hydrate_until` (`hydrate.rs:199`), the same engine as the opt-in hydrate.

- CLI: `trusty-search fetch <path> [-i <index>]` for one file, and `trusty-search fetch --query "<q>" [--top-k <n>] [-i <index>]` for the online-only files among the query's top results. `--dry-run` prints the files and byte total and downloads nothing.
- HTTP: `POST /indexes/{id}/fetch` with body `{"path": "..."}` or `{"query": "...", "top_k": 10}`. The reply lists `downloaded`, `skipped` (with a reason each), `bytes`, and `budget_remaining`.
- MCP: tool `fetch_online_only` with the same two argument shapes and the same reply.

Rules:

- The command uses the index's `download_cloud_docs` budget as the total ceiling. Bytes already indexed from downloads count against it. An index with no budget refuses with a message that names the opt-in command. The command takes no byte override.
- It applies the disk floor (`DISK_FLOOR_BYTES`), the 5-minute per-file stall deadline and the phase deadline, unchanged.
- It downloads only files under the index root that the walker would admit. A path outside the root, or a file the filters exclude, is refused.
- After the download it indexes the file (name-only to full) before it replies, so content search hits it at once.
- A query form downloads in rank order and stops at the budget. The reply reports the rest as `over_budget`.
- A reindex running on the same index holds the reindex permit. The command waits for it or returns `busy`, as `embed_missing` does.

## 7. Non-goals and open questions {#SPEC-NAMEONLY-07~draft}

**ID:** SPEC-NAMEONLY-07~draft

Non-goals:

- Automatic download of name-only files during search or reindex.
- Evicting local files, or any call to the provider API.
- Reading content, metadata or thumbnails from a dataless file.
- Linux or Windows cloud-file states. The dataless flag is macOS (`core/cloud_file.rs:86`). Other hosts see no online-only files and no change.
- Raising the byte ceiling. The softer-ceiling idea stays in [#13170](https://github.com/bobmatnyc/trusty-tools/issues/13170).

Open questions:

1. Should name-only chunks get a vector, so a semantic query matches a file name? The proposal says no, to keep the cost near zero.
2. Is a cap on `name_only_total` per index needed? A large Drive can hold hundreds of thousands of stubs.
3. Should an index with no budget still allow one explicit named download, with a one-shot byte argument?
4. Does `[online-only]` for an evicted file with indexed content need its own marker word, so a user can tell it from the name-only case at a glance?

## 8. Test plan {#SPEC-NAMEONLY-08~draft}

**ID:** SPEC-NAMEONLY-08~draft

Rung 6: the Rust tests below, then one binary smoke run on a real online-only file under `~/Library/CloudStorage/<provider>/...`. Test names are proposals. Each row maps to one acceptance criterion of #13428.

| # | Acceptance criterion | Rust tests | Binary smoke run |
|---|---|---|---|
| 1 | An online-only file appears in search by path/name with no download, and stays dataless. | `name_only_entry_found_by_path_and_name`; `name_only_index_leaves_file_dataless` (asserts `is_dataless` before and after, and no fetch call through the test hook). | Evict a file, index, search by name: the file is a hit. `ls -lO` still shows `dataless`. |
| 2 | The result carries the marker in CLI output and in the JSON and MCP field. | `result_json_carries_online_only_fields`; `cli_prints_online_only_marker`; `mcp_result_schema_documents_online_only`; `old_client_json_unchanged_when_local`. | CLI output shows `[online-only, content not indexed]`; `--json` shows `online_only: true, content_indexed: false`. |
| 3 | The on-demand command downloads and indexes one file, or the online-only files of one query, within the budget and disk floor; content search then hits it. | `fetch_one_path_indexes_content`; `fetch_query_downloads_online_only_results_only`; `fetch_stops_at_budget`; `fetch_refuses_below_disk_floor`; `fetch_stall_released_at_deadline`; `fetch_refuses_index_without_budget`. | `fetch <path>` on the evicted file: it downloads, a content query hits it, the file shows local. A second file over budget reports `over_budget`. |
| 4 | A reindex neither downloads name-only entries nor drops them while the file stays online-only. | `reindex_keeps_name_only_entry_and_downloads_nothing`; `evicted_full_entry_keeps_chunks_and_logs_no_warn` (the prune WARN fix); `evicted_file_with_changed_stamp_downgrades_to_name_only`; `old_record_without_state_reads_as_full`. | Reindex the same index with the file still evicted: the daemon log has no `hydrate[` line and no path-normalisation WARN, and `name_only_total` is unchanged. |

Each negative test MUST be shown to fail first: remove the guard it covers and confirm the test turns red.

## Spec References

- [`SPEC-SLD-01~draft`](./spec-linked-documentation.md#SPEC-SLD-01~draft) — the grammar this spec follows.
