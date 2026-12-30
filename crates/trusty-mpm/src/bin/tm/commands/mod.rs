//! Command handler modules for the `tm` binary.
//!
//! Why: splitting each subcommand group into its own file keeps every handler
//! file well under the 500-line cap and makes the handler surface easy to
//! navigate.
//! What: re-exports handler modules — `auth`, `compress`, `daemon`,
//! `hook_rewrite`, `install`, `launch`, `managed`, `managed_route`, `meta`,
//! `misc`, `project`, `services`, `session`, `slack`, `supervisor`, `telegram`.
//! Three client-side `tm doctor` probes also live here rather than in the daemon's
//! `run_doctor`, because each needs state the responding daemon cannot report on
//! itself: `doctor_stale` (this binary's own `CARGO_PKG_VERSION`, #2332) and
//! `doctor_orphan` (whether launchd owns the process that answered, #4230), and
//! `doctor_daemon_row` (whether a daemon answered at all, #6336).
//! Test: each module has its own unit tests; integration coverage lives in
//! `tests.rs`.

// #6497: `tm session adopt-worktree` — the explicit ownership transfer for a
// tree whose owning session or agent is provably dead.
pub(crate) mod adopt_worktree;
pub(crate) mod agent;
// #9822: `tm architect <verb>`, daemon-less.
pub(crate) mod architect;
pub(crate) mod architect_up; // #11364
// #11773: `tm architect drift` rendering and the `up --strict` gate.
pub(crate) mod architect_drift;
// #11368: `tm architect restore`, the one-release undo of the launch deploy.
pub(crate) mod architect_restore;
// #10063: `tm architect dashboard <verb>`, in-process under the store lock.
pub(crate) mod architect_dashboard;
// #9167: the poller's wakes as trusty-events `message` events.
pub(crate) mod architect_messages;
// #9171: `tm architect sched`, the installed scheduler run through `require()`.
pub(crate) mod architect_sched;
pub(crate) mod auth;
// #6274: `tm` in a plain directory initializes a repository there instead of
// refusing; both the guided default and `tm launch` call it before detection.
pub(crate) mod auto_git_init;
pub(crate) mod banner;
pub(crate) mod commit_trailers;
pub(crate) mod compress;
// #10973: `tm compress -- <cmd>`, the run mode an isolation worktree accepts.
pub(crate) mod compress_chain;
pub(crate) mod compress_run;
pub(crate) mod daemon;
// #9034: three-state daemon pid identity, read from argv.
pub(crate) mod daemon_pid_identity;
// #9121: `tm daemon --sandbox` — refuse an unisolated env, skip pollers/secrets.
pub(crate) mod daemon_sandbox;
// #9695: an address whose connect fails in the kernel, on every host.
#[cfg(test)]
pub(crate) mod dead_addr;
// #9758: `tm dbatg` — the PM ledger writer, daemon first, in-process fallback.
pub(crate) mod dbatg;
// #6288: one-connection daemon-socket mocks for the transport tests.
pub(crate) mod delete;
// #10991: `tm session archive`.
pub(crate) mod session_archive;
// #10992: `tm session delete --project-dir`.
pub(crate) mod session_delete_dir;
#[cfg(test)]
pub(crate) mod socket_mock_tests;
// #6887: the bulk-read diversion hook and its cheap worker.
pub(crate) mod divert;
pub(crate) mod divert_check;
pub(crate) mod divert_worker;
// #8454: `tm hook --egress-guard`, the outbound-channel family deny.
pub(crate) mod egress_guard;
// #10447: the bound Architect's main-thread allow arm and its audit.
pub(crate) mod egress_guard_architect;
// #8454 S3: the Bash arm — a family host or program in a Bash command.
pub(crate) mod egress_guard_bash;
// #11273: Bash commands that only mention a family host as inert text.
pub(crate) mod egress_guard_bash_mention;
pub(crate) mod egress_guard_families;
// #11273: a PM or Architect main session's family read.
pub(crate) mod egress_guard_main_read;
// #11194: a main thread's Slack send to the owner's DM; #11273: the main-session role.
pub(crate) mod egress_guard_pm_dm;
pub(crate) mod egress_guard_slack_read;
// #8433 P0: the channel-taint arm of the egress guard.
pub(crate) mod egress_guard_taint;
// #14510: the shared tmux server's kill rule, held with pm-guard off.
pub(crate) mod egress_guard_tmux_kill;
// #14782: a PR merges only through `tm pr merge`, held with pm-guard off.
pub(crate) mod egress_guard_merge;
// #8454 VC: the egress guard's daemon verdict client.
pub(crate) mod egress_verdict_client;
// #4230: the client-side orphan-daemon check — the daemon's own `run_doctor`
// cannot detect that the process answering it is the unsupervised one.
// #6892: the machine-wide builder-slot row — holders, the cap, and a Warn
// for a lease only the TTL could have ended.
pub(crate) mod build_lease;
// #8692: the leased command's spawn, wait and compile-to-run flip.
pub(crate) mod build_lease_spawn;
// #9239: the read-only `status` and `--census` views of `tm build-lease`.
pub(crate) mod build_lease_status;
pub(crate) mod build_lease_target;
pub(crate) mod build_lease_where;
pub(crate) mod doctor_builder_cap;
// #8454 S2c: the read-only channel route policy rows.
// #10119: `tm channels routes list|add|remove`.
pub(crate) mod channels_routes;
pub(crate) mod doctor_channels;
// #9741: the egress guard's policy readiness row.
pub(crate) mod doctor_channels_egress;
// #8451: the slot pool's volume against its eviction threshold.
pub(crate) mod doctor_slot_pool;
// #10212: a bounded entry count of each shared target's and slot's debug/deps.
pub(crate) mod doctor_deps_budget;
pub(crate) mod doctor_session_target_dir;
// #8692: a raw cargo compiling in a shared CARGO_TARGET_DIR, outside the lease.
pub(crate) mod doctor_raw_cargo;
// #10212: `tm doctor --rotate-deps`, the operator rotation of an oversized `debug/`.
pub(crate) mod doctor_rotate_deps;
// #6336: the standalone `tm doctor` — the battery runs in-process and the
// daemon is one appended reachability row, never a precondition.
pub(crate) mod doctor_daemon_row;
// #6649: `--fix-agents`, the agent mirror of `--fix-skills`.
pub(crate) mod doctor_fix_agents;
// #8236: `--fix-launchd-secrets`, the credential strip without the other repairs.
pub(crate) mod doctor_fix_launchd_secrets;
// #10425: the `--fix` runner, its `--only` scope and fail-closed dry run.
pub(crate) mod doctor_fix_run;
pub(crate) mod doctor_fix_skills;
// #8371: the opt-in `--network` gcloud auth row.
pub(crate) mod doctor_gcloud;
pub(crate) mod doctor_local;
pub(crate) mod doctor_orphan;
// #4948: the `tm doctor --fix` driver — dry-run by default, `--yes` to write.
pub(crate) mod doctor_repair;
// #12500: the `hook-interpreter` row's bounded settings walk.
pub(crate) mod doctor_settings_walk;
pub(crate) mod doctor_stale;
// #9007: live records of unbound sessions waiting for the age-based stale.
pub(crate) mod doctor_unbound_delegations;
pub(crate) mod first_run;
// #8939: `tm env set|keys` — dotenv edits that print no value.
pub(crate) mod env_file;
// #8378 PR-C: `tm content install|update|status`.
pub(crate) mod content;
// #12739: `tm archive run`.
pub(crate) mod archive;
// #8939 fix round: `tm env`'s no-follow file access and its guard grant.
pub(crate) mod env_file_fs;
pub(crate) mod env_file_grant;
// #8436: `tm fleet init|status` — the Architect's setup.
pub(crate) mod fleet;
// #11001: `tm il config` — the IL schedule's verbs.
pub(crate) mod generate;
pub(crate) mod guided;
pub(crate) mod guided_autostart;
pub(crate) mod il;
// #11821 P6b: `tm paths show|set` — install.toml's owner-only writer.
pub(crate) mod paths;
// #9034: the autostart decision, with launchctl and the process table injected.
pub(crate) mod guided_autostart_plan;
pub(crate) mod guided_inplace;
pub(crate) mod guided_launch;
// #9034: down versus slow, and the picker/autostart sequence.
pub(crate) mod guided_liveness;
pub(crate) mod guided_outside_git;
pub(crate) mod guided_protected;
pub(crate) mod guided_resolver;
pub(crate) mod guided_resume;
// #9092: a supervisor session is never relaunched in place.
pub(crate) mod guided_supervisor_guard;
// #8454: the `tm hook` mode dispatch, out of `main.rs`.
pub(crate) mod hook_mode;
pub(crate) mod hook_notify;
// #10973: the `PreToolUse` Bash rewrite decision, and why it refused.
pub(crate) mod hook_bash_decision;
// #10973: the per-tool-result compression-opportunity observer.
pub(crate) mod hook_observer;
// #13110: the PostToolUse issue-injection banner for issue text read via Bash.
pub(crate) mod hook_issue_scan;
pub(crate) mod hook_issue_scan_match;
pub(crate) mod hook_payload;
pub(crate) mod il_auto_apply; // See G0b IL auto-apply
pub(crate) mod il_auto_apply_ilio; // See G0b IL auto-apply
// #8433 P0 (D09): SessionStart delivery and the hook-side taint re-apply.
pub(crate) mod hook_session_taint;
// #6556: the retry-plus-log delivery, and the disk park, of the SubagentStop POST.
pub(crate) mod hook_post;
// #11674: the SubagentStop ledger task round-trip check.
pub(crate) mod hook_rewrite;
// #11034: the subagent name a compressing rewrite hands to `tm compress`.
pub(crate) mod hook_rewrite_agent;
pub(crate) mod subagent_task_hook;
// D60: the one chained form the compression rewrite accepts, `cd <dir> && <cmd>`.
pub(crate) mod hook_rewrite_cd;
// #11658: the real-shell legs the rewrite tests run, zsh required under CI.
#[cfg(test)]
pub(crate) mod hook_rewrite_shells;
// #10973: chained commands judged per segment.
pub(crate) mod hook_chain_shape;
pub(crate) mod hook_rewrite_chain;
// #10973: the compression rewrite an isolation worktree's classifier accepts.
pub(crate) mod hook_rewrite_isolated;
// #7975: the stdin payload read that names its failure, so a guard can deny on it.
pub(crate) mod hook_stdin;
pub(crate) mod hooks;
pub(crate) mod install;
// See G0b auto-setup: install and register the browser and computer MCP servers.
pub(crate) mod auto_setup;
// #4605: the unmanaged-bundled-skill reporter and `--reconcile-skills` path,
// split out of `install` for the 500-SLOC production cap.
pub(crate) mod install_skills;
pub(crate) mod issue;
pub(crate) mod launch;
// #8406: `tm launch --detach` reports the session instead of attaching.
pub(crate) mod launch_handoff;
// #10101: the workspace tmux server a CLI launch starts its PM on.
pub(crate) mod launch_host;
mod launch_notices;
// #8545: launch/connect user-home writes, under a caller-named home.
pub(crate) mod launch_home;
// #8878: `tm launch --twin` arming.
pub(crate) mod launch_twin;
pub(crate) mod launchd_probe;
pub(crate) mod managed;
// #2919: merged-PR reclaim-pass rendering, split out of `managed` for the cap.
pub(crate) mod managed_merged_prs;
/// The `tm ls` table renderer, split out of `managed` for the SLOC cap.
pub(crate) mod managed_render;
pub(crate) mod managed_root;
pub(crate) mod managed_route;
pub(crate) mod managed_workspace;
// #10184: `tm skills source|sync`.
pub(crate) mod manager;
pub(crate) mod mcp;
pub(crate) mod memory;
pub(crate) mod skill_sources;
// #8782: the per-project prune-worktrees preview and its scope checks.
pub(crate) mod prune_preview;
// #7619: the streamed prune-worktrees reader.
pub(crate) mod prune_stream_client;
// #7685: `tm memory import-auto-memory`, in its own file beside the dispatcher.
pub(crate) mod memory_auto_import;
// #8352: `tm memory recall|remember|note` — the no-MCP palace verbs, in their
// own file so the dispatcher stays a translation layer and stays under cap.
pub(crate) mod memory_verbs;
// #11625: the MCP-only memory tools as `tm memory` verbs.
pub(crate) mod memory_tool_verbs;
pub(crate) mod meta;
pub(crate) mod misc;
// #6276: the one decision about a repository's origin remote — a local-only
// repository proceeds to a session in its own checkout instead of refusing.
pub(crate) mod origin_plan;
pub(crate) mod pane_identity;
pub(crate) mod picker_delete;
pub(crate) mod picker_delete_glob;
pub(crate) mod picker_launch_new;
// #9879: `tm prompt`, one headless PM run, and its child runner.
pub(crate) mod prompt;
pub(crate) mod prompt_run;
// #7688: the `tm prompt-feedback` read-back and the capture hook behind it.
pub(crate) mod prompt_feedback_cli;
pub(crate) mod prompt_feedback_hook;
// #8735: the one program-word resolver behind the pm-guard rules.
pub(crate) mod program_word;

