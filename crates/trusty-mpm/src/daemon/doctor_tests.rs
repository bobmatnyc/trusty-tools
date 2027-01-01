//! Unit tests for `daemon::doctor` — split out of `doctor.rs` (test-file
//! budget: 1500 SLOC; the inline module pushed the production file over its
//! 500-SLOC cap once issue #2940 added the `hooks_contamination` /
//! `hooks_foreign_conflict` probes).
//! What: exercises `index_present`, the memory/search reachability probes,
//! the managed-workspace-scoped `agents` probe, the full `run_doctor` check
//! roster, the `oauth_token` advisory check, and the worktree-orphan scan.
//! The `gh_account` check has its own suite in `doctor_gh_account_tests.rs`
//! (#5032).
//! Test: this module IS the test suite for `super`.

use super::*;

// #7685: the sidecar probes these tests drive now live beside `doctor.rs`
// rather than inside it. Same functions, same assertions — only the module
// boundary moved, so the import is what changed and nothing else.
use super::doctor_sidecars::{check_search, expected_search_index_id, index_present, probe_health};
use super::doctor_worktrees::partial_worktrees_row;
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::daemon::search_rpc;
use crate::session_manager::worktree_inventory_scan::{
    InventoryScan, PartialInventory, ScanProgress,
};

#[test]
fn index_present_matches_each_shape() {
    // Bare string array.
    let strings = serde_json::json!(["other", "trusty-mpm"]);
    assert!(index_present(&strings, "trusty-mpm"));
    // Objects with an `id` field, nested under `indexes`.
    let objects = serde_json::json!({"indexes": [{"id": "trusty-mpm"}]});
    assert!(index_present(&objects, "trusty-mpm"));
    // Objects with a `name` field.
    let named = serde_json::json!([{"name": "trusty-mpm"}]);
    assert!(index_present(&named, "trusty-mpm"));
    // Absent index.
    let missing = serde_json::json!(["a", "b"]);
    assert!(!index_present(&missing, "trusty-mpm"));
}

#[tokio::test]
async fn memory_unreachable_is_fail() {
    // #6286: a path under a directory that cannot exist is refused by the
    // kernel immediately, so the probe must fail cleanly rather than hang.
    // #8225: the dead socket is passed to `probe_health` directly, as the
    // sibling memory tests do. Setting `TRUSTY_MEMORY_SOCKET` process-wide
    // leaked into a concurrent `run_doctor` and split its `memory` row across
    // transports in `parity_doctor_agrees_across_transports`.
    let socket = std::path::Path::new("/nonexistent/trusty-memory/trusty-memory.sock");
    let addr = socket.display().to_string();
    let check = probe_health("memory", "trusty-memory", socket, &addr).await;
    assert_eq!(check.status, CheckStatus::Fail);
}

#[test]
fn expected_search_index_id_derives_from_project_dir_not_hardcoded() {
    // #4003: `tm doctor`'s search check used to hardcode the literal expected
    // index id "trusty-mpm" (the crate name), which diverges from a repo's
    // actual registered index id — this repo registers as "trusty-tools" —
    // so a healthy, fully-indexed project permanently warned "index
    // missing". Pin that the id is now DERIVED from the project root's
    // basename (the same rule `trusty_common::derive_index_id` applies
    // everywhere else an index id is resolved), not a fixed constant: a
    // project literally named "trusty-mpm" must resolve to "trusty-mpm", and
    // one named anything else must resolve to ITS OWN name, never the old
    // hardcoded literal.
    let tmp = tempfile::tempdir().unwrap();

    let other_repo = tmp.path().join("trusty-tools");
    std::fs::create_dir_all(other_repo.join(".git")).unwrap();
    let other_id = expected_search_index_id(Some(&other_repo));
    assert_eq!(other_id, "trusty-tools");
    assert_ne!(
        other_id, "trusty-mpm",
        "must not fall back to the old hardcoded literal for an unrelated project"
    );

    let mpm_repo = tmp.path().join("trusty-mpm");
    std::fs::create_dir_all(mpm_repo.join(".git")).unwrap();
    let mpm_id = expected_search_index_id(Some(&mpm_repo));
    assert_eq!(mpm_id, "trusty-mpm");

    // Nested working directory inside the repo still resolves to the git
    // root's basename, not the nested dir's own name.
    let nested = other_repo.join("crates").join("trusty-mpm");
    std::fs::create_dir_all(&nested).unwrap();
    assert_eq!(expected_search_index_id(Some(&nested)), "trusty-tools");
}

/// Point [`search_rpc::search_socket`] at `socket` for the duration of a test,
/// and clear the override when dropped.
///
/// Why `Drop` rather than a pair of statements: a failing assertion strands the
/// override pointing at a deleted `TempDir`, and the next `#[serial]` sibling
/// then probes a socket under a directory that no longer exists.
struct SearchSocketOverride;

impl SearchSocketOverride {
    fn point_at(socket: &std::path::Path) -> Self {
        unsafe {
            std::env::set_var(search_rpc::TRUSTY_SEARCH_SOCKET_ENV, socket);
        }
        Self
    }
}

impl Drop for SearchSocketOverride {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var(search_rpc::TRUSTY_SEARCH_SOCKET_ENV);
        }
    }
}

/// A stand-in trusty-search daemon answering `search.health` and
/// `search.indexes.list` (#6285).
///
/// Why the method names are matched by literal: trusty-mpm has no Cargo edge on
/// trusty-search, so a rig cannot import them either. A name that drifted on
/// either side answers `method_not_found`, which `check_search` reports as an
/// unhealthy daemon — which is what these tests assert on.
async fn spawn_search_daemon(indexes: serde_json::Value) -> crate::uds_mock::MockUdsDaemon {
    crate::uds_mock::spawn(move |method: &str, _params: serde_json::Value| {
        let indexes = indexes.clone();
        let method = method.to_string();
        Box::pin(async move {
            match method.as_str() {
                m if m == search_rpc::METHOD_HEALTH => {
                    Ok(serde_json::json!({"status": "ok", "indexes": 1}))
                }
                m if m == search_rpc::METHOD_INDEXES_LIST => Ok(indexes),
                // #14528: `words` of the list body is the word state to report.
                m if m == search_rpc::METHOD_INDEX_STATUS => {
                    let words = indexes.get("words").cloned().unwrap_or_default();
                    Ok(serde_json::json!({ "lexical_state": words }))
                }
                other => Err(crate::uds_mock::RpcError::new(
                    -32601,
                    format!("unknown method {other:?}"),
                )),
            }
        })
    })
    .await
}

/// Why: an absent daemon must be a clean `Fail`, not a hang — a path under a
/// directory that cannot exist is refused by the kernel immediately (#6285).
/// Test: itself.
#[tokio::test]
// #12689: the default key, and the search socket it writes.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn search_unreachable_is_fail() {
    let _override =
        SearchSocketOverride::point_at(std::path::Path::new("/nonexistent/trusty-search/ts.sock"));
    let tmp = tempfile::tempdir().unwrap();
    let check = check_search(tmp.path(), None).await;
    assert_eq!(check.status, CheckStatus::Fail, "{}", check.message);
}

/// Why: the whole probe over a real socket — a daemon that answers
/// `search.health` and lists the project's own index is `Ok`.
/// Test: itself.
#[tokio::test]
// #12689: the default key, and the search socket it writes.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn search_reports_the_expected_index() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".git")).unwrap();
    let expected = expected_search_index_id(Some(project.path()));

    let daemon = spawn_search_daemon(serde_json::json!({"indexes": [expected.clone()]})).await;
    let _override = SearchSocketOverride::point_at(daemon.socket());

    let home = tempfile::tempdir().unwrap();
    let check = check_search(home.path(), Some(project.path())).await;
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(check.message.contains(&expected), "{}", check.message);
}

/// Why (#4003): a healthy daemon that does not hold this project's index is a
/// `Warn`, never an `Ok` — the PM's "search before grep" rule silently returns
/// nothing in that state.
/// Test: itself.
#[tokio::test]
// #12689: the default key, and the search socket it writes.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn search_without_the_expected_index_is_warn() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".git")).unwrap();

    let daemon = spawn_search_daemon(serde_json::json!({"indexes": ["some-other-index"]})).await;
    let _override = SearchSocketOverride::point_at(daemon.socket());

    let home = tempfile::tempdir().unwrap();
    let check = check_search(home.path(), Some(project.path())).await;
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(check.message.contains("missing"), "{}", check.message);
}

