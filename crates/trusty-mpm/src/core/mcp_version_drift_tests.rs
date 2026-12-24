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
    let path = bin_dir.join("trusty-fake-mcp");
    // Replace by rename, as `cargo install` does, so the old inode is untouched.
    let tmp = bin_dir.join(".trusty-fake-mcp.new");
    // See #10248: no write fd in this process, so the exec below cannot ETXTBSY.
    trusty_common::exec_stub::write_executable(&tmp, format!("#!/bin/sh\n{body}\n"))
        .expect("write script");
    // #13073: macOS assesses a new executable on its first exec; queued behind
    // parallel tests that took over the probe's 1.5 s budget. Pay it here.
    std::process::Command::new(&tmp)
        .arg("--version")
        .output()
        .expect("warm the stub");
    std::fs::rename(&tmp, &path).expect("rename");
    path
}

/// A `refreshed` probe that never finds the server's process.
fn never(_: Option<&ClaudeIdentity>, _: &LaunchedServer) -> bool {
    false
}

fn claude() -> Option<ClaudeIdentity> {
    Some(ClaudeIdentity {
        pid: 4242,
        start_time: 1_700_000_000,
    })
}

/// Launch one session over a binary reporting `launch`, then install `now`,
/// then run the next prompt's check.
fn launch_then_upgrade(launch: &str, now: &str) -> (tempfile::TempDir, Check) {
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
        never,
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
        never,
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
    assert_eq!(found.drifts.len(), 1, "{found:?}");
    assert_eq!(
        (
            found.drifts[0].running.as_str(),
            found.drifts[0].installed.as_str()
        ),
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
    on_prompt(
        &dir,
        "s-1",
        None,
        None,
        || servers,
        probe_installed_version,
        never,
    )
    .expect("record");
    std::fs::remove_file(&bin).expect("rm");
    let found = on_prompt(
        &dir,
        "s-1",
        None,
        None,
        Vec::new,
        probe_installed_version,
        never,
    )
    .expect("check");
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
        never,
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
        never,
    )
    .expect("re-record");
    assert!(
        found.is_empty(),
        "a restarted claude runs fresh servers: {found:?}"
    );
    let record = load_record(&dir, "s-1", restarted.as_ref())
        .expect("read")
        .expect("present");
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
    let found = live_drifts(&dir, |c| c.pid == 4242, probe_installed_version, never);
    let sessions: Vec<&str> = found.drifts.iter().map(|d| d.session_id.as_str()).collect();
    assert_eq!(sessions, ["live"]);
}

#[test]
fn a_corrupt_record_reads_as_no_record() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = records_dir_at(tmp.path());
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("s-1.json"), "{not json").expect("write");
    assert_eq!(load_record(&dir, "s-1", None).expect("read"), None);
    assert!(load_records(&dir).is_empty());
}

#[test]
fn an_unwritable_record_dir_is_an_error_not_a_silent_success() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let blocker = tmp.path().join("file");
    std::fs::write(&blocker, "x").expect("write");
    let dir = blocker.join("records");
    let err = on_prompt(
        &dir,
        "s-1",
        None,
        None,
        Vec::new,
        probe_installed_version,
        never,
    )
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
    let claude_json = config_dir.join(".claude.json");
    let got = session_servers(&cwd, Some(&claude_json), None, Some(bin_dir.as_os_str()));
    let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["trusty-user", "trusty-proj"]);
    assert!(got.iter().all(|(_, b)| *b == bin));
}

