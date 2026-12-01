//! #12419 (Architect ruling): rule 1 protects tm's own launchd jobs,
//! `~/Library/LaunchAgents/com.trusty.*.plist`, not every LaunchAgents file.

use serde_json::json;
use tempfile::TempDir;

use super::*;

/// A scratch home holding `~/Library/LaunchAgents`; the session runs there.
fn home() -> (TempDir, GuardEnv) {
    let h = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(h.path().join("Library/LaunchAgents")).expect("mkdir");
    std::fs::write(h.path().join("job.plist"), "<plist/>").expect("write");
    let env = GuardEnv {
        home: h.path().to_path_buf(),
        project_dir: None,
        cwd: h.path().to_path_buf(),
        r5_allow: Vec::new(),
        architect: false,
    };
    (h, env)
}

fn rule(cmd: &str, env: &GuardEnv) -> Option<&'static str> {
    evaluate("Bash", &json!({ "command": cmd }), env)
        .0
        .map(|h| h.rule)
}

/// #12419: a third-party job install (the logged install step's file name,
/// home path sanitised), its edits, and a backup of a trusty job are allowed.
#[test]
fn a_launch_agent_outside_the_trusty_jobs_is_writable_12419() {
    let (_h, env) = home();
    for cmd in [
        "cp job.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "cp job.plist $HOME/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "mv job.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "cp ~/Library/LaunchAgents/com.trusty.console.plist ~/Library/LaunchAgents/com.trusty.console.plist.bak-1",
        "echo x > ~/Library/LaunchAgents/com.vendor.agent.plist",
        "cp job.plist ~/Library/LaunchAgents/com.vendor.*.plist",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
    let write = json!({
        "file_path": env.home.join("Library/LaunchAgents/com.mpm-utils.evo-mux.plist"),
        "content": "<plist/>",
    });
    assert_eq!(evaluate("Write", &write, &env).0, None);
}

/// #12419: every write shape onto a trusty job plist stays refused, through
/// `~`, `$HOME`, a case change, and a glob whose literal ends could name one.
#[test]
fn a_trusty_launch_agent_write_is_still_refused_12419() {
    let (_h, env) = home();
    for cmd in [
        "echo x > ~/Library/LaunchAgents/com.trusty.console.plist",
        "echo x > $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.trusty.console.plist",
        "plutil -extract ProgramArguments json $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "perl -pi -e s/a/b/ ~/Library/LaunchAgents/com.trusty.console.plist",
        "cp job.plist ~/Library/LaunchAgents/com.trusty.console.plist",
        "mv job.plist $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "cp job.plist ~/Library/LaunchAgents/COM.Trusty.Console.PLIST",
        "cp job.plist ~/Library/LaunchAgents/com.trusty.*.plist",
        "cp job.plist ~/Library/LaunchAgents/com.trusty*",
        "cp job.plist ~/Library/LaunchAgents/*.plist",
    ] {
        assert_eq!(rule(cmd, &env), Some("R1"), "{cmd}");
    }
    let write = json!({
        "file_path": env.home.join("Library/LaunchAgents/com.trusty.console.plist"),
        "content": "<plist/>",
    });
    assert_eq!(
        evaluate("Write", &write, &env).0.map(|h| h.rule),
        Some("R1")
    );
}