/// Why (#14528): an index that is registered but not loaded was reported as
/// missing, which asks for a repair it does not need. Only the row at the
/// project's own root counts.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn search_reports_an_unloaded_index_as_registered_14528() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".git")).unwrap();
    let home = tempfile::tempdir().unwrap();
    let elsewhere = std::path::Path::new("/nonexistent/other");
    for (root, own) in [(project.path(), true), (elsewhere, false)] {
        let daemon = spawn_search_daemon(serde_json::json!({
            "indexes": [],
            "parked": [{ "id": "own-idx", "root_path": root, "root_state": "present" }],
        }))
        .await;
        let _override = SearchSocketOverride::point_at(daemon.socket());

        let check = check_search(home.path(), Some(project.path())).await;
        let want = if own {
            CheckStatus::Ok
        } else {
            CheckStatus::Warn
        };
        assert_eq!(check.status, want, "{}", check.message);
        let told = check.message.contains("`own-idx`")
            && check.message.contains("loads at the first search");
        assert_eq!(told, own, "{}", check.message);
    }
}

/// Why: #14528 — `tm doctor` showed a loading and a ready word search the same.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn search_tells_a_loading_word_search_from_a_fault_14528() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".git")).unwrap();
    let home = tempfile::tempdir().unwrap();
    let id = expected_search_index_id(Some(project.path()));
    let rows = [
        ("ready", CheckStatus::Ok, false),
        ("opening", CheckStatus::Ok, true),
        ("failed", CheckStatus::Warn, false),
    ];
    for (words, want, loading) in rows {
        let daemon = spawn_search_daemon(serde_json::json!({
            "indexes": [id], "words": words,
        }))
        .await;
        let _override = SearchSocketOverride::point_at(daemon.socket());

        let check = check_search(home.path(), Some(project.path())).await;
        assert_eq!(check.status, want, "{words}: {}", check.message);
        let told = check.message.contains("still loading");
        assert_eq!(told, loading, "{words}: {}", check.message);
    }
}

#[tokio::test]
async fn agents_check_probes_the_managed_config_tier_not_the_workspace() {
    // Issue #4409 supersedes #2149's workspace scoping for AGENTS: bundled
    // agents no longer deploy per-workspace at all, so probing
    // `<workspace>/.claude/agents/` would now report every healthy install as
    // broken. The probe must name the tm-managed `CLAUDE_CONFIG_DIR` tier —
    // the ONE place a bundled agent can legitimately be — even when a
    // `project_dir` is supplied.
    //
    // The status itself is deliberately not asserted: the deploy tier is
    // machine-global, so a provisioned workstation and a bare CI runner
    // legitimately disagree. `doctor_fs_checks`'s `agents_*` tests cover every
    // status branch hermetically.
    let project = tempfile::tempdir().unwrap();
    let report = run_doctor(Some(project.path()), None, &[], None).await;
    let agents_check = report
        .checks
        .iter()
        .find(|c| c.name == "agents")
        .expect("agents check present");

    let workspace_tier = project.path().join(".claude").join("agents");
    assert!(
        !agents_check
            .message
            .contains(&workspace_tier.display().to_string()),
        "the agents probe must not read the workspace tier any more: {}",
        agents_check.message
    );

    // Asserted as a relative suffix, not an absolute path: the deploy tier is
    // home-relative, and sibling `#[serial]` tests move `$HOME` around, so
    // resolving it a second time here would race them.
    let expected_suffix = std::path::Path::new(".trusty-tools")
        .join(crate::core::trusty_tools_config::CRATE_NAME)
        .join(crate::core::trusty_tools_config::MANAGED_CLAUDE_CONFIG_SUBDIR)
        .join("agents");
    assert!(
        agents_check
            .message
            .contains(&expected_suffix.display().to_string()),
        "message must name the tm-managed agent deploy tier (…/{}): {}",
        expected_suffix.display(),
        agents_check.message
    );
}

#[tokio::test]
async fn unmanaged_cwd_audits_the_operator_home_tier() {
    // #5867: `tm doctor` sends the process cwd as `project`, so `run_doctor`
    // took the `for_managed_workspace` arm for any directory at all. That
    // pointed `claude_skills_dir()` at `<cwd>/.claude/skills` — the same path
    // the "project" tier candidate builds — and `skill_deploy_tiers`' dedup
    // dropped the duplicate, leaving `~/.claude/skills` unaudited. The `skills`
    // probe reads the same root, so it names the directory it looked at and is
    // the observable half of that resolution.
    //
    // Before the fix this asserted false: the message read
    // "<tmp>/.claude/skills does not exist".
    let project = tempfile::tempdir().unwrap();
    let report = run_doctor(Some(project.path()), None, &[], None).await;
    let skills = report
        .checks
        .iter()
        .find(|c| c.name == "skills")
        .expect("skills check present");

    let workspace_tier = project.path().join(".claude").join("skills");
    assert!(
        !skills
            .message
            .contains(&workspace_tier.display().to_string()),
        "an unregistered directory is not a managed workspace and must not be \
         probed as one: {}",
        skills.message
    );
}

#[tokio::test]
async fn a_registered_workspace_still_gets_the_workspace_layout() {
    // The other arm of #5867: a directory a live session was provisioned into
    // MUST keep the #2149/#1931 workspace scoping, or a managed workspace with
    // an empty roster goes back to reporting a false `Ok` off the operator's
    // own populated `$HOME/.claude`.
    let project = tempfile::tempdir().unwrap();
    let active = vec![project.path().to_path_buf()];
    let report = run_doctor(Some(project.path()), None, &active, None).await;
    let skills = report
        .checks
        .iter()
        .find(|c| c.name == "skills")
        .expect("skills check present");

    let workspace_tier = project.path().join(".claude").join("skills");
    assert!(
        skills
            .message
            .contains(&workspace_tier.display().to_string()),
        "a registered workspace must still be probed at its own tier: {}",
        skills.message
    );
}

#[test]
fn is_managed_workspace_matches_only_a_registered_path() {
    let registered = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let active = vec![registered.path().to_path_buf()];

    assert!(is_managed_workspace(registered.path(), &active));
    assert!(!is_managed_workspace(other.path(), &active));
    assert!(
        !is_managed_workspace(registered.path(), &[]),
        "with no live sessions nothing is a managed workspace"
    );
}

#[test]
fn is_managed_workspace_sees_through_a_symlinked_path() {
    // On macOS a workspace under `/tmp` is reached through a `/private/tmp`
    // symlink, so the daemon's recorded path and the cwd the CLI sends can be
    // two spellings of one directory. A raw `==` would miss the match and drop
    // a real managed workspace back to the home layout.
    let real = tempfile::tempdir().unwrap();
    let link_parent = tempfile::tempdir().unwrap();
    let link = link_parent.path().join("workspace-link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    #[cfg(not(unix))]
    return;

    let active = vec![real.path().to_path_buf()];
    assert!(
        is_managed_workspace(&link, &active),
        "a symlink to a registered workspace is that workspace"
    );
}

/// The canonicalize-failure fallback must not promote an unmanaged directory.
///
/// Why (#5867): `resolve` falls back to the raw path on ANY `canonicalize`
/// error, and that branch had no coverage — the two tests above only use paths
/// that exist. It is the branch the doc comment makes its correctness claim
/// about, and a false `true` here is #5867's original bug: an arbitrary cwd
/// audited as though a session had been provisioned into it.
/// What: drives all three failure kinds — an absent directory (`NotFound`), a
/// broken symlink (`NotFound` on the target), and a directory behind an
/// unreadable parent (`PermissionDenied`) — on both sides of the comparison,
/// and asserts every one answers `false`.
/// Test: this function IS the test.
#[test]
fn an_uncanonicalizable_path_is_not_a_managed_workspace() {
    let registered = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let active = vec![registered.path().to_path_buf()];

    let absent = scratch.path().join("never-created");
    assert!(
        !is_managed_workspace(&absent, &active),
        "a directory that is not on disk is not a provisioned workspace"
    );

    #[cfg(unix)]
    {
        let broken = scratch.path().join("dangling-link");
        std::os::unix::fs::symlink(scratch.path().join("no-such-target"), &broken).unwrap();
        assert!(
            !is_managed_workspace(&broken, &active),
            "a symlink to nothing resolves to nothing, not to a workspace"
        );
    }

    // The failure can sit on the RECORDED side too: a session's workspace_path
    // that has since been deleted must not start matching arbitrary cwds.
    let stale = vec![scratch.path().join("reaped-workspace")];
    assert!(
        !is_managed_workspace(registered.path(), &stale),
        "a stale recorded path must not match a live, unrelated directory"
    );
}

/// A `PermissionDenied` canonicalize is the same answer as an absent path.
///
/// Why (#5867): `resolve` collapses every `canonicalize` error into the raw
/// path, so the doc comment's "safe answer" claim has to hold for the
/// permissions kind, not just `NotFound`.
/// What: puts a real directory behind a `0o000` parent so `canonicalize` fails
/// with `PermissionDenied`, and asserts it still does not match a registered
/// workspace.
/// Test: this function IS the test.
#[cfg(unix)]
#[test]
fn an_unreadable_directory_is_not_a_managed_workspace() {
    use std::os::unix::fs::PermissionsExt;
    let registered = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let locked = scratch.path().join("locked");
    let inner = locked.join("workspace");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::canonicalize(&inner).is_ok() {
        eprintln!("skipping: cannot deny traversal on this platform/privilege level");
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        return;
    }

    let managed = is_managed_workspace(&inner, &[registered.path().to_path_buf()]);
    let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));

    assert!(
        !managed,
        "a directory tm cannot even resolve is not one to deploy into"
    );
}