#[test]
fn a_notice_merges_after_the_task_stamp() {
    let (_tmp, found) = launch_then_upgrade("echo 'trusty-x 0.7.0'", "echo 'trusty-x 0.8.0'");
    let stamp = crate::core::turn_task_stamp::hook_output("Task: ar-T01@0101");
    let merged = merge_notice(Some(stamp.clone()), notice_json(EVENT, &found)).expect("merged");
    let ctx = merged["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("ctx");
    assert!(
        ctx.starts_with("Task: ar-T01@0101\nStale MCP server"),
        "{ctx}"
    );
    assert!(
        merged["systemMessage"]
            .as_str()
            .is_some_and(|m| m.contains("0.8.0"))
    );
    assert_eq!(merge_notice(Some(stamp.clone()), None), Some(stamp));
    assert_eq!(merge_notice(None, None), None);
}

/// One record over `trusty-x`, launched at 0.7.0 under `claude`, then 0.11.0
/// installed. Returns the temp dir, the records dir and the server list.
fn stale_fixture(
    claude: Option<ClaudeIdentity>,
) -> (tempfile::TempDir, PathBuf, Vec<(String, PathBuf)>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin)];
    let first = on_prompt(
        &dir,
        "s-a",
        None,
        claude,
        || servers.clone(),
        probe_installed_version,
        never,
    )
    .expect("launch");
    assert!(first.is_empty());
    install(tmp.path(), "echo 'trusty-x 0.11.0'");
    (tmp, dir, servers)
}

/// One prompt of `session` under `claude`, with `refreshed` as given.
fn prompt_as(
    dir: &Path,
    session: &str,
    claude: Option<ClaudeIdentity>,
    servers: &[(String, PathBuf)],
    refreshed: bool,
) -> Check {
    on_prompt(
        dir,
        session,
        None,
        claude,
        || servers.to_vec(),
        probe_installed_version,
        |_, _| refreshed,
    )
    .expect("prompt")
}

// #12715 H1: a `/mcp` Reconnect clears the notice and the doctor row.
#[test]
fn a_reconnected_server_clears_the_notice_and_the_row() {
    let (_tmp, dir, servers) = stale_fixture(claude());
    assert_eq!(
        prompt_as(&dir, "s-a", claude(), &servers, false)
            .drifts
            .len(),
        1,
        "stale before"
    );
    assert!(
        prompt_as(&dir, "s-a", claude(), &servers, true).is_empty(),
        "reconnected"
    );
    assert!(
        prompt_as(&dir, "s-a", claude(), &servers, false).is_empty(),
        "record follows"
    );
    assert!(
        live_drifts(&dir, |_| true, probe_installed_version, never).is_empty(),
        "no row"
    );
}

// #12715 H1 error arm: a server process that cannot be found keeps its notice.
#[test]
fn a_server_process_that_cannot_be_found_keeps_its_notice() {
    let (_tmp, dir, servers) = stale_fixture(claude());
    for _ in 0..2 {
        assert_eq!(
            prompt_as(&dir, "s-a", claude(), &servers, false)
                .drifts
                .len(),
            1
        );
    }
    assert_eq!(
        live_drifts(&dir, |_| true, probe_installed_version, never)
            .drifts
            .len(),
        1
    );
}

// #12715 H1 error arm: the live lookup refreshes nothing it cannot prove.
#[test]
fn an_unfound_server_process_is_not_refreshed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let server = LaunchedServer {
        name: "trusty-x".into(),
        binary: bin,
        version: "0.7.0".into(),
    };
    assert!(!running_from_installed(None, &server), "no claude");
    let gone = ClaudeIdentity {
        pid: u32::MAX - 7,
        start_time: 1,
    };
    assert!(
        !running_from_installed(Some(&gone), &server),
        "no child process"
    );
    let missing = LaunchedServer {
        binary: tmp.path().join("absent"),
        ..server
    };
    let me = ClaudeIdentity {
        pid: std::process::id(),
        start_time: 1,
    };
    assert!(!running_from_installed(Some(&me), &missing), "no mtime");
}

