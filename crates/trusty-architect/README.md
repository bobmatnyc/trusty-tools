# trusty-architect

The Architect's scheduler and helper binaries (the `trusty-architect-*` set that `tctl` installs), plus the library trusty-mpm uses for the Architect: tmux access behind a trait and the guarded send path that never overwrites a typed draft.

Setup of these tools goes through the Architect: run the installer, then `tm architect`. The notes below are for contributors.

Leaf library for the trusty-mpm Architect, the one fleet session per user that
watches the other Claude Code sessions in tmux.

The crate holds the leaf contracts and Rust ports of the poller's pure logic.
The poller loop is reached through `tm architect <verb>`. The crate's 37 `trusty-architect-*` binaries ship in
the release archives and `tctl install` places them in `$CARGO_HOME/bin`.

## Parity baseline

The ports follow the Architect's live prototype, the scripts the live host runs
from `<prototype-dir>` (the Architect project's `scripts/` directory). The
classifier baseline is the copy inline in `fleet-poll.py`, the poller the host
runs; `fleet-classify.py` is a stale split of it and is not the baseline. The
other baselines are `input-state.py`, `quiet-sessions.py` and `self-ctx.py`,
which `fleet-poll.py` loads unchanged. The copy shipped under
`python/trusty-architect/` is not the baseline. `tests/parity.rs` compares the
Rust output with goldens the prototype Python writes, byte for byte, including
`json.dumps` key order and escaping; `tests/fixtures/parity/README.md` holds the
regeneration command. The prototype's tests that pass against `fleet-poll.py`
are ported by name in `tests/classify_ported.rs`, `tests/quiet_ported.rs` and
`tests/self_ctx_ported.rs`.

### Golden sources

Each golden of a swept script records the commit it was
recorded from: `source` (an Architect freeze, checked by
`golden_source::source_problems`) or `bundled_source` (the bundled
`python/trusty-architect/scripts`, checked by `bundled_source_problems`).

| Golden (`tests/fixtures/`) | Script | Source commit |
|---|---|---|
| `session/golden.json` | effort-governor, effort-send, turn-active, architect-idle | freeze `0fbbc81eed`; bundled `6ef3c3d5ad` for effort-governor |
| `session/golden_control.json` | session-relaunch, self-clear, fleet-restart | freeze `0fbbc81eed`; bundled `6ef3c3d5ad` for session-relaunch, rc-lib, architect_config |
| `ctxcycle/golden.json` | ctx-cycle (not bundled) | freeze `0fbbc81eed` |
| `ctxwatch/golden.json` | ctx-watch | bundled `6ef3c3d5ad` |
| `ilcron/golden.json` | il-cron | freeze `0fbbc81eed` (removals kept, see Cadence jobs) |
| `ilarchive/golden.json` | il-archive | freeze `0fbbc81eed` |
| `ilsync/golden.json` | il_dashboard_sync (not bundled) | freeze `57cb71a473` |
| `metail/golden.json` | meta_il (not bundled) | freeze `57cb71a473` |
| `hydrate/golden.json` | hydrate (not bundled) | freeze `0fbbc81eed` |
| `bootstrap/golden.json` | init, doctor (not bundled), architect-start | freeze `0fbbc81eed`; bundled `6ef3c3d5ad` for architect-start, architect_config |
| `secrets_client/dbro.json` | db-ro (not bundled) | freeze `0fbbc81eed` |
| `secrets_client/secret_run.json` | secret-run (not bundled) | freeze `0fbbc81eed` |
| `input_state/golden.json` | input-state | freeze `0fbbc81eed` |

The `il-cron` and `il-archive` goldens stay at the freeze: the port keeps
the freeze's behaviour where the bundled copy removed it, and each other
difference is a departure below. A golden that carries no source record has a
row in `tests/fixtures/sources.json`: its Python commit, or `unknown`.

### Parity gate

Some parity tests run a real Python and skip without it. With
`ARCHITECT_PARITY_GATE=1` a skip fails and names what is missing, and each test
prints `PARITY GATE <test> <writer>: <n> cases compared`; zero fails. A Python
that exits with a code the test does not expect fails with its code and stderr. The gate
uses made-up ledgers only. It needs `python3`, `ARCHITECT_SCRIPTS` (a
`scripts/` directory with `datg.py` and `ilio.py`) for `il_parity`, and
`TRUSTY_ARCHITECT_DATG_PY` (a `datg.py` with the act-gap rule) for
`ledger_fresh`. `dashboard_two_writers` and `ledger_factory_store` use the
bundled scripts unless `ARCHITECT_SCRIPTS` is set. So does
`ledger_lock_exclusion`, but its gate run needs a `datg.py` with `park-archive`,
which the bundled one lacks.

## What it provides

- `Tmux`: one tmux command per `run` call. `SystemTmux` spawns `tmux`
  (optionally `-S <socket>`); `FakeTmux` records every call for tests.
- `PaneId`: a tmux `%N` pane id. Targets are always exact ids, never names that
  tmux could prefix-match.
- `InputState`: the input-box states `no-prompt`, `empty`, `suggestion` and
  `typed`.
- `send_guarded`: sends keys only when the box reads `empty` or `suggestion`.
  Any other state returns `SendError::Refused` and sends nothing.
- `input_state_for_send`: the reading to pass `send_guarded`. It fails closed:
  a capture it cannot positively read as an empty or suggestion box (no
  rule-bounded box, an open dialog, a wrapped draft, a stray `❯` row, typed
  text beside a dim span) reads as `no-prompt` or `typed`.
- `classify_input`: `input-state.py`'s single-row classifier, kept exact for
  parity. It does not check that the row is the input box, and it reads a row
  with any dim span as `suggestion`.
- `classify`: `parse_pane`, `evaluate`, `fleet_plan_alerts` and `dedup` from
  `fleet-poll.py`'s inline classifier. Time is passed in as `now`.
- `quiet`: the parked-session list and the test-fixture session-name match.
- `self_ctx`: the Architect's own context from its newest interactive
  transcript. Directories are passed in; nothing reads the environment.
- `to_python_json`: JSON text in Python's `json.dumps` form.
- `poller`: the poller's sensors and `poll-state.json` (A3a), and the wake
  send path (A3b-1). `Waker::wake` types a one-line pointer into the
  Architect's input box only when the pane's live session is `tm-architect`
  and the box reads `empty` or `suggestion`; it presses Enter only when the
  box text equals the pointer, and erases only its own trailing text.
  `dispatch_wake` keeps the pending count until a send succeeds.
  A3b-2 adds the cycle and loop: `Runner::run_once` senses, dedups, appends
  to `alerts.jsonl`, wakes and saves, committing nothing before the alerts
  are written; `Runner::run_loop` holds `poll.lock` and sleeps once per
  cycle. `PollSession` never saves over a state file it cannot read.
  Nothing in this crate starts the loop yet; the Python poller stays the
  live one.
- `Clock` (`SystemClock`, `FakeClock`) and `ScriptedTmux`: the time and tmux
  seams the wake tests script.

A `SendReading` is neither `Copy` nor `Clone`: each send needs a fresh
reading of the pane.

```rust
use trusty_architect::{FakeTmux, Keys, PaneId, SendError, input_state_for_send, send_guarded};

let tmux = FakeTmux::new();
let pane = PaneId::parse("%12").expect("a %N pane id");
let reading = input_state_for_send("no input box on this screen");
let refused = send_guarded(&tmux, &pane, reading, Keys::Literal("hi"));
assert!(matches!(refused, Err(SendError::Refused { .. })));
assert!(tmux.calls().is_empty());
```

## Intent Ledger (`il`, `trusty-architect-il`)

The Intent Ledger reads and writes of `datg.py` and `ilio.py`, on the same
files (`.trusty-mpm/datg/[<session>/]state.json`, `log.jsonl`, `archive.jsonl`,
`.lock`), so going back to the Python is running it. This is the live `datg`
format, not the DOC-82 `dbatg` format of `ledger`.

```text
trusty-architect-il datg --project P digest --no-log
trusty-architect-il datg --project P add T --title X --goal G --done-when Y
trusty-architect-il datg --project P park-archive --dry-run
echo "$BLOCK" | ILIO_PROJECT=P trusty-architect-il ilio apply
```

One writer at a time (the Python's `.lock`, 10 s wait), atomic writes,
schema validation before every write, one `write` per log append. A refused or
failed write exits 2 with the ledger unchanged. `apply` writes the ledger only;
the dashboard store and steering log stay in Python. `hook`, `check-dispatch`
and `stamp` are ported as library functions (`il::hook`, `il::dispatch`,
`il::stamp`), replayed against freeze `78fc1e2888` goldens; the CLI
still refuses them. `il::hook_stop::run_hook_bounded` is the entry the
wiring is to call: a Stop hook's store work gets `HOOK_BUDGET` (1.5 s), after
which it fails open and writes nothing, and every skip prints one
`datg hook: <event> skipped: <reason>` line on stderr. `datg fresh` follows
`datg.py` at `78fc1e2888`: an act log that exists but cannot be read is
stale, and so is a SESSION block more than `config.fresh_gap_s` (default
3600 s) older than the newest act; each such verdict prints one stderr line.
`tests/il_golden.rs` replays a scripted session against the Python's output;
`tests/il_parity.rs` does the same on copies of the live ledgers, and passes
with a printed `SKIP:` line when python3 or the ledgers are not configured.

Departures from the Python (freeze `78fc1e2888`):

- The hook's ambient task mode is `[pm] task_ref_mode` in tm's `config.toml`
  (`tasks::track::tag_mode::read_mode`), not `$TASK_TAG_MODE` or
  `local/task-mode`; `tests/fixtures/hook/gen.py` sets the first, and
  `tests/hook_parity.rs` writes the same mode to the config.
- The Stop hook's store work is bounded (`HOOK_BUDGET`, `HOOK_LOCK_WAIT`)
  and its skips are logged on stderr; the Python waits on the store and
  fails open silently (#12298). `run_hook` itself keeps the Python's output.
- The ledger-close-to-dashboard step of `datg.py` (`close_on_dashboard`,
  Architect `b9538e34a3`, `9025095acf`, `b6f466e86f`) is not ported: no
  hook, check-dispatch or stamp golden needs it.

`park-archive [--id ID ..] [--dry-run]` moves parked tasks without a live
reminder to `parked.json` beside `state.json`; `park-restore ID` brings one
back unchanged. No new id reuses one that `parked.json` holds.
`tests/il_park_parity.rs` replays goldens from the frozen script
(`il/park/golden.json`, freeze `57cb71a473`), including a stop between the
two file writes. `datg_store.py` needs no port: `datg.py` takes only its two
size bars, and `meta_il.py` uses its lock on purpose, which reserves no
parked id (`metail`).

## Secondary guard (`secondary`, `trusty-architect-secondary-guard`)

The port of `secondary-guard.sh`, `secondary-guard.py`, `secondary_users.py`
and `secondary_audit.py`: the hook that limits what the Architect does for a
secondary user (a per-user session whitelist and interaction classes; ops
never) and denies the channel tools in PM sessions.

```text
trusty-architect-secondary-guard pre-tool --role architect   # PreToolUse hook
SECONDARY_USERS_DIR=<checkout>/local/users trusty-architect-secondary-guard pre-tool --role pm
trusty-architect-secondary-guard prompt                      # UserPromptSubmit hook
echo "$REPLY" | trusty-architect-secondary-guard reply-check --user NAME
trusty-architect-secondary-guard begin --user NAME --channel KIND --space ID --request-id ID --text TEXT
trusty-architect-secondary-guard cancel                      # drop the staged request
```

`pre-tool` allows at once when `current.json` is absent, and otherwise denies
on any fault, nonzero exit or timeout (`SECONDARY_GUARD_TIMEOUT`, 4 s). Run it
from the checkout, or set `SECONDARY_USERS_DIR`; without either it denies.

`prompt` sets the limits for each turn. A prompt is marked when any line of it
starts with `[SECONDARY USER `:

- A marked prompt that takes the staged request runs under its user's grants.
- Any other marked prompt runs with every tool denied, and its context has a
  `GUARDED TURN:` line. Another user's request stays staged; a malformed record
  is removed.
- When the limits cannot be written, there is no users directory, or the hook
  input cannot be read, a marked prompt is blocked (`decision: block`).
- Only an owner prompt ends the limits: a prompt that is not empty, not marked
  and not automated (`[poll`, `[heartbeat`, `[handback`, `[relay`, `[mcp`,
  `[cross-session`, `[tm-`, the self-clear resume, the daily reconcile), that
  does not start with `<` or `/`, and that no program typed: a peer session's
  message, a heartbeat, a relay of the Architect's, hook feedback and the other
  starts in `hooks/machine_sent.rs`. A voice relay (`[... via Codex]`) and a
  dashboard chat post are the owner's. A prompt sent while the staged record is
  malformed does not end them either.
- An unmarked prompt that meets an unusable record may be a secondary user's.
  Live limits stay; with none, every tool is denied for that prompt, and stderr
  says why. The record is removed, so the next owner prompt works normally. A
  directory named `pending.json` stays: `cancel` removes an empty one; one that is
  not empty must be removed by hand in a terminal.
- The hook waits at most 1 s for the lock that `begin` and `cancel` take, and
  the Architect's live settings stop the hook after 10 s. If the lock stays held, the staged request's
  prompt is blocked with every tool denied. An owner prompt never waits when
  nothing is staged or a good request is; over an unusable record it runs with
  the live limits, or with every tool denied.

In a PM session the write tools cannot change `registry.json`, `current.json` or
`pending.json` in the users directory. **This does not cover `Bash`:** a shell
command can still write or remove these files.

The limits need the hook to run: a hook process that dies before its first write
leaves the turn as the turn before it was.

`begin` stages one request in `pending.json` and prints the prompt to submit for
it, as one line: the marker `[SECONDARY USER <name> via <channel> req <id>]`, then
the text with each whitespace run as one space and control and invisible format
characters removed. It exits 1, with nothing staged and nothing to submit, for a
user or channel that does not match `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, a text
that is then empty, a request id that is not printable ASCII without spaces
or `]`, while another request is staged, and when the line cannot be printed. If
stderr then says that the request may still be staged, run `cancel`.
The Python script's `begin` printed nothing.

`cancel` removes `pending.json`: a request whose prompt never came, a record that
nothing can use, or an empty directory in its place. Exit 0 says what was
removed; exit 3 means that nothing is staged; exit 1 means that it could not be
removed, as for a directory that is not empty. `begin` then works again. A turn
that is already running keeps its limits. The line that `begin` printed for the
cancelled request still gets no tools if it arrives late.

**Limit of `cancel`:** the guard does not remember the cancelled text. If a
sender submits that text without the marker after the cancel, it counts as the
owner's message and runs with every tool. This stays so until every sender
submits the line that `begin` prints ([#13886](https://github.com/bobmatnyc/trusty-tools/issues/13886), criterion 7).
The same holds when a prompt removes an unusable record: a raw line sent later
counts as the owner's too.

**A sender must submit that line unchanged, and nothing when `begin` fails.** The
marker identifies the message, so the line is still matched to its request, and is
never the owner's, when the text after the marker is cut short, re-wrapped or
Unicode-normalised on the way. The request waits, with no age limit, for a prompt
with its marker at the start of a line, or that has no marker and whose whole
text is the staged text. A prompt whose marker has another user, channel or id,
or lacks one, or that has two different markers, leaves the request staged and is
not the owner's.

The guard cannot recognise a sender that ignores the line: a message submitted
without the marker, or with its first characters cut off, is known only by a text
equal to the staged one apart from whitespace. With any other change it cannot be
told from an owner prompt.
`tests/secondary_parity.rs` replays the Python goldens;
`tests/secondary_fail_closed.rs` covers each write failing;
`tests/secondary_marked_limits.rs` covers the limits of a marked prompt;
`tests/secondary_match_cancel.rs` covers the request match and `cancel`.

### Separate runs: records and `sender_id`

A secondary user's request can run in its own Claude Code process. **Nothing
starts such a run yet, and no live setting uses its hooks**
([#13886](https://github.com/bobmatnyc/trusty-tools/issues/13886)).

`sender_id` is an optional field of a user in `registry.json`: the Google Chat
sender, `users/` and then 1 to 64 letters, digits, `_` or `-`. A request gets a
record only when exactly one entry has the message's id, no other entry has the
same name, the user is active and not in `burst.json`, and one channel of the
entry has both the kind and the id of the message's channel. A missing or malformed `sender_id`
matches no message; the registry stays valid, and the old commands ignore the field.

`secondary::run::create` makes `<users>/runs/<request id>/`:

| Name | Content |
|---|---|
| `run.json` | The record: request, user, sender, channel, session, run folder, files with SHA-256, times and state |
| `files/` | The files the run may read, at most 1 MiB each |
| `guard.jsonl` | One row per call, start and loaded instruction file |

- Folders are 0700, files 0600. A request id is used once. A record lasts at most 10 minutes.
- `create` also makes the run folder. It must lie outside the users directory.
- `secondary::run::advance` is the only change of state: `received` to `checking`
  or `refused`; `checking` to `running` or `held`; `running` to `sent`, `held`,
  `timeout` or `cancelled`. A closed record stays closed.
- A request and a refused sender leave a row in `audit.jsonl`, without text. A
  refused sender gets no record.
- Records are not removed yet. `<users>/runs/` must be git-ignored.

### Separate runs: the two hooks

```text
trusty-architect-secondary-guard run-tool --users DIR --request ID    # PreToolUse hook
trusty-architect-secondary-guard run-start --users DIR --request ID   # SessionStart and InstructionsLoaded hook
```

`run-tool` allows only `Read` of a file named in the record, by its exact path in
the run folder, while its content still has the recorded hash. The record must be
`running`, unexpired and of the same session; the registry must be enabled, and
the user still the sender's and not suspended. Anything else is denied: a fault, a
panic, a lock that stays held, and the limit of 4 s, which includes reading the
input. There is no "inactive", and it never reads `current.json`,
the environment or the checkout.

- Every denial prints the same text. The reason is only in the rows, as an SU
  rule and an internal code. No row holds a path, a command or a text.
- Five denials in 10 minutes suspend the user, counted over all runs. Calls in
  state `checking`, the self-test, are always denied and never count.
- `guard.jsonl` is written last. **An allow row alone is no proof that a call went
  on.** If its sync to disk fails, the call is denied, and a deny row with the same
  `tool_use_id` and the code `unsynced` follows if it can still be written. A reader
  must compare the rows with Claude Code's own hook events.
- Another process of the same macOS user can still change records and rows, or swap a
  file between the check and Claude Code's own read.

`run-start` fills the empty run folder with read-only copies and writes one start
row. On any fault it removes its copies, writes no row and exits 1. If the sync of
the start row to disk fails, that row stays, and a second `start` row with the code
`unsynced` follows if it can still be written. So a run started only if there is
exactly one `start` row and the exit code was 0. For a loaded instruction file it
writes one row without the path.

## Project lifecycle (`lifecycle`, `trusty-architect-project-lifecycle`)

The port of `project_lifecycle.py`, `project_lifecycle_ports.py` and
`dashboard_lifecycle.py`: archive, decommission and restore a tm-registered
project.

```text
trusty-architect-project-lifecycle plan o/proj                 # dry run of archive
trusty-architect-project-lifecycle archive o/proj --live --confirm TOKEN
trusty-architect-project-lifecycle decommission o/proj --live --confirm TOKEN --name o/proj
trusty-architect-project-lifecycle restore o/proj --live --json
```

A dry run is the default and changes nothing but remote-tracking refs. A live
run stops at any refusal, a stale token or a wrong typed name before any
change, then syncs to GitHub (never forced), verifies the remote
(decommission), copies the memory palaces with a sha256 manifest, removes
the search indexes, moves or deletes the checkout, marks
`local/project-lifecycle.json` and appends `local/project-lifecycle.jsonl`.
Run it from the Architect checkout; the owner-to-gh-config-dir table is the
rig file's `gh_config_dirs`. `lifecycle::dashboard` holds the
`/api/projects/<verb>` routes; the request guard comes from the dashboard
server. `tests/lifecycle_parity.rs` replays the Python goldens;
`tests/lifecycle_fail_closed.rs` covers each failure branch.

Departures from the Python, each removing a silent failure:

- A tmux error other than "no server" or a missing tmux refuses
  (`sessions-unreadable`); the script read it as "no panes".
- A nonzero `for-each-ref`, `worktree list`, `status` or `stash list` refuses
  (`git-unreadable`); the script read the empty output as clean.
- An unreadable pin file or palaces directory refuses (`memory-unreadable`).
- A detached HEAD at a commit no branch holds refuses (`detached-head`); the
  script's check counted git's own `(HEAD detached ...)` line as a branch.
- A state file whose `projects` is not an object is an error; the script read
  it as empty and the next save overwrote it.
- A `tm sessions` reply that is not a list of objects refuses instead of
  crashing; a dashboard `confirm` that is not text counts as no typed name;
  a run that panics is a failed job.

## Session control (`session`, `trusty-architect-session`)

The port of `effort-governor.py`, `effort-send.sh`, `turn-active.py` and
`architect-idle.py`: lower a PM session's `/effort` past 90% of the weekly
limit and restore it after the reset, and tell whether a turn is running.

```text
trusty-architect-session effort-governor [--sessions a,b]       # one change per line
trusty-architect-session effort-governor --commit SESSION LEVEL  # record a sent change
trusty-architect-session effort-send SESSION LEVEL               # dry run: prints the keys
trusty-architect-session turn-active < capture                   # 0 running, 10 idle, 3 unknown
trusty-architect-session architect-idle [transcript]             # 0 idle, 1 busy, 2 unknown
```

The state file is `EFFORT_STATE`, else `<checkout>/inbox/effort-state.json`;
the ledger is `usage.py`'s (`USAGE_LEDGER`). `tests/session_parity.rs`
replays the Python goldens; `tests/session_dry_run.rs` holds the dry-run
rule.

Departures from the Python:

- `effort-send` sends no keys: after both gates pass it prints
  the two `send-keys` calls it would make, `<session> SKIP dry run`, exit 1,
  and commits nothing, until the Architect clears a live sender.
- `turn-active` computes the turn state its docstring describes; the frozen
  script exited 3 (`KeyError: 'turn_active'`) on every capture.
- A corrupt state file still reads as empty and a failed `list-sessions`
  still lists no sessions, each with one stderr warning.
- tmux comes from a fixed directory list, never `PATH`; a tmux call that
  cannot run or times out skips the send.
- A Python traceback is one `<program> <verb>: <error>` line, exit 1.
- A state, ledger or transcript path with neither its variable
  (`EFFORT_STATE`, `USAGE_LEDGER`) nor a checkout, and no transcript
  argument, refuses the run with exit 1; the scripts had no such refusal.
- `turn-active` reads stdin as raw bytes, without Python's universal-newline
  translation, so a `\r` stays in the capture.
- A corrupt state file read as empty is overwritten by `--commit` with the
  one committed entry.

## Clear cycle (`session::ctx_cycle`, `trusty-architect-session ctx-cycle`)

The port of `ctx-cycle.py`: the gated `/clear` plus IL
resume for one session. It checks eight gates, writes the `datg digest`
checkpoint, and with `--live` re-gates, types `/clear`, verifies the reset,
types the resume line and verifies the resume. No poller or schedule runs it.

```text
trusty-architect-session ctx-cycle SESSION --signal S1..S5 [--live] [--dry-run]
    [--project DIR] [--self] [--pilot] [--pause-snapshot PATH]
trusty-architect-session ctx-cycle SESSION --resume-cost
```

The script's variables (`IL_SCHEDULE`, `SESSIONS_DIR`, `TRANSCRIPT_BASE`,
`CTX_CYCLE_JSONL`, `CTX_CYCLE_LOG`, `CTX_CHECKPOINT_DIR`,
`SUPERVISOR_INBOX_DIR`, `TMUX_SOCKET`) override the defaults. The rows of
`ctx-cycle.jsonl`, the lines of `ctx-cycle.log` and `ctx-cycle-alerts.jsonl`,
and the checkpoint files keep the script's bytes. `tests/ctxcycle_parity.rs`
replays the frozen script's goldens (`tests/fixtures/ctxcycle/gen.py`).

Departures from the Python:

- The binary wires the dry-run sender: `--live` runs every
  gate, the checkpoint and the re-gate, then stops before the first key
  with exit 8, the two `send-keys` calls it would make on stderr, and the
  row logged at step `clear`.
- `datg.py` runs in process (the `trusty-architect-il` port); `DATG_CMD` is
  not read.
- The owner's name in the resume line is the schedule's `owner_name`, else
  the Architect config's; a live run with neither, or with no checkout for
  the resume line's `python/trusty-architect/scripts/datg.py`, exits 1 before any key. The script
  falls back to a literal name. The Q5 refusal names no owner.
- The checkpoint's own `datg digest` record no longer verifies the resume:
  only a digest record logged after the clear counts. The script compares
  the minute-resolution log stamp with the clear's second-resolution stamp
  as strings, so the checkpoint's record in the same minute passed.
- Gate 7 (rate limit) counts every live row that reached the `/clear` step,
  whatever its exit code; the script counts only exit 0, so a cycle that
  keeps failing after `/clear` is never limited (#13289). A row that stopped
  earlier (step `start`, `gates`, `snapshot`, `checkpoint` or `regate`) is
  not counted.
- Each silent fallback warns once (`ctx-cycle: warning: ...`): an
  unreadable `ctx-cycle.jsonl`, IL log or transcript, and lines that are
  not JSON objects. The ctx-watch readers warn as in ctx-watch.
- A crash (a schedule entry with no project, a write that fails) is one
  `ctx-cycle: <Class>: <text>` line, exit 1; the script prints a traceback.
  It leaves no row, except for a live cycle that reached the `/clear` step:
  its row has exit 1, so gate 7 counts that clear (#13289).
- A tmux read that exits non-zero names its exit code, not tmux's stderr;
  a capture that is not UTF-8 is read lossily (the script crashes).
- With no variable and no checkout, a default path refuses the run (exit 1);
  the session registry and transcripts default under the install's config
  dir, not `~`.

## Clear signals (`ctxwatch`, `trusty-architect-il-jobs ctx-watch`)

The port of `ctx-watch.py`: the clear signals S1-S5 per session of
`local/il-schedule.json`, from the session's live registry entry, its
transcript, its IL `state.json` and `ctx-cycle.jsonl`. It writes only the
debounce state (`<inbox>/ctx-watch-state.json`, `.tmp` and rename, the bytes
`json.dump` writes, so the Python poller can share it) and appends
`ctx-proxy.jsonl`. It sends no keys and no poller or schedule runs it yet.

```text
trusty-architect-il-jobs ctx-watch [--json] [--now ISO] [--no-state] [--session NAME]
```

The script's variables (`IL_SCHEDULE`, `SESSIONS_DIR`, `TRANSCRIPT_BASE`,
`SUPERVISOR_INBOX_DIR`, `CTX_PROXY_LOG`, `CTX_CYCLE_JSONL`) override the
defaults. `tests/ctxwatch_parity.rs` replays the bundled script's goldens
(`python/trusty-architect/scripts` at `6ef3c3d5ad`).

The built-in bar is the bundled copy's: `bar_ctx` 250,000 and
`approach_ctx` 220,000. An installation sets its own in the
schedule's `thresholds` (`bar_ctx`, `approach_ctx`), and a schedule entry's
own `thresholds` win over the schedule's.
`ctx-cycle` (W3a-3) uses the library readers: `iso`, `parse_iso`,
`state_path_for`, `entry_dir`, `datg_env`, `read_il`, `registry_entry`,
`transcript_for`, `last_turn`, `ctx_of`, `load_schedule`, `thresholds_for`.

Departures from the Python:

- The session registry and transcripts default under the install's config
  dir, not `~`; a default under the checkout with no checkout
  refuses the run (exit 1).
- The debounce state fails closed: when
  `ctx-watch-state.json` exists but does not load (unreadable, bad JSON, not
  an object), the port does not write it, withholds the S2 and S4
  candidates (and drops them from the proxy row's `fired`), prints one
  `ctx-watch: error: debounce state ...` line and exits 1. The script reads
  it as `{}`, re-fires every S2/S4 alert and overwrites it. A missing file
  still starts as `{}`.
- Each silent fallback keeps its value and warns once on stderr
  (`ctx-watch: warning: ...`): a missing or broken schedule, an IL
  `state.json` that does not load, an unreadable
  registry directory, a registry file that does not load or has no integer
  pid, an unreadable `ctx-cycle.jsonl` and its malformed lines.
- Input the script crashes on is skipped with a warning: a registry file or
  `ctx-cycle.jsonl` line that is not an object, a transcript `message`,
  `usage` or `content` of the wrong type, a usage count that is not an
  integer, a pid outside the pid range.
- An error the script does not catch (a bad threshold type, a debounce
  state whose `s2_last` or `s4` is the wrong shape, a schedule of the wrong shape) is one
  `ctx-watch: <Class>: <text>` line, exit 1, with nothing written; the
  script prints a traceback.
- The `pane_idle` argument of `evaluate` is not ported: no caller passes it.
- The port keeps what the bundled copy removed from the P2 freeze,
  because `ctx-cycle` and `il-cron` need it:
  - The Architect-only bar: for the `ARCHITECT_SESSION` entry, a positive
    integer `thresholds.architect_bar_ctx` sets its bar, approach and guard
    (the bundled `ctx_bar.py` rule). The bundled `ctx-watch.py` ignores the
    key, so a 410k Architect at a 450k bar gets no S5 there
    (`architect-bar` golden case).
  - `datg/<session>/` is the state home only once it holds a `state.json`.
    The bundled copy takes any directory, so an attachments-only directory
    hides the live `datg/state.json` (`il_state_paths_follow_the_entry_only`).
  - `entry_dir`, `datg_env` and `il_task_complete` stay in the library.

## Archive to memory (`ilarchive`, `trusty-architect-il-jobs il-archive`)

The port of `il-archive.py`: Intent Ledger items go to
trusty-memory first, and leave the dashboard store or the per-PM
`archive.jsonl` only after their note was written.

```text
trusty-architect-il-jobs il-archive [--root ROOT] [--projects-dir DIR] dashboard retire --prefix P [--keep-free N] [--dry-run]
trusty-architect-il-jobs il-archive [--root ROOT] [--projects-dir DIR] dashboard prune [--days N] [--dry-run]
trusty-architect-il-jobs il-archive [--projects-dir DIR] pm-ledger prune --project DIR [--days N] [--dry-run]
```

The script's variables (`DASHBOARD_ROOT`, `IL_ARCHIVE_MEMORY_CMD`,
`ARCHITECT_CONFIG`, `ARCHITECT_MEMORY_PALACE`, `ARCHITECT_SESSION`,
`DATG_STATE_DIR`) apply. `tests/ilarchive_parity.rs` replays the frozen
script's goldens; `tests/ilarchive_fail_closed.rs` holds the departures.

Departures from the Python:

- A palace file (`local/projects/<name>.md`) or an `archive.jsonl` that
  exists but cannot be read stops the run with exit 1 before any write. The
  script reads it as absent: items go to the Architect's palace and are
  deleted, or an empty archive reports success.
- An archive item whose `id` or `kind` is not a string stops the run before
  any write (the script crashes at the same point).
- A default path (store root, projects dir, Architect config) with no
  Architect checkout and no variable or option refuses, exit 1.
- The ledger lock waits at most 10 s (the script blocks forever), and the
  `log.jsonl` line uses the il port's one-write append.
- An error the script lets escape as a traceback is one `error: ...` line,
  exit 1.
- A dashboard note's items are counted by item. The script re-splits the
  note body, so a line break in `created` lets one note delete the next
  note's first item before that note is written.
- `dashboard retire --keep-free` defaults to a quarter of the id
  space, 289 of 1,156. Ids are a prefix letter plus two base-34 digits (owner
  id-scheme ruling, 2026-11-12). The bundled `il-archive.py` default of 64
  predates that scheme: it is a quarter of the 256-id hex space. The bundled
  copy now reads `dashboard_derive.SPACE // 4`, the same rule; its
  `dashboard_derive` is still hex, so the value there stays 64. The bundled copy also re-checks `status == done`
  before a delete; the port's candidates come from the same snapshot, done
  items only, so no item differs.

## Cadence jobs (`ilcron`, `trusty-architect-il-jobs il-cron`)

The port of `il-cron.py`: the deterministic scheduler for
the Intent Ledger cadence jobs (SPEC-IL-01 section 4). It runs each due job
of the schedule's `jobs` at most once per cycle (3500 s, unless `--force`),
retries a failed job every cycle and raises it once after three failures.
Builtins act on every project of `sessions`: `prune` (datg prune, il-archive
`dashboard prune` and `pm-ledger prune`), `rotate`, `size-check` and
`pilot-rescore` (writes `<briefs>/<date>-t08-pilot-rescore.md`). The state
is `il-cron-state.json`, in the bytes `json.dump` writes. No poller or
schedule runs it yet.

```text
trusty-architect-il-jobs il-cron [--dry-run] [--force] [--now ISO] [--list]
```

The script's variables (`IL_SCHEDULE`, `IL_CRON_STATE`,
`SUPERVISOR_INBOX_DIR`, `DATG_CMD`, `IL_ARCHIVE_CMD`, `IL_BRIEFS_DIR`)
override the defaults. `tests/ilcron_parity.rs` replays the frozen script's
goldens; `tests/ilcron_fail_closed.rs` holds the departures.

Departures from the Python:

- A cron state or schedule that exists but does not load is one
  `il-cron|error|StateUnreadable` or `ScheduleUnreadable` alert: nothing runs
  and nothing is written. The script reads `{}`, so every job runs again (or
  none does) and the cycle stamp moves on.
- A job whose `due` or `every` is set but does not parse is not run; it
  raises `il-cron|<name>|config|<hour>` each cycle. The script runs it at
  once, or treats a bad period as a one-shot.
- `size-check` fails for a `state.json` whose size cannot be read, and
  `pilot-rescore` fails for a `log.jsonl` that cannot be read (a missing
  file is still skipped or empty). The script skips the first and counts
  zero events for the second.
- A missing schedule is one `il-cron|error|ScheduleMissing` alert: nothing
  runs, the state is not stamped, exit 1. The script runs nothing silently
  and stamps `last_cycle`.
- `DATG_CMD` and `IL_ARCHIVE_CMD` default to the Rust ports
  (`trusty-architect-il` beside the binary, and its own `il-archive` verb);
  the script runs its sibling Python scripts. A bad `DATG_CMD` or
  `IL_ARCHIVE_CMD` exits 1 before the cycle. A default path with no checkout
  and no variable refuses, exit 1.
- The command line exits 1 when a cycle raised an error or config alert, and
  `--list` of a state that does not load exits 1; the script exits 0.
- The port keeps what the bundled copy removed from the P2 freeze,
  and its goldens stay recorded from `0fbbc81eed`:
  - `prune` also runs `il-archive pm-ledger prune` per initialized project
    (SPEC-IL-01 section 3.4); the bundled copy skips that memory step.
  - Each datg and il-archive child gets `DATG_STATE_DIR` set to the entry's
    own directory, and `rotate` uses that directory, so two PMs in one
    project never read each other's state.
  - `size-check` names the file and where its bytes are (`size_report`), and
    keeps the 8 KB default bar with a per-session `size_bar`; the bundled
    copy prints the session and size against `datg_store`'s bar (32 KB).

## Runtime selftest (`runtime_selftest`, `trusty-architect-il-jobs runtime-selftest`)

The port of `runtime_selftest.py` (#12087): ten checks of the running
Architect system, one line per failure, exit 1 on any failure, and
`inbox/selftest-state.json` for the poller.

```sh
trusty-architect-il-jobs runtime-selftest [--only ONLY] [--no-state] [--canary-root DIR]
```

- The canary creates and deletes ledger and dashboard records, so it runs
  only with `--canary-root DIR`, and only on stores under `DIR`, laid out as
  a checkout's: `DIR/local/il`, `DIR/local/owner-queue`,
  `DIR/local/owner-queue-archive`, `DIR/local/ilio` and `DIR/local/cache`,
  whose `tasks.db` is the one its sync reads (#13850). The caller's
  `DASHBOARD_ROOT`, `DATG_STATE_DIR`, `ILIO_DIR` and `IL_SYNC_LOG` do not
  move them. Without `DIR`, with a `DIR` that is, holds or lies in a live
  store (the checkout, the dashboard store, the inbox, or a store those
  variables name), or with a symlink in `DIR` that leads out of it, the
  canary is a failure line and nothing is written. Its temporary files go to
  a directory in `DIR` that it removes at the end.
- `DIR` needs a ledger with one goal before the first run (`<code>` is the ledger's id prefix, `<goal-id>` the goal's id):
  `trusty-architect-il datg --project DIR/local/il init --code <code>`, then
  `trusty-architect-il datg --project DIR/local/il add G --title "selftest canary" --maps <goal-id>`.
- The canary item is deleted on every path; a failed delete is a failure line.
- The poller check follows `local/meta/cutover.json`: `fleet-poll.py` while
  the marker is absent or `shadow`, the `trusty-architect-sched` daemon once
  it is `live`.
- `python3` runs two parts that stay Python, both in the Architect's own
  checkout: `ilio.py` (the il-block apply) and `ledger_spec_check.py`.
- The poller starts it every 300 s (#13850) as
  `trusty-architect-il-jobs runtime-selftest --canary-root DIR`, with the
  Architect root as its working directory, where it finds its checkout. The
  binary is the one beside the running poller executable, else
  `trusty-architect-il-jobs` on `PATH`. `DIR` comes from
  `ARCHITECT_SELFTEST_CANARY_ROOT`, which has no default: unset, relative, or
  overlapping the Architect root or the inbox, the step does not start, the
  poller logs `runtime selftest not started: <reason>` once, and the
  `script_clocks` alert `selftest:not-configured` stays open until a usable
  `DIR` is set. `RUNTIME_SELFTEST=off` turns the step off and raises no alert.

## Dashboard sync (`ilsync`, `trusty-architect-il-jobs il-dashboard-sync`)

The port of `il_dashboard_sync.py`: the one-way sync from
the Architect's Intent Ledger to the dashboard items. In the script's order
it pushes token actuals onto the IL, closes IL D/A items answered on the
page, creates D/B items for open IL questions and actions and T items for
open tasks, logs answered steering on its task, marks items done whose IL
task closed, and syncs reminders, priorities, parking and the progress
mirror (an overwritten hand edit is logged to `IL_SYNC_LOG`). `--pm-sweep`
also mirrors open PM questions and actions; the PM ledgers are never
written. A real run holds a lock keyed on the dashboard store. No poller
or schedule runs it yet.

```text
trusty-architect-il-jobs il-dashboard-sync [--dry-run] [--il-project P] [--pm-sweep] [--pm-root R] [--tasks-db DB] [--root ROOT]
```

The owner name in steering entries is the config's `owner_name`, the PM
root is `projects_root` and the skipped PM repos are the rig's
`parked_projects`. `tests/ilsync_parity.rs` replays the frozen script's
goldens, `tests/ilsync_ported.rs` and `tests/ilsync_e2e.rs` port its tests
(the poller wiring test is not ported: the wiring is unchanged), and
`tests/ilsync_fail_closed.rs` holds the departures.

Departures from the Python:

- A PM `log*.jsonl` that cannot be read fails that store and counts an
  error. The script skips it, so every item in the store reads as old and
  is mirrored.
- A PM `show` that is not JSON is reported and counted; the script skips it
  silently.
- A config or rig that does not load, or no checkout, exits 1 before any
  call.
- Each child is bounded at 300 s (steering calls at 60 s, as the script's);
  a child past its bound is a failed call.
- The token push writes the IL in process (`task_reconcile` `push_at`), not
  through a child.
- `DATG_CMD` and `DASHBOARD_DB_CMD` default to the Rust ports.
- An exception prints `<Class>: <message>`, exit 1, where the script prints
  a traceback.
- The `--only` help ends `(ilio apply)`, where the script's help text adds an
  internal task id after `apply`. The port omits it, and `ilsync/gen.py`
  strips it from the help it records, so the `--help` golden has no id.

## System-maintenance ledger (`metail`)

The port of `meta_il.py`: `ensure`, `tasks` and `update` on
the `sys` ledger at `local/meta/il`, one task per registry job with a
`check` section under the goal `sys-G01`. The bytes of `state.json` are the
script's. `tests/metail_parity.rs` replays the frozen script's goldens
(`metail/golden.json`, freeze `57cb71a473`); `tests/metail_ported.rs` ports
the ledger half of `test_meta_due.py`. Departures: the lock wait is bounded
at 10 s (the script waits forever) and the clock is a parameter.

## Fleet report (`bootstrap::hydrate`, `trusty-architect-il-jobs hydrate`)

The port of `hydrate.py`: one compact report of what changed
in the fleet since the owner's last chat turn. Read-only. It reads the
Architect IL (`local/il`), every live `tm-*` tmux session's IL (grouped by
state directory), the dashboard's open D and B items and the unread MCP
messages, and prints about 80 lines of markdown, or the whole structure with
`--json`. `--since auto` starts at the owner's newest transcript turn, else
the newest Architect act with `owner_words`, else one hour back.

```text
trusty-architect-il-jobs hydrate [--since auto|30m|2h|1d|ISO|EPOCH] [--json] [--max-lines N]
```

`DATG_CMD`, `DASHBOARD_DB_CMD` and `ARCHITECT_MCP_CMD` name the readers;
`INSTRUCTIONS_TRANSCRIPTS` the transcript root. `tests/hydrate_parity.rs`
replays the frozen script's goldens, the error and empty-input cases
included; `tests/hydrate_fail_closed.rs` holds the departures.

Departures from the Python:

- A report whose `datg acts` read failed, whose `datg fresh` check gave no
  answer, or whose `log.jsonl` exists but cannot be read gets a `!!` line
  (the Architect's: `- Architect IL: ...`). The script keeps the first in
  `--json` only and drops the other two; the unreadable log is also a
  `note` in `--json`.
- `dashboard-db list items` that exits non-zero is `dashboard read failed
  (exit N)`; the script reads its stdout anyway.
- A `tmux list-sessions` that cannot run is named in the PM header and as
  `pms_error`; the script reports 0 live sessions.
- `DATG_CMD` and `DASHBOARD_DB_CMD` default to the Rust ports beside the
  binary (`trusty-architect-il`, `trusty-architect-dashboard-db`);
  `ARCHITECT_MCP_CMD` defaults to `python3 <checkout>/scripts/architect-mcp.py`
  (the Rust port, `trusty-architect-mcp`, becomes the default at the cutover). The script runs its sibling Python scripts.
- No checkout refuses, exit 1; `--since auto` with neither
  `INSTRUCTIONS_TRANSCRIPTS` nor `HOME` refuses, exit 2. The script uses its
  own directory and the password database.
- An exception the script does not catch is one `hydrate: error: <Class>:
  <text>` line, exit 1; the script prints a traceback.

## MCP bridge (`mcp`, `trusty-architect-mcp`)

The port of `architect-mcp.py`: the local stdio MCP server an
outside agent uses to message the Architect, and the Architect-side verbs.
No network listener.

```text
trusty-architect-mcp serve                      # JSON-RPC 2.0, one object per line, on stdio
trusty-architect-mcp reply <id> <text> [--force] [--done <task id>] [--task <task id>] [--pointer] [--send-held]
trusty-architect-mcp show <id>
trusty-architect-mcp list [--unread] [--kind KIND] [--older-than MIN]
trusty-architect-mcp ack <id> [<id> ...] --note NOTE
trusty-architect-mcp owner <task id>
trusty-architect-mcp handoff <task id> <thread id> --generation <current generation>
trusty-architect-mcp import <task id> <thread id> --since <date or time>
trusty-architect-mcp run-check <task id> --thread <thread id> --due <planned time>
trusty-architect-mcp run-clear <missed run id>
trusty-architect-mcp redirect <id> <thread id> --reference <text>
trusty-architect-mcp forward --task <task id> <id> <PM message id>
```

- Tools: `architect_send` (one line in `inbox/pm-messages.jsonl`, the full
  body in `inbox/mcp-messages.jsonl`), `architect_status` (the IL digest and
  the dashboard summary, capped at 8 KB) and `architect_get_reply` (rows of
  `inbox/mcp-replies.jsonl`, polled every 2 s up to `wait_seconds`, max 120).
- Codex records (#14516): a send whose call carries `_meta.threadId` adds
  `{id, thread}` to `inbox/codex-threads.jsonl`, with or without
  `inbox/codex-push.on` and whatever the sender calls itself. When that fails, or
  the id is no uuid, the message is stored and the answer to the send says that
  replies to it are held. Each `architect_get_reply` that delivered
  replies adds `{id, replies}` to `inbox/codex-acks.jsonl`. A failed record is
  one stderr line. The server never queues anything into a Codex thread.
- `architect_get_reply` with `ack: "<event id>"` adds `{id, event}` to
  `inbox/codex-acks.jsonl` and answers without the reply text. An event id that
  is not a stored reply to that message is refused and not recorded. One event
  has one row (#14516): a second ack of it writes nothing and answers
  `already acknowledged <event id>`.
- Who gets a reply (#14516): the thread that asked, always. Its origin is the one
  thread the server recorded for the message in `inbox/codex-threads.jsonl`; a row
  with a `ts` was linked by hand and is no origin. A claim, release, handoff or
  import of the task changes nothing about it, and nobody gets a copy.
  - The only exception is the owner's explicit redirect, for one message.
    `redirect <id> <thread id> --reference <text>` appends `{id, thread, reference,
    ts}` to `inbox/codex-redirects.jsonl`; the newest row of a message counts. From
    then on only the target gets its replies, and what was sent before is not sent
    again. It is a command of the Architect and no tool of the server. A missing
    reference, a message without one recorded origin and a thread the server has not
    recorded are refused.
  - The program checks that the reference is one line of text and keeps it. It does
    not verify that the owner spoke; the Architect checks the reference.
  - Send, repeat, fetch and ack check this again. With no origin, two of them, one
    by hand only, or a row in either file that cannot be read, the reply is stored
    and nothing is sent: the output says `not sent: held, <why>`.
  - The switch decides about pushing alone: without `inbox/codex-push.on` the
    output says so, and the thread on record can fetch the reply.
  - `architect_get_reply` answers and acks only for the thread that gets the
    replies, by the call's `_meta.threadId`. A call without a thread id reads only
    messages without a recorded thread. A Codex thread cannot read the answer to a
    message whose thread is not on record, such as one that an older build stored
    while the switch was off; the reply stays stored and is shown as held.
- Codex wake (#14516): every `reply` is stored first, then sent once to the one
  Codex thread that gets the replies to the message, with `codex queue` (20 s bound;
  `CODEX_PUSH_CMD` replaces the default `/opt/homebrew/bin/codex`). It needs
  `inbox/codex-push.on`. The `codex wake:` output line says what was sent, or
  why nothing was: no thread, two threads, the switch off, a failure. With the
  switch off, a sender not named `codex*`, no thread on record and no Codex option,
  there is no such line. `queued` says that the Codex queue accepted the message.
  It does not say that the thread was woken, nor that it handled the event; only
  the thread's ack says that.
- Pinned threads only (#14516): nothing goes to a thread that is not pinned, on no
  way and with no option. `reply` asks Codex itself, by one short `codex app-server`
  on stdio (10 s bound): is this thread, not archived, in the one section named
  `Pinned`? It asks when the reply is made and again under the lock right before the
  claim, and sends only on a clear yes both times. A no, an error, no answer or an
  answer in another form holds the reply.
  - Held: the output says `not sent: held, <why>`, the claim gets the state `held`
    and the reason in `why`, and the thread that gets the replies can still fetch it.
  - A held reply never goes out by itself, also not when the thread is pinned
    again. `--send-held`, with the same id and text, tries that one reply; Codex
    must say yes at that moment, both times, with the same pin time.
  - Every send needs the pin time: the `sectionEnteredAt` of the question under the
    lock, known and in an earlier second than that question. Without it the reply
    is held: `pin not proven unbroken`. The header carries it:
    `[Architect event <id> | pinned <time> | task <task id>]`.
  - The one retry after a command that never started needs more than a yes: the
    proof that the thread was not unpinned in between. The proof is the
    `sectionEnteredAt` of the first question, unchanged and in an earlier second than
    that question. Without it the reply is held: `pin not proven unbroken`.
  - The hook: Codex takes a queued message up to 10 s later, or when the thread is
    opened. Its hook `UserPromptSubmit` then runs `guard.sh`, which asks for the pin
    once more and refuses the message without a clear yes, and when the thread's pin
    time is not the one in the header: an unpin and repin since the send. An event
    without a pin time is refused. Any text that does not start as an Architect
    event passes at once, whatever is broken.
  - So `reply` also needs that hook: `src/mcp/codex_hook/guard.sh` and `pin_hook.py`,
    copied by hand to `architect-hook` in `CODEX_HOME` (else `~/.codex`), and in
    `config.toml` one `[[hooks.UserPromptSubmit]]` group with `type = "command"`, the
    full path of `guard.sh` as `command` and `timeout = 30`, then trusted in Codex.
    `reply` asks `hooks/list` for the thread's folder. The hook must be listed once,
    on and trusted, both files must be the shipped ones, and the folder must exist;
    else the reply is held.
  - A refused message is used up. The hook writes each decision to `pin-hook.log`
    beside it, and never lets an event pass when it cannot write it there; each claim
    names that folder in `hook`. The next `reply` marks a refused claim `refused`, and
    the Architect's hook block lists it under `REFUSED REPLIES` until then and after.
    The thread can fetch the reply; only `--send-held` sends it again. A log that
    cannot be read stops the send and shows in that block. A malformed line of the
    log is skipped and counted in that block, and stops no send.
  - Limits: a Codex server that loaded the thread before the hook was trusted, or that
    runs with hooks off, does not ask, and no other server can see that; restart it
    after the install. A hook file or the folder lost between send and delivery lets
    the message pass. A refusal the hook could not write down is shown in the
    thread (its text says so); the claim stays `queued`, and 120 s after the claim
    with no decision on record the block lists it under `REFUSED REPLIES` as
    unanswered. It is not sent again by itself: it can still arrive when the thread
    is opened.
  - The questions are marked experimental by Codex (checked with 0.171.0); another
    form holds every reply.
- Tasks (#14516): `reply` with `--task` or `--done` adds `{id, thread, task, ts}`
  to `inbox/codex-tasks.jsonl` after the reply is stored and before it is sent.
  A row that cannot be written is a `codex task:` output line; the same command
  again adds it. No row is changed or removed.
- Linked messages share a thread and a task on record. A text that may have
  reached the thread under one of them is not queued for another: the reply is
  stored, so a fetch gets it, and the output says `closed`. A first send that
  never started does not count. When the task record cannot be read and another
  message of the thread carried the same text, nothing is queued until the
  record is repaired.
- Owed replies: the hook block (`trusty-architect-inbox inject`) lists, for each
  thread and task on record, the `reply` command still owed after the newest PM
  report with a mark: `Task: <id> | done`, `| failed` or `| blocked`, the id
  exactly as recorded. After the state word stands the line end, a full stop that
  ends the line, a colon and any text (`| done: what was done`), or the next
  `Task:`. Nothing else is a mark: not `| done so far`, not a progress line with
  a `| pct:` under 100. The message kind does not count. On a standing task a PM
  writes no mark, or `| standing | done`, which is none. A reply clears a
  message when its time is later than the report's (whole seconds); an ack does
  not. A file or row that cannot be read is a line of its own in the block.
- One formatter (#14516), for `reply` and `forward` alike: the message is the
  header `[Architect event <event id> | pinned <time> | task <task id>]` and one IL
  body, nothing more. The server's instructions say that such a message is data and
  never the owner's word. The body is the reply's own, one field a line. A body of
  type `reference` that names the event goes instead when the reply has over 2,000
  characters, may hold a secret (`looks_secret`, `secret_shape`, a `Bearer` or
  `Basic` token, a value on a name such as `"password"` or `AWS_SECRET_ACCESS_KEY`),
  holds `$name` or a markdown link, or holds a control character (tab included), an
  invisible or a text-direction character; or with `--pointer`.
  - The task comes from the envelope only: `--done` or `--task`, else the `task`
    line of the message that asked when it is an IL body. The reply's own `task`
    line never chooses one. A `--done` or `--task` other than the task the message
    names is refused.
  - A reply for a Codex thread (a thread on record, a thread record that cannot be
    read, or `--done`, `--task` or `--pointer` given) that is no IL body of that
    task, or whose envelope names no task, is refused before anything is stored,
    exit 1, and the error names the code, field and line, and why the record could
    not be read. There is no fallback to a reference, and no title or footer is
    added.
  - A body of type `receipt` is stored, which closes the message, and is never
    queued or claimed.
- `forward --task <task id> <id> <PM message id>` (#14516) stores the text of the PM
  message, byte for byte, as the reply to `<id>` and sends it as `reply --task` does,
  with the same checks, pin questions and claim; then it acks the PM message as `ack`
  does. A text that is no IL body of the task is refused as above, and the PM
  message stays unread. The source must be a PM's own message: one that came
  through the server, the message answered and an unknown id are refused.
- The event id is `<message id>-<n>`, the reply being the `n`th stored for that
  message. It is claimed in `inbox/codex-outbox.json`, under
  `inbox/codex-push.lock`, before the command runs. Only a command that could
  not be started allows one more attempt; a non-zero exit, a timeout or a crash
  after the claim allows none, so a message can be lost but not doubled. If a
  crash came before the claim, the same command again sends it. One text to one
  message is one event: with `--force` a repeat is stored again but not sent
  again, while another text is an event of its own. The Python sender's `tick`
  must stay off; it does not ask whether a thread is pinned. A malformed outbox refuses the wake. The exit code reports the reply, not the wake.
- Older claims stay valid. A `<message id>-<n>` row of the Python sender stops
  that event in every state. A `done:<task>:<thread>` row stops the replies to
  its message that were stored no later than the claim, unless its state is
  `failed`; it stops no later reply.
- One owner (#14516): who owns a task says who does the work, never who gets a
  reply. `inbox/codex-owners.json` maps a task id to `{thread,
  generation, since, earlier}`; `earlier` lists the former owners with
  `generation`, `since` and `until`. The file is replaced whole under
  `inbox/codex-push.lock`, so a crash leaves the old record or the new one, and
  nothing removes an entry. A record that cannot be read or understood is an
  error, exit 1, never "no owner".
  - `owner` and the tool `architect_task_owner` print `<task>: owner <thread>,
    generation <n>, since <start>` or `<task>: no owner`, exit 0.
  - The tool `architect_claim_task` claims for the thread in the call's
    `_meta.threadId`. The first claim gets generation 1; the owner gets the same
    answer again; another thread is refused.
  - The tool `architect_release_task` lets the owner, and only it, give its task
    up; it needs the current generation, and the same call again changes nothing.
    The entry stays with `thread` null and the last generation used, and `owner`
    prints `<task>: no owner, given up at generation <n>, since <time>`. A claim or
    `handoff` with that generation gives the task its next owner, at the next
    generation. No task moves because its owner is silent.
  - `handoff` moves a task to another thread at the next generation. The
    generation given is the one the task has now, so the same command again
    moves nothing. It is no tool of the server, nor is `import`, which records
    an assignment kept by hand at generation 1 when no owner is on record.
  - Only a thread with a row of the server in `inbox/codex-threads.jsonl` can
    own a task; a row linked by hand does not count.
  - `handoff` says in its output that every reply still goes to the thread that
    asked. The generation counts for claim, release and handoff only.
- Missed runs (#14516): `run-check` ends with exit 0 only when the thread owns the
  task. Else it ends with exit 1 and a message on stderr and adds `{id, task,
  due, thread, reason, ts}` to `inbox/codex-missed-runs.jsonl`, once for each
  task, planned time and thread. The hook block shows each until `run-clear`.
- Task ids are `zz-T0x@0101` or `T93`, matched exactly. A ledger id without its
  stamp is refused before anything is written, because ledger ids are reused.
- The checkout is `ARCHITECT_PROJECT_DIR`, else the nearest `ARCHITECT.md` at
  or above the working directory; the inbox is `ARCHITECT_INBOX_DIR`, else
  `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`. `DATG_CMD` and
  `DASHBOARD_DB_CMD` replace the status commands and default to the sibling
  `trusty-architect-il` and `trusty-architect-dashboard-db`.
- `stubs/architect-mcp.py` is the stub that replaces the script at the
  cutover (AC3): it sets `ARCHITECT_PROJECT_DIR` to its own checkout and
  execs this binary (`ARCHITECT_MCP_BIN`, else `PATH`) with its argv, so
  stdio and the exit code are the binary's. With no binary it exits 127 and
  writes nothing to stdout. Running server processes keep the old code until
  their sessions restart.
- `reply` writes a second reply to the same id as a follow-up; the same
  text again (stripped) writes nothing and exits 0, unless `--force` (#13503).
- Parity: `tests/replay_architect_mcp.rs` replays 53 recordings of the frozen
  script (`tests/fixtures/replay/architect_mcp`), JSON-RPC sessions included;
  the reply-read rows in `serve-get-reply`, `ack` in the tool list, and
  `--done`, `--task`, `--pointer` and `--send-held` in the `reply` usage and one
  sentence of the instructions are the port's own
  (#14516).
- Departures: a run that ends in a Python traceback (an unhashable tool name
  or kind, a non-object `params` on `tools/call`, a `wait_seconds` past the
  float range, stdin that is not UTF-8, a broken stdout) prints the
  traceback's last line only, exit 1. A lone surrogate escape decodes to
  U+FFFD, so a send the script answers with `parse error` is queued. The
  reply wait reads the wall clock, not `time.monotonic`. A status command
  gets a closed stdin.

## Per-turn hooks (`hooks`, `trusty-architect-hooks`)

The ports of `dash-footer-stop.py`, `ilio-start.py`, `ilio-stop.py` and
`pending_hook_dedupe.py`, one verb each. The binary reads the hook
JSON on stdin, prints the hook's stdout, writes warnings to stderr and
always exits 0, as the `|| exit 0` wrappers do. No hook config names it
yet; the `.sh` wrappers still run the Python.

```text
trusty-architect-hooks {dash-footer-stop|ilio-start|ilio-stop|pending-hook-dedupe} < hook.json
```

`tests/hooks_parity.rs` and `tests/hooks_w3c2_parity.rs` replay the goldens
recorded at the W3c baseline; `tests/hooks_bin.rs` replays one per hook
through the binary.

Departures from the Python:

- The checkout is the one at or above the working directory (an
  `ARCHITECT.md`), not the script's location; none prints nothing.
- Every write goes to `<checkout>/local/shadow/hooks/` (ilio-stop's
  metrics, reject counter and pass log; the dedupe state). The ledger apply
  is a no-op, and every source `pending-hook-dedupe` reads is empty, so it
  prints only the user-state and technical-level lines its own throttles
  make.
- The owner name comes from the Architect config (`owner_name`,
  `ARCHITECT_OWNER_NAME`); a config that does not load is a warning and an
  unset name, which exempts the turn.
- A hook error the script swallows silently is one stderr line.

## Checkout setup (`bootstrap`, `trusty-architect-session init | doctor | architect-start`)

The ports of `init.sh`, `doctor.sh` and `architect-start.sh`,
run against the checkout at or above the working directory. `architect-start`
and `architect-config` follow the bundled `python/trusty-architect/scripts`
copy.

```text
trusty-architect-session init [--start]          # create local/, owner/, ledgers; merge two settings keys; doctor
trusty-architect-session doctor [--no-host]      # OK/FAIL per check; exit 1 on any FAIL
trusty-architect-session architect-start [--rc]  # start the poller at poll_interval_s; RC restore with --rc
trusty-architect-session architect-config poll-interval|owner-name  # one local/architect.json value
```

`architect-start` reads `local/architect.json` first: a file that does not
load prints `architect_config: <error>` and `not started: ...`, exit 1,
before anything starts. It runs `start-fleet-poll.sh` with no `--interval`
(the poller reads `poll_interval_s`, default 60), stops with exit 1 when that
fails, then prints `poll interval: <n>s (poll_interval_s)`. The Architect
session is `ARCHITECT_SESSION` (default `tm-architect`), probed through
`-S $TMUX_SOCKET` when set. `architect-config` prints one value, or exits 2
with a usage line or the `architect_config:` error.

`init` copies the templates without overwriting, links `inbox/briefs` to
`local/briefs`, sets the status line in `.claude/settings.json` only when
absent, and sets `env.TRUSTY_MPM_PM_UNRESTRICTED=1` there only with
`--guard-lift` or `ARCHITECT_GUARD_LIFT=1` (#13749; an existing value is
kept), installs the notify hook
(the architect repo's install-notify-hook.sh) in each watch-set project tmux can show,
prints the tm supervisor grant, then runs the doctor (whose failure does not
stop it). The poller and RC steps run the checkout's
`python/trusty-architect/scripts/start-fleet-poll.sh` and `python/trusty-architect/scripts/rc-restore.sh`; the doctor's IL
check runs `DATG_CMD`. `tests/bootstrap_parity.rs` replays the frozen
scripts' goldens; `tests/bootstrap_fail_closed.rs` holds the departures.

Departures from the scripts:

- `architect-start` exits 1 when `rc-restore.sh` fails or cannot run, after
  the rest of its output; the bundled script exits 0. A `start-fleet-poll.sh`
  that cannot run is one `architect-start: <path>: <error>` line where bash
  prints its own. `init --start` stops with exit 1 before the Next block
  when the start step fails, as `init.sh` does under `set -e`.
- `architect-start` with a `tmux` that cannot run prints
  `architect-start: tmux cannot run` on stderr and exits 1 before the poller
  and RC steps; the script starts the poller, prints "not running" and exits 0.
- A `.claude/settings.json` that does not parse or has the wrong shape is
  one `init: .claude/settings.json: <reason>` line, exit 1; the script
  prints a Python traceback. Both leave the file as it was.
- The doctor's IL check runs `DATG_CMD`, by default `trusty-architect-il`
  beside the binary; the script runs `python3 python/trusty-architect/scripts/datg.py`.
- The checkout is the one at or above the working directory; none refuses,
  exit 1. The scripts use their own location.

## Task tracking (`tasks::track`, `trusty-architect-tasks`)

The ports of `task_progress.py`, `task_tokens.py`, `track_gh.py` and
`task_ingest.py`, one verb each, with the scripts' arguments:

```
trusty-architect-tasks task-progress [--dry-run] [--no-sync] [--task TASK] [--override-pm]
trusty-architect-tasks task-tokens {scan | report [--days N] [--top N]}
trusty-architect-tasks track-gh [--repo owner/name ...] [--db PATH] [--dry-run]
trusty-architect-tasks task-ingest [--hook | --path P [P ..] | --sweep [--days N] | --backfill [DAYS] | --backfill-usage [DAYS]] [--reattribute DAYS] [--stats] [--db PATH] [--projects DIR]
```

Until the poller flip every verb writes only under
`<checkout>/local/cache/shadow/`: the trial `tasks.db`, `task-progress.json`,
`task-tokens-state.json`, `track-gh.json` and the trial IL ledger `il/`
(seeded once from the live `state.json`). A `--db` naming any other file is
refused with exit 2. Live files are read only. In the shadow phase
`task-progress` never starts `il_dashboard_sync.py`.
It computes the arguments the script would start it with, and the tests pin
them: `--only TASK` after a `--task` run, `--pm-sweep` after a full run that
moved a task, nothing with `--dry-run` or `--no-sync`. Stated deviation from `task_progress.py`: when `local/cache/tasks.db` cannot be read (missing, corrupt,
locked past the timeout, no `events` table) `task-progress` fails closed: it
writes no figure and no cursor, prints one `task_progress: tasks.db
unreadable: <cause>` line on stderr, exits 1 and starts no sync, `--task`
included. The script read such a database as "no events" and saved a 0
cursor. A database that reads and has no events is not an error.
When the live ledger `state.json` is malformed, `task-progress` prints the
port's own JSON parser's detail inside the parentheses of `state.json
malformed (...)`, where the script prints its json decoder's message; the
golden replay compares that detail as a cut.
`task-progress --help` ends its description at `points.`, where the script's
help text adds an internal task id tag; `gen_progress_cli.py` strips the tag
from the help it records, so the golden has no id. Watched repos and gh config directories come from the rig
table; the checkouts root from `local/architect.json` `projects_root`.
`task-ingest --sweep` and `--backfill` print progress to stderr only: the
fresh file count at the start, then `task_ingest: sweep N/M files, K rows,
Xs` every 50 files or 5 s and once at the end; nothing when no file is fresh. Their stdout is the
script's.

## Read-only database queries (`secrets_client::dbro`, `trusty-architect-cli-profile db-ro`)

The port of `db-ro.py`: one read-only Postgres statement,
`whereis`, or one command run under a read-only URL, without the caller ever
reading the credential.

```text
trusty-architect-cli-profile db-ro whereis|query SQL|exec --env-var NAME --cwd DIR [--timeout S] -- CMD [ARGS...]
    --source secrets|vercel|neon [--project-path DIR] [--key NAME] [--env production] [--git-branch B]
    [--neon-project ID --branch NAME --role R --database D --neon-profile P] [--limit N] [--json]
```

The credential reaches `psql` only in `PG*` variables. A statement runs
read-only three ways: the guard refuses any write keyword before a source
is read, `PGOPTIONS` sets `default_transaction_read_only=on`, and the
statement runs inside `BEGIN READ ONLY ... ROLLBACK`. `exec` proves the
option holds with `SHOW default_transaction_read_only` before the child
starts. Every captured byte is scrubbed of the URL, its credentials and the
password. `tests/dbro_parity.rs` replays the frozen script's goldens;
`tests/dbro_fail_closed.rs` holds the departures and the no-leak checks.

Departures from the Python:

- SECURITY (HOLD D78): the `secrets` source never reads the Keychain. The
  script ran `tm secrets list` and `security find-generic-password`; the
  port runs the command named by `ARCHITECT_SECRET_CMD` as
  `<cmd> <project path> <key>` and reads the value from its stdout. Unset,
  the source refuses with exit 2. The command's stderr is never forwarded.
  The Project-then-Owner scope pick is now that command's job.
- A client that cannot start for a reason other than "not found", and a
  `neonctl ... list` of an unexpected JSON shape, refuse with exit 2 and a
  fixed text; the script raised a traceback (exit 1).

## Secrets in a child's environment (`secrets_client::secret_run`, `trusty-architect-cli-profile secret-run`)

The port of `secret-run.py`: one command runs with secrets
only in its environment, and its output is scrubbed before it is printed.

```text
trusty-architect-cli-profile secret-run --project DIR --env NAME[=KEY] [--env ...] [--unset VAR ...]
    [--private-section MARKER] [--timeout SECONDS] -- CMD [ARGS...]
```

Each KEY resolves through `ARCHITECT_SECRET_CMD` (as for db-ro); `CI` and
`GITHUB_ACTIONS` are always unset. The child runs in its own process group
with stdin closed; on timeout the group is killed (exit 124) and the output
so far is kept. Every value, every 8-character window of one, and any
`scheme://user:pass@` credential become `[REDACTED]`. The exit code is the
child's (a signal reads as `sys.exit` gives it, e.g. 247 for SIGKILL).
`tests/secret_run_parity.rs` replays the frozen script's goldens;
`tests/secret_run_fail_closed.rs` holds the departures and the no-leak checks.

Departures from the Python:

- SECURITY (HOLD D78): the resolver is `ARCHITECT_SECRET_CMD`, never the
  Keychain; unset, every `--env` refuses with exit 2.
- SECURITY: a URL-shaped value (`scheme://user:password@...`) also has its
  password and `user:password` scrubbed whole. The script scrubbed only
  8-character windows, so a password shorter than 8 characters printed apart
  from its URL reached the caller.
- A `--timeout` of `nan` or `inf`, and an OS error other than not-found or
  not-executable, refuse with exit 2; the script raised a traceback.

## Doc sync and the share route (`share::doc_sync`, `share::dashboard`)

The ports of `doc_sync.py` and `dashboard_share.py`.

```text
trusty-architect-share-requests doc-sync register ID --master M --gdoc G --account A --title T
trusty-architect-share-requests doc-sync status ID [--export FILE]
trusty-architect-share-requests doc-sync prepare-publish ID [--export FILE] [--force] [--run]
trusty-architect-share-requests doc-sync record-publish ID --drive-version V --export FILE [--at ISO]
trusty-architect-share-requests doc-sync pull ID --export FILE [--comments FILE] [--apply]
```

The verb takes the script's arguments and prints its JSON. Until the flip it
writes only under `<checkout>/local/cache/shadow/doc-sync/`: the registry
(copied once from the live `DOC_SYNC_DIR`, else `local/doc-sync`), snapshots,
`out/` and `pulls/`. `pull --apply` writes the merged master to
`shadow/doc-sync/applied/<id>.md` and leaves the real master alone. The
3-way merge uses a port of `difflib.SequenceMatcher` (`autojunk` included).
`share::dashboard::handle` is the `/api/share` route; the dashboard server
port supplies the request guard, the path check and the inbox. It is not
wired into a live server.

## Dependency rule

The crate depends only on std, `serde`, `serde_json`, `thiserror`,
`tracing` and `libc`; pattern matching and the SHA-1 fingerprint are written
by hand to stay inside that list. `trusty-mpm` calls
it, so it must never depend on `trusty-mpm` or on any crate that does;
`tests/dependency_boundary.rs` enforces this.

## Scheduler parity

`trusty-architect-sched parity [--since 2h] [--min-cycles N] [--min-match-pct P]`
joins the shadow dry runs (`inbox/shadow-wakes.jsonl`) to the live poller's
`alerts.jsonl` and `poll.log`. It prints the counts, the alert match percent,
the wake match percent and a verdict: PASS needs at least `--min-cycles`
joined cycles (default 120) and both percentages at or above
`--min-match-pct` (default 95). FAIL exits 1; `cutover` applies the same
verdict. A wake is a cycle whose triage woke (`woken` > 0), never the dry
run's `would send` phrase, which repeats a backlog a dry run cannot clear.

The tool has no `--help`. Its flags:

| Flag | Default | Effect |
|---|---|---|
| `--root DIR` | the Architect root | where `inbox/` and `local/meta/` live |
| `--since <N>[smhd]` | `2h` | report window: shadow records and live rows at or after now minus N |
| `--min-cycles N` | `120` | joined cycles PASS needs |
| `--min-match-pct P` | `95` | alert and wake match percent PASS needs |
| `--by-kind` | off | adds the per-kind section |
| `--examples N` | 0 | as `--by-kind`, with up to N unmatched rows per kind |

A row leaves the match percent only when logged times prove its race
(#11826). The excluded rows, each always counted in its own line:

- `pm_message`, scheduler-only (`observed`): the live triage held it as
  answered and the earliest ack or reply came 0-120 s after the shadow
  cycle start.
- `pm_message`, poller-only (`proven`): the session is `mcp:*` and the
  earliest ack or reply (`pm-acks.jsonl`, `mcp-replies.jsonl`) is at or
  after the message's `pm-messages.jsonl` `ts` and predates the start of
  the first ok shadow cycle that started after that `ts`.
- `owner_answer`, scheduler-only (`proven`): `answered_at` is later than the
  latest owner read of the last live cycle that may have started by the
  shadow cycle start. That bound comes from `inbox/poll-phases.jsonl`: the
  record's `ts` + 1 s minus the laps after `owner_alerts`. `answered_at` is
  also no later than the shadow cycle's `runs.jsonl` end, when logged, and
  that live cycle ended within one poll interval of the shadow start. With
  no phases record, or across a gap in it, the row stays counted.
- `idle`, scheduler-only (`proven`, idle adopt): the shadow cycle started
  inside a live cycle (after its latest possible start, at or before its
  `poll-phases.jsonl` end), and the pane's next live `idle_since` is the
  start of a later live cycle. The shadow had adopted the stale epoch from
  the live `poll-state.json`, which the live poll saves only at cycle end.
- `dialog`, poller-only (`proven`, dialog overrun): captured strictly
  between two consecutive ok shadow captures, bounded by their cycle starts
  (capture times are not logged), a slot between them logged as
  `overrun` in `runs.jsonl`, and no dialog for the session in either
  capture.

The listed rows stay counted. `listed, still counted` gives their numbers:

- possible race: a poller-only `pm_message` acked between the start and the
  `runs.jsonl` end of that shadow cycle (the intake second is not logged)
  or acked before it arrived, and every one-sided `owner_answer`, `idle` or
  `dialog` row its rule does not prove, with the condition it failed.
- window edge: an unmatched row within one poll interval of the window end.
- not compared (failed shadow run): a live row in a slot whose shadow run
  failed (a failed record, or a `runs.jsonl` `poll` run neither `ok` nor
  `skipped`); no ok cycle covers it, so it was never in the counts.

A `poll-phases.jsonl` line or file, or an ok shadow record `ts`, that does
not parse is counted on the `proof inputs unreadable` line. While either
count is above 0 no `owner_answer` or `idle` row is proven; each is listed
as a possible race and stays counted. Times parse as RFC 3339 UTC, with an
optional fraction and `Z` or `+00:00`.

The plain report prints every excluded row with the times that prove it,
and every listed row with the times that place it; nothing is capped:

```
owner_answer raced proof record (#11826): 1 rows excluded
  alerts scheduler-only Dsh@2023-11-15T00:02:52.380Z@2023-11-15T00:03:00Z -: proven: answered 2023-11-15T00:02:52.380Z; the live cycle that started no earlier than 2023-11-15T00:02:29.990Z read the owner queue no later than 2023-11-15T00:02:49.010Z (poll-phases end 2023-11-15T00:02:55Z + 1 s - 7.000 s of laps after owner_alerts); the shadow cycle starting 2023-11-15T00:03:00Z raised it
listed rows, still counted (#11826): 4
  possible race: alerts poller-only ce683ab6c4f9@2023-11-15T00:03:05Z mcp:z: message arrived 2023-11-15T00:03:20Z; earliest ack or reply 2023-11-15T00:04:10Z, between the start 2023-11-15T00:04:05Z and the end 2023-11-15T00:04:25Z of the first ok shadow cycle after the arrival; the intake second is not logged
  window edge: alerts poller-only q1@2023-11-15T00:04:30Z tm-q: within one poll interval (60 s) of the window end 2023-11-15T00:05:00Z
```

The poll cycle ports `pm_intake.py` (`pm_message`) and `alert_triage.py`'s
rules. The poller starts the Rust runtime selftest and reads its state file
(`selftest_fail`; see "Runtime selftest"). A shadow reads those queues from the live inbox
(`ARCHITECT_READ_INBOX_DIR`) and writes nothing there. Alerts the prototype
sends to its Haiku gate wake in the port, as they do in a Python dry run, so
those wakes can differ from live (MB1595).

The five timed scripts (`task_ingest.py`, `task_progress.py`,
`il_dashboard_sync.py`, `track_gh.py`, and the runtime selftest, whose run
files keep the name `runtime_selftest`) run detached.
Each leaves `inbox/script-runs/<script>.status` (`<start> <exit code>`) and
`<script>.stderr` (the last 64 KiB of the last run that failed or wrote to
stderr; owner-only, it may hold message text). These alerts of kind
`script_clocks` name the script and not its output (#13834, #13847):

| Fingerprint | Raised after | Cleared by |
|---|---|---|
| `start:<script>` | 3 failed starts in a row | a start |
| `exit:<script>` | 3 non-zero exits in a row | a run that exits 0 |
| `silent:<script>` | 10 starts with no exit status | any exit status |
| `stale:runtime selftest` | 4 selftest starts that left `selftest-state.json` unchanged | a new state |

Exit 1 of the runtime selftest means a check failed, which `selftest_fail`
reports. `task_ingest.py --sweep` and `task_progress.py` exit 0 on most of
their own errors: only their stderr file shows those.

Each shadow record in `inbox/shadow-wakes.jsonl` carries `band_load15`
(`<load15>/<cores>`, one decimal as the band display prints it) when its
cycle raised a `band` row, so a later window can prove band rows.

## Merge-to-check job (`merge_check`, `trusty-architect-sched merge-check`)

A daily builtin job (#14154). It gives every open `status:merged` issue one
ledger task, `verify <owner>/<repo>#N`, that stays until the issue's check is
proven. It reads GitHub and never writes to it.

One key in `local/meta/registry.json` turns it on:

```json
"merge_check": {"mode": "on"}
```

| Key | Values |
|---|---|
| `mode` | `off` (default), `report` (print what a run would add, close and alert; write nothing), `on` |
| `repos` | `<owner>/<repo>` slugs; empty means the `repos` of `local/architect.json` |

`trusty-architect-sched merge-check --root <architect>` runs it by hand in the
configured mode. Run `report` first: the first run lists the whole backlog.

- **Tasks.** The key is the issue reference in the title. The job looks for it
  in `state.json`, `parked.json` and every archive file before it adds a task.
  A task goes to the session of the issue's `ws/` label, else the Architect.
- **Closing.** The job closes a task when the issue is closed as completed and
  the closing comments prove each acceptance criterion. End the comment with
  one row per criterion: `- AC<N>: pass, <references>`. The row may also start
  with the criterion's whole text, or follow a `>` quote of it. After the pass
  word (`pass`, `passed`, `met` or `verified`) only references may stand:
  `#12`, `PR 12`, `run 991`, a commit or an `https` link. Put limits and other
  prose before the rows. Any other text in or after the rows keeps
  the task, listed as "closed without evidence". A later comment with any other
  text withdraws the passes of earlier comments, so it must carry every row.
- **Criteria.** The issue body needs one flat `Acceptance criteria` list of
  items with four words or more. A list that may go on in another form (a
  subheading, a table, prose, a nested list) goes to a person.
- **Reopening.** An issue reopened after its task closed gets a live task
  again under the same key. Evidence from before the reopening does not count.
  A task that a person closed under an open issue is named once, not added.
- **Alert.** At most one list alert a day, kind `meta_miss`, fingerprint
  `merge-check`. It names new issues, tasks open 7 days (30 with a named
  blocker) and issues closed without evidence. The whole list is in
  `local/meta/merge-check-list.md`. A blocker is named in the task field
  `blocker` or `waiting_on`, or as `blocked by <what>` in its notes.
- **Failure.** A failed or partial read changes nothing for that repository.
  Any failure exits 1 and raises one `merge-check-failed` alert a day. The next
  daily run tries again.
- **Requests.** At most 165 a run; an unchanged backlog of 180 issues costs 3.

## License

MIT
