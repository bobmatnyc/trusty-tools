# Memory and search techniques review, 2026-12-18

Routine R5, tracker [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742). Document review only: no benchmark, build or daemon change was run. The only live calls were read-only: `index_status` on two indexes, and two `trusty-search search` calls on the parked project index (they refused with `index_loading`; see Weakness 1).

## Summary

Five candidates, simplest first. Each targets a measured weakness and none repeats merged work.

1. Record every stage timing per query in the drift harness (S).
2. Run the existing memory BM25 lane as an A/B on the drift memory lane (S).
3. Gate the ripgrep content-scan lane in hybrid search (S to M).
4. Add a small cross-encoder rerank stage after the top 20 hybrid hits (M to L).
5. Persist BM25 posting lists on disk and map them, instead of rebuilding them on every restore (L).

The largest measured weakness is not a technique gap. The 380k-chunk project index cannot reload inside the 30 s lazy-load budget and gets re-parked ([#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690), open). That issue already lists the policy options (cap raise, pin, longer budget). This review does not repeat them. Candidates 1 and 5 attack the reload cost itself.

## Measured baseline used here

All figures are from the dev host, trusty-search 1.2.3, trusty-memory 1.1.4, under host load 7 to 20. Latency is therefore pessimistic. The baseline is `testdata/drift/mem-search/baseline.json` (2026-11-16). Paths under `.trusty-mpm/perf/` and the drift data directory are local, uncommitted data on the dev host.

| Metric | Baseline 11-16 | 12-16 (drift-daily) | 12-18 04:25Z (R3) | Source |
|---|---|---|---|---|
| Search best-mode R@10 | 0.833 | 0.867 | 0.467 | `.trusty-mpm/perf/drift-daily/runs.jsonl`; the drift results file under the drift data directory |
| Search best-mode p95 | 41 ms | 194 ms | 213 ms | same |
| Search as-called R@10 | 0.50 | 0.833 | 0.467 | same |
| Search as-called p95 | 42 ms | 4613 ms | 1559 ms | same |
| Search degraded share (best-mode) | 0 | 0 | 0.467 | same |
| Memory R@10 / MRR / p95 | 0.857 / 0.755 / 6 ms | not run | 0.857 / 0.743 / 4 ms | R3 row; MRR baseline from [#13690 comment](https://github.com/bobmatnyc/trusty-tools/issues/13690) |

Other measured facts:

- The public golden file has 14 search rows. All 14 target the project index `trusty-tools-4e2cf878`. Source: `testdata/drift/mem-search/golden.public.json`. This explains the earlier gap between the query count and the row count: 14 is the public search subset.
- When that one index is parked, 28 search rows error (14 per lane), and R@10 falls to 0.467. With it excluded, the remaining rows score R@10 0.875 and p95 133 to 136 ms ([#13690 comment](https://github.com/bobmatnyc/trusty-tools/issues/13690)).
- Warmup of that index: 12213 ms on 12-16 and 29002 ms on 12-18 (runs.jsonl `warmup_ms`). Restore takes 66 s to 6 min, and the cap parks it again about every 2.5 min ([#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690)).
- A check at 06:09Z on 2026-12-18: `trusty-search search` on that index took 29.0 s and refused with `index_loading`. A retry 3 s later refused in 0.135 s. One sample. It matches the pattern in [#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193). The orientation search of 26.7 s with `resolve_ms` 25986 is the same cold-reload path (`resolve_ms` covers "index lookup, including a cold lazy load", `crates/trusty-search/src/service/server/search_log.rs:32`). It is a restore cost, not a vector cost.
- Memory misses: a few queries in the private golden set are never in the top 10 (most in one memory palace, the rest in another). R@10 is 0.857 in every run since the baseline.
- Not measured: the stage split of a restore. [#13404](https://github.com/bobmatnyc/trusty-tools/pull/13404) asks for the redb-scan versus BM25-build split after the next install.

## What the prior review proposed

No earlier techniques review exists. No review file was found on `origin/main` (`docs/trusty-search/research/` and `docs/trusty-memory/research/` hold none), no comment on [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742), and no drawer. The review was due first on 2026-12-18, and the label "T8z#2" in the handoff names a tm-dogfood task slot, not a delivered document. tm-dogfood's private state could not be read, so a draft held there is unverified. The nearest earlier proposals, and what became of them:

| Item | State | Link |
|---|---|---|
| f16 vector quantization as default for new indexes | Landed. Live `architect` index reports `vector_quant: f16`. | [#6822](https://github.com/bobmatnyc/trusty-tools/issues/6822) (closed) |
| Raise the BM25 corpus cap above the chunk cap | Landed. Live `bm25_corpus_cap` is 400000 and `bm25_truncated` is false. | [#9235](https://github.com/bobmatnyc/trusty-tools/issues/9235), [#12844](https://github.com/bobmatnyc/trusty-tools/issues/12844) (closed) |
| Default `mode` hides prose targets (as-called recall) | Part A landed: an unset `mode` now runs as `all`. Parts B to D open. | [PR #13401](https://github.com/bobmatnyc/trusty-tools/pull/13401), [#11349](https://github.com/bobmatnyc/trusty-tools/issues/11349), [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407), [#13408](https://github.com/bobmatnyc/trusty-tools/issues/13408), [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409) |
| Vector-only ranking in `search_semantic` | Landed. | [#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406) (closed) |
| Enable the memory BM25 lane by default | Dropped by the owner as not planned, 2026-09-12. Candidate 2 revisits it with new evidence. | [#5186](https://github.com/bobmatnyc/trusty-tools/issues/5186) |
| Take chunk and BM25 rebuild off the query path | Merged, then reopened; the symptom persists. | [#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193), [PR #10208](https://github.com/bobmatnyc/trusty-tools/pull/10208), [PR #13404](https://github.com/bobmatnyc/trusty-tools/pull/13404) |

Checked and not proposed because the code already has them on `origin/main`: a per-indexer LRU query-embedding cache (`crates/trusty-search/src/core/indexer/mod.rs:193`), MMR rerank (`core/indexer/search/mod.rs:829`), ONNX CPU arena disabled (`crates/trusty-common/src/embedder/fast_embedder.rs:443`), mmap-view HNSW serving, and a `ripgrep_fallback` request flag ([#9258](https://github.com/bobmatnyc/trusty-tools/issues/9258)).

## Already tracked, so not a candidate

- Residency policy for the large index (cap raise, pin, longer budget): [#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690). Related: [#13388](https://github.com/bobmatnyc/trusty-tools/issues/13388) (redb open hang), [#13392](https://github.com/bobmatnyc/trusty-tools/issues/13392) (gate wait versus query timeout), [#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108) (cold first query).
- Embedder fallback and sidecar growth: [#12582](https://github.com/bobmatnyc/trusty-tools/issues/12582), [#12387](https://github.com/bobmatnyc/trusty-tools/issues/12387), [#12995](https://github.com/bobmatnyc/trusty-tools/issues/12995).
- Fusion demotes strong BM25 hits, test-module chunking, header-only chunks: [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407), [#13408](https://github.com/bobmatnyc/trusty-tools/issues/13408), [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409). Candidate 4 depends on these.
- Memory daemon RSS swing: no open issue, and no technique here, because the source is not attributed. The ONNX arena is already off. Attribution is a measurement task for the R1 sampler, not a candidate.

## Candidates

### 1. Record every stage timing per query in the drift harness (S, low risk)

**Weakness.** The harness cannot say where search time goes. On 2026-12-16 the as-called lane had p50 755 ms and p95 4613 ms. The best-mode lane ran the same queries seconds later at p50 110 ms and p95 194 ms (`.trusty-mpm/perf/drift-daily/runs.jsonl`). The slowest as-called queries were 10065, 4613 and 3684 ms; the same queries took 110, 165 and 157 ms in best-mode. The stored `embed_ms` is 0 for all non-degraded rows of that run, so the embed stage does not explain the gap, and no other stage is kept. [#11964](https://github.com/bobmatnyc/trusty-tools/issues/11964) still lists the owning sub-stage as unknown, and an instrumented run is owed.

**Technique.** `scripts/drift_test_mem_search.py:109` reads only `meta.timings.embed_ms`. Store the whole `meta.timings` object per query: `resolve_ms`, `vector_ms`, `lexical_ms`, `ripgrep_ms`, `fusion_ms`, `rehydrate_wait_ms`, `rehydrate_ran`, `hnsw_promoted`, plus the sub-timers from [PR #12126](https://github.com/bobmatnyc/trusty-tools/pull/12126). Add per-stage p50 and p95 to the summary table. No daemon change.

**Touches.** `scripts/drift_test_mem_search.py`, `scripts/drift_mem_core.py` (summary), `testdata/drift/mem-search/README.md`.

**Effect and measurement.** No speed gain by itself. It turns candidates 3 to 5 from guesses into numbers and closes the owed [#11964](https://github.com/bobmatnyc/trusty-tools/issues/11964) instrumented run. Check: the next daily drift row carries stage columns, and the as-called versus best-mode gap is attributed to one stage.

**Existing issue.** None for the timings columns. [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742) records two other harness gaps, since fixed. Searched: "drift harness timings", "meta.timings drift". New in this write-up: the instrumented run is not yet scheduled anywhere.

### 2. Run the existing memory BM25 lane as an A/B on the drift memory lane (S, low to medium risk)

**Weakness.** Memory R@10 is 0.857 and MRR 0.743 in the 12-11, 12-12 and 12-18 runs (the drift results file under the drift data directory). A few queries in the private golden set never reach the top 10, most of them in one memory palace. Memory p95 is 4 ms, so latency budget is not the constraint.

**Technique.** Memory recall is vector search plus an id-token boost (`crates/trusty-memory/src/engine/retrieval/candidates.rs`). A BM25 lexical lane with fusion already exists. It stays off unless `TRUSTY_BM25_DAEMON=1` is set (`crates/trusty-memory/src/lib.rs:958`), and the installed `com.trusty.memory.plist` sets only `TRUSTY_MEMORY_RULINGS_PALACES` (so the lane is off on this Mac; the running daemon's environment is unverified). Start a sandbox daemon with the variable set, let the backfill run (`crates/trusty-memory/src/bm25_backfill.rs`), and run the drift memory lane against both configurations. Fusion of lexical and dense scores is the standard remedy for queries a dense model misses; see [Bruch et al., "An Analysis of Fusion Functions for Hybrid Retrieval"](https://arxiv.org/abs/2210.11934). The gain on our golden set is unmeasured.

**Touches.** Config only for the A/B. If adopted: the plist or installer default, `crates/trusty-memory/src/lib.rs`.

**Effect and measurement.** Target: memory R@10 above 0.857 and the missed queries recovered, with p95 under 10 ms and no RSS growth beyond what the memory sampler already records. Use `scripts/sandbox_daemon.sh` and the drift memory lane. Cost: BM25 memory per palace, and the bounded 256-slot write queue drops writes when full (documented in `bm25_backfill.rs`).

**Existing issue.** [#5186](https://github.com/bobmatnyc/trusty-tools/issues/5186) asked whether to default the lane on and was closed as not planned on 2026-09-12, partly because no measurement existed. This candidate supplies that measurement and does not change the default. [#5329](https://github.com/bobmatnyc/trusty-tools/issues/5329) (closed) moved the lane into the main daemon.

### 3. Gate the ripgrep content-scan lane in hybrid search (S to M, medium risk)

**Weakness.** The only committed search baseline shows hybrid queries much slower with the ripgrep lane on. Index `i01` (140,136 chunks): hybrid 1262, 1454, 465 ms; `hybrid_rg_off` 230, 31, 61, 66 ms. Index `i02` (136,471 chunks): hybrid 991, 1422, 2025 ms; `hybrid_rg_off` 290, 1005, 667, 815 ms (`docs/trusty-search/perf/2026-10-22-0.61.0-mac-p0.json`, version 0.61.0, n of 3 or 4, marked indicative only by that file). The lane is on by default (`crates/trusty-search/src/core/indexer/search/lexical_lane.rs:39,108`). This is a 0.61.0 number; it has not been re-measured on 1.2.3. It is unverified that the lane contributes to current p95.

**Technique.** Run the content scan only when it can change the answer: the query is a literal (identifier, quoted string, path), or the BM25 lane returned fewer than N hits or is degraded. Otherwise skip it and report `ripgrep_ms: 0`. The request flag `ripgrep_fallback` already exists, so the first step is a default change behind a config key, measured both ways.

**Touches.** `crates/trusty-search/src/core/indexer/search/lexical_lane.rs`, `core/indexer/search/mod.rs`, `service/server/search.rs`.

**Effect and measurement.** Expected: lower hybrid p50 and p95 with no recall loss on the golden set. Decide only after candidate 1 shows `ripgrep_ms` per query in the daily drift rows. Gate: best-mode R@10 at or above 0.867 (12-16 value) and no drop in exact-literal hits (the `exact_match` floor, [#7675](https://github.com/bobmatnyc/trusty-tools/issues/7675)). Risk: queries for text that is not chunked or not in BM25 lose their only lane.

**Existing issue.** [#9258](https://github.com/bobmatnyc/trusty-tools/issues/9258) (closed) added the knob and left the default on. No open issue about the default was found. New here: the case for changing it, backed by the baseline file.

### 4. Add a small cross-encoder rerank stage over the top 20 hybrid hits (M to L, medium risk)

**Weakness.** Best-mode ranks correct targets in the top 10 but not first. MRR is 0.660 against R@10 0.867 (12-11 row; 0.659 on 12-16). A few search queries miss the top 10 on 12-16. [#12809](https://github.com/bobmatnyc/trusty-tools/issues/12809) (open) records baseline queries missing the top 3 on the 352k corpus. The only second stage today is MMR diversity (`core/indexer/search/mod.rs:829`), which does not score relevance against the query.

**Technique.** Score the top 20 fused hits with a small ONNX cross-encoder (MiniLM-L6 class, 22M parameters) and reorder. Qdrant measured 13.8 ms minimum request latency and 0.46 ms per document for a MiniLM-L6 cross-encoder on Apple silicon ([Qdrant](https://qdrant.tech/blog/oxidizing-cross-encoders/)); that is a vendor benchmark on text, not code, and it excludes our host load. A shallow cross-encoder study reports gains over bi-encoders at low latency ([arXiv 2403.20222](https://arxiv.org/pdf/2403.20222)). Code-specific small rerankers: none were found (the one code-focused result, zerank-1-small at 1.7B parameters, is too large). Quality on our chunks is unverified.

**Touches.** New `rerank` stage in `crates/trusty-search/src/core/indexer/search/`, an embedder-adjacent model loader in `crates/trusty-common/src/embedder/`, a `meta.timings` entry, an opt-in request flag.

**Effect and measurement.** Target: best-mode MRR from 0.66 to 0.70 or more with R@10 not lower, and added p95 under 50 ms. Measure with the drift best-mode lane (MRR and R@5 columns) once the large index is resident. Surface added: one model file and one config key. Do this after [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407), [#13408](https://github.com/bobmatnyc/trusty-tools/issues/13408) and [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409), which are cheaper and may remove part of the gap.

**Existing issue.** None for a learned reranker. [#147](https://github.com/bobmatnyc/trusty-tools/issues/147) (closed) covers KG-neighbour rerank only. Searched: "rerank", "cross-encoder".

### 5. Persist BM25 posting lists on disk and map them (L, high risk)

**Weakness.** Restoring the 380k-chunk index takes 66 s to 6 min against a 29 s budget ([#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690)). That one index is the target of all 14 public search queries, so its failures cap best-mode R@10 at 0.467. The chunk and BM25 rebuild is still on the load path: the 2026-06-03 out-of-core analysis lists BM25 posting lists as "heap, not on disk (rebuilt), not evictable" ([research doc](out-of-core-indexes-2026-06-03.md)), and `crates/trusty-search/CLAUDE.md:1718` still describes idle eviction of the BM25 corpus with a rehydrate. BM25 is a custom in-memory inverted index, not tantivy ([research doc](bm25-memory-2026-05-28.md)). The share of restore time spent in the BM25 build is unmeasured; [PR #13404](https://github.com/bobmatnyc/trusty-tools/pull/13404) asked for that split, and this candidate depends on it.

**Technique.** Store posting lists in a file that is opened with mmap and read through the page cache, so a restore opens the file and does not rebuild. Tantivy documents this model: readers need little anonymous memory and loading an index is as fast as mapping its files ([tantivy architecture](https://docs.rs/crate/tantivy/0.22.0/source/ARCHITECTURE.md)). Tantivy favours batch updates over single-document writes ([same source](https://docs.rs/crate/tantivy/0.22.0/source/ARCHITECTURE.md)), which suits the reindex path but needs a delta layer for the file watcher. The `bm25x` crate offers incremental updates with mmap postings, with self-reported benchmarks ([bm25x](https://docs.rs/crate/bm25x/0.1.4)). No independent cold-start comparison was found against an in-memory rebuild.

**Touches.** `crates/trusty-common/src/bm25.rs`, `crates/trusty-search/src/core/bm25.rs`, `core/indexer/persist.rs` (`refill_bm25`, line 335), the lazy-load restore in `service/lazy_loader/`.

**Effect and measurement.** Expected: restore time falls by the BM25-build share; resident memory falls by the `doc_terms` copy; page-fault cost rises under memory pressure (the 2026-06 doc warns that mmap paths degrade under pressure). Measure first with the `rehydrate cost` log line from [PR #13404](https://github.com/bobmatnyc/trusty-tools/pull/13404). Then compare restore wall time and `health_rss_mb` on the 380k-chunk index, using the remote Linux lane `scripts/search_checkup_remote.sh` ([PR #12814](https://github.com/bobmatnyc/trusty-tools/pull/12814)). Gate on BM25 results identical before and after (the [#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193) acceptance criterion).

**Existing issue.** Not tracked as a design. [#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193) targets the query path, not the file format; [#329](https://github.com/bobmatnyc/trusty-tools/issues/329) and [#340](https://github.com/bobmatnyc/trusty-tools/issues/340) (closed) trimmed BM25 memory but kept it in heap. Searched: "tantivy", "persist BM25 postings". New here: moving the structure to disk.

## Ordering and dependencies

Candidates 1 and 2 need no daemon code and can start at once. Candidate 3 waits for candidate 1's stage data. Candidate 4 waits for [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407) to [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409). Candidate 5 waits for the restore-stage split and should follow the residency decision in [#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690).

## Caveats

- Every latency figure is from a loaded Mac and is not comparable to the idle baseline (L1 7 to 20 against an idle gate of 2).
- The search remote Linux lane has no run on file; there is no idle-host search number newer than 2026-10-22.
- The 12-17 R2 memory sampler failed ("no reply from the daemon") and the search sampler stopped early on load, so the newest sampler files hold 2 good search samples and none for memory.
- The query count versus row count question is answered from the golden files, not from tm-dogfood's notes.

## Coverage

One file covers both crates this cycle. The trusty-memory research README points here.
