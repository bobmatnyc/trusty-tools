# Trusty Memory recall path: evidence

**Status:** research evidence for the design in [2026-12-24-trusty-memory-hybrid-recall-design.md](2026-12-24-trusty-memory-hybrid-recall-design.md)
**Issue:** [#14206](https://github.com/bobmatnyc/trusty-tools/issues/14206), epic [#14205](https://github.com/bobmatnyc/trusty-tools/issues/14205)
**Code read at:** `origin/main` `bf8499e4c6`, 2026-12-24
**Method:** code reading, read-only status calls, five ordinary recalls, two full read-only drawer lists. No build, install, restart or configuration change.

Labels: **verified** means read in code or observed in a command's output. **Inferred** means it follows from verified facts but was not observed. **Not checked** means nobody looked.

Paths are under `crates/trusty-memory/src/` unless they start with `crates/`, `docs/`, `scripts/` or `bench/`. `common/` means `crates/trusty-common/src/`. Example drawers are called A, B and C. No memory text is copied here.

## 0. What is running

| Fact | Label |
|---|---|
| The live daemon is `trusty-memory 1.1.4`, started 2026-12-23 08:51. | verified |
| The binary was built from git revision `620d0e4ee3` (2026-12-21), an ancestor of `main`. | verified (Cargo's install record) |
| `git diff 620d0e4ee3 origin/main -- crates/trusty-memory` is empty. trusty-common source is also unchanged. The code below is the code that runs. | verified |
| 1.1.4 has no tag and is not on crates.io. The newest published version is 1.1.3 (2026-12-07). | verified |
| The daemon's own `upgrade` check reports 1.1.4 as the latest available version. That does not match crates.io. | verified; cause not checked |

## 1. The recall path

1. `tm memory recall` calls the daemon method `memory_recall` over its socket. The MCP tool uses the same handler: `tools/recall_ops.rs:186`. Verified.
2. The fetch window is `2 * top_k`, so 20 for the default 10. With `min_score` it is `4 * top_k`, capped at 200: `ranking_window` in `tools/recall_rank.rs`, `candidate_window` at `tools/recall_projection.rs:177-184`. Verified.
3. The query is embedded, and the vector search asks for 3 times the window, so 60 drawers: `engine/retrieval/layers.rs:414`. Verified.
4. A second, wider search runs only when expired or withheld drawers used up slots. The limit is 1,024: `engine/retrieval/refill.rs:22-45`. Verified.
5. Each of the 60 is scored, sorted and cut to 20: `layers.rs:448-449`. Verified.
6. Always-on drawers (identity, and at most 15 essentials) are merged, and the list is cut to 20 again: `layers.rs:660-706`. An essential drawer that the vector search did not return scores importance times 0.15: `layers.rs:74`. Verified.
7. The text index adds a small bonus, if it is on: `tools/recall_ops.rs:257-261`. Verified.
8. Rulings from other palaces join: `tools/recall_ops.rs:264`. Verified.
9. Supersession is looked up for the drawers in the list at that moment: `tools/recall_ops.rs:265`. Verified.
10. `rank_and_serialize` (`tools/recall_ops.rs:392-435`) then runs, in this order: leave out superseded drawers, demote stale snapshots, apply the rulings floor, apply `min_score` and cut to `top_k`, attach the owning palace. Verified.

**Score.** `soft_cap(similarity * (0.95 + 0.05 * importance) + closet 0.15 + id 0.30)`: `layers.rs:111-136`. Similarity is one minus cosine distance: `engine/store/vector.rs:865-869`. Age demotion then multiplies by 0.5 to 1.0, Status by 0.8 and Turn by 0.7: `tools/recall_rank.rs`, `temporal_weight` and `type_factor`. A superseded drawer that is kept gets 0.5: `tools/recall_supersede.rs:67`. Verified.

**All callers of recall.** Verified by search.

| Path | Where | Text index today |
|---|---|---|
| `memory_recall` | `tools/recall_ops.rs:186` | bonus only |
| `memory_recall_deep` | `tools/recall_ops.rs:276` | bonus only |
| Chat and in-process service | `service/core_recall.rs:49` | bonus only |
| `memory_recall_all`, model ready | `tools/recall_ops.rs:542`, `service/core_recall.rs:131` | **none** |
| Rulings from other palaces | `tools/recall_rulings.rs:546-560` | bonus only |
| Any recall while the model warms up | `tools/recall_ops.rs:108-137`, `450` | text-only hits do enter |
| Health probe | `transport/methods/health.rs:818` | none |
| trusty-mpm session memory, opens the palace itself | `crates/trusty-mpm/src/core/sm/memory.rs:275,293` | none |
| trusty-mpm portfolio memory, opens the palace itself | `crates/trusty-mpm/src/daemon/manager/memory.rs:519` | none |

**Prompt hook.** Verified:

- It calls `memory_recall` and applies its own floor of 0.35: `commands/prompt_context/fetch.rs:86-91`, `mod.rs:491`.
- It keeps only `results`. A refusal, an error or a timeout gives an empty list and no message: `fetch.rs:92-98`.
- It shortens the prompt before it sends it, so a number can be lost: `mod.rs:461-464`.
- It cuts each memory to 220 characters, so a late number is not visible: `mod.rs:177`, `format.rs:327-337`.

**Where the state has no place today.** Verified:

- Chat tool `recall_memories` returns a bare list, or an error object: `chat/tools.rs:335-361`. Chat context prints one line per hit: `chat/handler.rs:53-69`.
- trusty-mpm session memory joins hit texts. An error is a debug log line in chat (`crates/trusty-mpm/src/core/sm/agent/chat.rs:203-222`) and is dropped in delegation (`agent/mod.rs:274-289`).
- No production caller of portfolio recall was found.
- The response size cap drops rows from the tail and protects only layers 0 and 1: `tools/byte_cap.rs:298-304`, `400-463`.

**Threads.** `recall_scoped` scores on the async worker, under the drawer lock (`ScoreOn::Caller`, `layers.rs:375`). Cross-palace recall joins all palaces in one task (`layers.rs:895`), so their scans would run one after another there. The drawer table is an `Arc` (`handle.rs:94`), so a scan can move to the blocking pool. Verified.

## 2. The vector backend

- Search is in process with `hnsw_rs` and cosine distance: `engine/store/hnsw_store.rs:64-76`. Verified.
- Up to 24,576 rows it scans every row exactly: `hnsw_store/exhaustive.rs:84`. The checked palace has 19,273 rows, so its search is exact. A miss there is a ranking result, not an approximation error. Verified.
- The model is all-MiniLM-L6-v2, 384 dimensions, 32-bit floats by default: `common/embedder/fast_embedder.rs:222-229`. An 8-bit variant is used when `TRUSTY_EMBEDDER_MODEL=int8` or when the default fails to load. Verified in code.
- `TRUSTY_EMBEDDER_MODEL` is unset on the live daemon, so it should run the 32-bit model. Inferred. The daemon does not report the loaded precision, and 18,612 of 19,273 stored rows record none.
- Long drawers are split into 256-token pieces, and a drawer scores by its best piece: `hnsw_store/groups.rs:118`. No drawer is waiting to be split. Verified.

## 3. Keyword handling without the text index

- Candidates come only from the vector search: `engine/retrieval/candidates.rs:121-144`. A keyword can reorder the 60. It cannot add a drawer. Verified. **This is the defect.**
- The closet boost is +0.15, once, if a query word of three or more characters is in the drawer: `candidates.rs:153-173`. Verified.
- `expand_query` adds words such as `DashMap`, `RwLock` and `HNSW` to some questions: `layers.rs:559-588`. Literals must come from the raw question. Verified.
- The id boost is +0.30, only for two- or three-character tokens that contain a digit: `engine/retrieval/id_tokens.rs:32-96`. `#5290` does not qualify. It also has a rarity gate, at most `max(2, candidates / 5)` holders, because common short words reordered ordinary questions: `id_tokens.rs:63-96`. Verified.
- Words are split on whitespace, then stripped to letters and digits: `engine/dream/helpers.rs:26-79`. `#5290's` becomes `5290s`, and `#1/#2` becomes `12`. Neither matches a query for the number. Verified.

## 4. Warm-up and failure

- While the model loads, recall returns always-on drawers plus text hits. With the text index off, the answer ignores the query and carries no warning: `recall_ops.rs:108-137`. Verified.
- Drawer rows that cannot be read are skipped when a palace opens. Only the flag `drawer_load_degraded` records it, as yes or no. Recall does not report it: `engine/retrieval/handle.rs:95-116,478-495`. Verified.
- A failed warm-up stays in the warming state: `startup_tasks.rs:117-140`. Verified.
- After warm-up, a failed query embedding is an error: `recall_ops.rs:256`. Verified.
- A text index error becomes a log line, and the caller gets a vector-only answer with no sign of it: `tools/bm25.rs:241-259`. Verified.
- During warm-up a text hit carries its raw BM25 score, which has no upper limit, next to scores between 0 and 1: `tools/bm25.rs:334-361`. Verified.

## 5. Settings on the live host

- `TRUSTY_BM25_DAEMON` is not set in the daemon's environment or in launchd, so the text index is off. Verified.
- No palace has a `bm25` directory. The live host has no snapshots to migrate. Verified.
- One rulings palace is configured through `TRUSTY_MEMORY_RULINGS_PALACES`. No other recall setting was found. Verified.

## 6. Live recalls and the "#5290" miss

Five recalls were used. Each one also raises the access count of what it returns.

| Query | Result | Label |
|---|---|---|
| `#5290` | One result contains the number: drawer B, first at 0.489. The tenth place scored 0.304. | verified |
| `#2784` | The one drawer that holds `#2784` came second at 0.467, below a drawer without the number at 0.537. | verified |
| `#13915` | The top hits looked unrelated. Containment was not checked. | verified / not checked |

Three drawers that existed at query time contain `#5290`: A, B and C. **Only B was returned.** Verified with a full read-only drawer list. (A fourth was written after the recall.)

**Which step drops A?** Each later step was checked against A's record:

| Step | Finding for A | Label |
|---|---|---|
| Vector present | yes; `palace_verify_embedded` says embedded, alias audit clean | verified |
| Expired | no expiry date | verified |
| Superseded or retired | no edge for its subject and no retirement tag | verified |
| Age or type demotion | type `Unknown`, no snapshot tag, so the factor is 1.0 | verified |
| Keyword boost | it holds the bare word `#5290`, so it would earn +0.15 | verified |
| Room | the recall had no scope, and the palace has no write-only room (`engine/excluded_rooms.rs:30`) | verified |
| Vector candidates (top 60) | the only step left | **inferred** |

A would need a similarity of only about 0.16 to beat the tenth place with its +0.15 boost. The tenth place had 0.304 with, as far as visible, no boost. So A was almost certainly not among the 60 nearest drawers. C has the same metadata. Its vector was not checked, because that call timed out.

**Cause:** the number is a passing mention in a long drawer (A has 5,380 characters, C has 6,331). The embedding describes what the text is about, and the number adds little to it. The drawer is not in the 60 nearest, so the keyword boost never sees it.

A's exact vector rank was not measured. It needs either the model run offline or a trace setting on the daemon.

**Other forms.** For `2784`, five drawers hold the number and one holds `#2784`. The form in the other four was not recorded. Verified / not checked.

**Demotion can also hide a holder.** An aged Status note with a snapshot tag gets about 0.5 times 0.8 (`tools/recall_rank.rs`, `temporal_weight`). A boosted 0.60 becomes 0.24, below the tenth place above. Verified by arithmetic from the code.

**Size of the exposure** in the checked palace, 9,443 drawers and 11.8 MB of text. Verified:

- 7,817 different `#numbers` appear. The median number is in 3 drawers, the 90th percentile in 11, the 99th in 39, the maximum in 350. 285 numbers are in more than 20 drawers.
- 8,078 different names with underscores appear; 7,840 of them are in 10 drawers or fewer.
- Drawer length: median 842 bytes, 95th percentile 3,597, maximum 29,431.
- A scan of all the text for one string took 8 ms median and 14 ms maximum in single-threaded Python, on a loaded Mac. This shows scale. It is not a benchmark: it leaves out case folding, several literals and similarity lookups.

## 7. Fusion today

- `fuse_bm25_into_recall` (`tools/bm25.rs:277-310`) adds `1 / (60 + rank + 1)`, at most 0.0164, to drawers already in the list. Text-only hits are dropped at lines 297-303. Verified.
- Its doc comment (lines 268-271) says that text-only hits are appended. The code does not do that. Verified.
- The code comment gives the cost of loading the drawer from disk as the reason. Every drawer is already in memory (`engine/retrieval/handle.rs:94`), and the warm-up path uses that at `tools/bm25.rs:334-361`. The reason no longer holds. Verified.
- So turning on today's text index would not have returned A or C. Inferred from the code.

## 8. The text index as built

**Shared core, `common/bm25.rs`.**

- `tokenize` (line 86) splits on every character that is not a letter or digit, adds camel-case and digit parts, then sorts and removes duplicates. Verified. Consequences:
  - `#5290` and `5290` are the same token `5290`. `#5290's` also gives `5290`. Issue numbers work, but `#5290` cannot be told from a plain 5290.
  - `fuse_bm25_into_recall` becomes `fuse`, `bm25`, `bm`, `25`, `into`, `recall`. No token holds the whole name, so a drawer that uses these words apart can match as well.
  - A commit hash or a version such as `v1.1.3` falls into short, common parts.
- Constants are k1 1.5 and b 0.75. Ties sort by score, then id: lines 573-577. Verified.
- The corpus cap is 50,000 documents. A new document over the cap is dropped, and one warning is logged for the whole process: lines 315-326. Verified.
- `score_query_all_with_filter` (line 511) filters before the cut, so a scoped search can stay complete. Verified.

**Memory's wrapper, `bm25_index.rs`.**

- It keeps a full copy of every text, `docs`. The snapshot is a JSON list of id and text: lines 292-323. Any index type can be rebuilt from it. Verified.
- `index_doc` (177-181) ignores a cap drop and still records the text. The coverage check reads the same map (241-270), so a dropped drawer counts as covered. **Silent miss.** Verified.
- Each write rewrites the whole snapshot at the next 100 ms flush, and copies all text in memory to do so. Verified.

**Lane, queue and repair.**

- At most 3 palaces stay loaded, with a 512 MB text budget. One lock covers all palaces and is held while one loads: `bm25_lane.rs`. Verified.
- Writes go through a queue of 256. A full queue drops the entry and marks the palace for repair: `tools/bm25.rs:132-167`. Repair runs every 300 s: `bm25_repair.rs`. Verified. A recall in between says nothing.
- Index worker failures are logged and marked for repair: `tools/bm25.rs:101-108`. Verified.
- Text changed by a background merge (`engine/dream/helpers.rs:177`) stays old in the index until repair. Verified.
- At startup a coverage sweep has 120 s per palace. A partial result is only logged: `bm25_backfill.rs`. Verified.
- Deletes are done in line and fail loudly: `tools/bm25.rs:208-224`. Verified.

**Compact prototype**, `bench/tantivy-vs-bm25/src/c1.rs` on the local branch `study/tantivy-bm25-bench`, tip `fe7c938fb6`.

- Terms are stored once and postings are 4-byte numbers. No term list is kept per document. A test compares scores bit for bit with the shared index. Verified in source; not rerun.
- Delete and update tokenize the old text again. `delete_mismatches` counts terms that were not found. Terms with no documents are never freed. Verified.
- On 138,625 Trusty Search chunks, heap went from 1,638 MB to 127 MB, without document text. This is a recorded result, not rerun. There is no figure for memory drawers.

**Smaller change `a846eca879`** (`perf/bm25-doc-terms-shrink`): four lines that release spare capacity in the shared index. It touches Trusty Search's type. It does not change ids, scores or recall quality. Verified.

**Size estimate for the checked palace.** An approximate tokenizer gives 1.38 million postings and 46,280 terms. At 4 bytes, with growth to the next power of two, postings take 8 MB. Terms and ids add a few MB. **Estimate:** compact index 10 to 15 MB, plus 12 MB of text. The shared index holds the same data in 16-byte postings plus one string per term per document. **Estimate:** 80 to 100 MB. Neither was measured.

## 9. Existing evaluations

- `crates/trusty-memory/tests/recall_eval.rs` with `testdata/recall_eval/`: 52 drawers, 32 queries, 12 supersession groups, real model checked against a fingerprint. Baseline: 27 of 32 correct at first place, and no superseded drawer above its replacement. Verified.
- It runs with the text index off. Only one query contains a number, and none tests a miss outside the candidate list. Verified. **It could not have caught this.**
- It runs in the pre-publish workflow (`.github/workflows/pre-publish.yml:637`) and in the weekly run on the build host (`scripts/perf_weekly_memory.sh`). Verified.
- `tests/recall_short_id_tokens.rs` covers "ruling e1" with set similarities. Its `at_cosine` helper can place a drawer at any similarity. Verified.
- `tests/http_recall_bm25_fusion.rs` checks the bonus only. Verified.
- Build host baseline, 2026-10-17: recall 14.6 ms p50 and 16.4 ms p95 at 20,000 drawers; 19.5 ms to embed one chunk; 16.6 ms to embed one query. `docs/trusty-memory/perf/2026-10-17-0.36.0-evo.json`. Verified. Other jobs overlapped those runs. At 20,000 drawers, about 40,000 rows if each splits in two, search uses the graph path, unlike the checked palace.

## 10. Compatibility and release

`docs/adr/0066-trusty-memory-1x-compatibility-contract.md`, verified:

- Lines 79-84: "Allowed in a 1.x minor: a new tool; a new **optional** param, whose absence gives the prior behaviour; a new response field (clients must ignore unknown fields); a new value for a string enum in a param (the tool accepts more input)."
- Lines 185-187: "**Fix exception.** A patch may correct behaviour that contradicts the documented contract; that is a fix, not a break, and needs a changelog entry that names it."
- Line 163, out of contract: "recall ranking order beyond the thresholds of the recall eval gate".

Commits that touch `crates/trusty-memory` since the 1.1.3 tag, verified:

| Commit | PR | Change | New MCP surface |
|---|---|---|---|
| `1e800eef37` | #13722 | Release files for older Linux | no |
| `49959a3266` | #13753 | `memory_list` can hide retired drawers | **yes: optional param `hide_retired`, and its echo field** |
| `1f67798510` | #13776 | An assistant's recalls return only its own palace | **yes: response field `resolved_palace`** |
| `8f600d2a90` | #13867 | Tests | no |
| `64b89343b6` | #13546 | Every recall hit names its palace | **yes: response field `palace_id`** |
| `b936bc6ea4` | #13542 | Read one drawer by id over the socket | no; socket method only |
| `8e0d193dac` | #13262 | Audit record on every removal | no new field; new error code -32008 on the socket |
| `a641e54156` | #13088 | Documentation | no |
| `2282973c3b` | #12933 | Compatibility records | no |

Three commits add MCP surface. The ADR allows that in a minor release, so the next version is **1.2.0**. Whether code -32008 can reach an MCP client was not checked.

## 11. Unknown or not checked

1. The exact vector rank of A and C.
2. The precision of the model loaded in the live daemon.
3. Memory use of either index on real drawers.
4. Whether other palaces show the same rate of misses. One palace was checked. Its database file is the largest on this machine (67 MB; the next is 26 MB).
5. The share of real queries that contain an issue number or an identifier.
6. How often the queue would overflow with the text index on. It has never run on this host.
7. Whether a palace opened by trusty-mpm itself sees writes that the daemon makes.

8. How often common mixed-case names appear. Only names with underscores were counted.
9. Whether anything besides the chat model reads the chat tool's list.

## 12. Side effects of this research

Five recalls raised access counts. One embedding check answered normally. Two more timed out at 60 s, probably because the check reads the whole palace. The daemon answered an ordinary list call in 52 ms afterwards. Nothing else on the live system changed.
