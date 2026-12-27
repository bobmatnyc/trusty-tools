//! `tctl install` outside, and inside, a project folder (#13727).
//!
//! Why: the exit code is a fold over three modules (ensure stages, verify tail,
//! install report), so these tests run the real stages through the real fold.
//! Only the per-daemon probe is replaced, and both daemon sockets point at
//! absent paths, so no test reaches the operator's daemons.
//! Test: this file is the tests.

use std::path::Path;

use super::install_report::{InstallOutcome, InstallReport};
use crate::commands::ensure::identity::tests::{git_project, write_pin};
use crate::commands::probe::health_str;
use crate::commands::test_support::{clear_env, set_env, tools_state_dir, ENV_TEST_LOCK};
use crate::commands::verify_tail::{
    ensure_lines, project_stages, run_verify_tail_with, verdict, VerifyRow, VerifyTailReport,
};
use trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV;
use trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV;

/// The verify tail of `tctl install trusty-search` run as uid 1000 in `root`,
/// with the daemon probe answering `health`.
fn tail_in(root: &Path, health: &str) -> VerifyTailReport {
    tail_with_home(root, None, health)
}

/// [`tail_in`] with `home` as the user's home folder.
fn tail_with_home(root: &Path, home: Option<&Path>, health: &str) -> VerifyTailReport {
    let _g = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sockets = tempfile::tempdir().expect("tempdir");
    set_env(TRUSTY_SEARCH_SOCKET_ENV, &sockets.path().join("s.sock"));
    set_env(TRUSTY_MEMORY_SOCKET_ENV, &sockets.path().join("m.sock"));
    let selected: Vec<_> = crate::commands::stable_set::daemon_members()
        .into_iter()
        .filter(|m| m.crate_name == "trusty-search")
        .collect();
    let report = run_verify_tail_with(
        &selected,
        true,
        || project_stages(Some(1000), root, home),
        |m, _| VerifyRow {
            member: m.crate_name.clone(),
            health: health.to_owned(),
            kickstarted: false,
            required: true,
            soft: false,
            budget_exhausted: false,
            down_state: None,
            verify_bootstrapped: false,
            not_applicable: None,
        },
    );
    clear_env(&[TRUSTY_SEARCH_SOCKET_ENV, TRUSTY_MEMORY_SOCKET_ENV]);
    assert_eq!(report.members.len(), 1, "trusty-search is verified once");
    report
}

/// Exit code of an install whose one member landed and whose tail is `verify`.
fn install_exit(verify: VerifyTailReport) -> i32 {
    let (service_ok, service_detail) = InstallOutcome::service_not_attempted();
    InstallReport::build(vec![InstallOutcome {
        member: "trusty-search".to_owned(),
        ok: true,
        detail: "installed".to_owned(),
        service_ok,
        service_detail,
        shadow_ok: true,
        shadow_detail: String::new(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }])
    .with_verify(verify)
    .exit_code()
}

/// The last line of a run that skipped every project-bound stage.
const ALL_SKIPPED: &str =
    "PASSED, except skipped (no project folder): mcp-json, index-register, palace-create";

/// REGRESSION (#13727, #13454): a successful install outside a project exited 2.
///
/// What: a plain folder gives exit 0, one skip row per project-bound stage with
/// the command to run, no `.mcp.json` written (#13454), and a last line that
/// names the skipped stages and does not say VERIFIED.
#[test]
fn no_project_folder_installs_with_exit_0_and_names_the_skip_13727() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report = tail_in(dir.path(), "healthy");
    assert_eq!(
        ensure_lines(&report),
        [
            "ensure               ok",
            "mcp-json             skipped, no project folder; run `tctl ensure` inside a project folder",
            "index-register       skipped, no project folder; run `tctl ensure` inside a project folder",
            "palace-create        skipped, no project folder; run `tctl ensure` inside a project folder",
        ]
    );
    assert_eq!(verdict(&report).0, ALL_SKIPPED);
    assert!(!dir.path().join(".mcp.json").exists());
    assert_eq!(install_exit(report), 0);
}

/// REGRESSION (#12443 AC1, #13349 AC2): the clean-host rerun ran `tctl install`
/// as uid 10001 from `/`, which that user cannot write, and exited 2 on the
/// `.mcp.json` patch alone.
///
/// What: a read-only plain folder installs with exit 0 and gets no `.mcp.json`.
#[cfg(unix)]
#[test]
fn a_read_only_non_project_cwd_installs_with_exit_0_13454() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let set_mode = |mode| {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).expect("chmod")
    };
    set_mode(0o555);
    let report = tail_in(dir.path(), "healthy");
    let wrote = dir.path().join(".mcp.json").exists();
    set_mode(0o755);
    assert!(!wrote, "no .mcp.json outside a project folder");
    assert!(report.ensure_ok, "{:?}", ensure_lines(&report));
    assert_eq!(verdict(&report).0, ALL_SKIPPED);
    assert_eq!(install_exit(report), 0);
}

