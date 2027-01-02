# trusty-architect

`trusty-architect` is a prototype: the content and Python helpers for the Architect, the one fleet session per user. It is not a Cargo workspace member; `tm fleet init` writes its skills, agents and templates into the Architect project.

Set up and configure the Architect through the installer and `tm architect`: run the installer, then `tm architect`. The contents below are a reference for how the Architect is built.

Content for the Architect, the one fleet session per user that
trusty-mpm 2.0 sets up (trusty-tools #8436). The Architect watches the PM
sessions of the projects a user names, relays between them and the user, and
does not implement.

This directory is self-contained. It is not a Cargo workspace member, holds no
`Cargo.toml`, and imports nothing from the rest of the monorepo. Its Python is
standard library only. The repo-root drift check enforces this and also fails
when the skill copy shipped in trusty-mpm differs from `skills/`.

## Contents

| Path | Purpose |
| --- | --- |
| `skills/tm-architect-setup.md` | Canonical copy of the bundled setup skill. trusty-mpm ships a byte-identical copy. |
| `skills/tm-fleet-check.md`, `skills/tm-context-refresh.md` | The Architect's operations skills: one supervision pass, and a watched session's context refresh. Architect only: `tm fleet init` writes them into the Architect project's `.claude/skills/`, and no other project receives them. |
| `skills/architect-*.md` | The seventeen skills the operating manual indexes (tmux ops, operating rules, workflow, search and memory, GitHub, strategy, the completion standard, the owner model, host administration, macOS, improvements, project provisioning, architectural review, drift check, dashboard, drift guard, improver). Seeded the same way. |
| `agents/*.md` | The Architect's five agents: `runner` (one read-only shell check), `event-extractor` (one PM message as an event line, checked by `scripts/verify-claim.py`), `improvement-curator`, `improver` and `drift-guard`. Architect only: `tm fleet init` writes them into the Architect project's `.claude/agents/`, never a PM agent tier. A re-run refreshes an agent nobody edited and keeps an edited one, as for the skills. |
| `scripts/verify-claim.py`, `scripts/verify_claim_input.py` | Checks the claims in one PM-message event (PR head, base, merge commit, state, checks, issues, crates.io version, CI run) with read-only gh, git and crates.io calls; prints `MATCH`, `MISMATCH` or `UNCHECKED` per claim. The repo map and the gh config dir per GitHub owner come from `repos` in `local/architect.json`. Run by the `event-extractor` agent by path; nothing runs it by default. |
| `docs/voice.md` | The voice guide, seeded as `docs/architect/voice.md`. |
| `templates/` | What `tm fleet init` seeds into the Architect project: `CLAUDE.md` (the fleet specifics), `gitignore` (written as `.gitignore`), and `local/`: the record templates (state, actions, goals, user, instance facts, `projects/_template.md`, the owner model in `owner/` and the mandates schema in `mandates/`), the `architect.json` config seed with no owner values, and `il-schedule.json`: the Intent Ledger cadence jobs (prune, rotate, size check, hourly) and the clear thresholds, with no session listed. `tm fleet init` keeps an edited copy. |
| `scripts/fleet-poll.py` | Deterministic fleet poller, no LLM. Classifies each `tm-*` PM pane, reads push-hook events, checks host load, disk, swap and the Architect's own context, appends new alerts to `inbox/alerts.jsonl`, and wakes the Architect's pane with a one-line pointer. Each cycle also runs the Architect watchdog, the Intent Ledger cadence jobs (`il-cron.py`) and the clear-signal check (`ctx-watch.py`), and adds what they find as alerts. Only one poller runs per inbox: a second one stops before it writes anything, because the first holds `inbox/poll.lock`. The poller types nothing into the Architect while `self-clear.sh` runs, so its wake can never land in the middle of a clear. `--once`, `--interval N`, `--dry-run` (its per-pane line shows `turn_active`). |
| `scripts/fleet_poll_cfg.py`, `scripts/fleet_poll_io.py`, `scripts/fleet_poll_alerts.py`, `scripts/fleet_poll_wake.py`, `scripts/fleet_poll_watchdog.py` | The poller's settings, its tmux and file reads, its alert steps, its wake, and its watchdog step. `fleet-poll.py` loads them by path and re-exports their names, so they ship beside it. |
| `scripts/il_check.py` | The poller's daily check (#14005), two parts: every live agent session, on every tmux server, has a readable Intent Ledger in its own project, and the goals the dashboard shows equal the Architect's ledger file. It runs on the first cycle of each UTC day; a result that is not `ok` is repeated about every hour that day. A session younger than 30 minutes without a ledger is `pending`, not a finding, and is looked at again within the hour. A ledger folder named by a uuid, or datg's old single file, counts for a session of that project. Time, result and findings are saved in `local/il-check.json`. `GET /api/il` serves them as `daily_check`, and the page shows them, with the age and a `status`: `ok`, `failed`, `unknown` (a tmux server or a session's directory could not be read; each such session is named as not judged, also when another tmux server runs the same name or only a pane list shows it; a name without `tm-` is included when its program could not be read, as it may be an agent; a server that answers nothing gives no names), `missed` (older than 26 h) or `never`. It writes no ledger. `IL_CHECK=off` switches the run off. |
| `scripts/fleet_alert_dedupe.py` | Host-alert dedupe and hold gating (ar-T8a). load, disk and swap alerts carry a severity and a bucket and are keyed by kind, severity and bucket; they re-fire only on a severity or bucket rise, a recurrence after two clear cycles, or a 24 h reminder that is skipped while held. Swap alerts only while swap-in/out is active; leftover swap is logged. While `inbox/hold.json` holds the Architect (written by `datg.py session set --hold` on its own ledger and by the owner's Away/Sleeping state), only urgent alerts (`alert_triage.is_urgent`) wake; the rest are logged with a `held` field and summed into one `held_digest` on release. `fleet-classify.py` loads it by path. |
| `scripts/fleet_poll_selfrefresh.py` | The poller's one trigger for the Architect's own refresh (#10599). fleet-poll.py calls it once a cycle, unless the wake typed into the Architect that cycle. It starts `self-clear.sh --live --locked --socket … --target …` detached when the Architect's context is at the context bar, the box holds no typed text, `turn-active.py` exits 10, the ledger is ready and no self-clear runs. It holds an flock on `inbox/self-clear.pid` (the pid, in ASCII) and hands it to self-clear.sh, so the lock lasts the whole run; the lock file contract is in its module doc. Retries after `SELF_REFRESH_DEBOUNCE` seconds (default 1800) while context stays over the bar. Logs every decision to `inbox/self-refresh.log`. `lock-state` prints whether the lock is free (exit 0) or held (3). |
| `scripts/fleet-classify.py` | The poller's pure half: pane parsing and alert evaluation, with no tmux call or file I/O. Its `turn_active` says whether a turn is running: a spinner line, or a "Waiting for N background agents" line that no finished turn follows. Agent rows alone never count. `fleet-poll.py` and `turn-active.py` both load it by path, so it ships beside them. |
| `scripts/turn-active.py` | Reads one pane capture on standard input and exits 0 when a turn is running, 10 when the pane is idle, and 3 when it cannot tell. Only 10 means idle. |
| `scripts/input-state.py` | Classifies a pane's input box as `empty`, `suggestion` (Claude Code's dim auto-suggestion) or `typed`. The poller never types over a real draft. |
| `scripts/self-ctx.py` | Measures the Architect's own context from its newest interactive Claude Code transcript. |
| `scripts/alert_triage.py` | Sorts poller alerts into wake and log by fixed rules and the holds in `local/triage-rules.json`; the rest go to one batched Haiku call that fails open to wake. `--replay N` re-runs the gate over recent alerts. The shipped `fleet-poll.py` does not load it yet (#10161, P1b). |
| `scripts/architect-watchdog.py` | Classifies the Architect session as dead, frozen, silent or ok and decides on a debounced relaunch. Pure logic, no I/O. The poller runs it every cycle. A relaunch runs `tm architect up`, the bound launch path, so the new `claude` has a launch record (#11367); with no `tm` on `PATH` (or `TM_BIN`) a dead Architect is reported and not restarted. |
| `scripts/pm_intake.py` | PM-message intake: `notify` appends one line to `inbox/pm-messages.jsonl`, and the pure classifier marks each message wake or hold (decision, blocker, head and done wake; ack, progress and fyi wait for the digest) and drops a repeat within 30 minutes. Its cursor verbs (`unread`, `ack`, `ack-through`, `push-due`) need `pm_cursor.py`, which lands in P4a; until then they fail with `ModuleNotFoundError`. The shipped `fleet-poll.py` does not load it yet (#10161, P1b). |
| `scripts/pm-digest.py` | Prints what the PMs sent since the last wake in at most 20 lines, and builds the one-line wake digest. Loads `pm_intake.py` by path, so it ships beside it. |
| `scripts/pm-notify.sh` | The command a PM runs to queue a message for the Architect: `pm-notify.sh --kind K --session S "text"`. An exec shim to `trusty-architect-inbox pm-notify` (#13477; the binary is found on `PATH`, and with no `ARCHITECT_INBOX_DIR` or `SUPERVISOR_INBOX_DIR` the inbox is this checkout's `inbox/`). Exit codes (#10723): `0` with `queued-local <id>: ... delivery unconfirmed` means the line was appended and read back but the Architect has not acked it, so do not resend; `2` means nothing was appended (bad arguments, a failed write or no binary). `trusty-architect-inbox receipt <id>` exits `0` with `acked <id>: <outcome>` once `inbox/pm-acks.jsonl` holds an ack, `3` while it does not, and `2` for an unknown id. No exit status reports delivery without that ack. |
| `scripts/notify-supervisor.sh` | Claude Code `Notification` hook receiver: appends one line to `inbox/events.jsonl` and always exits 0. A fallback only: `tm hook` already writes the same events, so `tm fleet init` seeds it and wires no hook. |
| `scripts/quiet-sessions.py` | Reads the quiet-session list (idle alerts dropped) and matches throwaway test-fixture session names (`exited` alerts dropped). |
| `scripts/start-fleet-poll.sh` | Starts the poller in its own tmux session unless it is already running. Arguments pass through. |
| `scripts/relay.sh` | The two-step relay send: refuses unless the box is empty or a suggestion, types the text, and presses Enter only when the box starts with the Architect marker. It refuses (exit 3) an owner label that is not the owner's quoted, cited words (#10780). |
| `scripts/relay_provenance.py` | The owner-label check `relay.sh` runs: each `User ruling (<name>):` / `User instruction (<name>):` must carry the owner's words in quotes and `(owner turn: chat <ISO> \| dashboard <id>)`, checked against `inbox/owner-turns.jsonl` (written by the pending-answers hook), or the dashboard store (a palace cite refuses: the Architect writes every drawer); every check is logged to `inbox/relay-provenance.jsonl`. |
| `scripts/posted.sh`, `scripts/relay-marker.py` | The double-post guard for a shared pane: lists relays sent since a time, or prints `NONE`. |
| `scripts/architect_config.py` | Loads the instance settings in `local/architect.json` (see Configuration). Imported by sibling scripts; no command line. |
| `scripts/datg.py`, `scripts/datg_store.py`, `scripts/datg_ops.py`, `scripts/datg_log.py`, `scripts/datg_read.py`, `scripts/datg-hook.sh` | The Intent Ledger store (`docs/specs/SPEC-IL-01.md`): a PM's goals, decisions, asks, tasks and session record in `<project>/.trusty-mpm/datg/`, with the resume digest, `fresh` and the Stop-hook `stamp`. `datg.py` is the CLI and imports the four `datg_*` modules from its own directory, so the five ship together. `datg-hook.sh` is the SessionStart, Stop and PreToolUse hook wrapper and always exits 0. The shipped poller does not load them yet (#10161, P1b). |
| `scripts/ctx-watch.py` | Evaluates the clear signals S1 to S5 per session from `local/il-schedule.json`, the IL session record and the session transcript, and prints the clear candidates. Sends no keys. Loads `self-ctx.py` by path. The poller runs it every cycle; a dry run writes no state. |
| `scripts/il-cron.py` | Runs the Intent Ledger cadence jobs in `local/il-schedule.json` when due, retries a failed job up to 3 times, then raises one alert. Loads `ctx-watch.py` by path. Its `prune` job runs `il-archive.py`. The poller runs it every cycle; the jobs run at most once an hour. |
| `scripts/self-clear.sh` | The Architect's gated self-refresh (#10599). A dry run unless `--live`. It refuses unless `datg.py --project local/il ready` exits 0, checked before and again after the idle wait. Idle means `turn-active.py` exits 10 (any other code, 3 included, is busy), `architect-idle.py` passes and the box is empty or a suggestion, three checks in a row. `--socket PATH --target PANE` pins every tmux call to one server and pane; without them it uses `TMUX_SOCKET`, the server it runs inside, or tmux's default socket, and exits 5 when that is not a live socket. Before every key and each idle wait it checks the pane still belongs to `ARCHITECT_SESSION` (exit 6 if not). Then it sends `/clear` and a resume prompt. `--locked` means the poller holds an flock on `inbox/self-clear.pid` for the whole run; a run without it refuses (exit 7) while that lock is held. |
| `scripts/datg_guards.py` | The #10800 guards (DOC-87): `datg.py` dispatches must name a work card `Task: <code>-Txx` (`Card:` before #11101) and a closed card must cite evidence (G2; shadow warnings in `guards.jsonl` until `config.guard_mode` is `enforce`, which binds only the Python `datg.py` writer and hook: the Rust `tm dbatg` writer does not apply G2 yet); the digest and `datg.py guards` flag a CLAUDE.md-imported policy file whose threshold differs from a current owner ruling (G1), idle ready work, and checker/repair work displacing delivery (G3). |
| `scripts/datg_task.py`, `scripts/task_tag.py`, `scripts/task_pulse.py`, `scripts/task_pulse_io.py` | The Task-ID tag (#11101, ported from the Architect prototype). A dispatch carries `Task: <id>@MMDD` for an open task; a missing, unknown or reused id is logged to `inbox/task-compliance.jsonl`. The mode is `[pm] task_ref_mode` in tm's config.toml (#12897; `config.task_mode` and `$TASK_TAG_MODE` are no longer read): `refuse`, the default from 2.0.1 (#13308), follows the dispatch mode; `warn`, the opt-out, only warns. `add T` stamps `created`; past `config.wip_cap` active tasks (default 8; parked tasks do not count) it refuses in `refuse` mode and warns in `warn` mode. `task_tag.py` holds the grammar: `parse_pulse` for the hand-back's legacy last line, `parse_block` for the DOC-89 v1 fenced `il` block (#11133; rejects an unknown key, a repeated singleton, a missing required key, a bad id, pct outside 0-100 and a secret-shaped span), and `parse_handback`, which prefers the block; `task_pulse.py run` applies those tags as `reported` figures on dashboard tasks and the ledger `pulse` op, and is not wired into the poller. The Rust `tm dbatg` writer does not stamp `created`, accept `parked` or apply `pulse` yet. |
| `scripts/datg_ready.py` | `datg.py ready [--json]`, the clear gate: exit 0 only when the session's task and next are set and not placeholders (`needs owner input:` counts as one), an active goal or open task item exists, `owed` and `crons` are recorded (`none` counts), and the last write is fresh (the `fresh` window); a HOLD alone never passes. 1 = not ready, one plain reason per line; 2 = the ledger is missing or unreadable. `--json` prints `{ready, reasons, written_at, hold}`. |
| `scripts/state-archive.py` | Moves old handoff sections out of `local/state.md` into `local/state-archive.md`, keeping the newest 3 and the `NEXT IDS` line. `--dry-run` writes nothing. The shipped poller does not load it yet (#10161, P1b). |
| `scripts/architect-idle.py` | Exits 0 when the Architect's newest transcript ends on a finished assistant turn: the transcript half of `self-clear.sh`'s idle test. Loads `self-ctx.py` by path. The shipped poller does not load it yet (#10161, P1b). |
| `scripts/dashboard_store.py`, `scripts/dashboard_jsonl.py`, `scripts/dashboard_schema.py` | The dashboard's file-backed document store: one JSON file per document (or one canonical `.jsonl` per collection), versioned writes under one lock, all-or-nothing batches. `dashboard_schema.py` validates documents against `schemas/dashboard/` with a small stdlib validator. Default root `local/owner-queue`; `DASHBOARD_ROOT` overrides it. |
| `scripts/dashboard_derive.py`, `scripts/dashboard_ids.py`, `scripts/dashboard_qual.py`, `scripts/owner_answers.py` | Pure functions over a store snapshot: open counts, parked items, next id (256 ids per prefix, recycled), stale tasks, session-qualified ids, and the owner answers still waiting for a relay. |
| `scripts/dashboard-db.py` | The Architect's command line over the store: `get`, `list`, `set`, `update`, `delete`, `batch`, `next`, `create`, `tally` and the reply `footer`. The footer's tailnet link needs `tailnet_url` (see Configuration). |
| `scripts/il-archive.py` | Archives done dashboard items and closed PM-ledger lines to trusty-memory, then removes them. Live by default; `--dry-run` writes nothing. |
| `scripts/stale-tasks.py` | Lists open, unparked dashboard tasks with no activity for `--hours` (default 24). Read only. |
| `scripts/watch-apply.py` | Applies the owner's `watch_changes` requests (Watch / Unwatch from the dashboard) with one `tm fleet project add\|remove` per key (`TM_BIN` overrides `tm`), and marks each `applied` on exit 0, else `failed` with the CLI's message. A key that is not a registry key is refused without a CLI call. `tm-fleet-check` runs it at the start of each pass. |
| `schemas/dashboard/` | The draft 2020-12 JSON Schemas for each dashboard collection. Seeded beside `scripts/`, where `dashboard_schema.py` reads them. |
| `scripts/dashboard-serve.py`, `scripts/dashboard_http.py`, `scripts/dashboard_page.py`, `scripts/dashboard_docs.py` | The dashboard server on `127.0.0.1:7890`, loopback only, behind a Host/Origin guard. `dashboard-serve.py` is the command and the server; `dashboard_http.py` the request handler and guard; `dashboard_page.py` the shim injected into the page, the page revision and the reader-library lookup; `dashboard_docs.py` the reader's path rules. `/config.json` serves `tailnet_url` and `/api/user` falls back to `owner_name` from `local/architect.json`. `--mode session --root DIR` serves one PM session's Intent Ledger instead. |
| `scripts/dashboard_il.py`, `scripts/dashboard_media.py`, `scripts/dashboard_viz.py`, `scripts/dashboard_harness.py` | The server's read-only views: every Intent Ledger (`/api/il`: the `datg.py` stores and the `tm dbatg` ones, one row per session; when a session has both, dbatg counts and `other_ledgers` names the other), the media library (`/media`), the Visualize data (`/api/viz`) and the Live snapshot (`/api/harness`). A missing input reads as a listed missing source, never an error. |
| `scripts/dashboard_harness_base.py` | What the session views share: the tmux questions, asked of every server, and the one rule for a live agent session (`is_agent_pane`, #14005): a tmux session counts when its name starts with `tm-`, or when one of its panes runs an agent program (`claude`, `codex`, `tcode`, tm itself, or Claude Code's bare version number). A pane at a plain shell is none. |
| `templates/dashboard/` | The page (`index.html`; its Goals section shows the Architect's Intent Ledger from `GET /api/il`, and the dashboard's own goal records only add sessions, brief and kind, #14005), the Live view (`live.html`) and the pinned reader libraries in `vendor/` (marked, DOMPurify; `VERSIONS.md` records them). `mermaid.min.js` is not shipped: the server serves it from the instance tree when an installation adds it. |
| `docs/specs/SPEC-IL-01.md` | The Intent Ledger spec the scripts above cite. A design record: trusty-mpm does not ship it. |
| `tests/` | pytest suite for the scripts above; `tests/fixtures/dashboard/golden/` holds the store fixtures the derive test reads, and `tests/fixtures/turn_active/` a real Architect pane that `turn-active.py` once failed on. The page tests run the page's JavaScript under `node` and skip without it. |

The dashboard store and server scripts are the one allowed copy of the dashboard code (DOC-82 LDG-1.2 interim ruling): `tm fleet init` seeds them into the Architect project only, never a PM project. They stay the reference until the Rust port (#10063) is live-checked (LDG-1.5). While both exist, one process writes a store (LDG-3.8): do not point `tm architect dashboard` verbs at the Architect's `local/owner-queue`.

## Configuration

Every setting is an environment variable with a default; no operator path,
account or session name is built in.

| Variable | Default | Used for |
| --- | --- | --- |
| `ARCHITECT_SESSION` | `tm-architect` | The Architect's tmux session: the only pane the poller sends keys to. |
| `ARCHITECT_POLL_SESSION` | `<ARCHITECT_SESSION>-poll` | The poller's own tmux session. The dashboard never lists it as a managed session. |
| `ARCHITECT_INBOX_DIR` | `<this dir>/inbox` | `events.jsonl`, `alerts.jsonl`, `poll-state.json`, `poll.log`, `poll.lock`, and the `il-cron.py` and `ctx-watch.py` state. |
| `ARCHITECT_QUIET_SESSIONS_FILE` | `<this dir>/local/quiet-sessions.txt` | One session name per line; `#` starts a comment. The same file `tm architect quiet` and the Rust poller read. |
| `ARCHITECT_PROJECT_DIR` | `~/trusty-mpm-projects/architect` | The Architect's project, used to find its transcripts. |
| `CLAUDE_CONFIG_DIR` | `~/.trusty-tools/trusty-mpm/claude-config` | The Claude Code config dir trusty-mpm launches under. |
| `SELF_CTX_DIR` | `<CLAUDE_CONFIG_DIR>/projects/<slug of ARCHITECT_PROJECT_DIR>` | Transcript directory override. |
| `CONTEXT_BAR_TOKENS` | `250000` | The context bar for every watched session and the Architect itself (#9997). |
| `CONTEXT_WINDOW_TOKENS` | `1000000` | The window a pane's `ctx N%` is read against; keep it above the bar. |
| `LOAD_FACTOR` | `1.5` | Load alert when the 5-minute average exceeds this many times the core count. |
| `TMUX_SOCKET` | tmux's own default | Selects the tmux server. |

### Instance settings: `local/architect.json`

Settings that name the owner or the owner's repos live in the Architect
project's own `local/architect.json`, never in a script (#10161).
`tm fleet init` seeds it with empty values; the Architect fills it in.
`scripts/architect_config.py` reads it: `architect_config.load()` returns the
resolved settings. A variable beats the file, the file beats the default, and
an empty variable counts as unset.

| Key | Type | Default | Variable |
| --- | --- | --- | --- |
| `owner_name` | string | `""`: say "the owner" | `ARCHITECT_OWNER_NAME` |
| `memory_palace` | string | `""`: derive it from the session or project | `ARCHITECT_MEMORY_PALACE` |
| `dashboard_port` | integer, 1 to 65535 | `7890` | `DASHBOARD_PORT` |
| `tailnet_url` | `""` or an `http://` / `https://` origin | `""`: the dashboard footer links localhost only | `DASHBOARD_TAILNET_URL` |
| `projects_root` | string, a directory | `""`: `~/trusty-mpm-projects` | `ARCHITECT_PROJECTS_ROOT` |
| `claude_config_dir` | string, a directory | `""`: `~/.trusty-tools/trusty-mpm/claude-config` | `CLAUDE_CONFIG_DIR` |
| `poll_interval_s` | integer, at least 1 | `60`: seconds between poll cycles; `fleet-poll.py` and `tm architect poll` both read it, and `--interval N` overrides it for one run | none |
| `repos` | `{name: {slug, gh_config_dir, checkout}}`, `slug` required | `{}` | none |
| `caps` | `{name: number}`; `builder_slots` an integer of 1 or more, `load_factor` above 0 | `{}`: each script's own constant | `LOAD_FACTOR` sets `caps.load_factor` |

`ARCHITECT_CONFIG` names another file. A missing or blank file gives the
defaults. Malformed JSON, a wrong type or an out-of-range value raises
`ConfigError` naming the file and the key, never the value; nothing falls back
to the defaults. An unknown key is ignored and listed in `Config.unknown`.
Session names stay variables only.

Caps the shipped scripts read (#10571): `datg_size_refuse` is the Intent Ledger
`state.json` size bar in bytes (default `65536`, owner ruling D74) and
`datg_size_warn` its warning bar (default half of the
refuse bar).

## Tests

```sh
cd python/trusty-architect && python3 -m pytest
```

`python3 tests/smoke_live_sessions.py` is a separate check for Linux with tmux (#14005). It runs the real dashboard server over real tmux
sessions in a temporary folder with its own HOME and its own tmux servers, and ends only what it started.

The tests need pytest and nothing else. CI runs them, plus the drift check's
selftest, only when this directory or the check changes.

## Export and scrub (maintainers)

Files reach this directory from the Architect checkout through the repository
root's `scripts/architect_export.py`, never by hand copy (#9171). It copies only
the paths in `scripts/architect_export_manifest.txt`, refuses instance paths
(`local/`, `owner/`, `records/`, `inbox/`, `docs/briefs/`, `.env*`,
`.mcp.json`) and symlinks even when listed, applies an out-of-tree rewrite
table, and exits non-zero on any leak residue. It requires an out-of-tree deny
file and writes nothing unless the result is clean.

```sh
python3 scripts/architect_export.py --source <architect checkout> \
  --staging <empty dir outside this repo> --deny-file <deny file> \
  --rewrite-file <rewrite file> --dry-run
```

Checklist for a PR that brings exported files in:

- [ ] Staged with `scripts/architect_export.py`, gate clean, then copied in.
- [ ] Ran `ARCHITECT_LEAK_DENY_FILE=<out-of-tree file> bash scripts/check_architect_subproject.sh` on the final tree.
- [ ] Ran the deny list over `git log -p origin/main..HEAD`.
- [ ] Opened the diff of every `*.json` and `*.jsonl` fixture.

## Deployment

trusty-mpm ships a byte-identical copy of every file under `scripts/`,
`schemas/`, `skills/`, `templates/` and `docs/` except `docs/specs/`, and the drift check
fails when one differs. `tm fleet init` writes them into the Architect project: `scripts/`, `schemas/dashboard/`, `templates/dashboard/`,
`.claude/skills/<name>/SKILL.md`, `CLAUDE.md`, `.gitignore`, `local/` and
`docs/architect/voice.md`.
It writes a file when it is absent, and replaces one whose bytes are an earlier
shipped version (an unedited copy, listed in trusty-mpm's `seed_history.tsv`
beside the fleet seed table), so a re-run
of `tm fleet init` is the refresh path for an existing install. Any other bytes
are an edit: the file is kept and reported as skipped ("custom copy kept").

Every `tm architect up` and `tm architect restart` runs the same refresh
before it launches anything (#11368, #12406):

- A missing seeded file is written; a script gets mode 0755.
- A stale file, whose sha256 differs from this binary's bundle but matches an
  earlier shipped version, is replaced. Its old bytes are kept first under
  `.trusty-mpm/architect-bundle/<tm version>/` with a `manifest.tsv`, and
  `tm architect restore` puts them back. A failed backup writes nothing and
  launches nothing.
- An edited file, whose sha256 matches no shipped version, is left as is. The
  shipped copy is written beside it as `<file>.shipped`, and the report names
  each edited script and the flag that replaces it.
- `tm architect up --replace-edited` also replaces an edited `scripts/` file,
  after keeping its bytes the same way, so `tm architect restore` returns them
  unchanged. When the release already kept a copy of that file, the edit goes
  to its own slot under `edits/` instead, listed in `edits.tsv`; no kept copy
  is overwritten, and the report names where the edit was kept. A file that
  changes between the plan and the write is left as is and reported. Files
  under `local/`, docs, templates and skills keep every edit.
- An up-to-date Architect changes nothing. The refresh never starts a second
  Architect: `up` acts on the one recorded Architect directory.

`tm architect up --dry-run` prints the planned writes and changes nothing;
`tm architect drift` lists each file's state without writing.
`provenance.json`, seeded as `docs/architect/bundle-provenance.json`, records the
prototype commit, the export manifest's sha256 and each shipped file's sha256;
`tm fleet init` and `tm fleet status` print it. After changing a shipped file,
run `scripts/architect_bundle_meta.py provenance` and then
`scripts/architect_bundle_meta.py history`; the Rust seed tests fail until both
are current.
With a launch it starts the poller through `scripts/start-fleet-poll.sh`, and
a start that fails fails the command.

## Not here yet

The question collector, the token-optimizer skill and agent, the usage feed (the
dashboard's Accounts rows and the Live view's feed file) and `fleet-restart`
stay in the prototype for now (#8536).

## Provision by hand

For a PM whose `tm` lacks `tm fleet init`, or whose `tm fleet init` fails.
Try `tm fleet init` first (`tm fleet --help` lists it). When it works, stop
here: it does every step below. When it fails, read its error and fix that
cause first. The hand procedure below makes the same project, but it skips
the preflight checks `init` makes. Do not run it beside a working Architect.

Rules:

- One Architect per user. Run `tmux has-session -t =tm-architect` first. If it
  succeeds, an Architect exists. Stop.
- Never add a git remote to the Architect's repo.
- Never set `TRUSTY_MPM_PM_UNRESTRICTED`. The `supervisor` profile replaces it.
- Never copy another installation's `CLAUDE.md`, `local/` or `inbox/`. Write
  them for this user.
- Launch the session only when the owner says so.

### 1. Check the prerequisites

| Need | Check |
| --- | --- |
| `tm`, `claude`, `tmux`, `gh`, `python3` on `PATH` | `command -v tm claude tmux gh python3` |
| trusty-memory and trusty-search healthy | `tm doctor`: the `memory` and `search` rows |
| A copy of this directory | A trusty-tools checkout. Below, `<src>` is its `python/trusty-architect/`. |

The scripts use the Python standard library only.

### 2. Make the project

```sh
dir=~/architect     # any path; use it in every step, and set ARCHITECT_PROJECT_DIR="$dir" if it is not the default
mkdir -p "$dir" && git -C "$dir" init   # local repo, no remote
printf 'profile = "supervisor"\n' > "$dir/.trusty-mpm.toml"
```

`git -C "$dir" remote` must print nothing.

### 3. Place the files

Copy each file only if the target is absent. Never overwrite an edited one.

```sh
src=<src>
mkdir -p "$dir/scripts" "$dir/local/projects" "$dir/local/users" "$dir/local/briefs" \
  "$dir/local/improvements/runs" "$dir/local/improver/runs" "$dir/local/drift-guard/runs" \
  "$dir/.claude/agents" "$dir/docs/architect"
cp -n "$src/templates/CLAUDE.md"        "$dir/CLAUDE.md"
cp -n "$src/templates/gitignore"        "$dir/.gitignore"
cp -Rn "$src/templates/local/."         "$dir/local/"
cp -n "$src"/scripts/*.py "$src"/scripts/*.sh "$dir/scripts/"
cp -Rn "$src/schemas" "$dir/"
cp -n "$src/docs/voice.md"             "$dir/docs/architect/voice.md"
for f in "$src"/skills/tm-fleet-check.md "$src"/skills/tm-context-refresh.md "$src"/skills/architect-*.md; do
  stem="$(basename "$f" .md)"
  mkdir -p "$dir/.claude/skills/$stem"
  cp -n "$f" "$dir/.claude/skills/$stem/SKILL.md"
done
cp -n "$src"/agents/*.md "$dir/.claude/agents/"
chmod 755 "$dir/scripts/fleet-poll.py" "$dir/scripts/input-state.py" \
  "$dir/scripts/start-fleet-poll.sh" "$dir/scripts/relay.sh" "$dir/scripts/posted.sh" \
  "$dir/scripts/verify-claim.py"
```

This is the same set `tm fleet init` writes. The setup skill
`skills/tm-architect-setup.md` is not copied here. It is a PM skill that tm
ships to every project.

### 4. Write the instance layer

Edit `$dir/CLAUDE.md` for this user. Do not copy it from elsewhere.

- Replace `<Name>` with the user's name for the relay marker.
- Add each watched project with `tm fleet project add <project>`; the
  project must be in the registry first. Goals go in `local/goals.md`.
- Set the cadence only if the owner wants a value other than the default.

The files under `local/` stay as seeded. The Architect fills them. Commit
the project:

```sh
git -C "$dir" add -- CLAUDE.md .gitignore .trusty-mpm.toml local scripts .claude
git -C "$dir" commit -m "chore: seed the Architect project"
```

### 5. Grant the profile

Add the absolute path of `$dir` to the user-level allowlist,
`~/.trusty-mpm/config.toml`. Extend an existing `[supervisor]` table; do not
add a second one:

```toml
[supervisor]
projects = ["/absolute/path/to/architect"]
```

Without this entry a launch runs the PM profile, not `supervisor`.

Do not grant direct action on other panes (a pm-guard lift) or twin mode
(`[supervisor.twin]`). Each is the owner's decision. Ask. `tm fleet init`
sets neither.

Give the Architect its own memory palace and search index. Both are named
`architect`. Do not name them `supervisor`: that is the profile, not the project.

```sh
trusty-memory link --path "$dir" --slug architect   # pins the palace in .trusty-tools/trusty-memory.yaml
trusty-search index "$dir" --name architect         # registers and indexes the project
```

```sh
git -C "$dir" add -- .trusty-tools
git -C "$dir" commit -m "chore: pin the Architect palace"
```

### 6. Check before launch

From `$dir`:

```sh
tm doctor | grep session_profile    # says a launch here runs the `supervisor` profile
tm fleet status --dir "$dir"        # only on a tm that has `tm fleet`; reports the pre-launch checks
python3 scripts/fleet-poll.py --dry-run   # one cycle: classifies panes, writes nothing, sends no keys
python3 scripts/input-state.py %<pane>    # prints `<pane> <empty|suggestion|typed|no-prompt> | <text>`
```

Pick `%<pane>` from `tmux list-panes -a -F '#{pane_id} #{session_name}'`.
Before the launch, `tm fleet status` shows `allowlist` and `profile` as `ok`.
It shows `session`, `launch_stamp`, `binding` and `this_session` as failing
until the launch, and exits 1. That is expected.

### 7. Launch (the owner's instruction only)

The Architect runs on Opus in tmux session `tm-architect`, or the name in
`ARCHITECT_SESSION`. Set `ARCHITECT_SESSION` in the poller's environment if
you choose another name (step 8 shows how).

```sh
tmux new-session -d -s tm-architect -c "$dir"
tmux send-keys -t =tm-architect "tm launch '$dir'" Enter
```

`tm launch` reads the allowlist entry and runs the `supervisor` profile on
its model. After the launch, `/model` in the pane must show Opus. If it shows
the PM profile, return to step 5.

### 8. Start the poller

```sh
"$dir/scripts/start-fleet-poll.sh"   # prints `started: tm-architect-poll` or `running: ...`
```

The poller runs in tmux session `<ARCHITECT_SESSION>-poll`. With a custom
name, run `ARCHITECT_SESSION=<name> "$dir/scripts/start-fleet-poll.sh"`.
The script is idempotent. The cycle length is `poll_interval_s` in
`local/architect.json` (default 60 s); `--interval N` overrides it for one run.

### 9. Verify after launch

- `ls "$dir/inbox/"` shows `poll.log` and `poll-state.json`. The poller
  appends `alerts.jsonl` when it raises its first alert.
- Run from `$dir`:
  `python3 -c "import importlib.util as u; s=u.spec_from_file_location('c','scripts/self-ctx.py'); m=u.module_from_spec(s); s.loader.exec_module(m); print(m.self_ctx_tokens())"`
  prints a token count once the Architect has a transcript. It prints `None`
  before that.
- `tm fleet status --dir "$dir"` exits 0 and prints `complete`.
- The Architect's first supervision pass appends an entry to
  `local/actions.md`.

When a step fails, report it to the owner. Do not start a second Architect.

## Intent Ledger notification results

`datg.py update --esc architect` and escalation entries in `datg.py batch`
save the ledger before calling the notification sender. Exit 0 means every
requested sender call succeeded (or no notification was requested); it does
not prove the Architect read or acted on a message. Exit 2 retains the existing
invalid-write contract. Exit 3 means **the ledger was saved, but notification
queueing was not confirmed for every escalation** (#10718).

The stdout item IDs are unchanged. On exit 3, stderr lists each escalation's
sender outcome, including successful sends in a mixed batch. The `esc` field
records requested routing; it is not proof of delivery. Nonzero sender exits
and timeouts can occur after queueing, so reconcile the intake/log before
retrying only the needed notification. Do not replay the saved update or batch:
it may contain committed additions and successful notifications. No automatic
retry or rollback occurs. Notification failures still append `notify_failure`
when the log is writable.

This result contract covers the Python CLI and its bundled script copies. The
Rust ledger writer records `escalated` events and journals outbox records with
the ledger commit instead of invoking this Python sender. Its exit 3 covers
lock/I/O errors, not this Python partial-success contract. Outbox commit alone
is not evidence of Architect ingestion or acknowledgement; migration to that
writer requires separate delivery verification.
