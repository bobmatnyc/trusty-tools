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

## #12502: baseline `57cb71a473` (400-character IL lines)

`golden.json` and `golden_w3c2.json` are re-recorded at the Architect checkout
commit `57cb71a473` (in `FREEZES`), after its IL line change: a line of 241-400
characters is accepted with an `IL-WARN LONG` line and a `warn` metrics row, and
refused only above 400. `gen_w3c2.py` adds the `long-*` cases (240, 241, 300,
400 and 401 characters, two long lines, warn mode) and `prose-poll-footer` (a
reply with the dashboard footer is owner-facing). `golden_w3c5.json` stays at
`703709e56f`.

Regenerate:
`python3 -I gen.py <architect checkout> 57cb71a473 > golden.json` and
`python3 -I gen_w3c2.py <architect checkout> 57cb71a473 > golden_w3c2.json`.

Two `tests/fixtures/il` records follow the same change: `check_cases.json`
re-recorded with `generate_checks.py` on `scripts/` at `57cb71a473`, and step
67 of `il/golden/steps.jsonl` (a 306-character `done:` line), replaced by the
output of `ilio.py check` at `57cb71a473` (`OK`, `IL-WARN LONG done: 306 > 240`).
`generate.py` no longer runs at that commit (its base ledger step is refused),
so only that step was re-recorded.

## #12294: `golden_w3c2.json` at the T20 freeze `8f07e79e0f`

`golden_w3c2.json` is re-recorded at `8f07e79e0f` (in `FREEZES`).
`ilio.py` `d6e298de5f` writes one `warn` row per block (`field` is the first
long line, `lines` all of them, `block` a hash of the parsed block) and none for
a block another verb already warned; `pending_hook_dedupe.py` `46b4c60a96`
drops an interactive item already queued while the questions session runs.
`gen_w3c2.py` fakes `questions_rc` per `decide` case (`q`) and adds the
`interactive-*` cases, plus `long-warned-before` and `long-warned-other-block`
(a seeded `metrics.jsonl`). `golden.json` stays at `57cb71a473`.

Regenerate: `python3 -I gen_w3c2.py <architect checkout> 8f07e79e0f <trusty-tools checkout> 6ef3c3d5ad > golden_w3c2.json`.

## #12291: `technical_level.py` from the bundled copy