/// The fallback still matches a recorded path by its exact spelling.
///
/// Why (#5867): the fallback is only safe because a raw-path comparison can
/// match nothing but a path already in `active_workspace_paths`. Stating that
/// as prose in the doc comment is what left the branch untested; this pins the
/// boundary from the other side, so a future "just return false on any
/// canonicalize error" edit has to face the case it would change.
/// What: passes a path that exists on neither side but is spelled identically
/// to a recorded workspace, and asserts it matches — a recorded workspace,
/// under the name it was recorded with, is never the arbitrary cwd #5867 is
/// about.
/// Test: this function IS the test.
#[test]
fn an_absent_path_still_matches_the_recorded_spelling_of_itself() {
    let scratch = tempfile::tempdir().unwrap();
    let reaped = scratch.path().join("reaped-workspace");
    assert!(
        is_managed_workspace(&reaped, std::slice::from_ref(&reaped)),
        "an unresolvable path is compared verbatim, so it matches only its own \
         recorded spelling — never an unregistered directory"
    );
}

#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn run_doctor_produces_ninety_checks() {
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    // Issue #2158 added the `deployment` probe (nine → ten); issue #2246
    // adds `oauth_token` (ten → eleven); issue #2876 adds `skill_staleness`
    // and `legacy_sources` (eleven → thirteen); DOC-42 / issue #2889 adds
    // `agent_skills` (thirteen → fourteen); issue #2906 review splits that
    // into `agent_skills` + `agent_skills_prose_hints` (fourteen → fifteen);
    // issue #2940 adds `hooks_contamination` + `hooks_foreign_conflict`
    // (fifteen → seventeen); issue #2333 adds `output_style_staleness`
    // (seventeen → eighteen); issue #2997 adds `tcc_taint` (eighteen →
    // nineteen); issue #3453 part 2 adds `output_style_legacy_ids` (nineteen
    // → twenty); issue #3427 adds `scaffold_tracking` (twenty →
    // twenty-one); issue #2867 adds `push_guard` (twenty-one →
    // twenty-two); issue #4451 adds `agent_reachability` (twenty-two →
    // twenty-three); issue #4467 adds `transcript_saving` (twenty-three →
    // twenty-four); issue #4442 adds `asset_tier` (twenty-four →
    // twenty-five); issue #2919 adds `worktree_disk` (twenty-five →
    // twenty-six); issue #4605 adds `skill_unmanaged` (twenty-six →
    // twenty-seven); issue #4033 adds `binary_provenance` (twenty-seven →
    // twenty-eight); issue #5045 adds `search_index_pin` (twenty-nine →
    // thirty); the stray-`.mcp.json` probe adds `stray_mcp_json` (thirty →
    // thirty-one); issue #3605 adds `base_clone` (thirty-one → thirty-two);
    // issue #5007 adds `session_store` and issue #6469 adds `tmux_options`
    // (thirty-two → thirty-four); issue #6529 adds `pty_headroom` and issue
    // #6535 adds `log_drain` (thirty-four → thirty-six); issue #6586 adds
    // `skill_project_tier` (thirty-six → thirty-seven); issue #6649 adds
    // `asset_duplicates` (thirty-seven → thirty-eight); issue #4947 adds
    // `skill_reachability` (thirty-eight → thirty-nine); issue #7311 adds
    // `rtk` (forty-three → forty-four); #7422 adds `session_scope`
    // (forty-four → forty-five); issue #7424 adds `startup_context`
    // (forty-five → forty-six); issue #7490 adds `hooks_missing_tm_group`
    // (forty-six → forty-seven); issue #7497 adds `disk_usage`
    // (forty-seven → forty-eight); issue #7616 adds
    // `instruction_compression` (forty-eight → forty-nine); issue #7617 adds
    // `statusline` (forty-nine → fifty); issue #7685 adds `auto_memory`
    // (fifty → fifty-one); issue #7673 adds `ancestor_claude_md` (fifty-one →
    // fifty-two); issue #7867 renames `instruction_compression` to
    // `instruction_fold` and adds `tool_output_compression` (fifty-two →
    // fifty-three); issue #6556 adds `stop_spool` (fifty-four →
    // fifty-five); issue #8236 adds `launchd_secrets` and `credential_reach`
    // (fifty-six → fifty-eight); issue #8415 adds `launchd_process_type`
    // (fifty-eight → fifty-nine), then `tmux_priority` (fifty-nine → sixty);
    // issue #8482 adds `bundled_asset_lag` (sixty → sixty-one); issue #8453
    // adds `session_profile` (sixty-one → sixty-two); issue #8926 adds
    // `tcp_listeners` (sixty-two → sixty-three).
    // #8980 adds session_claudes (sixty-three → sixty-four).
    // #9018 adds pm_guard (sixty-four → sixty-five).
    // #8378 adds content (sixty-five → sixty-six).
    // #9091 adds org_accounts (sixty-six → sixty-seven).
    // #8994 adds worktree_registry (sixty-seven → sixty-eight).
    // #9169 adds the four search_project_* rows (sixty-eight → seventy-two).
    // #8454 adds egress_guard (seventy-two → seventy-three).
    // #8992 adds agent_orphans (seventy-three → seventy-four).
    // #8988 adds owner_config (seventy-four → seventy-five).
    // #10042 adds events (seventy-five → seventy-six).
    // #8390 adds content_requires (seventy-six → seventy-seven).
    // #8928 step 3 adds sccache_socket (seventy-seven → seventy-eight).
    // #10037 adds gh_account_dir_tokens (seventy-eight → seventy-nine).
    // #10041 adds claude_json_secrets (seventy-nine → eighty).
    // #12267 adds launchd_addr_flag (eighty-one → eighty-two).
    // #12263 adds summarizer (eighty-two → eighty-three).
    // #12266 adds architect_sched (eighty-three → eighty-four; the tally above
    // missed one addition, the list below is the count).
    // #10184 adds skill_sources (eighty-four → eighty-five).
    // #12849 adds console_launchd (eighty-five → eighty-six).
    // #10973 adds savings_by_tool and savings_by_subagent (eighty-six → eighty-eight).
    // #13141 adds plan_runner (eighty-eight → eighty-nine).
    // #14317 adds resume_breaker (eighty-nine → ninety).
    //
    // The test NAME had drifted four additions behind the tally above by the
    // time #6586 landed — it still read `thirty_two`. Renaming it is part of
    // adding a check, not optional bookkeeping.
    // #1905's stale-skill cleanup is deliberately NOT a `run_doctor` probe
    // — see the `run_doctor` doc.
    let report = run_doctor(None, None, &[], None).await;
    let names: Vec<&str> = report.checks.iter().map(|c| c.name.as_str()).collect();
    let expected = [
        "instructions",
        "agents",
        "agent_reachability",
        "asset_tier",
        // #6649: one asset name claimed twice inside ONE tier.
        "asset_duplicates",
        // #8992: agent files the bundle dropped from the shared dir.
        "agent_orphans",
        "transcript_saving",
        "skills",
        "skill_source",
        // #4947: every rostered bundled skill reaches a tier the harness reads.
        "skill_reachability",
        "output_style",
        "output_style_staleness",
        "output_style_legacy_ids",
        "deployment",
        "skill_staleness",
        "skill_unmanaged",
        // #6586: a bundled skill an older binary left at a project's own tier.
        "skill_project_tier",
        // #10184: git skill sources and their freshness.
        "skill_sources",
        "legacy_sources",
        "legacy_overrides",
        // #8453: the resolved session profile, or why it fell back to PM.
        "session_profile",
        // #9018: whether `[pm_guard] enabled = false` turned the guard off.
        "pm_guard",
        "org_accounts",
        // #10037: a plaintext gh token left in a tm account dir.
        "gh_account_dir_tokens",
        // #7616: whether the instruction fold saved this project anything, or
        // is inactive — the state a daemon-log line used to be the only
        // evidence of. Named `instruction_fold` since #7867.
        "instruction_fold",
        // #7867: what the 💸 segment itself measures — the `compress` and
        // `divert` rows it folds, and when the last one landed.
        "tool_output_compression",
        // #11033: compress rows per day.
        "compress_rows_per_day",
        // #7617: whether the 💸 segment can render at all — the `statusLine`
        // entry in each settings tier, its two inputs' readability, and the
        // render rule itself.
        "statusline",
        "agent_skills",
        "agent_skills_prose_hints",
        "memory",
        "search",
        "search_index_pin",
        // #9169: the project-map rows.
        "search_project_no_index",
        "search_project_duplicate_index",
        "search_project_two_checkouts",
        "search_project_map_unreadable",
        // #10535: stored-state counts from `search.project.health`.
        "search_index_orphan_parked",
        // #10042: the trusty-events bus socket — serving, absent or stale.
        "events",
        "worktrees",
        "worktree_disk",
        // #7497: the MOUNT the worktree store sits on, against
        // `disk.max_usage_pct` — the number that decides whether the next
        // worktree is created at all.
        "disk_usage",
        // #8994: count and GiB per project from the worktree ledger alone.
        "worktree_registry",
        // See #6868: this machine's Rust build settings — the shared cargo
        // target directory, the job count, and the sccache posture — plus the
        // prefix line a PM pastes into an engineer brief.
        "rust_build_env",
        // #8928 step 3: the sccache unix-socket server.
        "sccache_socket",
        // #3605: the base clone a live worktree resolves through.
        "base_clone",
        "gh_account",
        // #7311: rtk is an install dependency; never run rtk init.
        "rtk",
        // #12263: whether trusty-summarizer is on PATH.
        "summarizer",
        // #12266: the installed trusty-architect-sched and its release.
        "architect_sched",
        // #7097: whether the issues opened this week carry the milestone,
        // project and component label the ticketing standard requires.
        "issue_audit_recent",
        "oauth_token",
        "launchd_secrets",
        // #10041: the managed `.claude.json` env blocks and mode.
        "claude_json_secrets",
        "credential_reach",
        "hooks_contamination",
        "hooks_foreign_conflict",
        "hooks_build_tree_binary",
        // #12077 part 4c: `hooks_missing_tm_group` is retired.
        // #8454: the egress-guard entry in every tm-provisioned file.
        "egress_guard",
        "tcc_taint",
        "scaffold_tracking",
        "push_guard",
        // #7171: the git-maintenance-storm detection probes.
        "maintenance_config",
        "maintenance_processes",
        // #7965: each background sweep's kill switch and last pass duration.
        "background_sweeps",
        "binary_provenance",
        // #8482: the binary's own embedded skill assets against `origin/main` —
        // the row above reads a registry ledger, never the source tree.
        "bundled_asset_lag",
        // #8378 PR-C: the runtime content source, pin and sha256 (ADR-0064).
        "content",
        // #8390: assets whose advisory `requires:` this binary does not meet.
        "content_requires",
        // #5007: `sessions.json` integrity — a corrupt store blocks every write.
        "session_store",
        // #14317: a counter the daemon cannot read or write stops auto-resume.
        "resume_breaker",
        // #8980: an untrusted `session-claudes.json` seals the registry.
        "session_claudes",
        // #6556: undelivered SubagentStop records waiting on disk, or a spool
        // the hook cannot write into.
        "stop_spool",
        "stray_mcp_json",
        // #7422: what this project's sessions will NOT load, and where to opt in.
        "session_scope",
        // #6469: the tmux server globals a resurrect restore leaves unset.
        "tmux_options",
        // #8415: the launchd ProcessType of the jobs that start tmux servers.
        "launchd_process_type",
        // #12267: a daemon plist still passing the deprecated `--addr`.
        "launchd_addr_flag",
        // #8415: the observed priority of the running tmux server.
        "tmux_priority",
        // #8926: trusty-* TCP listeners against the ADR-0032 allowlist.
        "tcp_listeners",
        // #12849: the trusty-console launchd job.
        "console_launchd",
        // #13141: the assistants' plan runner launchd job.
        "plan_runner",
        // #6529: pseudo-terminal headroom — a session leak exhausts it and the
        // next spawn fails with a bare ENXIO.
        "pty_headroom",
        // #6535: whether the cloud log drain is on, where it points, and
        // whether its last pass landed.
        "log_drain",
        // #7424: this project's turn-1 startup context against its ceiling.
        "startup_context",
        // #7685: whether Claude Code's own auto memory is off for this project.
        "auto_memory",
        // #7673: every CLAUDE.md ABOVE the project root.
        "ancestor_claude_md",
        // #8988: the per-owner launch config and its last-good fallback.
        "owner_config",
        // #10973: tool-output savings per tool and per subagent.
        "savings_by_tool",
        "savings_by_subagent",
    ];
    assert_eq!(names, expected);
    // Count derived from the list above, never a standalone literal:
    // adding a check is then a one-line edit here (#4090 review LOW-1).
    assert_eq!(report.checks.len(), expected.len());
}

