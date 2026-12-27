# trusty-search (ts) daemon memory attribution, 2026-12-21

Scope: live `trusty-search` daemon only, on an Apple Silicon Mac. Read-only. No builds, no sandbox started, no signals.

## Conclusion

- Live daemon: `trusty-search start --foreground --no-auto-discover`, run by launchd (`com.trusty.search`), up since 2026-12-20 14:14 local time.
- Footprint at 09:25 local time: **8909 MB**, peak **16.7 GB**. Three minutes later it read 8962 MB, and at the end of the measurement 12 GB. It moves by GB inside minutes.
- `ps` RSS reads 14.5 GB. About 6.77 GB of that is freed MALLOC_SMALL pages the allocator has not returned (the "Reclaimable" column). Use `footprint`, not RSS.
- 99% of the footprint is accounted for by region class (measured, exact). About 90% is attributed to an owner, but that split is modelled, not heap-walked (see Confidence).
- About 60% of the footprint is per-chunk hydrated state (chunk text map, BM25, entities). It costs 9-11 KB per resident chunk, measured from eviction drops in the daemon log.
- About 30% of that per-chunk state is spare capacity in BM25 `doc_terms` (fix A target). Modelled, not measured on the live process.

## Attribution table (footprint 8909 MB)

Class-level rows are measured (`footprint`, `vmmap --summary`). Owner-level rows are inferred; the evidence column says how.

### A. By allocator region class (measured)

| Region class | MB | % | Note |
|---|---|---|---|
| MALLOC_SMALL | 6471 | 72.6 | vmmap: 4.7G dirty + 1.5G swapped/compressed; 6771 MB more is Reclaimable, outside footprint |
| MALLOC_LARGE | 1865 | 20.9 | includes 218.8 MB resident in "MALLOC_LARGE (empty)" (freed, retained) |
| untagged VM_ALLOCATE | 404 | 4.5 | |
| MALLOC_REALLOC | 77 | 0.9 | |
| MALLOC metadata | 70 | 0.8 | |
| page table | 11 | 0.1 | |
| stacks, tag 22, __DATA*, NANO/TINY | ~11 | 0.1 | |
| **Sum** | **8909** | **100** | |
| mapped file (HNSW mmap), `__TEXT` | 373 clean | not in footprint | |

Heap shape: DefaultMallocZone holds 89,035,757 live allocations, 12.0 GB allocated (vmmap zone table), about 135 B average. Small-object heavy: String, HashMap entries, per-chunk Vec.

### B. By owner (inferred)

Anchors (log times are UTC): (1) footprint with the big indexes evicted, 3.4-3.7 GB (log 01:38-06:58 UTC, Evidence 2); (2) per-chunk eviction drops, 8.9-11.4 KB/chunk; (3) a per-chunk model built from `crates/trusty-common/src/bm25.rs` and a tokenizer emulation over 7,392 repo chunks.

