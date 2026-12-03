//! `SystemGh` against a fake `gh` shell script on a temp PATH (#12471 item a):
//! the group kill at the bound, the token filter, `GH_CONFIG_DIR` routing and
//! the exit and signal mapping. No real gh runs.
//!
//! Each test runs `#[serial]` inside a `CredentialSandbox` (#9123): PATH leads
//! with the fake gh's directory, and the parent carries `GH_TOKEN`,
//! `GITHUB_TOKEN` and a `GH_CONFIG_DIR` the call must replace. The sandbox
//! restores all four on drop.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serial_test::serial;
use trusty_architect::build::refresh::{GhCall, GhOutcome, GhRunner, SystemGh};
use trusty_common::credentials::test_sandbox::CredentialSandbox;

const FAKE_GH: &str = r#"#!/bin/sh
case "$1" in
  hang) sleep 30 & echo $! > "$2"; wait ;;
  env) printf '%s|%s|%s' "${GH_TOKEN-unset}" "${GITHUB_TOKEN-unset}" "${GH_CONFIG_DIR-unset}" ;;
  fail) echo boom >&2; exit 3 ;;
  signal) kill -TERM $$ ;;
esac
"#;

/// Enter the credential sandbox, install the fake gh under its root and set
/// the parent env. Returns the sandbox (live until dropped) and its root.
/// The caller must be `#[serial]`.
fn sandboxed() -> (CredentialSandbox, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let mut sandbox = CredentialSandbox::enter();
    let dir = sandbox.root().to_path_buf();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).expect("write fake gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = std::env::var("PATH").unwrap_or_default();
    sandbox.set("PATH", format!("{}:{path}", bin.display()));
    sandbox.set("GH_TOKEN", "from-parent");
    sandbox.set("GITHUB_TOKEN", "from-parent");
    sandbox.set("GH_CONFIG_DIR", "parent-cfg");
    (sandbox, dir)
}

fn call(argv: &[&str], timeout_s: u64) -> GhCall {
    GhCall {
        argv: argv.iter().map(|a| (*a).to_owned()).collect(),
        repo: "org-a/alpha".into(),
        config_dir: "<cfg-a>".into(),
        timeout_s,
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes the pid.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
#[serial]
fn system_gh_kills_the_group_at_the_bound() {
    let (_sandbox, dir) = sandboxed();
    let pid_file = dir.join(format!("grandchild-{}", std::process::id()));
    let _ = std::fs::remove_file(&pid_file);
    let start = Instant::now();
    let got = SystemGh.run(&call(&["hang", &pid_file.to_string_lossy()], 1));
    assert_eq!(got, GhOutcome::Timeout);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    let text = std::fs::read_to_string(&pid_file).expect("grandchild pid file");
    let pid: i32 = text.trim().parse().expect("pid");
    // The orphaned grandchild is reaped by init once killed; allow it time.
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let survived = alive(pid);
    if survived {
        // Clean up the grandchild this test spawned before failing.
        // SAFETY: kill sends a signal to the pid read from our own script.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let _ = std::fs::remove_file(&pid_file);
    assert!(!survived, "grandchild {pid} outlived the gh timeout");
}

#[test]
#[serial]
fn system_gh_filters_tokens_and_maps_exits() {
    let (_sandbox, _dir) = sandboxed();
    let exit = |code: i32, stdout: &str, stderr: &str| GhOutcome::Exit {
        code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    assert_eq!(
        SystemGh.run(&call(&["env"], 10)),
        exit(0, "unset|unset|<cfg-a>", "")
    );
    assert_eq!(SystemGh.run(&call(&["fail"], 10)), exit(3, "", "boom\n"));
    assert_eq!(
        SystemGh.run(&call(&["signal"], 10)),
        exit(-libc::SIGTERM, "", "")
    );
}
