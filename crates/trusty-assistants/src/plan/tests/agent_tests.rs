//! The `ta plan run` launchd agent: label, binary, plist, install (#12836).
//! Every path is under a temporary directory; nothing is loaded.
//! Test: this file IS the test.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::plan::agent::{
    AgentSpec, Unit, agent_label, choose_data_dir, install, install_unit, render_plist,
    render_unit_plist, resolve_ta,
};

fn exe(path: &Path) {
    std::fs::write(path, "#!/bin/sh\n").expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn path_of(dirs: &[&Path]) -> OsString {
    std::env::join_paths(dirs).expect("join")
}

#[test]
fn the_label_is_the_assistants_plan_sub_unit() {
    assert_eq!(agent_label(), "com.trusty.assistants.plan");
}

#[test]
fn ta_next_to_the_console_wins_over_path_order() {
    let root = tempfile::tempdir().expect("root");
    let first = root.path().join("first");
    let console = root.path().join("console");
    let plain = root.path().join("plain");
    for dir in [&first, &console, &plain] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    exe(&first.join("ta"));
    exe(&console.join("ta"));
    exe(&console.join("trusty-console"));
    std::fs::write(plain.join("ta"), "not executable").expect("write");

    let both = path_of(&[&first, &console]);
    assert_eq!(resolve_ta(Some(&both)), Some(console.join("ta")));
    let no_console = path_of(&[&plain, &first]);
    assert_eq!(resolve_ta(Some(&no_console)), Some(first.join("ta")));
    assert_eq!(resolve_ta(Some(&path_of(&[&plain]))), None);
    assert_eq!(resolve_ta(None), None);
}

fn spec(home: &Path) -> AgentSpec {
    AgentSpec {
        ta: PathBuf::from("/opt/a&b/bin/ta"),
        home: home.to_path_buf(),
        assistants_root: home.join("trusty-agents"),
        data_dir: Some(home.join("data")),
        tm_socket: None,
    }
}

#[test]
fn the_plist_runs_ta_plan_run_and_restarts_on_failure() {
    let home = Path::new("/Users/someone");
    let plist = render_plist(&spec(home));
    for want in [
        "<key>Label</key>\n  <string>com.trusty.assistants.plan</string>",
        "<string>/opt/a&amp;b/bin/ta</string>\n    <string>plan</string>\n    <string>run</string>",
        "<key>RunAtLoad</key>\n  <true/>",
        "<key>SuccessfulExit</key>\n    <false/>",
        "<key>HOME</key><string>/Users/someone</string>",
        "<key>PATH</key><string>/opt/a&amp;b/bin:/usr/bin:/bin</string>",
        "<key>TA_ASSISTANTS_DIR</key><string>/Users/someone/trusty-agents</string>",
        "<key>TRUSTY_DATA_DIR_OVERRIDE</key><string>/Users/someone/data</string>",
        "<string>/Users/someone/Library/Logs/trusty-assistants/plan-run.log</string>",
    ] {
        assert!(plist.contains(want), "missing {want:?} in\n{plist}");
    }
    let without = AgentSpec {
        data_dir: None,
        ..spec(home)
    };
    assert!(!render_plist(&without).contains("TRUSTY_DATA_DIR_OVERRIDE"));
}

/// #12797: the installer's `TRUSTY_MPM_SOCKET` is written, escaped, only
/// when set; the tc socket has no variable and follows the data dir.
#[test]
fn the_plist_carries_the_tm_socket_only_when_set() {
    let home = Path::new("/Users/someone");
    let with = AgentSpec {
        tm_socket: Some(PathBuf::from("/tmp/a&b/trusty-mpm.sock")),
        ..spec(home)
    };
    let plist = render_plist(&with);
    let want = "<key>TRUSTY_MPM_SOCKET</key><string>/tmp/a&amp;b/trusty-mpm.sock</string>";
    assert!(plist.contains(want), "missing {want:?} in\n{plist}");
    assert!(
        plist.contains("<key>TRUSTY_DATA_DIR_OVERRIDE</key><string>/Users/someone/data</string>"),
        "{plist}"
    );
    assert!(!render_plist(&spec(home)).contains("TRUSTY_MPM_SOCKET"));
}

/// #12951 support op 8: the Runner's plist keeps the plan plist's restart
/// rule (KeepAlive on a non-zero exit, so a signalled Runner's 143 brings it
/// back), runs `ta runner run` under its own label, and names no log file.
#[test]
fn runner_plist_restarts_on_failed_exit() {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let plist = render_unit_plist(&spec, Unit::Runner);
    for want in [
        "<key>Label</key>\n  <string>com.trusty.assistants.runner</string>",
        "<string>/opt/a&amp;b/bin/ta</string>\n    <string>runner</string>\n    <string>run</string>",
        "<key>RunAtLoad</key>\n  <true/>",
        "<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>",
        "<key>TRUSTY_DATA_DIR_OVERRIDE</key>",
    ] {
        assert!(plist.contains(want), "missing {want:?} in\n{plist}");
    }
    assert!(!plist.contains("StandardErrorPath"), "{plist}");
    assert!(!plist.contains("StandardOutPath"), "{plist}");
    assert_ne!(
        crate::ask::daemon::EXIT_SIGNALLED,
        0,
        "a signal must restart it"
    );
    let path = install_unit(&spec, Unit::Runner).expect("install");
    assert_eq!(
        path,
        home.path()
            .join("Library/LaunchAgents/com.trusty.assistants.runner.plist")
    );
    assert!(
        !home.path().join("Library/Logs").exists(),
        "no log directory"
    );
}

#[test]
fn install_writes_only_under_the_home() {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let path = install(&spec).expect("install");
    assert_eq!(
        path,
        home.path()
            .join("Library/LaunchAgents/com.trusty.assistants.plan.plist")
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        render_plist(&spec)
    );
    let agents: Vec<_> = std::fs::read_dir(path.parent().expect("dir"))
        .expect("list")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(agents.len(), 1, "no temp file left: {agents:?}");
    assert!(home.path().join("Library/Logs/trusty-assistants").is_dir());
}

/// Critic fix 3: the runner's data dir, from the flag, the installer's
/// environment and the live ask agents. Placeholder paths only.
#[test]
fn the_data_dir_follows_the_live_ask_agents() {
    let live = |d: Option<&str>| (PathBuf::from("/h/ask.a.plist"), d.map(PathBuf::from));
    let one = [live(Some("/d/live"))];
    let p = |s: &str| Some(PathBuf::from(s));
    // No live agents: the flag, else the environment, else the default.
    assert_eq!(
        choose_data_dir(Some(Path::new("/d/x")), p("/d/y"), &[]),
        Ok(p("/d/x"))
    );
    assert_eq!(choose_data_dir(None, p("/d/y"), &[]), Ok(p("/d/y")));
    assert_eq!(choose_data_dir(None, None, &[]), Ok(None));
    // Live agents: theirs, and nothing else.
    assert_eq!(choose_data_dir(None, None, &one), Ok(p("/d/live")));
    assert_eq!(
        choose_data_dir(Some(Path::new("/d/live")), None, &one),
        Ok(p("/d/live"))
    );
    assert!(choose_data_dir(None, p("/d/y"), &one).is_err());
    assert!(choose_data_dir(None, p("/d/y"), &[live(None)]).is_err());
    assert!(choose_data_dir(Some(Path::new("rel")), None, &[]).is_err());
}