pub(crate) mod pm_guard;
// #14108: the rules that bind every caller, run once per reading of a command.
pub(crate) mod pm_guard_absolute;
// #8939: the Architect's `tm env set|keys` exemption from the #7266 rule.
pub(crate) mod pm_guard_architect_envfile;
pub(crate) mod pm_guard_architect_reason;
// #8878 PR2a: the presence gate on Architect anchor writes, and its verbs.
// #11821 P6b: no hooked session runs `tm paths set`.
pub(crate) mod pm_guard_paths_set;
pub(crate) mod pm_guard_presence;
// #8878 PR2a: no hooked caller writes the presence key's Keychain item.
pub(crate) mod pm_guard_presence_key;
// #8878 PR2a: `tm presence local`.
pub(crate) mod pm_guard_bash;
pub(crate) mod pm_guard_budget;
pub(crate) mod presence;
// #8878 PR2b-1b: the daemon client and the device verbs.
pub(crate) mod presence_client;
pub(crate) mod presence_devices;
pub(crate) mod presence_request;
pub(crate) mod presence_wait;
// #6892: the machine-wide concurrent-builder denial. Fails CLOSED, unlike its
// #4480 sibling — see its module doc.
pub(crate) mod pm_guard_build_lease;
pub(crate) mod pm_guard_cost;
// #9011: the content roster pm-guard classifies dispatches against.
pub(crate) mod pm_guard_content;
pub(crate) mod pm_guard_deny_by_default;
// #8722: the denial record and audit POST every pm-guard deny makes.
pub(crate) mod pm_guard_daemon_live;
pub(crate) mod pm_guard_deny_log;
pub(crate) mod pm_guard_dispatch;
pub(crate) mod pm_guard_dispatch_deny;
// #8257: `tm repair delegation --list`.
pub(crate) mod repair_delegation_list;
// #7172: a worktree-pinned agent's `EnterWorktree` switch, refused rather than
// left to succeed and wedge the agent — see its module doc for why the pin it
// names belongs to the harness and cannot be moved from here.
// #8547: which `subagent_type` names are known, and the refusal for the rest.
pub(crate) mod pm_guard_dispatch_type;
pub(crate) mod pm_guard_enter_worktree;
// #11353: the Fable cap on the live dispatch path.
pub(crate) mod pm_guard_fable;
pub(crate) mod pm_guard_fanout;
// #12897: GP-057, the PM dispatch's `Task: <id>` line.
pub(crate) mod pm_guard_task_ref;
// #8878: the hard floor (D8) and the Architect exemption (D4 remainder, D5).
pub(crate) mod pm_guard_floor;
// #8625: no tool call reads a kuzu-memory store, the import venv or its temp export.
// #9794: the narrowed `trusty-memory import kuzu` exception to the D5b rule.
pub(crate) mod pm_guard_kuzu_exception;
pub(crate) mod pm_guard_kuzu_import;
pub(crate) mod pm_guard_kuzu_names;
pub(crate) mod pm_guard_kuzu_store;
// #8453: the PM delegation rules apply by session profile.
pub(crate) mod pm_guard_profile;
// #10641: what a failing guard still lets through.
pub(crate) mod pm_guard_recovery;
// #10600, #10641: the fail-closed entry point and the policy-tagged refusal.
pub(crate) mod pm_guard_refusal;
pub(crate) mod pm_guard_response;
// #8004: a resume of an agent whose isolated worktree is gone is refused.
pub(crate) mod pm_guard_resume_worktree;
pub(crate) mod pm_guard_routing;
// #7266: a line-range or partial READ of a secret-bearing file, refused for
// every caller — the sibling `pm_guard_bash::secret_file_copy` screens only a
// `cp`/`mv` of one, so nothing stopped `sed -n '38,46p' terraform.tfvars`.
pub(crate) mod pm_guard_secret_read;
// #9791: `file -f`/`-m` echoes each line of a secret-bearing file.
pub(crate) mod pm_guard_secret_file_list;
// #7414: the "which words of this text could be a path?" layer, split out of
// `pm_guard_secret_read` when the brace-literal fix pushed it over the cap.
pub(crate) mod pm_guard_secret_words;
// #10761: bracket expressions parsed and expanded for the secret-read rule.
pub(crate) mod pm_guard_secret_brackets;
// #10761: the linear-time bracket parser, split out to keep the file under cap.
pub(crate) mod pm_guard_secret_bracket_parse;
#[cfg(test)]
mod pm_guard_secret_brackets_tests;
// #10761: quoted sigils, and a `Grep` glob read by ripgrep's rules.
#[cfg(test)]
mod pm_guard_secret_quoting_tests;
// #12361: Python source read as Python, not as shell text.
pub(crate) mod pm_guard_python_text;
// #12361: the three named false refusals and the refusals that bound them.
#[cfg(test)]
mod pm_guard_named_refusals_12361_tests;
pub(crate) mod pm_guard_secret_rg_glob;
// #7557: the word-list / ref / text-payload position rules, split out of
// `pm_guard_secret_read` when the structure check pushed it over the cap.
pub(crate) mod pm_guard_secret_positions;
// #8523: a pm2 dump and a credential-carrying launchd plist hold a process env.
pub(crate) mod pm_guard_secret_env_files;
// #8756: the secret rules read every command substitution's body.
pub(crate) mod pm_guard_secret_nested;
// #8869: a key handed to a consumer that never prints it; a GET secret listing.
pub(crate) mod pm_guard_secret_consumers;
// #9001: a `for` loop whose words reach only `echo` and a gh search.
pub(crate) mod pm_guard_secret_search_loop;
// #13599: a search or glob that reaches a credential store through its directory.
pub(crate) mod pm_guard_secret_store_tree;
// #8093, #8110, #8520, #8660: same-class copies, tokeninfo URLs, refusal hints.
pub(crate) mod pm_guard_secret_handling;
// #10685: the inert operands of a command that only prints.
pub(crate) mod pm_guard_secret_printed_text;
// #8879: the credential rules over the body of a script a command runs.
pub(crate) mod pm_guard_secret_script;
pub(crate) mod pm_guard_secret_script_read;
pub(crate) mod pm_guard_secret_script_self;
pub(crate) mod pm_guard_secret_substitution_read;
// #8928 step 7: the Write/Edit protected-path check.
pub(crate) mod pm_guard_protected_hooks;
pub(crate) mod pm_guard_protected_paths;
// #8878: the trust-anchor write floor, which the bypass variables do not lift.
pub(crate) mod pm_guard_accounts;
pub(crate) mod pm_guard_trust_anchor;
pub(crate) mod pm_guard_trust_anchor_paths;
// The time and the work one tool call may take to judge, for every rule.
pub(crate) mod pm_guard_text_clock;
pub(crate) mod pm_guard_work_budget;
pub(crate) mod pm_guard_worktree_grant;
pub(crate) mod pm_guard_write_boundary;
// #6653: `tm pr` — the deterministic PR-open and merge-queue gates.
pub(crate) mod pr;
pub(crate) mod project;
pub(crate) mod projects;
pub(crate) mod prune;
pub(crate) mod push_guard;
// #9313: `tm sessions rebind` — re-bind a record to its live tmux pane.
pub(crate) mod rebind;
pub(crate) mod reconcile_worktrees;
// #10329: `tm sessions resume --all` — restore every stopped managed session.
pub(crate) mod resume_all;
// #4912: `tm register` positional resolution — URL first, alias optional, with
// the legacy alias-first order still accepted.
pub(crate) mod register_args;
pub(crate) mod reinstall;
pub(crate) mod rename;
pub(crate) mod repair;
// #7569: `tm repair savings-ledger` — quarantine the ledger rows #7514 let
// unit tests append to the operator's own savings ledger.
pub(crate) mod repair_savings_ledger;
// `tm rules check`: the signed-approval gate.
pub(crate) mod rules;
// #11033: `tm savings status`.
pub(crate) mod savings_status;
// #13629: `tm savings record`, the summarizer reader's writer.
pub(crate) mod savings_record;
// #5007: `tm repair session-store` — back up and truncate a corrupt
// `sessions.json` so a wedged store no longer needs a human editing JSON.
pub(crate) mod repair_session_store;
// #13833: `tm __run-finished`, typed after `tcode` in a managed pane.
pub(crate) mod run_finished;
pub(crate) mod run_target;
// #7521: `tm secrets` — a client of the trusty-secrets on-demand socket.
pub(crate) mod secrets;
pub(crate) mod serve_stdio;
pub(crate) mod services;
pub(crate) mod sessctl;
pub(crate) mod session;
// #8914: `--account` on the session-spawning verbs.
pub(crate) mod session_account;
// #7313: `tm session disk` — the shell view of the per-session disk
// attribution slice 1 added to the `disk_survey` tool.
pub(crate) mod session_disk;
pub(crate) mod session_ls_connector;
pub(crate) mod session_picker;
pub(crate) mod session_picker_filter;
pub(crate) mod session_picker_order;
pub(crate) mod session_picker_prune;
pub(crate) mod session_picker_rename;
pub(crate) mod session_picker_render;
pub(crate) mod session_picker_view;
// #10368: a session start registers its checkout as a project.
pub(crate) mod session_project;
pub(crate) mod session_tui;
// The `tm shell-init` wrapper emitter — print-only; it never writes an rc file.
pub(crate) mod shell_init;
// #6288 step 1: the commands that reach the daemon over its socket only.
pub(crate) mod slack;
pub(crate) mod sm_serve;
pub(crate) mod socket_dispatch;
pub(crate) mod spawn_disclaimed;
pub(crate) mod standalone;
// #10960: `tm hook --standing-rules`, the Architect's per-turn rules block.
pub(crate) mod standing_rules_hook;
// #10575: `tm hook --completion-evidence`, the warn-only Stop check.
pub(crate) mod completion_evidence_hook;
// #10574: the stale-copy guard for registered artifacts.
pub(crate) mod pm_guard_stale_copy;
// #11398: `tm hook --turn-task`, the PM's per-turn task stamp.
pub(crate) mod turn_task_hook;
// #12897: the per-turn ledger's hook writers and the `tm turns` reader.
pub(crate) mod turn_ledger_hook;
pub(crate) mod turns_cli;
// #12715: stale trusty-* MCP server record, prompt notice and doctor rows.
pub(crate) mod mcp_drift_hook;
// #9389: `tm hook --capture-prompt`.
pub(crate) mod prompt_capture_hook;
// #11431: `tm hook --pm-guard-shadow`, the minimal fact-based guard, log-only.
pub(crate) mod pm_guard_min;
// #8025: `tm status`'s daemon line, derived from the SAME `/health` probe
// `tm doctor` uses — see its module doc for why the two disagreed.
pub(crate) mod start_notice;
pub(crate) mod status_daemon;
pub(crate) mod statusline;
pub(crate) mod supervisor;
pub(crate) mod sync_assets;
pub(crate) mod telegram;
pub(crate) mod ticket;
pub(crate) mod tmux_attach;
pub(crate) mod tmux_attach_server; // #10101: Dc3
// #10754: S3 tm ls actions; De1 key map (Bob 11-06).
pub(crate) mod tui_session_hooks;
// #5843: the condition-poll wait primitive that replaces backgrounding.
pub(crate) mod wait;
// #8994: `tm worktrees` — the worktree ledger report.
pub(crate) mod watch;
// #11003: `tm whats-new` and the once-per-release doctor notice.
pub(crate) mod whats_new;
pub(crate) mod worktrees;
