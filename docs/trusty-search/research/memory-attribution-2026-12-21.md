# trusty-search (ts) daemon memory attribution, 2026-12-21

Scope: live `trusty-search` daemon only, on an Apple Silicon Mac. Read-only. No builds, no sandbox started, no signals.

## Conclusion

- Live daemon: `trusty-search start --foreground --no-auto-discover`, run by launchd (`com.trusty.search`), up since 2026-12-20 14:14 local time.
- Sizes here are ratios to **F**, the daemon's footprint at 09:25 local time. The peak is about 1.9 x F. Three minutes later the footprint was within 1% of F, and at the end of the measurement about 1.35 x F. It moves by a large fraction of itself inside minutes.
- `ps` RSS reads about 1.6 x F. Just under half of RSS is freed MALLOC_SMALL pages the allocator has not returned (the "Reclaimable" column). Use `footprint`, not RSS.
- 99% of the footprint is accounted for by region class (measured, exact). About 90% is attributed to an owner, but that split is modelled, not heap-walked (see Confidence).
- About 60% of the footprint is per-chunk hydrated state (chunk text map, BM25, entities). Each resident chunk costs several times (about eight times) its own text content, measured from eviction drops in the daemon log.
- About 30% of that per-chunk state is spare capacity in BM25 `doc_terms` (fix A target). Modelled, not measured on the live process.

## Attribution table (shares of footprint F)

Class-level rows are measured (`footprint`, `vmmap --summary`). Owner-level rows are inferred; the evidence column says how.

### A. By allocator region class (measured)

| Region class | % of F | Note |
|---|---|---|
| MALLOC_SMALL | 72.6 | vmmap: about three quarters dirty, one quarter swapped/compressed; about as much again is Reclaimable, outside footprint |
| MALLOC_LARGE | 20.9 | includes resident "MALLOC_LARGE (empty)" (freed, retained), about 2.5% of F |
| untagged VM_ALLOCATE | 4.5 | |
| MALLOC_REALLOC | 0.9 | |
| MALLOC metadata | 0.8 | |
| page table | 0.1 | |
| stacks, tag 22, __DATA*, NANO/TINY | 0.1 | |
| **Sum** | **100** | |
| mapped file (HNSW mmap), `__TEXT` | not in footprint | clean, about 4% as large as F |

Heap shape: DefaultMallocZone holds tens of millions of live allocations, and the average allocation is tiny (vmmap zone table). Small-object heavy: String, HashMap entries, per-chunk Vec.

### B. By owner (inferred)

Anchors (log times are UTC): (1) footprint with the big indexes evicted, about 40% of F (log 01:38-06:58 UTC, Evidence 2); (2) per-chunk eviction drops (Evidence 1), whose mean is called **c** below; (3) a per-chunk model built from `crates/trusty-common/src/bm25.rs` and a tokenizer emulation over 7,392 repo chunks.