#[test]
fn oauth_token_check_warns_when_relocated_with_no_token_or_key() {
    // Issue #2246: the exact at-risk configuration — CLAUDE_CONFIG_DIR
    // relocated (as every managed spawn does), no stored token, no
    // resolvable OAuth env var — must Warn with an actionable hint.
    let check = build_oauth_token_check(true, false, false, None);
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("tm auth set-token"));
    assert!(check.message.contains("claude setup-token"));
}

#[test]
fn oauth_token_check_ok_when_token_stored() {
    // A stored token file resolves for a managed spawn → satisfied.
    let check = build_oauth_token_check(true, true, false, None);
    assert_eq!(check.status, CheckStatus::Ok);
}

#[test]
fn oauth_token_check_ok_when_env_var_set() {
    // A CLAUDE_CODE_OAUTH_TOKEN env var is the higher-precedence source
    // resolve_oauth_token consults → also satisfies the managed-session
    // auth requirement even without a stored token file.
    let check = build_oauth_token_check(true, false, true, None);
    assert_eq!(check.status, CheckStatus::Ok);
}

#[test]
fn oauth_token_check_warns_when_only_api_key_set() {
    // #2246 false-negative fix: ambient ANTHROPIC_API_KEY does NOT satisfy
    // the managed-session auth requirement — every managed spawn strips it
    // via `env -u ANTHROPIC_API_KEY`, so relying on it still triggers the
    // login loop. With only the API key set (no token file, no OAuth env
    // var), the check MUST still Warn. `build_oauth_token_check` no longer
    // even takes the API-key flag as an input; this test pins the behaviour
    // by driving the same relocated/no-token state the api-key-only
    // environment produces.
    let check = build_oauth_token_check(true, false, false, None);
    assert_eq!(
        check.status,
        CheckStatus::Warn,
        "an ambient ANTHROPIC_API_KEY must NOT count as managed-session auth"
    );
}

