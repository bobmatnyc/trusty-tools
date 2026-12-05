//! Tests for the stale trusty-* MCP server check (#12715).
//!
//! The version probes run a real `--version` script that the test replaces
//! under the recorded launch, so a hard-coded or build-time version fails them.

use std::path::{Path, PathBuf};

use super::*;
use crate::core::doctor::CheckStatus;
use crate::core::mcp_version_drift_render::{doctor_rows, merge_notice, notice_json};

const EVENT: &str = "UserPromptSubmit";

/// Write an executable `trusty-fake-mcp` printing `body` for `--version`.
fn install(bin_dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin_dir.join("trusty-fake-mcp");
    // Replace by rename, as `cargo install` does, so the old inode is untouched.
    let tmp = bin_dir.join(".trusty-fake-mcp.new");
    std::fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::rename(&tmp, &path).expect("rename");
    path
}

fn claude() -> Option<ClaudeIdentity> {
    Some(ClaudeIdentity {
        pid: 4242,
        start_time: 1_700_000_000,
    })
}

/// Launch one session over a binary reporting `launch`, then install `now`,
/// then run the next prompt's check.
fn launch_then_upgrade(launch: &str, now: &str) -> (tempfile::TempDir, Vec<Drift>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), launch);
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-browser".to_owned(), bin.clone())];
    let first = on_prompt(
        &dir,
        "s-1",
        Some("tm-quiet-falcon".into()),
        claude(),
        || servers.clone(),
        probe_installed_version,
    )
    .expect("first prompt records");
    assert!(first.is_empty(), "the launch prompt raises nothing");
    install(tmp.path(), now);
    let found = on_prompt(
        &dir,
        "s-1",
        Some("tm-quiet-falcon".into()),
        claude(),
        Vec::new,
        probe_installed_version,
    )
    .expect("second prompt checks");
    (tmp, found)
}

#[test]
fn a_binary_replaced_under_a_running_server_is_reported() {
    let (_tmp, found) = launch_then_upgrade(
        "echo 'trusty-browser-mcp 0.7.0'",
        "echo 'trusty-browser-mcp 0.11.0'",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].running.as_str(), found[0].installed.as_str()),
        ("0.7.0", "0.11.0")
    );
    let notice = notice_json(EVENT, &found).expect("a notice");
    let text = notice["systemMessage"].as_str().expect("systemMessage");
    for needle in [
        "trusty-browser",
        "0.7.0",
        "0.11.0",
        "`/mcp`",
        "`tm session restart tm-quiet-falcon`",
    ] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
    assert_eq!(notice["hookSpecificOutput"]["additionalContext"], text);
    let rows = doctor_rows(&found);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CheckStatus::Warn);
    for needle in [
        "tm-quiet-falcon",
        "trusty-browser",
        "0.7.0",
        "0.11.0",
        "tm session restart tm-quiet-falcon",
    ] {
        assert!(
            rows[0].message.contains(needle),
            "row lacks {needle}: {}",
            rows[0].message
        );
    }
}

#[test]
fn equal_versions_raise_no_notice_and_no_row() {
    let (_tmp, found) = launch_then_upgrade("echo 'trusty-x 0.11.0'", "echo 'trusty-x 0.11.0'");
    assert!(found.is_empty());
    assert!(notice_json(EVENT, &found).is_none());
    assert!(doctor_rows(&found).is_empty());
}

#[test]
fn a_newer_running_version_raises_no_notice() {
    let (_tmp, found) = launch_then_upgrade("echo 'trusty-x 0.12.0'", "echo 'trusty-x 0.11.0'");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn an_unreadable_installed_version_raises_no_notice() {
    for now in ["exit 1", "echo 'no version here'", "exit 0"] {
        let (_tmp, found) = launch_then_upgrade("echo 'trusty-x 0.7.0'", now);
        assert!(found.is_empty(), "{now}: {found:?}");
        assert!(notice_json(EVENT, &found).is_none());
        assert!(doctor_rows(&found).is_empty());
    }
}

#[test]
fn an_installed_binary_that_vanished_raises_no_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin.clone())];
    on_prompt(&dir, "s-1", None, None, || servers, probe_installed_version).expect("record");
    std::fs::remove_file(&bin).expect("rm");
    let found =
        on_prompt(&dir, "s-1", None, None, Vec::new, probe_installed_version).expect("check");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_server_unreadable_at_launch_is_not_recorded() {
    let (_tmp, found) = launch_then_upgrade("exit 3", "echo 'trusty-x 0.11.0'");
    assert!(found.is_empty(), "no launch version, no notice: {found:?}");
}

#[test]
fn a_record_from_another_claude_is_replaced_not_compared() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin.clone())];
    on_prompt(
        &dir,
        "s-1",
        None,
        claude(),
        || servers.clone(),
        probe_installed_version,
    )
    .expect("record");
    install(tmp.path(), "echo 'trusty-x 0.11.0'");
    let restarted = Some(ClaudeIdentity {
        pid: 5151,
        start_time: 1_700_000_500,
    });
    let found = on_prompt(
        &dir,
        "s-1",
        None,
        restarted,
        || servers.clone(),
        probe_installed_version,
    )
    .expect("re-record");
    assert!(
        found.is_empty(),
        "a restarted claude runs fresh servers: {found:?}"
    );
    let record = load_record(&dir, "s-1").expect("read").expect("present");
    assert_eq!(record.claude, restarted);
    assert_eq!(record.servers[0].version, "0.11.0");
}

