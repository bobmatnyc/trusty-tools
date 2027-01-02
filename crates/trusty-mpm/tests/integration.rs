//! trusty-mpm's parallel integration target (#8345).
//!
//! Why: every file under `tests/` used to be its own test binary, and linking
//! ~60 of them against the full trusty-mpm dependency graph dominated this
//! crate's CI shard — removing every sleep in the suite saved under two minutes
//! of a 19-26 minute shard. One crate per concern links once.
//! What: each module below is one former test binary, unchanged apart from
//! reaching the shared helper as `crate::common`. libtest runs every test here
//! in parallel, so a module belongs here only if it leaves process-global state
//! alone: no `std::env::set_var`/`remove_var`, no `set_current_dir`. A module
//! that needs either goes in `tests/env_serial.rs`, which runs one test at a
//! time. `common::scratch_home` is the one sanctioned exception — it repoints
//! `$HOME` once per process, never back.
//! Test: `every_integration_target_arms_the_home_write_fence` fails if a file
//! under `tests/` is mounted by neither target, or if a module here mutates the
//! process environment. Run one former binary with a module filter:
//! `cargo test -p trusty-mpm --test integration tm_hook_pm_guard::`.

// #8545: `common` arms the home-write fence before `main`.
mod common;

// #12308 AC2: a binder killed between spawn and bind leaves no unbound Architect.
mod architect_binder_killed_12308;
// #10571 Phase 2: the Architect's clear chain on a fresh install.
mod architect_turn_active_chain_10571;
mod catalog_sync_idempotent;
// #11821 P3-f2: a broken install.toml fails the CLI's state writers closed.
mod broken_install_cli_writers_11821_p3f2;
// #14847: `tm install` / `tm fleet init` connect trusty-browser on opt-in only.
mod browser_mcp_opt_in_14847;
mod commit_stats_hook_budget;
mod config_mount;
// #10153: `dbatg` MCP writes are bound to the bridge's PM session.
mod dbatg_bridge_owner_10153;
// #8985: `disk_survey` through a built daemon's `/rpc`.
mod disk_survey_mcp_smoke;
#[cfg(feature = "daemon")]
mod e2e;
// #11001: generated doc regions (the IL schedule reference).
mod generated_docs;
// #14431: `tm fleet init` never runs `git init` in a bare repository.
mod fleet_init_damaged_bare_14431;
mod inproject_hygiene_test;
mod local_spawn;
mod manager_cli_client;
mod manager_inference;
mod manager_routes;
mod manager_routing;
// #13438: `tm memory get` — read one drawer by id.
mod memory_get_socket;
// #11625: the MCP-only memory tools as `tm memory` verbs.
mod memory_tool_verbs_socket;
mod memory_verbs_socket;
mod meta_demo_e2e;
mod no_content_single_error;
mod orphan_gc_sweep;
mod pid_registry_sweep;
mod project_registry_routes;
mod project_status_route;
// #10592: `tm project unadopt` edits the adoption ledger only.
mod project_unadopt_10592;
mod projects_json_concurrency;
mod proxy_routes;
mod push_guard_hook;
mod relocated_interactive_config_4181;
mod resume_unresumable_mapping;
// #6288 S3a: the built daemon serves its socket only and holds no TCP listener.
mod daemon_no_tcp_6288_s3;
// #10597: a daemon SIGTERM leaves managed sessions running (owner ruling D82).
mod daemon_sigterm_survival_10597;
// #9121: `tm daemon --sandbox` refuses secret-carrying envs, never printing values.
mod sandbox_daemon_9121;
// #13351: a sandboxed `tm` stays inside the sandbox whatever env it inherits.
mod sandbox_home_13351;
// #9557: a sandbox daemon reaches only its own tmux server.
mod sandbox_tmux_9557;
// `tm rules check`: a changed rule needs a signed approval.
mod rule_gate_check;
// The same command in a project that needs an exact approval of each change.
mod rule_gate_exact;
mod services_integration;
mod session_control_api;
// #14185: `tm` prints why a started session's search index is not refreshed.
mod session_index_warning_14185;
mod session_lifecycle;
mod session_manager_slots;
mod sm_e2e_smoke;
mod spawned_tm_home_isolation;
mod tm_build_lease;
mod tm_cli_socket;
// #6288 client cutover: moved commands reach the socket only, failing closed.
mod tm_client_socket_cutover_6288;
// #12226: `tm stop` under a sandbox env stops only its pinned socket's daemon.
mod tm_stop_scope_12226;
// #10569: `tm register` never feeds its repo argument to `--url`.
mod tm_compress_pipe;
// #10425: `tm doctor --fix --dry-run` / `--only`, `tm validate --repair --dry-run`.
mod tm_doctor_fix_dry_run;
mod tm_doctor_network;
mod tm_doctor_standalone;
// #11003: `tm whats-new` and the once-per-release doctor notice.
mod tm_register_url_id_10569;
mod tm_whats_new;
// #9822: `tm architect <verb>` against the Python goldens, fake tmux.
mod tm_architect_verbs;
// #11773: `tm architect drift` and `up --strict` exit codes.
mod tm_architect_drift_11773;
// #8436: `tm fleet init|status` through the binary.
mod tm_fleet;
// #14511: the Architect comes back after its tmux server is lost.
mod tm_fleet_architect_restart_14511;
mod tm_guided_default_explicit_url;
mod tm_hook_delegation_payload;
// #11821 P6b: `tm paths set` refuses a Claude Code session; `show` on a broken file.
mod tm_paths_11821;
// #10735: the claude.ai connectors pass the egress guard; the rest stays.
mod connectors_allowed_10735;
// #8454 S2: the trust anchors through the egress hook, pm-guard off.
mod tm_hook_egress_anchor_8454;
// #8454: `tm hook --egress-guard`, the outbound-channel family deny.
mod tm_hook_egress_guard_8454;
// #10387: the per-project read-only Slack allowlist through the binary.
mod tm_hook_egress_slack_read_10387;
// #11194: a PM main thread's Slack send to the owner's DM, and nothing else.
mod tm_hook_egress_pm_dm_11194;
// #9923: the egress guard taints a hook-less id under a live mark.
mod tm_hook_egress_lazy_taint_9923;
mod tm_hook_idle_parking;
// #13110: the PostToolUse issue-injection banner owns stdout alone.
mod tm_hook_issue_scan;
// #9167: relays through `tm hook` reach the bus as `message` events.
mod tm_hook_message_events_9167;
mod tm_hook_notification_8392;
// #8531: `tm hook` SessionStart over the socket, HTTP only on Unreachable.
mod tm_hook_pm_guard;
mod tm_hook_pm_guard_absolute_write_7228;
mod tm_hook_pm_guard_architect_envfile_8939;
mod tm_hook_pm_guard_architect_pane_8902;
mod tm_hook_pm_guard_binary_operands_10672;
mod tm_hook_pm_guard_build_lease;
// #10574: the stale-copy guard, fixture F2.
mod tm_hook_pm_guard_credential_print;
// #13599: an agent's read of `credentials.toml` on every tool path.
mod tm_hook_pm_guard_credential_store_13599;
mod tm_hook_pm_guard_deny_capture;
mod tm_hook_pm_guard_false_positives;
mod tm_hook_pm_guard_stale_copy_10574;
// #11353: GP-051 on the live `Agent` dispatch path.
mod tm_hook_pm_guard_fable_11353;
// #12897: GP-057, the PM dispatch's `Task:` line, in both modes.
mod tm_hook_pm_guard_task_ref_12897;
// #12897 AC3: the task-id warning on the egress guard while pm-guard is off.
mod tm_hook_egress_task_ref_12897;
// #10033: `tm fleet relaunch` denied for every hooked session, under each bypass.
mod tm_hook_pm_guard_fleet_relaunch_10033;
mod tm_hook_pm_guard_head_switch;
mod tm_hook_pm_guard_heredoc_continuation_9180;
mod tm_hook_pm_guard_heredoc_delimiter_9150;
// #10641: golden allow/deny table per role; every deny names its policy id.
mod tm_hook_pm_guard_policy_10641;
// #8625: the kuzu-store deny under each bypass and for the Architect.
mod tm_hook_pm_guard_kuzu_store_8625;
// #12224: a live session's project root is never removed, by any caller.
mod tm_hook_pm_guard_live_root_12224;
// #9720: a `<<`-dense command is judged inside the hook timeout.
mod tm_hook_pm_guard_architect_8453;
mod tm_hook_pm_guard_heredoc_density_9720;
// #14108: one verdict for every spelling of a command, and a local corpus count.
mod tm_hook_command_forms_14108;
mod tm_hook_corpus_counts_14108;
// #13775: the payload of a Trusty Code micro-mode command through the real hook.
mod tm_hook_pm_guard_micro_13775;
mod tm_hook_pm_guard_operator_checkouts;
mod tm_hook_pm_guard_pem_consumers;
// #8928 step 7: the Write/Edit protected-path check.
mod tm_hook_pm_guard_protected_paths_8928;
mod tm_hook_pm_guard_refusing_daemon_9526;
// #13183: `[pm_guard.rules] secrets = false` through the real hook.
mod tm_hook_pm_guard_rule_keys_13183;
mod tm_hook_pm_guard_secret_batch;
// #9791: `file -f`/`-m` on a secret file under each bypass and for the Architect.
mod tm_hook_pm_guard_secret_file_list_9791;
// #10599: the fleet-init Architect's seeded scripts through the real hook.
mod tm_hook_pm_guard_seed_scripts_10599;
// #13814: a wildcard delete under a shared temp root is refused.
mod tm_hook_pm_guard_shared_temp_13814;
mod tm_hook_pm_guard_stdin_7975;
// #10665: a whole-server tmux kill needs an explicit scratch `-S` socket.
mod tm_hook_pm_guard_tmux_kill_server_10665;
mod tm_hook_pm_guard_tmux_target_9001;
mod tm_hook_pm_guard_trust_anchor_8878;
// #14510: a shared tmux server kill, typed and in a script, guard on and off.
mod tm_hook_pm_guard_unquoted_heredoc_expansion;
mod tm_hook_tmux_kill_server_14510;
// #13758: a PM or agent session's unreadable payload runs, logged.
mod tm_hook_pm_guard_unreadable_allow_13758;
mod tm_hook_work_budget;
// #10973: a compression-opportunity row per tool result.
mod tm_hook_opportunity_10973;
mod tm_hook_pretooluse_rewrite;
mod tm_savings_breakdown_10973;
// #11038: the `savings_trend` tool equals `tm savings status`.
mod tm_savings_trend_11038;
// #10973: the savings sign of the status line links to the savings view.
mod tm_statusline_savings_link_10973;
// #7684: the project-rules carrier under each bypass and with pm-guard off.
mod tm_hook_rules_carrier_7684;
// #11536: the divert worker's narrower variable keeps the rules carrier.
mod tm_hook_divert_worker_11536;
mod tm_hook_session_end_8980;
mod tm_hook_session_start_8531;
// #8433 P0 (D09): a tainted session's new id reads tainted at SessionStart.
mod tm_hook_session_start_taint_8433;
// #10960: the Architect's standing-rules block, per turn and at resume.
mod tm_hook_standing_rules_10960;
// #11398: the PM's per-turn `Task: <id>@<MMDD>` stamp from datg.
mod tm_hook_turn_task_11398;
// #12897: per-turn rows written by the hooks, read back by `tm turns`.
mod tm_turn_ledger_12897;
// #12715: a trusty-* MCP server older than its installed binary gets a notice.
mod tm_hook_mcp_drift_12715;
// #9389: the human-prompt capture exits 0 with the daemon down.
mod tm_hook_capture_prompt_9389;
// #10575: the warn-only completion-evidence Stop check.
mod tm_hook_completion_evidence_10575;
// #11431: the shadow minimal pm-guard never blocks.
mod tm_hook_pm_guard_shadow_11431;
mod tm_ls_state_colors;
// #13629: `tm savings record read` priced from the session's own model.
mod tm_savings_record_price_13629;
// #9621: `tm secrets exec` on a fake socket, and live on a real server.
mod tm_secrets_exec;
mod tm_secrets_exec_live;
// #9072: `tm secrets resolve` against a real server.
mod tm_secrets_resolve;
mod tm_session_disk_cli;
mod tm_sessions_alias_notice;
mod tm_sessions_instructions_diagnostics;
// #8994: `tm worktrees --json` on a scratch HOME.
mod tm_worktrees_cli;
mod trusty_mpm_alias;
mod workspace_serial_test_features;