// #10581: a supervisor install logs in under the managed CLAUDE_CONFIG_DIR, so
// no stored token is expected there. A login found in that tier is Ok; a tier
// with no login evidence must still Warn.
#[test]
fn oauth_token_check_ok_when_managed_tier_holds_login() {
    let managed = tempfile::tempdir().unwrap();
    let login = managed_tier_login(managed.path());
    assert_eq!(login, None, "an empty managed tier holds no login");
    let check = build_oauth_token_check(true, false, false, login.as_deref());
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);

    let claude_json = managed.path().join(".claude.json");
    for unproven in ["{not json", r#"{"oauthAccount": null}"#] {
        std::fs::write(&claude_json, unproven).unwrap();
        assert_eq!(managed_tier_login(managed.path()), None, "{unproven}");
    }

    // The macOS login record; the secret itself stays in the Keychain.
    std::fs::write(&claude_json, r#"{"oauthAccount": {"accountUuid": "u"}}"#).unwrap();
    let login = managed_tier_login(managed.path());
    assert!(
        login.is_some(),
        "`oauthAccount` is managed-tier login evidence"
    );
    let check = build_oauth_token_check(true, false, false, login.as_deref());
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("managed CLAUDE_CONFIG_DIR"),
        "the Ok must name the managed tier: {}",
        check.message
    );

    std::fs::remove_file(&claude_json).unwrap();
    std::fs::write(managed.path().join(".credentials.json"), r#"{"k": 1}"#).unwrap();
    assert!(
        managed_tier_login(managed.path()).is_some(),
        "the Linux store counts"
    );
}

// Fail closed: empty evidence is not a login.
#[test]
fn oauth_token_check_warns_on_empty_managed_login_evidence() {
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(managed.path().join(".credentials.json"), "").unwrap();
    assert_eq!(
        managed_tier_login(managed.path()),
        None,
        "empty credentials"
    );
    std::fs::write(
        managed.path().join(".claude.json"),
        r#"{"oauthAccount": {}}"#,
    )
    .unwrap();
    let login = managed_tier_login(managed.path());
    assert_eq!(login, None, "empty oauthAccount");
    let check = build_oauth_token_check(true, false, false, login.as_deref());
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
}

#[test]
fn oauth_token_check_ok_when_not_relocated() {
    // Home unresolved → no managed config dir → the #2246 divergence
    // cannot occur (there is nothing to relocate).
    let check = build_oauth_token_check(false, false, false, None);
    assert_eq!(check.status, CheckStatus::Ok);
}

/// Counts for `repos_root`, taken from the SHARED reconciled inventory (#5947).
///
/// Why: the whole point of the fix is that doctor no longer has its own orphan
/// rule, so every worktree test here must feed it the same classification
/// `prune-worktrees` and `reconcile-worktrees` read. Computing the counts any
/// other way in a test would re-introduce the third implementation the fix
/// removed, in the one place nobody would look for it.
fn counts_for(repos_root: &std::path::Path) -> WorktreeOrphanCounts {
    let report = crate::session_manager::worktree_reconcile::reconcile_worktrees(
        repos_root,
        &[],
        &[],
        chrono::Utc::now(),
        &[],
    );
    WorktreeOrphanCounts::from_reconcile(&report)
}

#[tokio::test]
async fn worktrees_no_repos_root_is_ok() {
    // Fix 7 (#1840): absence of a managed workspace root is NORMAL — not every
    // operator uses in-project worktree sessions. Return Ok, not Warn.
    let check = check_worktrees(None, None).await;
    assert_eq!(check.status, CheckStatus::Ok);
    assert!(check.message.contains("no managed workspace"));
}

#[tokio::test]
async fn worktrees_no_orphans_is_ok() {
    // #4207: a REAL `git worktree add`, since discovery is derived from git's
    // registry — a `mkdir` is not a candidate and would make this pass for the
    // wrong reason. The fixture canonicalizes its own root, so the /tmp vs
    // /private/tmp symlink hazard (#1845 item 2) is handled there.
    let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let _wt = fx.add_worktree("session-abc");
    let check = check_worktrees(Some(&fx.repos_root), Some(counts_for(&fx.repos_root))).await;
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
}

#[tokio::test]
async fn worktrees_unowned_worktree_is_not_an_orphan() {
    // #5947 (fault 2): THE false positive. Two real worktrees, neither carrying
    // an ownership sentinel. The old probe counted every git-registered
    // worktree no live session claimed, so it warned "1 orphaned" here — and on
    // the dogfood fleet, "198 orphaned" where `prune-worktrees` and
    // `reconcile-worktrees` both found zero. A worktree with no sentinel is
    // never auto-reclaimable, so it is not an orphan.
    let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let _a = fx.add_worktree("session-live");
    let _b = fx.add_worktree("session-dead");
    let counts = counts_for(&fx.repos_root);
    assert_eq!(counts.orphaned, 0, "reconcile must report zero orphans");
    let check = check_worktrees(Some(&fx.repos_root), Some(counts)).await;
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(check.message.contains("no orphaned worktrees found"));
}

#[tokio::test]
async fn worktrees_with_orphan_is_warn() {
    // A GENUINE orphan: admitted by git, sentinel names a provably-gone owner,
    // tree clean — the same shape `clean_ownerless_admitted_worktree_is_orphaned`
    // pins on the reconcile side.
    let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let _live = fx.add_worktree("session-live");
    let dead = fx.add_worktree("session-dead");
    crate::session_manager::worktree_git_fixture::GitWorktreeFixture::stamp_reclaimable_sentinel(
        &dead,
    );
    let check = check_worktrees(Some(&fx.repos_root), Some(counts_for(&fx.repos_root))).await;
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(check.message.contains("1 orphaned"));
    // #5947 (fault 1): the hint must name the verb that exists.
    assert!(check.message.contains(WORKTREE_REMEDIATION_COMMAND));
    assert!(
        !check.message.contains("prune --worktrees"),
        "the nonexistent flag must not come back: {}",
        check.message
    );
}

#[tokio::test]
async fn worktrees_without_a_reconciled_inventory_is_unknown() {
    // #5947: no inventory means no count. Reporting Ok would hide real orphans
    // and Warn would invent them, so the probe says it could not observe.
    let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let check = check_worktrees(Some(&fx.repos_root), None).await;
    assert_eq!(check.status, CheckStatus::Unknown, "{}", check.message);
    assert!(check.message.contains("not established"));
}

// ---- Issues #4005 / #4001: doctor must observe, not infer ----

/// Spawn a throwaway HTTP listener that answers `GET /health` with `body`
/// after waiting `delay`.
///
/// Serve a canned `memory.health` answer on a temp Unix socket, after `delay`.
///
/// Why: the other probe tests point at a path nothing serves (which only ever
/// refuses), so nothing else in this suite can express "a daemon that IS
/// serving". Both #4005 (a serving daemon reported unreachable) and #4001 (a
/// wedged daemon reported healthy) are about what doctor concludes from a REAL
/// answer. #6286 moved that answer from an HTTP body to a JSON-RPC frame; the
/// shared `uds_mock` binds the socket so this file does not re-derive one.
/// What: returns the daemon handle — dropping it stops the accept loop.
/// Test: used by the #4005/#4001 tests below.
async fn spawn_health_listener(
    body: serde_json::Value,
    delay: std::time::Duration,
) -> crate::uds_mock::MockUdsDaemon {
    crate::uds_mock::spawn(move |_method: &str, _params: serde_json::Value| {
        let body = body.clone();
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(body)
        })
    })
    .await
}

/// A `/health` body from a healthy, fully-ready daemon.
fn healthy_body() -> serde_json::Value {
    serde_json::json!({
        "status": "ok",
        "daemon_state": "ready",
        "worker": {"in_flight": 0, "wedged": false, "stall_tracking_ok": true},
    })
}

/// Why (issue #4001): THE false positive. During the #3992 incident six
/// trusty-memory threads were parked in `concurrent_open::backoff_sleep_ms`
/// with a `memory_remember` hung ~1800 s, and `tm doctor` reported HEALTHY the
/// entire time — because it only ever asked "did the socket answer?". Here the
/// listener is fully live and returns a clean HTTP 200; only the body reveals
/// the wedge. Before this change doctor returned `Ok` for exactly this input.
/// What: asserts a wedge-reporting daemon is NOT `Ok`, and that the message
/// names the wedge so an operator is not sent looking elsewhere.
/// Test: itself.
#[tokio::test]
async fn memory_wedged_worker_pool_is_not_ok() {
    let body = serde_json::json!({
        "status": "ok",
        "daemon_state": "ready",
        "worker": {"in_flight": 6, "oldest_age_secs": 1800, "wedged": true},
    });
    let daemon = spawn_health_listener(body, std::time::Duration::ZERO).await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

    assert_ne!(
        check.status,
        CheckStatus::Ok,
        "a live listener over a wedged worker pool must NOT report healthy: {}",
        check.message
    );
    assert_eq!(check.status, CheckStatus::Fail);
    assert!(
        check.message.contains("WEDGED"),
        "message must name the wedge: {}",
        check.message
    );
    assert!(
        check.message.contains("1800"),
        "message must carry the observed age: {}",
        check.message
    );
}

