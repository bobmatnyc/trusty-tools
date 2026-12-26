//! CLI argument definitions for the `trusty-mpm` / `tm` binary.
//!
//! Why: keeping all clap struct/enum definitions in one file makes it easy to
//! audit the full CLI surface without wading through handler logic. As of
//! issue #2603 the file itself is split into a thin facade (`Cli` +
//! `Command`, this file) plus one submodule per command group's action enum
//! under `cli/actions/` — mirroring the #170-#172 precedent — because the
//! flat file had grown to 882 SLOC, past the 500-SLOC production cap.
//! What: defines `Cli` and `Command` here; every `Command` variant's nested
//! action enum (`SessionAction`, `ProjectsAction`, `McpCmd`, …) is re-exported
//! from `cli::actions` below so `crate::cli::<Type>` keeps resolving exactly
//! as before the split. `ManagerAction` continues to live in the sibling
//! `cli_manager.rs` (extracted pre-#2603 for the same SLOC-cap reason) and is
//! re-exported the same way.
//! Test: each variant is exercised by the `cli_parses_*` unit tests in
//! `tests.rs`.

use clap::{Parser, Subcommand};

mod actions;
// #10569: guard against a subcommand arg reusing a global arg id.
#[cfg(test)]
mod arg_id_tests;

pub(crate) use actions::*;

// The `tm manager <action>` subcommand tree lives in `cli_manager.rs` (extracted
// to keep this file under the SLOC cap); re-exported so `crate::cli::ManagerAction`
// stays the stable reference every dispatcher and parse test uses.
pub(crate) use crate::cli_manager::ManagerAction;

/// Default daemon URL, for test convenience only (issue #2487).
///
/// Why (issue #1268, revised #2487): this used to be the `default_value` for
/// every `--url`/`TRUSTY_MPM_URL` clap field so the client and the daemon's
/// bind address could never drift. As of #2487 every such field is
/// `Option<String>` with NO `default_value` — the "no explicit override"
/// fallback now lives entirely in `core::discovery::resolve_daemon_url*`
/// (still ultimately `trusty_mpm::core::DEFAULT_DAEMON_URL`), not in clap.
/// This alias survives purely so tests can assert against the well-known
/// default value without importing the library constant under a different
/// name; `#[cfg(test)]` reflects that it has no production callers.
/// What: alias of [`trusty_mpm::core::DEFAULT_DAEMON_URL`].
/// Test: used throughout `tests.rs`.
#[cfg(test)]
pub(crate) const DEFAULT_URL: &str = trusty_mpm::core::DEFAULT_DAEMON_URL;

// #6288 S3a: `DEFAULT_ADDR`, the `daemon --addr` bind default, went with the
// bind; the flag is accepted and ignored (#6288).

/// trusty-mpm command-line interface.
///
/// When invoked without a subcommand (#1708) the guided default fires:
/// the daemon's in-project spawn path is called for the current directory,
/// reconnecting to an existing session or provisioning a new worktree.
///
/// Why (#4398): `infer_subcommands` lets users type any unambiguous prefix of
/// a subcommand name (`tm sta` for `status`, `tm proj list` for `project
/// list`) instead of the full spelling. clap applies this at all 3 nesting
/// levels (top-level `Command`, and every nested action enum under
/// `cli::actions`) from this single global setting. It is a separate matching
/// path from the 5 existing `#[arg(short)]` option-short attributes, so there
/// is zero collision risk with those. Exact matches always win over inferred
/// prefixes, so the `hook`/`hooks`, `project`/`projects`, `session`/
/// `sessions`, and `status`/`statusline` pairs keep resolving to their exact
/// name rather than erroring as ambiguous. `-v` for `--version` and an
/// explicit `sess` alias are deliberately out of scope here — see #4398.
/// What: enables clap's automatic subcommand-prefix inference across the
/// whole `tm` CLI surface.
/// Test: `cli_infers_abbreviated_subcommands`, `cli_exact_match_wins_over_prefix_ambiguity`.
#[derive(Debug, Parser)]
#[command(
    name = "trusty-mpm",
    // #13522: the version names the build commit when the build knew it.
    version = trusty_mpm::core::build_identity::version(),
    about = "trusty-mpm — unified binary",
    // #6666: `--help` is where an operator looks after bare `tm` did something
    // they did not expect, so the outside-a-work-tree behaviour is stated here.
    long_about = "trusty-mpm — unified binary\n\n\
                  Bare `tm` outside a git work tree lists managed sessions and offers a new \
                  untracked session (`tm sessions start`) or a managed one (`tm sessions new`).",
    subcommand_required = false,
    arg_required_else_help = false,
    infer_subcommands = true
)]
pub(crate) struct Cli {
    /// Retired daemon URL: tm reaches the daemon over its unix socket (#6288).
    /// A loopback URL is ignored with a notice; a remote URL is refused.
    ///
    /// Why (#2487): deliberately `Option<String>` with NO `default_value`, so
    /// "supplied" is told apart from "unset". #6288: the value no longer picks
    /// a daemon; `core::discovery::explicit_url_notice` judges it.
    /// What: `Some(v)` exactly when `--url` or `TRUSTY_MPM_URL` was supplied.
    /// Test: `cli_url_flag_overrides_default`, `cli_url_flag_equal_to_default_is_still_some`.
    #[arg(long, env = "TRUSTY_MPM_URL", global = true)]
    pub(crate) url: Option<String>,

    /// Select which logged-in `gh` account clones/runs a managed repo (alias:
    /// `--user`). The value must be a login `gh auth status` already lists on
    /// this host (#7166, #5850).
    ///
    /// Why: `tm <url>` fails on a private repo when every credential path on
    /// the machine resolves to one identity (an exported `GH_TOKEN`, git's
    /// global `!gh auth git-credential` helper, a fixed SSH key) — the
    /// account with visibility into the repo is simply never tried. This flag
    /// names it explicitly. It is a clap `global = true` flag, so it parses
    /// anywhere in the invocation: `tm --account acme-admin <url>`, `tm run
    /// --account acme-admin <owner>/<repo>`, and `tm register --account
    /// acme-admin <owner>/<repo>` all bind the same field. The
    /// `<account>@<owner>/<repo>` shorthand
    /// (`commands::register_args::classify`) is the terser
    /// equivalent for the bare/`run` managed-repo forms; passing both is only
    /// an error when they NAME DIFFERENT accounts
    /// ([`crate::commands::register_args::resolve_account`]).
    /// What: `Some(login)` selects that account's `gh`-minted token for the
    /// daemon's `inproject` base clone
    /// ([`trusty_mpm::daemon::managed_routes::inproject::ensure_base_clone`])
    /// and is persisted onto the project's registry-B record
    /// (`gh_account`) so later spawns, fetches, and `gh` calls reuse it.
    /// `None` (the default) is unchanged ambient behaviour.
    ///
    /// Prerequisite: `login` must already be logged into `gh` on this host —
    /// run `gh auth login` (or `gh auth login --hostname github.com` for a
    /// second account) ONCE per account before its first `--account` use. `tm`
    /// then builds and reuses its own isolated `gh` config dir for that login
    /// automatically (#7166); it never runs `gh auth switch`, so a
    /// concurrently-running session under a different account is unaffected.
    /// #5850: `--user <login>` is a VISIBLE ALIAS of this same arg, not a
    /// second one — the owner reached for that spelling (`tm <url> --user
    /// acme-admin`) and got a clap parse error. One arg means one field, so
    /// every parse position and the `is_name_segment` validation in
    /// [`crate::commands::register_args::resolve_account`] carry over
    /// unchanged; no validation against `gh auth status` exists for either
    /// spelling, and none is added here (a network/subprocess call at parse
    /// time is not this flag's job).
    /// #9090: `--u <login>` is a third visible alias of the same arg.
    /// Test: `cli_parses_account_flag_global`, `cli_account_flag_after_subcommand`,
    /// `cli_parses_user_alias_for_account_global`, `cli_user_alias_after_subcommand`,
    /// `cli_parses_u_alias_for_account_global`,
    /// `every_account_spelling_selects_the_account_in_every_form_and_position`,
    /// `cli_rejects_a_blank_account_flag_before_the_repository`.
    // #5850: a blank value is refused here, not read as absent downstream.
    // #9090: `--u` joins `--user`; the bare form lifts it in `run_target`.
    #[arg(
        long,
        visible_aliases = ["user", "u"],
        global = true,
        value_parser = non_blank_login
    )]
    pub(crate) account: Option<String>,

    /// Read a token for `--account` from stdin (#8914).
    ///
    /// Why: when this machine's own gh cannot yield the account's token, a
    /// token on stdin is the setup that never activates the account in the
    /// machine-wide keyring slot, as `gh auth login` does.
    /// What: tm proves the token with `GET /user` and stores it in gh's
    /// keyring entry for the account before any session starts. #10037: its
    /// per-account `hosts.yml` names the account and holds no token.
    /// Test: `cli_account_token_stdin_requires_an_account`.
    #[arg(long, global = true, requires = "account")]
    pub(crate) account_token_stdin: bool,

    /// Subcommand to run. When absent, the guided default fires (#1708).
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

/// Parse `--account`/`--user`, refusing a blank or whitespace-only login.
///
/// Why: `resolve_account` reads a blank flag as absent, so `tm --user= <url>`
/// would run as the machine's global `gh` account (#5850).
/// What: returns the value unchanged when it has any non-whitespace character.
/// Test: `cli_rejects_a_blank_account_flag_before_the_repository`.
fn non_blank_login(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err("needs a gh login — e.g. `--user acme-admin`.".to_string());
    }
    Ok(value.to_string())
}