| Owner | % of F | Evidence |
|---|---|---|
| Per-chunk hydrated state, all resident indexes (floor-subtracted) | ~61 | F minus the floor (about 40% of F); divided by c this is ~540k hydrated chunks (plausible: trusty-tools 380k, index A 206k, index B 57k, index C 44k, others) |
| of which BM25 `doc_terms` live strings (`Vec<Option<Vec<String>>>`) | ~18 | model: 88 unique terms per chunk x (24 B slot + ~16-32 B payload) = about a third of c |
| of which BM25 `doc_terms` spare capacity (**fix A region**) | ~18 | model: Vec filled by `push`, then sort+dedup in place, so capacity stays at pre-dedup size. 164 tokens before dedup, 88 after; slack at 24 B/slot = about a fifth (len-based) to a third (power-of-two growth) of c |
| of which BM25 `inverted` postings + `doc_freqs` (duplicate term keys) | ~11 | model: (usize,usize) x 88 terms = about a seventh of c, plus Vec growth slack |
| of which chunk text map + metadata (`calls` Vec<String>, ids, paths) | ~12 | model: chunk content and metadata (`calls` Vec<String>, ids, paths) in roughly equal parts |
| of which ids, slot maps, entities | ~2 | model |
| Symbol graphs, no idle eviction (`idle_evict.rs`) | ~10 | edge counts in the log: trusty-tools 3.84M, index D 3.25M, index E 2.17M, index C 1.03M, index F 0.53M, index G 0.44M; est. 40-60 B/edge |
| redb page cache, fixed size per opened corpus (`TRUSTY_REDB_CACHE_MB`) | ~10 | log: a fixed redb page cache is set on each corpus open; ~20 corpora open; upper bound if each is warm |
| HNSW heap (`id_to_key`/`key_to_id`, promoted indexes) | ~2 | earlier heap analysis; hnsw_view=true on trusty-tools |
| Freed-but-retained large blocks ("MALLOC_LARGE (empty)") | 2.5 | vmmap, measured |
| Untagged VM_ALLOCATE | 4.5 | measured; owner not identified |
| Allocator metadata, page table, stacks | 1 | measured |
| **Attributed** | **~92-100** | owner rows overlap the floor estimate; the floor (about 40% of F) is itself the sum of the six rows below "Per-chunk" |

### Fix A and fix B regions (reference only)

| Fix | Region | Measured share | Basis |
|---|---|---|---|
| A: `doc_terms` shrink_to_fit (unpublished change, +4 lines in `bm25.rs`) | `doc_terms` spare capacity inside MALLOC_SMALL | **Not measured on the live process.** Modelled ~18% of F, range 9-18% | emulation on Rust source only; markdown/JSON-heavy indexes (index A, index E, 497k chunks) differ and are unmeasured |
| B: `VectorSnapshot` f32 copy retained after load (`usearch_compact_snapshot.rs`) | fixed-size large pieces in MALLOC_LARGE | Upper bound 2.5% of F resident as freed-retained large blocks; no live piece proven | `vmmap --summary` has no per-region sizes. The retained copy scales with vector count: at 384 dims, the 380k-vector index would hold about 3.7 times what index G (103k) holds. Compaction ran 24 times since boot (log), so the retention path is exercised |

## Evidence

1. Eviction drops (daemon log `stderr.log`, `rss_before_mb` is phys footprint; it matches `footprint`; per-chunk costs are relative to their mean c):
   - 2026-12-21 01:17-01:18: evicting index F 70,068 + index D 22,292 + index A 206,377 = 298,737 chunks: footprint fell by about a third, **~1.15 c per chunk**.
   - 01:19-01:21: evicting index E 291,171 chunks: footprint fell by a further ~37%, **~0.9 c per chunk**.
   - 01:21-01:38: evicting index H 100,185 chunks: footprint fell by a further ~22%, **~0.95 c per chunk**.
   - Rehydrate of index A (206,377 chunks, 08:31-08:39): footprint nearly doubled, ~1.7 c per chunk (includes transient garbage).
2. Floor: footprint sat at about 40% of F from 01:38 to 08:03 UTC with the large indexes evicted but symbol graphs, HNSW and redb caches still loaded.
3. Load spike: 04:21-04:26, the trusty-tools (380,188 chunks) restore raised footprint by about 70%, and it fell back below the starting level within 4 minutes. This is why peak is about 1.9 x F while steady state is about 0.45-1 x F.
4. Config in the launchd plist: `TRUSTY_MAX_RESIDENT_INDEXES=16`, `TRUSTY_WARMBOOT_MAX_INDEXES=3`. Idle eviction runs at 14,400 s (small) and 21,600 s (large) per the log. Daemon `memory-limit` is the RAM-proportional default.
5. 21 registered indexes, 22 rows from `list --details`, 128 parked. 1.84M chunks registered. trusty-tools is 380,188 chunks (310,403 under `crates/`, 28,178 under `docs/`) and 4.17 GB on disk.
6. The 14:22 -> 14:25:50 UTC jump (footprint up by about a quarter) coincided with a 44 s `trusty-search search` timeout on the trusty-tools index (a query issued during the measurement, stage=fusion, 44,587 ms) plus index A's deferred embed pass. It is not separable from other client traffic.