/// Why (issue #4005): THE false negative. A daemon that is genuinely serving
/// must not be called unreachable just because `/health` is slower than the
/// probe's budget — `/health` samples RSS/CPU and enumerates file descriptors,
/// work the MCP path never does. This listener answers correctly but takes
/// 2.5 s, which the old 2 s single-shot budget turned into
/// "trusty-memory unreachable at ...".
/// What: asserts a slow-but-serving daemon reports `Ok`.
/// Test: itself.
#[tokio::test]
async fn memory_slow_but_serving_daemon_is_ok() {
    let daemon =
        spawn_health_listener(healthy_body(), std::time::Duration::from_millis(2500)).await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

    assert_eq!(
        check.status,
        CheckStatus::Ok,
        "a serving daemon that is merely slow must not be reported unreachable: {}",
        check.message
    );
    assert!(
        !check.message.contains("unreachable"),
        "message must not claim unreachable: {}",
        check.message
    );
}

/// Why (issue #4005, warm-up case): the issue explicitly notes the failure may
/// only reproduce right after a `tm` restart, and asks that the fix handle
/// warm-up specifically rather than reporting a hard failure. A warming daemon
/// is serving (recall falls back to the non-embedder path) so it is not a
/// failure; it is not fully ready either, so it is not `Ok`.
/// What: asserts warm-up is `Warn` — neither `Fail` nor `Ok`.
/// Test: itself.
#[tokio::test]
async fn memory_warming_is_warn_not_fail() {
    let body = serde_json::json!({
        "status": "ok",
        "daemon_state": "warming",
        "worker": {
            "in_flight": 1,
            "oldest_age_secs": 2,
            "wedged": false,
            "stall_tracking_ok": true,
        },
    });
    let daemon = spawn_health_listener(body, std::time::Duration::ZERO).await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

    assert_eq!(
        check.status,
        CheckStatus::Warn,
        "post-restart warm-up must be a warning, not a failure: {}",
        check.message
    );
    assert!(
        check.message.contains("WARMING"),
        "message must name the warm-up: {}",
        check.message
    );
}

/// Why (the unifying principle): a probe that times out has learned NOTHING.
/// Rendering that as `Fail` is the #4005 false negative; rendering it as `Ok`
/// would be a false positive. It must render as its own state, and that state
/// must never be healthy.
/// What: points the probe at a daemon that accepts the connection and takes a
/// minute to answer, and asserts `Unknown` — explicitly neither `Ok` nor
/// `Fail`.
/// Test: itself.
#[tokio::test]
async fn memory_timeout_is_unknown_not_fail() {
    // Accept the connection but take far longer than the budget to answer, so
    // the probe times out rather than being refused.
    let daemon = spawn_health_listener(healthy_body(), std::time::Duration::from_secs(60)).await;
    let addr = daemon.socket().display().to_string();

    let check = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        probe_health("memory", "trusty-memory", daemon.socket(), &addr),
    )
    .await
    .expect("probe must stay bounded");

    assert_eq!(
        check.status,
        CheckStatus::Unknown,
        "a timed-out probe must be UNKNOWN, not a verdict: {}",
        check.message
    );
    assert!(
        check.message.contains("could not be determined"),
        "message must say so plainly: {}",
        check.message
    );
}

/// Why (issue #4001, forward-compatibility): a daemon too old to report worker
/// occupancy cannot support a healthy verdict — doctor has no observation to
/// base one on. Claiming `Ok` there would reintroduce exactly the inference
/// this fix removes.
/// What: asserts a 2xx body with no `worker` block is `Unknown`.
/// Test: itself.
#[tokio::test]
async fn health_body_without_worker_block_is_unknown() {
    let body = serde_json::json!({"status": "ok", "daemon_state": "ready"});
    let daemon = spawn_health_listener(body, std::time::Duration::ZERO).await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

    assert_eq!(
        check.status,
        CheckStatus::Unknown,
        "no worker observation means health is undetermined: {}",
        check.message
    );
}

/// Why (issue #4001): `tm doctor` reads the same payload as `trusty-memory
/// doctor` and must reach the same verdict. A daemon whose palace-lock stall
/// detector stopped reports `status: degraded`, which mapped to `Warn` — a
/// green run on the detector's own failure. A daemon predating the detector
/// omits the field entirely while still reporting `worker.wedged`, so it never
/// reached the pre-#4001 arm: that is the 2026-09-13 incident build reading
/// HEALTHY.
/// What: asserts both shapes — reported-stopped and field-absent — are
/// `Unknown`, and that neither is `Warn` or `Ok`.
/// Test: itself.
#[tokio::test]
async fn memory_without_stall_tracking_is_unknown_not_warn() {
    let bodies = [
        serde_json::json!({
            "status": "degraded",
            "detail": "palace lock stall ticker has not run for 412s (interval 30000ms)",
            "daemon_state": "ready",
            "worker": {"in_flight": 0, "wedged": false, "stall_tracking_ok": false},
        }),
        // The incident build: worker occupancy (#3992), no stall detector.
        serde_json::json!({
            "status": "ok",
            "daemon_state": "ready",
            "worker": {"in_flight": 0, "wedged": false},
        }),
    ];
    for body in bodies {
        let daemon = spawn_health_listener(body.clone(), std::time::Duration::ZERO).await;
        let addr = daemon.socket().display().to_string();
        let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

        assert_eq!(
            check.status,
            CheckStatus::Unknown,
            "a daemon not watching its palace locks is undetermined, not a warning: {} ({body})",
            check.message
        );
        assert!(
            check.message.contains("stall detector is not reporting"),
            "message must name the detector: {}",
            check.message
        );
    }
}

/// Why: the aggregate verdict is what an operator actually reads. If a single
/// `Unknown` could still fold into an `Ok` report, the third state would be
/// cosmetic.
/// What: asserts `Unknown` outranks `Ok` and `Warn` but not `Fail`.
/// Test: itself.
#[test]
fn unknown_never_aggregates_to_ok() {
    let report = DoctorReport::from_checks(vec![
        DoctorCheck::new("a", CheckStatus::Ok, "fine"),
        DoctorCheck::new("b", CheckStatus::Unknown, "no idea"),
    ]);
    assert_eq!(report.overall, CheckStatus::Unknown);

    let with_warn = DoctorReport::from_checks(vec![
        DoctorCheck::new("a", CheckStatus::Warn, "meh"),
        DoctorCheck::new("b", CheckStatus::Unknown, "no idea"),
    ]);
    assert_eq!(with_warn.overall, CheckStatus::Unknown);

    // A real failure still outranks an unknown — a known problem is more
    // actionable than an undetermined one.
    let with_fail = DoctorReport::from_checks(vec![
        DoctorCheck::new("a", CheckStatus::Unknown, "no idea"),
        DoctorCheck::new("b", CheckStatus::Fail, "broken"),
    ]);
    assert_eq!(with_fail.overall, CheckStatus::Fail);
}

/// 🔴 #7259: the four "which workspaces are live" probes drop a claim only when
/// a liveness probe ANSWERED and found the session gone.
///
/// Why: `Live` covers both "the session is running" and "nothing could
/// establish that it is not", and collapsing those two would let a tmux outage
/// promote an unmanaged cwd to a managed workspace and hand every base-clone
/// and hooks probe a shorter list than the fleet actually holds.
#[test]
fn live_workspace_paths_drops_only_claims_a_probe_found_gone() {
    let gone = PathBuf::from("/srv/projects/acme");
    let still_here = PathBuf::from("/srv/projects/beta");
    let claims = LiveClaims::foreign(vec![
        WorkspaceClaim::with_liveness("tm-gone", &gone, ClaimLiveness::SessionGone),
        WorkspaceClaim::with_liveness("tm-still-here", &still_here, ClaimLiveness::Live),
    ]);
    assert_eq!(live_workspace_paths(&claims), vec![still_here]);
}