/// Top-level CLI subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Show daemon and session status.
    Status,
    /// Start the daemon if not running, or show status if already running.
    Start,
    /// Alias for `start` — start the daemon if not running, no-op if it is.
    ///
    /// Why: matches the trusty-search / trusty-memory CLI surface so users
    /// moving between the three daemons get the same `start` / `serve` /
    /// `stop` triad. With `--stdio` it becomes the MCP stdio bridge (#1221):
    /// a thin proxy that forwards JSON-RPC to the daemon's loopback `POST /rpc`,
    /// mirroring `trusty-memory serve --stdio`. This is the form wired into
    /// `.mcp.json`. Without `--stdio` it behaves like `start`. (The older
    /// `tm daemon --mcp` direct-stdio mode is retained for diagnostics.)
    Serve {
        /// Run as an MCP stdio bridge that proxies to the daemon's `POST /rpc`.
        ///
        /// Why: Claude Code speaks MCP over stdio; the durable daemon speaks
        /// HTTP. This flag selects the bridge that connects the two, auto-starting
        /// the daemon if needed and reconnecting with backoff if it restarts.
        #[arg(long)]
        stdio: bool,
        /// Serve the `sessions_chat` tool on this bridge (default: hidden).
        ///
        /// Why (#9979): a chat turn holds the serial bridge for up to 20
        /// minutes, so the shared bridge every PM session loads must not
        /// expose it. Only a dedicated chat handle passes this flag.
        /// What: without it, `tools/list` omits `sessions_chat` and a call is
        /// refused locally. Meaningful only with `--stdio`.
        #[arg(long, requires = "stdio")]
        allow_chat: bool,
    },
    /// Stop every running trusty-mpm daemon process.
    ///
    /// Why: pairs with `start` so operators can take the daemon down
    /// without a `restart` cycle. Uses `sysinfo` to find the daemon by
    /// name + argv, sends SIGTERM, polls 5s, then SIGKILLs stragglers.
    Stop,
    /// Stop the running daemon and start a fresh one.
    Restart,
    /// Define and manage projects (registered working directories).
    Project {
        /// Project action to perform.
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Define and manage Claude Code sessions within a project.
    ///
    /// Two distinct session families live under this command group:
    ///
    ///   Local project sessions (bound to the cwd, daemon-backed):
    ///     start, stop, list, run, output, pause, resume, events, info, …
    ///
    ///   Managed fleet sessions (provisioned in isolated worktrees):
    ///     new, ls, activity, send, answer, decommission, prune-idle, …
    ///
    /// Why (#2116, DOC-35 §2.2/§3.2): session lifecycle verbs are promoted to a
    /// sibling top-level plural noun — `tm sessions` — matching `tm projects`
    /// (epic #2108) rather than folding under either. This reverses the earlier
    /// #1916 rename to the singular `session`: that rename assumed `tm` had no
    /// external users to keep a compatibility alias for, but the owner has since
    /// resolved that the plural is the durable spelling and the singular
    /// (`Command::Session` below) is kept as a hidden deprecated alias instead of
    /// being retired outright, so scripts/skills/muscle memory keep working.
    /// What: the `tm sessions <action>` command group (`tui`, `ls`, `new`, …).
    /// Test: `cli_parses_sessions_*` in `tests.rs` cover the canonical plural;
    /// `cli_parses_session_*` continue to cover the deprecated singular alias.
    Sessions {
        /// Session action to perform.
        #[command(subcommand)]
        action: SessionAction,
    },
    /// \[DEPRECATED\] Alias of `sessions` (#2116) — use `tm sessions <verb>`.
    ///
    /// Why: `tm session` was the canonical spelling from #1916 until #2116
    /// promoted `sessions` to a sibling top-level plural alongside `tm projects`.
    /// This singular form is kept as a hidden alias (mirroring the
    /// `ManagedStop`/`RuntimeStop`/`ManagedResume` verb-level precedent) so
    /// existing scripts, skills (`tm-session-management`, `tm-session-pause`,
    /// `tm-session-resume`), and muscle memory keep working unchanged.
    /// What: identical dispatch to `Sessions`; `main.rs` prints a one-line
    /// deprecation notice to stderr exactly once per invocation before routing
    /// to the same handler — no functional difference in behavior.
    /// Test: every existing `cli_parses_session_*` test in `tests.rs`;
    /// `tm_session_singular_prints_deprecation_notice_once` (integration test)
    /// asserts the notice fires exactly once.
    #[command(name = "session", hide = true)]
    Session {
        /// Session action to perform.
        #[command(subcommand)]
        action: SessionAction,
    },
    /// \[INTERNAL\] Spawn a program with macOS TCC responsibility disclaimed
    /// (issue #2997) — not for direct use.
    ///
    /// Why: trusty-mpm's managed sessions launch `claude` by typing a shell
    /// command into a tmux pane, and the pane's shell is forked by the ONE
    /// long-lived, shared tmux server. A `posix_spawn` disclaim attribute set
    /// by the daemon can't reach that `claude`, so tccd walks its responsibility
    /// chain up to the shared tmux server and blames it for the pane's
    /// RemovableVolumes/App-Data access (issue #2997). This hidden subcommand is
    /// the tm-owned process the pane routes `claude` through: it re-`posix_spawn`s
    /// `claude` WITH the disclaim attribute set (reusing the #3037
    /// `disclaimed_status` seam), making `claude` its OWN responsible process so
    /// the tccd walk stops at Claude Code's stable code identity instead of the
    /// tmux server. Hidden because it is an internal launch shim
    /// (`crate::core::spawn_disclaim::PANE_DISCLAIM_SUBCOMMAND`), never a
    /// user-facing verb.
    /// What: with `--launch-spec <path>` (#8233, the managed form) it reads a
    /// [`trusty_mpm::runtime::launch_spec::LaunchSpec`] — cwd, program, argv,
    /// env unsets and assignments — deletes it, and spawns from that; with a
    /// trailing argv it spawns `argv[0]` with `argv[1..]`. Either way the spawn
    /// goes through [`trusty_mpm::core::spawn_disclaim::disclaimed_status`]
    /// (inherited stdio), waits, and exits with the child's status code. On
    /// non-macOS the disclaim is a no-op pass-through to a plain
    /// `Command::status()`.
    /// Test: `cli_parses_internal_spawn_disclaimed` (in `tests.rs`) covers the
    /// trailing-argv parse and `cli_parses_internal_spawn_disclaimed_launch_spec`
    /// the spec form; the spawn behaviour is covered by
    /// `crate::core::spawn_disclaim`'s `disclaimed_status_*` tests.
    #[command(name = "internal-spawn-disclaimed", hide = true)]
    InternalSpawnDisclaimed {
        /// Read cwd, argv and environment from a launch spec instead of argv
        /// (#8233) — the managed-session form, which keeps the pane's typed
        /// line a fixed size no matter how large the launch is.
        #[arg(long = "launch-spec", value_name = "PATH")]
        launch_spec: Option<std::path::PathBuf>,
        /// The program to launch, followed by its arguments. Empty when
        /// `--launch-spec` is given.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Internal: record a finished one-shot run; typed by the `tcode` launch line, not by hand (#13833).
    ///
    /// Why: a finished one-shot run must never be started again by the
    /// auto-resume sweep, and only the pane shell sees how `tcode` exited.
    /// What: `tm __run-finished <status>` records, on the session named by
    /// `TM_MANAGED_SESSION_ID`, `Completed` when `<status>` is 0 and
    /// `EndedInError` when it is 3, 5 or 6. It writes the session store directly so it works with the daemon down. Not for
    /// operators.
    /// Test: `cli_parses_the_hidden_run_finished_verb` (in `commands::run_finished`); the
    /// write by `a_zero_exit_records_completed` and
    /// `a_cut_off_exit_records_nothing` in `run_finished_tests.rs`.
    #[command(name = "__run-finished", hide = true)]
    RunFinished { status: i32 },
    /// Manage the project registry (registry B) and its Deliverable/Milestone
    /// ledger.
    ///
    /// Why (#2115/#2381, DOC-35 §3.1/§10.8): `tm projects` is the deterministic
    /// CLI half of the project control plane — a sibling top-level plural noun
    /// alongside `tm sessions` (#2116). Its verbs are thin HTTP clients over the
    /// daemon's registry-B surface (§1.3): `list`/`register`/`show`/`status` cover
    /// the project registry itself, and the `deliverables`/`milestones` subtrees
    /// cover the L3-substrate work-tracking ledger (§10). Mutating session verbs
    /// deliberately live at `tm sessions`; `tm projects show` surfaces sessions
    /// read-only per the naming split.
    ///
    /// `action` stays a MANDATORY clap subcommand (#2118 does not relax this):
    /// a bare, non-interactive `tm projects` must keep failing with clap's own
    /// "requires a subcommand" usage error (exit code 2), unchanged. The
    /// interactive case — bare `tm projects` on a TTY launches the 4-pane
    /// project-control-plane TUI skeleton — is intercepted in `main.rs` BEFORE
    /// `Cli::try_parse()` even runs (see `main.rs`'s module doc and
    /// `commands::projects::launch_bare_tui`), so it never has to touch this
    /// mandatory-subcommand shape at all.
    /// What: the `tm projects <action>` command group.
    /// Test: `cli_parses_projects_*` in `tests_projects.rs`.
    Projects {
        /// Project action to perform.
        #[command(subcommand)]
        action: ProjectsAction,
    },
    /// Layer-3 portfolio manager — cross-project status, digest, and chat
    /// (DOC-36, epic #2109, WI-6 #2583).
    ///
    /// Why: `tm manager` is the thin CLI client over the daemon's
    /// `/api/v1/manager/*` surface (DOC-36 §3.2) — the "reason across the
    /// WHOLE portfolio" layer `tm projects`/`tm sessions` structurally cannot
    /// provide (DOC-35 §11 scopes cross-project synthesis to #2109). Every
    /// verb here is read-only in phase 1: `status` is a pure aggregation (no
    /// LLM), `digest` and `chat` may call an LLM but never mutate a
    /// Deliverable/Milestone or a session (§2.1 boundary).
    /// What: the `tm manager <action>` command group.
    /// Test: `cli_parses_manager_*` in `tests_manager.rs`.
    Manager {
        /// Manager action to perform.
        #[command(subcommand)]
        action: ManagerAction,
    },
    /// Show the recent hook-event feed.
    Events,
    /// Run a full system diagnostic of the trusty-mpm stack.
    Doctor {
        /// Post-report local actions. Flattened into its own struct so this
        /// arm stays one binding wide as flags accumulate (#4604).
        #[command(flatten)]
        flags: DoctorFlags,
    },
    /// Validate a workspace's deployed `.claude/{agents,skills}` payload and
    /// `settings.json` against the canonical bundled roster (issue #2158).
    ///
    /// Why: `tm doctor` requires a reachable daemon (it round-trips through
    /// `GET /api/v1/doctor`); this command runs the identical diff engine
    /// ([`trusty_mpm::core::deploy_validate::validate_workspace`]) directly
    /// against the local filesystem, so it works standalone (no daemon
    /// needed) and can gate a script/CI step on a non-zero exit code.
    /// What: prints every gap found, or a completeness confirmation, and
    /// exits non-zero when the workspace is incomplete (after an optional
    /// `--repair` attempt still leaves gaps).
    /// Test: `cli_parses_validate`, `cli_parses_validate_with_path_and_repair`,
    /// `cli_parses_validate_repair_dry_run`.
    Validate {
        /// Workspace directory to validate. Defaults to the current directory.
        #[arg(long)]
        path: Option<std::path::PathBuf>,
        /// Attempt to auto-repair any gaps found by re-running the deploy
        /// pipeline ([`trusty_mpm::core::session_launch::prepare_session_with_repo_url`])
        /// before reporting the final verdict.
        #[arg(long)]
        repair: bool,
        /// With `--repair`, print the planned repairs and change nothing (#10425).
        #[arg(long, requires = "repair")]
        dry_run: bool,
    },
    /// Project-settings hook hygiene: detect and remove tm hook contamination
    /// (issue #2940).
    ///
    /// Why: `tm install` used to wire tm hooks into every discovered
    /// project's `.claude/settings.json`/`settings.local.json` on the
    /// machine, which was a one-way street away from other harnesses and
    /// could conflict with a project's own claude-mpm hooks. Hooks now live
    /// solely in the tm-owned `CLAUDE_CONFIG_DIR`
    /// (see [`trusty_mpm::core::trusty_tools_config::managed_claude_config_dir`]);
    /// this command reverses damage a pre-fix `tm install` already did.
    /// What: `clean` scans (dry-run by default) for tm-owned hook entries in
    /// project settings files and removes them with `--force` (backing up
    /// each modified file first). See [`HooksAction::Clean`]'s doc comment
    /// for the full behavior.
    /// Test: `cli_parses_hooks_clean`, `cli_parses_hooks_clean_with_path_and_force`.
    Hooks {
        /// Hooks action to perform.
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Inspect the deployed agent roster's declared skills (DOC-42, issue #2889).
    ///
    /// Why: `skills:` frontmatter declares which skills an agent depends on
    /// (`docs/specs/agent-bundled-skills.md` §SPEC-AGENTSKILLS-01); this
    /// command surfaces those declarations and their 3-tier resolution so an
    /// operator debugging a missing-skill error can see the gap without
    /// grepping deployed `.md` files by hand.
    /// What: `list` prints every deployed agent with its declared skills;
    /// `show <name>` prints one agent's full metadata plus each declared
    /// skill's resolved tier (or `NOT FOUND`). Reads the operator's deployed
    /// roster (`~/.claude/agents/`, `~/.claude/skills/`) directly — no daemon
    /// round-trip needed.
    /// Test: `cli_parses_agent_list`, `cli_parses_agent_show`.
    Agent {
        /// Agent action to perform.
        #[command(subcommand)]
        action: AgentAction,
    },
    /// Regenerate derived, committed artifacts from live harness surfaces
    /// (issue #2913).
    ///
    /// Why: a dev-time codegen namespace, following the same "generate,
    /// commit, CI-diff" pattern as `scripts/check_line_cap.sh`'s
    /// `--update`/ratchet convention — never a build.rs and never
    /// deploy-time-dynamic (see `tm-capabilities`'s provenance banner for the
    /// rationale).
    /// What: `capabilities` regenerates the `tm-capabilities` bundled skill;
    /// see [`GenerateAction`].
    /// Test: `cli_parses_generate_capabilities`, `cli_parses_generate_capabilities_check`.
    Generate {
        /// Generate action to perform.
        #[command(subcommand)]
        action: GenerateAction,
    },
    /// Report daemon health: reachability, catalog freshness, and a fleet summary.
    Health,
    /// Launch the ratatui TUI on the console home screen (one tile per service; Enter on MPM opens the projects dashboard).
    ///
    /// Why: #10491 — `tm tui` starts at the console's service roster; the
    /// multipane `project_ctl` dashboard (#6483) is one Enter away. The
    /// single-pane coordinator chat stays behind `--single-pane`.
    /// What: routes through `trusty_mpm::tui::home::tui_entry`.
    /// Test: `cli_parses_tui_defaults`, `cli_parses_tui_single_pane_opt_in`.
    Tui {
        /// Base URL of the trusty-mpm daemon. `Option<String>`, no
        /// `default_value` (#2487) — resolved via `resolve_daemon_url`, which
        /// applies the lock-file / compiled-in-default fallback itself.
        #[arg(long, env = "TRUSTY_MPM_URL")]
        url: Option<String>,
        /// Poll interval in milliseconds.
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        /// Open the single-pane coordinator chat instead of the multipane
        /// dashboard (#6483 opt-in).
        #[arg(long)]
        single_pane: bool,
        /// Keep the terminal's own mouse handling: the projects view does not
        /// capture clicks or the wheel. `TM_TUI_MOUSE=0` does the same (#10476).
        #[arg(long)]
        no_mouse: bool,
        /// The Architect dashboard store root the Architect view reads
        /// (`a` on the home screen). Optional: without it the daemon resolves
        /// the root (#10944); given, it overrides that (#10966).
        #[arg(long, env = "TM_ARCHITECT_STORE")]
        architect_store: Option<std::path::PathBuf>,
    },
    /// Manage the Telegram remote-management bot (pair, status, start, stop).
    Telegram {
        /// Telegram action to perform.
        #[command(subcommand)]
        cmd: TelegramCmd,
    },
    /// Manage the Slack remote-management bot (start, stop) — DOC-20 adapter #1294.
    ///
    /// Why: Slack is a peer control surface to the Telegram bot (DOC-18 §ONB-3),
    /// driving the managed fleet through the SAME chat-core nucleus. It connects
    /// in Socket Mode (no public webhook required), so the operator only needs a
    /// Slack app with a bot token + app-level token.
    /// What: `start` runs the Socket-Mode bot in the foreground; `stop` kills it.
    /// Test: `cli_parses_slack_start`, `cli_parses_slack_stop`.
    Slack {
        /// Slack action to perform.
        #[command(subcommand)]
        cmd: SlackCmd,
    },
    /// Show or change the channel routing table (`tm channels routes`, #10119).
    Channels {
        /// Channels action to perform.
        #[command(subcommand)]
        action: ChannelsAction,
    },
    /// Install the bundled framework artifacts to `~/.trusty-mpm/framework/`.
    ///
    /// `--reset-agents` (issue #2504) is the explicit reconciliation path for
    /// composed agent files that predate per-file manifest tracking: a
    /// normal deploy conservatively skips any target file absent from the
    /// manifest (it might be user-owned), which meant such files could never
    /// receive bundle updates again. Passing `--reset-agents` with no names
    /// force-recomposes every bundled agent; passing a comma-separated list
    /// restricts the reset to those agents. Content that cannot be proven to
    /// already be trusty-mpm's own prior output is backed up (`<file>.bak-
    /// <unix_nanos>`) before being overwritten — nothing is silently lost.
    ///
    /// `--reset-agents-workspaces` (issue #2508) extends the SAME reset to
    /// every intact session workspace's PROJECT-LOCAL `.claude/agents/` —
    /// without it, `--reset-agents` only ever reconciles the USER-LEVEL
    /// `~/.claude/agents/` copy, leaving every already-provisioned session
    /// worktree stale. Each workspace is reset through its OWN resolved
    /// harness plan, so an agent that workspace's manifest deliberately
    /// excludes is never resurrected (issue #2462's `[agents].exclude` roster
    /// filter). Requires `--reset-agents` (there is nothing "workspace" to
    /// reset without it).
    ///
    /// `--reconcile-skills` (issue #4605) is the same explicit reconciliation
    /// path for SKILLS: a bundled skill absent from its deploy target's
    /// manifest is classified project-custom by the tier planner and dropped
    /// from every deploy before the ownership check runs, so no `tm` command
    /// can reach it and a shipped fix reaches zero sessions. Passing the flag
    /// adopts those skills — and ONLY those whose name matches a currently
    /// bundled skill — into each tier's manifest and refreshes them, after
    /// copying every file it touches under
    /// `~/.trusty-mpm/backup-reconcile-skills-<timestamp>/`.
    Install {
        /// Reset user-owned (seed-once) artifacts back to the shipped
        /// default. Framework-owned artifacts always refresh on install
        /// regardless of this flag — `--force` only changes the outcome for
        /// artifacts a user may have edited (issue #3381).
        #[arg(long)]
        force: bool,
        /// Force-recompose agent files from the current bundle (issue #2504).
        /// With no value, resets every bundled agent. Pass a comma-separated
        /// list (e.g. `--reset-agents engineer,qa`) to restrict the scope.
        #[arg(long, num_args = 0.., value_delimiter = ',')]
        reset_agents: Option<Vec<String>>,
        /// Also reset every intact session workspace's project-local
        /// `.claude/agents/` (issue #2508). Requires `--reset-agents`.
        #[arg(long, requires = "reset_agents")]
        reset_agents_workspaces: bool,
        /// Adopt bundled skills a deploy tier does not track and refresh them
        /// (issue #4605). Backs up every file it touches first. Never touches
        /// a skill whose name matches nothing bundled.
        #[arg(long)]
        reconcile_skills: bool,
        /// Build a missing trusty-browser MCP server with `cargo install`
        /// (#13504). Without it `tm install` builds nothing and says so; it
        /// still registers a server binary that is already installed.
        #[arg(long)]
        install_mcp_servers: bool,
    },
    /// Redeploy the bundled agents and skills to EVERY deploy destination,
    /// and optionally reinstall the binary.
    ///
    /// Why: an asset change reaches a running session only after both deploy
    /// hops have run into the directory that session reads from, and different
    /// launchers read from different directories — `tm install` writes the
    /// tm-managed config dir and `~/.claude/skills`, a daemon-managed session
    /// additionally writes the project's `.claude/skills`, and the standalone
    /// driver (`tm run`/`load`/`login`) writes `~/.trusty-mpm/claude-config/`
    /// and never refreshes the source at all (issue #4849). So "I reinstalled"
    /// has meant "one of them is current". This makes it mean all of them, and
    /// reports per destination what was deployed, repaired, preserved, and
    /// failed.
    ///
    /// Ownership is unchanged from the deployers: a framework-owned file that
    /// drifted or was corrupted is repaired (issue #4408), a file you own or
    /// edited is preserved. `--force` is the explicit clobber, and backs every
    /// file up before overwriting it.
    ///
    /// The binary is NOT touched unless `--binary` is passed, and even then the
    /// route is decided by install provenance (issue #4033): a crates.io
    /// install upgrades through the shared update path, a `cargo install
    /// --path` install rebuilds from its recorded source directory, and
    /// anything unclassifiable REFUSES rather than guessing.
    ///
    /// Test: `cli_parses_reinstall`, `cli_parses_reinstall_binary`.
    Reinstall(ReinstallArgs),
    /// Handle a Claude Code lifecycle hook (PreToolUse / PostToolUse / Stop).
    ///
    /// Why: `tm install` registers `trusty-mpm hook` as Claude Code's
    /// `PreToolUse`, `PostToolUse`, and `Stop` hook command. Claude Code
    /// invokes this binary on every tool call so the daemon can drive the
    /// circuit breaker, audit log, and dashboard. The handler short-circuits
    /// when `CLAUDE_MPM_SUB_AGENT=1` is set in the environment — that env var
    /// is stamped onto every MPM-spawned sub-agent process to keep nested
    /// agents from generating their own hook traffic.
    /// What: reads minimal context from Claude Code environment variables,
    /// posts a `hook_event` to the running daemon, and exits 0. Daemon
    /// failures and missing env vars degrade silently so a hook firing during
    /// a daemon restart never blocks the user's prompt.
    ///
    /// `--divert-check` (issue #6887) switches it into bulk-read diversion
    /// mode: it reads the same `PreToolUse` payload, and denies a `Read` or a
    /// `cat`/`head`/`tail` of a file at or over the configured line threshold —
    /// but ONLY when a worker credential is plausibly present, so a block never
    /// strands the agent. See `commands::divert_check`.
    ///
    /// `--pm-guard` (issue #1977) switches this invocation into PM-enforcement
    /// mode instead of the observability relay: it reads the `PreToolUse` stdin
    /// payload, classifies the tool locally (no daemon round-trip), and emits a
    /// `permissionDecision: "deny"` response for direct file edits / forbidden
    /// Bash verbs the PM must delegate — see `commands::pm_guard`. The managed
    /// launcher registers exactly this form as the session's `PreToolUse` hook.
    ///
    /// `--egress-guard` (issue #8454) denies every MCP tool of an outbound
    /// message family (Slack, Gmail, Notion, Google Chat) for every caller,
    /// failing closed on any payload it cannot read — see
    /// `commands::egress_guard`.
    /// Test: `cli_parses_hook` / `cli_parses_hook_pm_guard` /
    /// `cli_parses_hook_egress_guard` plus the inline `hook_guard_short_circuits`.
    Hook {
        /// Run in PM-enforcement mode (blocks direct edits; steers to delegate).
        #[arg(long)]
        pm_guard: bool,
        /// Run in bulk-read diversion mode (#6887): block an oversized
        /// `Read`/`cat` and steer the agent to `tm divert bulk-read`.
        #[arg(long)]
        divert_check: bool,
        /// Run in prompt-feedback capture mode (#7688): on `Stop` /
        /// `SubagentStop`, extract the final message's `## Prompt feedback`
        /// section into the ledger. Registered only where the
        /// `prompt-self-improvement` flag is on. Always exits 0.
        #[arg(long)]
        prompt_feedback: bool,
        /// Run in outbound-channel deny mode (#8454): refuse every Slack,
        /// Gmail, Notion and Google Chat MCP tool, for every caller.
        #[arg(long)]
        egress_guard: bool,
        /// Run in standing-rules mode (#10960): on `SessionStart` /
        /// `UserPromptSubmit`, inject the Architect's
        /// `local/standing-rules.md` into context. Architect sessions only.
        /// Always exits 0.
        #[arg(long)]
        standing_rules: bool,
        /// Run in turn-task mode (#11398): on `UserPromptSubmit`, stamp
        /// `Task: <id>@<MMDD>` from datg's `current` field. PM sessions only.
        /// Always exits 0.
        #[arg(long)]
        turn_task: bool,
        /// Run the minimal pm-guard in shadow mode (#11431): judge a
        /// `PreToolUse` call on parsed facts (rules 1-3, 5) and log each
        /// hit to `~/.trusty-mpm/guard/shadow.jsonl`. Rule 1 (trust-anchor
        /// writes) and a call it cannot judge are refused (#10690); rules
        /// 2, 3 and 5 only log. Always exits 0.
        #[arg(long)]
        pm_guard_shadow: bool,
        /// Run in completion-evidence mode (#10575): on `Stop`, warn when the
        /// final message claims completion with no evidence map or sets an
        /// invented size target. Warn-only; always exits 0.
        #[arg(long)]
        completion_evidence: bool,
        /// Run in prompt-capture mode (#9389): on `UserPromptSubmit`, store a
        /// human prompt in the `owner-profile` palace's `prompts` room. PM
        /// sessions only. Always exits 0.
        #[arg(long)]
        capture_prompt: bool,
    },
    /// Read back the prompt critiques `tm hook --prompt-feedback` captured
    /// (#7688).
    ///
    /// Why: the ledger is JSON Lines — the right storage, the wrong reading
    /// experience. This is the minimum surface that makes the capture usable.
    /// What: newest-first rows with `--session` / `--agent` / `--limit`, or
    /// per-agent-type counts with `--summary`.
    /// Test: `cli_parses_prompt_feedback`, `cli_parses_prompt_feedback_summary`.
    PromptFeedback(crate::commands::prompt_feedback_cli::PromptFeedbackArgs),
    /// Run one prompt through the PM headlessly and print the result (#9879).
    ///
    /// Like `claude -p`: deploys what `tm launch` deploys into the project's
    /// checkout, runs `claude -p` with the PM instructions, prints the final
    /// result on stdout and exits. Non-zero on any failure (124 on timeout).
    /// No tmux, no TTY, no session left behind.
    // #9879. Test: `cli_parses_prompt_with_text`, `cli_parses_prompt_defaults`.
    Prompt(crate::commands::prompt::PromptArgs),
    /// Bulk-read diversion worker (issue #6887).
    ///
    /// Why: a session that reads a 2000-line file pays for every line on its
    /// own expensive model. `tm hook --divert-check` blocks that read and names
    /// this command, which answers the question on a CHEAP model instead — the
    /// #6882 POC measured -45% cost and -54% output tokens for the swap.
    /// What: the `tm divert <action>` command group (currently `bulk-read`).
    /// Test: `cli_parses_divert_bulk_read` in `tests.rs`.
    Divert {
        /// Action to run.
        #[command(subcommand)]
        action: DivertAction,
    },
    /// Tool-output savings read side (#11033).
    ///
    /// Why: compress and opportunity rows were written but never shown.
    /// What: `tm savings status [--by tool|subagent] [--days N] [--json]`;
    /// `tm savings record read|build`, the summarizer reader's writer (#13629).
    /// Test: `cli_parses_savings_status`, `cli_parses_savings_record_read_and_build`.
    Savings {
        /// Action to run.
        #[command(subcommand)]
        action: SavingsAction,
    },
    /// Per-turn records: session, turn, task and tokens (#12897).
    ///
    /// Why: each PM turn and agent dispatch writes a row to
    /// `usage/turns/<day>.jsonl`; this is its reader.
    /// What: `tm turns [--session <id>] [--json] [--limit <n>]`, oldest first;
    /// a day whose rows were dropped at the cap is flagged UNDERCOUNTED.
    /// Test: `cli_parses_turns`.
    Turns(TurnsArgs),
    /// Native palace access and maintenance (#4837, #8352).
    ///
    /// USE `recall`, `remember` and `note` in every mpm session; MCP adapters
    /// are for non-mpm callers only. They call the same daemon
    /// methods the MCP tools do (`memory_recall`, `memory_remember`,
    /// `memory_note`) over its Unix socket, honour the session's own palace
    /// (`TRUSTY_MEMORY_PALACE`, then the committed pin, then the repo slug)
    /// with a `--palace` override, and print a stable envelope under `--json`.
    /// With the daemon down each exits non-zero naming the socket it dialled.
    ///
    /// Why: bulk-loading a directory of memory files into a palace is ETL —
    /// read file, map frontmatter onto drawer fields, write. Routing it
    /// through an agent cost 622k tokens for 120 files, because every tool
    /// round re-sends the agent's accumulated context. This group is the
    /// zero-inference path, and the prerequisite for issue #4834.
    /// What: the `tm memory <action>` command group — `recall`, `remember`,
    /// `note`, `forget` (#9340), `import` and `import-auto-memory`.
    /// Test: `cli_parses_memory_import*` in `memory_import_cli_tests.rs`;
    /// `cli_parses_memory_recall`, `cli_parses_memory_forget` in `tests.rs`.
    Memory {
        /// Action to run.
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Compress a piped command's stdout — the `tm hook` PreToolUse Bash
    /// command-rewrite spike's filter stage (issue #1956, Option 0).
    ///
    /// Why: `tm hook` rewrites a Bash tool call's command to
    /// `<original> | tm compress --tool "<effective tool name>"` (the tool
    /// name is derived from the wrapped command — e.g. `"cargo test"`,
    /// `"git diff"` — not a hardcoded `"bash"`, see
    /// `commands::hook_rewrite::effective_tool_name`) so Claude Code's own
    /// subprocess execution produces already-compressed output before the
    /// model ever sees the raw payload — see
    /// `docs/specs/tool-output-interception-seam.md` §Option 0.
    /// What: reads all of stdin, compresses it via
    /// `trusty_agents_common::compress::compress_tool_output_async_with_path`
    /// (hoisted from `trusty-agents` in issue #1959), logs a structured
    /// stats line, and writes the compressed text to stdout.
    /// #10973: with a command after `--`, runs it and compresses its stdout
    /// instead of reading stdin, exiting with the command's own status — the
    /// one-command shape an isolation worktree's classifier accepts.
    /// Test: `cli_parses_compress` plus `commands::compress`'s unit tests
    /// and the `tm_compress_pipe` integration test.
    Compress {
        /// Tool name used to select the compression filter (e.g. "cargo test").
        #[arg(long)]
        tool: String,
        /// #10973: the program and arguments to run; empty reads stdin.
        #[arg(last = true)]
        command: Vec<String>,
        /// #11507: the chain marker nonce; `--tool` is then the chain's step spec.
        #[arg(long, conflicts_with = "command")]
        chain: Option<String>,
        /// #11034: the subagent that made the call, or `main`; `tm hook` sets it.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Wait for a condition, in-turn, without blocking past the harness ceiling.
    ///
    /// Why (#5843): an agent has no sanctioned way to wait for a long-running
    /// background operation. Foreground `sleep` is rejected by the guards, and
    /// the harness auto-backgrounds a foreground call near ~120s — so an agent
    /// facing a 1h cold build ends its turn and loses the work. `tm wait` polls
    /// a CONDITION and returns before that ceiling, so the wait spans as many
    /// invocations as it needs while every invocation stays inside the ceiling.
    /// What: one invocation polls the condition every `--interval` seconds
    /// until it is met, the `--slice` ceiling is reached, or the hard
    /// `--timeout` budget (which SPANS re-runs, recorded in a state file keyed
    /// by the condition) is exhausted. The verb surface is the exit code plus
    /// one `tm-wait …` status line on stdout:
    ///
    ///   exit 0  status=met      — terminal, the condition holds.
    ///   exit 75 status=pending  — NOT terminal. Re-run the IDENTICAL command;
    ///                             the status line carries remaining budget.
    ///   exit 1  status=timeout  — terminal, the hard timeout was exhausted.
    ///   exit 2                  — usage error or an unrecoverable probe error.
    ///
    /// Test: `commands::wait::tests`; `cli_parses_wait_*` in
    /// `tests_behavior_a_tests.rs`.
    Wait(WaitArgs),
    /// Run a heavy build under a machine-wide build slot (#8261).
    ///
    /// Why: the machine-wide builder cap is enforced at the build command,
    /// not the dispatch; the `PreToolUse` hook rewrites heavy builds to this.
    /// What: waits (bounded by `builders.lease_wait_secs`) for a `flock` slot
    /// under `~/.trusty-mpm/build-slots/`, sets `CARGO_TARGET_DIR` to the
    /// slot's pool directory unless one is pinned, runs the command and exits
    /// with its status; exits 75 naming the holders when no slot frees.
    /// `tm build-lease where <bin>` prints the freshest built binary (#10835).
    /// Test: `tests/tm_build_lease.rs`.
    BuildLease(crate::commands::build_lease::BuildLeaseArgs),
    /// List the worktrees the machine-wide ledger records (#8994).
    ///
    /// Why: no machine-wide record of worktrees existed, so none could be
    /// counted or reclaimed on evidence.
    /// What: backfills `~/.trusty-mpm/worktrees.jsonl` from each registered
    /// project's `git worktree list`, records `removed` for a tree gone from
    /// disk and from git, measures every live tree (unless `--no-size`) and
    /// prints the count and GiB per project, each tree's PR, and the stale
    /// candidates — merged PR, or branch gone from origin with nothing
    /// unpushed (#8994 S2c). Daemon-less; deletes nothing.
    /// Test: `tm_worktrees_json_reports_count_and_gib_per_project`,
    /// `tm_worktrees_records_removed_for_a_tree_gone_from_disk_and_git`,
    /// `tm_worktrees_shows_the_pr_and_lists_stale_candidates`.
    Worktrees(crate::commands::worktrees::WorktreesArgs),
    /// Run the trusty-mpm daemon.
    Daemon {
        /// DEPRECATED, ignored (#6288 S3a): the daemon serves its Unix socket
        /// only and binds no TCP port. Accepted, with one deprecation log line,
        /// so a launchd plist that still passes `--addr` keeps starting the
        /// daemon rather than crash-looping it. #12267: kept through every
        /// 2.0.x release; removal waits for 3.0.0, after the `tm doctor --fix`
        /// plist migration (`launchd_addr_flag`) has shipped.
        #[arg(long, env = "TRUSTY_MPM_ADDR")]
        addr: Option<String>,
        /// DEPRECATED (issue #3330, ADR-0011 loopback-only doctrine): the
        /// daemon's secondary Tailscale listener has been removed —
        /// non-loopback ingress is exclusively `trusty-console`'s job (its
        /// own `--tailscale`/Funnel modes). The flag is kept in clap so old
        /// invocations get an actionable error at startup instead of a
        /// silently-ignored flag; `run_daemon` refuses to start when set.
        #[arg(long, env = "TRUSTY_MPM_TAILSCALE")]
        tailscale: bool,
        /// Run as an MCP server over stdio instead of the HTTP daemon.
        #[arg(long)]
        mcp: bool,
        /// Start even when a trusty-mpm launchd unit is registered but this
        /// process is NOT launchd-supervised (issue #4397, the bare-CLI
        /// counterpart of #2486's MCP-bridge `no_spawn` guard). Without this,
        /// `run_daemon` refuses to start in that hazardous state — it means a
        /// launchd unit exists and `launchctl kickstart`/`bootstrap` is the
        /// correct way to bring the daemon back, not a bare `tm daemon`.
        #[arg(long)]
        force: bool,
        /// Run as an isolated live-check sandbox (#9121): refuse to start when
        /// any variable outside a closed allowlist is set, when
        /// `TRUSTY_DATA_DIR_OVERRIDE` is unset, or when `$HOME` is the real
        /// home; never start the Telegram bot or read a credential tier.
        /// Launch it with the project's sandbox launcher (`env -i` +
        /// allowlist).
        #[arg(long)]
        sandbox: bool,
        /// Admit exactly one provider credential into the sandbox (#10721):
        /// `ANTHROPIC_API_KEY` or `OPENROUTER_API_KEY`, read once from the
        /// environment and then removed from it. Any other name, or the
        /// variable unset, refuses. The sandbox launcher's `--credential`
        /// sets it through `tm secrets exec`; requires `--sandbox`.
        #[arg(long, value_name = "NAME", requires = "sandbox")]
        sandbox_credential: Option<String>,
    },
    /// Run the unattended fleet supervisor (24/7 observer, #1206).
    ///
    /// Why: for overnight / unattended operation the fleet needs an always-on
    /// process that observes session health without a live caller, surfaces
    /// pending decisions, and exposes fleet metrics — all while making NO
    /// autonomy decisions itself.
    /// What: runs the supervisor loop, polling the managed-session store on an
    /// interval. #10356: it no longer auto-resumes; the daemon does. The poll
    /// cadence and classification toggle are read from env
    /// (`TRUSTY_MPM_SUPERVISOR_*`) but may be overridden by these flags. #6288:
    /// it binds no listener — each sweep's snapshot is published to
    /// `~/.trusty-mpm/supervisor-metrics.json`, which the daemon reads.
    /// Test: `cli_parses_supervisor`.
    Supervisor {
        /// Poll interval in seconds (overrides `TRUSTY_MPM_SUPERVISOR_INTERVAL`).
        #[arg(long)]
        interval: Option<u64>,
        /// Ignored since #10356: the daemon owns auto-resume. Set
        /// `TRUSTY_MPM_AUTO_RESUME` on the daemon or use the console toggle.
        /// Still accepted so an existing launchd plist keeps starting.
        #[arg(long)]
        auto_resume: bool,
        /// Disable idle-session activity classification (no LLM calls).
        #[arg(long)]
        no_classify: bool,
    },
    /// Launch a session with full setup: deploys instructions, agents, and
    /// skills, then starts Claude.
    ///
    /// This runs the full `prepare_session` deployment sequence (instructions,
    /// agents, skills, MCP config) into the project before starting or
    /// attaching to the session in the current terminal (behaves like running
    /// `claude-mpm`). `--detach` starts it and returns instead.
    ///
    /// A GitHub-backed project is provisioned into a managed clone. A local
    /// repository with no origin remote runs its session in the checkout
    /// itself — it is not refused.
    Launch {
        /// Project directory to launch in (defaults to the current directory).
        dir: Option<String>,
        /// Active output style id for this launch (HR-4). Overrides the
        /// `[style] active` config key. Bundled ids: `trusty-mpm` (default),
        /// `trusty-mpm-teacher`, `trusty-mpm-research`, `owner-plain`. An
        /// unknown id falls back to the default.
        #[arg(long)]
        style: Option<String>,
        /// Run this session in its own git worktree instead of the project's
        /// main checkout (#5274).
        ///
        /// By default a session launches in the project's own checkout: the PM
        /// works where you work, and only the agents it dispatches are isolated
        /// (governed separately by the project's `worktree` setting). Pass
        /// `--worktree` when you want THIS session provisioned into a protected
        /// managed clone plus a per-session worktree, leaving the live checkout
        /// untouched.
        #[arg(long)]
        worktree: bool,
        /// Arm the started `claude` for supervisor-twin mode (#8878).
        ///
        /// Needs the project in both `[supervisor] projects` and
        /// `[supervisor.twin] projects` of `~/.trusty-mpm/config.toml`, and
        /// `profile = "supervisor"` in its `.trusty-mpm.toml`. Refused on a
        /// reattach and for a checkout with no origin remote.
        #[arg(long)]
        twin: bool,
        /// Start the session in its own tmux session and return without
        /// attaching this terminal (#8406).
        ///
        /// Prints `session=<name> pane=<pane id>` on stdout. A session already
        /// running for the project is reported the same way, not restarted.
        #[arg(long)]
        detach: bool,
    },
    /// Start or attach to a session without running the deployment sequence.
    ///
    /// Unlike `launch`, this skips the framework-deployment sequence entirely —
    /// it does not deploy instructions, agents, or skills. It only starts the
    /// tmux-hosted session (idempotent: creates it when absent, attaches when it
    /// already exists) and hands the terminal over to it.
    Connect {
        /// Project directory to connect in (defaults to the current directory).
        dir: Option<String>,
    },
    /// Attach to an existing session by ID, name prefix, or project path.
    /// Opens the multipane TUI focused on the matched session (#6483).
    Attach {
        /// Session ID, name prefix, or project directory path.
        target: String,

        /// Print session JSON and exit (no TUI).
        #[arg(long)]
        json: bool,

        /// Open the single-pane coordinator chat instead of the multipane
        /// dashboard (#6483 opt-in).
        #[arg(long)]
        single_pane: bool,
    },
    /// Inspect or configure the token-use optimizer.
    Optimizer {
        /// Optimizer action to perform.
        #[command(subcommand)]
        action: OptimizerAction,
    },
    /// Set up and inspect the Architect, the one fleet supervisor per user.
    ///
    /// `init` creates the project, grants it the supervisor profile and
    /// starts tmux session `tm-architect`; `status` checks that setup;
    /// `relaunch` restarts the Architect's `claude` and binds it.
    // #8436, #9092. Test: `cli_parses_fleet_init`, `cli_parses_fleet_status`,
    // `cli_parses_fleet_relaunch`.
    Fleet {
        /// Fleet action to perform.
        #[command(subcommand)]
        action: FleetAction,
    },
    /// The Architect's deterministic commands: the poller and its readers.
    ///
    /// `poll`, `classify`, `input-state`, `quiet` and `self-ctx` replace the
    /// Architect's Python scripts with the same arguments and output. With
    /// no verb, `tm architect` is `tm architect up` plus attach.
    // #9822, #11364. Test: `cli_parses_architect_verbs`.
    Architect {
        /// Architect action to perform; none means `up` and attach.
        #[command(subcommand)]
        action: Option<ArchitectAction>,
    },
    /// Prove you are at the Studio, so the Architect may write trust anchors.
    ///
    /// `local` asks for Touch ID or the login password.
    // #8878 PR2a. Test: `cli_parses_presence_local`.
    Presence {
        /// Presence action to perform.
        #[command(subcommand)]
        action: PresenceAction,
    },
    /// The PM ledger: `init`, `add`, `update`, `close`, `batch`, `prune`, `show`.
    ///
    /// Writes go through the daemon; when it is down, this session's own
    /// store is written in-process under the same lock.
    // #9758. Test: `cli_parses_every_dbatg_verb`.
    Dbatg(DbatgArgs),
    /// The Architect IL schedule: `tm il config show|enroll|remove|set|diff|update|reset`.
    // #11001 (ADR-0077). Test: `cli_parses_every_il_config_verb`.
    Il {
        /// IL action to perform.
        #[command(subcommand)]
        action: IlAction,
    },
    /// The install's host paths: `tm paths show|set` (install.toml).
    ///
    /// `set` is owner-only: refused inside a Claude Code session or agent.
    // #11821 P6b. Test: `cli_parses_paths_show_and_set`.
    Paths {
        /// Paths action to perform.
        #[command(subcommand)]
        action: PathsAction,
    },
    /// Edit a dotenv file without printing a value: `set` and `keys`.
    ///
    /// Only the bound Architect may run either verb.
    // #8939. Test: `cli_parses_env_set_and_keys`.
    Env {
        /// Env-file action to perform.
        #[command(subcommand)]
        action: EnvAction,
    },
    /// Store project secrets and list key names: `set`, `list`, `remove`, `import`, `copy`, `assign`, `doctor`.
    /// No verb prints a value.
    ///
    /// The scope comes from the checkout's `origin` remote. A checkout with
    /// no `origin` sets `git config --local trusty.secrets.repo <owner>/<repo>`.
    // #7521. Test: `cli_parses_every_secrets_verb`.
    Secrets {
        /// Secrets action to perform.
        #[command(subcommand)]
        action: SecretsAction,
    },
    /// Install, update and inspect the runtime instructional content.
    ///
    /// `install --from` is offline; `update` fetches a `content-v*` release;
    /// `status` shows the source and the pinned tag and sha256.
    // #8378 PR-C. Test: `cli_parses_content_install_update_and_status`.
    Content {
        /// Content action to perform.
        #[command(subcommand)]
        action: ContentAction,
    },
    /// Copy closed Claude transcripts and prompt logs to the S3 archive.
    ///
    /// `run` uploads text only, with credentials removed; `run --dry-run`
    /// prints what it would upload.
    // #12739. Test: `cli_parses_archive_run_and_dry_run`.
    Archive {
        /// Archive action to perform.
        #[command(subcommand)]
        action: ArchiveAction,
    },
    /// Inspect the session overseer.
    Overseer {
        /// Overseer action to perform.
        #[command(subcommand)]
        action: OverseerAction,
    },
    /// Send a message to the cross-session coordinator / session manager.
    ///
    /// A message prefixed with `@session:` routes a command at that session;
    /// a plain message is answered by the session manager (or the legacy LLM
    /// chat assistant when the SM is disabled) with full session context.
    ///
    /// DOC-14 D0.2: `tm sm` and `tm session-manager` are visible aliases for
    /// `tm coordinator` — all reach the same code path. `coord` is a hidden alias.
    ///
    /// DOC-14 SM-STDIO (#1291): `tm sm serve --stdio` runs the SM JSON-RPC 2.0
    /// over STDIO adapter — the primary, API-first headless drive surface
    /// (`sm.chat`/`sm.goals.*`/`sm.sessions.*`/`sm.context.get`/`sm.health`). A
    /// plain `tm sm <message>` still chats; the `serve` subcommand is the adapter.
    #[command(
        visible_alias = "sm",
        visible_alias = "session-manager",
        alias = "coord"
    )]
    Coordinator {
        /// The message to send to the coordinator / session manager (omit when
        /// using the `serve` subcommand).
        message: Option<String>,
        /// Optional subcommand: `serve --stdio` runs the SM JSON-RPC stdio adapter.
        #[command(subcommand)]
        action: Option<CoordinatorAction>,
    },

    /// Inspect and probe workspace service daemons.
    ///
    /// Why: agents need a single canonical interface to answer "is trusty-search
    /// running?", "what port is it on?", "is it healthy?" without resorting to
    /// lsof/curl/ps. `tm services` reads the manifest at ~/.claude-mpm/services.yaml
    /// (or the embedded default when the file is absent) and probes each declared
    /// service on demand.
    /// What: eight subcommands (list, status, port, url, health, log, init, restart)
    /// with --json where applicable. Exit codes: 0=running/healthy, 1=down/unhealthy,
    /// 2=unknown service, per the spec.
    /// Test: `cli_parses_services_list`, `cli_parses_services_status`,
    /// `cli_parses_services_port`, `cli_parses_services_url`,
    /// `cli_parses_services_health`, `cli_parses_services_log`,
    /// `cli_parses_services_init`, `cli_parses_services_restart`.
    Services {
        /// Services action to perform.
        #[command(subcommand)]
        action: ServicesAction,
    },

    /// Recover from corrupt or inconsistent deploy state.
    ///
    /// Why: a crash between writing a content file and updating the manifest
    /// can leave stale `.tmp` orphans; a disk-full or interrupted write can
    /// leave the manifest itself corrupt. `tm repair` detects these conditions
    /// and offers targeted remediation without touching user-owned files.
    /// What: `tm repair deploy` removes stale `.tmp` orphans from
    /// `~/.claude/agents/` and `~/.claude/skills/`, validates both manifests,
    /// and prints actionable guidance when corruption is found. A `--force`
    /// flag resets a corrupt agent manifest to empty (which triggers a full
    /// re-deploy on the next `tm install`).
    /// Test: `cli_parses_repair_deploy`.
    Repair {
        /// Repair action to perform.
        #[command(subcommand)]
        action: RepairAction,
    },

    /// Manage the tm-managed `CLAUDE_CODE_OAUTH_TOKEN` store (issue #2246).
    ///
    /// Why: managed sessions run `claude` under a relocated `CLAUDE_CONFIG_DIR`
    /// (`~/.trusty-tools/trusty-mpm/claude-config/`). On macOS, Claude Code's
    /// primary OAuth login lives in the Keychain under an entry keyed by a
    /// hash of `CLAUDE_CONFIG_DIR` — so a `/login` run inside a managed
    /// session diverges from the login stored under the operator's default
    /// config dir, producing a "login successful" then immediately
    /// "not logged in" loop. `CLAUDE_CODE_OAUTH_TOKEN` bypasses the Keychain
    /// entirely; this command manages the tm-owned store the daemon injects
    /// it from. Get a token via `claude setup-token`, then store it here.
    /// What: `set-token` stores a token (0600) at
    /// `~/.trusty-tools/trusty-mpm/claude-code-oauth.token` — read from stdin
    /// by default, or `--token <val>` (avoid the latter in a shared shell
    /// history); `clear-token` removes it; `status` reports presence/absence
    /// of the stored token, the `CLAUDE_CODE_OAUTH_TOKEN`/`ANTHROPIC_API_KEY`
    /// env vars, and a best-effort on-disk credentials check — NEVER the
    /// token value itself.
    /// Test: `cli_parses_auth_set_token`, `cli_parses_auth_clear_token`,
    /// `cli_parses_auth_status`.
    Auth {
        /// Auth action to perform.
        #[command(subcommand)]
        action: AuthAction,
    },

    /// Sync and inspect the claude-mpm agent/skill catalog.
    ///
    /// Why: the session-manager MVP deploys agents and skills sourced from the
    /// authoritative claude-mpm repository; `tm catalog` keeps the local cache
    /// current and lets operators inspect what is available.
    /// What: `sync` fetches (or refreshes) the catalog under
    /// `~/.trusty-mpm/catalog/`; `ls` lists the cached agents and skills.
    /// Test: `cli_parses_catalog_sync`, `cli_parses_catalog_ls`.
    Catalog {
        /// Catalog action to perform.
        #[command(subcommand)]
        action: CatalogAction,
    },

    /// Pull skills from external git repositories into the user tier (#10184).
    ///
    /// What: `source add|list|remove` edits `[skills.sources.<name>]` in
    /// `~/.trusty-mpm/config.toml`; `sync` clones or refreshes every source
    /// into `~/.trusty-mpm/skills/`. Session prep also refreshes due sources.
    /// Test: `cli_parses_skills_source_add`, `cli_parses_skills_sync`.
    Skills {
        /// Skills action to perform.
        #[command(subcommand)]
        action: SkillsAction,
    },

    /// One-shot issue → branch → PR → close workflow (#1237).
    ///
    /// Why: packages the manual issue-resolution loop (validate the issue,
    /// branch off the default branch in an isolated worktree, drive an agent to
    /// implement it, post audit comments, open a PR that closes the issue on
    /// merge) into a single invocation. Reuses the session-manager managed-spawn
    /// path and the #842 driver agent/skill.
    /// What: validates `<issue#>` via the selected `[system]` backend (`gh`
    /// default; `jira`/`linear` are not-yet-supported stubs), posts any `--note`
    /// text as issue comments, derives a `<type>/<issue#>-<slug>` branch from the
    /// issue title/labels, and spawns a managed session whose task = "address
    /// issue #<n>: <title>" so the driver implements the change and opens the PR.
    /// Test: `cli_parses_ticket`, `cli_parses_ticket_with_system`,
    /// `cli_parses_ticket_with_notes` in `tests.rs`; orchestration logic in the
    /// `commands::ticket` unit tests.
    Ticket {
        /// Issue reference to resolve (e.g. `1232` or `#1232`).
        issue: String,
        /// Ticket backend: `gh` (default), `jira`, or `linear`.
        #[arg(default_value = "gh", value_enum)]
        system: crate::commands::ticket::system::TicketSystemKind,
        /// Note to post as an issue comment for the audit trail (repeatable).
        #[arg(long = "note", short = 'm')]
        notes: Vec<String>,
        /// Runtime backend for the spawned session: `claude-code` (default) or
        /// `tcode`.
        #[arg(long, default_value = "claude-code", value_enum)]
        runtime: trusty_mpm::runtime::RuntimeKind,
    },

    /// YAML-configurable issue state-management (labels/transitions/assignee).
    ///
    /// Why: externalizes the (formerly hardcoded) issue state machine — the
    /// label set, the allowed transitions, and the assignee model — into a YAML
    /// contract owned by trusty-mpm (#1246). The Unicorn Factory consumes these
    /// verbs by shelling out; the YAML is the portable shared contract. Every
    /// verb maps to a concrete GitHub label/assignee/comment mutation so issue
    /// state stays reconstructable from GitHub artifacts alone.
    /// What: a verb group (`seed-labels`, `transition`, `current`, `states`,
    /// `seed-config`, `repair`) over the selected `[system]` backend (`gh`
    /// default; `jira`/`linear` are not-yet-supported stubs). Config discovery:
    /// `--config` > `./issue-state.yaml` > `~/.trusty-tools/trusty-mpm/
    /// issue-state.yaml` > the embedded Unicorn Factory default.
    /// Test: `cli_parses_issue_*` in `tests.rs`; verb logic in the
    /// `commands::issue` submodule unit tests.
    Issue {
        /// Issue verb to run.
        #[command(subcommand)]
        cmd: IssueCmd,
        /// Ticket backend: `gh` (default), `jira`, or `linear`.
        #[arg(long, default_value = "gh", value_enum, global = true)]
        system: crate::commands::ticket::system::TicketSystemKind,
    },

    /// Deterministic pull-request gates: open a PR, merge one, or check the merge queue.
    ///
    /// Why (#6653): `version-control` assembles every `gh pr create` by hand
    /// and re-derives four mechanical judgments each time — is the nine-field
    /// body complete, is the attribution footer exact, were the shipped
    /// `--assignee @me --label trusty-mpm --label ws/<session>` defaults
    /// attached, and does this diff owe a changelog fragment. The merge-queue
    /// procedure is the same shape: a fixed decision table read out of three
    /// `gh` calls, where skipping one under time pressure is the failure mode.
    /// Both are prose in `tm-workflow.md` today; neither needs a model.
    /// What: `open` validates the body file against the nine-field contract
    /// (and the changelog gate, unless `--docs-only`) and refuses with exit 2,
    /// naming the failed check, BEFORE `gh` is spawned; `queue-check` prints
    /// one `MERGEABLE` / `BLOCKED: <reason>` line per open PR on a base branch
    /// and exits 1 when any is blocked; `merge` (#6808) re-validates the PR's
    /// own body and squash-merges from it, refusing with exit 1 on a draft, a
    /// `do-not-merge` label, a CHANGES_REQUESTED review, or a CONFLICTING
    /// merge state.
    /// Test: `cli_parses_pr_*` in `tests.rs`; the semantics live in
    /// `commands::pr`.
    Pr {
        /// PR verb to run.
        #[command(subcommand)]
        cmd: PrCmd,
    },

    /// Watch a board for label-routed issues and dispatch them autonomously.
    ///
    /// Why: `tm ticket <issue#>` executes ONE hand-named issue. `tm watch`
    /// complements it with a board-watch mode: discover every issue carrying a
    /// routing label (default `tm-agent`) and dispatch each into the SAME
    /// managed-session execution path so a team can drop the label on an issue
    /// and have it picked up. Routing is by LABEL, not assignee (no bot account
    /// exists). `poll` runs once (cron-friendly); `listen` polls on an interval
    /// until Ctrl-C.
    /// What: a `poll`/`listen` sub-subcommand group. Both default to DRY-RUN —
    /// they only spawn real work with the explicit `--execute` flag. `<project>`
    /// is an `owner/repo` or a name resolved via the `watch:` config section.
    /// Test: `cli_parses_watch_*` in `tests.rs`; logic in `commands::watch`.
    Watch {
        /// Watch mode to run (`poll` one-shot or `listen` loop).
        #[command(subcommand)]
        cmd: WatchCmd,
    },

    /// Register a repo alias for the standalone managed driver (DOC-24).
    ///
    /// Why: declares an alias→URL mapping without cloning so users can register
    /// their fleet cheaply and `tm load <alias>` lazily.
    /// What: `tm register <owner/repo> [alias]`. `owner/repo` is the primary
    /// form and GitHub is assumed, so `tm register bobmatnyc/trusty-tools`
    /// registers `https://github.com/bobmatnyc/trusty-tools`. A full URL is the
    /// alternative form and any host works there. With no alias, one is derived
    /// as hyphen-joined `owner-repo` (`bobmatnyc-trusty-tools`). The legacy
    /// `tm register <alias> <url>` order still works — whichever positional
    /// names a repo is taken as the repo (#4912). Browser paths into a repo
    /// (`.../tree/main`, `.../pull/123`) and relative paths are refused.
    /// Persists `{alias, url}` to `<root>/registry.json` and prints
    /// `registered <alias> → <url>`.
    /// Test: `register_args_tests.rs`; parsing in
    /// `register_owner_repo_does_not_fill_cli_url`.
    Register {
        /// Repo to register: `<owner>/<repo>` (GitHub assumed), or a full URL
        /// such as `https://github.com/<owner>/<repo>` or
        /// `git@github.com:<owner>/<repo>.git` for any host.
        ///
        /// #4912: this position also accepts the legacy alias-first form; the
        /// repo is detected by shape, so `tm register <alias> <url>` still works.
        // #10569: own id, so the value never lands in the global `Cli.url`.
        #[arg(id = "repo_spec", value_name = "URL")]
        url: String,
        /// Short alias identifier (e.g. `my-project`).
        ///
        /// Optional — defaults to `owner-repo` derived from the repo.
        alias: Option<String>,
        /// Overwrite an existing alias with a different URL.
        #[arg(long)]
        force: bool,
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here. The env var is
        /// read as tier-2 inside `resolve_managed_paths`; binding it to this
        /// arg would promote it to tier-1 (CLI-flag) and silently skip the
        /// config-file tier whenever the env var is set.
        #[arg(long)]
        root: Option<String>,
    },

    /// Interactive managed-session connector — list sessions and connect
    /// (#2311). Auto-prunes dead records; `--no-prune` for a read that
    /// changes nothing.
    ///
    /// Why: bare `tm ls` should do the most useful fleet action for the operator's
    /// current context. On a real terminal it opens the interactive session picker
    /// (the same numbered menu as bare `tm`, but scoped to the managed fleet), so
    /// resuming a session is one keystroke away. Piped, scripted, or `--json`
    /// invocations degrade to the same static, pipeable list as `tm sessions ls`,
    /// never blocking on stdin. The former top-level `tm ls` (the DOC-24 alias /
    /// project-registry list) now lives behind `--projects`/`-p`.
    /// What: with `--projects`/`-p`, prints the local-project + managed-fleet alias
    /// registry (`--json` = combined JSON, `--root` overrides the managed root).
    /// Without `--projects`, it is the session connector: a TTY with ≥1 session
    /// opens the picker; `--json`, `--all`, `--attached`/`-a`, a non-TTY, or 0
    /// sessions print the static table. `--source-id`/`--current`/`--all` mirror
    /// `tm sessions ls`.
    /// Test: `cli_parses_ls_connector_bare`, `cli_parses_ls_projects`,
    /// `cli_parses_ls_projects_short`, `cli_parses_ls_json`, `cli_parses_ls_current`,
    /// `cli_ls_source_id_and_current_conflict`, `cli_parses_ls_terms_*`,
    /// `cli_parses_ls_attached_short`, `cli_parses_ls_attached_long`.
    #[command(name = "ls")]
    Ls {
        /// Sort keyword and/or filter term(s) (session mode only; ignored with
        /// `--projects`).
        ///
        /// Grammar: `tm ls [recent|alpha] [filter-word...]`. If the FIRST word
        /// case-insensitively equals `recent` or `alpha`, it selects the sort
        /// order (`recent` = most-recently-active first, the default; `alpha` =
        /// alphabetical by session name) and every remaining word (joined with a
        /// single space) becomes a case-insensitive substring filter matched
        /// against the id, name, project (source_id), state, and task columns.
        /// If the first word is NOT one of those two keywords, the sort stays
        /// `recent` and ALL words become the filter term. Examples: `tm ls`,
        /// `tm ls alpha`, `tm ls recent api`, `tm ls api` (same as
        /// `recent api`), `tm ls alpha api`. No effect on `--json` output (raw
        /// daemon response is always complete, matching `--all`).
        #[arg(value_name = "SORT|FILTER", num_args = 0..)]
        terms: Vec<String>,
        /// Show the repo-alias / project registry instead of managed sessions.
        ///
        /// Why (#2311): preserves the pre-connector top-level `tm ls` behavior —
        /// the DOC-24 local-project + managed-fleet alias list — as an explicit,
        /// discoverable opt-in now that bare `tm ls` is the session connector.
        /// With `--projects`, `--json` prints the combined alias JSON and `--root`
        /// selects the managed root; the session flags below are ignored.
        #[arg(long, short = 'p')]
        projects: bool,
        /// Output as JSON. With `--projects`: the combined alias JSON array.
        /// Without `--projects`: the raw daemon managed-session JSON (byte-for-byte
        /// passthrough), forcing static output even on a TTY.
        #[arg(long)]
        json: bool,
        /// Filter sessions to this `owner/repo` slug (session mode only).
        ///
        /// Passed to the daemon as `?source_id=`; mirrors `tm sessions ls`.
        #[arg(long)]
        source_id: Option<String>,
        /// Derive `source_id` from the cwd's git remote (session mode only).
        ///
        /// Mutually exclusive with `--source-id`; passing both is a parse error.
        #[arg(long, conflicts_with = "source_id")]
        current: bool,
        /// Include decommissioned (#1809), dead (#4994), and deleted-slot
        /// (#5952) rows (session mode only).
        ///
        /// Forces static output (the full forensic list is not a connect target).
        /// Note: the short `-a` is `--attached`, NOT this flag — `--all` is
        /// long-only and always has been.
        #[arg(long)]
        all: bool,
        /// List ONLY sessions with a tmux client attached right now (session
        /// mode only).
        ///
        /// Why: "which sessions am I actually looking at?" is a different
        /// question from "which sessions are running". A session can be live —
        /// its tmux entity exists and the daemon reports `active` — with nobody
        /// connected to it; `-a` keeps only the ones a client is attached to.
        /// The signal is the daemon's per-session `attached` flag, which comes
        /// from tmux's own `#{session_attached}` (see
        /// `session_manager::driver::TmuxDriver::attached_session_names`), not
        /// from the lifecycle `state` word.
        /// What: forces static output for the same reason `--all` does — a
        /// session you already have a client on is the one target where the
        /// picker's "connect" action is a no-op, so `-a` is a listing question,
        /// not a connect one. Matching zero sessions prints `no attached
        /// sessions` and exits 0. No effect on `--json` (raw daemon response is
        /// always complete, matching `--all` and the filter terms) or on
        /// `--projects` (the alias registry has no sessions).
        /// Test: `cli_parses_ls_attached_short`, `cli_parses_ls_attached_long`,
        /// `filter_attached_*`, `ls_connector_should_show_picker_attached_static`.
        #[arg(long, short = 'a')]
        attached: bool,
        /// Do NOT auto-prune dead records on this listing (session mode only,
        /// #5950).
        ///
        /// Every listing decommissions confirmed-dead records by default
        /// (#4702) — records whose workspace is gone, never a live session.
        /// This flag turns that off for one invocation, making the listing a
        /// pure read: no decommission call, no confirmation-marker write, no
        /// prune notice. Dead rows the sweep would have hidden stay visible,
        /// because nothing classified them.
        #[arg(long)]
        no_prune: bool,
        /// Print the static table instead of opening the session TUI (#7224).
        ///
        /// Why: on a terminal, bare `tm ls` opens a full-screen, resize-aware
        /// session TUI. That is the right default for connecting, and the wrong
        /// one when the answer is meant to be READ — scrolled back to, copied
        /// out of, or pasted into a ticket. A piped invocation already gets the
        /// table; this is the same escape hatch for an interactive one.
        /// What: forces the identical static output a non-TTY invocation
        /// produces — the same renderer, byte for byte, not a second formatting
        /// path. No effect with `--projects` (the alias registry has no TUI).
        /// Test: `cli_parses_ls_plain`,
        /// `ls_connector_should_show_picker_plain_static`,
        /// `plain_and_non_tty_reach_the_same_static_renderer`.
        #[arg(long)]
        plain: bool,
        /// Override the managed root (default: `~/.trusty-mpm`). `--projects` only.
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Find a session by NAME, filtering as you type — `tm f [pattern]`.
    ///
    /// Why: `tm ls <term>` is a one-shot filter over every visible column, so a
    /// wrong guess means retyping the whole command, and a task description
    /// mentioning "api" pads the answer to "which sessions are CALLED
    /// api-something". `tm f` keeps the list on screen and narrows it per
    /// keystroke against the NAME only, which is the lookup an operator with
    /// ~90 sessions runs constantly. `tm ls` is unchanged — it stays the
    /// one-shot, pipeable listing.
    /// What: opens the type-to-filter picker. `[pattern]` seeds the filter box;
    /// typing narrows, Up/Down select, Enter opens the highlighted session (the
    /// same resume path the numbered picker uses), Esc cancels, Backspace edits,
    /// Ctrl-U clears. Matching is case-insensitive substring on the name.
    /// Piped, `--json`, `--all`, or `TERM=dumb` never enter raw mode: they print
    /// the same static filtered table `tm ls` would.
    /// Test: `cli_parses_f_pattern`, `cli_parses_f_multi_word_pattern`,
    /// `cli_parses_f_bare_is_allowed`, `cli_parses_f_json`,
    /// `cli_f_source_id_and_current_conflict`; the fallback gate by
    /// `interactive_filter_allowed_*`.
    #[command(name = "f")]
    F(FindArgs),

    /// Clone or refresh the managed workspace for a registered alias (DOC-24).
    ///
    /// Why: `load` is the idempotent step that materializes a registered alias
    /// into a fully-configured project directory.
    /// What: clones the repo (or fast-forward-pulls if it exists), runs
    /// `prepare_session`, writes the managed marker, and prints the repo path.
    /// Test: `cli_parses_load_standalone`.
    Load {
        /// Registered alias to load.
        alias: String,
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Start a session for a GitHub repo (`<owner>/<repo>`) or a managed alias.
    ///
    /// Why (#4990): `tm run` accepted only a DOC-24 registry alias, so starting
    /// work on a repo that was neither registered nor already cloned had no
    /// entry point. `tm run <owner>/<repo>` is that cold start, and it lands on
    /// the DAEMON-MANAGED system (ADR-0030): the checkout goes to
    /// `~/trusty-mpm-projects/<owner>/<repo>`, and the session is a real
    /// `SessionRecord` with a tmux pane that shows up in `tm ls` and
    /// `tm sessions` — not a blocking foreground `claude`.
    /// What: a positional naming a repo (`<owner>/<repo>` with GitHub assumed,
    /// or a full URL for any host — classified by the same predicate
    /// `tm register` uses) clones or verifies the managed checkout, then hands
    /// off to the `tm launch` path. A positional naming a registered alias
    /// keeps the unchanged standalone behaviour: load if needed, check
    /// credentials, spawn `claude` with inherited stdio and
    /// `CLAUDE_CONFIG_DIR=<root>/claude-config`.
    ///
    /// Reusing an existing managed checkout FAILS LOUD when its `origin` names
    /// a different repository — trusty-mpm never re-points a remote. A DIRTY
    /// checkout is not an error: the fast-forward is skipped, a warning naming
    /// the path and what is uncommitted is printed, and the session starts
    /// anyway. Its branch is cut from a freshly-fetched
    /// `origin/<default-branch>`, so it does not inherit the checkout's state.
    ///
    /// `--root` applies to the alias form only. The managed checkout's location
    /// is set by `TRUSTY_MPM_REPOS_ROOT` / `TRUSTY_MPM_WORKSPACE_ROOT`.
    /// Test: `cli_parses_run_standalone`, `run_target_tests.rs`.
    Run {
        /// `<owner>/<repo>` (GitHub assumed), a full repository URL, or a
        /// registered alias (see `tm ls --projects`).
        target: String,
        /// Optional initial task to pre-seed (currently unused by MVP).
        #[arg(long)]
        task: Option<String>,
        /// Override the managed root (default: `~/.trusty-mpm`). ALIAS FORM ONLY.
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// With an `<owner>/<repo>` target this root is not consulted — the
        /// managed checkout lives under `TRUSTY_MPM_REPOS_ROOT` /
        /// `TRUSTY_MPM_WORKSPACE_ROOT` instead — so passing it there warns
        /// rather than being silently ignored.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Print the stable repo path for a loaded alias (DOC-24 IDE-attach).
    ///
    /// Why: `tm path <alias>` lets IDEs, scripts, or `cd $(tm path <alias>)`
    /// open the project directory without running a session.
    /// What: prints the absolute path to `<root>/projects/<alias>/repo/`
    /// when the alias is loaded.
    /// Test: `cli_parses_path_standalone`, `cli_pat_prefix_resolves_to_path_11821`.
    // #11821: `paths` made `pat` ambiguous; the alias keeps `tm pat <alias>`.
    #[command(alias = "pat")]
    Path {
        /// Registered and loaded alias.
        alias: String,
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Print a shell wrapper so `tm run <alias>` leaves you in that repo.
    ///
    /// Why: `tm run <alias>` launches a session in the alias's repo directory,
    /// but a child process cannot change its parent shell's cwd — so when the
    /// session exits the shell is still where it started and a later bare `tm`
    /// re-detects the wrong project. Only a function sourced into the shell can
    /// fix that, so `tm` prints one.
    /// What: writes a `tm` wrapper function to stdout. The user installs it
    /// themselves — `eval "$(tm shell-init zsh)"` in `~/.zshrc`, or
    /// `tm shell-init fish | source` in `config.fish`. This command NEVER
    /// writes to a shell rc file, and nothing else in trusty-mpm does either.
    /// Test: `cli_parses_shell_init`.
    ShellInit {
        /// Shell dialect to emit (`zsh`, `bash`, or `fish`).
        #[arg(value_enum)]
        shell: ShellArg,
    },

    /// One-time keychain login for managed `tm run` sessions (WI-10, DOC-24).
    ///
    /// Why: `CLAUDE_CONFIG_DIR` relocates the macOS Keychain entry used for
    /// Claude Max/Pro OAuth (A9). A fresh managed `claude-config/` has no
    /// keychain entry, so `tm run` reports "Not logged in". `tm login` runs
    /// `claude auth login` under the tm-global `CLAUDE_CONFIG_DIR` so the
    /// OAuth flow creates a keychain entry for that path. This is a one-time
    /// setup — the entry persists across sessions on this machine.
    /// What: ensures the tm-global config dir exists, spawns
    /// `claude auth login` with `CLAUDE_CONFIG_DIR=<root>/claude-config`
    /// and inherited stdio, prints guidance before/after the OAuth flow.
    /// Alternative: set `ANTHROPIC_API_KEY` to use the API-key+`--bare` path
    /// instead (for CI/automation, no login required).
    /// Test: `cli_parses_login_standalone`.
    Login {
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Precedence: this flag > `TRUSTY_MPM_ROOT` env var >
        /// `[standalone] root` in `$XDG_CONFIG_HOME/trusty-mpm/config.toml` >
        /// default `~/.trusty-mpm`.
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Remove a managed alias: deregister and delete its project dir (DOC-24).
    ///
    /// Why: completes the lifecycle — operators need a clean teardown verb that
    /// removes the cloned repo and registry entry without touching the shared
    /// CLAUDE_CONFIG_DIR (which is shared across all aliases).
    /// What: deregisters `<alias>` from `registry.json` and removes
    /// `<root>/projects/<alias>/`. The shared `<root>/claude-config/` is
    /// untouched. Errors clearly if the alias is unknown.
    /// Test: `cli_parses_rm_standalone`.
    #[command(name = "rm")]
    Rm {
        /// Registered alias to remove.
        alias: String,
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Refresh a loaded alias — pull latest and re-deploy managed config (DOC-24).
    ///
    /// Why: operators need a way to bring a loaded project up to date without
    /// re-running `tm rm && tm load`. `tm update` is the idempotent refresh verb.
    /// What: for each target alias, runs `git pull --ff-only` on its repo then
    /// re-runs the same managed-config deploy as `load` (idempotent). With no
    /// alias, updates ALL registered aliases whose project dir exists (loaded).
    /// If the alias is registered but not yet loaded, errors with a hint to run
    /// `tm load <alias>` first.
    /// Test: `cli_parses_update_standalone`, `cli_parses_update_all_standalone`.
    Update {
        /// Registered alias to update; omit to update all loaded aliases.
        alias: Option<String>,
        /// Override the managed root (default: `~/.trusty-mpm`).
        ///
        /// Note: do NOT use `env = "TRUSTY_MPM_ROOT"` here — see `Register`.
        #[arg(long)]
        root: Option<String>,
    },

    /// Manage SESSCTL control-plane sessions (WI-2 #1593).
    ///
    /// Why: the Phase-2 implementation replaces the flat `sessctl-run` command
    /// with a proper subcommand group that mirrors the daemon HTTP API surface
    /// (`run`, `connect`, `stop`, `auth`, `list`).
    /// What: dispatches to daemon HTTP endpoints under
    /// `/api/v1/control/sessions/*`.
    /// Test: `cli_parses_sessctl_run`, `cli_parses_sessctl_connect`,
    /// `cli_parses_sessctl_stop`, `cli_parses_sessctl_auth`,
    /// `cli_parses_sessctl_list` in `tests.rs`.
    #[command(name = "sessctl")]
    Sessctl {
        /// SESSCTL action to perform.
        #[command(subcommand)]
        action: SessctlAction,
    },

    /// Standalone metaharness — PM + sub-agent delegation without the daemon (#1045).
    ///
    /// Why: the M1 POC (issue #1045) builds a self-contained metaharness that
    /// boots without the trusty-mpm daemon, driving a REAL Claude Code (`claude`
    /// CLI) session through trusty-mpm's existing launch machinery (#1049/#1051).
    /// The `meta` command group is the operator entry point for that harness.
    /// `meta run --project <dir>` deploys the custom instructions (agents, skills,
    /// CLAUDE.md, PM prompt, MCP) and launches a real `claude` tmux session rooted
    /// at that directory; `meta run --demo` additionally attaches a bundled task,
    /// polls for the session to exit, and verifies the demo artifact.
    /// What: a `run` sub-subcommand that accepts `--demo` (attach + verify the
    /// bundled demo task), `--project <PATH>` (the working directory the harness
    /// operates in), `--no-provision` (a current no-op reserving the future
    /// provisioned/clone seam — the POC always uses the local dir in place), and
    /// `--timeout-secs <N>` (session-exit poll budget).
    /// Test: `cli_parses_meta_run`, `cli_parses_meta_run_demo`,
    /// `cli_parses_meta_run_project`, `cli_parses_meta_run_no_provision`,
    /// `cli_parses_meta_run_timeout`, `cli_meta_requires_action` in `tests.rs`.
    Meta {
        /// Metaharness action to run.
        #[command(subcommand)]
        action: MetaAction,
    },

    /// Read Claude Code statusLine JSON from stdin and print one compact line.
    ///
    /// Why: Claude Code's `statusLine` hook calls this command on every render
    /// cycle; this handler parses the hook JSON and emits one compact segment
    /// string for the status bar. `--help` also names the stdin fields the
    /// `💸` segment reads (#7907).
    /// What: reads a JSON object from stdin and renders
    /// `TM <ver> ● | <project> ⎇ <branch> | @<gh> | ✻<account> | <model> |
    /// ctx% | <cost> | <usage> | <savings>`, then exits 0. Missing or invalid
    /// fields degrade gracefully. `●` marks a reachable daemon; the account is
    /// the Claude Code login, read from `.claude.json` since the stdin payload
    /// does not carry it (#6304). Stdin fields read: `session_id`,
    /// `context_window.total_input_tokens`. `session_id` is required -- it is
    /// the `💸` segment's ledger fold key, and the segment renders that
    /// session's latest savings row over the mean of its rows (#8063).
    /// `context_window.total_input_tokens` is optional -- it feeds the `ctx%`
    /// compaction tracker and the session share `tm commit-trailers` reports,
    /// and since #8063 moves no `💸` figure. Example payload that reproduces
    /// a non-empty `💸` segment
    /// against an existing ledger (replace `<id>` with a `session_id` that
    /// already has ledger rows):
    /// `echo '{"session_id":"<id>","context_window":{"total_input_tokens":50000}}' | tm statusline`.
    /// Test: `statusline_help_names_every_savings_stdin_field` in `tests.rs`.
    // #7907: names the stdin fields that key the 💸 segment's ledger lookup,
    // so a verifier can build a synthetic payload from `--help` alone.
    Statusline,

    /// Print the curated highlights of the installed trusty-mpm release.
    ///
    /// Each feature is a few lines and ends with the command to try. When this
    /// release has no highlights file, the newest earlier one is shown.
    /// `tm doctor` points here once per release (#11003).
    WhatsNew,

    /// Print this session's commit-stats trailers, or splice them into a
    /// commit message file (#7074).
    ///
    /// Why: the bundled `prepare-commit-msg` hook calls this so a commit made
    /// in a tm session carries the session's tokens in and out, its savings
    /// percentage, and its model id beside the attribution footer. Every value
    /// is read at commit time from the stores the statusline render already
    /// writes; this command adds no writer of its own.
    /// What: with `--message-file`, splices the trailers into that file where
    /// git will parse them (above a trailing comment block, above a `--verbose`
    /// scissors line, and never twice). Without it, prints them to stdout.
    /// Exits 0 on every path, including when there is nothing to stamp.
    /// Test: `cli_parses_commit_trailers`.
    CommitTrailers(CommitTrailersArgs),

    /// Preview the launch banner in the current terminal without starting Claude.
    ///
    /// Why: operators and developers need a way to eyeball the colored robot
    /// art, TRUSTY wordmark, and rich welcome panel without running a full
    /// `tm launch` session. The `--reconnecting` flag renders the alternate
    /// reconnect variant (same banner but with the reconnecting status row).
    /// What: renders the robot splash (without the full-screen clear, so
    /// scrollback is preserved) followed by the info-box welcome panel (without
    /// the 1-second sleep). Service/daemon data reflects the current environment
    /// — graceful when the daemon is not running.
    ///
    /// Banner art override (precedence: env var > persistent file > built-in default):
    ///   • `TRUSTY_MPM_BANNER_FILE=<path>` — one-shot override via env var.
    ///   • `~/.trusty-mpm/banner.txt` — persistent user-editable file (seeded
    ///     from the embedded default on first run; edit freely).
    ///
    /// Test: `cli_parses_banner`, `cli_parses_banner_reconnecting` in `tests.rs`.
    Banner {
        /// Preview the reconnect variant (shows the "reconnecting" status row).
        #[arg(long)]
        reconnecting: bool,
    },

    /// Register user-level MCP servers into tm's OWN tm-owned CLAUDE_CONFIG_DIR.
    ///
    /// Why: stock `claude mcp add` cannot target tm's managed config dir, so there
    /// was no ergonomic way to add an MCP server that EVERY tm-managed session
    /// sees. `tm mcp` edits the top-level `mcpServers` map of that dir's
    /// `.claude.json` — the true "available in all your projects" USER scope. This
    /// command is inherently user-scope; there is deliberately no `--scope` flag.
    /// What: `add`/`remove`/`list`/`get` subcommands. By default they target the
    /// daemon-managed config dir (`~/.trusty-tools/trusty-mpm/claude-config/`);
    /// `--root <path>` switches to the standalone dir via the same precedence
    /// chain `tm register`/`tm ls` use (`--root` > `TRUSTY_MPM_ROOT` >
    /// `[standalone] root` config > `~/.trusty-mpm`).
    /// Test: `cli_parses_mcp_*` in `tests.rs`; logic in `commands::mcp`.
    Mcp {
        /// MCP server registry action.
        #[command(subcommand)]
        cmd: McpCmd,
    },

    /// Manage inference provider configuration (API keys) — the universal
    /// `config keys set/list/test/unset` surface shared by every trusty-*
    /// binary (epic #2400 Wave 1, #2405).
    ///
    /// Boundary note: this is the inference-provider credential store, distinct
    /// from tm's MCP-native `config_read`/`config_write` daemon config tools —
    /// different domain, deliberately not merged.
    Config(trusty_common::inference::config::ConfigCommand),

    /// Catch-all for a leading token that names no subcommand (#6441).
    ///
    /// Why: `tm https://github.com/<owner>/<repo>` and `tm <owner>/<repo>`
    /// should provision and run the repo in ONE command, and clap has no way
    /// to express "a positional, but only when it matches no subcommand"
    /// except this variant. Adding a plain top-level positional instead would
    /// make every subcommand name ambiguous with it.
    /// What: clap collects the unrecognized token and everything after it.
    /// `commands::run_target::classify_bare_with_account` then decides which of two
    /// outcomes it gets, and the gate is deliberately narrow: only a token
    /// [`crate::commands::register_args::looks_like_repo`] accepts becomes a
    /// managed run. Everything else — a typo like `tm statuss` — falls back to
    /// clap's usage error plus the workspace "did you mean?" hint, exactly as
    /// it did before this variant existed. Without that gate a typo would
    /// become a registry-alias lookup and report the wrong problem.
    ///
    /// This is POST-parse, so `--url` / `TRUSTY_MPM_URL` still bind normally.
    /// An exact or unambiguously-inferred subcommand name always wins over this
    /// arm; `infer_subcommands` is matched first.
    /// Test: `cli_parses_bare_github_url`, `cli_parses_bare_owner_repo`,
    /// `cli_bare_infers_abbreviated_subcommand_over_external`,
    /// `cli_bare_unknown_subcommand_is_not_a_repo`.
    #[command(external_subcommand)]
    External(Vec<String>),
}

/// Post-report local actions for `tm doctor`.
///
/// Why: `tm doctor` grew a second and third opt-in action (#4604), and passing
/// each as its own `Command::Doctor` field made every match arm and every
/// caller signature widen in step. One flattened struct keeps the dispatch a
/// single binding and gives the actions a place to be documented together.
/// What: a clap `Args` group; every field is opt-in and defaults to off, so a
/// bare `tm doctor` is unchanged and READ-ONLY. The `repair` arg group holds
/// the two flags that select a repair (`--fix`, `--fix-skills`) so
/// `--include-frozen` can require either one without duplicating the check.
/// The `writes` group holds the flags whose destructive half DEFAULTS TO A
/// PREVIEW (`--fix`, `--fix-skills`, `--fix-agents`, `--fix-launchd-secrets`,
/// `--rotate-deps`, `--quarantine-mcp`) so `--yes` can promote any of them without naming each.
/// Test: `cli_parses_doctor`, `cli_parses_doctor_prune_stale_skills`,
/// `cli_parses_doctor_fix_skills`, `cli_parses_doctor_fix`,
/// `cli_parses_doctor_quarantine_mcp`,
/// `cli_rejects_doctor_yes_without_a_write_action`.
#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
#[command(group(
    clap::ArgGroup::new("repair")
        .args(["fix", "fix_skills"])
        .multiple(true)
        .required(false)
))]
#[command(group(
    clap::ArgGroup::new("writes")
        .args(["fix", "fix_skills", "fix_agents", "fix_launchd_secrets", "rotate_deps", "quarantine_mcp"])
        .multiple(true)
        .required(false)
))]
pub struct DoctorFlags {
    /// Hidden manual escape hatch: force-remove stale pre-rename
    /// `~/.claude/skills/mpm-*` directories.
    ///
    /// Why: the mpm-*→tm-* skill rename (#1905) left orphaned `mpm-*`
    /// skill directories deployed before the rename in place —
    /// `skill_deployer::deploy_skills` never deletes a skill's old
    /// directory when it is renamed. Normally this is cleaned up
    /// automatically and silently by the one-time
    /// [`trusty_mpm::core::stale_skills::run_stale_mpm_skills_migration_once`]
    /// migration on `tm` startup, so this flag exists only as a manual
    /// troubleshooting hatch (e.g. re-running after the migration marker
    /// was somehow cleared) — hidden from `--help` because it is not
    /// part of normal operation.
    /// What: after printing the diagnostic report, scans
    /// `~/.claude/skills/` for trusty-mpm's own frozen pre-rename skill
    /// names (never an unrelated `mpm-*` skill from another tool) and
    /// deletes each one found, printing what was removed.
    #[arg(long, hide = true)]
    pub prune_stale_skills: bool,

    /// Redeploy skills that have drifted from this binary's bundled assets,
    /// and sweep the project tier of stranded bundled copies. DRY RUN unless
    /// `--yes`.
    ///
    /// Why (#4604): detection alone leaves the operator with no remedy for
    /// the one state `tm install` structurally cannot fix — a FROZEN
    /// (hand-edited) skill, which the deployer deliberately skips and which
    /// can therefore stay stale forever with no other signal.
    /// What: audits every deploy tier, backs up each file it is about to
    /// overwrite under `~/.trusty-mpm/backup-doctor-remediation-<ts>/`,
    /// rewrites it from the bundled asset, then RE-READS it to confirm the
    /// repair took. Frozen skills are reported and left alone unless
    /// `--include-frozen` is also passed. It never touches worktrees — those
    /// checks stay report-only.
    ///
    /// Since #6586 it also sweeps the project tier of bundled skill copies an
    /// older binary stranded under `<project>/.claude/skills`. That sweep is
    /// the one thing here that DELETES, and it acts only on positive evidence:
    /// a copy the tier's own deploy ledger records and every file under which
    /// still matches the recorded checksum. Anything else is refused — a
    /// hand-edit anywhere in the subtree included — every removal is backed up
    /// whole first, and `--fix` does not run it.
    ///
    /// `--include-frozen` does not override that refusal in the SAME run, and
    /// it does not preserve it across runs either: passing it overwrites the
    /// hand-edited file from the bundled asset and re-stamps the ledger
    /// checksum, so the subtree the edit was protecting becomes removable on
    /// the next sweep. The backup of that overwrite is what the edit survives
    /// in.
    ///
    /// #6620: BOTH halves answer to `--yes`. On this flag alone the command
    /// writes NOTHING — no skill file, no ledger entry, no backup directory —
    /// and prints what each half would do; `--yes` applies both. The halves
    /// used to be gated separately, so a bare `--fix-skills` printed the
    /// sweep's "dry run" line and then rewrote files and created a backup root
    /// in the same invocation. A copy the sweep is removing is still reported
    /// skipped by the redeploy rather than refreshed, so the two halves never
    /// work against each other.
    #[arg(long)]
    pub fix_skills: bool,

    /// Sweep the project tier of stranded bundled AGENT copies, and the shared
    /// agent dir of orphans the bundle dropped. DRY RUN unless `--yes`.
    ///
    /// Why (#6649, owner ruling 2026-09-02): the `asset_tier` probe reports a
    /// tm-owned agent in a project's own `.claude/agents/` and, being
    /// read-only, leaves it there. For agents the project tier OUTRANKS the
    /// canonical one, so that copy is not merely stale — it is the copy that
    /// loads (#4408). `--fix-skills` gave the other kind an operator-driven,
    /// previewable remedy; this is the same remedy for agents.
    /// What: removes ONLY a copy this tier's own `.trusty-mpm-manifest.json`
    /// records as tm's, with a framework-owned origin, whose bytes still match
    /// the recorded checksum. Everything else is REFUSED and reported: a
    /// bundled-named DIRECTORY, an untracked file, a ledger entry the operator
    /// owns, and a copy hand-edited after deployment. Every removal is backed
    /// up first under `~/.trusty-mpm/backup-doctor-remediation-<ts>/` and
    /// confirmed by re-reading disk. It never touches the operator's
    /// `~/.claude/agents`, and `--fix` does not run it.
    /// #8992: it then sweeps the shared canonical deploy dir for ORPHANS —
    /// agent files the current bundle no longer ships — under the same
    /// ledger/origin/checksum rule (`core::agent_orphans`), refusing the whole
    /// dir on a missing or corrupt ledger. Never run at launch or deploy.
    #[arg(long)]
    pub fix_agents: bool,

    /// Run ONLY the LaunchAgent credential strip (`launchd_secrets`). DRY RUN
    /// unless `--yes`.
    ///
    /// Why (#8236): `--fix` runs every repair class machine-wide, so there was
    /// no way to fix one credential exposure without the other writes.
    /// What: migrates each registry-mapped plist credential into the store
    /// when the store holds nothing for it, confirms it by byte-equal
    /// read-back, and strips only the confirmed keys. A store that already
    /// holds the same value counts as imported with no write; a store that
    /// holds a DIFFERENT value is never overwritten, and that key stays in the
    /// plist. Then tightens every regular-file `com.trusty.*.plist` wider than
    /// `0600` to `0600`, including one that holds no credential; a symlink is
    /// never touched. Writes nothing without `--yes`. Prints key names and
    /// outcomes, never a value. No other repair runs. A running daemon keeps
    /// its old environment until `launchctl bootout` and `launchctl bootstrap`
    /// reload the unit; `launchctl kickstart -k` does not.
    #[arg(long)]
    pub fix_launchd_secrets: bool,

    /// Rotate every oversized cargo `debug/` aside. DRY RUN unless `--yes`.
    ///
    /// Why (#10212): builds outside `tm build-lease` grow the shared target's
    /// `debug/deps` with nothing to bound it, and an 844,490-entry one stalled
    /// syspolicyd on every exec. Only an explicit operator act rotates the
    /// shared dir (Architect ruling Q3a).
    /// What: for each shared target and builder slot the `deps_budget` row
    /// warns on, renames `debug/` aside while no build holds a cargo lock in
    /// that target, and waits while the old tree is deleted; a held lock is
    /// refused and named. A builder slot is also rotated only while this pass
    /// holds its `tm build-lease` lease. A shared target has no lease, so only
    /// its cargo locks guard it: run this when no unleased build is between
    /// two cargo commands there. Cargo rebuilds the profile cold. No other
    /// repair runs.
    #[arg(long)]
    pub rotate_deps: bool,

    /// Repair every finding tm can prove it owns. DRY RUN unless `--yes`.
    ///
    /// Why (#4948): doctor checks were pull-only, so findings persisted
    /// for weeks — 23 legacy skill copies, 26 project settings files
    /// carrying tm hook entries, a repairable skill drift — all `Warn`,
    /// none actionable without a separate command the operator had to know
    /// existed. This runs the repairs whose target is something tm itself
    /// wrote: the skill redeploy (`skill_staleness`), the build-tree
    /// repoint (`hooks_build_tree_binary`, #7262), the project hook
    /// cleanup (`hooks_contamination`), and the push-guard retrofit
    /// (`push_guard`).
    /// The repoint is the one repair that is MACHINE-WIDE rather than
    /// scoped to this project: the corruption is written by whichever
    /// build tree ran last, wherever that session was pointed, so a
    /// cwd-scoped pass leaves the other projects broken (#7262).
    /// What: on its own it CHANGES NOTHING — it prints, per item and with
    /// the path, exactly what it would do. `--yes` performs the writes.
    /// It never deletes: `legacy_sources` findings under `~/.claude` are
    /// reported as refused, because a copy there may be hand-edited and a
    /// directory name cannot prove otherwise. Worktree checks stay
    /// report-only.
    #[arg(long)]
    pub fix: bool,

    /// With `--fix`, `--fix-skills`, or `--quarantine-mcp`, actually perform
    /// the change instead of previewing.
    ///
    /// Why (#4948): these repairs rewrite files the operator can see and
    /// care about, so a preview is the default and writing is a second
    /// deliberate act. Every overwrite is still backed up first, and a
    /// quarantine renames aside rather than deleting. #6586 put the
    /// `--fix-skills` project-tier sweep behind the same gate, because it is
    /// the one repair that removes a directory, and #6620 put the
    /// `--fix-skills` REDEPLOY behind it too — one command previewing half of
    /// itself while writing the other half made the printed "dry run" untrue.
    /// What: promotes `--fix`, BOTH `--fix-skills` halves, `--fix-agents`
    /// (#6649), `--fix-launchd-secrets` (#8236), `--rotate-deps` (#10212) and
    /// `--quarantine-mcp` from a dry run to an applied run.
    #[arg(long, requires = "writes")]
    pub yes: bool,

    /// State the preview explicitly: run the selected repairs as a DRY RUN.
    ///
    /// Why (#10425): a preview was only the absence of `--yes`, so a script or
    /// operator could not ask for one and be refused if it would write.
    /// What: every write action stays a dry run; it conflicts with `--yes`.
    /// A repair whose effect cannot be determined prints `NOT EVALUATED`,
    /// never "no change".
    /// Test: `cli_parses_doctor_fix_dry_run_and_only`, `tm_doctor_fix_dry_run`.
    #[arg(long, requires = "writes", conflicts_with = "yes")]
    pub dry_run: bool,

    /// With `--fix`, run only the named check's repair. Repeatable.
    ///
    /// Why (#10425): `--fix --yes` applied the whole plan, so one check's
    /// repair could not be applied without every other one.
    /// What: the ids are the `[check]` tags `--fix` prints; the repairs still
    /// run in their fixed dependency order. An unknown id is an error.
    /// Test: `cli_parses_doctor_fix_dry_run_and_only`,
    /// `cli_rejects_an_unknown_doctor_only_id`.
    #[arg(
        long,
        value_name = "CHECK",
        requires = "fix",
        value_parser = clap::builder::PossibleValuesParser::new(
            crate::commands::doctor_fix_run::FIX_REPAIR_IDS
        )
    )]
    pub only: Vec<String>,

    /// Quarantine one specific stray `.mcp.json` by path. DRY RUN unless
    /// `--yes`.
    ///
    /// Why: `--fix`'s stray sweep acts only on files tm's provenance ledger
    /// proves it wrote, and that ledger only covers writes made after it
    /// shipped — so every stray already on disk is unattributable and the
    /// sweep refuses it. Rather than weaken the evidence rule that keeps the
    /// sweep off hand-written config, this takes the attribution from the
    /// operator: naming an exact path is a deliberate act tm cannot perform
    /// on its own.
    /// What: renames the named file to `.mcp.json.quarantined-<epoch>` beside
    /// itself, which is what stops Claude Code's upward walk finding it while
    /// keeping every byte recoverable. Nothing is deleted. It refuses a path
    /// that is not a `.mcp.json`, the current workspace's own `.mcp.json`, and
    /// a symlink.
    #[arg(long, value_name = "PATH")]
    pub quarantine_mcp: Option<std::path::PathBuf>,

    /// With `--fix` or `--fix-skills`, also overwrite skills that were
    /// HAND-EDITED after deployment.
    ///
    /// Why (#4604): a frozen file is deliberate user customization, not
    /// rot, so overwriting one is an explicit opt-in and never the default
    /// fix path. Every overwrite is still backed up first.
    /// What: promotes `DriftedFrozen` findings into the repair set.
    #[arg(long, requires = "repair")]
    pub include_frozen: bool,

    /// Scope the report to this project directory instead of the current one.
    ///
    /// Why (#7757): every project-scoped row (`session_scope`, `instructions`,
    /// `agents`, `skills`, ...) is read from the cwd, so an operator could not
    /// ask what a session in ANOTHER project would load without `cd`-ing there.
    /// What: the path is canonicalized and must be an existing directory; a
    /// missing or non-directory path is an error, never a silent fall back to
    /// the cwd. Report-only: it conflicts with every write flag, because the
    /// repairs act on the cwd and a scoped report beside them would mislead.
    #[arg(long, value_name = "DIR", conflicts_with = "writes")]
    pub dir: Option<std::path::PathBuf>,

    /// Also run the checks that make network calls. Off by default.
    ///
    /// Why (#8371, owner ruling 4d): `gcp-ops` could not tell "no gcloud
    /// credentials" from "every account needs an interactive reauth", and
    /// telling them apart means asking Google for a token. A bare `tm doctor`
    /// must stay offline, so that probe is opt-in.
    /// What: adds the `gcloud_auth` row: the active account (redacted to
    /// `a***@domain`) and whether `gcloud` can mint an access token for it,
    /// each call bounded at 10 s. No token value is ever printed. Without
    /// this flag the row reads `skipped (needs --network)` and `gcloud` is
    /// never spawned.
    /// Test: `cli_parses_doctor_network`; the row in `doctor_gcloud_tests.rs`.
    #[arg(long)]
    pub network: bool,

    /// Print the report as one JSON document instead of text.
    ///
    /// Why (#10973): the savings figures per tool and per subagent are asked
    /// for in a form a script can read.
    /// What: `{overall, checks, generated_at}` on stdout; a check that has
    /// figures carries them in `data`. The exit code is the text report's. It
    /// conflicts with every write flag, because an action prints its own text.
    /// Test: `cli_parses_doctor_json`.
    #[arg(long, conflicts_with_all = ["writes", "prune_stale_skills"])]
    pub json: bool,
}