The bundled `python/trusty-architect/scripts` is the truth (#12433). Its
`technical_level.py` prints `TECH LEVEL`; the Architect checkout's printed
`TECHNICAL LEVEL`, and the port had copied it.

- `gen_level_bundled.py` exports the bundled scripts at a `BUNDLED` commit
  and records `technical_level.line()` per level (`line`) and the
  `level_line()` throttle cases (`level`, moved here from `gen_w3c2.py`) into
  `golden_level_bundled.json`, with a `bundled_source` record.
- `gen_w3c2.py`, `gen_w3c5.py` and `gen_route.py` take two more arguments,
  `<trusty-tools checkout> <bundled commit>`, right after the freeze commit
  (`gen_route.py` takes its `--` options after them), and copy the bundled
  `technical_level.py` over the freeze export (`freeze_source.overlay_bundled`);
  the golden names it under `bundled_source`, not `source`
  (`golden_route.json` keeps `source.overlay` beside it). Re-recorded at the
  same freezes with bundled `6ef3c3d5ad`, each golden differs from the last
  recording only in the label, those records and the moved `level` cases.

Regenerate:
`python3 -I gen_level_bundled.py <trusty-tools checkout> 6ef3c3d5ad > golden_level_bundled.json`;
the `gen_w3c2.py`, `gen_w3c5.py` and `gen_route.py` commands stand in their own
sections of this file.

## W3c-4 (#12291): hook latency, AC3 of #12034

AC3: "Hook latency stays under today's shell start time, measured and recorded;
a slow run does not delay the Stop hook past the budget." #12034 names no place
for the record, so it sits here beside the goldens the harness reads.

Criteria, fixed before any steady-state number was seen (except the 4 s
floor, see below):

- Reference: today's shell start, the `.sh` wrapper starting `sh` and exec'ing
  `python3 -c ''`; its warm median (p50).
- PASS: for every hook, the Rust warm p95 is under that median, and every
  output matches.
- Slow run: a per-PM ledger and a `tmux` that never answers, so the pane lookup
  hits its 5 s bound. The Rust run must end inside the 10 s Stop hook
  `timeout`.
- The slow-run floor (the Rust slow run must last at least 4 s, or the slow
  path was not exercised) was added after the first numbers were seen, as a
  harness check from review; it guards the measurement, not the hook.

The first launch after a build is excluded from PASS/FAIL. That exclusion was
decided after the first measurement showed a 175 ms first launch: macOS scans
a new executable once, outside the hook's control. Measured first launches:
175 ms on the first build, 37 ms on a re-run of that same binary, 256 ms on
the build measured below. They are reported, not gated. The harness prints
this column as `cold`; the table below calls it `first`.

`latency.py` times each hook on one golden case, the same input for both
implementations: `footer-absent`, `start-session`, `prose-poll` and the empty
dedupe build. The Python is the Architect checkout's `scripts/`, exported with
`git archive` into a temp checkout and run through a wrapper shaped like
today's `.sh`; the Rust is the release `trusty-architect-hooks`. Every run gets
a fresh world under `/tmp` and starts under `env -i` with only `PATH`,
`HOME=<root>/home` and the case's variables; the temp root is removed at exit
unless `--keep` is given. `pending-hook-dedupe`: the Rust sources are no-ops
until the cutover, so its Rust time is a lower bound.

Run: `env -i PATH=/opt/homebrew/bin:/usr/bin:/bin HOME=/tmp/aq-w3c4/home python3 -I latency.py <release hooks binary> <architect checkout> <commit> /tmp/aq-w3c4 50`

Result, 2026-12-02, Apple silicon, macOS 26.6.2, Python 3.14.8, load ~10-14,
the Architect checkout's `scripts/` at the time of measurement, binary built
from `220f93398e`. 50 warm runs plus 1 first launch per cell, ms:

| hook | impl | first | p50 | p95 | max |
|---|---|---:|---:|---:|---:|
| shell start (reference) | sh + python3 | 30.5 | 26.6 | 33.3 | 45.9 |
| dash-footer-stop | rust | 256.4 | 7.2 | 8.8 | 12.1 |
| dash-footer-stop | python | 100.6 | 58.3 | 68.7 | 80.1 |
| ilio-start | rust | 7.2 | 7.1 | 12.4 | 14.8 |
| ilio-start | python | 41.2 | 43.4 | 54.1 | 55.4 |
| ilio-stop | rust | 7.9 | 7.6 | 23.8 | 42.1 |
| ilio-stop | python | 53.8 | 54.0 | 70.4 | 90.3 |
| pending-hook-dedupe | rust | 8.0 | 7.7 | 14.8 | 20.4 |
| pending-hook-dedupe | python | 72.4 | 47.4 | 60.2 | 61.8 |

Slow run, `ilio-stop`, 3 runs: Rust max 5013.2 ms; Python max 10069.7 ms. The
Python time is two 5 s tmux bounds back to back, so today's script ends past
the 10 s Stop hook timeout. Verdict: PASS. Every output matched.

Re-measured because `ilio.py` and `datg.py` changed in the Architect checkout
during the first run (an IL line-length change). The earlier run, on the
scripts before that change, had Python warm p50 of 52.6 (dash-footer-stop),
38.6 (ilio-start), 48.2 (ilio-stop) and 42.4 ms (pending-hook-dedupe),
shell-start p50 24.1 ms, and also passed.

## W3c-5 (#12291): live sources for `pending-hook-dedupe`

Goldens for `tests/hooks_live_sources.rs`, the parity test of
`ARCHITECT_HOOKS_SOURCES=live`.

- `gen_w3c5.py` exports `scripts/` at `703709e56f` (the W3c baseline; the read
  paths of the sibling modules are unchanged since), uses the export's parent
  as a synthetic checkout (`<W>`), and runs `build_output` in process with the
  real sibling modules, one step per hook call, on a fixed clock. Only two
  fakes: `model_cases` (stays Python; its tick spawns a job) and
  `pm_cursor._dashboard_sync` (a subprocess; the fake answers `None`, as the
  Rust no-op does). The scripts' writes land in the temp world.
- Per case: the environment, every file of the world before the run, and per
  step the hook input, the clock, stdout, stderr and the exception type when
  `build_output` raised.
  stdout is kept with non-ASCII text unescaped; the test applies `ensure_ascii`.
- Placeholders: `<W>` the checkout; `<PROJ>` its transcript folder name (the
  path with `/` and `.` as `-`); `<OWNER>` the owner in the reminders line.
- Ids are synthetic `aq-` ids. Error arms are the `e-*` cases.

Regenerate (a clean environment, a temp home):
`env -i HOME=<tmp> TZ=UTC PATH=<path with git and python3> TMPDIR=/tmp python3 -I gen_w3c5.py <architect checkout> 703709e56f <trusty-tools checkout> 6ef3c3d5ad > golden_w3c5.json`.

## #12599 PR 3: `datg-hook.sh` SessionStart (baseline `46b4c60a96`)

Goldens for `tests/hooks_datg_parity.rs`, the parity test of
`src/hooks/datg_start.rs`.

- `gen_datg.py` exports `scripts/` at the Architect checkout commit
  `46b4c60a96` into a synthetic checkout `<W>` padded to `w_len` characters,
  and runs the hook as the Architect's settings run it:
  `DATG_HOOK_CAP=1400 /bin/sh <W>/scripts/datg-hook.sh tm-architect <W>/local/il`.
  A fake `tmux` on `PATH` answers the pane's session; a `sitecustomize`
  fixes the clock. Each case records the ledger files, stdout, the exit code
  and `.trusty-mpm/datg-session-start.txt` (the spill), or `null` for none.
- Ledgers are `tests/fixtures/il/base_datg`, trimmed or patched per case
  (`fx-` ids). Nothing outside the temp dirs is read or written.
- Placeholders: `<W>` is the checkout; `<OWNER>` the owner's name in the
  reminders line, read from the frozen script, never written here
  (`owner_len` is its length, so the Rust test's synthetic name keeps the cut
  where it was).
- Python 3.10 or later (`tarfile` `filter=`); recorded with CPython 3.14.8.
- Fix-round cases (#12599 critic): `size-over-32k` and `parked*` (the digest
  head), `reminders-many` (notes cut at a word to 120, `+2 more`), the state
  shapes the script prints nothing for (`state-empty-object`,
  `*-without-status`), `spill-is-dir` (`spill_dir: "dir"`: the spill path is a
  directory), and four cases calibrated by the recorder: a context of exactly
  1400 and 1401 characters, and a run of e-acute, CJK and an astral emoji
  across the cut. The earlier cases are unchanged.

Regenerate:
`env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin /opt/homebrew/bin/python3 -I gen_datg.py <architect checkout> 46b4c60a96 > golden_datg.json`.

## #12599 PR 4 (AC4): every settings entry against the router (baseline `46b4c60a96`)

Goldens for `tests/hooks_route_parity.rs`: AC4, "Every current hook keeps its
output, proved by a before-and-after comparison on recorded inputs."

- `gen_route.py` exports `scripts/` at `46b4c60a96` into a synthetic checkout
  `<W>` padded to `w_len` characters and, per case, runs every entry the
  Architect's `.claude/settings.json` runs for the case's event, each as the
  settings run it (`/bin/sh <W>/scripts/<x>.sh ...`, wrapper gates included),
  on a freshly rebuilt world. Each entry is keyed by the embedded rule id that
  replaces it.
- `pending-answers-hook.sh` and `dash-footer-stop.sh` name the live checkout by
  absolute path; the export points them at `<W>` (`repointed` counts the
  edits). The owner's name the scripts hard-code is read from the frozen
  `datg.py` and replaced by the synthetic `QQQ`, which `local/architect.json`
  also names; it is never written here.
- A fake `tmux` answers the pane's session (no `$TMUX`/`$TMUX_PANE` when the
  case's `tmux` is `null`); a `sitecustomize` fixes the clock, records and does
  not start the detached `model_cases.py run-tick` job (`spawned`), and records
  and does not run `ilio.apply_block` (`applied`; the router hands the block to
  the same Python). Per case: the world's files (`<PROJ>` is the transcript
  folder name of a session whose cwd is `<W>`), `faults` (#12599 PR 5: a write
  target replaced by a file, a directory, or removed after the world is built),
  stdin, and per entry stdout, the exit code, every file it wrote (`writes`:
  text, or `null` when deleted; `scripts/` not compared), `spawned`, `applied`
  and, for the datg entry, the spill file.