// #12715 H2: `/clear` (SessionEnd reason clear, new session id) keeps the
// launch version of the servers still running.
#[test]
fn clear_keeps_the_launch_version() {
    let (_tmp, dir, servers) = stale_fixture(claude());
    end_session(&dir, "s-a", claude(), Some("clear")).expect("clear");
    let (record, created) = ensure_record(
        &dir,
        "s-b",
        None,
        claude(),
        || servers.clone(),
        probe_installed_version,
    )
    .expect("SessionStart clear");
    assert!(!created, "the record is kept, not re-probed");
    assert_eq!(record.servers[0].version, "0.7.0");
    let found = prompt_as(&dir, "s-b", claude(), &servers, false);
    assert_eq!(found.drifts.len(), 1, "{found:?}");
    end_session(&dir, "s-b", claude(), Some("prompt_input_exit")).expect("exit");
    assert!(
        load_records(&dir).is_empty(),
        "a real exit removes the record"
    );
}

// #12715 H3: a prompt whose `claude` cannot be identified compares against
// the existing record and never replaces it.
#[test]
fn an_unidentified_claude_never_replaces_the_record() {
    let (_tmp, dir, servers) = stale_fixture(claude());
    let found = prompt_as(&dir, "s-a", None, &servers, false);
    assert_eq!(found.drifts.len(), 1, "staleness is not hidden: {found:?}");
    let kept = load_record(&dir, "s-a", claude().as_ref())
        .expect("read")
        .expect("kept");
    assert_eq!(
        (kept.claude, kept.servers[0].version.as_str()),
        (claude(), "0.7.0")
    );
    assert_eq!(load_records(&dir).len(), 1, "no second record");
}

// #12715 H3: a record written without an identity is adopted, not replaced,
// once the `claude` is identified.
#[test]
fn a_session_keyed_record_is_adopted_by_its_claude() {
    let (_tmp, dir, servers) = stale_fixture(None);
    let found = prompt_as(&dir, "s-a", claude(), &servers, false);
    assert_eq!(found.drifts.len(), 1, "{found:?}");
    let records = load_records(&dir);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].claude, claude());
}

// #12715 H4: with CLAUDE_CONFIG_DIR unset, `$HOME/.claude.json` and its
// `projects[cwd].mcpServers` are read.
#[test]
fn the_default_claude_json_is_read_without_claude_config_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("project");
    let bin_dir = tmp.path().join("bin");
    for d in [&home, &cwd, &bin_dir] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    install(&bin_dir, "echo 'trusty-x 0.1.0'");
    assert_eq!(
        claude_json_path(None, Some(home.clone().into_os_string())),
        Some(home.join(".claude.json"))
    );
    assert_eq!(
        claude_json_path(Some("".into()), Some(home.clone().into_os_string())),
        Some(home.join(".claude.json")),
        "an empty CLAUDE_CONFIG_DIR is unset"
    );
    assert_eq!(
        claude_json_path(Some("/cfg".into()), Some(home.clone().into_os_string())),
        Some(PathBuf::from("/cfg/.claude.json"))
    );
    let entry = serde_json::json!({"type": "stdio", "command": "trusty-fake-mcp"});
    let mut config = serde_json::json!({
        "mcpServers": {"trusty-user": entry},
        "projects": {"/elsewhere": {"mcpServers": {"trusty-other": entry}}},
    });
    config["projects"][cwd.to_string_lossy().as_ref()] =
        serde_json::json!({"mcpServers": {"trusty-local": entry}});
    let file = claude_json_path(None, Some(home.clone().into_os_string())).expect("path");
    std::fs::write(&file, config.to_string()).expect("write");
    let got = session_servers(&cwd, Some(&file), None, Some(bin_dir.as_os_str()));
    let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["trusty-user", "trusty-local"]);
    // Error arm: an unreadable user config adds nothing and fails nothing.
    std::fs::write(&file, "{not json").expect("corrupt");
    assert!(session_servers(&cwd, Some(&file), None, Some(bin_dir.as_os_str())).is_empty());
}

