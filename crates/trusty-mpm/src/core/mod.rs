//! # trusty-mpm-core
//!
//! Why: Shared types used by every trusty-mpm crate (daemon, CLI, TUI, Telegram).
//! Centralizing them prevents protocol drift between the daemon and its clients.
//!
//! What: Defines the artifact model (agents, skills, hooks), session state types,
//! and the IPC protocol envelope exchanged over the daemon's local socket / HTTP API.
//!
//! Test: `cargo test -p trusty-mpm-core` exercises serde round-trips and the
//! claude-mpm frontmatter parser against fixture files.

pub mod agent;
pub mod agent_builder;
pub mod agent_cost;
pub mod agent_deployer;
// #7727: every deploy shape resolves `{{TM_SKILLS}}` to files that exist.
pub mod agent_manifest;
pub mod agent_metadata;
pub mod agent_reset;
pub mod agent_reset_workspace;
pub mod agent_skill_codeploy;
#[cfg(test)]
mod skill_root_deploy_tests;
// #4840: bundled agent assets reached `$CLAUDE_CONFIG_DIR/agents/` only via a
// manual `tm install`; this module makes the refresh+deploy automatic.
pub mod agent_source;
// #6495: the classic-renderer default every managed launch carries. Claude
// Code's fullscreen renderer captures the mouse wheel, costing the pane both
// native and tmux scrollback.
pub mod alt_screen;
// #7673: memory files ABOVE the project root — the scan, the launch WARN, and
// the two `tm doctor --fix` repairs (rename a seed aside, exclude a real one).
pub mod ancestor_claude_md;
pub mod ancestor_claude_md_repair;
pub mod artifact;
// #6807: the attribution footer is one constant, shared by the settings seed
// and the `tm pr open` body validator.
pub mod attribution;
pub mod auto_resume;
// #5069: the base checkout behind a worktree owns the embedding lane that a
// worktree index deliberately skips; this module is what creates it.
pub mod base_facet_index;
// #12739: `tm archive run` — closed transcripts and prompt logs to S3, text
// only, redacted, with a ledger of confirmed uploads.
pub mod archive;
pub mod binary_provenance;
// #7965: the one kill-on-timeout subprocess runner every background sweep uses,
// so a wedged `git`/`gh` child can never pin a blocking-pool thread for the life
// of the daemon.
// #7956: `pub` rather than `pub(crate)` — the `tm` binary is its own
// compilation unit, and `tm wait --for check` needs the same one runner so a
// wedged `gh` cannot carry an invocation past its slice into a SIGKILL.
pub mod bounded_proc;
pub mod budget;
// #6868: the machine-level `build:` section — the shared cargo target
// directory, the job count, and the sccache posture the `rust_build_env` doctor
// row reports and its `--fix` arm seeds.
pub mod build_env;
pub mod build_env_repair;
// #8261 increment two: the build-command lease — a machine-wide flock slot per
// heavy build, admitted against memory pressure, load and the process census.
pub mod build_lease;
// #8297 (absorbed into #8261): what is actually compiling on this host — the
// process-table census that counts builds holding no lease.
pub mod build_probe;
// #7822: the build fingerprint `tm doctor` compares when two semvers agree —
// a same-version daemon started before the installed binary was written is
// still stale, and semver alone cannot say so.
pub mod build_identity;
pub mod bundle;
// Epic #4183: the DEFAULT (bundled-fallback) PM prompt, re-sourced through
// `instruction_package`. Byte-identical to the legacy assembly it replaces; the
// override configurations stay on that legacy path by design.
pub mod bundled_pm_package;
// #6649: one asset name claimed by two entries inside ONE tier — the collision
// every tier-vs-tier probe is structurally unable to see.
pub mod asset_duplicates;
// #8992: orphan agent files in the shared canonical deploy dir —
// reported by `tm doctor`, removed only by `tm doctor --fix-agents`.
pub mod agent_orphans;
// #4442/#4448: the ONE bundled-agent name roster, shared by `tm doctor`'s
// asset_tier probe (which reports) and the quarantine (which moves).
pub mod bundled_roster;
// DOC-28 cutover bridge: incremental catch-up runtime — CUTOVER BRIDGE — remove post-migration (#1762)
pub mod catchup;
// #8433 P0: the channel taint contract the daemon and the egress hook share.
pub mod channels_taint;
// #9873: the delivery trace of inbound answers, in the taint directory.
pub mod channels_delivery;
// #9741: the egress guard's policy readiness gate, and its tests (B9 here).
pub mod channels_readiness;
#[cfg(test)]
mod channels_readiness_tests;
pub mod circuit;
pub mod claude_config;
// Issue #4467: the shared set of Claude Code process-local session markers every
// managed spawn must scrub. An inherited `CLAUDE_CODE_CHILD_SESSION` makes
// Claude Code disable transcript saving, costing the session native
// `--resume`/`--continue`/`/rewind` recovery.
pub mod claude_env_scrub;
// #7673: the three-outcome downward scan for child git repositories — found,
// clear, or could not finish — behind the workspace-parent seed refusal.
pub mod child_repo_scan;
// Epic #4183 / #4286: the READER for `CLAUDE.md` named-section instruction
// overrides. Ships before the floor text that advertises the mechanism —
// advertising an override no code reads is issue #381 verbatim.
// #7673: Claude Code's `claudeMdExcludes` key — read across layers, extended by
// `tm doctor --fix`.
pub mod claude_md_excludes;
pub mod claude_md_sections;
// #7673: is a CLAUDE.md tm's own seed template, and may tm seed one here? The
// root-cause guard for the $HOME seed-template incident.
pub mod claude_md_seed;
// #7673 round 3: the git-init-offer half of the seed-site guard, split out so
// `claude_md_seed.rs` stays a focused shape/site pair under the SLOC cap.
pub mod claude_md_seed_git;
// Issue #4754: the WRITER counterpart to `claude_md_sections` — the single
// owner of `CLAUDE.md` section-override edits. Idempotent by construction, and
// it borrows the reader's grammar rather than spelling a second one.
pub mod claude_md_writer;
// Issue #4072: one process-wide lock every `~/.claude.json` read-modify-write
// seeder holds, so concurrent daemon provisioning cannot lose a trust entry.
pub mod claude_json_guard;
// DOC-28 cutover bridge: cross-format session discovery — CUTOVER BRIDGE — remove post-migration (#1762)
pub mod claude_mpm_registry;
pub mod claude_mpm_session;
// #12077: the opt-in Claude Code sandbox, carried inline on argv.
pub mod claude_sandbox;