## Confidence and gaps

- Region-class numbers: measured, high confidence.
- The per-chunk coefficient c: measured from the log, medium-high. The sub-split of it (doc_terms live / slack / postings / text) is a model; treat each line as +/-50%.
- The floor split (symbol graphs ~10% of F, redb caches ~10%) is estimated from edge counts and a documented cache cap. Not measured.
- No `heap` or `malloc_history` run: both walk or suspend the live task, and this measurement was read-only. That is the one tool that would close the owner-level gap. A sandbox run can do it (E1).
- The resident set at the instant of measurement is not queryable (no residency field in `list --details`); the ~540k hydrated-chunk figure is derived, not read.
- `vmmap --summary` ran once and `footprint` four times on the live daemon. vmmap can suspend the task; the daemon showed no stall in the log afterwards (next log line 14:25:50, 3 s later).

## Ranked experiments (all in `scripts/sandbox_search_daemon.sh`; builds on a Linux host)

1. **Calibrate per-chunk cost and the BM25 split.** Hypothesis: `doc_terms` live + spare capacity is ~60% of per-chunk state. Saving: sizes fix A. Measure: sandbox with a copy of index G (104k chunks, 900 MB), `footprint` before/after load, then `heap -s` / `malloc_history -callTree` on the sandbox pid; compare against the fix-A binary on a Linux host.
2. **fix A, by reference (`doc_terms` shrink_to_fit).** Hypothesis: spare capacity is 18% of footprint. Saving: 9-18% of F at the current resident set. Measure: same index, `footprint` delta between main and branch binaries after warm-boot; repeat with index E (non-code text) to test the emulation.
3. **Dedup the `doc_terms` strings against the vocabulary.** Hypothesis: storing `u32` term ids (or `Arc<str>` shared with `inverted` keys) instead of one `String` per doc-term removes the live strings (about a third of c). Saving: ~18% of F. Measure: sandbox load of index G, footprint delta; check BM25 recall unchanged on the fixture queries.
4. **Drop `doc_terms` entirely, rebuild terms from chunk text only on `remove_document`.** Hypothesis: `doc_terms` exists only so removal can decrement `inverted`; re-tokenizing the chunk on removal costs CPU but frees about a third to two thirds of c. Saving: up to ~37% of F. Measure: sandbox with a reindex-churn script; footprint and reindex latency.
5. **Lower `TRUSTY_REDB_CACHE_MB` to a quarter or less of its current value.** Hypothesis: ~20 open corpora hold up to about 15% of F in page caches. Saving: ~6-10% of F. Measure: sandbox with the lower setting, load 10 indexes, footprint; check p50/p95 search latency.
6. **Idle-evict symbol graphs.** Hypothesis: the graph is the floor (~10% of F) because it is excluded from idle eviction. Saving: ~10% of F. Measure: sandbox with short idle TTLs (`TRUSTY_CHUNKS_IDLE_EVICT_SECS`), footprint after eviction vs a control.
7. **Cap concurrent index loads (serialize warm-boot and lazy-load).** Hypothesis: the peak (about 1.9 x F) is overlapping loads plus compaction, not steady state. Saving: ~40% of peak. Measure: sandbox, load trusty-tools + index A + index E concurrently vs serially; `phys_footprint_peak`.
8. **fix B, by reference (VectorSnapshot).** Hypothesis: freed fixed-size f32 pieces stay resident. Saving: up to 2.5% of F, measured upper bound. Measure: sandbox, force 6 compactions on index G, `vmmap -v` on the sandbox pid for those regions, `footprint` before/after.
9. **Shrink the trusty-tools index scope.** Hypothesis: 380k chunks (310k in `crates/`) is the single largest consumer at c per chunk (~40% of F when hydrated). Saving: ~20% of F for a 50% cut. Measure: sandbox, `create_index` with `exclude_globs` for tests/fixtures/generated files; chunk count and footprint.
10. **Return freed small-zone pages (macOS `malloc_zone_pressure_relief` after eviction).** Hypothesis: the Reclaimable pages is inflating RSS and delaying reuse; `trim_heap` is Linux-only. Saving: RSS (not footprint), up to just under half of it. Measure: sandbox, evict then call relief; compare `ps` RSS and `footprint`.

