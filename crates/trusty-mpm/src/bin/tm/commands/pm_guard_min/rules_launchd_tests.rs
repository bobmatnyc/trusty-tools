//! #12419: rule 1 protects tm's own launchd jobs,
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
        // #12419 fix round: plutil writing to a separate file or stdout.
        "plutil -replace KeepAlive -bool true -o out.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        // #12419 fix round: the third-party job refused live (placeholder name).
        "cp job.plist ~/Library/LaunchAgents/com.example.cto.plist",
        "cp ~/Library/LaunchAgents/com.trusty.console.plist ~/Library/LaunchAgents/com.trusty.console.plist.bak-1",
        "echo x > ~/Library/LaunchAgents/com.vendor.agent.plist",
        "cp job.plist ~/Library/LaunchAgents/com.vendor.*.plist",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
    for name in ["com.mpm-utils.evo-mux.plist", "com.example.cto.plist"] {
        let write = json!({
            "file_path": env.home.join("Library/LaunchAgents").join(name),
            "content": "<plist/>",
        });
        assert_eq!(evaluate("Write", &write, &env).0, None, "{name}");
    }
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

/// #8439: plutil with an editing verb
/// and no `-o` rewrites its plist in place, which truncated live third-party
/// jobs, so it is refused for every `*.plist`; a read or a separate output is
/// allowed.
#[test]
fn plutil_rewriting_any_plist_in_place_is_refused_12419() {
    let (_h, env) = home();
    for cmd in [
        "plutil -extract Label raw ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw ~/Library/Preferences/com.example.plist",
        "plutil -extract Label raw $HOME/Library/Preferences/com.example.plist",
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "plutil -insert Label -string x job.plist",
        "plutil -remove Label job.PLIST",
        "plutil -convert xml1 ~/Library/Preferences/com.example.plist",
        "sudo plutil -extract Label raw /Library/LaunchDaemons/com.example.d.plist",
    ] {
        assert_eq!(rule(cmd, &env), Some("R1"), "{cmd}");
    }
    for cmd in [
        "plutil -extract Label raw -o - ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw -o out.txt ~/Library/Preferences/com.example.plist",
        "plutil -convert json -o - ~/Library/Preferences/com.example.plist",
        "plutil -p ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -lint ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw notes.txt",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
}

/// #12419 fix round: APFS folds non-ASCII letters (`ſ` U+017F to `s`, the
/// Kelvin sign U+212A to `k`), so a LaunchAgents file name that is not pure
/// ASCII could open a trusty job and is refused.
#[test]
fn a_non_ascii_launch_agent_name_is_refused_12419() {
    let (_h, env) = home();
    for name in [
        "com.tru\u{17F}ty.mpm.plist",
        "com.trusty.mpm.pli\u{17F}t",
        "com.\u{212A}eeper.plist",
    ] {
        let cmd = format!("cp job.plist ~/Library/LaunchAgents/{name}");
        assert_eq!(rule(&cmd, &env), Some("R1"), "{cmd}");
        let write = json!({
            "file_path": env.home.join("Library/LaunchAgents").join(name),
            "content": "<plist/>",
        });
        assert_eq!(
            evaluate("Write", &write, &env).0.map(|h| h.rule),
            Some("R1"),
            "{name}"
        );
    }
}

/// #12419 fix round: a directory spelling the filesystem may resolve to the
/// real LaunchAgents (`LaunchAgentſ` on APFS, a case variant) is judged as it.
#[test]
fn a_folded_launch_agents_dir_is_refused_12419() {
    let (_h, env) = home();
    for dir in ["Library/LaunchAgent\u{17F}", "library/launchagents"] {
        let cmd = format!("cp job.plist ~/{dir}/com.trusty.mpm.plist");
        assert_eq!(rule(&cmd, &env), Some("R1"), "{cmd}");
        let write = json!({
            "file_path": env.home.join(dir).join("com.trusty.mpm.plist"),
            "content": "<plist/>",
        });
        assert_eq!(
            evaluate("Write", &write, &env).0.map(|h| h.rule),
            Some("R1"),
            "{dir}"
        );
    }
}

/// #12419 fix round: a non-ASCII directory that is not the LaunchAgents
/// directory adds no refusal, for any file name.
#[test]
fn a_non_ascii_dir_outside_the_launch_agents_is_writable_12419() {
    let (h, env) = home();
    std::fs::create_dir_all(h.path().join("tmp/caf\u{e9}")).expect("mkdir");
    std::fs::create_dir_all(h.path().join("Library/Caf\u{e9}s")).expect("mkdir");
    for cmd in [
        "echo x > ~/tmp/caf\u{e9}/x.txt",
        "cp job.plist ~/tmp/caf\u{e9}/com.trusty.mpm.plist",
        "cp job.plist ~/tmp/caf\u{e9}/na\u{ef}ve.plist",
        "cp job.plist ~/Library/Caf\u{e9}s/com.trusty.mpm.plist",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
    let write = json!({
        "file_path": env.home.join("tmp/caf\u{e9}/x.txt"),
        "content": "x",
    });
    assert_eq!(evaluate("Write", &write, &env).0, None);
}

/// #12419 fix round: a directory the guard cannot stat could be the
/// LaunchAgents directory, so a trusty job name there is refused.
#[test]
fn an_unstatable_launch_agent_dir_is_refused_12419() {
    use std::os::unix::fs::PermissionsExt;
    let (h, env) = home();
    let locked = h.path().join("Library/locked");
    std::fs::create_dir_all(locked.join("sub")).expect("mkdir");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let verdict = rule(
        "cp job.plist ~/Library/locked/sub/com.trusty.mpm.plist",
        &env,
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert_eq!(verdict, Some("R1"));
}
