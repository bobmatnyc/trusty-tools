//! `tctl ensure [--wait]` — idempotent per-project auto-config pass (DOC-8 §2, #1341).
//!
//! Why: the explicit manual entry point for the ensure-project pass. It fully
//! provisions a project for the trusty stack in three idempotent phases:
//!   1. patch the project's `.mcp.json` so Claude Code can reach the trusty MCP
//!      servers;
//!   2. register the project directory as a trusty-search index and create its
//!      trusty-memory palace (the #1341 project-setup stages); and
//!   3. when `--wait` is passed, block until the daemons report ready, returning
//!      exit 0 only when ready and the distinct exit 4 on timeout.
//!
//! Re-running must never duplicate or error — every phase is idempotent.
//!
//! What: [`run`] orchestrates the three phases, builds an [`report::EnsureReport`],
//! renders human or `--json`, and returns the report's exit code. The phases
//! themselves live in focused submodules:
//! [`mcp_patch`] (`.mcp.json`), [`project_setup`] (index/palace),
//! [`project_folder`] (is there a project to set up),
//! [`readiness`] (`--wait` polling), [`identity`] (pure name derivation),
//! [`daemon`] (socket resolution + probes), [`report`] (types + exit codes).
//!
//! Exit codes (#1341): `0` = fully provisioned (and, if `--wait`, ready), or
//! run outside a project folder, where the `.mcp.json` patch and the index and
//! palace stages are reported as skipped and no file is written
//! ([`project_folder`], #13727, #13454);
//! `2` = a `.mcp.json` patch or a reachable-daemon project-setup stage failed,
//! or the folder could not be examined: then every stage fails with the reason
//! and no file is written (#13454);
//! `4` = `--wait` was requested but readiness was not reached before the timeout;
//! `1` = refused to run as root, before any write or socket dial ([`root_guard`]).
//!
//! Test: the submodules are unit-tested; `run` is side-effecting (filesystem +
//! sockets + a tokio runtime) and is exercised end-to-end by the CLI smoke path
//! and, outside a project folder, by `tests/ensure_no_project_13727.rs`.

pub mod daemon;
pub mod identity;
pub mod mcp_patch;
pub mod project_folder;
pub mod project_setup;
pub mod readiness;
pub mod report;
pub mod root_guard;

/// Process-wide lock serialising tests that mutate global env vars.
///
/// Why: this used to be defined here, because `ensure`'s submodules were the
/// only env-mutating tests in the crate. #4246 gave `probe_http` and
/// `verify_tail` the same need, so the lock (and the stub-server helpers that go
/// with it) moved to `commands::test_support`. Re-exported under the original
/// path so the existing `use crate::commands::ensure::ENV_TEST_LOCK` imports in
/// `daemon`, `project_setup` and `readiness` keep working — there is still
/// exactly ONE lock in the process, which is the whole point.
/// What: a re-export of [`crate::commands::test_support::ENV_TEST_LOCK`].
/// Test: used by the env-mutating tests in `daemon`, `project_setup`, `readiness`.
#[cfg(test)]
pub(crate) use crate::commands::test_support::ENV_TEST_LOCK;

use crate::commands::runtime::block_on;
use mcp_patch::MCP_FILE;
use report::EnsureReport;

/// Resolve the project root `ensure` operates on.
///
/// Why: every phase is scoped to the current project directory (where
/// `.mcp.json` lives and which becomes the index/palace identity). Resolving it
/// once keeps the phases consistent.
/// What: returns `std::env::current_dir()`, or `"."` as a last-resort fallback
/// if the cwd cannot be read. The fallback does not force a patch: the folder
/// check in [`project_setup::run_stages`] still decides, and a deleted folder
/// cannot be resolved, so every stage fails and no `.mcp.json` is written (#13454).
/// Test: side-effecting (reads process cwd); the consuming logic is unit-tested.
fn project_root() -> std::path::PathBuf {
    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// Render the report to stdout (human) or as `--json`.
///
/// Why: keeping the rendering in one helper keeps [`run`] focused on the phase
/// orchestration and exit-code return.
/// What: with `json`, writes the serialised report and returns whether it
/// succeeded; otherwise prints a human-readable per-member / per-stage summary
/// plus the readiness verdict, and always "succeeds". With no member row the
/// `.mcp.json` heading is left out; a skipped or refused patch prints as a stage (#13454).
/// Test: side-effecting (stdout); the report shaping is unit-tested in `report`.
fn render(report: &EnsureReport, json: bool) -> bool {
    if json {
        if crate::output::render_json(report).is_err() {
            eprintln!("tctl ensure: failed to write JSON output");
            return false;
        }
        return true;
    }
    if !report.members.is_empty() {
        println!("tctl ensure — {MCP_FILE} MCP servers");
    }
    for m in &report.members {
        let mark = if m.ok { "ok" } else { "FAILED" };
        println!("  {:<18} {:<8} {}", m.member, mark, m.detail);
    }
    println!("tctl ensure — project setup");
    for s in &report.stages {
        println!("  {}", s.human_line(18));
    }
    if report.wait {
        if report.ready {
            println!("tctl ensure — readiness: ready");
        } else {
            eprintln!(
                "tctl ensure: --wait timed out before the stack reported ready \
                 (exit 4); the patch + project-setup above completed."
            );
        }
    }
    true
}

/// Handle `tctl ensure [--wait]`.
///
/// Why: Phase-2 / #1341 entry point — fully and idempotently provision the
/// current project: `.mcp.json` patch, search-index register, memory-palace
/// create, and (optionally) block on readiness.
/// What: runs the three phases on a single tokio runtime (the project-setup
/// stages and the `--wait` poll are async), assembles the [`EnsureReport`],
/// renders it, and returns the exit code (`0`/`2`/`4` per the module note). The
/// `.mcp.json` patch is synchronous and runs first so it happens even if the
/// daemons are down; it writes only inside a project folder (#13454).
/// Refuses to run as root first (see [`root_guard`]).
/// Test: side-effecting; the submodules carry the unit coverage, and the root
/// refusal is covered by `guarded_root_never_provisions`.
pub fn run(wait: bool, json: bool) -> i32 {
    // #10320: refuse effective uid 0 before any file write or socket dial.
    root_guard::guarded(root_guard::effective_uid(), || provision(wait, json))
}

/// Run the three ensure phases and return the report's exit code.
///
/// What: [`project_setup::run_stages`] decides once whether there is a project
/// folder and runs phases 1 and 2; phase 3 is the optional readiness wait.
/// Test: `ensure_outside_a_project_leaves_mcp_json_untouched_13454`,
/// `ensure_in_an_unexaminable_folder_writes_nothing_and_exits_2_13454`,
/// `the_home_folder_is_skipped_and_a_repository_below_it_is_not`.
fn provision(wait: bool, json: bool) -> i32 {
    let root = project_root();
    let home = dirs::home_dir();

    let (members, stages, ready) = block_on(async {
        let (members, stages) = project_setup::run_stages(&root, home.as_deref()).await;
        let ready = if wait {
            // #9214: both arms of the probe dial Unix sockets; no HTTP client.
            let cfg = readiness::PollConfig::from_env();
            readiness::poll_until_ready(cfg, readiness::probe_ready).await
        } else {
            // No `--wait`: readiness is not evaluated; `ready` is irrelevant to
            // the exit code (see `EnsureReport::exit_code`).
            false
        };
        (members, stages, ready)
    });

    let report = EnsureReport::build(members, stages, wait, ready);

    if !render(&report, json) {
        return 1;
    }
    report.exit_code()
}