// #12715 N1: a backdated mtime does not hide the install; an unreadable
// install time keeps the notice (fail closed).
#[test]
fn an_unreadable_install_time_keeps_the_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("absent");
    assert_eq!(install_time(&missing), None);
    let server = LaunchedServer {
        name: "trusty-x".into(),
        binary: missing,
        version: "0.7.0".into(),
    };
    let me = ClaudeIdentity {
        pid: std::process::id(),
        start_time: 1,
    };
    assert!(!running_from_installed(Some(&me), &server));
    let bin = install(tmp.path(), "echo 'trusty-x 0.11.0'");
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
    std::fs::File::options()
        .write(true)
        .open(&bin)
        .expect("open")
        .set_modified(old)
        .expect("backdate mtime");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let at = install_time(&bin).expect("readable");
    assert!(
        at + 60 >= now,
        "a backdated mtime is not the install time: {at} vs {now}"
    );
}

/// #13370: a probe that answers with a timeout of the default budget.
fn timed_out(_: &Path) -> Probe {
    Probe::TimedOut(crate::core::mcp_version_drift_probe::DEFAULT_BUDGET)
}

/// #13370: a record over `trusty-x` whose launch probe timed out.
fn launch_timed_out() -> (tempfile::TempDir, PathBuf, LaunchRecord) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin)];
    let record =
        write_launch_record(&dir, "s-t", None, claude(), &servers, timed_out).expect("record");
    (tmp, dir, record)
}

#[test]
fn the_probe_budget_reads_positive_milliseconds_only() {
    use crate::core::mcp_version_drift_probe::{DEFAULT_BUDGET, probe_budget};
    assert_eq!(
        probe_budget(Some("250".into())),
        std::time::Duration::from_millis(250)
    );
    for bad in [None, Some("0"), Some("-5"), Some("soon"), Some("")] {
        assert_eq!(probe_budget(bad.map(Into::into)), DEFAULT_BUDGET, "{bad:?}");
    }
}

// #13370: the bounded run's timeout reaches the caller as a timeout.
#[test]
fn a_probe_timeout_is_a_timeout_not_an_unreadable_version() {
    use crate::core::mcp_version_drift_probe::probe_with_budget;
    let tmp = tempfile::tempdir().expect("tempdir");
    // The marker is made after `install` warms the stub, so only the probe hangs.
    let bin = install(
        tmp.path(),
        "[ -e \"$(dirname \"$0\")/hang\" ] && sleep 30\necho 'trusty-x 0.7.0'",
    );
    let roomy = std::time::Duration::from_secs(30);
    assert_eq!(
        probe_with_budget(&bin, roomy),
        Probe::Version("0.7.0".into())
    );
    let budget = std::time::Duration::from_millis(100);
    std::fs::write(tmp.path().join("hang"), "").expect("marker");
    assert_eq!(probe_with_budget(&bin, budget), Probe::TimedOut(budget));
    let gone = tmp.path().join("absent");
    assert_eq!(probe_with_budget(&gone, budget), Probe::Unreadable);
}

// #13370: a timeout at the next prompt is "could not verify", never "no drift".
#[test]
fn a_probe_timeout_is_reported_not_passed() {
    let (_tmp, dir, _servers) = stale_fixture(claude());
    let mut record = load_records(&dir).pop().expect("record");
    let (check, changed) = check_record(&mut record, timed_out, never);
    assert!(!changed);
    assert!(check.drifts.is_empty(), "{check:?}");
    assert_eq!(check.unverified.len(), 1, "{check:?}");
    let text = crate::core::mcp_version_drift_render::notice_text(&check).expect("a notice");
    for needle in ["`trusty-x`", "could not verify", "within 1500 ms", "`/mcp`"] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
    let rows = doctor_rows(&check);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CheckStatus::Warn);
}

