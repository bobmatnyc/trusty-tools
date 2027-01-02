# Replay fixtures (#12026)

Each `*.json` file is one scrubbed recording written by
`trusty-architect-replay record`. `tests/replay_tool.rs`
(`committed_replay_fixtures_pass_the_refusal_check`) loads every file here, so
a fixture holding a home path or a secret-shaped value fails the suite.

`tests/replay_case_fold.rs` refuses a recording naming two paths that differ
only by letter case (#12029): on macOS they are one file, on the Linux CI
runner two, so the recording replays differently there. It reads the
recorded channels and the path-shaped strings of the seeded inputs, because
macOS merges the two writes before the recorder sees them.

## level_lint

Sixteen runs of the Architect's `level_lint.py`, replayed in
`tests/replay_level_lint.rs` against `examples/replay_port.rs level_lint`
(the port, `trusty_architect::level_lint`; #12028 P1c retired the #12026
stand-in). The first three (`pm-strict-file`, `unknown-level-stdin`,
`engineer-quiet`) are #12026's and still replay clean against the frozen
Python reference; the other thirteen were recorded from it on 2026-11-27. No recording
needs `--clock`: the script reads no time.

| Recording | Case |
|---|---|
| `rules-corpus` | Every rule, URL masking, overlaps, Unicode `\w`/`\d`, `re.I` job names |
| `crlf-file` | `\r\n` and a lone `\r` in a `--file` (universal newlines) |
| `non-technical-args`, `cto-equals-quiet`, `abbrev-and-dashes` | TEXT arguments, `--level=cto`, `--lev`/`--s` abbreviations, `--` |
| `empty-stdin`, `empty-file` | Empty input |
| `bad-arg-*`, `help` | argparse paths |

Not recordable: a run without `--level` reads the store beside the script
(`<checkout>/local/owner-queue`), outside the sandbox, so the recorder refuses
it; `tests/level_lint_smoke.rs` covers that path on the shipped binary, and
the `technical_level` `read-*` recordings cover the read itself. A missing
`--file` ends in a traceback, which the port reduces to its last line.

Regenerate with the script and its imports (`technical_level.py`,
`dashboard_store.py`, `dashboard_jsonl.py`, `dashboard_schema.py`) copied to
a sandbox directory `P`, never the live checkout:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/level_lint
$R record --out $D/rules-corpus.json --seed corpus.md=corpus.md -- $P/level_lint.py --level pm --strict --file corpus.md
$R replay $D/*.json -- $P/level_lint.py
$R replay $D/*.json -- <target>/debug/examples/replay_port level_lint
```

## technical_level and architect_config

Both are libraries. Each directory holds `driver.py`, copied beside the
frozen Python reference module (and the modules it imports) at record time
(2026-11-27), that calls the
library and prints its answers; `examples/replay_port.rs` mirrors each driver
line for line. `tests/replay_readers.rs` replays them.

- `technical_level/`: `driver.py table | value V... | read ROOT`, twelve
  recordings: the tables, odd values, a read of a `dir` and a `jsonl` store,
  a missing store, key or valid value (all `pm`), and the store errors (a
  corrupt document, the other format, a bad `DASHBOARD_FORMAT`), which the
  driver prints as the exception class only: the store's own message texts
  differ by design (#10063).
- `architect_config/`: `driver.py ROOT`, twenty-seven recordings: a full file
  (repeated key, unknown keys, a big integer, path normalisation), defaults
  for a missing or blank file, every environment override, `ARCHITECT_CONFIG`
  present and missing, each JSON error class, every type and range refusal.

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/architect_config
cp $D/driver.py $P/ac_driver.py
$R record --out $D/full-file.json --seed full=r -- $P/ac_driver.py '{ROOT}/r'
$R replay $D/*.json -- <target>/debug/examples/replay_port architect_config
```

### technical_level from the bundled copy (#12291)

The `technical_level/` recordings that print the hook line (`table`,
`values`, the `read-*` runs of a readable store) are re-recorded from the
bundled `python/trusty-architect/scripts` at the commit `source.txt` names
(#12433: the bundled copy is the truth); it prints `TECH LEVEL`, the
reference above printed `TECHNICAL LEVEL`. Every other byte matched. The
bundled module has no `below_engineer`, so `driver.py` applies that
definition over the module's `LEVELS` and `normalize`. Regenerate with the
bundled scripts at that commit exported to a sandbox `P` (under
`/private/tmp`), `driver.py` copied there as `tl_driver.py`, and each
recording's own argv, env and seeded files:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/technical_level
$R record --out $D/read-set.json --seed S/q=q -- $P/tl_driver.py read '{ROOT}/q'
```

## architect_config_bundled (#12433)

Thirteen runs of `architect_config.py` from the bundled
`python/trusty-architect/scripts` (#12433: the bundled copy
is the truth); `source.txt` names the trusty-tools commit, scripts tree and
blob. The `install-*` and `schema-version` runs use `driver.py`
(`replay_port architect_config`): install-path defaults from env and
`install.toml`, their refusals, and `schema_version` as a known key. The
`cli-*` runs call the script's own command line (`replay_port
architect_config_cli`) with `ARCHITECT_CONFIG` inside the sandbox. The
twenty-seven `architect_config/` recordings replay clean against the bundled
copy too. Regenerate with `architect_config.py` at that commit and
`driver.py` copied to a sandbox directory `P` under a path with no symlink
(on macOS `/private/tmp`, not `/tmp`):

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/architect_config_bundled
$R record --out $D/install-env.json --seed r=r --env TRUSTY_MPM_CONFIG_DIR=/opt/cfg -- $P/ac_driver.py '{ROOT}/r'
$R record --out $D/cli-poll-interval.json --seed cfg=cfg --env 'ARCHITECT_CONFIG={ROOT}/cfg/ok.json' -- $P/architect_config.py poll-interval
```

## ledger_spec_check (not ported)

`ledger_spec_check.py` imports `test_ledger_spec` from its own directory and
runs its Python `unittest` guards in process; the guards start `datg.py`,
`il_dashboard_sync.py` and `dashboard-db.py` by `sys.executable`. A recording
cannot capture that (fakes reach only a `PATH` lookup), and a Rust port has no
Python guards to run, so #12028 P1c leaves it unported.

## spec_drift_check

Eleven runs of the frozen Python reference, the Architect's
`spec_drift_check.py`, recorded on 2026-11-27 with `--clock 1795784400` and
replayed in `tests/replay_spec_drift_check.rs` against
`examples/replay_port.rs`. Each recording passes the root as `--root {ROOT}`.
Every recording is the recorder's capture of the reference's real output;
none was written or edited by hand. The input of each is its `files`: a
curated sample checkout (manifest, spec, instruction files, skills,
references, codex docs, owner-queue items, soak log, improvement ledger)
built with sample names only. It is not a copy of any live tree.

The `-h` path is not recorded: the reference's help description names an
instance id, which the port omits. A unit test in `src/spec_drift/args.rs`
pins that one difference.

`daily-pass` and `daily-no-log` run the reference on a sample checkout shaped
like the daily input, with no orphan reference, so every check passes or is
pending. `drift-orphan-fail` adds one reference the manifest does not list and
reproduces the reference's current orphan-reference failure (INV-03).

| Recording | Case |
|---|---|
| `daily-pass` | The PASS path (PASS and PENDING only, exit 0) |
| `daily-no-log` | The same with `--no-log`: no writes |
| `drift-orphan-fail` | A reference not in the manifest (INV-03 FAIL); writes the ledger |
| `drift-many-fail` | Every check fails, CRLF and non-ASCII text included |
| `pre-phase-pending` | Before phase 1: no skill index, no owner queue, an unenforced sentence (WARN) |
| `missing-manifest`, `empty-manifest`, `manifest-key-errors` | Error and empty inputs |
| `bad-arg-unrecognized`, `bad-arg-root-value`, `bad-arg-explicit` | argparse paths |

Regenerate: lay a recording's `files` into a directory `S`, then, with the
script and the `dashboard_*.py` modules it imports copied to a sandbox
directory `P` (never the live checkout; use a path without a symlinked
component, `/private/tmp` rather than `/tmp` on macOS):

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/spec_drift_check
$R record --clock 1795784400 --out $D/daily-pass.json \
  $(for e in $(ls -A $S); do printf -- '--seed %s=%s ' "$S/$e" "$e"; done) \
  -- $P/spec_drift_check.py --root '{ROOT}'
$R replay $D/*.json -- $P/spec_drift_check.py
$R replay $D/*.json -- <target>/debug/examples/replay_port spec_drift_check
```

## stale-tasks, stalled_tasks, task_wait_check and il_timeline (#12028 P1d)

Forty-six runs of the frozen Python reference, recorded on 2026-11-27 and
replayed in `tests/replay_tasks.rs` against `examples/replay_port.rs`. Every
input is a sample store or ledger built with sample names only. The three
clock-dependent scripts are recorded with `--clock 1795784400`.

- `stale-tasks/`: the script itself, twenty-two recordings: text and `--json`
  rows (the 24-hour boundary at one second either side, a task never dated,
  parked over and under seven days, a factory task, a non-UTC offset, rank
  ties and a bool rank), `--hours`, `$DASHBOARD_ROOT`, an empty store, a
  missing store, a corrupt or non-object document, `items` that is a file,
  the other layout, the jsonl layout and its errors, a bad
  `$DASHBOARD_FORMAT`, and the argparse paths.
- `stalled_tasks/`: `driver.py [hook]`, ten recordings. The script's command
  line reads `local/owner-queue/../il` and `local/owner-queue/items` beside
  its checkout; the driver points both at the sandbox root and runs the
  `__main__` body (`hook` uses the hook's cap of two). A `load_state` error,
  a traceback in the script, is printed as its last line.
- `task_wait_check/`: `driver.py`, eight recordings; it points `main()` at
  the sandbox root and runs it unchanged.
- `il_timeline/`: `driver.py PROJECT=DIR... [-- EPOCH...]`, six recordings:
  two projects (rotated logs, a re-opened id, a parked task, ties, CRLF, the
  three time formats and a one-digit hour), an empty project, and the two
  inputs that raise.

Not recorded: a `goal` that is a list or dict and an `--hours` that
`timedelta` refuses end the script in a traceback (the port prints its last
line, exit 1); a tmux-resolved per-PM ledger directory needs `$TMUX_PANE`,
which the recorder clears. Regenerate with the scripts and their imports
(`dashboard_*.py`, `datg.py`, `ids36.py`, `il_remind.py`, `task_tag.py`) and
each `driver.py` (as `st_driver.py`, `tw_driver.py`, `tl_driver.py`) copied to
a sandbox directory `P`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/stale-tasks/happy-text.json --seed $S/q=q -- $P/stale-tasks.py --root '{ROOT}/q'
$R record --clock 1795784400 --out $D/stalled_tasks/cli-stalled.json --seed $S/local=local -- $P/st_driver.py
$R replay $D/stale-tasks/*.json -- <target>/debug/examples/replay_port stale-tasks
```

## state-archive, aliases and brief-id (#12028 P1e)

Ninety-seven runs of the frozen Python reference, recorded on 2026-11-27 and
replayed in `tests/replay_writers.rs` against `examples/replay_port.rs`. These
scripts write files, so each recording's `writes` holds the bytes the run
wrote, and a clean replay proves them. Every input is a sample built with
sample names only.

- `state-archive/`: the script itself, nineteen recordings, always with
  `--state local/state.md --archive local/state-archive.md`: a move into a
  new archive, an archive with and without its head line, CRLF and
  `\u2028` line ends, `--dry-run` (a heading past 100 characters, non-ASCII
  byte counts), nothing to move, an empty file, no sections, the `NEXT IDS`
  refusal (with and without `--dry-run`), `--keep` negative, zero, past 64
  bits and abbreviated, and the argparse paths.
- `aliases/`: the script itself with `ALIASES_FILE=aliases.json`,
  forty-one recordings: `resolve` (longest alias, quiet aliases with and
  without `--all`, a `quiet` dict, an ambiguous alias, stdin with CRLF, the
  eight-match cap, blank text, a missing or unreadable table, a bad command
  line that still exits 0), `list`, `check` (every schema error, an email,
  same-kind and cross-kind sharing), `add` (a new file, a merge, a project, a
  host given `--github`, the check refusal, a `KeyError` that prints the
  help, a bad table, a `.tmp` path that is a directory) and the argparse
  paths.
- `brief-id/`: `driver.py`, thirty-seven recordings with `--clock 1795784400`.
  `brief_ids.py` takes `REPO` from its own location, outside a sandbox; the
  driver points the module paths and the function defaults bound at import
  at the working directory and runs `brief-id.py` unchanged. Recorded:
  `next` (empty, mixed legacy and media ids), `assign` (new id with
  frontmatter, no H1, a marker the registry lacks or has, a path the
  registry knows, a fenced H1, CRLF), `find`, `list`, `check` and the
  argparse paths.
  #12294: `next-empty`, `next-mixed`, `dashes-before-command`, `assign-new`,
  `assign-no-h1` and `assign-fence` (the runs that allocate an id) were
  re-recorded at the Architect freeze `2b2096bf06` with the updated
  `driver.py`. The C2 CLI slice re-recorded `help`, `help-assign` and
  `bad-arg-assign-path` at the same freeze; every other P1e recording
  replays unchanged against it. The C2 CLI slice added eleven freeze runs:
  `help-next`, `next --request` (empty, past `MR000z`), `assign --request
  --link` (linked, a link id the registry lacks, two brief ids), a brief
  marker given `--request`, a registry line that is not JSON (a caught
  `ValueError`: the message alone, exit 1), `find` printing the `request:`
  or `brief:` link, and `list` with `\t-> ID`. The same freeze re-recorded
  `dashboard_ids/functions.json` and `floor.json`, whose only change is the
  brief id `brief_next` prints.

Not recorded: a run that ends in a traceback (a missing state or brief
file, a bad registry line, ids exhausted past `MBffff`, a table whose lists
are not lists); the port prints the traceback's last line and exits 1. A
run with the default paths reads beside the script, outside the sandbox;
`tests/writers_smoke.rs` covers those on the shipped binaries. Regenerate
with the scripts copied to a sandbox directory `P` and the driver copied
there as `bi_driver.py`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --out $D/aliases/list.json --env ALIASES_FILE=aliases.json --seed $S/aliases.json=aliases.json -- $P/aliases.py list
$R record --clock 1795784400 --out $D/brief-id/check-clean.json --seed $S/local=local -- $P/bi_driver.py check
$R replay $D/brief-id/*.json -- <target>/debug/examples/replay_port brief-id
```

## il_agent (#12028 P1f)

Fifty-two runs of the frozen Python reference, the Architect's
`il_agent.py`, recorded on 2026-11-27 and replayed in
`tests/replay_il_agent.rs` against `examples/replay_port.rs il_agent`. Every
recording is the recorder's capture of the reference's real output; none was
written or edited by hand. Every input is a sample ledger (code `qx`) and a
sample R library, built with sample names only. The script reads no time, so
no recording needs `--clock`, and it writes nothing, so every `writes` is
empty.

`driver.py` is copied beside the frozen modules (`il_agent.py`, `ilio.py`,
`datg.py`, `task_tag.py`, `ids36.py`, `il_remind.py`) as `ia_driver.py`.
`dispatch` prints `python3 <HERE>/il_agent.py`, where `HERE` is the script's
own directory, outside the sandbox; the driver imports the script, sets
`HERE` to the working directory (the sandbox root) and runs its `main()`
unchanged. Each run sets `ILIO_PROJECT=il` and `ILIO_DIR=ilio`, the script's
own inputs.

| Recording | Case |
|---|---|
| `brief-full`, `brief-bare-id`, `brief-other-goal` | A cited D item and R reply, owed rows matched by full and bare ids, the withheld-items line, long and non-ASCII titles, a padded token |
| `brief-no-created`, `brief-goal-missing` | A task with no creation day; a goal the ledger lacks |
| `brief-stale-stamp`, `brief-closed`, `brief-unknown`, `brief-badid`, `brief-field`, `brief-no-code` | Every task refusal |
| `brief-rref-unknown`, `brief-rref-slots`, `brief-extra-field`, `brief-extra-unknown`, `brief-no-library` | Every extra refusal, an absent R library |
| `brief-empty-ledger` | An empty ledger |
| `brief-top-project`, `brief-sub-project`, `brief-datg-session`, `brief-legacy-dir`, `brief-state-dir` | `--project` on either parser, `$DATG_SESSION`, the legacy directory, `$DATG_STATE_DIR` |
| `dispatch-full`, `dispatch-plain`, `dispatch-reject` | The `IL:` line with quoted extras and `--project`, an empty `--ask`, a refusal |
| `handback-ok`, `handback-file-crlf`, `handback-last-block` | Expansion, pipes in the pulse, `--file` with CRLF, the last of two blocks |
| `handback-no-block`, `handback-empty-stdin`, `handback-write-field`, `handback-check-reject`, `handback-mismatch`, `handback-bad-expect`, `handback-no-stamp`, `handback-closed` | Every handback refusal, empty input |
| `handback-no-created`, `handback-pulse-fails` | No pulse: no creation day, a pulse the strict grammar refuses |
| `state-missing`, `state-empty`, `state-bad-json`, `state-bad-shape` | Ledger errors (exit 2) |
| `handback-pct-stale` | #13041: a planning reject (PCT-STALE) reaches the handback check, recorded on 2026-12-09 from the freeze `2b2096bf06` |
| `help*`, `bad-arg-*` | argparse paths |

Not recorded: a run with no `$ILIO_PROJECT` or `$ILIO_DIR` reads beside the
script, outside the sandbox; a missing `--file`, or a ledger row without a
field the script indexes, ends in a traceback, which the port reduces to its
last line; a tmux-resolved per-PM ledger needs `$TMUX_PANE`, which the
recorder clears. `tests/il_agent_smoke.rs` covers the checkout defaults on
the shipped binary and the tmux lookup through a `Tmux` fake. Without a
checkout the binary exits 1 when it needs a default; the script has none to
miss.

Regenerate with the modules and the driver copied to a sandbox directory
`P` and the sample trees in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/il_agent
$R record --out $D/brief-full.json --seed $S/std/il=il --seed $S/std/ilio=ilio \
  --env ILIO_PROJECT=il --env ILIO_DIR=ilio -- $P/ia_driver.py brief qx-T01@1115 qx-D01 'R01-b sha=abc'
$R replay $D/*.json -- <target>/debug/examples/replay_port il_agent
```

The last line ends:

```
ok   tests/fixtures/replay/il_agent/state-bad-shape.json
ok   tests/fixtures/replay/il_agent/state-empty.json
ok   tests/fixtures/replay/il_agent/state-missing.json
```

PASS: all fifty-one recordings replay clean against the port (exit 0), and
`il_agent_recordings_replay_clean_against_the_port` reports
`test result: ok. 1 passed; 0 failed`.

`handback-pct-stale` (#13041) was recorded from the Architect freeze
`2b2096bf06`, where `ilio.check` is `check_all[0]`: the grammar pass, then
planning and a dry run of the apply path. The dry run copies the ledger into a
`tempfile.mkdtemp` directory, so the run sets `TMPDIR={ROOT}` to keep it inside
the sandbox; the directory is removed, so `writes` stays empty. The ledger is
`handback-ok`'s with `pct: 40` on `qx-T01`:

```sh
$R record --out $D/handback-pct-stale.json --seed $S/il=il --seed $S/ilio=ilio \
  --env ILIO_PROJECT=il --env ILIO_DIR=ilio --env 'TMPDIR={ROOT}' \
  --stdin-file stdin.txt -- $P/ia_driver.py handback --task qx-T01@1115
```

## verify_claim (#12028 P1g)

Sixty-six runs of the frozen Python reference, the Architect's
`verify-claim.py` with `verify_claim_input.py` and `architect_config.py`,
recorded on 2026-11-27 and replayed in `tests/replay_verify_claim.rs`
against `examples/replay_port.rs verify_claim`. Every recording is the
recorder's capture of the reference's real output; none was written or
edited by hand. gh, git and curl are fakes declared in each recording, so
the replay also compares every command's argv. Inputs use sample names only
(`example-org/example-repo`, `example-two/second`, `sample-crate`, padded
hex SHAs). The script reads no time and writes nothing.

`driver.py` is copied beside the frozen modules as `vc_driver.py`. The script
reads `local/architect.json` under its own checkout, outside the sandbox;
the driver points `architect_config.load()` at the working directory (the
sandbox root), runs `main()` unchanged, and prints an uncaught exception as
its traceback's last line, which is what the port prints.

| Recording | Case |
|---|---|
| `pr-clearance-match`, `pr-merged-match`, `pr-mismatch` | Every PR claim matching and differing; a bare repo name, a digit-string `pr`, an upper-case SHA prefix; a version on a non-`published` event runs no curl |
| `pr-short-and-notsha`, `pr-gh-fails`, `pr-null-reply` | Short and non-hex SHAs; a gh error that is not a rate limit (no REST); a `null` reply |
| `pr-reply-list`, `pr-state-not-string` | Values the script cannot use: an `AttributeError` |
| `rate-limit-rest`, `rate-limit-rest-closed`, `rate-limit-rest-fails`, `rate-limit-rest-unexpected`, `rate-limit-check-runs-unexpected` | The REST fallback for the PR and its check runs: a match, a closed PR, too many check runs, a failed and an unexpected reply |
| `issues-match`, `issues-mismatch`, `issues-no-account`, `no-repo` | Issue states and reasons, a pull-request number, a failed read, an unmapped owner, no repo |
| `local-match`, `local-absent`, `local-mismatch`, `local-git-fails`, `local-git-broken`, `local-short`, `local-no-checkout` | Local-checkout claims, git failures, short SHAs, no checkout |
| `published-*` | crates.io: match, mismatch, a curl failure, a reply without `crate`, an invalid crate name |
| `ci-*` | The CI run: match, mismatch (a falsy conclusion), no claim, a gh failure |
| `offline`, `offline-local` | `VERIFY_CLAIM_OFFLINE=1`: gh and curl unchecked, git still runs |
| `config-*` | No `repos` key, no file, bad JSON, `repos` not an object, two gh dirs for one owner, a missing and a present `ARCHITECT_CONFIG` file |
| `badinput-*`, `usage-*` | Every `BADINPUT` message, invalid JSON, a missing file, an empty file and empty stdin, CRLF; the usage paths |
| `input-stdin`, `input-literal`, `no-checkable-claims` | The `-` and literal forms; an event with nothing to check |
| `guard-refusal` | A `gh api` path outside the read-only pattern: `PermissionError` |

Not recorded: a gh child's environment (the recorder logs argv only);
`tests/verify_claim_smoke.rs` proves on the shipped binary that a gh child
gets no `GH_TOKEN` or `GITHUB_TOKEN` and the owner's `GH_CONFIG_DIR`. An
unreadable or non-UTF-8 event file and undecodable command output end in a
traceback or a decode error the port words differently.

Regenerate with the three modules and the driver copied to a sandbox
directory `P`; each case seeds `local/architect.json`, a sample checkout
directory `work/example-repo` and `event.json` from a directory `S`, and
passes `--fakes`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/verify_claim
$R record --out $D/pr-clearance-match.json --seed $S/local=local --seed $S/work=work \
  --seed $S/event.json=event.json --fakes $S/fakes.json -- $P/vc_driver.py event.json
$R replay $D/*.json -- <target>/debug/examples/replay_port verify_claim
```

The last line ends:

```
ok   tests/fixtures/replay/verify_claim/usage-help.json
ok   tests/fixtures/replay/verify_claim/usage-no-args.json
ok   tests/fixtures/replay/verify_claim/usage-two-args.json
```

PASS: all sixty-six recordings replay clean against the port (exit 0).

## gh-session-track (#12087)

Twenty-six runs of the frozen Python reference, the Architect's
`gh-session-track.py` with `dashboard_store.py`, `dashboard_jsonl.py` and
`dashboard_schema.py`, recorded on 2026-11-27 with `--clock 1795784400` and
replayed in `tests/replay_gh_session_track.rs` against
`examples/replay_port.rs gh-session-track`. Every recording is the
recorder's capture of the reference's real output; none was written or
edited by hand. gh is a fake declared in each recording, so the replay also
compares the argv of all four queries. Every run passes
`--repo example-org/example-repo` and `--root {ROOT}/q`; sessions are
`alpha`, `beta-01`, `gamma-01`, `gamma-02` and `zeta`, and every input is a
sample built with sample names only.

The write arms are in the replay set (Architect ruling, option A): each
`write-*` recording's `writes` holds the store files the reference wrote,
and a clean replay proves the port wrote the same bytes. Two differences of
the Rust store are handled without a normalizer:

- The store lock `.lock` and the change log `changes*.jsonl`, which only the
  Rust store writes (LDG-2.8.3), are left out of the comparison on both
  sides by `replay::skip_written_file`, the same rule
  `tests/dashboard_golden.rs` uses.
- The Rust store restamps `updated` with its batch clock (#10678); the
  reference keeps the stored value. Every seeded document carries
  `updated` equal to the recorded instant (`2026-11-27T13:00:00Z`), so both
  write one value. `store_batch_restamps_updated_with_the_batch_clock` pins
  the restamp; a recording seeded with an older `updated` replays with one
  diff, on that line.

| Recording | Case |
|---|---|
| `dry-run-text` | Every chip state, `ws/` exact and `-NN` prefix matches, an ambiguous prefix, a crate label with no session, the top-six cut and title cap, the 24-hour and 7-day edges, a future and a null time, PR rows in the closed pages, nameless sessions |
| `dry-run-json`, `dry-run-abbrev` | `--json` (non-ASCII escaped), `--dry --js` |
| `dry-run-empty`, `dry-run-empty-json`, `dry-run-no-store` | Empty replies, an empty store, no store |
| `dry-run-jsonl` | `DASHBOARD_FORMAT=jsonl` |
| `gh-fails-pr-list`, `gh-fails-api`, `gh-invalid-json`, `gh-invalid-json-text` | gh failures: a long stderr cut at 200, the REST read, an empty and an invalid reply; nothing written |
| `store-corrupt-session`, `store-session-not-object`, `store-wrong-format`, `store-bad-format`, `store-corrupt-meta` | Store errors before the batch; nothing written |
| `write-one-session`, `write-multi-session`, `write-json`, `write-new-store`, `write-empty-replies` | The write arm: one session, three sessions with other `details` keys kept and an existing `meta/gh_track` (version 4), `--json`, a store that does not exist yet, a tracked session with no items |
| `write-batch-fails` | A batch that fails at its second op (an invalid doc id): exit 1, nothing written |
| `help`, `bad-arg-*` | argparse paths |

Not recorded: a version-conflict retry needs a second writer between the
read and the batch, which a recording cannot schedule; the reference cannot
conflict with itself. `gh_session_track_retries_a_conflict_then_writes` and
`gh_session_track_gives_up_after_three_conflicts_and_writes_nothing` cover
it on a tempdir `Store` (`DashError::Conflict` is the script's
`ds.Conflict`). A `jsonl` write reads `schemas/dashboard/` beside the
script, outside the sandbox. A run without `--repo` names the reference's
default repo, a login. The reference keys its sessions by a `set`, so a
`--json` plan of two sessions has no fixed order; the port orders by name.
A gh item of a shape the script cannot use ends in a traceback.
`tests/gh_session_track_smoke.rs` covers the checkout defaults, the gh
environment and the no-checkout refusal on the shipped binary.

Regenerate: lay a recording's `files` into a directory `S` and its
`fakes.stubs` into `S/fakes.json`, with the four scripts copied to a sandbox
directory `P` (never the live checkout):

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/gh-session-track
$R record --clock 1795784400 --out $D/write-one-session.json --seed $S/local=local --seed $S/q=q \
  --fakes $S/fakes.json -- $P/gh-session-track.py --repo example-org/example-repo --root '{ROOT}/q'
$R replay $D/*.json -- <target>/debug/examples/replay_port gh-session-track
```

## ruling_pack (#12028 P1i)

Twenty-three runs of the frozen Python reference, the Architect's
`ruling_pack.py`, recorded on 2026-11-27 with `--clock 1795784400` and
replayed in `tests/replay_ruling_pack.rs` against
`examples/replay_port.rs ruling_pack`. Every recording is the recorder's
capture of the reference's real output; none was written or edited by hand.
`trusty-memory`, `trusty-search` and `rg` are fakes declared in each
recording that reaches them. The `trusty-memory` fake answers JSON-RPC by
request id (an answer's `rpc` map) and logs each request line, so the
replay also compares the `initialize`, `notifications/initialized` and
`memory_recall` requests byte for byte. The key map is a sample
(`sample-app`, `second-app`, `bare`) seeded into the sandbox, with `root`
entries inside it; the live `local/project-keys.json` is never read.
The sample key map sets no CTO flag field, so no recording reaches the
`cto` palace; the 17 recordings that seed a key map were re-recorded on
2026-11-28 without that field (#12097). The `cto` arm reads its field name
from the key map's top-level `cto_flag_field`, and
`cto_palace_follows_the_configured_flag_field` covers it with a neutral
name.

`driver.py` is copied beside the script as `rp_driver.py`. The script takes
ROOT from its own location; the driver loads it unchanged with `__file__`
under the working directory, so ROOT is the sandbox root, and prints an
uncaught exception as its traceback's last line, as the port does. Every
recording but `write` passes `--keys {ROOT}/keys.json --no-write`; `write`
uses the default key map `{ROOT}/local/project-keys.json` and writes its
pack to `{ROOT}/local/packs/`, which the replay compares.

| Recording | Case |
|---|---|
| `hit-all` | Memory hits (a hit without `content`, a reply line with no id, a float id), search hits of every field shape, grep matches, no matches and a cut line, `--type merge`, `--checked`: HIGH |
| `recall-miss`, `identifiers` | Empty recalls and results; the `#N`, file and symbol patterns (Unicode digits, `.tsx`, `.json5`, `foo.py.bak`, generic words) |
| `recall-errors`, `recall-shapes`, `recall-no-result`, `init-error` | A JSON-RPC error (cut at 200), a reply text that is not JSON, an empty `content`, a non-dict `text`, no `result`, a failed `initialize`; search failures: rc 1, no JSON, bad JSON, extra data |
| `no-fakes` | No backend at all (`trusty-memory` and `rg` absent) |
| `no-root` | An entry with no palace, index or root |
| `cap` | A pack over 6000 characters, cut with the label block kept |
| `search-results-dict`, `search-results-int`, `recall-results-str` | A `results` the script cannot slice: a dict (`KeyError`, exit 2), an int (`TypeError`), a string whose characters have no `.get` (`AttributeError`) |
| `write` | The write arm, default key map, pack under the sandbox |
| `unknown-project`, `keys-*` | Exit 2 and the traceback lines for a missing, invalid and `projects`-less key map |
| `help`, `bad-arg-*` | argparse paths, abbreviations, `type=int` and `choices` |

Not recorded: a recall that times out waits 25 s per reply line, and a
closed memory pipe races the next request. `tests/ruling_pack_smoke.rs`
covers the shipped binary: the checkout default key map, the write under
the checkout's `local/packs`, the search run without `TRUSTY_INDEX`, and
the run without a checkout.

Regenerate with the script and the driver copied to a sandbox directory `P`
(never the live checkout), the sample key map and `proj/` in `S`, and each
case's fakes in `S/fakes/`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/ruling_pack
$R record --clock 1795784400 --out $D/hit-all.json --seed $S/keys.json=keys.json --seed $S/proj=proj \
  --fakes $S/fakes/hit-all.json -- $P/rp_driver.py sample-app "..." --keys '{ROOT}/keys.json' --no-write
$R replay $D/*.json -- <target>/debug/examples/replay_port ruling_pack
```

## ids36 and dashboard_schema (#12029 P2a)

Thirty-three runs of the frozen Python reference (architect commit
`0fbbc81eed`), recorded on 2026-11-27 with `--clock 1795784400` and replayed
in `tests/replay_ids_schema.rs` against `examples/replay_port.rs`. Neither
module reads the clock, writes a file or starts a process, so every `writes`
is empty and no recording declares fakes. Every input is synthetic.

- `ids36/`: `driver.py`, copied beside `ids36.py` as `i36_driver.py`,
  twenty-seven recordings. `cli ...` runs the script's `__main__` block
  unchanged: `next` across the `f->g`, `k->m` (no `l`), `n->p` (no `o`) and
  `z->10` boundaries, `zz` wrapping to `01`, `00`, a hex-era `ff`, a value
  with one final newline (accepted: Python's `$`), every refusal (uppercase,
  `o`, `l`, short, long, empty, a quote, non-ASCII) and the usage paths.
  `table`, `enc`, `dec` and `next` call the functions: `enc` at `0`, `1155`,
  `1156`, `-1` and `2^63-1`; `dec` on every refusal shape.
- `dashboard_schema/`: `driver.py CASES.json`, copied beside
  `dashboard_schema.py` as `ds_driver.py`, six recordings. `keywords`
  exercises every keyword's error text, the top-level type of each JSON
  kind, nested `enum`/`const` equality, patterns (one final newline, a
  60-character cut), the goal invariants, `meta` ids and `instructions`.
  `load-errors` covers a missing file, a directory, three decode errors
  (CRLF included), an unknown keyword at each nesting point, unsupported and
  unresolved `$ref`s and an unknown `type`. `store` covers `validate_store`'s
  cross references with and without `goals`/`items`. `helpers` covers
  `schema_name`, `mode` and `architect_do_missing`.

Not recorded: a value the script cannot hash or call `.get` on (a list
`goal` in `goal_removals`, a non-dict store body) ends in a traceback; a
`watch_changes` document (the frozen script does not list the collection,
the Rust port keeps it for #10896); a schema pattern outside the Rust
subset, which the port refuses at load by design. Regenerate with the
modules and drivers copied to a sandbox directory `P` and each recording's
`files` laid into `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/ids36/cli-next-0f.json -- $P/i36_driver.py cli next 0f
$R record --clock 1795784400 --out $D/dashboard_schema/store.json --seed $S/schemas=schemas \
  --seed $S/broken=broken --seed $S/cases.json=cases.json -- $P/ds_driver.py cases.json
$R replay $D/ids36/*.json -- <target>/debug/examples/replay_port ids36
$R replay $D/dashboard_schema/*.json -- <target>/debug/examples/replay_port dashboard_schema
```

## dashboard_jsonl and dashboard_derive (#12029 P2b)

Seventeen runs of the frozen Python reference (architect commit
`0fbbc81eed`), recorded on 2026-11-27 with `--clock 1795784400` and replayed
in `tests/replay_jsonl_derive.rs` against `examples/replay_port.rs`, which
hands each to the library's own driver mirror (`dashboard::pyjsonl` and
`dashboard::pyderive`, `replay_cases`). Every store and document is
synthetic. No recording declares fakes: neither module starts a process.

- `dashboard_jsonl/`: `driver.py`, copied beside `dashboard_jsonl.py` as
  `dj_driver.py`, twelve recordings. `pure` covers `canonical` (sorting,
  escapes, floats, a 30-digit integer, `NaN` and both infinities refused, a
  repeated key), `render_line`, `render_file`, `sort_ids` (byte order, not
  UTF-16 order), `sha256` and `changed_keys`. `parse` covers every
  `parse_file` arm: blank lines, CRLF, each JSON error, a BOM, each shape,
  `sv` and `version` refusal, a duplicate id and three UTF-8 errors. `read`
  covers `read_coll`, `collections` (the change-log names, hidden files) and
  `read_changes`. `append` is the only recording that writes, under
  `append/` in the sandbox: a fresh log, an empty batch, `seq` continuing, a
  torn tail, invalid trailing lines, monthly rotation (torn or not, the
  first valid entry dating it, a non-string or missing `ts`, an existing
  target overwritten), a 20,000-byte line across the 8 KiB scan window, a
  BOM line, a negative `seq` and a blank log. `fsck` covers clean, damaged
  and missing stores. `cli-*` run the module's `fsck [ROOT]` command line.
- `dashboard_derive/`: `driver.py CASES.json`, copied beside
  `dashboard_derive.py` and `ids36.py` as `dd_driver.py`, five recordings.
  `predicates` covers the predicates, `decision_counts`, `tally` (with and
  without `interactive`) and the run windows (Unicode digits, a final
  newline, impossible dates). `ids` covers the base-34 id space, a full
  prefix and every retire arm; one case reads the frozen clock. `times`
  covers the activity times (offsets kept in `isoformat()`), `stamp_progress`
  (Python `==` across `1`, `1.0` and `True`), the stale lists, `goal_sessions`,
  `ordered` and `by_acted_on`. `pending` covers every owner-event kind and
  `request_queue`.

Not recorded: values Python cannot hash or iterate (a list `goal`, a `null`
`sessions`) end in a traceback; a lone surrogate cannot be held by a reader of the port
(the write commands of `dashboard-db` refuse it, #14221);
`snapshot(store, colls)` needs a live `Store`. Regenerate with the modules
and drivers copied to a sandbox directory `P` and each recording's `files`
laid into `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/dashboard_jsonl/append.json --seed $S/append=append \
  -- $P/dj_driver.py append/cases.json
$R record --clock 1795784400 --out $D/dashboard_derive/ids.json --seed $S/ids.json=cases.json \
  -- $P/dd_driver.py cases.json
$R replay $D/dashboard_jsonl/*.json -- <target>/debug/examples/replay_port dashboard_jsonl
$R replay $D/dashboard_derive/*.json -- <target>/debug/examples/replay_port dashboard_derive
```

## dashboard_store (#12029 P2c)

Five runs of the frozen Python reference (architect commit `0fbbc81eed`),
recorded on 2026-11-28 with `--clock 1795784400` and replayed in
`tests/replay_store.rs` against `examples/replay_port.rs`, which hands each
to the library's driver mirror (`dashboard::store::py`, `replay_cases`).
Every store, document and schema is synthetic. No recording declares fakes:
the module starts no process.

- `dashboard_store/`: `driver.py CASES.json`, copied beside
  `dashboard_store.py`, `dashboard_jsonl.py` and `dashboard_schema.py` as
  `dst_driver.py`, which points `dashboard_schema.SCHEMA_DIR` at the
  sandbox's `schemas/`. `dir` covers versions, `if_version` (0, stale, a
  string, a bool, a float), every id refusal (a trailing newline passes, as
  Python's `$` does), bodies, the old mirror shape and bad `version` values,
  all-or-nothing batches, timestamp normalization (Unicode digits included),
  float and big-integer bytes, `order_by` across every value kind, the
  collection listing, the brief and status-update refusals, `seed_meta`,
  `add`, the prune log and the `DASHBOARD_*` environment. `jsonl` covers the
  collection files, the change log (read back, since `changes*` files are
  left out of the written-file comparison), schema warn, enforce and off,
  `NaN` refused, reserved names, the other-format and migrate guards, corrupt
  collection files, a change log that cannot be opened and a torn one.
  `errors` covers a missing root, a root that is a file, a lock file that is
  a directory, corrupt documents, a prune log that cannot be written (the
  delete is refused) and a replace that fails midway in both formats,
  including a rollback that fails on the same read-only directory and
  leaves an earlier write in place, as the prototype does. `lock` holds the
  store lock from another open file description for a few hundred
  milliseconds: a write waits for it, a read does not.

Not recorded: `add` on a jsonl store (its id is random; the dir case removes
the file after reading it back); a lock held past the port's bounded wait
(the prototype waits forever;
`a_lock_that_cannot_be_taken_is_an_error_and_writes_nothing` covers the
port); the pytest live-store refusal. The port also writes its writer-class
claim (#12029 AC2) into `.lock`, which the comparison leaves out. Regenerate
with the modules and driver copied to a sandbox directory `P` (a canonical
path, e.g. under `/private/tmp` on macOS) and the case lists and `schemas/`
in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/dashboard_store/dir.json --seed $S/schemas=schemas \
  --seed $S/dir.json=cases.json -- $P/dst_driver.py cases.json
$R record --clock 1795784400 --out $D/dashboard_store/driver-usage.json -- $P/dst_driver.py
$R replay $D/dashboard_store/*.json -- <target>/debug/examples/replay_port dashboard_store
```

## dashboard_ids and dashboard_qual (#12029 P2d)

Six runs of the frozen Python reference (architect commit `0fbbc81eed`),
recorded on 2026-11-28 with `--clock 1795784400` and replayed in
`tests/replay_ids_qual.rs` against `examples/replay_port.rs`, which hands
each to the library's driver mirror (`dashboard::pyids` and
`dashboard::pyqual`, `replay_cases`). Every store, document, counter file
and brief registry is synthetic. No recording declares fakes: neither
module starts a process. Each driver points the modules' defaults at the
sandbox root: the default store is `local/owner-queue`, the brief registry
`local/briefs/registry.jsonl`, the schemas `schemas/`.

- `dashboard_ids/`: `driver.py CASES.json`, copied beside `dashboard_ids.py`,
  `brief_ids.py`, `ids36.py`, `dashboard_derive.py`, `dashboard_store.py`,
  `dashboard_jsonl.py` and `dashboard_schema.py` as `di_driver.py`, three
  recordings. `functions` covers `next_id` per prefix across every id
  collection (and a collection outside them), `used` and `free_count` with
  odd ids (`A1`, `a02`, `A0o`, `A0l`, `A0F`, `A00`, `Azz`), the counter
  file (`record_issued` past the top id and at `zz`, so `next` wraps to
  `01`; refused digits; a hex-era `int` counter; a string with a final
  newline; non-object and broken files), a corrupt document, the
  other-format guard, a jsonl store and the brief space. `retire` covers
  `retire_apply` dry and applied (the archive line, the prune log with the
  stored version, a second run doing nothing), `retire_plan` across every
  prefix and collection (a non-string title, a 200-character cut of
  `asked`), every finished kind, `keep`, the 24 h guard, `age_days` (an
  `int` and a `float`), a floor of `00` that frees no id, and an archive
  directory that cannot be created (every row skipped, nothing deleted).
  `floor` fills 863 open items on the default root and covers the usage
  pass (the 48 h rule, `interactive`, `parked`, a blank `relayed_at`, a
  `relayed` status with no time), the 289-free floor after it, and the
  command line: `retire` dry (the usage-pass preview) and `--apply`, with
  and without `--now`, and the listing with and without `--age-days`.
- `dashboard_qual/`: `driver.py CASES.json`, copied beside
  `dashboard_qual.py`, `dashboard_store.py`, `dashboard_jsonl.py` and
  `dashboard_schema.py` as `dq_driver.py`, one recording. It covers `split`
  (each digit rule, a final newline, an empty local id), `qualify`,
  `store_sid` (an S id in `meta/state`, the default root as `S14` after
  path normalisation, every non-S-id value, a missing and a corrupt
  `meta/state`, a jsonl store), `resolve` (the owner hint), `with_qualifier`
  on `items` (replacing a stored `qualified` key) and other collections,
  and the alias rules (malformed rules dropped, an own document kept, a
  bad collection name raised).

Each directory also holds a `driver-usage.json` run. Not recorded:
`next_id` returning `None` (a full prefix; the `dashboard_derive/ids`
recording covers it); a delete refused by a version conflict between the
plan and the delete (`a_refused_delete_leaves_the_archived_item_in_place`
covers the port); a bad `--now` or `--age-days` value and an exhausted
brief space, which end in a traceback; a symlinked default root. Regenerate
with the modules and drivers copied to a sandbox directory `P` and the case
lists in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/dashboard_ids/floor.json --seed $S/ids-floor.json=cases.json \
  -- $P/di_driver.py cases.json
$R record --clock 1795784400 --out $D/dashboard_qual/cases.json --seed $S/qual-cases.json=cases.json \
  -- $P/dq_driver.py cases.json
$R replay $D/dashboard_ids/*.json -- <target>/debug/examples/replay_port dashboard_ids
$R replay $D/dashboard_qual/*.json -- <target>/debug/examples/replay_port dashboard_qual
```

## owner_answers and pending-answers (#12029 P2e)

Eight runs of the frozen Python reference (architect commit `0fbbc81eed`),
recorded on 2026-11-28 with `--clock 1795784400` and replayed in
`tests/replay_owner_answers.rs` against `examples/replay_port.rs`, which
hands `owner_answers` to the library's driver mirror
(`dashboard::pyanswers`, `replay_cases`) and `pending-answers` to the
port's command line (`dashboard::pyanswers::cli`). Every store is
synthetic. No recording declares fakes, and the command writes nothing.

- `owner_answers/`: `driver.py CASES.json`, copied beside
  `owner_answers.py`, `pending-answers.py`, `dashboard_derive.py`,
  `dashboard_qual.py`, `dashboard_store.py`, `dashboard_jsonl.py`,
  `dashboard_schema.py` and `ids36.py` as `oa_driver.py`; the default store
  is `local/owner-queue` under the sandbox root. `cases` covers `pending`
  on the default root with every event kind and every relay rule
  (`relayed` true, a string and a blank string, `relayed_at`, a note
  starting "Relayed" after a space, "Acknowledged"), multi-decision `subs`,
  linked and unlinked Architect Do, self-test canaries (flag and title),
  due, future and unparseable parks, clarify chips, parked items, the
  frozen clock (no `now`), and the ILIO split under
  `DASHBOARD_ACTOR=architect-ilio`; `qualified` (`S14` on the default root,
  `meta/state`'s S id, bare on an unknown store, `owner_command` bare, an
  existing `qid` replaced, a `meta/state` that is not an object);
  `resolve_id` (bare, own, another store's S id); a jsonl store, the
  other-format guards, a bad jsonl line, a corrupt document, a collection
  that is a file and an unreadable directory (mode `000`, restored at the
  end); and `main`, the script's `__main__` block: the default root,
  `--root`, `$DASHBOARD_ROOT` (set, empty), the ILIO trial, the three exit
  codes, `--help`, a missing value, an unknown flag and an abbreviation.
- `pending-answers/`: the script's own command line on seeded stores:
  `listed` and `env-root` (every per-kind line: Architect Do with missing
  task and session, nudge with and without a session, a
  `status_requested_at` request, the ledger suffix, `owner_command`'s bare
  id, a session store's `S0c:` ids), `empty` (exit 0), `not-a-dir` (exit 2,
  the `OSError` line), `help` and `bad-arg`.

Not recorded: an `interactive` line from the command, whose text names the
questions session (`tm-architect`), which the recorder refuses
(`interactive_line_matches_the_script` pins it; the `pending` cases cover
the event); a `StoreError` from the command, which ends the script in a
traceback (the port prints its last line and exits 1); the default root
outside the sandbox. The two live folds have their own synthetic corpora,
checked against the frozen Python outside the replay tool:
`tests/fixtures/owner_answers/alert_corpus.json`
(`poller_owner_answers_follow_the_python_pending_rule`, the frozen
`fleet-poll.py` alerts) and `tests/fixtures/dashboard/tally_corpus.json`
(`tally_follows_the_python_rule_for_canaries_interactive_decisions_and_relays`,
the frozen `dashboard-db.py tally`). Regenerate with the modules and the
driver copied to a sandbox directory `P` and the case list and seed stores
in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/owner_answers/cases.json --seed $S/cases.json=cases.json \
  -- $P/oa_driver.py cases.json
$R record --clock 1795784400 --out $D/pending-answers/listed.json --seed $S/store=store \
  -- $P/pending-answers.py --root store
$R record --clock 1795784400 --out $D/pending-answers/env-root.json --seed $S/store=store \
  --env DASHBOARD_ROOT=store -- $P/pending-answers.py
$R replay $D/owner_answers/*.json -- <target>/debug/examples/replay_port owner_answers
$R replay $D/pending-answers/*.json -- <target>/debug/examples/replay_port pending-answers
```

## questions_rc and start-architect-questions (#12029 P2f)

Twenty-four runs of the frozen Python reference (architect commit
`0fbbc81eed`), recorded on 2026-11-28 with `--clock 1795784400` and
replayed in `tests/replay_questions_rc.rs` against `examples/replay_port.rs
questions_rc`, which hands every mode to the library's driver mirror
(`questions::cases::replay`). Every store, queue and pane is synthetic; the
session is `qna-alpha`.

`questions_rc/driver.py` is copied beside `questions_rc.py`,
`start-architect-questions.sh`, `dashboard_store.py`, `dashboard_jsonl.py`
and `dashboard_schema.py` as `qrc_driver.py`. It points both scripts at the
sandbox root, which stands for the checkout, and changes none of their text:

- `rc ARGS...` runs `questions_rc.main` with `ROOT` the sandbox root, the
  store at `local/owner-queue`, `HERE` empty (so `rc-restore.sh`,
  `rc-disconnect.sh` and `start-architect-questions.sh` run by bare name and
  the recording's fakes answer), `settle`'s 2 s sleeps as no-ops, and
  `-L trusty-replay-p2f` added to every tmux call.
- `start ARGS...` sources the launcher in `bash -c` with `$0` =
  `<root>/scripts/start-architect-questions.sh`, after two shell functions:
  `tmux` (adds `-L trusty-replay-p2f`) and `date` (the frozen instant for
  `-u +%H:%MZ` and `-u +%H:%M:%SZ`). `python3` (for `input-state.py` and
  `ARCH_Q_RC`) and `relay.sh` are fakes.
- `cases CASES.json` runs the pure functions: `open_ids`, `decide`,
  `rc_from_capture` and `url_from_capture` (on lines, and on pane text
  through `splitlines`), `settle` on scripted reads, `step`, `write_state`
  and `read_queue`.

The Architect ruling of 2026-11-28 (C1 to C4) holds as follows. The only
tmux the recordings reach is the recorder's `PATH` fake, and every recorded
call and canned answer names `-L trusty-replay-p2f`
(`questions_replay_tmux_calls_use_the_private_socket`). Every write is
under the sandbox root (`questions_replay_writes_stay_in_the_sandbox`). No
recorded path differs from another only by letter case
(`questions_fixture_paths_never_differ_only_by_case`). The port reaches a
`PATH` tmux only through `TmuxCli::on_path_with_socket`, which always
carries the socket; its live runner takes tmux from a fixed directory list
(`live_options_never_resolve_tmux_through_path`).

| Recording | Case |
|---|---|
| `rc-start`, `rc-on`, `rc-off` | Each action: its script and arguments, then `settle` re-reading the pane (a fake pane never changes, so `rc-on` and `rc-off` read it five times) |
| `rc-none-on`, `rc-none-down` | No action: the URL from the live pane (newest of two), and a stopped session |
| `rc-dry-run`, `rc-dry-run-off` | `--dry-run` (with an extra argument): no action, nothing written |
| `rc-env-paths` | `ARCH_Q_QUEUE` and `QUESTIONS_RC_STATE` (relative), a CRLF, CR and blank-line queue, a non-string status, an interactive `decision`, `/rc failed`, an action script that exits 1 |
| `rc-no-store` | No store directory, `QUESTIONS_RC_STATE` empty |
| `start-usage`, `start-bad-id`, `start-bad-flag`, `start-empty-arg` | Argument errors, exit 2 |
| `start-dry-down`, `start-dry-up` | `--dry-run` with the session stopped and running (the input-state read still runs) |
| `start-up-typed`, `start-up-relay`, `start-up-relay-fails`, `start-up-unknown`, `start-custom-queue` | A running session: duplicate ids, a queue without a final newline, every input state (typed, empty, suggestion, none, two lines), the relay prompt and its failure, a nested `ARCH_Q_QUEUE` |
| `start-no-config`, `start-config-file` | A stopped session with no Claude config dir, or a file in its place: exit 1 |
| `cases`, `driver-usage` | The pure functions, and the driver's usage |

Not recorded: the launch itself (`tmux new-session` and the `relaunch.log`
line), because its prompt names the default questions session, which the
recorder refuses; `start_launch_runs_only_on_the_private_socket_and_logs_the_url`
pins its argv and log line against the frozen script on a private `-S`
socket. A store error, a missing script and a tmux that cannot start end the
Python in a traceback; the port prints one line and exits 1. Where the frozen
scripts carry on after a failed tmux call or write (`capture-pane` exiting
non-zero, a failed queue append or `mkdir`, `new-session` failing, a failed
`relaunch.log` append), the port stops with exit 1 and writes nothing after
it. Each has its own test: `capture-pane` in
`rc_exits_1_and_keeps_the_state_file_on_a_failed_capture_pane` and
`start_exits_1_with_no_rc_line_on_a_failed_capture_pane`, the queue in
`start_exits_1_with_no_tmux_call_when_the_queue_dir_cannot_be_made` and
`start_exits_1_with_no_tmux_call_when_the_queue_append_fails`, `new-session`
in `start_exits_1_before_started_with_no_relaunch_log_on_a_failed_new_session`
and the log in
`start_exits_1_with_no_rc_line_when_the_relaunch_log_append_fails`. With
several ids, a failed append keeps the ids appended before it. A queue that is not
UTF-8 cannot be a recorded file.

D5, the default Claude config dir: with no `CLAUDE_CONFIG_DIR`, Python always
uses `$HOME/.trusty-tools/trusty-mpm/claude-config` and ignores `install.toml`
and `TRUSTY_MPM_CONFIG_DIR`. The port resolves the base through `install_paths`,
so `TRUSTY_MPM_CONFIG_DIR` or `install.toml` moves the dir (test:
`start_uses_trusty_mpm_config_dir_for_the_claude_config_default`). A malformed
`install.toml`, or a relative or empty config value, exits 1 with no
`new-session` and no `relaunch.log`, while ids already appended stay queued
(test: `start_exits_1_with_no_new_session_when_install_toml_is_malformed`). An
empty `HOME` resolves relative to the cwd; that edge is known and left as is,
because `tm` always sets `HOME`.

Regenerate with the scripts and the driver
copied to a sandbox directory `P` whose path has no symlink (the probe
compares canonical paths), each recording's `files` laid into `S/<name>` and
its `fakes.stubs` into `S/<name>.fakes.json`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/questions_rc
$R record --clock 1795784400 --out $D/rc-on.json --seed $S/rc-on/local=local \
  --fakes $S/rc-on.fakes.json --env ARCH_Q_SESSION=qna-alpha -- $P/qrc_driver.py rc
$R record --clock 1795784400 --out $D/start-up-relay.json --fakes $S/start-up-relay.fakes.json \
  --env ARCH_Q_SESSION=qna-alpha --env ARCH_Q_INPUT_STATE=input-state.py --env ARCH_Q_RELAY=relay.sh \
  --env ARCH_Q_RC=questions_rc.py --env ARCH_Q_RC_SLEEP=0 --env ARCH_Q_RC_TRIES=2 \
  -- $P/qrc_driver.py start D01
$R record --clock 1795784400 --out $D/cases.json --seed $S/cases.json=cases.json \
  -- $P/qrc_driver.py cases cases.json
$R replay $D/*.json -- <target>/debug/examples/replay_port questions_rc
```

## dashboard-db (#12029 P2g)

134 runs of the frozen Python reference (architect commit `0fbbc81eed`),
recorded on 2026-11-28 with `--clock 1795784400` and replayed in
`tests/replay_dashboard_db.rs` against `examples/replay_port.rs
dashboard-db`, which runs the port's command line (`dashboard::pydb::run`).
Every store, queue, ledger and config is synthetic (sample names only).
`footer-reminders.json` and `footer-reminders-json.json` were re-recorded
from the freeze `2b2096bf06` scripts (#12294): `il_remind.footer_line` now
cuts a note with `msg_limits.short` at 120 characters, so the 82-character
sample note shows whole; only `stdout` changed. Recorded the same way as
below, with `P/scripts` taken from the `2b2096bf06` scripts directory.
#12294: freeze `8f07e79e0f` refuses a decision, blocker or action with no
title or no `summary`/`detail` (`check_item_text`). Thirteen recordings wrote one
(`batch-ok`, `create-options-bad`, `create-options-not-list`, `create-subs-bad-rec`,
`create-subs-dup`, `create-subs-empty`, `create-subs-ok`, `jsonl-batch`, `jsonl-set`,
`set-allow-id`, `set-json-file`, `set-json-stdin`, `set-replace`); they were re-recorded from
that freeze with a `summary` added to the written item, so each still reaches
the rule it records. `validate-untitled` (new, same freeze) is `validate`'s
store plus untitled open items, for the `open item has no title` warning.
#14221: the live script counts an interactive `D` item as answered, exempts a
`brief_pending` item from the detail minimum and prints `asked interactively:`.
`../dashboard-db/awaiting.json` lists what waits for a run of it (a `stale`
recording must still differ in `stdout` alone). Its 17 `stale` recordings here,
`dashboard_derive/predicates` and 27 `new` cases were recorded from an export of
architect `7ed7c2638c`, and the list is empty. To record a new listing, with
the live `scripts/` exported to `P/scripts` (the drivers are copied into it):
`python3 -I tests/fixtures/dashboard-db/record.py <trusty-architect-replay> P/scripts`.
Not recorded, as each ends in a traceback or needs a schema: a lone surrogate
in the dir format and `NaN` in a nullable `questions` field
(`tests/dashboard_db_refusals_14221.rs`).

`dashboard-db/driver.py` is copied beside `dashboard-db.py` and the modules
it imports as `ddb_driver.py`. It points the script's checkout at the
sandbox root (the working directory): `dashboard_store.DEFAULT_ROOT` at
`local/owner-queue`, `dashboard_schema.SCHEMA_DIR` at `schemas/dashboard`,
`architect_config`'s default file at `local/architect.json`, `il_remind`'s
ledger at `local/il` and the questions state at `inbox/questions-rc.json`;
it sets argparse's program name to `dashboard-db.py` and changes none of the
script's text. The 25 recordings that touch a schema seeded the frozen
`schemas/dashboard`; that seed is kept once, verbatim, in
`../dashboard-db/frozen-schemas.json` (with the list of recordings that use
it), and `tests/replay_dashboard_db.rs` lays it back into each before the
replay (`dashboard_db_recordings_share_one_frozen_schema_copy`). Seeded
paths and hosts are neutral: status briefs under `sample/notes/`, tailnet
origins under `example.com`, and `set-specs` uses plain `/files/` URLs; the
legacy `/files/local/briefs/` specs form is pinned by
`reader_path_rewrites_the_legacy_brief_form` instead of a recording.

| Recordings | Case |
|---|---|
| `get-*`, `list-*` | qualified, bare and alias ids, another store's S id (exit 1), a missing doc (exit 1), a bad collection name (exit 2), `--status` |
| `set-*` | the new-id warning and `--allow-id`, the blind-overwrite conflict and a version conflict (exit 3), `steps`, task progress and goal refusals, `specs` normalisation with a tailnet config, the progress stamp kept and moved, the questions title and schema, the settings level, the sessions `site` block, a qualified or retired `A` id, bad JSON, `--json` from a file, a missing file and stdin, a body that is not an object, the level-lint warnings |
| `update-*` | progress stamp, touch, title URL, leaving `interactive` (`QUESTIONS_RC_KICK=off`), the recommended-option notice and both refusals, not found, a qualified id, a version conflict, a bad `--if-version`, questions, a goal refusal |
| `delete-*`, `pruned-*` | a delete with its prune-log line, not found, a version conflict; the log filtered by id and collection, and no log |
| `next-*`, `create-*` | the next id, the retired `A`, an empty prefix; every `items` default and refusal (`context`, string options, `subs`, a short D detail, a T without instruction), questions, goals, the counter file |
| `log-*`, `status-brief-*` | an entry (bare and qualified), empty text, another collection, not found; a brief added, moved to the front, refused by the schema |
| `summary*`, `requests-*`, `validate`, `fsck-dir`, `tally-*` | the resume lines (18 answers and the `more` line), the request queue as text and JSON, the whole-store check (exit 1), `fsck` on a dir store (exit 2), the tally line and JSON |
| `footer-*` | questions unlinked, linked (`rc` on), `rc` off, `$QUESTIONS_RC_STATE`, JSON; the reminders line present, nothing due, a failed read and no ledger; a tailnet link, an unusable config, a missing root, no interactive item |
| `batch-*` | set, update, delete and a meta set in one batch; `{ops: [...]}` on stdin; a conflict, a refusal, an empty list, an unknown op, a questions schema refusal |
| `usage-*`, `help-*`, `env-*` | argparse errors (no command, missing required arguments, an unknown command or flag, `--root` after the command), help, `$DASHBOARD_ROOT` and `$DASHBOARD_ACTOR`, a bad `$DASHBOARD_FORMAT` |
| `jsonl-*` | AC1 in the jsonl format: get, set, update with schema warnings, create, delete, batch, fsck, tally, summary, and a jsonl read of a dir store |

Intended divergences (#12029 P2g):

- (a) answer note: the port's `pending` appends `: <trimmed answer_note>` to a
  plain answered event as the bundled copy's `_with_note` does; the frozen
  `dashboard_derive.py:491` drops it. Pinned by
  `answered_text_carries_the_trimmed_answer_note`; the `owner_answers`
  replay applies it as `ANSWER_NOTE_DIVERGENCE`, and no `dashboard-db`
  recording holds an answer note.
- (b) in-process kick: leaving `interactive` runs one `questions::rc` pass on
  a worker thread after the store write released its lock, where the script
  spawns `questions_rc.py` detached. `update` waits for it at most
  `TMUX_TIMEOUT` (10 s); past that it prints `questions_rc kick failed: timed
  out after 10 seconds` and returns with the exit unchanged, and the pass
  ends with the process. Off under `QUESTIONS_RC_KICK=off`; an error is a
  stderr line with the exit unchanged. Pinned by
  `kick_runs_after_the_write_and_never_changes_the_exit_code` and
  `a_kick_slower_than_its_bound_is_one_warning_and_exit_0`; every recording
  that leaves `interactive` sets `QUESTIONS_RC_KICK=off`.
- (c) reminders through `datg`: the footer runs one bounded `datg --project
  <ledger> reminders --due --json` on `PATH` and formats the rows as
  `il_remind.footer_line`, where the script imports `datg` and `il_remind`.
  The `datg` fake in `footer-reminders*` answers with the rows the script
  read from the same `state.json`, so stdout matches; the replay test adds
  the one call (`DATG_CALL`) to the four recordings with a ledger. Pinned by
  `reminders_line_formats_the_datg_rows_as_il_remind_does` and
  `reminders_line_names_each_failure` (a spawn failure, a non-zero exit, a
  traceback, a bad row and a missing key each name their class). With
  per-PM state directories and `$TMUX_PANE` set, tmux names the directory,
  so the port runs `datg` and reads its `state.json missing` answer as no
  line, as the script's `isfile` is false; any other failure there is the
  `check failed` line
  (`reminders_line_is_absent_when_the_tmux_pm_has_no_ledger`).
- (d) uncaught exceptions: a list or an object as a sub-question `key` or, beside
  a title URL, as a `specs` `url`; a schema that cannot load, an `OSError` outside
  the store, a bad counter digit, a lock wait past 10 s and the writer-class
  refusal print one `<Class>: <msg>` line and exit 1, where the script prints
  a traceback. `a_create_whose_counter_cannot_be_written_exits_1_after_the_write`
  pins the counter case: the document is written first, as in the script.
- (e) help example: the top help's `status-brief` example is `MB0be9
  sample/notes/x.md`, where the frozen help names a path under the
  Architect's private brief directory. `help-top` was recorded from the
  frozen script and holds the port's example in that one place; pinned by
  `help_names_a_neutral_status_brief_example`.

The schema subset gained `\d \D \s \S \w \W` (also in a class) and the `\n
\t \r \f \v` escapes for this slice: the frozen `items.schema.json` uses
`^[^/\s]+/\S+\.md$` and `^[^\n]{1,120}$`
(`status_brief_pattern_matches_python_whitespace`). The shared lock is
`dashboard_db_writes_take_the_shared_store_lock` (AC2). Not recorded: a
traceback (the probe refuses the script's own frames outside the sandbox,
e.g. a bad `$DASHBOARD_SCHEMA`), the kick itself (it reaches tmux), a lock
wait. Regenerate with the frozen `scripts/` and `schemas/` exported to a
sandbox directory `P` whose path has no symlink, the driver copied in as
`P/scripts/ddb_driver.py`, and each recording's `files` laid into `S`. After
recording, move the `schemas/` seed into `frozen-schemas.json` and write the
(e) example into `help-top`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/dashboard-db
$R record --clock 1795784400 --out $D/tally-text.json --seed $S/local=local \
  -- $P/scripts/ddb_driver.py --root local/owner-queue tally
$R record --clock 1795784400 --out $D/footer-reminders.json --seed $S/local=local \
  --fakes $S/datg-rows.json -- $P/scripts/ddb_driver.py --root local/owner-queue footer
$R replay $D/*.json -- <target>/debug/examples/replay_port dashboard-db
```

## dashboard_updates and dashboard_attach (#12029 P2h)

Twenty-four runs (21 updates, 3 attach) of the frozen Python reference (architect commit
`0fbbc81eed`), recorded on 2026-11-28 with `--clock 1795784400` and
replayed in `tests/replay_dashboard_updates.rs` against
`examples/replay_port.rs`, which hands each to the library's driver mirror
(`dashboard::pyupdates::cases::replay`, `dashboard::pyattach::cases::replay_cases`).
Every store, inbox line, schedule and upload body is synthetic: task ids are
`Tq…` samples, sessions `pm-…`. No recording declares fakes. Every
`ar-` id the public-leak `ARCH_ID` rule matches is the lint's `T01`
placeholder, written with a trailing `@1127` or as a whole quoted value
where the rule allows it. The cases no allowed form can carry (the id in parentheses,
after `é`, before `_`, `é` or a capital, as a whole command-line argument,
and quoted in the jsonl store's schema warning) are counted in
`scripts/public_leak_baseline.tsv`.

- `dashboard_updates/`: `driver.py`, copied beside `dashboard_updates.py`,
  `dashboard_store.py`, `dashboard_jsonl.py` and `dashboard_schema.py` as
  `du_driver.py`; it points the store root at `local/owner-queue`, the
  inbox at `inbox` and the schemas at `schemas/dashboard` under the sandbox
  root. `cli-*` run the script's `main`: the ingest pass on a seeded store
  and inbox in both formats (tags, bare ids, Unicode spaces and digits,
  handbacks, task notes, the owner answer, relay and done entries, the
  72 h floor, duplicates, a numeric `ts`, the 400-character cut), `note`
  with and without an inbox and with `--by` first, the four bad-usage forms
  (exit 2), a listing that fails (a corrupt document, a torn jsonl line:
  an `errors` entry and exit 0), `$DASHBOARD_ROOT` and `$DASHBOARD_INBOX`
  set and empty, no store, extra arguments, and `updates` values that are a
  string, a dict and a list holding a `True` `at`. `cases-dir` and
  `cases-jsonl` run the functions: `one_paragraph`, `TAG`, `BARE`,
  `HANDBACK` (backtracking, lookarounds, `\b`, Unicode `\d` and `\s`), the
  three line parsers, `candidates` (CRLF and CR line ends), `item_entries`,
  `pick_task_items`, `stale_notes`, `annotate_stale`, `ingest` twice (no
  new entry the second time), a one-hour window, `add_note`, a missing
  root, and the `TypeError`s of an unhashable `at` and a non-iterable
  `updates`.
- `dashboard_attach/`: `driver.py CASES.json`, copied beside
  `dashboard_attach.py`, `dashboard_il.py`, `dashboard_store.py`,
  `dashboard_jsonl.py` and `dashboard_schema.py` as `da_driver.py`; an upload
  body is read from the file the case names. `cases-dir` and `cases-jsonl`
  cover `clean_name` (NFC composition, a singleton to ASCII, Hangul, the
  refusals, the 100-character cut), `content_type`, `max_bytes` (every
  fallback), `ITEM_ID` and `SESSION_RE` (a final newline), `_read_schedule`,
  `attach_dir` (each placement, a repeated name, the session store, the
  fallback on a missing or broken schedule), `_safe_dir` (a symlinked base,
  target and ancestor, a file base: refused with nothing made), `save`
  (`-2`, `-3`, an empty, oversize and short body), `record` (the cap, a
  string `attachments`), `handle_upload` (every refusal, each `il` label,
  a cap of 1 byte, a store that cannot be written: the saved file is
  removed) and `serve_file`.

The empty directories a case needs are made by `mkdir` cases (the recorder
keeps files only), and the symlinks are removed at the end of the list
(the recorder refuses one left in the sandbox). Intended divergence (#12029
P2h Q5): the owner-answer update text is `Owner answered <id>: ...`, where
the frozen script names the owner; the recordings were patched to the
port's text after recording (`answer_text_is_neutral`,
`item_entries_use_the_neutral_answer_text`). The jsonl recordings seeded the
frozen `schemas/dashboard`; the seed was removed after recording and
`tests/replay_dashboard_updates.rs` lays P2g's single copy
(`../dashboard-db/frozen-schemas.json`) back in (`WITH_SCHEMAS`).

Not recorded: `check_item` (not ported: no case calls it, and the server
button that does is not ported); a traceback from the command line (the
probe refuses the script's own frames), so the `TypeError` arms are covered
by the `cases` lists and the CLI's last-line form by
`dashboard_updates_writes_take_the_shared_store_lock`; an inbox file that is
not UTF-8 (the recorder keeps text writes only;
`an_unparseable_inbox_line_is_skipped`); a conflict between the listing and
the write (`a_conflict_is_reported_and_writes_nothing`); five record
conflicts (`record_retries_five_conflicts_then_gives_up`); the `-999` name
limit (`save_links_without_overwriting_and_numbers_collisions`). The NFC
tables are generated by `dashboard_attach/regen_nfc.py`. Regenerate with the
frozen modules and `schemas/` exported to a sandbox directory `P` (a
canonical path), the drivers copied in as `P/scripts/du_driver.py` and
`P/scripts/da_driver.py`, and the seed trees and case lists in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay
$R record --clock 1795784400 --out $D/dashboard_updates/cli-ingest-dir.json --seed $S/dir/local=local \
  --seed $S/dir/inbox=inbox -- $P/scripts/du_driver.py cli
$R record --clock 1795784400 --out $D/dashboard_updates/cases-jsonl.json --seed $S/jsonl/local=local \
  --seed $S/jsonl/inbox=inbox --seed $S/upd-cases.json=cases.json --env DASHBOARD_FORMAT=jsonl \
  --seed $P/schemas=schemas -- $P/scripts/du_driver.py cases cases.json
$R record --clock 1795784400 --out $D/dashboard_attach/cases-dir.json --seed $S/att/body=body \
  --seed $S/att/local=local --seed $S/att-cases.json=cases.json -- $P/scripts/da_driver.py cases.json
$R replay $D/dashboard_updates/cli-*.json -- <target>/debug/examples/replay_port dashboard_updates
```

## dashboard_add and dashboard_remind (#12029 P2i)

Five runs of the frozen Python reference (architect commit `0fbbc81eed`),
recorded on 2026-11-28 with `--clock 1795784400` and replayed in
`tests/replay_dashboard_add.rs` against `examples/replay_port.rs
dashboard_add`, which hands each to the library's driver mirror
(`dashboard::pyadd::cases::replay_cases`). Every store, ledger state and
body is synthetic: ledger ids use the `tt` code (`tt-T01`, `tt-G01`),
dashboard ids are `T..` and `G..`, sessions `pm-…`. No recording declares
fakes.

`dashboard_add/driver.py CASES.json` is copied beside `dashboard_add.py`,
`dashboard_remind.py`, `il_dashboard_sync.py`, `datg.py`, `il_remind.py`,
`dashboard-db.py` and the modules they import as `dar_driver.py`. It runs
each case the way the server's handler does after its guard and body read,
with three seams replaced by the case's scripted answers (architect ruling
Q4): `dashboard_add._run` for the ledger script, `datg.load_state` and
`datg.write_ops_ev`. Each answer is `{argv, rc, stdout | state, stderr,
raise}`; the driver prints every ledger call as `datg <argv>` (and `stdin
<ops>` for a batch) and `argv mismatch` when it differs from the case's, so
the replay asserts the port's calls one by one. `dashboard-db.py` runs in
the driver's process with its checkout at the sandbox root, so it reads the
frozen clock. The new item's fixed session name is a fleet session name:
the recordings were made with `--session` naming it, so they hold
`session-1`, and the replay test puts the name back before comparing
(`restore`).

| Recording | Case |
|---|---|
| `cases-add` | tasks with and without a goal (by `maps` and by id suffix), session and priority; a parked overflow task with reminders and its own `maps`; a parked task the dashboard refuses (no `done_when`); every body refusal (kind, title, done when, priority as `0`, `6`, `true`, `false`, `2.0`, `"3"`, session, goal, an inactive or unknown goal, an unknown session); an over-long `by` (uncaught); a goal with no ledger goal; the ledger's refusal with and without a message; blank `datg add` stdout (`IndexError`); a failed priority update (the mislabelled 502); a failed or unparseable state read, a timeout and a spawn failure after or at the add (502 `nothing was added`); a task missing from the state (`StopIteration`); a dashboard refusal (an empty goal); no answer left; the items and `il_steers` documents |
| `cases-goal` | no rank (dashboard rank max + 1), a free rank, a taken rank, rank `0`, `1000`, `true`, `2.5`, `""`; finish and title refusals; a failed mapping update; the ledger's refusal; a timeout |
| `cases-remind` | done, snooze with the default, 5 and 1440 minutes, snooze of a done reminder (409), done of a done one, no reminder and no task (404), an id with a final newline, every body refusal (id shapes, action, `n` and `minutes` as bool, float, string, out of range, explicit null), a failed or unparseable read, a failed batch, a spawn failure, a timeout (uncaught) |
| `cases-item` | `new_item` with and without the state (goal prefix, empty goal and title, `pct` as float and string, parked with and without overflow, reminders, ad-hoc and ranked goal priority, a task `maps`, an unmapped goal and its stderr warning, a `None` goal), `derived_instruction`, `park_body`, `_text` and `_int` |
| `driver-usage` | the driver's usage line (exit 2) |

The `il_steers` documents take random ids, so the `steers` case prints
their data sorted and removes them. Not recorded: a `dashboard-db` timeout
(in process it cannot time out), the writer-class refusal and the shared
lock (`add_writes_take_the_shared_store_lock`,
`a_store_claimed_by_the_rust_writer_refuses_with_nothing_written`), an
id-less create (`an_id_less_create_answers_201_with_an_empty_dash`), a
failed notice (`a_failed_notice_escapes_the_handler_after_the_item_is_written`)
and the live `datg` on `PATH` (`datg_runs_from_path_end_to_end`).
Regenerate with the frozen `scripts/` and `schemas/` exported to a sandbox
directory `P` with no symlink in its path, the driver copied in as
`P/scripts/dar_driver.py`, and the case lists in `S`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/dashboard_add
$R record --clock 1795784400 --env TZ=UTC --session <the item session> --out $D/cases-add.json \
  --seed $S/cases-add.json=cases.json -- $P/scripts/dar_driver.py cases.json
$R record --clock 1795784400 --env TZ=UTC --out $D/driver-usage.json -- $P/scripts/dar_driver.py
$R replay $D/cases-add.json -- <target>/debug/examples/replay_port dashboard_add
```

## statusline-tee (#12030 P3a)

Twenty-six runs of the frozen `statusline-tee.sh` (architect commit
`2088d57a4b`), recorded on 2026-11-28 under the sandbox's `/bin/bash` (3.2)
and replayed in `tests/replay_statusline_tee.rs` against the shipped
`trusty-architect-statusline-tee`, which needs no clock and no example arm.
Every recording is the recorder's capture of the script's real output; none
was written or edited by hand. Payloads are synthetic statusLine JSON with
neutral `/sample/...` paths; accounts are `@example.com`.

tm is `TM_BIN=/bin/sh`, so `"$TM" statusline "$@"` runs the sandbox file
`statusline` as a shell script with the arguments after it. The stand-in
copies its stdin to `stdin-seen-by-tm`, so the written-file channel holds
the exact bytes tm received, and prints its arguments. The recorder feeds
stdin as text: NUL bytes and any newline run fit, bytes that are not UTF-8
do not (`shipped_passes_non_utf8_stdin_through_byte_for_byte` covers those
on the binary). The recorder scrubs a `.sh` program's directory as `{PROG}`,
as it does for a `.py` script, because bash names the script in its error
lines (`record_scrubs_a_shell_scripts_own_directory`).

| Recording | Case |
|---|---|
| `rate-limits`, `no-trailing-newline`, `trailing-newlines`, `crlf`, `nul-bytes` | the cache written over an old one or into an inbox without one; every trailing `\n` stripped, a `\r` kept, NUL bytes dropped |
| `no-rate-limits`, `rate-limits-unquoted`, `empty-stdin` | no `"rate_limits"` literal: the old cache untouched; tm still runs on empty stdin |
| `extra-args` | arguments passed unchanged, an empty one included |
| `tm-fails`, `tm-exit-42`, `tm-signal`, `tm-no-read-large` | tm's stdout, stderr and code (1, 42, 128 + SIGTERM); a 140 kB payload tm never reads |
| `missing-inbox`, `inbox-is-a-file` | the cache write fails silently; tm runs |
| `tm-missing`, `tm-not-executable`, `default-tm-missing`, `default-tm-empty-env`, `default-tm-not-executable` | 127 and 126, at `TM_BIN` and at the default `$HOME/.cargo/bin/tm` (an empty `TM_BIN` counts as unset) |
| `account-config-dir`, `account-empty-override`, `account-default-dir` | `CLAUDE_CONFIG_DIR`, an empty `USAGE_CLAUDE_JSON`, the default config dir |
| `account-missing`, `account-two-matches`, `account-empty-value` | an empty account line; the first text match wins (a space before the colon never matches) |

Divergences, each with its test:

- **stderr where tm cannot start or dies by a signal** (Architect ruling Q4):
  bash prints `<script>: line 30: <path>: No such file or directory` (127) or
  `Permission denied` (126), and a job line with pids on a signal; the port
  prints one `trusty-architect-statusline-tee: <path>: <error>` line and
  nothing on a signal. Those six recordings compare stdout, exit code and
  writes only (`statusline_tee_stderr_divergences_are_only_the_ruled_cases`).
- **A failed write or rename removes the temp file.** The script leaves a
  partly written `.statusline-usage.<pid>`, and its `mv` onto a directory
  named `statusline-usage.json` moves the temp file into it; the port's
  rename fails and it removes the temp file
  (`a_cache_path_that_is_a_directory_fails_open_and_leaves_no_temp_file`).
  The temp name holds a pid, so neither case can be recorded.
- **A `.claude.json` holding a NUL byte**: BSD grep prints `Binary file ...
  matches` and the script caches that text as the account; the port reads
  the bytes and finds the address
  (`a_claude_json_holding_a_nul_byte_still_yields_the_account`).
- **NUL bytes in stdin under bash 5** print `warning: command substitution:
  ignored null byte in input`; bash 3.2 (the recordings) and the port print
  nothing.
- **The default inbox** is `<working directory>/inbox`: the binary has no
  script directory, so its working directory (the Architect checkout) stands
  for `<scripts>/..`. Every other path is resolved as the script does
  (`paths_follow_the_script_defaults_and_treat_empty_as_unset`). An unset
  `HOME` reads as empty, where the script stops under `set -u`.
- **The default `.claude.json`** (no `USAGE_CLAUDE_JSON`, no
  `CLAUDE_CONFIG_DIR`) is `<config dir>/.trusty-tools/trusty-mpm/claude-config/.claude.json`,
  the config dir from `install_paths::config_dir`. With no
  `TRUSTY_MPM_CONFIG_DIR` and no `install.toml` `config_dir` it is the
  script's `$HOME/...` path byte for byte; a `HOME` ending in `/` loses the
  script's `//` (the same file)
  (`default_claude_json_is_the_scripts_path_for_a_plain_home`). The script
  reads neither override; the port follows both, as tm does
  (`default_claude_json_follows_install_paths_overrides`). An unset or empty
  `HOME`, a relative `TRUSTY_MPM_CONFIG_DIR` or a broken `install.toml`
  leaves no default, so the account line is empty and tm still runs; the
  script reads `/.trusty-tools/...` for an empty `HOME`
  (`an_unresolvable_claude_config_leaves_no_claude_json`,
  `an_unresolvable_claude_config_fails_open_with_an_empty_account`).
- **A shebang-less executable** as tm: bash runs it as a shell script; the
  port fails to start it (126).

The account rule is the script's `grep -o` / `sed` text rule, not the
poller's `detect_account` JSON read
(`account_rule_table_matches_the_shell`, `account_rule_differs_from_detect_account`).

Regenerate with the frozen script exported to a sandbox directory `P`
(never the live checkout), each case's input files laid into `S/<case>`:

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/statusline-tee
$R record --out $D/rate-limits.json --stdin-file $S/rate-limits.stdin --env TM_BIN=/bin/sh \
  --env 'SUPERVISOR_INBOX_DIR={ROOT}/inbox' --env 'USAGE_CLAUDE_JSON={ROOT}/cfg/claude.json' \
  --seed $S/rate-limits/statusline=statusline --seed $S/rate-limits/inbox=inbox \
  --seed $S/rate-limits/cfg=cfg -- $P/statusline-tee.sh
$R replay $D/*.json -- <target>/debug/trusty-architect-statusline-tee
```

## task_pulse, task_tag, task_steer, task_reconcile, factory_tasks, work_driver and goal_reconcile (#12471 item e)

The #12293 AC1 replay clause: eighty-six runs of the W3d2 and W3d3 task
scripts, replayed in `tests/replay_tasks_w3d.rs` against
`examples/replay_port/tasks_w3d.rs`, which runs each script's
`trusty-architect-tasks` verb. `gen_tasks_w3d.py` holds every case and
records them; every input is synthetic (`aq-` ledger ids, `pm-` session
names, a PM transcript as `inbox/pm-messages.jsonl`, and `tasks.db` as the
SQL text `local/cache/tasks.sql`). The Python reference is the Architect
checkout at `29498ef7cfc5bc9c208f0d1edecfc647600f1a24`, exported with
`git archive` to a temp directory. All runs use `--clock 1795784400`.

Each script runs through the `driver.py` in its directory. A driver points
the script's checkout at the sandbox root and its writes at the trial store
`local/cache/shadow`, where the port writes (#12293): dashboard updates as
lines of `dashboard-writes.jsonl`, the pulse and work-driver state, the
compliance misses, the push state, the consolidation marker and the trial
ledger. `task_reconcile` builds `tasks.db` from `tasks.sql` and removes it
after the run, on both sides. `work_driver.py` has no `main()`; its driver
runs `step()` on the port's `--cycle FILE` surface. A traceback is printed
as the one line the port prints. Since #12897 `task_tag.py` and the port
read the relay mode from `[pm] task_ref_mode` in tm's config.toml under the
sandbox `HOME` (`.trusty-mpm/config.toml`), name a removed `TASK_TAG_MODE` or
`local/task-mode`, and exempt a relay by flag only. The `task_tag` cases
were rewritten by hand to that rule, not recorded: the #12897 build ran
nothing on its host. A recording round against the bundled `task_tag.py`
replaces them. #13308 edited them by hand the same way: the default is
`refuse`, so `relay-no-config` and `relay-bad-config` refuse (exit 3), and
the warn and removed-setting cases set `task_ref_mode = "warn"`.

The five differences the first recording round found (#12471) are fixed in
the port and recorded: `add-long-text` (1300 characters of steering text),
`relay-voice` (since #12897, a voice marker exempts nothing), `seed-dry-run-ids` (a dry run names one next id for every
session), `usage-no-cmd` (the usage wraps as argparse does), and
`seed-dry-run-no-log` and `signals-dry-run-no-log` (a dry run creates no
trial log).

#12294 re-recorded `task_steer` against the freeze 2b2096bf06 export: the
script sends the patch on stdin (`--json -`), so its driver reads it there,
and a refused update prints `task_steer: steering line not written for
<ref>: ...`. The driver refuses a trial-log write it cannot make as
dashboard-db refuses (exit 2, one line); `add-write-refused` records it. The
other eleven recordings did not change.

#12294 C4b re-recorded `work_driver` against the freeze 052219389e export
(Architect `068c6d5478`): the 24 h cue cap writes one info `cap` row per
idle episode and raises no `work_driver_maxed` alert. `cap-alert` is
re-recorded as `cap-info` (no `alert` line on stdout, no `maxed_alerted` in
the state, the cap row carries `level` and `detail`). The other twelve
recordings, `repeat-episode` among them, did not change.

Not recorded:

- The default `--by tm-architect` of `task_steer.py add` is a session-shaped
  token that a recording refuses, so every steering case passes `--by`.
- `factory_tasks.py` with an unknown command (argparse's `invalid choice`)
  and `-h`: the port's text differs (#12471 follow-ups).
- A tm config.toml that cannot be read (a directory in its place); `tests/tasks_w3d2_tag.rs` covers it.

Regenerate (never inside the live checkout):

```sh
git -C <architect> archive <sha> scripts | tar -x -C $TMP
python3 -I -B tests/fixtures/replay/gen_tasks_w3d.py $TMP/scripts <target>/debug/trusty-architect-replay [script...]
```

## dashboard_feed and board_feed (#12299 W4b slice 5)

The #12032 replay criterion, carried into #12299: twenty-eight runs of the
frozen `dashboard_feed.py` (15) and `board_feed.py` (13), replayed in
`tests/replay_feeds.rs` against `examples/replay_port/tasks_w3d.rs`, which
runs the `trusty-architect-tasks dashboard-feed` and `board-feed` verbs.
`gen_feeds.py` holds every case and records them. The Python reference is
the Architect checkout at `13d320864616d09fdef923f4016adfd5647ba0f8`,
exported with `git archive` to a temp directory. All runs use
`--clock 1795784400`. Every input is synthetic: `pm-` session names, `s-`
session ids, `owner-a`/`org-b` boards on `host.example.com`, example.com
accounts; every `gh` call is a fake whose graphql argv is built from the
frozen `board_feed.items_query`.

Each script runs through the `driver.py` in its directory. A driver points
the script's checkout at the sandbox root and its default write paths
(`--out`, `--state`, `--store-root`) at the trial store
`local/cache/shadow`, where the port writes (#12292 item 3); the
`board_feed` driver takes `BOARDS` from the rig table's `boards` key, as
the port does. A `dashboard_feed` traceback is printed as its last line.
Seeded transcripts carry the copy time as their mtime, later than the
frozen clock, so every unfinished subagent reads as active on both sides.

Not recorded: a write path outside the trial store (the port refuses it
with exit 2; `tests/tasks_feeds_cli.rs`), a rig table that does not load
(the port prints `board_feed: ERROR ConfigError: ...`), and a `gh` timeout.

Regenerate (never inside the live checkout):

```sh
git -C <architect> archive <sha> scripts | tar -x -C $TMP
python3 -I -B tests/fixtures/replay/gen_feeds.py $TMP/scripts <target>/debug/trusty-architect-replay [script...]
```

Live mode (#14224, `TRUSTY_ARCHITECT_FEEDS_LIVE=1`): `tests/feeds_live_14224.rs`
replays the recordings a second time with the trial-store paths
renamed to the live ones; no recorded value is changed. One allowed
difference: `no-rig` is left out, because a board table that is missing, does
not load or lists no boards ends the live `board-feed` with exit 1 (the
script has its table in its code, so it cannot be missing). Not recorded yet: the
script changes after that commit, which are the tmux name restore (architect
`e9549f0413`) and the GitHub cooldown stamp (`a30b62c647`). `gen_feeds.py`
holds their cases under the names `dashboard_feed_live` and `board_feed_live`
(not in the default set). `../open_cases/14224-feeds.txt` lists every case
not compared in live mode, and `cargo test` prints each as `NOT RECORDED`.
Record them with the scripts at architect `354ab9ec57` or later, replay both
directories in that test file, then delete the lines (a test fails until then).

## architect_mcp (#12300 W4c)

Fifty-three runs of `architect-mcp.py` at the Architect freeze `0fbbc81eed`,
with `pm_intake.py`, `pm_cursor.py` and `task_tag.py` beside it, recorded
with `--clock 1795784400` and replayed in
`tests/replay_architect_mcp.rs` against `examples/replay_port.rs
architect_mcp`. `driver.py` (copied beside the frozen modules as
`am_driver.py`) puts the checkout at the sandbox root, counts the uuid4
nonces (`00000001`, `00000002`, ...) and points the status commands at the
stand-ins `datg` and `dashboard-db`, which the `serve-status-*` recordings
declare as fakes. `seeds.py` builds every inbox and stdin file; every
sender, text and id is made up, and no name has the `tm-` session shape
(the pane-pointer line is pinned by a unit test instead).

- `serve-*`: JSON-RPC sessions on stdin. `serve-malformed` is the
  malformed-request recording: undecodable JSON, blank lines, non-objects, a
  wrong `jsonrpc`, a non-string method, a notification, unknown methods and
  tools, non-object arguments, odd ids (`1e400`, a big integer, `NaN`,
  `-0.0`, a repeated key) and trailing data. The others cover the send
  refusals, a queue that exists, an inbox that is a file, a body store that
  is a directory, the reply reads (with and without a wait), and the status
  commands (ok and failing, truncated at 8 KB inside a character, missing).
- `reply-*`, `show-*`, `list-*`, `ack-*`: the Architect-side verbs.
- `reply-second`, `reply-force` and `reply-identical` are recorded from
  Architect `ed5ef9b910` (all four modules at that commit), where a second
  reply with changed text is written as a follow-up and the same text again
  writes nothing, exit 0 (#13503). The other recordings replay clean against
  that commit too.
- `help*`, `bad-arg-*`: the argparse paths. `--done` in `help-reply` and
  `bad-arg-reply-text-missing` was added by hand: the option is the port's
  own (#14516). So was the `codex wake:` line of `reply-ok-plain`.

Not recorded: a run that ends in a traceback (see the README's MCP bridge
departures), and a status command whose output is not UTF-8 (a fake's
answer is a JSON string); `src/mcp/tests.rs` covers both.

```sh
R=trusty-architect-replay; D=tests/fixtures/replay/architect_mcp
python3 -I $D/seeds.py $S          # $S: a scratch directory
cp $D/driver.py $P/am_driver.py    # $P: the frozen modules, under a path with no symlink
$R record --clock 1795784400 --out $D/serve-malformed.json --stdin-file $S/stdin/malformed.jsonl -- $P/am_driver.py serve
$R record --clock 1795784400 --out $D/list-all.json --seed $S/full/inbox=inbox -- $P/am_driver.py list
$R replay $D/*.json -- <target>/debug/examples/replay_port architect_mcp
```

## runtime_selftest

Twenty-five runs of the Architect's `runtime_selftest.py` (#12087), replayed in
`tests/replay_runtime_selftest.rs` against `examples/replay_port.rs
runtime_selftest`. `gen_runtime_selftest.py` builds every input and records;
`runtime_selftest/driver.py` runs the frozen script on the sandbox, with the
file ages, exec bits, SQLite file and dashboard replies that `case.json`
names; `shim.py` freezes the clock of the script's children and gives the
ledger the made-up code `zq` (`Options::prefix` in the port). The source
record is `tests/fixtures/runtime_selftest/source.json`.

Both sides run the sandbox's own `scripts/ilio.py` and
`scripts/ledger_spec_check.py`, small stand-ins: the port starts those Python
files, it does not port them. Not recordable: the traceback the script shows
when its sync child crashes (the Rust child prints one line), a timeout, and
the live Rust poller; `tests/runtime_selftest_checks.rs` covers those.

```sh
python3 -B tests/fixtures/replay/gen_runtime_selftest.py $FROZEN/scripts trusty-architect-replay
```

## Dashboard re-freeze at architect `bf50404ff8`

The dashboard sets were re-recorded from one Architect commit, `bf50404ff8`,
exported with `git archive` to a temp directory: `architect_mcp`,
`dashboard-db`, `dashboard_add`, `dashboard_attach`, `dashboard_derive`,
`dashboard_ids`, `dashboard_jsonl`, `dashboard_qual`, `dashboard_schema`,
`dashboard_store`, `dashboard_updates`, `ids36`, `owner_answers`,
`pending-answers`, `questions_rc` (each recording re-run through `record`
with its own recorded argv, stdin, env, files, fake stubs and clock, and the
program its section names), `dashboard_feed` and `board_feed`
(`gen_feeds.py`), and `../dashboard-db/frozen-schemas.json` (that commit's
`schemas/dashboard`). This replaces the commits named in the sections above
for the recordings that replay the same at that commit. The 33 recordings
whose output changed there (in `architect_mcp`, `dashboard-db`,
`dashboard_derive`, `dashboard_store`, `owner_answers` and
`dashboard_updates`) keep their earlier recordings and commits, each named in
its own `sources.json` row, as does `dashboard-db/help-top.json` (the help
at `bf50404ff8` names a private brief path). The owner-answer text in
`dashboard_updates` comes from `dashboard_updates/driver.py`: before the run
it replaces the owner name in `item_entries` with `$REPLAY_OWNER_NAME`
(default `Owner`).