| Owner | MB | % of 8909 | Evidence |
|---|---|---|---|
| Per-chunk hydrated state, all resident indexes (floor-subtracted) | ~5400 | ~61 | footprint 8909 minus floor ~3500; 5400 MB / ~10 KB = ~540k hydrated chunks (plausible: trusty-tools 380k, index A 206k, index B 57k, index C 44k, others) |
| of which BM25 `doc_terms` live strings (`Vec<Option<Vec<String>>>`) | ~1640 | ~18 | model: 88 unique terms per chunk x (24 B slot + ~16-32 B payload) = 3.5 KB/chunk |
| of which BM25 `doc_terms` spare capacity (**fix A region**) | ~1640 | ~18 | model: Vec filled by `push`, then sort+dedup in place, so capacity stays at pre-dedup size. 164 tokens before dedup, 88 after; slack at 24 B/slot = 1.8 KB (len-based) to 3.5 KB (power-of-two growth) per chunk |
| of which BM25 `inverted` postings + `doc_freqs` (duplicate term keys) | ~940 | ~11 | model: (usize,usize) x 88 terms = 1.4 KB + Vec growth slack |
| of which chunk text map + metadata (`calls` Vec<String>, ids, paths) | ~1030 | ~12 | model: ~1.2 KB content + ~1 KB metadata per chunk |
| of which ids, slot maps, entities | ~140 | ~2 | model |
| Symbol graphs, no idle eviction (`idle_evict.rs`) | ~900 | ~10 | edge counts in the log: trusty-tools 3.84M, index D 3.25M, index E 2.17M, index C 1.03M, index F 0.53M, index G 0.44M; est. 40-60 B/edge |
| redb page cache, 64 MB per opened corpus (`TRUSTY_REDB_CACHE_MB`) | ~900 | ~10 | log: "redb page cache = 64 MB" per open; ~20 corpora open; upper bound if each is warm |
| HNSW heap (`id_to_key`/`key_to_id`, promoted indexes) | ~200 | ~2 | earlier heap analysis; hnsw_view=true on trusty-tools |
| Freed-but-retained large blocks ("MALLOC_LARGE (empty)") | 219 | 2.5 | vmmap, measured |
| Untagged VM_ALLOCATE | 404 | 4.5 | measured; owner not identified |
| Allocator metadata, page table, stacks | ~90 | 1 | measured |
| **Attributed** | **~8150-8900** | **~92-100** | owner rows overlap the floor estimate; the floor of ~3500 is itself the sum of the six rows below "Per-chunk" |

### Fix A and fix B regions (reference only)

| Fix | Region | Measured share | Basis |
|---|---|---|---|
| A: `doc_terms` shrink_to_fit (unpublished change, +4 lines in `bm25.rs`) | `doc_terms` spare capacity inside MALLOC_SMALL | **Not measured on the live process.** Modelled ~1.6 GB (~18%), range 0.8-1.6 GB | emulation on Rust source only; markdown/JSON-heavy indexes (index A, index E, 497k chunks) differ and are unmeasured |
| B: `VectorSnapshot` f32 copy retained after load (`usearch_compact_snapshot.rs`) | 64 MiB pieces in MALLOC_LARGE | Upper bound 219 MB (2.5%) resident as freed-retained large blocks; no live piece proven | `vmmap --summary` has no per-region sizes. At 384 dims, 380k vectors would be ~584 MB in 9 pieces, 103k (index G) ~159 MB. Compaction ran 24 times since boot (log), so the retention path is exercised |

## Evidence

1. Eviction drops (daemon log `stderr.log`, `rss_before_mb` is phys footprint; it matches `footprint`):
   - 2026-12-21 01:17-01:18: evicting index F 70,068 + index D 22,292 + index A 206,377 = 298,737 chunks: 10397 -> 6994 MB = **11.4 KB/chunk**.
   - 01:19-01:21: evicting index E 291,171 chunks: 6994 -> 4405 MB = **8.9 KB/chunk**.
   - 01:21-01:38: evicting index H 100,185 chunks: 4405 -> 3449 MB = **9.5 KB/chunk**.
   - Rehydrate of index A (206,377 chunks, 08:31-08:39): 3872 -> 7349 MB = 16.8 KB/chunk (includes transient garbage).
2. Floor: footprint sat at 3.4-3.9 GB from 01:38 to 08:03 UTC with the large indexes evicted but symbol graphs, HNSW and redb caches still loaded.
3. Load spike: 04:21-04:26, trusty-tools (380,188 chunks) restore took 4411 -> 7640 MB, back to 4043 within 4 minutes. This is why peak is 16.7 GB while steady state is 4-9 GB.
4. Config in the launchd plist: `TRUSTY_MAX_RESIDENT_INDEXES=16`, `TRUSTY_WARMBOOT_MAX_INDEXES=3`. Idle eviction runs at 14,400 s (small) and 21,600 s (large) per the log. Daemon `memory-limit` is the RAM-proportional default.
5. 21 registered indexes, 22 rows from `list --details`, 128 parked. 1.84M chunks registered. trusty-tools is 380,188 chunks (310,403 under `crates/`, 28,178 under `docs/`) and 4.17 GB on disk.
6. The 14:22 -> 14:25:50 UTC jump (7044 -> 8908 MB) coincided with a 44 s `trusty-search search` timeout on the trusty-tools index (a query issued during the measurement, stage=fusion, 44,587 ms) plus index A's deferred embed pass. It is not separable from other client traffic.

