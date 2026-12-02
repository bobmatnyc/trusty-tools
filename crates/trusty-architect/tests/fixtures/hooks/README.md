# Per-turn hook goldens (#12291 W3c-1)

Goldens for `tests/hooks_parity.rs`, the parity test of `src/hooks/`.

- `gen.py` runs `dash-footer-stop.py` and `ilio-start.py` from the W3c
  baseline `703709e56f` (one baseline for both W3c slices, in `FREEZES`;
  re-recorded from the P3 freeze `2088d57a4b` with identical cases) as
  subprocesses on synthetic worlds, and writes `golden.json`: per case the
  stdin, the transcript, the store files, the environment, stdout and the exit
  code.
- Placeholders: `<W>` is the world directory, `<REPO>` the frozen checkout,
  `<CHAT>` the owner chat prefix without its trailing space. `gen.py` reads the
  prefix from the frozen script, so no owner name is written here; the Rust
  test substitutes a synthetic one.
- `transcript-bad-utf8` writes its transcript as bytes (an invalid UTF-8 line);
  `golden.json` records it as `null` and the Rust test writes the same bytes.

Regenerate: `python3 -I gen.py <architect checkout> 703709e56f > golden.json`.

## W3c-2 (#12291): `ilio-stop.py`, `pending_hook_dedupe.py`

Goldens for `tests/hooks_w3c2_parity.rs`.

- `gen_w3c2.py` runs `ilio-stop.py`'s `main()` and the functions of
  `pending_hook_dedupe.py` in process at the Architect checkout commit
  `703709e56f`, the W3c baseline (the P3 freeze predates the shared
  `NON_OWNER` and the current `owner_prompt`). `ilio.apply_block` and the
  sibling modules `build_output` reads are fakes each case describes, and the
  clock is fixed, so nothing live is read or written.
- Placeholders: `<W>` is the world directory; `<OWNER>` the owner's name in
  the reminders line, read from the script, never written here.
- Ids are synthetic `aq-` ids.

Regenerate: `python3 -I gen_w3c2.py <architect checkout> 703709e56f > golden_w3c2.json`.

## W3c-4 (#12291): hook latency, AC3 of #12034

AC3: "Hook latency stays under today's shell start time, measured and recorded;
a slow run does not delay the Stop hook past the budget." #12034 names no place
for the record, so it sits here beside the goldens the harness reads.

- `latency.py` times each hook on one golden case, the same input for both
  implementations: `footer-absent`, `start-session`, `prose-poll` and the
  empty dedupe build. The Python is `scripts/` exported with `git archive` into
  a temp checkout, run through a wrapper shaped like today's `.sh`; the Rust is
  the release `trusty-architect-hooks`. Every run gets a fresh world and starts
  under `env -i` with only `PATH`, `HOME=<root>/home` and the case's variables.
- Today's shell start is the same wrapper exec'ing `python3 -c ''`. The gate is
  Rust warm p95 under the shell-start p50 for every hook, plus the slow run: a
  per-PM ledger and a `tmux` that never answers, so the pane lookup hits its
  5 s bound, must end inside the 10 s Stop hook `timeout`.
- The cold run is not gated. The first exec of a new binary pays the macOS
  executable scan once (175.4 ms in the first measurement below; 37.3 ms on the
  second, already-scanned binary), as the first Python run pays its bytecode
  compile.
- `pending-hook-dedupe`: the Rust sources are no-ops until the cutover, so its
  Rust time is a lower bound; the Python reads its empty export.

Run: `env -i PATH=/opt/homebrew/bin:/usr/bin:/bin HOME=/tmp/aq-w3c4/home python3 -I latency.py <release hooks binary> <architect checkout> <commit> /tmp/aq-w3c4 50`

Result, 2026-12-02, Apple M4 Max, macOS 26.6.2, Python 3.14.8, load ~10,
Architect `scripts/` at `ddfe7841ee`, binary built from `cad5e31993`. 50 warm
runs plus 1 cold per cell, ms:

| hook | impl | cold | p50 | p95 | max |
|---|---|---:|---:|---:|---:|
| shell start (reference) | sh + python3 | 25.0 | 24.1 | 28.6 | 34.9 |
| dash-footer-stop | rust | 37.3 | 6.3 | 6.9 | 8.3 |
| dash-footer-stop | python | 95.0 | 52.6 | 55.9 | 57.4 |
| ilio-start | rust | 6.6 | 6.4 | 7.3 | 7.6 |
| ilio-start | python | 37.5 | 38.6 | 41.3 | 46.9 |
| ilio-stop | rust | 6.5 | 6.7 | 10.1 | 25.6 |
| ilio-stop | python | 50.7 | 48.2 | 54.1 | 59.6 |
| pending-hook-dedupe | rust | 6.8 | 6.8 | 7.7 | 9.0 |
| pending-hook-dedupe | python | 58.1 | 42.4 | 45.8 | 52.7 |

Slow run, `ilio-stop`, 3 runs: Rust max 5018.1 ms; Python max 10060.6 ms. The
Python time is two 5 s tmux bounds back to back, so today's script ends past
the 10 s Stop hook timeout. Verdict: PASS. Every output matched.