/// REGRESSION (#13454): the install tail patched `.mcp.json` in a folder it could
/// not examine, which may be no project.
///
/// What: a `.git` link to itself makes the folder check fail for every user,
/// root included. No file is written, an existing one stays byte-identical, and
/// the install exits 2 with the reason.
#[cfg(unix)]
#[test]
fn an_unexaminable_folder_installs_with_exit_2_and_no_mcp_json_13454() {
    let before = "{ \"mcpServers\": {} }\n\n";
    for seeded in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = dir.path().join(".git");
        std::os::unix::fs::symlink(&git, &git).expect("symlink");
        let mcp = dir.path().join(".mcp.json");
        if seeded {
            std::fs::write(&mcp, before).expect("write");
        }
        let report = tail_in(dir.path(), "healthy");
        let after = std::fs::read_to_string(&mcp).ok();
        assert_eq!(after.as_deref(), seeded.then_some(before));
        assert!(!dir.path().join(".mcp.json.bak").exists());
        let lines = ensure_lines(&report);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[1].starts_with("mcp-json             FAILED   cannot tell"),
            "{lines:?}"
        );
        assert_eq!(verdict(&report).0, "NOT VERIFIED");
        assert_eq!(install_exit(report), 2);
    }
}

/// Why (#13727): the skip must not hide an unhealthy daemon.
#[test]
fn a_health_failure_outside_a_project_still_exits_2_13727() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report = tail_in(dir.path(), health_str::DOWN);
    assert_eq!(report.ensure_skipped.len(), 3);
    assert_eq!(verdict(&report).0, "NOT VERIFIED");
    assert_eq!(install_exit(report), 2);
}

/// Why (#13454): skipping the patch outside a project must not hide a failed
/// patch inside one.
/// What: in a git repository `.mcp.json` is a directory, so its patch fails.
#[test]
fn a_failed_mcp_patch_inside_a_project_still_exits_2_13454() {
    let (_tmp, root) = git_project("widget", None);
    std::fs::create_dir(root.join(".mcp.json")).expect("mkdir");
    let report = tail_in(&root, "healthy");
    assert!(!report.ensure_ok);
    assert!(report.ensure_skipped.is_empty());
    assert_eq!(install_exit(report), 2);
}

/// Why (#13727): a palace failure inside a project is a failure, not a skip.
/// What: a git repository whose palace pin cannot be parsed.
#[test]
fn a_palace_create_failure_inside_a_project_exits_2_13727() {
    let (_tmp, root) = git_project("widget", None);
    write_pin(&root, "palace: [unclosed\n");
    let report = tail_in(&root, "healthy");
    assert!(report.ensure_skipped.is_empty());
    assert_eq!(verdict(&report).0, "NOT VERIFIED");
    assert_eq!(install_exit(report), 2);
}

/// Why (#13727): an empty git repository is a project, so nothing is skipped
/// and the last line still reads VERIFIED.
#[test]
fn an_empty_git_repository_verifies_with_no_skip_13727() {
    let (_tmp, root) = git_project("widget", None);
    let report = tail_in(&root, "healthy");
    assert!(report.ensure_skipped.is_empty());
    assert_eq!(verdict(&report).0, "VERIFIED");
    assert_eq!(install_exit(report), 0);
}

/// REGRESSION (#13727): `tm install` writes `~/.trusty-tools`, a project marker,
/// before the verify tail, so the home folder read as a project.
///
/// What: the home folder and a plain folder below it both install with exit 0,
/// the three skip rows and a last line that names them.
#[test]
fn a_home_with_trusty_tools_installs_with_exit_0_and_names_the_skip_13727() {
    let home = tempfile::tempdir().expect("tempdir");
    let plain = home.path().join("Downloads");
    std::fs::create_dir_all(&plain).expect("mkdir");
    std::fs::create_dir(tools_state_dir(home.path())).expect("mkdir");
    for root in [home.path(), plain.as_path()] {
        let report = tail_with_home(root, Some(home.path()), "healthy");
        let lines = ensure_lines(&report);
        assert_eq!(lines.len(), 4, "{}: {lines:?}", root.display());
        for line in &lines[1..] {
            assert!(line.contains("skipped, no project folder; run"), "{line}");
        }
        assert_eq!(verdict(&report).0, ALL_SKIPPED);
        assert_eq!(install_exit(report), 0);
    }
}