## Confidence and gaps

- Region-class numbers: measured, high confidence.
- The per-chunk coefficient (9-11 KB): measured from the log, medium-high. The sub-split of it (doc_terms live / slack / postings / text) is a model; treat each line as +/-50%.
- The floor split (symbol graphs ~900, redb caches ~900) is estimated from edge counts and a documented cache cap. Not measured.
- No `heap` or `malloc_history` run: both walk or suspend the live task, and this measurement was read-only. That is the one tool that would close the owner-level gap. A sandbox run can do it (E1).
- The resident set at the instant of measurement is not queryable (no residency field in `list --details`); the ~540k hydrated-chunk figure is derived, not read.
- `vmmap --summary` ran once and `footprint` four times on the live daemon. vmmap can suspend the task; the daemon showed no stall in the log afterwards (next log line 14:25:50, 3 s later).

## Ranked experiments (all in `scripts/sandbox_search_daemon.sh`; builds on a Linux host)

1. **Calibrate per-chunk cost and the BM25 split.** Hypothesis: `doc_terms` live + spare capacity is ~60% of per-chunk state. Saving: sizes fix A. Measure: sandbox with a copy of index G (104k chunks, 900 MB), `footprint` before/after load, then `heap -s` / `malloc_history -callTree` on the sandbox pid; compare against the fix-A binary on a Linux host.
2. **fix A, by reference (`doc_terms` shrink_to_fit).** Hypothesis: spare capacity is 18% of footprint. Saving: 0.8-1.6 GB at the current resident set. Measure: same index, `footprint` delta between main and branch binaries after warm-boot; repeat with index E (non-code text) to test the emulation.
3. **Dedup the `doc_terms` strings against the vocabulary.** Hypothesis: storing `u32` term ids (or `Arc<str>` shared with `inverted` keys) instead of one `String` per doc-term removes the ~3.5 KB/chunk live strings. Saving: ~1.6 GB. Measure: sandbox load of index G, footprint delta; check BM25 recall unchanged on the fixture queries.
4. **Drop `doc_terms` entirely, rebuild terms from chunk text only on `remove_document`.** Hypothesis: `doc_terms` exists only so removal can decrement `inverted`; re-tokenizing the chunk on removal costs CPU but frees ~3.5-7 KB/chunk. Saving: up to ~3.3 GB. Measure: sandbox with a reindex-churn script; footprint and reindex latency.
5. **Lower `TRUSTY_REDB_CACHE_MB` from 64 to 8-16.** Hypothesis: ~20 open corpora hold up to 1.3 GB in page caches. Saving: ~0.5-0.9 GB. Measure: sandbox with `TRUSTY_REDB_CACHE_MB=8`, load 10 indexes, footprint; check p50/p95 search latency.
6. **Idle-evict symbol graphs.** Hypothesis: the graph is the floor (~0.9 GB) because it is excluded from idle eviction. Saving: ~0.9 GB. Measure: sandbox with short idle TTLs (`TRUSTY_CHUNKS_IDLE_EVICT_SECS`), footprint after eviction vs a control.
7. **Cap concurrent index loads (serialize warm-boot and lazy-load).** Hypothesis: the 16.7 GB peak is overlapping loads plus compaction, not steady state. Saving: ~7 GB of peak. Measure: sandbox, load trusty-tools + index A + index E concurrently vs serially; `phys_footprint_peak`.
8. **fix B, by reference (VectorSnapshot).** Hypothesis: freed 64 MiB f32 pieces stay resident. Saving: up to 219 MB measured upper bound. Measure: sandbox, force 6 compactions on index G, `vmmap -v` on the sandbox pid for 64 MiB regions, `footprint` before/after.
9. **Shrink the trusty-tools index scope.** Hypothesis: 380k chunks (310k in `crates/`) is the single largest consumer at ~10 KB/chunk (~3.8 GB when hydrated). Saving: ~1.9 GB for a 50% cut. Measure: sandbox, `create_index` with `exclude_globs` for tests/fixtures/generated files; chunk count and footprint.
10. **Return freed small-zone pages (macOS `malloc_zone_pressure_relief` after eviction).** Hypothesis: the 6.77 GB Reclaimable is inflating RSS and delaying reuse; `trim_heap` is Linux-only. Saving: RSS (not footprint) up to 6.8 GB. Measure: sandbox, evict then call relief; compare `ps` RSS and `footprint`.