#[test]
fn doctor_skips_a_record_whose_claude_is_gone() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin)];
    write_launch_record(
        &dir,
        "live",
        None,
        claude(),
        &servers,
        probe_installed_version,
    )
    .expect("live");
    write_launch_record(
        &dir,
        "dead",
        None,
        Some(ClaudeIdentity {
            pid: 1,
            start_time: 1,
        }),
        &servers,
        probe_installed_version,
    )
    .expect("dead");
    write_launch_record(
        &dir,
        "unknown",
        None,
        None,
        &servers,
        probe_installed_version,
    )
    .expect("unknown");
    install(tmp.path(), "echo 'trusty-x 0.11.0'");
    let found = live_drifts(&dir, |c| c.pid == 4242, probe_installed_version);
    let sessions: Vec<&str> = found.iter().map(|d| d.session_id.as_str()).collect();
    assert_eq!(sessions, ["live"]);
}

#[test]
fn a_corrupt_record_reads_as_no_record() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = records_dir_at(tmp.path());
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("s-1.json"), "{not json").expect("write");
    assert_eq!(load_record(&dir, "s-1").expect("read"), None);
    assert!(load_records(&dir).is_empty());
}

#[test]
fn an_unwritable_record_dir_is_an_error_not_a_silent_success() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let blocker = tmp.path().join("file");
    std::fs::write(&blocker, "x").expect("write");
    let dir = blocker.join("records");
    let err = on_prompt(&dir, "s-1", None, None, Vec::new, probe_installed_version)
        .expect_err("a record under a file cannot be written");
    assert!(matches!(err, DriftError::Io { .. }), "{err}");
}

#[test]
fn a_session_id_with_a_path_separator_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for bad in ["", "../x", "a/b", ".hidden"] {
        let err = write_launch_record(tmp.path(), bad, None, None, &[], probe_installed_version)
            .expect_err(bad);
        assert!(matches!(err, DriftError::BadSessionId(_)), "{bad}: {err}");
    }
}

#[test]
fn version_output_parses_name_space_version() {
    assert_eq!(
        parse_version_output("trusty-browser-mcp 0.11.0\n").as_deref(),
        Some("0.11.0")
    );
    assert_eq!(parse_version_output("v1.2.3").as_deref(), Some("1.2.3"));
    assert_eq!(
        parse_version_output("trusty-x 2.0.0-beta.1").as_deref(),
        Some("2.0.0-beta.1")
    );
    assert_eq!(parse_version_output("no version"), None);
}

#[test]
fn only_trusty_stdio_servers_are_tracked() {
    let config = serde_json::json!({"mcpServers": {
        "trusty-browser": {"type": "stdio", "command": "/x/trusty-browser-mcp", "args": []},
        "trusty-memory": {"command": "trusty-memory"},
        "remote": {"type": "http", "url": "https://example.invalid"},
        "other": {"type": "stdio", "command": "npx"},
    }});
    let mut got = trusty_stdio_servers(&config);
    got.sort();
    assert_eq!(
        got,
        [
            (
                "trusty-browser".to_owned(),
                "/x/trusty-browser-mcp".to_owned()
            ),
            ("trusty-memory".to_owned(), "trusty-memory".to_owned()),
        ]
    );
}

#[test]
fn servers_are_read_from_user_scope_and_project_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir");
    let bin = install(&bin_dir, "echo 'trusty-x 0.1.0'");
    let config_dir = tmp.path().join("config");
    std::fs::create_dir_all(&config_dir).expect("mkdir");
    let user = serde_json::json!({"mcpServers": {"trusty-user": {"type": "stdio", "command": "trusty-fake-mcp"}}});
    std::fs::write(config_dir.join(".claude.json"), user.to_string()).expect("write");
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(&cwd).expect("mkdir");
    let project = serde_json::json!({"mcpServers": {
        "trusty-proj": {"command": bin.display().to_string()},
        "trusty-missing": {"command": "trusty-not-installed-anywhere-12715"},
    }});
    std::fs::write(cwd.join(".mcp.json"), project.to_string()).expect("write");
    let got = session_servers(&cwd, Some(&config_dir), None, Some(bin_dir.as_os_str()));
    let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["trusty-user", "trusty-proj"]);
    assert!(got.iter().all(|(_, b)| *b == bin));
}

#[test]
fn a_notice_merges_after_the_task_stamp() {
    let (_tmp, found) = launch_then_upgrade("echo 'trusty-x 0.7.0'", "echo 'trusty-x 0.8.0'");
    let stamp = crate::core::turn_task_stamp::hook_output("Task: ar-T0b");
    let merged = merge_notice(Some(stamp.clone()), notice_json(EVENT, &found)).expect("merged");
    let ctx = merged["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("ctx");
    assert!(ctx.starts_with("Task: ar-T0b\nStale MCP server"), "{ctx}");
    assert!(
        merged["systemMessage"]
            .as_str()
            .is_some_and(|m| m.contains("0.8.0"))
    );
    assert_eq!(merge_notice(Some(stamp.clone()), None), Some(stamp));
    assert_eq!(merge_notice(None, None), None);
}