/// #12224: a cwd claim and a fail-closed claim name no provisioned workspace,
/// so the doctor's workspace list keeps only `workspace_path` claims.
#[test]
fn live_workspace_paths_keeps_only_workspace_claims_12224() {
    let workspace = PathBuf::from("/srv/projects/acme");
    let claims = LiveClaims::foreign(vec![
        WorkspaceClaim::with_liveness("tm-ws", &workspace, ClaimLiveness::Live),
        WorkspaceClaim::cwd(
            "tm-cwd",
            "/srv/projects/acme/.worktrees/a",
            ClaimLiveness::Live,
        ),
        WorkspaceClaim::unverifiable("<unverifiable>"),
    ]);
    assert_eq!(live_workspace_paths(&claims), vec![workspace]);
}

/// See #6868: the report carries the `rust_build_env` row, and the row is
/// harmless in a project that is not Rust.
///
/// Why: the check is registered in `run_doctor_with_claims`, and the
/// registration is the one part `doctor_rust_build_env_tests.rs` cannot prove —
/// it drives the module directly. This proves the wiring, and proves the row
/// never turns a non-Rust project's report red, which is the failure that would
/// make every operator stop reading `tm doctor` output.
#[tokio::test]
async fn doctor_report_includes_rust_build_env_row() {
    let project = tempfile::tempdir().expect("temp project");
    std::fs::write(project.path().join("package.json"), "{}").expect("a non-Rust marker");

    let report = run_doctor(Some(project.path()), None, &[], None).await;
    let row = report
        .checks
        .iter()
        .find(|c| c.name == "rust_build_env")
        .expect("the rust_build_env row must be registered");

    assert_eq!(
        row.status,
        CheckStatus::Ok,
        "a non-Rust project must not be warned about a cargo target directory: {}",
        row.message
    );
    assert!(
        row.message.contains("not applicable"),
        "the row must say why it did nothing: {}",
        row.message
    );
}

/// Why (#8751): `tm doctor` read `worker.wedged` but never `worker.stalled_lock`,
/// so a palace lock held far past `TRUSTY_DOCTOR_LOCK_STALL_SECS` while the
/// daemon's own wedge line (420 s by default) had not yet tripped left the
/// memory row green with "workers progressing". `trusty-memory doctor` warns on
/// the same payload.
/// What: a healthy-looking body carrying a `stalled_lock` held for a day is not
/// `Ok`, and the message names the lock kind, the palace and the age.
/// Test: itself.
#[tokio::test]
async fn memory_stalled_palace_lock_is_not_ok() {
    let body = serde_json::json!({
        "status": "ok",
        "daemon_state": "ready",
        "worker": {
            "in_flight": 0,
            "wedged": false,
            "stall_tracking_ok": true,
            "stalled_lock": {"palace": "p-held", "lock": "write", "age_secs": 86_400},
        },
    });
    let daemon = spawn_health_listener(body, std::time::Duration::ZERO).await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;

    assert_ne!(
        check.status,
        CheckStatus::Ok,
        "a palace lock held past the stall threshold must not read healthy: {}",
        check.message
    );
    for needle in ["p-held", "write", "86400"] {
        assert!(
            check.message.contains(needle),
            "message must name `{needle}`: {}",
            check.message
        );
    }
}

#[tokio::test]
async fn memory_protocol_mismatch_is_warn_with_the_reason() {
    // #9538: a daemon from another release answers health fine; the row must
    // say the protocol is the problem, not read as healthy or as "down".
    let daemon = crate::uds_mock::spawn_with_protocol(
        99,
        crate::uds_mock::always(serde_json::json!({"status": "ok"})),
    )
    .await;
    let addr = daemon.socket().display().to_string();
    let check = probe_health("memory", "trusty-memory", daemon.socket(), &addr).await;
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert!(check.message.contains("protocol"), "{check:?}");
}

/// Why (#10530): the doctor must accept the legacy basename and the registry id
/// until index naming adopts the latter, current form first.
/// Test: itself.
#[test]
fn accepted_ids_include_legacy_and_registry_forms() {
    use crate::project::accepted_index_ids_for as accepted_ids_for;
    let root = std::path::Path::new("/x/cto");
    let reg = trusty_common::RegisteredProject::new("cto", "acme/cto");
    let ids = accepted_ids_for(root, Some(&reg));
    assert_eq!(ids[0], "cto", "current form first");
    assert!(ids.contains(&trusty_common::derive_registry_index_id("cto", "acme/cto")));
    assert_eq!(accepted_ids_for(root, None), vec!["cto".to_string()]);
}

/// Why (#10530 review): a root with no file name (`/`, a launchd daemon with no
/// project dir) yields no id; the doctor must print a placeholder, not panic.
/// Test: itself.
#[test]
fn a_root_with_no_file_name_yields_no_ids_and_no_panic() {
    use crate::project::accepted_index_ids_for;
    assert!(accepted_index_ids_for(std::path::Path::new("/"), None).is_empty());
    assert_eq!(
        expected_search_index_id(Some(std::path::Path::new("/"))),
        ""
    );
}

/// #11885: the battery `run_doctor_for_manager` runs bounds the inventory.
/// An inventory that never finishes costs the `worktrees` row; the outer guard
/// turns a missing bound into a failure. #12500: with nothing recorded, that row
/// says the unscanned count was not established — never a bare "timed out".
#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn a_never_finishing_inventory_yields_the_unestablished_partial_row() {
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    let root = tempfile::tempdir().expect("repos root");
    let active = LiveClaims::foreign(Vec::new());
    let nothing_recorded = ScanProgress::default();
    let battery = battery_with_inventory(
        None,
        root.path(),
        &active,
        std::future::pending::<InventoryOutcome>(),
        &nothing_recorded,
        std::time::Duration::from_millis(50),
    );
    let checks = tokio::time::timeout(std::time::Duration::from_secs(60), battery)
        .await
        .expect("the battery waited on the inventory: the call site is unbounded");

    let rows: Vec<&DoctorCheck> = checks.iter().filter(|c| c.name == "worktrees").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].status, CheckStatus::Unknown);
    let msg = &rows[0].message;
    assert!(msg.contains("unscanned count not established"), "{msg}");
    assert!(!msg.contains("timed out"), "{msg}");
}

/// #12500: the scan's thread is held inside one call past doctor's OUTER bound
/// (a stop probe that blocks, standing in for an overrunning `git`), so the
/// bound wins the race. The row still states the counts the scan recorded
/// before it was held — `Warn` on the orphan it found — never "timed out".
#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn an_inventory_stuck_past_the_outer_limit_keeps_its_recorded_counts() {
    use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
    use crate::session_manager::worktree_reconcile::reconcile_worktrees_until;
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    let fx = GitWorktreeFixture::new();
    // Paths classify in order: the checkout, `a-first` (orphaned), `z-last`.
    let first = fx.add_worktree("a-first");
    GitWorktreeFixture::stamp_reclaimable_sentinel(&first);
    fx.add_worktree("z-last");
    let now = chrono::Utc::now();
    // A full scan's last stop question is the one before `z-last`.
    let asked = std::cell::Cell::new(0usize);
    let count_only = || {
        asked.set(asked.get() + 1);
        false
    };
    let _ = reconcile_worktrees_until(
        &fx.repos_root,
        &[],
        &[],
        now,
        &[],
        &count_only,
        &Default::default(),
    );
    let last_question = asked.get();

    let progress = std::sync::Arc::new(ScanProgress::default());
    let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let scan_progress = std::sync::Arc::clone(&progress);
    let repos_root = fx.repos_root.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let asked = std::cell::Cell::new(0usize);
        let held = || {
            asked.set(asked.get() + 1);
            if asked.get() == last_question {
                let _ = reached_tx.send(());
                // Held until the test releases it, long after the outer bound.
                let _ = release_rx.recv();
            }
            false
        };
        reconcile_worktrees_until(&repos_root, &[], &[], now, &[], &held, &scan_progress)
    });
    reached_rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the scan never reached its last path");

    let active = LiveClaims::foreign(Vec::new());
    let battery = battery_with_inventory(
        None,
        &fx.repos_root,
        &active,
        async move {
            let _ = scan.await;
            InventoryOutcome::Unavailable
        },
        &progress,
        std::time::Duration::from_millis(50),
    );
    let checks = tokio::time::timeout(std::time::Duration::from_secs(60), battery)
        .await
        .expect("the battery waited on the held scan: the call site is unbounded");
    let _ = release_tx.send(());

    let rows: Vec<&DoctorCheck> = checks.iter().filter(|c| c.name == "worktrees").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let msg = &rows[0].message;
    assert_eq!(rows[0].status, CheckStatus::Warn, "{msg}");
    assert!(msg.contains("at least 1 orphaned, 1 unscanned"), "{msg}");
    assert!(!msg.contains("timed out"), "{msg}");
}

