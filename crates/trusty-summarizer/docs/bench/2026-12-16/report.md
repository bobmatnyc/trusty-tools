# trusty-summarizer benchmark, 2026-12-16

Question: does reading through the summarizer save time and tokens against putting the whole document in the prompt, and from what size?

## Setup

- Tool: installed `trusty-summarizer` 0.2.0 (sha256 `44a3c160…ffc1`, converter xberg-1.3.10). No config file, so the summary is the default `extractive-tf` (no model call, 0 tokens) and the outline is the plain one. Nothing was built or changed.
- Reader: GLM 5.3 Flash on Atlas Cloud (`atlas-glm53-flash`, `reasoning_effort = low`, temperature 0). The November harness modules (`measure/qa.py`, `measure/clients.py`) ran unchanged.
- Arm A: the whole converted text plus the question. Arm C: summary + plain outline, then the model chooses `READ a-b` or `FIND <term>` (prompt v3, at most 6 requests). Arm N (control): the question with no document.
- Documents: 19 public, natural documents, none from the November sets: IETF RFCs (text, and converted to PDF with cupsfilter, DOCX and PPTX with pandoc), five arXiv/whitepaper PDFs. 1.6k to 126k estimated tokens. 96 questions (4 to 6 per document), 25 of them with the answer in the last fifth. Questions and keys were written and checked against the converted text before any model call: `questions.json` (66 questions, 13 documents, sha256 in `questions.sha256`, frozen 11:31Z) and `questions2.json` (30 questions, 6 small documents added after the first runs to resolve the 1k to 10k range, frozen 12:29Z, before any call on those documents). XLSX is not covered: 0.2.0 has XLSX off.
- Every question ran 3 times (temperature 0, so the runs are timing repeats, not independent accuracy samples): 288 answers per arm.
- Time counts only runs with the 1-minute load under 16 at start and end (load recorded per row; QA rows: 9.3 to 16.0, 484 of 576 rows; CLI: 721 of 722 runs). Spend: **$1.25 of $5.00**, ledger `ledger.jsonl` (reservation written before each call, replaced by provider usage). The ledger total is tokens at list price ($0.15 in, $0.50 out per Mtok): the plan bills points.
- Limits: one reader, 96 questions, public documents the reader may know (arm N answered 49 of 96 with no document), the harness protocol is not a real agent loop. The file hashes and ledger times show the questions were frozen before the first paid call.

## Results

Marks: **M** measured, **E** estimated.

| | A (whole text) | C (summary + outline + READ/FIND) |
|---|---|---|
| Correct, 96 distinct questions (reviewed) | 96/96 | 93/96 |
| Correct, 288 answers | 288/288 | 280/288 |
| Tokens per question, in+out (M) | 25,275 | 3,123 (-88%) |
| USD per question at list price (E) | 0.00379 | 0.00048 |
| Model turns per question (M) | 1.0 | 2.2 (68 of 96 made one request; 11 none) |
| End-to-end seconds per question, p50 / p95 (M, n=239 / 245) | 1.45 / 6.04 | 2.13 / 6.49 |

Review: one string-match miss was correct ("4.2MB" for key 4.2, `bitcoin-q3`). C misses: `rfc6749-q5` ("D. Hardt" for Recordon), `gpt3-q2` ("410 billion" for 570GB), `rfc3849-q2` ("IPv6 address registry" for APNIC); `llama2-q5` failed in one of three runs. All three C misses stayed wrong in all runs. By answer position (96 distinct questions): A 27/27 first third, 44/44 middle, 25/25 last fifth; C 25/27, 44/44, 24/25. Position did not separate the arms; the C misses are not tied to depth.

Quoted lines (C): the lines or find hits served to the model held the key in 247 of 288 answers; then 246 were correct. In the other 41, 34 were correct anyway (answered from summary/outline or from what the model knows) and 7 wrong. So a correct C answer is not proof the quoted text holds it: 9 of the 12 such answers in the first run are questions arm N also gets right with no document.

By size (tokens_est band; token numbers M, pooled over runs):

| band | docs | A tok/q | C tok/q | C/A | A p50 s | C p50 s |
|---|---|---|---|---|---|---|
| <4k | 4 | 2,126 | 1,529 | 0.72 | 1.16 | 2.04 |
| 4k-12k | 7 | 5,315 | 1,552 | 0.29 | 1.24 | 2.00 |
| 12k-25k | 3 | 22,787 | 2,235 | 0.10 | 1.65 | 1.93 |
| 25k-80k | 4 | 57,270 | 6,031 | 0.11 | 2.37 | 2.69 |
| >80k | 1 | 117,911 | 11,523 | 0.10 | 2.85 | 2.76 |

Per-document rows: [`tables.md`](tables.md) (Q1). C needed a READ or FIND for 85 of 96 questions and answered 11 from the summary and outline alone.

### First read and cached read (CLI, no model; M; `timing.jsonl`)

| | n | p50 ms | p95 ms |
|---|---|---|---|
| first read, cold cache, warm server | 95 | 52.8 | 925 |
| first read, `--no-warm` | 56 | 38.2 | 845 |
| cached read | 190 | 15.7 | 50.7 |
| `read` whole text / `find` / `read` 200 lines (cached) | 95 each | 15.0 / 17.1 / 15.1 | 66 / 71 / 72 |

The p95 first read is the large laid-out PDFs: GPT-3 (64k tokens) 0.88 s and Llama 2 (73k) 1.03 s median; all other documents 18 to 250 ms. Converting is paid by arm A as well. Model-made summary (E: not the installed default): median 2.9 s per document, 2.3 to 4.2 s for 10 of 13 (`llmsum.jsonl`); two slow calls at load under 16 (12.4 s `rfc2119`, 49.7 s `rfc9110`, cause not investigated); the two 60k+ PDFs ran untimed (load crossed 16).

