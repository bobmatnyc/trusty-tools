# Memory and search techniques review, 2026-12-31 (draft)

Routine R5, tracker [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742) (opened 2026-12-05). Drafted 2026-12-31 for the review due 2027-01-15T14:00Z. It covers Trusty Memory and Trusty Search.

The written definition used is the [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742) body (created 2026-12-05): "Techniques review every 28 days from 2026-12-18 14:00Z: at most 5 candidates, simplest first." The format follows [the 2026-12-18 review](techniques-review-2026-12-18.md).

Document review only. No benchmark, build, timed query or daemon change was run. Sources are files in the repository and issue records read on 2026-12-31. Code statements are from `origin/main` at `dc2b260079`.

## Summary

Four candidates, simplest first.

1. Record every stage timing per query in the drift harness (S). Carried over.
2. Move the HNSW traversal off the async worker, and warm the mapped graph before the first query (S to M). New here.
3. Gate the ripgrep content-scan lane in hybrid search (S to M). Carried over.
4. Rerank the top 20 hybrid hits with a small cross-encoder (M to L). Carried over, still blocked.

Two candidates of 2026-12-18 left the list: the memory BM25 A/B was overtaken by a benchmark, and on-disk BM25 postings by the decision to move file search to Tantivy ([#14194](https://github.com/bobmatnyc/trusty-tools/issues/14194), opened 2026-12-24).

No checkup summary newer than 2026-12-12 is committed under `docs/trusty-search/perf/` or `docs/trusty-memory/perf/`. No result here was measured on trusty-search 1.2.4 (git tag `trusty-search-v1.2.4`, 2026-12-31).

## Measured baseline

| Metric | 11-16 baseline | 12-18 | Source |
|---|---|---|---|
| Search best-mode R@10 | 0.833 | 0.467 | 2026-12-18 review |
| Search best-mode p95 | 41 ms | 213 ms | same |
| Search as-called R@10 | 0.50 | 0.467 | same |
| Search as-called p95 | 42 ms | 1559 ms | same |
| Memory R@10 / MRR / p95 | 0.857 / 0.755 / 6 ms | 0.857 / 0.743 / 4 ms | same |

The 12-18 run used trusty-search 1.2.3 and trusty-memory 1.1.4 on a loaded development Mac. Its search recall loss came from one parked large index. With that index excluded, a run the same day gave best-mode R@10 0.875 and p95 133 ms, so a p95 regression against the baseline remained ([#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690), comment of 2026-12-18). That R@10 of 0.875 came from private queries only. It is not directly comparable with the baseline.

The last committed checkup, 2026-12-12, gave best-mode R@10 0.40 with degraded share 0.73, and memory R@10 0.857 with p95 10 ms under host load ([search](../perf/2026-12-12-checkup.md), [memory](../../trusty-memory/perf/2026-12-12-checkup.md)). Its dream verdict was vacuous: the pass created and evicted nothing.

Newer observations:

- Loads of one index of about 380,000 chunks took 108 s and 77 s; most earlier loads took 31 to 41 s ([#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690), comment of 2026-12-19).
- A rehydrate of 102,400 chunks in a sandbox took 3374 ms, of which BM25 build 2401 ms, entities 548 ms and chunk scan 383 ms ([#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193), comment of 2026-12-20).
- A first query on a 208,599-chunk index after 128 idle minutes ended in `query_timeout` at 34.0 s; the repeat took 1.09 s. Host load was 23 ([#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193), comment of 2026-12-24).
- On large indexes, a successful mapped-graph traversal had p50 3.7 s and p95 26.7 s; the heap graph had p50 1.0 s. These are searches with chunks still loaded, logged since 12-06 ([#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193), comment of 2026-12-24).
- 16 searches were cancelled in the fusion stage after 31 to 79 s, against a 30 s limit; 15 were the first query on the index after a long idle time ([#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108), comment of 2026-12-26, logs of 12-19 to 12-26).
- The 2027-01-01 drift run used trusty-search 1.2.3 ([#11964 comment](https://github.com/bobmatnyc/trusty-tools/issues/11964#issuecomment-8287427207)). Best-mode R@10 was 0.867. Best-mode p95 was 153 and 180 ms, against 41 ms at baseline.

## The 2026-12-18 candidates

| Candidate | State on 2026-12-31 | Evidence |
|---|---|---|
| 1. Stage timings in the drift harness | Not done | `scripts/drift_test_mem_search.py:109` still reads only `embed_ms`. Kept as candidate 1. |
| 2. Memory BM25 A/B | Overtaken | A benchmark compared vector-only, exact lookup and hybrid with a compact BM25 index ([#14208](https://github.com/bobmatnyc/trusty-tools/issues/14208), comment of 2026-12-26). See below. |
| 3. Gate the ripgrep lane | Not done | `ripgrep_fallback: true` is still the default (`crates/trusty-search/src/core/indexer/search/lexical_lane.rs:39`). Kept as candidate 3. |
| 4. Cross-encoder rerank | Not done | [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407), [#13408](https://github.com/bobmatnyc/trusty-tools/issues/13408) and [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409) are open (state read 2026-12-31). Kept as candidate 4. |
| 5. Persist BM25 postings | Overtaken | File search moves to Tantivy, design first ([#14194](https://github.com/bobmatnyc/trusty-tools/issues/14194), opened 2026-12-24). |

### Memory BM25: benchmark result

The run was valid, and by limits fixed before it, neither exact lookup nor the text index may be turned on yet ([#14208](https://github.com/bobmatnyc/trusty-tools/issues/14208), comment of 2026-12-26). Exact lookup found numbers and names held by one memory far more often than vector-only search, left meaning-only result lists unchanged, and added 1.6 ms (10,000 drawers) to 4.4 ms (20,000) of warm p95. Hybrid with exact lookup gained on rare words, lost first places on meaning questions, and missed the cold-start limit clearly.

The benchmarked exact-lookup arm was test code, not the shipped code. Exact lookup merged off by default ([#14232](https://github.com/bobmatnyc/trusty-tools/issues/14232), comment of 2026-12-25; PR [#14277](https://github.com/bobmatnyc/trusty-tools/issues/14277)). The design is in [the hybrid recall design](../../research/2026-12-24-trusty-memory-hybrid-recall-design.md). This review proposes no further memory candidate: the open steps are decisions on the limits and a run with the shipped code.

### Tantivy: what is known

A second trial on 402,528 chunks, live service unchanged, found known-item recall equal and index load of about 4 s against 15 s with the index file cached; one uncached start loaded in 17 s ([#14194](https://github.com/bobmatnyc/trusty-tools/issues/14194), comment of 2026-12-28). The ranking changes against today's word lane ([#14194](https://github.com/bobmatnyc/trusty-tools/issues/14194), comment of 2026-12-24).

## Candidates

### 1. Record every stage timing per query in the drift harness (S, low risk)

**Weakness.** The harness cannot say where search time goes. On 12-16 the as-called lane had p95 4613 ms and the best-mode lane 194 ms on the same queries, and `embed_ms` did not explain the gap (2026-12-18 review). [#11964](https://github.com/bobmatnyc/trusty-tools/issues/11964) is open (state read 2026-12-31).

**Technique.** Store the whole `meta.timings` object per query and add per-stage p50 and p95 to the summary. No daemon change.

**Touches.** `scripts/drift_test_mem_search.py`, `scripts/drift_mem_core.py`.

**Measurement.** The next daily drift row carries stage columns, and the gap between the two lanes is assigned to a stage.

### 2. Move the HNSW traversal off the async worker, and warm the mapped graph (S to M, medium risk)

**Weakness.** A cold first query can run past its 30 s limit ([#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108), comment of 2026-12-26). That comment places 16 cancelled searches in the fusion stage. It names chunk-text reads from redb after a pause as the likely cause. That cause is not proven. The analysis of one 34.0 s case found the chunks loaded and the vector lane walking a cold mapped graph. That `index.search` blocks an async worker was read from code; that the walk caused the time was inferred, because timeout lines carry no stage times ([#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193), comment of 2026-12-24).

**Technique.** `index.search` is still called directly inside the async function (`crates/trusty-search/src/core/store/usearch_impl.rs:121`). Two steps, measured separately:

1. Run the traversal on the blocking pool, so the query deadline can fire. This frees the worker; it does not stop a traversal already running.
2. After a load or a long idle time, touch the mapped graph pages in the background (an `madvise` read-ahead hint or a warm-up query).

**Touches.** `crates/trusty-search/src/core/store/usearch_impl.rs` and the lazy-load path. The read lock and the slot held around the traversal must stay valid on the blocking thread.

**Measurement.** On a sandbox with a cold mapped graph of a large index: the reply arrives within the limit, and `traverse` time of the first query before and after warming. The gain is unmeasured. Read-ahead costs resident memory and disk reads.

**Existing issue.** The symptom is tracked in [#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108) and [#10193](https://github.com/bobmatnyc/trusty-tools/issues/10193) (states read 2026-12-31). [#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108) has no target yet (comment of 2026-12-29).

### 3. Gate the ripgrep content-scan lane in hybrid search (S to M, medium risk)

**Weakness.** The only committed per-mode search file is `docs/trusty-search/perf/2026-10-22-0.61.0-mac-p0.json` (2026-10-22). On `i01`, every call with the lane on was slower than every call with it off. On `i02`, the median was higher with the lane on, but the ranges overlap. On `i03`, the median was lower with the lane on. That is version 0.61.0, three or four samples, marked indicative only. Its share of current p95 is unknown.

**Technique.** Run the scan only for literal queries, or when the BM25 lane is degraded or returns too few hits.

**Touches.** `core/indexer/search/lexical_lane.rs`, `core/indexer/search/mod.rs`.

**Measurement.** Decide after candidate 1 shows `ripgrep_ms` per query. No drop in best-mode R@10 or in exact-literal hits. Re-read this candidate against the Tantivy design ([#14194](https://github.com/bobmatnyc/trusty-tools/issues/14194), comment of 2026-12-24), which changes the word lane.

### 4. Rerank the top 20 hybrid hits with a small cross-encoder (M to L, medium risk)

**Weakness.** Correct targets reach the top 10 but often not first place: best-mode MRR 0.660 against R@10 0.867 ([2026-12-12 checkup](../perf/2026-12-12-checkup.md), the 12-11 row).

**Technique.** As described on 2026-12-18: a small ONNX cross-encoder, opt-in, over the fused top 20. External figures and links are in that review. Quality on this corpus is unmeasured.

**Blocked by.** [#13407](https://github.com/bobmatnyc/trusty-tools/issues/13407), [#13408](https://github.com/bobmatnyc/trusty-tools/issues/13408), [#13409](https://github.com/bobmatnyc/trusty-tools/issues/13409) (all open, state read 2026-12-31), which are cheaper and may close part of the gap. Ranking also changed on 2026-12-29 ([#14633](https://github.com/bobmatnyc/trusty-tools/issues/14633), merged that day) and will change with Tantivy, so the MRR baseline needs a new run first.

**Measurement.** Best-mode MRR up with R@10 not lower, and added p95 under 50 ms.

## Already tracked, so not a candidate

- Residency of the large index: [#13690](https://github.com/bobmatnyc/trusty-tools/issues/13690), open (comment of 2026-12-19).
- Load stages on a cold start: [#14256](https://github.com/bobmatnyc/trusty-tools/issues/14256), open. A cold-cache run is still owed (comment of 2026-12-29).
- A search with a large `top_k` can run for minutes past the deadline: [#14586](https://github.com/bobmatnyc/trusty-tools/issues/14586), open (opened 2026-12-28). The issue suspects the MMR rerank step. That is a hypothesis from code and timing.
- Word matches lost without a warning: [#14425](https://github.com/bobmatnyc/trusty-tools/issues/14425) (opened 2026-12-26), [#14498](https://github.com/bobmatnyc/trusty-tools/issues/14498) (opened 2026-12-27), open.
- Seeded stale and duplicate set for the memory dream verdict: a scope item of [#12742](https://github.com/bobmatnyc/trusty-tools/issues/12742), not built (comment of 2026-12-24).

## Ordering

Candidate 1 can start at once. Candidate 2 step 1 does not depend on it. Candidate 3 waits for candidate 1 and the Tantivy design. Candidate 4 waits for the three ranking issues and a new baseline.

## Limits of this review

- The evidence is old for a review due 2027-01-15. Re-check issue states and add any newer checkup before publishing.
- Latency figures come from loaded or mixed-build hosts and are not comparable with an idle baseline.
- No idle-host search result from the remote Linux lane (PR [#12814](https://github.com/bobmatnyc/trusty-tools/issues/12814), merged 2026-12-06) is committed under `docs/trusty-search/perf/`.