// #6892: the machine-wide builder-slot cap — the `[builders]` config section,
// the memory-tier default table, and the one host-root resolution site.
pub mod builders;

// #8261: the pool of persistent per-slot `CARGO_TARGET_DIR` directories a
// leased builder compiles into, so concurrent builds stop serialising on one
// shared cargo build-directory lock.
pub mod builder_slot_pool;

// #7123: the component labels an issue audit ACCEPTS — the seed table plus the
// repository's own crate labels. Distinct from `policy_labels`, which answers
// which labels the harness CREATES.
pub mod commit_trailers;
pub mod component_labels;
pub mod compress;
pub mod config;
/// Unrecognised-key reporting for the host-level config files (#5207).
pub mod config_keys;
pub mod connect;
// #9011: the agent roster and harness docs resolve from content here.
pub mod content_source;
// #8394: a session's latest context-window and plan figures, from the statusline.
pub mod context_usage;
// #9012: skills, instructions, output styles and SM instructions from content.
pub mod daemon_identity;
// #9758: the `mpm.dbatg.*` bodies the daemon, the MCP tool and `tm dbatg` share.
pub mod dbatg;
// #10063: the `mpm.architect.dashboard.*` host facts and verb routing.
pub mod architect_dashboard;
// #10944: the Architect directory and the dashboard store root the daemon resolves.
pub mod architect_store;
// #12266: the installed trusty-architect-sched path, version and command.
pub mod architect_bin;
pub mod delegation_authority;
// #11001: the IL schedule preset and its one writer, `tm il config`.
pub mod deploy_validate;
pub mod deterministic_overseer;
pub mod discovery;
/// The `disk.max_usage_pct` gate every worktree-creation path consults (#7497).
pub mod disk_usage_guard;
/// Working-tree isolation policy for native Agent-tool dispatches (#4480).
pub mod dispatch_isolation;
pub mod doctor;
// #11885: a time bound for a doctor phase, with a timeout row. A plain comment:
// an outer doc here would resolve the module's own intra-doc links in this scope.
pub mod doctor_bounded;
pub mod doctor_repair;
pub mod il_schedule;
// #8454 VC: the egress verdict contract between the daemon and the hook.
pub mod egress_verdict;
#[cfg(test)]
mod egress_verdict_tests;
pub mod framework_content;
// #7678: `tm doctor --fix`'s session-scope arm — re-applies the plugin and MCP
// scope writes to a live project through the launch path's own writers.
pub mod doctor_repair_scope;
pub mod error;
pub mod exit_codes;
pub mod external_session;
// #11038: an append-only file folded once, then only its new bytes.
pub mod folded_file;
pub mod frontmatter;
pub mod gh_account;
// #9776: per-account gh config dir bootstrap, moved out of `daemon` so
// `gh_session_account` compiles without it.
pub(crate) mod account_config_dir;
// #8510: the gh config dirs an account-only pin may ask for a candidate token.
pub(crate) mod gh_account_dir;
// #8510: proves a candidate token is the pinned account's with `GET /user`.
pub(crate) mod gh_account_proof;
// #5850: the ProjectRegistry half of `gh_account`, read synchronously for a
// daemon-side checkout. `pub(crate)` throughout — nothing outside this crate
// resolves a pin from a bare directory.
pub(crate) mod gh_account_registry;
pub mod gh_identity;
// #9091: asks gh about a login in the daemon's env and in tm's account dirs.
pub(crate) mod gh_login_probe;
// #12964: the one copy of the stub `gh` the hang tests run as a real child.
#[cfg(all(test, unix))]
pub(crate) mod gh_stub_tests;
// #10037: a proven gh token goes to gh's keyring entry, never `hosts.yml`.
pub(crate) mod gh_keyring_token;
// #9750: the launch-time keyring login check for a pinned project (D6e).
pub mod gh_login_verify;
// #9091: `[accounts]` org → gh account map and the one account resolver.
pub mod gh_org_accounts;
// #8914: `--account` sessions run gh and HTTPS git as the account named.
pub mod gh_session_account;
// #11673: the gh shim's rate-limit refusal, shared by `tm wait` and the PR watch.
pub mod gh_rate_limit;
// #9750: the per-call gh credential shim a pinned session runs (D6e).
pub mod gh_session_shim;
// #13083: the gh shim's per-login GraphQL cooldown stamp and call log.
pub mod gh_shim_cooldown;
// #13083: how the gh shim ends an unbuffered (tty, watch) gh call.
pub(crate) mod gh_shim_direct;
// #9750: tm's own gh children run the real gh, not a pinned session's shim.
pub mod gh_shim_path;
// #12107: the daemon re-renders every existing gh shim to the current template.
pub mod gh_shim_refresh;
// #10487: a session's github.token_env binding runs through the gh shim.
pub mod gh_token_env_shim;
// #7059: the in-process stand-in for the scoped `gh` subprocesses — a test
// seam, compiled out of every `--release` build (see the module docs).
#[cfg(any(test, debug_assertions))]
pub mod gh_scoped_stub;
pub mod git_identity;
// #8511: keep the harness's own files out of every registered project's `git status`.
pub(crate) mod harness_exclude;
pub mod harness_root;
// #9879: the mark a `tm prompt` run's hooks carry.
pub mod headless_prompt;
pub mod home_trust_seed;
// #8545: a test binary's fence around the operator's home config paths.
pub mod home_write_fence;
pub mod hook;
// #10263: bare-script hook commands — detect, and add the interpreter.
pub mod hook_interpreter;
pub mod hook_interpreter_doctor;
pub mod host_state_gate;
pub mod idle_nudge;
pub mod idle_parking;
// #8407: classifies a pane's input box as empty, suggestion, or typed.
pub mod input_box;
// Issue #7616: the compose-time fold — the one transformation between the
// authored section corpus and the bytes delivered to the PM.
pub mod instruction_fold;
pub mod instruction_overrides;
// Issue #4184 / epic #4183: the sectioned-JSON instruction package schema. Types
// + validation only; `bundled_pm_package` is its first composing call site.
pub mod instruction_package;
pub mod instruction_pipeline;
// Issue #8533: the one enumeration of the prompt content no project override
// can remove.
pub mod instruction_safety_core;
// Epic #4183: committed snapshots of the fully composed PM prompt. The
// delivered-prompt diff a content change produces is the review artifact.
pub mod ipc;
// #7097: `tm issue audit` — the mechanical read-back of the #7067 ticketing
// standard. `issue_audit` is the pure evaluation, `issue_audit_gh` the `gh`
// reads that feed it; both live here rather than in `bin/tm` because the
// `issue_audit_recent` doctor check runs from the library.
pub mod issue_audit;
pub mod issue_audit_gh;
// Issue-injection scan: deterministic prompt-injection scan of issue text read by `tm issue`.
pub mod issue_scan;
// #8988: per-owner launch config — owner discovery, schema, extends, last-good.
// #10102: the sandbox-aware launch home, shared by `tm` and the daemon.
pub mod launch_home;
pub mod launch_policy;
pub mod llm_overseer;
// ADR-0055 / #6000: the local-path `repo_url` rule and its typed refusal,
// shared by every `session_new` entry point.
pub mod local_repo_url;
pub mod managed_config;
pub mod manifest;
pub mod mcp_config;
// #10041: credential values in a `tm mcp add -e` pair go to the store, not the file.
pub mod mcp_credential_env;
pub mod mcp_provenance;
// #4181: per-project MCP pins now travel as spawn environment variables, not as
// arguments injected into a workspace `.mcp.json` (ADR-0042).
pub mod mcp_session_env;
pub mod mcp_test;
// #12715: a session's trusty-* MCP server older than the installed binary.
pub mod mcp_version_drift;
pub mod mcp_version_drift_probe;
pub mod mcp_version_drift_render;
pub mod memory;
pub mod memory_import;
// #7685: `tm memory import-auto-memory` — the migration that makes zeroing
// Claude Code's `MEMORY.md` safe.
pub mod auto_memory_import;
// #7685: whether trusty-memory answers — read by `tm doctor`'s `auto_memory`
// row only; #8436 retired the launch-time fallback that also consulted it.
pub mod memory_reachable;
// #8352: `tm memory recall|remember|note` — palace access over the daemon
// socket, so a dead MCP connection does not cut the session off from memory.
pub mod memory_verbs;
// #11625: the MCP-only memory tools as `tm memory` verbs, over the same socket.
pub mod memory_tool_verbs;
// #9340: `tm memory forget` — the forget-specific half of `memory_verbs`.
pub mod memory_forget;
// #13438: `tm memory get` — the read-by-id half of `memory_verbs`.
pub mod memory_get;
// #9544: `tm memory rename` — trusty-memory's `palace_rename` over the socket.
pub mod memory_rename;
// #9538: the protocol-checked door to the memory socket.
pub mod memory_checked;
// #10648: a verb's first call survives a cold palace open in the daemon.
pub mod memory_first_call;
#[cfg(test)]
mod memory_first_call_tests;
#[cfg(test)]
mod memory_protocol_gate_tests;
pub mod model_inject;
pub mod names;
pub mod oauth_token;
#[cfg(test)]
#[path = "pm_prompt_golden_tests.rs"]
mod pm_prompt_golden_tests;
// DOC-28 cutover bridge: unified session finder — CUTOVER BRIDGE — remove post-migration (#1762)
pub mod native_session_finder;
pub mod old_layout;
pub mod output_style;
pub mod output_style_deployer;
pub mod output_style_tiers;
pub mod overseer;
pub mod overseer_config;
// #4058: single canonical source for the crate's own `[[bin]]` names, so
// discovery/hooks/statusline/daemon-PID lists can't drift out of sync again.
pub mod own_binary_names;
// #10136: whether a pane's harness holds its tty foreground — the pane write gate.
pub mod pane_foreground;
#[cfg(test)]
pub(crate) mod pane_foreground_tests;
pub mod paths;
// #11821 P3: the config dir every framework path nests under.
pub mod config_base;
// #10753: tmux-ancestry evidence that a pid file's session still exists.
pub mod pid_host;
pub mod pid_registry;
// #8992: the built-in tools a tm-launched PM does not load.
pub mod pm_tool_trim;
// The labels trusty-mpm applies by policy, shared by session launch and
// `tm issue seed-labels` (#6914). Doc lives in the module's own `//!` header —
// an outer `///` here would resolve its intra-doc links in THIS scope and break
// them (`check_rustdoc_links.sh`).
pub mod policy_labels;
// #7275: deterministic post-merge cleanup — the executor behind
// `tm pr cleanup <n>`, shared by `tm pr merge`'s final step and the
// supervisor's periodic merged-PR sweep.
pub mod pr_cleanup;
// #11673: protection and ruleset required checks, shared with the PR watch.
pub mod pr_required;
// #8638, #11673: the rollup entry and latest-run rule, shared with the daemon.
pub mod pr_rollup;
// #11673: the tracked-PR table and the head-aware CI transition rule.
pub mod pr_watch;
pub mod process;
pub mod project;
/// `[accounts]` in `.trusty-mpm.toml` and the ops-prompt block it renders (#11390).
pub mod project_accounts;
#[cfg(test)]
mod project_accounts_tests;
pub mod project_aliases;
// #7684: the project CLAUDE.md rules appended to every `Agent` dispatch.
/// The committed, project-level `.trusty-mpm.toml` config surface (#5207).
pub mod project_config;
pub mod project_discovery;
pub mod project_rules;
#[cfg(test)]
mod project_rules_tests;
// #7892: `.mcp.json` follows Claude Code's own approval flow, so tm reports
// that state rather than deciding it.
pub mod project_mcp_approval;
// #11795: `tm mcp add --project` writes the local `enabledMcpjsonServers`
// approval an unattended session needs.
pub mod project_mcp_local_approval;
// #4880: the project skill tier redeploys on project-manifest change.
pub mod project_skill_tier;
// #6649: `tm doctor --fix-agents` sweeps bundled AGENT copies stranded at the
// project tier — the ledger-proven mirror of `project_tier_strays`.
pub mod project_tier_agent_strays;
// #6586: `tm doctor --fix-skills` sweeps bundled copies stranded at the project
// tier by a pre-#6602 deploy.
pub mod project_tier_strays;
pub mod project_trust;
// #7688: the captured `## Prompt feedback` ledger — extract, append, read back.
pub mod prompt_feedback;
// #7688: the `prompt-self-improvement` flag and the two addenda it injects.
pub mod prompt_self_improvement;
pub mod protected_dirs;
pub mod provisioning_stage;
pub mod push_guard;
// #7171: idempotently disables git's own background maintenance/gc on a
// managed checkout, so an OPERATOR running git directly inside one of its
// worktrees (outside anything that routes through `trusty_common::git`)
// still gets the quieted repo.
pub mod git_maintenance;
// `tm reinstall`: the two-hop asset redeploy across every deploy destination,
// and the install-provenance route its `--binary` flag takes.
pub mod binary_reinstall;
// #4462: whether a `--path` install source is behind `origin/main` — the one
// global `tm` binary regresses every session at once when it is.
pub mod install_freshness;
// #7748: whether the local `origin/<base>` a three-dot diff is taken against is
// the remote's tip — the pre-push credential scan's base, fail-closed.
pub mod base_ref_freshness;
pub mod reinstall;
// #8934: the one "has an origin remote / local-only" predicate and the no-gh pin.
pub mod remote_mode;
// #9776: `origin` remote read and repos-root paths, moved out of `daemon`'s
// `inproject` so `remote_mode` and `project::resolver` compile without it.
pub mod git_origin;
pub mod git_version;
pub mod repo_paths;
// #9124: the one helper that strips `user:token@` from a URL before it reaches
// a log line or an error message.
pub mod remote_url_redact;
// `tm rules check`: refuses a rule change without a signed approval.
pub mod rule_gate;
// #6958: the per-session token-savings ledger every producer appends to, and
// the instruction/language-compression producer that writes the first row.
pub mod savings;
// The `tm compress` tool-output producer, the ledger's third row source — what
// makes the 💸 segment include bash and gate output, not just prompts and reads.
pub mod savings_compress;
// #11560: whether a `tm compress` run saved anything, for the opportunity row.
pub mod savings_compress_outcome;
// #6959: the bulk-read diversion producer, the ledger's second row source.
pub mod savings_divert;
pub mod savings_instructions;
// #10973: the per-tool-call compression opportunity ledger rows.
pub mod savings_opportunity;
// #10973: why an opportunity row was not compressed, and the per-reason fold.
pub mod savings_opportunity_reason;
// #7569: the one-shot repair that quarantines the ledger rows #7514's resolver
// bug let unit tests write into the operator's own ledger.
pub mod savings_repair;
// #11033: read side for `tm savings status` and the doctor rows/day check.
pub mod savings_status;
// #10973: window totals and the Bash-rewrite state for the doctor rows.
pub mod savings_status_window;
// #11038: the per-day savings aggregate behind the trend views.
pub mod savings_trend;
// #13629: Trusty Summarizer read/build rows and their signed net fold.
pub mod savings_summarizer;
// #7245: the side files that carry an instruction-compression row from the
// compiling process to the hook that learns the session id, and that keep the
// "nothing folded" decline to one warning per project.
pub mod savings_sidecar;
pub mod scaffold_gitignore;
// #8928 step 3: the sccache unix-socket server for sandboxed builds.
pub mod sccache_socket;
// #8928 step 4: a workspace's private tmux server.
pub mod session;
pub mod session_assets;
pub mod session_launch;
pub mod tmux_server;
// #7422: default-deny MCP scoping — a session loads the trusty-* builtins, the
// project's own `.mcp.json`, and only the shared servers the project opts into.
pub mod session_mcp_scope;
// #6972: which model the parent session runs, remembered by the statusline hook
// so the divert producer prices its rows at the parent's real rate.
pub mod session_model;
// #8453: the PM or supervisor instruction profile a session runs.
pub mod session_profile;
// #7282: a pause snapshot reaches `origin/main` through its own branch and PR,
// never as a commit on whatever branch the main checkout happens to be on.
pub mod session_pause_pr;
// #7830 / ADR-0062: session history is an orphan, append-only commit chain in
// `refs/tm/sessions/<user>/<key>` — never a commit on a code branch.
pub mod session_ref_publish;
// See #10614: no session ref reaches a public or unconfirmed origin.
pub mod session_ref_privacy;
// #9160: the pinned gh identity session-ref git network calls run as.
pub(crate) mod session_ref_identity;
// #7422: the plugin half of the same default-deny decision — written into the
// project's `.claude/settings.json`, because Claude Code has no plugin flag.
pub mod session_plugin_scope;
// #7678: what a project's `.claude/settings.json` still owes that plugin write —
// the one comparison the doctor check, the preview and the writer all read.
pub mod session_scope_drift;
// #7617: which Claude session ids share a managed session, so a restart does not
// read as a savings disappearance.
pub mod session_links;
pub mod session_record;
pub mod session_store;
// #7762: the one cross-process critical section and `.bak`-free atomic publish
// every `settings.json` writer in this crate goes through.
pub(crate) mod settings_lock;
// #12077: removes a settings member and keeps every other byte of the file.
pub(crate) mod settings_text_edit;
pub mod skill_deploy_tiers;
pub mod skill_deployer;
pub mod skill_drift;
pub mod skill_install_tiers;
pub mod skill_manifest;
// #7751: the stack-to-skill-family table behind the project-tier skillOverrides.
pub mod skill_overrides;
pub mod skill_reconcile;
pub mod skill_repair;
pub mod skill_retire;
pub mod skill_source;
// #10184: external git skill sources and their sync engine.
pub mod skill_sources;
pub mod skill_sources_git;
pub mod skill_sources_sync;
pub mod skill_staleness;
pub mod skill_tiers;
pub mod skill_unmanaged;
pub mod sm;
pub mod spawn_disclaim;
pub mod stack_profile;
// #7424: the turn-1 startup-context reading, its store, and the doctor verdict.
pub mod staged_paths;
pub mod stale_skills;
pub mod standalone;
// #10960: the Architect's standing-rules block, injected by `tm hook --standing-rules`.
pub mod standing_rules;
// #11398: the PM's per-turn `Task: <id>@<MMDD>` stamp from datg's `current`.
pub mod turn_task_stamp;
// #12897: per-turn records (session, turn, task, tokens) and their reader.
pub mod turn_ledger;
// #14808: the transcript fold, split per model request.
pub mod turn_ledger_fold;
pub mod turn_ledger_read;
// #12897: the task-id check on relays and PM dispatches, and its setting.
pub mod task_ref;
// #9389: the human-prompt predicate and the `tm hook --capture-prompt` drawer.
pub mod prompt_capture;
pub mod prompt_capture_transcript;
pub mod prompt_shape;
// #10575: the completion-standard check behind `tm hook --completion-evidence`.
pub mod completion_evidence;
#[cfg(test)]
#[path = "completion_evidence_tests.rs"]
mod completion_evidence_tests;
// #10574: the stale-copy guard's config and observed-version store.
pub mod stale_copy;
#[cfg(test)]
#[path = "stale_copy_tests.rs"]
mod stale_copy_tests;
// #6556: a `SubagentStop` the hook could not deliver, parked on disk where the
// daemon's reap loop replays it — instead of the record sitting Running for the
// six hours of `RUNNING_STALE_AFTER_SECS`.
pub mod startup_context;
pub mod stop_spool;
// #11674: ledger task id round trip for subagent dispatches.
pub mod subagent_task_roundtrip;
// #7617: the one seed-or-repair rule for the `statusLine` settings entry, which
// every tier's writer and `tm doctor --fix` go through.
pub mod statusline_settings;
pub mod stray_mcp;
pub mod tmux;
// #14264: a send to the Architect leaves copy mode first.
pub(crate) mod tmux_architect;
/// The start directory of a tmux session, as tmux reads it back unchanged.
pub(crate) mod tmux_start_dir;
// #9557: which tmux server a process may reach; a sandbox reaches only its own.
pub mod tmux_access;
// #6542: each test binary's private default tmux server; test support only.
#[doc(hidden)]
pub mod tmux_test_isolation;
pub mod transcript_usage;
pub mod trusty_tools_config;
// #8878: the supervisor-twin identity (D1) and its arming record.
pub mod twin_arming;
// #8878 ruling A: the Architect is bound to the `claude` tm launched for it.
pub mod architect_compat;
// #10459: the Claude Code version an Architect launch requires (`onFailure`).
pub mod architect_claude_version;
// #8436: the Architect's fixed core and its composed prompt.
pub mod architect_core;
pub mod architect_launch;
pub mod guard_policy; // #10641: the policy table every pm-guard refusal names.
// #10127: the Architect's own `--settings` deny and chat-token env scrub.
pub mod architect_lockdown;
// MB159a: the bundled agents an Architect launch hides from its roster.
pub mod architect_agent_scope;
pub mod architect_prompt;
// #8878 R1: the Architect's tmux session name, recorded at launch.
pub mod architect_session;
// #8981: the Architect's conversation id, resumed by the next `tm fleet init`.
pub mod architect_conversation;
// #8942 ruling 2: `tm fleet init` prunes a sidecar only for a proven-dead launch.
pub mod architect_sidecar_prune;
// #8878 PR2a: presence grants, their Keychain key, and the Touch ID prompt.
pub mod presence;
pub mod presence_key;
pub mod presence_local;
// #8878 PR2b-1a: device store, tickets, pending requests, approval verify.
pub mod presence_config;
// #13963: the `computer_grant` request kind (off by default).
pub mod presence_computer;
pub mod presence_device;
pub mod presence_enrol;
pub mod presence_request;
pub mod presence_store;
#[cfg(test)]
pub(crate) mod presence_test_support;
pub mod presence_verify;
// #8878 PR2b-1b: the WebAuthn passkey adapter (ES256 only, D72).
pub mod presence_webauthn;
pub mod twin_identity;
// #8572: dirty-tree probe for the main-checkout HEAD-switch guard.
pub mod uncommitted_changes;
pub mod update_check;
pub mod version_staleness;
// #11003: per-release highlights for `tm whats-new` and the doctor notice.
pub mod whats_new;
// See #14843: the worker's allowed hosts, from data.
pub mod worker_domains;
// See #14843: a worker's default sandbox denies the trusty-memory store.
pub mod worker_sandbox;
pub mod workspace_liveness;
pub mod workspace_scan;
// #7889: route (c) of the landing admission — HEAD inside a merged PR's history.
pub mod worktree_carried_by_pr;
pub mod worktree_index;
// #7889: the landed-content admission both reclaim ladders share.
pub mod worktree_landed_content;
// #8633: the merge-into-base question, including a base that moved on.
pub mod worktree_landed_history;
// #8994: the machine-wide append-only worktree ledger.
pub mod worktree_ledger;
pub mod worktree_naming;
// See ADR-0057 — the facts the pm-guard's removal re-checks ask git and GitHub.
pub mod worktree_removal_facts;

pub use connect::{ResolveResult, SessionSummary, resolve_target};
pub use discovery::{
    DEFAULT_CONSOLE_ADDR, DEFAULT_DAEMON_URL, DaemonUrlError, EXIT_DAEMON_URL_UNREACHABLE,
    ISOLATED_NO_DAEMON_URL, REFUSED_DAEMON_URL, SOCKET_LOCATOR_PREFIX, client_lock_url,
    console_addr_to_probe, explicit_url_from_env, explicit_url_notice, is_loopback_url,
    isolated_environment, lock_file_path, refusal_url, refuse_daemon_spawn_when_isolated,
    refuse_isolated_no_daemon, resolve_daemon_url, resolve_daemon_url_for_dispatch,
    socket_from_locator, socket_locator, try_resolve_daemon_url,
};
pub use error::{Error, Result};