// #13370: a launch timeout is kept in the record and reported, and stays
// reported while the probe keeps timing out.
#[test]
fn a_launch_timeout_is_recorded_unverified_and_reported() {
    let (_tmp, dir, record) = launch_timed_out();
    assert!(record.servers.is_empty());
    assert_eq!(record.unverified.len(), 1, "kept, not dropped");
    let servers = vec![("trusty-x".to_owned(), record.unverified[0].binary.clone())];
    let tmp2 = tempfile::tempdir().expect("tempdir");
    let launch = on_prompt(
        &records_dir_at(tmp2.path()),
        "s-u",
        None,
        claude(),
        || servers.clone(),
        timed_out,
        never,
    )
    .expect("launch");
    assert_eq!(launch.unverified.len(), 1, "the launch prompt reports it");
    let again = on_prompt(&dir, "s-t", None, claude(), Vec::new, timed_out, never).expect("next");
    assert_eq!(
        again.unverified.len(),
        1,
        "a timeout is never cached as a pass"
    );
    let saved = load_record(&dir, "s-t", claude().as_ref())
        .expect("read")
        .expect("present");
    assert_eq!(saved.unverified.len(), 1);
}

// #13370: once the binary installed before the timed-out launch probe answers,
// its version is the launch version and later upgrades are compared to it.
#[test]
fn a_launch_timeout_is_adopted_once_the_unchanged_binary_answers() {
    let (_tmp, _dir, mut record) = launch_timed_out();
    let bin = record.unverified[0].binary.clone();
    record.unverified[0].attempted_at = install_time(&bin).expect("install time") + 1;
    let (check, changed) = check_record(&mut record, probe_installed_version, never);
    assert!(check.is_empty() && changed, "{check:?}");
    assert_eq!(record.servers[0].version, "0.7.0");
    assert!(record.unverified.is_empty());
    let (check, _) = check_record(&mut record, |_: &Path| Some("0.11.0".to_owned()), never);
    assert_eq!(check.drifts.len(), 1, "{check:?}");
}

// #13370: a binary replaced after the timed-out launch probe leaves the launch
// version unknown: reported until a proven reconnect adopts the new one.
#[test]
fn a_launch_timeout_then_an_upgrade_reports_an_unknown_launch_version() {
    let (_tmp, _dir, mut record) = launch_timed_out();
    record.unverified[0].attempted_at = 0;
    let (check, changed) = check_record(&mut record, probe_installed_version, never);
    assert!(!changed);
    assert_eq!(
        check.unverified[0].reason,
        UnverifiedReason::LaunchUnknown("0.7.0".into())
    );
    let text = crate::core::mcp_version_drift_render::notice_text(&check).expect("a notice");
    assert!(text.contains("0.7.0 is installed now"), "{text}");
    let (check, changed) = check_record(&mut record, probe_installed_version, |_, _| true);
    assert!(check.is_empty() && changed, "{check:?}");
    assert_eq!(record.servers[0].version, "0.7.0");
}

/// #13377: a probe whose `waitid` failed. The arm cannot be provoked on a
/// real child (see `run_bounded`), so it is fed through `probe_outcome`.
fn wait_failed(_: &Path) -> Probe {
    use crate::core::bounded_proc::BoundedError;
    use crate::core::mcp_version_drift_probe::{DEFAULT_BUDGET, probe_outcome};
    let err = std::io::Error::other("waitid: no child");
    probe_outcome(Err(BoundedError::Wait(err)), DEFAULT_BUDGET)
}

/// #13377: on drop, pass or panic, SIGKILLs every pipe holder whose pid the
/// fake server appended to its file. The bounded run normally kills the
/// holder first; init reaps it either way, since its parent shell has exited.
struct PipeHolderGuard(PathBuf);

impl Drop for PipeHolderGuard {
    fn drop(&mut self) {
        let pids = std::fs::read_to_string(&self.0).unwrap_or_default();
        for pid in pids.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            let pid = pid.to_string();
            // An already-killed pid may be recycled: kill only a `sleep`.
            let comm = std::process::Command::new("ps")
                .args(["-o", "comm=", "-p", &pid])
                .output();
            if comm.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim().ends_with("sleep")) {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &pid])
                    .status();
            }
        }
    }
}