## Commands run and raw headline numbers

| Command | Headline |
|---|---|
| `trusty-search search "VectorSnapshot f32 copy retained after load" --json` | `search.query refused (deadline exceeded): query_timeout`; daemon log: `elapsed_ms=44587 stage=fusion` |
| `trusty-search health` | v1.2.3, socket daemon, 21 resident indexes, 5 parked listed |
| `pgrep -fl trusty-search` | one daemon process; ~60 other `trusty-search serve` stdio MCP processes; embedder sidecar (python, not part of the daemon's footprint) |
| `ps -o pid,ppid,etime,rss,command -p <pid>` | ppid 1, etime 19:11:30, RSS about 1.6 x F |
| `footprint <pid>` | F; peak about 1.8 x F; MALLOC_SMALL ~73% dirty with about as much again reclaimable; MALLOC_LARGE ~21%; VM_ALLOCATE ~5% |
| `vmmap --summary <pid>` (once) | footprint close to F, peak about 1.8 x F; virtual about 2.5 x F, resident about 1.6 x F, swapped about a fifth of F; zone: tens of millions of allocations; MALLOC_LARGE (empty) mostly resident |
| `scripts/measure-daemon-footprint.sh search --pid <pid> --json` | phys_footprint equal to F, peak about 1.9 x F, data dir 21.6G, `/health` rss_mb null (no TCP listener) |
| `trusty-search status`, `config get` | `memory-limit` and `index-memory-limit` at their RAM-proportional defaults |
| `launchctl print gui/<uid>/com.trusty.search` | state running; `TRUSTY_MAX_RESIDENT_INDEXES=16`, `TRUSTY_WARMBOOT_MAX_INDEXES=3`, `TRUSTY_MAX_INDEX_BYTES=4294967296` |
| `trusty-search list --details --json` | 22 index rows, 128 parked; 380,188 chunks (trusty-tools), 291,171 (index E), 206,862 (index A); all vectors f16 |
| `du -sk` per index dir under the daemon data directory's `indexes/` | store 21.6G total (includes hundreds of `*-stale-heal-ws` / `*-selfheal-ws` / `*-zombie-ws` directories); index G 900 MB |
| log analysis of `stderr.log` + `.0.bz2` + `.1.bz2` | eviction drops 0.9-1.15 c per chunk; floor about 40% of F; 24 compaction lines; load spike about +70% |
| `git diff` of the unpublished fix-A change against `origin/main` | 3 files, +81; `bm25.rs` +4 lines (`shrink_to_fit`) |
| tokenizer emulation over 7,392 repo chunks (python, `-I`) | mean 164 tokens pre-dedup, 88 unique; doc_terms live about a third of c; slack about a fifth to a third of c |
| `list_chunks` totals (MCP) | `crates/` 310,403 chunks; `docs/` 28,178; `.claude/` 0 |
| `footprint <pid>` (after) | about 1.35 x F |

Not run: `heap`, `malloc_history`, `vmmap -v`, `sample`, any cargo build, `sandbox_search_daemon.sh`.

Side observation: the daemon data directory's `indexes/` holds 35,697 directory entries (link count), most of them `*-stale-heal-ws` / `*-selfheal-ws` / `*-zombie-ws` leftovers. Disk, not memory, and unrelated to the footprint.
