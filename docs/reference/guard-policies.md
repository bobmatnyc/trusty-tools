# Guard policies

Generated from `crates/trusty-mpm/src/core/guard_policy_entries.rs` by the `policy_doc_matches_table` test (#10641). Do not edit by hand; run `TM_UPDATE_GUARD_POLICY_DOC=1 cargo test -p trusty-mpm --lib policy_doc_matches_table`.

Every `tm hook --pm-guard` and `tm hook --egress-guard` refusal ends with `[policy <id> <rule>; source: <source>]`.

Which guards each session class runs (#12309): a PM session and the Architect each run `tm hook --pm-guard` (the Architect's in exec form), `tm hook --egress-guard` and `tm hook --pm-guard-shadow`. A subagent runs under its parent session's hooks. `[pm_guard] enabled = false` removes only `--pm-guard`; the shadow guard still enforces GP-006 (its rule 1) and GP-055 in every session, and the shared-temp wildcard check of GP-005 in every session that sets none of `TRUSTY_MPM_DISABLE_HOOKS`, `TRUSTY_MPM_DIVERT_WORKER` and `TRUSTY_MPM_PM_UNRESTRICTED=1`.

In a PM or agent Claude Code session a guard that fails (it panics, errors, or, in a release build, has not decided 8 s after it starts) lets the call run, and the hook entry sets no `onFailure`, so a hook timeout or a `tm` binary that is missing or cannot start lets it run too (#12435). One timeout refuses in every session, under GP-004: the 8 s end during a step the guard counts as reading the text of the command, and those steps took at least half of the 8 s. Every other timeout keeps the answer above, so this is no promise for every input. In the Architect's session a failing guard still refuses writes; read-only tools and exactly `tm doctor`, `tm install ...` and `cargo install trusty-mpm --version <v> --locked` run. A debug build arms no watchdog, because an unoptimized `tm` can take longer than 8 s on a megabyte command; there a stall falls through to Claude Code's 10 s hook timeout. The Architect's entry keeps `onFailure: "block"`, so there a guard hook that times out, or a `tm` binary that is missing or cannot start, refuses every tool: from a terminal outside the session, reinstall with `cargo install trusty-mpm --version <v> --locked`, or set `[pm_guard] enabled = false` in `~/.trusty-mpm/config.toml` and relaunch the session.

| Id | Rule | Binds | Absolute | Architect core limit | Source | Summary |
|---|---|---|---|---|---|---|
| GP-000 | `policy-lookup-miss` | PM, Architect, Agent | yes | the guard stays on | #10641 (owner ruling D29) | A refusal named no policy-table entry, so the guard denies rather than allows. |
| GP-001 | `unreadable-payload` | Architect | yes | the guard stays on | #7975, #13758 | A PreToolUse payload that is empty, unreadable, truncated or not a JSON object is denied in the Architect's session and in one with no profile stamp; in a stamped PM or agent session the call runs once the guard has logged the reason on stderr, and is denied when that line cannot be written. |
| GP-002 | `unclassifiable-payload` | PM, Architect, Agent | no | the guard stays on | #7975 | A payload without a string tool_name and an object tool_input is denied. |
| GP-003 | `guard-failure` | Architect | yes | the guard stays on | #10600, #10641, #12435 | In the Architect's session a guard run that panics or errors before deciding refuses the call, bar the recovery allowlist; a PM or agent call runs. |
| GP-004 | `unclassifiable-command` | PM, Architect, Agent | yes | the guard stays on | #6660, #9001 | A Bash command the guard cannot lex (ANSI-C quoting, unbalanced quotes), or that takes more work to read than one call may spend, is denied, and so is one whose counted text reading runs at the 8 s deadline and took at least half of that time. |
| GP-005 | `destructive-delete` | PM, Architect, Agent | yes | the guard stays on | #4031 | No delete of a filesystem root, home, the repo root, a .git directory or a worktree root, and no `rm` with a wildcard directly under a shared temp root (`/tmp` or `/var/folders/<x>/<y>/T`, #13814). `tm hook --pm-guard` refuses all of them; `tm hook --pm-guard-shadow` refuses only the shared-temp wildcard. The Absolute column does not cover the shared-temp wildcard check: `TRUSTY_MPM_DISABLE_HOOKS`, `TRUSTY_MPM_DIVERT_WORKER` and `TRUSTY_MPM_PM_UNRESTRICTED=1` lift it in both guards. |
| GP-006 | `trust-anchor-write` | PM, Architect, Agent | yes | the guard stays on | #8878 D4 | No write to a guard trust anchor (launch records, user config, tm's own launchd job plists). `tm hook --pm-guard` refuses the launch records and user config; rule 1 of `tm hook --pm-guard-shadow` refuses all three, including the job plists. The only exemption rule 1 grants is intended (#12309, #12420): the bound Architect's main thread may write `~/Library/LaunchAgents/com.trusty.*.plist`. Its subagents, an Architect with no launch record and a binding check that fails stay refused. |
| GP-007 | `secret-file-read` | PM, Architect, Agent | yes, bar the checks rule key `secrets` lifts (see Rule keys) | secret locations only | #7266, #8879, #8939 | No command or Read that prints a secret file or a credential value. |
| GP-008 | `kuzu-store-read` | PM, Architect, Agent | yes | secret locations only | #8625 (ruling B10) | No direct read of a kuzu memory store. |
| GP-009 | `kuzu-import-python` | PM, Architect, Agent | yes | secret locations only | #9794 (ruling Q1) | No trusty-memory kuzu import with --python. |
| GP-010 | `d4-floor` | PM, Agent | yes | - | #8878 D4 | No exfiltration upload, raw disk tool, force-push or anchor write outside the Architect. |
| GP-011 | `architect-pane` | PM, Agent | yes | - | #8902 | No tmux verb aimed at the Architect's pane from any other session. |
| GP-012 | `tmux-target-unresolved` | PM, Architect, Agent | yes | exact pane targets | #9001 | A tmux target must resolve exactly to an existing pane, window or session. |
| GP-013 | `fleet-relaunch` | PM, Architect, Agent | yes | checkpoint first | #10033 | No hooked session runs tm fleet relaunch, the Architect included. |
| GP-014 | `read-only-dispatch` | Agent | no | - | #8439 | A read-only dispatch runs only allowlisted read shapes. |
| GP-015 | `worktree-add` | PM, Architect, Agent | no | the guard stays on | #3977, #7497 | No git worktree add under a temp root or past the disk threshold. |
| GP-016 | `secret-file-copy` | PM, Architect, Agent | no | secret locations only | #7122 | No shell copy or move of a secret-shaped file into a worktree. |
| GP-017 | `main-checkout-destructive` | PM, Agent | no | - | ADR-0037 | No command that destroys uncommitted work in a main checkout. |
| GP-018 | `head-switch` | PM, Architect, Agent | no | the guard stays on | #8572 | No HEAD switch in a main checkout over another session's uncommitted edit. |
| GP-019 | `main-checkout-commit` | PM, Agent | no | - | ADR-0044, ADR-0048, ADR-0049 | No commit in a main checkout beyond a docs-and-config set. |
| GP-020 | `docs-commit` | PM, Agent | no | - | ADR-0049 | No docs commit in a main checkout another live writer stands in. |
| GP-021 | `head-move` | PM, Agent | no | - | ADR-0048 decision 10, ADR-0053, #9127 | No merge or rebase of a main checkout another live writer stands in. |
| GP-022 | `linked-worktree-head-move` | PM, Agent | no | - | #8161 | No HEAD move into a linked worktree a live agent holds. |
| GP-023 | `main-checkout-write` | PM, Agent | no | - | ADR-0044, ADR-0048 | No edit-tool write into a main checkout outside the write boundary. |
| GP-024 | `protected-path-write` | PM, Agent | no | - | #8928 | No write to settings, .mcp.json, git config or hooks, or hook-run paths. |
| GP-025 | `subagent-fanout` | Agent | no | - | #4784 | A subagent never dispatches further subagents. |
| GP-026 | `enter-worktree` | Agent | no | - | #7172 | A worktree-pinned agent never switches worktrees. |
| GP-027 | `worktree-remove` | Agent | no | - | #5791, ADR-0057 | An agent never removes a worktree; the PM does. |
| GP-028 | `worktree-remove-recheck` | Agent | no | - | ADR-0057, #7889 | A version-control removal proceeds only once clean, pushed, merged and unowned are proven. |
| GP-029 | `resume-worktree` | PM, Architect | no | the guard stays on | #8004 | No SendMessage that resumes an agent whose isolated worktree is gone. |
| GP-030 | `dispatch-content` | PM, Architect | no | the guard stays on | #9011 (owner ruling 09(a)) | A dispatch is classified against the installed content roster; with none it is refused. |
| GP-031 | `worktree-grant` | PM, Architect | no | the guard stays on | ADR-0048 | A writer dispatched from a main checkout gets a worktree or is refused. |
| GP-032 | `worktree-grant-dispatch` | PM, Architect | no | the guard stays on | ADR-0048, #5769 | A granted dispatch is refused while another live writer holds the checkout. |
| GP-033 | `dispatch` | PM, Architect | no | the guard stays on | #4480, #5923 | No second file-mutating agent in a working directory that already has one. |
| GP-034 | `agent-cost` | Agent | no | - | #4837 | A subagent past its context ceiling is stopped. |
| GP-035 | `build-lease` | PM, Architect, Agent | no | shared target directories | #8261 | A heavy build runs under tm build-lease or not at all. |
| GP-036 | `persona-deny-by-default` | Agent | no | - | #2231 | Opt-in: a subagent whose persona failed is refused guarded tools. |
| GP-037 | `file-change-budget` | PM | no | - | #2918 (prohibitions P1, P5) | A PM's direct file changes are capped per turn; past the cap it delegates. |
| GP-038 | `pm-tool-policy` | PM | no | - | #1977 (prohibitions P1-P11) | A PM delegates builds, tests, network calls and source edits. |
| GP-039 | `egress-unreadable-payload` | PM, Architect, Agent | yes | the guard stays on | #8454 | The egress guard denies a payload it cannot read. |
| GP-040 | `egress-unclassifiable-payload` | PM, Architect, Agent | yes | the guard stays on | #8454 | The egress guard denies a payload it cannot classify. |
| GP-041 | `egress-unnamed-resource-server` | PM, Architect, Agent | yes | the guard stays on | #8454 | An MCP resource call must name its server. |
| GP-042 | `egress-malformed-mcp-name` | PM, Architect, Agent | yes | the guard stays on | #8454 | An MCP tool name the guard cannot parse is denied. |
| GP-043 | `egress-family` | PM, Architect, Agent | yes | no unruled outward action | #8454, #10387, #10447, #11194, #11273, #11521 | No messaging or mail family call (Slack, Gmail, Notion, chat) from a subagent, an unknown thread or an unstamped session. A main thread with a valid PM or Architect stamp may read, send and write with no launch record and no bind step (#11521); a PM's subagent may read Gmail and Google Workspace. Every allow writes one audit line or denies. |
| GP-044 | `egress-bash` | PM, Architect, Agent | yes | no unruled outward action | #8454, #10447, #11273 | No Bash command that reaches a messaging or mail endpoint or runs a sender, without the tm launch record. |
| GP-045 | `egress-channel-tainted` | PM, Architect, Agent | yes | no unruled outward action | #8433, #8454 | No outward call from a session whose channel is tainted. |
| GP-046 | `egress-policy-not-ready` | PM, Architect, Agent | yes | no unruled outward action | #9741, #8454 | A tainted call is denied while the egress policy cannot be loaded. |
| GP-047 | `egress-architect-audit-unwritable` | PM, Architect | yes | no unruled outward action | #10447, #11194, #11273 | A main-session egress allow (Architect send, PM owner-DM send, family read) stands only once its audit line is written. |
| GP-048 | `egress-guard-panic` | PM, Architect, Agent | yes | the guard stays on | #8454 | An egress guard run that panics denies the call. |
| GP-049 | `guard-timeout` | Architect | yes | the guard stays on | #10600, #10641, #12435 | Release builds, Architect's session: a guard run that has not decided by its 8 s deadline refuses the call, bar the recovery allowlist; a PM or agent call runs. |
| GP-050 | `tmux-kill-server` | PM, Architect, Agent | yes | checkpoint first | #10665 | No tmux kill-server or kill-session -a on the fleet server (default, $TMUX, -L default, a tm- server, case folded), and no kill-session there unless it names a literal non-tm- session; a scratch -S or -L is allowed. A script the call runs that is shown to do either is refused too. With `[pm_guard] enabled = false` the egress guard still refuses both, typed or in a script, but no kill of one session (#14510). Other findings are log-only. |
| GP-051 | `fable-cap` | PM, Architect | no | the guard stays on | #11353 (owner ruling Dq7) | Only PM, engineer (incl. any *-engineer) and research agents run on a Fable model; any other dispatch that would is refused. |
| GP-052 | `stale-input-hash` | PM, Agent | no | - | #10574 (owner ruling Dr8) | No replacing write to a registered artifact that changed since it was last read, was never read, or whose record store cannot be read. |
| GP-053 | `locked-path-write` | PM, Agent | no | - | #10574 (owner ruling Dr8) | No write to a locked artifact, whatever its hash. |
| GP-054 | `live-root-removal` | PM, Architect, Agent | yes | the guard stays on | #12224 | No git worktree remove (with or without --force) or rm of a directory a live session uses as its root or a live tmux pane stands in; an untaken census or an unresolved recursive delete target refuses too. |
| GP-055 | `process-name-kill` | Agent | yes | - | #12199 | A subagent kills only processes it started: no pkill by name or pattern and no killall <name>; kill by recorded pid or process group, or pkill -f an absolute path under the session's own temp dir. |
| GP-056 | `computed-command` | PM, Architect, Agent | yes, bar the checks rule key `secrets` lifts (see Rule keys) | secret locations only | #10567 | No sh -c, bash -c or eval string whose command word is an expansion; a variable is not resolved, even one the same command line set to a plain literal. |
| GP-057 | `task-ref` | PM | no | - | #12897 | Unless [pm] task_ref_mode = "warn" (default "refuse"), no PM Agent or Task dispatch whose prompt has no line starting `Task: <id>` with an Intent Ledger id (`Task: zz-T0x@0101`, `Task: zz-T0x`). |

## Rule keys

`[pm_guard.rules] <key> = false` in the operator config `~/.trusty-mpm/config.toml` switches off the checks the table below names, on the guarded path and under the bypass variables, from the next tool call (#13183). Project config layers are never read for it. A missing table, a missing key, or a file that does not parse leaves every check on. A switched-off check runs no code and writes no record. `tm doctor` warns for each key that is off and names any key no entry declares. A key is declared only on its entries in `guard_policy_entries.rs`.

| Key | Policy | Checks switched off |
|---|---|---|
| `secrets` | GP-007 `secret-file-read` | in a script the Bash command runs, only: a secret-file name in its body, a body the guard cannot read or parse, a script path computed at run time. Still on: credential print, nested read and env dump, launchd plist (inline and in a script body), a secret file the command itself names, and the Read-tool check |
| `secrets` | GP-056 `computed-command` | the whole check: a computed command word in an sh -c, bash -c or eval string. GP-007's credential-print and launchd-plist checks stay on |