## Commands run and raw headline numbers

| Command | Headline |
|---|---|
| `trusty-search search "VectorSnapshot f32 copy retained after load" --json` | `search.query refused (deadline exceeded): query_timeout`; daemon log: `elapsed_ms=44587 stage=fusion` |
| `trusty-search health` | v1.2.3, socket daemon, 21 resident indexes, 5 parked listed |
| `pgrep -fl trusty-search` | one daemon process; ~60 other `trusty-search serve` stdio MCP processes; embedder sidecar (python, not part of the daemon's footprint) |
| `ps -o pid,ppid,etime,rss,command -p <pid>` | ppid 1, etime 19:11:30, RSS 14,471,360 KB |
| `footprint <pid>` | **8909 MB**, peak 16 GB; MALLOC_SMALL 6471 MB dirty + 6771 MB reclaimable; MALLOC_LARGE 1865 MB; VM_ALLOCATE 404 MB |
| `vmmap --summary <pid>` (once) | footprint 8.7G, peak 16.3G; virtual 22.5G, resident 14.2G, swapped 1.9G; zone: 89,035,757 allocations, 12.0G allocated; MALLOC_LARGE (empty) 252.8M virt / 218.8M resident |
| `scripts/measure-daemon-footprint.sh search --pid <pid> --json` | phys_footprint 8910 MB, peak 16716 MB, data dir 21.6G, `/health` rss_mb null (no TCP listener) |
| `trusty-search status`, `config get` | `memory-limit` and `index-memory-limit` at their RAM-proportional defaults |
| `launchctl print gui/<uid>/com.trusty.search` | state running; `TRUSTY_MAX_RESIDENT_INDEXES=16`, `TRUSTY_WARMBOOT_MAX_INDEXES=3`, `TRUSTY_MAX_INDEX_BYTES=4294967296` |
| `trusty-search list --details --json` | 22 index rows, 128 parked; 380,188 chunks (trusty-tools), 291,171 (index E), 206,862 (index A); all vectors f16 |
| `du -sk` per index dir under the daemon data directory's `indexes/` | store 21.6G total (includes hundreds of `*-stale-heal-ws` / `*-selfheal-ws` / `*-zombie-ws` directories); index G 900 MB |
| log analysis of `stderr.log` + `.0.bz2` + `.1.bz2` | eviction drops 8.9-11.4 KB/chunk; floor 3.4-3.7 GB; 24 compaction lines; load spike 4.4 -> 7.6 GB |
| `git diff` of the unpublished fix-A change against `origin/main` | 3 files, +81; `bm25.rs` +4 lines (`shrink_to_fit`) |
| tokenizer emulation over 7,392 repo chunks (python, `-I`) | mean 164 tokens pre-dedup, 88 unique; doc_terms live 3.5 KB/chunk; slack 1.8-3.5 KB/chunk |
| `list_chunks` totals (MCP) | `crates/` 310,403 chunks; `docs/` 28,178; `.claude/` 0 |
| `footprint <pid>` (after) | 12 GB |

Not run: `heap`, `malloc_history`, `vmmap -v`, `sample`, any cargo build, `sandbox_search_daemon.sh`.

Side observation: the daemon data directory's `indexes/` holds 35,697 directory entries (link count), most of them `*-stale-heal-ws` / `*-selfheal-ws` / `*-zombie-ws` leftovers. Disk, not memory, and unrelated to the footprint.