/// #13377: a `trusty-x` whose `--version`, once `held` exists beside it,
/// leaves a grandchild holding its stdout open past the drain wait. The
/// returned guard kills that grandchild.
fn install_pipe_holder(bin_dir: &Path) -> (PathBuf, PipeHolderGuard) {
    let bin = install(
        bin_dir,
        "d=\"$(dirname \"$0\")\"\n[ -e \"$d/held\" ] && (sleep 10 & echo $! >>\"$d/holder.pids\")\n\
         echo 'trusty-x 0.7.0'",
    );
    (bin, PipeHolderGuard(bin_dir.join("holder.pids")))
}

/// #13377: assert `text` reports `trusty-x` as unverified, naming `arm`.
fn assert_names_arm(text: &str, arm: &str) {
    for needle in ["`trusty-x`", "could not verify", arm] {
        assert!(text.contains(needle), "lacks {needle}: {text}");
    }
}

// #13377: a `Wait` error at launch and at the next prompt raises the hook
// notice, and the launch probe is kept unverified, never dropped as checked.
#[test]
fn a_probe_wait_error_is_reported_in_the_hook_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = install(tmp.path(), "echo 'trusty-x 0.7.0'");
    let servers = vec![("trusty-x".to_owned(), bin)];
    let dir = records_dir_at(tmp.path());
    let launch = on_prompt(
        &dir,
        "s-w",
        None,
        claude(),
        || servers.clone(),
        wait_failed,
        never,
    )
    .expect("launch");
    let json = notice_json(EVENT, &launch).expect("the launch Wait error is reported");
    assert_names_arm(json["systemMessage"].as_str().expect("text"), "Wait");
    let saved = load_record(&dir, "s-w", claude().as_ref())
        .expect("read")
        .expect("present");
    assert!(saved.servers.is_empty(), "{saved:?}");
    assert_eq!(saved.unverified.len(), 1, "kept, not dropped: {saved:?}");
    let (_tmp2, dir2, servers2) = stale_fixture(claude());
    let next = on_prompt(
        &dir2,
        "s-a",
        None,
        claude(),
        || servers2,
        wait_failed,
        never,
    )
    .expect("next prompt");
    let json = notice_json(EVENT, &next).expect("a Wait error is not a silent pass");
    assert_names_arm(json["systemMessage"].as_str().expect("text"), "Wait");
}

// #13377: a `Wait` error raises a `tm doctor` row.
#[test]
fn a_probe_wait_error_is_reported_in_the_doctor_row() {
    let (_tmp, dir, _servers) = stale_fixture(claude());
    let found = live_drifts(&dir, |_| true, wait_failed, never);
    let rows = doctor_rows(&found);
    assert_eq!(rows.len(), 1, "{found:?}");
    assert_eq!(rows[0].status, CheckStatus::Warn);
    assert_names_arm(&rows[0].message, "Wait");
}

// #13377: a probe whose output pipe a grandchild held open raises a
// `tm doctor` row; a real script drives the real bounded run.
#[test]
fn a_pipe_held_open_probe_is_reported_in_the_doctor_row() {
    use crate::core::mcp_version_drift_probe::probe_with_budget;
    let tmp = tempfile::tempdir().expect("tempdir");
    let (bin, _holder) = install_pipe_holder(tmp.path());
    let dir = records_dir_at(tmp.path());
    let servers = vec![("trusty-x".to_owned(), bin)];
    let roomy = std::time::Duration::from_secs(30);
    let probe = |p: &Path| probe_with_budget(p, roomy);
    write_launch_record(&dir, "s-p", None, claude(), &servers, probe).expect("launch");
    std::fs::write(tmp.path().join("held"), "").expect("marker");
    let found = live_drifts(&dir, |_| true, probe, never);
    let rows = doctor_rows(&found);
    assert_eq!(rows.len(), 1, "{found:?}");
    assert_eq!(rows[0].status, CheckStatus::Warn);
    assert_names_arm(&rows[0].message, "PipeHeldOpen");
}