/// #12218: a scan that stopped at its deadline costs only the `worktrees` row,
/// and every other check runs. #12500: that row states the partial counts the
/// scan had, never a bare "timed out" and never a complete count.
#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn a_deadline_reached_inventory_yields_the_partial_row_and_the_rest_still_run() {
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    let root = tempfile::tempdir().expect("repos root");
    let active = LiveClaims::foreign(Vec::new());
    let limit = std::time::Duration::from_secs(5);
    let partial = PartialInventory {
        orphaned: 0,
        classified: 2,
        unscanned: Some(5),
    };
    let checks = battery_with_inventory(
        None,
        root.path(),
        &active,
        async move { InventoryOutcome::DeadlineReached(partial) },
        &ScanProgress::default(),
        limit,
    )
    .await;

    let rows: Vec<&DoctorCheck> = checks.iter().filter(|c| c.name == "worktrees").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].status, CheckStatus::Unknown);
    let msg = &rows[0].message;
    assert!(msg.contains("at least 0 orphaned, 5 unscanned"), "{msg}");
    assert!(!msg.contains("timed out"), "{msg}");
    for later in ["worktree_disk", "rust_build_env"] {
        assert!(
            checks.iter().any(|c| c.name == later),
            "`{later}` must still run after a timed-out inventory; got {:?}",
            checks.iter().map(|c| &c.name).collect::<Vec<_>>()
        );
    }
}

/// #12500: a real inventory whose deadline passes reaches the `worktrees` row as
/// a bounded partial result — what was found and what was not measured — not
/// as the bare timeout row it was on `origin/main`.
#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn a_deadline_hit_on_a_real_inventory_reports_the_partial_scan() {
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    fx.add_worktree("deadline-a");
    fx.add_worktree("deadline-b");
    let store = crate::test_support::hermetic_temp_dir();
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(store.path().to_path_buf())
            .await,
    );
    let mgr = state.session_manager().await;
    let active = LiveClaims::foreign(Vec::new());
    // The deadline has already passed when the scan starts.
    let progress = std::sync::Arc::new(ScanProgress::default());
    let inventory = gather_worktree_counts(
        &mgr,
        &fx.repos_root,
        &[],
        std::time::Instant::now(),
        &progress,
    );
    let checks = battery_with_inventory(
        None,
        &fx.repos_root,
        &active,
        inventory,
        &progress,
        std::time::Duration::from_secs(30),
    )
    .await;

    let rows: Vec<&DoctorCheck> = checks.iter().filter(|c| c.name == "worktrees").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].status, CheckStatus::Unknown, "{}", rows[0].message);
    let msg = &rows[0].message;
    assert!(msg.contains("at least 0 orphaned"), "{msg}");
    assert!(msg.contains("unscanned count not established"), "{msg}");
    assert!(!msg.contains("timed out"), "{msg}");
}

/// #12500: a scan stopped mid-classification is `Warn` once it has found an
/// orphan, and `Unknown` when it has not — never `Ok`, since a path went
/// unexamined. The stop fires before the last path, so one path is unscanned.
#[test]
fn a_stopped_scan_row_is_warn_with_an_orphan_and_unknown_without() {
    use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
    use crate::session_manager::worktree_reconcile::reconcile_worktrees_until;
    for (orphan, status) in [(true, CheckStatus::Warn), (false, CheckStatus::Unknown)] {
        let fx = GitWorktreeFixture::new();
        // Paths classify in order: the checkout, `a-first`, then `z-last`.
        let first = fx.add_worktree("a-first");
        if orphan {
            GitWorktreeFixture::stamp_reclaimable_sentinel(&first);
        }
        fx.add_worktree("z-last");
        let now = chrono::Utc::now();
        let asked = std::cell::Cell::new(0usize);
        let count_only = || {
            asked.set(asked.get() + 1);
            false
        };
        let _ = reconcile_worktrees_until(
            &fx.repos_root,
            &[],
            &[],
            now,
            &[],
            &count_only,
            &Default::default(),
        );
        let last_question = asked.get();
        asked.set(0);
        let stop_before_last = || {
            asked.set(asked.get() + 1);
            asked.get() >= last_question
        };
        let InventoryScan::Stopped(partial) = reconcile_worktrees_until(
            &fx.repos_root,
            &[],
            &[],
            now,
            &[],
            &stop_before_last,
            &Default::default(),
        ) else {
            panic!("the stop fires before the last path, so the scan must stop");
        };
        let found = usize::from(orphan);
        assert_eq!(partial.unscanned, Some(1), "{partial:?}");
        assert_eq!(partial.orphaned, found, "{partial:?}");

        let row = partial_worktrees_row(partial);
        assert_eq!(row.status, status, "{}", row.message);
        let floor = format!("at least {found} orphaned, 1 unscanned");
        assert!(row.message.contains(&floor), "{}", row.message);
        assert_eq!(
            row.message.contains(WORKTREE_REMEDIATION_COMMAND),
            orphan,
            "{}",
            row.message
        );
    }
}

/// #12218: the battery runs with no counts and its row is replaced, so a finished
/// inventory's counts must still reach the `worktrees` row.
#[tokio::test]
// #12689: hermetic, so it writes `$HOME`, `PATH` and the search socket.
#[serial_test::serial]
#[serial_test::serial(search_socket)]
async fn a_finished_inventory_puts_its_counts_in_the_worktrees_row() {
    let _env = super::hang_tests::HermeticDoctorEnv::enter();
    let root = tempfile::tempdir().expect("repos root");
    let active = LiveClaims::foreign(Vec::new());
    let counts = WorktreeOrphanCounts {
        total: 7,
        live: 3,
        unknown: 4,
        orphaned: 0,
    };
    let checks = battery_with_inventory(
        None,
        root.path(),
        &active,
        async move { InventoryOutcome::Counts(counts) },
        &ScanProgress::default(),
        std::time::Duration::from_secs(30),
    )
    .await;
    let rows: Vec<&DoctorCheck> = checks.iter().filter(|c| c.name == "worktrees").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].status, CheckStatus::Ok, "{}", rows[0].message);
    assert!(
        rows[0].message.contains("7 worktree(s) examined"),
        "{}",
        rows[0].message
    );
}

/// #12218: the inventory bound fits the 15 s budget `tm doctor` is held to,
/// with room for the rest of the battery and the daemon rows.
#[test]
fn the_worktree_inventory_bound_fits_the_doctor_budget() {
    let budget = std::time::Duration::from_secs(15);
    assert!(
        WORKTREE_INVENTORY_TIMEOUT * 3 / 2 < budget,
        "{WORKTREE_INVENTORY_TIMEOUT:?} leaves no room under the {budget:?} doctor budget"
    );
}

/// #11885: a timeout row replaces the `worktrees` row that read the missing
/// count as "unavailable", and a row with no namesake is appended.
#[test]
fn replace_row_swaps_the_named_check_and_appends_a_missing_one() {
    use crate::core::doctor_bounded::timeout_row;
    let mut checks = vec![
        DoctorCheck::new("agents", CheckStatus::Ok, "fine"),
        DoctorCheck::new("worktrees", CheckStatus::Unknown, "inventory unavailable"),
    ];
    replace_row(
        &mut checks,
        timeout_row("worktrees", WORKTREE_INVENTORY_TIMEOUT),
    );
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[1].status, CheckStatus::Unknown);
    assert!(
        checks[1].message.contains("timed out"),
        "{}",
        checks[1].message
    );

    replace_row(
        &mut checks,
        timeout_row("hook-interpreter", WORKTREE_INVENTORY_TIMEOUT),
    );
    assert_eq!(checks.len(), 3);
    assert_eq!(checks[2].name, "hook-interpreter");
}
