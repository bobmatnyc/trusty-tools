# #9801 slice 1 parity corpus

Goldens for `tests/parity_usage.rs`, `tests/parity_usage_format.rs`
(the `plan` and `summary` text, #12030 P3c1) and
`tests/parity_usage_capture.rs` (`/usage` capture parsing, #12030 P3c2): the usage step (`usage.py`'s poller
path and `fleet-poll.py`'s `usage_alerts` wrapper) and `notify_macos`.
Every file here except this README, `regen_9801.py` and
`python_tests_9801.txt` is written by `regen_9801.py`, which runs the
Architect prototype's Python. Do not edit them by hand, and never regenerate
them from the Rust.

Baseline (#12030 P3c0, a new baseline under AC-F): the prototype's `scripts/`
at the P3 freeze, Architect commit 2088d57a4b. Slice 1 used 0d1ef3b, where
`usage.py` was unchanged since 76a5a12. `fleet-poll.py`'s `usage_alerts`
wrapper, `alert`, `log` and `notify_macos` are the same at both commits, so
only `usage.py` moves the goldens.

`regen_9801.py` loads `usage.py` and `fleet-poll.py` read-only (`-B`, `-I`,
`sys.dont_write_bytecode`). It points the ledger, statusline cache,
claude.json, inbox and `poll.log` at a system tempdir before the import. The
probe launcher is always a fake, so no `usage-probe.sh` runs and no pane is
touched. `subprocess.run` is replaced while `notify_macos` runs, so no
notification is sent.

## Regenerate

From the repository root, with `<prototype-dir>` the prototype's `scripts/`
at 2088d57a4b (for example `git -C <architect> archive 2088d57a4b scripts |
tar -x -C <dir>`, which leaves the Architect checkout untouched):

```bash
python3 -B -I crates/trusty-architect/tests/fixtures/9801/regen_9801.py <prototype-dir>
git diff --exit-code crates/trusty-architect/tests/fixtures/9801
```

## Files

| File | Python call | `json.dumps` form |
|---|---|---|
| `corpus_9801.json` | inputs | `indent=1` |
| `usage_alerts.jsonl` | `usage.usage_alerts(rows, now, current)` | `ensure_ascii=False` |
| `plan.jsonl` | `usage.plan(rows, now, current)`, with its `runway` | `ensure_ascii=False` |
| `usage_rows.jsonl` | `fleet_poll.usage_alerts(...)`: the alert rows and the `poll.log` lines | `ensure_ascii=False` |
| `effective.jsonl` | `usage.effective(rec, now)` | default |
| `project.jsonl` | `usage.project(rows, account, now, kind)` | default |
| `cache.jsonl` | `usage.read_cache(now)` over a file with a set mtime | `ensure_ascii=False` |
| `poll_step.jsonl` | `usage.poll_step(...)` per step: state, probe launches, alerts, ledger bytes | `ensure_ascii=False, sort_keys=True` |
| `display.jsonl` | `usage._dur`, `usage._in`, `usage._reset_text` | `ensure_ascii=False` |
| `record.jsonl` | `usage.record_reading(...)`: the record, the ledger bytes after it, the stderr line | `ensure_ascii=False` |
| `format.jsonl` | `usage.format_plan(usage.plan(rows, now, current))` and `usage.format_summary(rows, now, current)` for every `alerts` and `format` case (#12030 P3c1) | `ensure_ascii=False` |
| `reset.jsonl` | `usage.iso(usage.parse_reset(text, captured))` (#12030 P3c2) | `ensure_ascii=False` |
| `capture.jsonl` | `usage.parse_usage_capture(text, captured)` (#12030 P3c2) | `ensure_ascii=False, sort_keys=True` |
| `notify.jsonl` | `fleet_poll.notify_macos(title, message)`: the argv and keyword arguments | `ensure_ascii=False` |
| `rulings.jsonl` | for each ruled case, what the prototype does | `ensure_ascii=False, sort_keys=True` |
| `python_tests_9801.txt` | hand-written: the `test_usage.py` tests ported by name, and the ones left out | |

A golden `{"raises": "<class>"}` row requires the Rust to return an error;
the Python class name is not compared.

## Divergences from the prototype

Each one is a named ruling in `rulings.jsonl`;
`every_divergence_from_the_prototype_is_named` fails on a new one.

- `failed_launch_is_not_a_probe` (Fail-Open Check): the prototype records
  `last_probe` and `tries` before `usage-probe.sh` starts, so a launch that
  fails counts as a probe, and the raise loses that cycle's usage alerts. The
  port records the probe only after a successful launch, logs `usage probe
  ERROR`, and keeps the alerts. Test: `tests/steps_fail_open.rs`.
- `notify_failure_is_logged`: the prototype logs a spawn failure or timeout
  and ignores a non-zero `osascript` exit. The port logs all three as `notify
  ERROR`; none changes poller state, and none is retried.
- `weekly_models_keys_sorted` (#12030 P3c1): `format_summary` prints a
  reading's `weekly_models` as Python's `repr`. The port reads the ledger
  with `serde_json`, which keeps object keys sorted, so `models {…}` lists
  the keys sorted where the prototype keeps the line's order. Only a reading
  with two or more model keys out of order differs. Test:
  `summary_prints_weekly_models_keys_sorted` (`tests/parity_usage_format.rs`).
- `huge_integral_percent_refused` (#12030 P3c2): `parse_usage_capture`
  turns an integral percent into an `int`, which Python keeps at any size.
  The port refuses a percent at or past 2^63 with an error rather than round
  it; no real `/usage` screen shows one. Test:
  `huge_integral_percent_is_refused` (`tests/parity_usage_capture.rs`).
  `capture.jsonl` is written with `sort_keys`, and the port's
  `weekly_models` is key-sorted, so `weekly_models_keys_sorted` covers the
  capture's key order too.
- Inherited from P3b's `Zone`, no capture golden differs: zone data IANA
  2024a, no transitions after 2099, case-sensitive keys (a lowercase
  `(america/new_york)` that host zoneinfo opens on a case-insensitive file
  system is `UnknownZone` here).
- Not a ruling (no golden differs): the port reads a non-number `pct5h` as
  no 5h figure in `effective`, where the prototype keeps the value. Nothing
  reads the 5h percent as a number since fad85e6a7a, so no output differs
  (`non_numeric_percent`).
- Retired: `burn_rate_empty_run_is_no_rate` (slice 1). The prototype returns
  no rate itself since 21ff48cf5b, so `regen_9801.py` applies no patch.

## Changed goldens (#12030 P3c0)

Regenerated from 2088d57a4b against the slice 1 goldens (0d1ef3b). Each
change is attributed by regenerating at every `usage.py` commit between
76a5a120ba and the freeze in turn and noting the commit at which the row
changes. 7977b6d60d (`EMAIL_RE`, the ingest CLI) changes no golden.

What each commit changes:

- 21ff48cf5b: `burn_rate` returns no rate when no sample lies in the span.
- fad85e6a7a: no 5h trigger, gate or alert. `5h-exhaust:` alerts and
  `5-hour` triggers are gone; an account with a full 5h window can be the
  next account; `5h window at N%` skips are gone; a non-number `pct5h` no
  longer raises.
- 653462c481: detail text gives times relative to `now` (`resets in 39 h`,
  `switch within 1 h`, `projected to reach 100% in ~1 h`); fingerprints keep
  ISO times. A short or shallow burn run widens to the whole span.
- 1da5afcd92: `_reset_text` (`reset passed`).
- 45a62e8470: `record_reading` refuses a carried-over reading (stderr line,
  no write); `read_ledger` skips `invalid` rows.

| File | Rows | Commit(s) |
|---|---|---|
| `usage_alerts.jsonl`, `usage_rows.jsonl` | `week_thresholds_and_cutover`, `five_hour_exhaustion`, `five_hour_far`, `limit_reached_means_now`, `float_percents`, `winter_est_times`, `dst_start_boundary`, `dst_end_boundary`, `offset_timestamps` | fad85e6a7a, 653462c481 |
| `usage_alerts.jsonl`, `usage_rows.jsonl` | `float_limit_reached`, `no_eligible_account`, `null_reset_exhaustion`, `non_numeric_percent`, `tiny_rate_overflows` | fad85e6a7a |
| `usage_alerts.jsonl`, `usage_rows.jsonl` | `other_account_over_48h_old`, `current_5h_reading_over_3h_old` | 653462c481 |
| `plan.jsonl` | `week_thresholds_and_cutover`, `limit_reached_means_now`, `float_percents`, `other_account_over_48h_old`, `winter_est_times`, `dst_start_boundary`, `dst_end_boundary`, `offset_timestamps` | fad85e6a7a, 653462c481 |
| `plan.jsonl` | `five_hour_exhaustion`, `five_hour_far`, `healthy_no_cutover`, `float_limit_reached`, `no_eligible_account`, `null_reset_exhaustion`, `non_numeric_percent`, `tiny_rate_overflows` | fad85e6a7a |
| `project.jsonl` | `gap_breaks_run` (now a rate: the 7.6 h pair spans over an hour) | 653462c481 |
| `project.jsonl` | new: `short_run_widens`, `short_run_nothing_wider`, `short_run_rise_of_three_kept`, `short_run_widen_skips_other_window` | 653462c481 |
| `poll_step.jsonl` | `cache_sample_recorded_once` (both steps), `carry_over_after_login`, `crlf_ledger_lines` | 653462c481 |
| `poll_step.jsonl` | `alerts_from_the_ledger` | fad85e6a7a, 653462c481 |
| `poll_step.jsonl` | new: `carry_over_pct_and_reset` (refused, no write) | 45a62e8470; text 653462c481 |
| `poll_step.jsonl` | new: `invalid_rows_skipped` | 45a62e8470; text fad85e6a7a, 653462c481 |
| `rulings.jsonl` | removed: the four `burn_rate_empty_run_is_no_rate` rows | 21ff48cf5b |
| `display.jsonl` | new file: `_dur` and `_in` rows | 653462c481 |
| `display.jsonl` | new file: `_reset_text` rows | 1da5afcd92 |
| `record.jsonl` | new file: `refused_*` rows, `invalid_row_is_not_the_previous` | 45a62e8470 |
| `record.jsonl` | new file: `kept_*`, `unchanged_within_write_every`, `force_rewrites_unchanged` (the refusal's boundaries and the write rule, unchanged since 76a5a120ba) | 45a62e8470 boundaries |
| `record.jsonl` | new: `kept_reading_week_null` (the reading's `pctwk` is null), `kept_previous_reset_empty` (the previous row's `resetwk` is `""`): the refusal's early returns | 45a62e8470 |
| `corpus_9801.json` | inputs only: the new `project`, `poll`, `display` and `record` cases | (generator) |

Unchanged: `effective.jsonl`, `cache.jsonl`, `notify.jsonl`; in
`usage_alerts.jsonl` and `usage_rows.jsonl` the rows `healthy_no_cutover`,
`current_not_in_ledger`, `inferred_windows`, `bad_timestamp`; in `plan.jsonl`
the rows `current_not_in_ledger`, `current_5h_reading_over_3h_old`,
`inferred_windows`, `bad_timestamp`; every other `poll_step.jsonl` row.
