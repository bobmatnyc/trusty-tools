# Install Checkpoint Runbook

Use this runbook to install a new trusty-mpm build (`tm` and the daemon) on a
machine that has live managed sessions. It checkpoints every session first,
installs from a pinned git rev, restarts the daemon under launchd, relaunches
every session that needs a tmux server pairing, and says how to roll back.

It covers an unreleased build from a rev. A published release installs from the
registry instead: [release-workflow.md](release-workflow.md#release-steps),
step 9. Background on the install rules:
[worktree-discipline.md](worktree-discipline.md#installing-a-freshly-built-binary),
[ADR-0043](../adr/0043-cargo-bin-policy.md).

Origin: [#9032](https://github.com/bobmatnyc/trusty-tools/issues/9032), from the
2026-10-01 P1 install run, plus the #9004 relaunch step (Architect ruling
2026-10-02 16:14Z, fail closed).

## Three facts that shape the order

1. **The daemon restart leaves sessions running.** Since #10597 (owner
   ruling D82) a daemon SIGTERM or restart stops no managed session. A daemon
   older than #10597 stops every managed session when you stop it; a daemon
   at or after #10597 does not. Checkpoint every session before you stop the
   daemon; the relaunch in 7.2 also exits each unpaired session's `claude`.
2. **#9004 pairs a record with its tmux server.** From the build that contains
   #9004 (PR #9094), a record stores the tmux server it was created on
   (`tmux_server`, `<pid>:<start_time>`). Stop, delete and decommission act
   only when that value matches the live server.
3. **A session live at install time has no pairing, and tm will not stop,
   delete or decommission it** until it is relaunched. A record with no
   `tmux_server` fails closed. Resuming it while its tmux session is still live
   does not record the server; it is recorded when a resume creates a new tmux
   session (the #9004 changelog fragment in PR #9094).

## 0. Set up

Work from outside the checkout so no `.envrc`, `[patch]` table or relative path
applies. Keep a notes file for the run:

```bash
cd "$HOME"
CKPT="$HOME/install-checkpoint-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$CKPT"
SOCK="$HOME/Library/Application Support/trusty-mpm/trusty-mpm.sock"
health() { printf '{"jsonrpc":"2.0","id":1,"method":"mpm.health","params":{}}\n' | nc -U "$SOCK" | jq '.result'; }
```

`SOCK` is the daemon's Unix socket on macOS (`<data dir>/trusty-mpm/trusty-mpm.sock`,
or `$TRUSTY_DATA_DIR_OVERRIDE/trusty-mpm/trusty-mpm.sock` when that is set).
`health` sends one `mpm.health` frame to it and prints the same fields
`GET /health` returned. The daemon binds no TCP port since #6288 S3a, so there
is no `127.0.0.1:7880` to `curl`.

## 1. Pick and verify the rev

Install a full 40-character SHA from `main`, never a branch name.

```bash
gh pr view 9094 --repo bobmatnyc/trusty-tools --json state,mergeCommit
git -C <main-checkout> fetch origin main
git -C <main-checkout> merge-base --is-ancestor <merge-commit> <rev> && echo contains-9004
```

- `<main-checkout>` is a checkout of this repo. Use `git -C`; never `cd` into
  it. `fetch` only, never `pull`.
- PR #9094 must read `MERGED`. If it is still `OPEN`, the build has no #9004
  and steps 6 and 7 do not apply yet.
- `<merge-commit>` is the commit on `main` that PR #9094 produced. Use `<rev>`
  only if the `echo` prints.

## 2. Record the old state

```bash
tm --version                                    | tee    "$CKPT/old-tm-version.txt"
cargo install --list | grep -A2 '^trusty-mpm'   | tee    "$CKPT/old-cargo-install.txt"
health | jq '{version,build_id,pid,supervised}' | tee    "$CKPT/old-health.json"
tm status 2>&1 | head -3                        | tee    "$CKPT/old-status.txt"
launchctl print gui/$(id -u)/com.trusty.mpm | grep -E 'state|pid' \
                                                | tee    "$CKPT/old-launchd.txt"
tm sessions ls --json --no-prune | jq -r 'if type=="array" then . else .sessions end
  | .[] | [.id, .name, .state, .kind] | @tsv'   | tee    "$CKPT/sessions-before.tsv"
cp ~/.trusty-mpm/session-manager/sessions.json "$CKPT/sessions-before.json"
```

- The old rev is in the `cargo install --list` line, for example
  `trusty-mpm v1.7.10 (https://github.com/bobmatnyc/trusty-tools?rev=<sha>#<sha8>)`.
  A registry install shows no URL. This line is your rollback target.
- `mpm.health` carries `version`, `build_id` and `pid`. It reads the daemon's
  Unix socket, which an old daemon serves too (since #6288 slice 2), so the
  same command works before and after the install. `tm status` prints
  `daemon: reachable (pid N, version V)` over the same socket.
  `TRUSTY_MPM_URL` no longer selects a daemon (#6288).
- The `cp` copies a data file. The ban on `cp` applies to binaries.

## 3. Pre-install checkpoint: pause every live session

A checkpoint is each session's own `/tm-session-pause`. Take one for every
session in `sessions-before.tsv` whose state is `active`, the Architect session
included. The skill writes
`<project>/.trusty-mpm/sessions/<session-id>/session-YYYYMMDD-HHMMSS.md`,
appends a `pause` line to `sessions-log.jsonl`, and publishes a session ref to
`origin` (skill text:
`~/.trusty-tools/trusty-mpm/claude-config/skills/tm-session-pause/SKILL.md`).

1. In each session, run `/tm-session-pause <one line on current work>`. To ask
   a session from outside, `tm sessions send <ID> <TEXT>` injects text into its
   pane. Its `--help` does not say whether it submits the line, so check the
   result in step 2 below.
2. Verify per project directory. A session is checkpointed only when a new
   `pause` line names it:

   ```bash
   tail -n 5 <project>/.trusty-mpm/sessions/sessions-log.jsonl
   ```

   A line looks like
   `{"session_id":"<id>","event":"pause","snapshot":"<id>/session-<ts>.md","timestamp":"<rfc3339>"}`.
   The timestamp must be later than the start of this run. The snapshot file
   must exist.
3. In each pause result, read `ref_published` and `skipped_dirty_worktrees`.
   `ref_published: false` with a `ref_error` means the durable copy did not
   reach `origin`. A dirty worktree still holds unsaved work. Report both to the
   operator and stop for a decision.

Do not continue until every active session has a verified snapshot. Resume
later with `/tm-session-resume` ("Resume" in step 7).

## 4. Install

```bash
cd "$HOME"
CARGO_NET_GIT_FETCH_WITH_CLI=true \
  env -u CARGO_TARGET_DIR \
  cargo install --git https://github.com/bobmatnyc/trusty-tools \
    --rev <rev> trusty-mpm --locked 2>&1 | tee "$CKPT/install.log"
echo "EXIT=${PIPESTATUS[0]}"
```

Rules, each checked against the repo:

- `--git` plus `--rev <full-sha>` plus `--locked`. Add `--force` only if cargo
  says the package is already installed.
- Never `cp` a binary into `~/.cargo/bin`: the next exec is SIGKILLed with an
  invalid signature
  ([release-workflow.md](release-workflow.md#macos-code-signing-critical-alert)).
- Never `cargo install --path`, and never from a worktree
  ([ADR-0043](../adr/0043-cargo-bin-policy.md)).
- `CARGO_NET_GIT_FETCH_WITH_CLI=true` makes cargo fetch with the `git` CLI, so
  your git credential helper applies.
- `env -u CARGO_TARGET_DIR` drops the shared target dir. `cargo install` then
  builds in its own temporary directory. An install target dir must sit
  outside `~/.trusty-tools/cargo-target`: `tm build-lease` treats everything
  under it as shared
  (`crates/trusty-mpm/src/core/build_lease/target_dir.rs`). `cargo install` is
  on the hook's heavy-build list, so an agent run is rewritten to `tm
  build-lease -- cargo install …`. Run outside any checkout with the shared
  `CARGO_TARGET_DIR` still set, the lease builds a `--git` or registry
  install in a private directory it makes and removes, so no private
  `CARGO_TARGET_DIR` grant is needed; a `--path` install, or an explicit
  `--target-dir` naming the shared dir, is still refused (#12656). Expect a
  cold build of the whole graph
  ([agent-cost-controls.md](agent-cost-controls.md#2-the-shared-cargo_target_dir-comes-from-the-repo-local-envrc)).
- Read the exit code, not the log tail. `PIPESTATUS[0]` is `cargo`'s status.

Then confirm what landed, and sign if you use Developer ID signing:

```bash
cargo install --list | grep -A2 '^trusty-mpm'   # must show ?rev=<rev>
command -v tm                                    # must be ~/.cargo/bin/tm
tm --version
tctl sign trusty-mpm                             # only with a Developer ID cert
```

`tm doctor` reports `binary_provenance` as `Warn` for a git install ("pinned to
a commit"). That is expected here
(`crates/trusty-mpm/src/core/binary_provenance.rs`).

## 5. Restart the daemon and dependent services

launchd owns the daemon (label `com.trusty.mpm`), so `tm restart` refuses.
Use the restart command from
[release-workflow.md](release-workflow.md#launchd-domain-and-restart-sequence-verified-2026-10-05-aq-9c-release).
Do not use `kickstart -k`: a forced restart keeps the old service settings and
skips the session drain.

```bash
launchctl print gui/$(id -u)/com.trusty.mpm | grep -E 'state|pid'   # launchd's pid
lsof -nP -U | grep -F "$(dirname "$SOCK")/" | awk '{print $2}' | sort -u   # who holds the socket
```

The `lsof` filters on the socket's directory, not its file name: the daemon
binds a temporary name in that directory and renames it, and `lsof` reports
the bound name (for example `.fn2gphtf2lm0`). A client connection shows no
path, so every pid printed is a listener.

If a pid other than launchd's appears, an orphan holds the socket. Stop here and apply
[the orphan-listener rule](release-workflow.md#one-time-fda-grant-after-first-signed-install)
before you continue.

```bash
launchctl bootout gui/$(id -u)/com.trusty.mpm;
for i in $(seq 30); do launchctl print gui/$(id -u)/com.trusty.mpm >/dev/null 2>&1 || break; sleep 1; done;
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.mpm.plist
```

### 5.1 Restart the dependent services

Two more launchd agents run binaries that an install can replace. Each runs
from `~/.cargo/bin`, so the old process keeps the old code until you restart
it.

| Label | Runs | Changed by installing |
|---|---|---|
| `com.trusty.mpm.supervisor` | `tm supervisor` (`crates/trusty-mpm/deploy/supervisor/com.trusty.mpm.supervisor.plist`) | `trusty-mpm` (the `tm` binary) |
| `com.trusty.architect-sched` | `trusty-architect-sched daemon --root <root>` (`crates/trusty-architect/src/sched/plist.rs`) | `trusty-architect` |

Order: `com.trusty.mpm` first (this section), then
`com.trusty.mpm.supervisor`, then `com.trusty.architect-sched`. Restart a
service only when this install changed its binary. Compare the ledger rev
before and after the install:

```bash
cargo install --list | grep -A2 -E '^(trusty-mpm|trusty-architect) ' | tee "$CKPT/ledger-before.txt"   # before step 4
cargo install --list | grep -A2 -E '^(trusty-mpm|trusty-architect) ' | tee "$CKPT/ledger-after.txt"    # after step 4
diff "$CKPT/ledger-before.txt" "$CKPT/ledger-after.txt"
```

A rollup install restarts only the services whose binaries changed. A rollup
that does not touch `trusty-architect` leaves `com.trusty.architect-sched`
running. A rollup that changes `tm` restarts `com.trusty.mpm` and
`com.trusty.mpm.supervisor`.

Run each restart from a launchd session in the user's GUI domain.
`launchctl managername` must print `Aqua`. In a `Background` session
`launchctl bootout` can return 0 and do nothing
([release-workflow.md](release-workflow.md#launchd-domain-and-restart-sequence-verified-2026-10-05-aq-9c-release)).
Use the graceful pair, never `kickstart -k`. Do one service at a time:

1. Record the old pid and wait for it to exit after the `bootout`:

   ```bash
   LABEL=com.trusty.mpm.supervisor          # then com.trusty.architect-sched
   OLD=$(launchctl print gui/$(id -u)/$LABEL | awk '/^[[:space:]]*pid =/{print $3}')
   echo "$LABEL old pid: $OLD"
   launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/$LABEL.plist
   while kill -0 "$OLD" 2>/dev/null; do sleep 1; done   # add a cap in a script
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/$LABEL.plist
   ```

   A `bootstrap` sent while the old process still exits fails with error 5.
   `com.trusty.architect-sched` has `ExitTimeOut` 60, so its exit can take up to
   a minute.

2. Check the result:

   ```bash
   launchctl print gui/$(id -u)/$LABEL | grep -E 'state|pid'
   ```

   Pass when `state = running` and `pid` differs from the old pid. The same pid
   means the restart did not happen. For the supervisor, also check that
   `written_at` in `~/.trusty-mpm/supervisor-metrics.json` is newer than the
   restart. For `com.trusty.architect-sched`, check that the tail of its
   `stderr.log` (under `<root>/local/logs/sched/`) shows no startup error.

If a `bootstrap` fails after a successful `bootout`, the service is down. Stop
and report, with the tail of its `StandardErrorPath` log. Do not use
`launchctl load` and do not start the process by hand.

### 5.2 Content deploy (rollup installs only)

A rollup install deploys the content bundle once, after the binaries and
services above, from the rollup head. Do not deploy content before that
install: a running session reads new agent and skill content only when it
relaunches, so an earlier deploy changes shared config for every live session
and helps none. The `content-v*` tag for a release is cut with the release.

1. Use a clean worktree at the rollup head, never a main checkout (it can sit
   detached on an older commit that lacks the content). `cd` into the worktree
   for every command below, so the trusted dev-checkout source wins.
2. Copy every target first, with one timestamp: `~/.trusty-mpm/framework/`,
   `~/.trusty-tools/trusty-mpm/claude-config/agents` and `settings.json`,
   `~/.trusty-mpm/claude-config/agents` and `skills`, and both `.claude.json`
   files (`~/.trusty-tools/trusty-mpm/claude-config/.claude.json` and
   `~/.trusty-mpm/claude-config/.claude.json`). Name each copy
   `<tree>.bak-YYYYMMDDTHHMMZ`. Keep each `.claude.json` copy mode 0600 and
   never print it.
3. Record `tm doctor` rows `agent_orphans` and `skill_staleness`.
4. `TM_SKIP_MCP_AUTO_SETUP=1 tm install`, then
   `TM_SKIP_MCP_AUTO_SETUP=1 tm reinstall`. No `--reset-agents`, no `--force`.
5. Verify: `tm content status` shows source `dev` at the rollup head;
   `grep -c <issue>` on the three BASE-AGENT.md copies
   (`~/.trusty-mpm/framework/agents`,
   `~/.trusty-tools/trusty-mpm/claude-config/agents`,
   `~/.trusty-mpm/claude-config/agents`) is at least 1 for the rule the
   rollup adds; the `tm doctor` rows from step 3 are no worse.
6. Rollback: move the changed tree aside, then copy the `.bak` tree back.

## 6. Health checks and new pid and version

An `ok` from `mpm.health` alone proves nothing: a client racing the restart can
spawn an orphan daemon
([release-workflow.md](release-workflow.md#one-time-fda-grant-after-first-signed-install)).
Check launchd's own view too.

```bash
health | jq '{status,version,build_id,pid,supervised,degraded}' | tee "$CKPT/new-health.json"
launchctl print gui/$(id -u)/com.trusty.mpm | grep -E 'state|pid' | tee "$CKPT/new-launchd.txt"
tm status 2>&1 | head -3
tm doctor
```

Pass when all hold:

- `status` is `ok`, `degraded` is empty.
- `pid` in `new-health.json` differs from `old-health.json`, and equals the
  `pid` in `new-launchd.txt`. Same pid means the restart did not happen.
- `build_id` differs from `old-health.json`. `version` may stay the same when
  only the rev changed.
- `tm doctor`: `daemon_orphan` is `OK`. `.supervised: true` alone is not proof
  (a reparented orphan reads true); the pid comparison is.

## 7. Relaunch every session that has no pairing

### 7.1 Inventory

```bash
jq -r '.sessions | to_entries[] | .value | select(.state=="active" or .state=="stopped")
  | [.id[0:8], .tmux_name, .state, .kind, (.tmux_server // "NONE")] | @tsv' \
  ~/.trusty-mpm/session-manager/sessions.json | tee "$CKPT/pairing-after-restart.tsv"
```

`sessions.json` holds `.sessions` as an object keyed by session id. A row with
`NONE` has no pairing. Expect two groups:

- `active` with `NONE`: still live, no server identity. This includes the
  Architect session. Relaunch it (7.2).
- `stopped`: its pane ended while the daemon was down — a daemon older than
  #10597 stopped every session on SIGTERM. Resume it (7.3).

### 7.2 Relaunch a live, unpaired session

The script is session-relaunch.sh, under scripts/ in the **supervisor** project
(`bobmatnyc/supervisor`), not in this repo. Run it from that checkout, one
session at a time:

```bash
<supervisor>/scripts/session-relaunch.sh [--stop-tasks] <session> [log]
```

Not for the Architect session: relaunch it with `tm architect up` (or
`tm architect restart` for a live one), which records the launch so the
pm-guard keeps its anchor exemptions. The poller's watchdog does the same
(#11367).

- `<session>` is the tmux session name (the `name` column of `tm sessions ls`,
  for example `tm-dogfood`).
- Precondition: step 3 is verified for this session, and its input box is empty
  or shows a suggestion.
- It sends `/exit`, waits for the shell, runs `tm`, then `/rename`,
  `/remote-control` and `/tm-session-resume`. It logs one line per step to
  `<supervisor>/inbox/relaunch.log` unless you pass `[log]`.
- It stops, with exit 1, and logs `SKIP input=…`, `STOPPED: background work
  running`, `EXIT-FAILED` or `LAUNCH-TIMEOUT`. For `STOPPED`, rerun with
  `--stop-tasks` only if losing the background work is acceptable.
- It keeps the tmux session alive. Per fact 3, a resume into a still-live tmux
  session may not record the server. Run 7.4 after every relaunch; do not
  assume.

### 7.3 Resume a stopped session

```bash
tm sessions resume <ID_OR_NAME>
```

The resume creates a new tmux session, which records the pairing. Then
`/tm-session-resume` inside it to reload the checkpoint.

### 7.4 Verify the pairing for each relaunched session

```bash
NAME=<tmux-session-name>
jq -r --arg n "$NAME" '.sessions | to_entries[] | .value | select(.tmux_name==$n)
  | [.id[0:8], .state, (.tmux_server // "NONE")] | @tsv' ~/.trusty-mpm/session-manager/sessions.json
env -u TMUX tmux display-message -p -t "=$NAME:" '#{pid}:#{start_time}'
```

The two `<pid>:<start_time>` values must be equal. `NONE`, or a mismatch, means
the session is still unpaired.

If a session is still `NONE` after 7.2, tm cannot end its tmux session (fail
closed). The operator ends it by exact target, after the checkpoint is
verified, then resumes:

```bash
tmux kill-session -t "=$NAME"
tm sessions resume $NAME
```

This is an operator decision. It terminates that session's agents. `tm hook
--pm-guard` may deny a `kill-session` from an agent session. Re-run 7.4.

## 8. Post-install live checks

Run against the installed binary, not a debug build.

1. Version and source: `tm --version`, and `cargo install --list` shows the new
   `?rev=`.
2. Sessions are all back. Compare ids, names, states and kinds with
   `sessions-before.tsv`; never the row index, which renumbers across a
   restart:

   ```bash
   tm sessions ls --json --no-prune | jq -r 'if type=="array" then . else .sessions end
     | .[] | [.id, .name, .state, .kind] | @tsv' | sort > "$CKPT/sessions-after.tsv"
   sort "$CKPT/sessions-before.tsv" | diff - "$CKPT/sessions-after.tsv"
   ```

   Every difference needs an explanation (a session you stopped, a pruned
   record).
3. Every `active` row in `pairing-after-restart.tsv` now has a `tmux_server`
   (7.4).
4. Kill guard accepts a paired session. Create a throwaway session, check its
   pairing, stop it, confirm the tmux session is gone. `<ABS_PATH>` must be an
   absolute path to an existing directory; `.` is refused.

   ```bash
   tm sessions new <ABS_PATH> --task "install check" --no-inject --name-hint install-check
   tm sessions ls --no-prune | grep install-check      # note the name
   # 7.4 for that name: a non-NONE tmux_server
   tm sessions stop <name>
   tmux has-session -t "=<name>"                       # must fail: session is gone
   ```

   Do not `decommission` it: that removes the workspace from disk.
5. The Architect session answers and is paired.
6. `tm doctor` has no new `Fail`. Content rollups: the deployed-content checks
   in the release live-check table.

## 9. Rollback

Roll back when step 6 fails, or when a step 8 check shows a regression you can
attribute to the new build. The target is the old line in
`old-cargo-install.txt`.

1. Checkpoint every active session again (step 3). The shutdown in the next
   step stops them.
2. Reinstall the old build:

   ```bash
   cd "$HOME"
   # old build was a git rev:
   CARGO_NET_GIT_FETCH_WITH_CLI=true env -u CARGO_TARGET_DIR \
     cargo install --git https://github.com/bobmatnyc/trusty-tools --rev <old-rev> trusty-mpm --locked
   # old build was a registry release:
   env -u CARGO_TARGET_DIR cargo install trusty-mpm --version <old-version> --locked
   ```

   Add `--force` only if cargo refuses with an already-installed message.
3. Restart the daemon (step 5) and run the step 6 checks. `cargo install
   --list` and `version` must match `old-cargo-install.txt` and
   `old-health.json`; `pid` and `build_id` differ, because both are new.
4. Resume stopped sessions (7.3).
5. `sessions.json` needs no restore. The old build ignores the `tmux_server`,
   `stop_completed` and `stop_ended_in_error` fields (the record types set no
   `deny_unknown_fields`). A finished `tcode` run is stored as
   `"stop_cause":"deliberate"` with `"stop_completed":true`, and one that ended
   in error with `"stop_ended_in_error":true` instead, so an older build reads
   either as deliberately stopped and does not run it again (#13833). The copy in
   `sessions-before.json` is for a corrupt store only; stop the daemon before
   you put it back.

A rollback returns the pane-id-only ownership check from #8935. The
server-restart collision that #9004 closes can recur until you reinstall the new
build.

## Gaps and open items

- `session-relaunch.sh` lives in the supervisor project, not in this repo. This
  runbook cannot link it as a path, and a change to it is not covered by this
  repo's gates.
- Whether the script's in-place relaunch records the server is not established
  by the code in this repo. The #9004 changelog says a resume into a live tmux
  session does not. Step 7.4 is the proof, and its fallback is the operator
  kill.
- `tm sessions send` does not document whether it submits the text.
- [#9101](https://github.com/bobmatnyc/trusty-tools/issues/9101): daemon
  shutdown kills by name. Step 3 stays mandatory until it closes.