/// Flags for [`Command::Reinstall`].
///
/// Why: a struct variant with three fields makes the `main.rs` dispatch arm
/// wrap onto three lines, and that file sits against the 500-SLOC production
/// cap — `tm shell-init` (#4986) and this command each adding one line took it
/// over. Carrying the flags in a `clap::Args` struct keeps the arm to ONE line
/// and stops the next subcommand paying the same tax.
/// What: the three `tm reinstall` flags, flattened by clap so the parsed CLI
/// surface is identical to the inline struct-variant form it replaces.
/// Test: `cli_parses_reinstall`, `cli_parses_reinstall_binary`.
// #12897: `CommitTrailersArgs` moved to `cli/actions/commit_trailers.rs` (cap).
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct ReinstallArgs {
    /// Overwrite files you own or edited, backing each one up first.
    #[arg(long)]
    pub(crate) force: bool,
    /// Also reinstall the `tm` binary, routed by install provenance.
    #[arg(long)]
    pub(crate) binary: bool,
    /// Skip the `--binary` confirmation prompt.
    #[arg(long, requires = "binary")]
    pub(crate) yes: bool,
}

/// Flags for [`Command::F`] (`tm f`).
///
/// Why: same reason as [`ReinstallArgs`] — five fields as a struct variant make
/// the `main.rs` dispatch arm wrap onto seven lines, and that file sits against
/// the 500-SLOC production cap. Flattened by clap, so the parsed CLI surface is
/// identical to the inline form.
/// What: the pattern seed plus the four `tm ls`-mirroring flags.
/// Test: `cli_parses_f_pattern`, `cli_parses_f_bare_is_allowed`,
/// `cli_parses_f_json`, `cli_f_source_id_and_current_conflict`.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct FindArgs {
    /// Substring to seed the filter with (case-insensitive, name only).
    ///
    /// Optional — bare `tm f` opens the picker with an empty filter box.
    /// Multiple words are joined with a single space and matched as one
    /// substring.
    #[arg(value_name = "PATTERN", num_args = 0..)]
    pub(crate) pattern: Vec<String>,
    /// Output the raw daemon managed-session JSON (byte-for-byte
    /// passthrough), forcing static output even on a TTY.
    ///
    /// As with `tm ls --json`, the passthrough is the complete unfiltered
    /// fleet — scripts consuming it do their own filtering.
    #[arg(long)]
    pub(crate) json: bool,
    /// Also restrict to this `owner/repo` slug (passed to the daemon).
    #[arg(long)]
    pub(crate) source_id: Option<String>,
    /// Derive `source_id` from the cwd's git remote.
    ///
    /// Mutually exclusive with `--source-id`; passing both is a parse error.
    #[arg(long, conflicts_with = "source_id")]
    pub(crate) current: bool,
    /// Include decommissioned tombstone sessions (forces static output).
    #[arg(long)]
    pub(crate) all: bool,
}