An earlier run (synthetic Markdown, `--no-warm`, no model, load not controlled, 7 trials; not re-measured here): miss median 17.4 to 23.4 ms, hit 14.4 to 18.0 ms for 14.5k to 60k tokens; edit 18.0 to 21.2 ms. This run's text documents of 15.8k to 126k tokens, `--no-warm`: first read 18.4 to 23.5 ms, cached 15.8 to 25.8 ms (`T2`). They agree. The earlier run also found a planted line with an exact `find`; here the model picks the query.

### Break-even and payback

- Size axis: A's provider-counted prompt tokens. C used more tokens only for the smallest document (`rfc2119`, 1.3k measured: C 1,578 vs A 1,302). Every document of 1.4k measured tokens or more was cheaper through C: -34% at 1.4k, -38% at 2.5k to 3.1k, -74% to -80% at 5k to 7k, -81% to -93% from 15k to 35k, -90% to -92% above 60k. Break-even: about 1.5k measured tokens.
- `tokens_est` (chars/4, the number the 15,000 rule uses) misreads: laid-out PDFs read 1.9 to 2.6 times too high (`rfc2119` 3,312 vs 1,294 measured), DOCX `rfc7517` 38% too low, native PDFs 7 to 17% too low. A document the rule sees as 15,000 can be 9k to 24k real tokens.
- Payback of the first summary: with the installed default the summary costs 0 tokens, so the first question pays back wherever C is cheaper (any document over ~1.5k measured tokens). With a model-made summary (E, measured creation cost 1.3k to 8.7k tokens in, ~150 out, $0.0003 to $0.0014): 3 questions at 3.4k tokens_est, 1.5 at 5.5k, 1 at 10k, under 1 above 15k; never for `rfc2119`.

### One edit (M, `edit.json`)

`rfc7519.txt` (15,760 tokens): first read miss 62 ms, repeat hit 34 ms. After changing the first sentence and one `exp` value: content hash `fecd930e…` became `e21bc286…`, cache status `miss`, a different summary (it now starts "The claims in a JWT are encoded…" instead of "JWT Claims Set A JSON object…"), tokens_est 15,760 to 15,762; the repeat was a hit on the new entry. The old cache file stays on disk, keyed by the old hash, and is not served. `find` returns the edited value.

### What the planned single read call would change (E, from the measured arms; not measured)

Rule modelled: `tokens_est <= L`: full text (arm A numbers); above L: cached summary + outline then lines on request (arm C numbers). Rows over the 96 questions:

| L | docs under L | tok/q | USD/q | correct |
|---|---|---|---|---|
| none (all C) | 0 | 3,123 | 0.00048 | 93/96 |
| 4,000 | 4 | 3,257 | 0.00050 | 94/96 |
| 5,000 | 6 | 3,472 | 0.00053 | 94/96 |
| 8,000 | 9 | 4,029 | 0.00061 | 94/96 |
| 15,000 | 11 | 4,715 | 0.00071 | 94/96 |
| all A | 19 | 25,275 | 0.00379 | 96/96 |

At 15,000 the call costs 1,592 tokens per question more than always summarizing, and 20,560 fewer than always reading in full. Under the limit it saves about 0.7 s p50 per question (A 1.2 s vs C 2.0 s below 12k). The one-call form drops the separate summarize call for large documents; turn counts of a real agent were not measured, so this run makes no claim on that.

## Recommendation: 15,000 limit

Lower it to **8,000 tokens_est**, and compute the estimate with a count that does not inflate laid-out PDFs. Between 2k and 15k measured tokens C kept equal accuracy (all 153 answers in the 4k to 25k bands correct on both arms) and cut tokens by 71% to 90%, while A is 0.3 to 0.9 s faster at p50. Dollars at GLM prices are small ($0.0002 per question between 8k and 15k), so the case is context size, not cost. The data cannot separate 5,000 from 8,000 (349 vs 905 tokens/q over always-C; 7 documents in the 4k to 12k band, one reader).

## PDFs under about 4,000 tokens read in full

Weakly supported, not contradicted. Only one PDF sits at or under 4,000 `tokens_est` (`rfc2119`, 3,312 est, 1,294 measured): reading in full cost 276 tokens less than C and ran 0.5 s faster at p50, both 5/5 correct. The next PDFs, 4,615 and 5,542 est (2.4k and 2.2k measured), already save 32% and 48% through C, but by under 1,100 tokens per question. The 4,000 cut falls in the zone where the difference is small either side; the measured break-even for PDFs is about 1.5k measured tokens, which is roughly 3,500 to 4,000 est for laid-out PDFs but about 1,500 est for native ones.

## Files

The raw data and scripts stay in the local trusty-summarizer checkout at docs/bench/2026-12-16-summarizer/ and are not part of this repository. The data directory there holds `questions.json`, `questions2.json`, `qa-rows.jsonl` (all model rows with tokens, cost, protocol, wall time, load), `timing.jsonl`, `llmsum.jsonl`, `edit.json`, `ledger.jsonl`, `tables.md` (every table; copied here as [`tables.md`](tables.md)), and logs. The scripts directory holds `freeze.py`, `bench.py`, `analyze.py`. The source documents (46 MB, in the downloads and files directories there) are git-ignored. The file names cited in this report (`questions.json`, `timing.jsonl` and so on) refer to that local data directory.

