//! trusty-mpm's one-test-at-a-time integration target (#8345).
//!
//! Why: these modules rewrite process-global state — `$HOME`, `$PATH`, other
//! environment variables, the working directory — for the length of a test.
//! Each used to be its own test binary so nothing else could observe that
//! state; several held exactly one test for the same reason. In the parallel
//! `integration` target a narrowed `$PATH` makes an unrelated test's
//! `git` spawn fail, and `#[serial]` cannot help, because it only orders the
//! tests that carry it. Serializing the whole target keeps that guarantee — no
//! other test runs while one of these holds the process — at one link instead
//! of fourteen.
//! What: [`run_one_test_at_a_time`] sets `RUST_TEST_THREADS=1` before `main`,
//! which is what libtest reads when no `--test-threads` flag is passed. Passing
//! `--test-threads=N` by hand overrides it and reintroduces the races. Under
//! `cargo nextest` every test is its own process and the setting is moot.
//! Test: every test in the modules below. Run one former binary with a module
//! filter: `cargo test -p trusty-mpm --test env_serial session_manager_mvp::`.

// #8545: `common` arms the home-write fence before `main`.
mod common;

mod auth_cost;
// #11821 P3: the config trees follow the configured config dir.
mod config_dir_routing_11821_p3;
mod daemon_serve_drain;
// #11700: `tm fleet status` after a content update, then `sync-assets`.
mod fleet_status_sync_assets_11700;
// #9121: a test daemon's environment carries no inherited secret.
mod architect_floor_host;
// #10459: every Architect launch seam refuses an old Claude Code before any write.
mod architect_version_refusal_10459;
// #12077 part 4c: the carrier refuses an Architect below the Claude Code floor.
mod carrier_claude_floor_12077;
// #12048: session start and connect deploy under the configured config dir.
mod config_dir_deploy_12048;
// #14431: `tm launch` and bare `tm` never `git init` over a damaged bare repository.
mod launch_damaged_bare_14431;
// #9879: `tm prompt`, one headless PM run, against a fake `claude`.
mod daemon_env_isolation;
mod inproject_cold_start;
mod tm_prompt_9879;
// The folder check answers before the account step of a session start.
mod start_account_step_bare_folder;
// #12077 part 4c: the Architect arm of the bin's sandbox launch-files test.
mod launch_files_sandbox_architect_12077;
// #11821 P2: a broken install.toml fails clone and delete paths closed.
mod inproject_git_failure;
mod install_paths_fail_closed_11821;
// Live digest-model proof; skips unless TRUSTY_DIGEST_LIVE_HOST is set.
mod manager_digest_live_evo;
mod mcp_spawn_gate;
// #8988: the owner_config doctor row, under a scratch $HOME.
mod owner_config_8988;
// #8988 PR 1b: a managed launch carries the owner policy via `--settings`.
mod owner_launch_config_8988;
mod pane_launch_line_8233;
mod prompt_refusal_before_post_8286;
// #8878 PR2a: `TRUSTY_SANDBOX=1` alone keeps the presence key in the Keychain.
mod presence_key_sandbox_8878;
// #8928 criterion 3: an opted-in connect and session start carry the sandbox.
mod sandbox_opt_in_applied_8928;
mod scratch_home_tmux_gate;
mod scratch_root_tmux_gate;
mod session_manager_mvp;
mod session_new_requires_a_local_path;
// #10476: a bridge-spawned session records its parent; a bad parent is dropped.
mod session_parent_link_10476;
mod standalone_isolation;
mod test_session_lifecycle;
mod worktree_disk_usage_gate;
// #11217: an inherited GIT_COMMON_DIR never registers another repository.
mod worktree_git_env_11217;
mod worktree_request_fail_closed;

/// Force libtest onto one test thread for this target (#8345).
///
/// Unconditional, so an operator's exported `RUST_TEST_THREADS` cannot re-enable
/// parallelism here.
#[ctor::ctor]
fn run_one_test_at_a_time() {
    // SAFETY: a constructor runs before `main`, while the process has one
    // thread, so no reader can race this write.
    unsafe { std::env::set_var("RUST_TEST_THREADS", "1") };
}