- The Rust test runs each entry's rule alone (byte for byte, files written and
  children started included) and the whole embedded set (one document, merged
  in rule order, the union of the files written), with
  `ARCHITECT_HOOKS_SOURCES=live`, the knob the cutover sets, and the router's
  default live writes. The one named difference: the Rust store's
  `writer <class> <coll>` claim lines in `owner-queue/.lock` (#12029 AC2) are
  dropped before the comparison. `tests/hooks_live_writes.rs` runs the fault
  cases one by one.
- #12599 AC4: the Stop event also runs the turn record entry
  (`turn-record-stop`, `python3 scripts/turn_record.py`). The script postdates
  the baseline; it is overlaid from `3b43ab7f1e`, the commit that added it
  (`source.overlay`), and its imports are the same blobs at both commits. The
  Stop transcripts give every record a uuid and every assistant message an id
  and a usage, so the entry writes one `local/ilio/turns.jsonl` line.
- `base_datg` changed in #13011 after this golden was first recorded; record
  from the frozen copy (`git show 8d0ba47f41:crates/trusty-architect/tests/fixtures/il/base_datg/state.json`
  into `<dir>/state.json`). The Rust tests rebuild each world from the golden's
  own `files`, so they do not see that drift.

Regenerate, from a scratch clone of the Architect repo (`--live-path` is only
the text the wrappers carry; it is never opened):
`env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin /opt/homebrew/bin/python3 -I gen_route.py <scratch clone> 46b4c60a96 <trusty-tools checkout> 6ef3c3d5ad --live-path <live checkout root> --base-datg <dir> > golden_route.json`.
