# trusty-search performance results

This directory holds one dated JSON file per monitoring run, plus dated markdown checkup summaries (`<YYYY-MM-DD>-checkup.md`). Files are append-only: a run adds a file, and a committed file is never edited. Raw per-call series stay in the gitignored `.trusty-mpm/perf/trusty-search/`. Only the summary is committed.

File name: `<YYYY-MM-DD>-<version>-<host-class>-<pass>.json`, for example `2026-10-22-0.61.0-mac-p0.json`.

## Rank labels

Indexes appear as `i01`, `i02`, `i03`, ranked by chunk count, largest first. Private index names, ids and paths are never committed. The label-to-index map stays in the gitignored query-set file.

## Envelope fields

Top level: `schema`, `kind`, `run_id`, `utc`, `pass`, `version`, `daemon_uptime_s_at_start`, `host_load_1min`, `run_solo`, `load_note`, `daemon_rss_kb_start`, `daemon_rss_kb_end`, `sidecar_rss_kb`, `embedder`, `env_confirmation`, `indexes`, `calls_used`, `timeouts`, `client_errors`, `fallbacks`, `log_events_since_restart`.

Each entry under `indexes` (`i01`, `i02`, ...): `chunks`, `size_bytes`, `cold_probe_ms`, `cold_probe_wall_ms`, `cold_probe_state`, `warm_per_mode`, `warm_pooled`, `fallback_ripgrep_calls`, `timeouts`, `vs_baseline`.

`warm_per_mode` has one entry per search mode (`lexical`, `semantic`, `hybrid`, `hybrid_rg_off`). Each entry holds `n` and `values_ms`.

## Percentiles

Percentiles use the nearest-rank method. Below n=20 a percentile is not a stable figure, so the file lists the raw values and marks pooled figures "indicative only".

## Cadence

- A daily passive rollup of the daemon logs.
- A live pass every Monday.
- An extra pass on each release and each daemon restart.

## Comparison rules

Never compare numbers from different hosts. Compare within one host class only, and read `host_load_1min`, `run_solo` and `embedder` before reading any difference. A run whose embedder or load differs from the baseline is not a like-for-like match.

## Remote Linux checkup lane (#12742)

The fortnightly checkup's search lane runs on the remote Linux builder with one command, from a committed, clean linked worktree on the Mac:

```bash
CHECKUP_REMOTE_HOST=<ssh host of the builder> scripts/search_checkup_remote.sh
```

`CHECKUP_REMOTE_HOST` is required: the script has no default host and stops before any ssh call when it is unset or empty.

It builds trusty-search in release on the builder, indexes a copy of the paths the golden set and the suite query (`CORPUS_PATHS` in the script; the run fails if a golden path is outside it) in a sandbox daemon (`scripts/sandbox_search_daemon.sh`), runs the drift test's search lanes (public golden set only) and the `baseline_trusty_tools` suite, then stops the sandbox and removes its run directory. The summary prints to stdout and goes to `.trusty-mpm/perf/trusty-search/checkup/<UTC stamp>/summary.md` (gitignored), with the drift and envelope JSON beside it. It holds aggregates only: per-lane recall, MRR, latency percentiles, degraded and cold shares, the finding count, the test result line and the envelope rows. No query text, golden content or file path. Copy it to `docs/trusty-search/perf/<YYYY-MM-DD>-checkup.md` to commit a run. The drift numbers are never compared with the Mac baseline. Offline check of the summary: `scripts/search_checkup_remote_selftest.sh`.
