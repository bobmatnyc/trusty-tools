//! `ta plan tick|run|install-agent` against the built binary (#12836).
//!
//! Why: the exit status on SIGTERM, the files a run leaves and the plist an
//! install writes are only visible on the real binary. Every run is under a
//! temporary `$HOME`; nothing is loaded into launchd.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use tempfile::TempDir;

/// A home whose `trusty-agents` holds `demo-a`.
fn home() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    let dir = home.path().join("trusty-agents").join("demo-a");
    std::fs::create_dir_all(&dir).expect("instance");
    std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
    home
}

/// The top-level entries of `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("list")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn tick_with_nothing_due_posts_nothing() {
    let home = home();
    let add = common::ta(&home)
        .args(["plan", "add", "--assistant", "demo-a", "--instruction", "x"])
        .args(["--daily", "09:00", "--tz", "UTC"])
        .output()
        .expect("add");
    assert_eq!(add.status.code(), Some(0));
    // #14729: a tick fires only on a prod host.
    let data = prod_data();
    let out = common::ta(&home)
        .args(["plan", "tick", "--json"])
        .env("TRUSTY_DATA_DIR_OVERRIDE", data.path())
        .output()
        .expect("tick");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(report, serde_json::json!({ "runs": [], "errors": [] }));
}

/// A data directory whose plan host role is prod, so `ta plan run` fires
/// (#14729).
fn prod_data() -> TempDir {
    let data = tempfile::tempdir().expect("data");
    let dir = data.path().join("trusty-agents");
    std::fs::create_dir_all(&dir).expect("data dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    std::fs::write(dir.join("plan-host-role"), "prod\n").expect("role");
    data
}

#[test]
fn plan_run_exits_zero_on_sigterm() {
    let home = home();
    let data = prod_data();
    let before = entries(home.path());
    let mut child = common::ta(&home)
        .args(["plan", "run"])
        .env("TRUSTY_DATA_DIR_OVERRIDE", data.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut ready = String::new();
    // Kept open until the child exits: its last stderr line must not hit a
    // closed pipe.
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr"));
    stderr.read_line(&mut ready).expect("readiness line");
    assert!(ready.contains("plan run: watching"), "{ready}");
    let pid = i32::try_from(child.id()).expect("pid");
    // SAFETY: `pid` is our own live child; SIGTERM is the signal under test.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = child.wait().expect("wait");
    assert_eq!(status.code(), Some(0), "SIGTERM exits 0");
    assert_eq!(
        entries(home.path()),
        before,
        "no state outside the assistant home"
    );
}

#[test]
fn install_agent_writes_the_plist_under_home_only() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let (first, console) = (bins.path().join("first"), bins.path().join("console"));
    for (dir, names) in [
        (&first, &["ta"][..]),
        (&console, &["ta", "trusty-console"][..]),
    ] {
        std::fs::create_dir_all(dir).expect("dir");
        for name in names {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\n").expect("stub");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
    let path = std::env::join_paths([&first, &console]).expect("PATH");

    let dry = common::ta(&home)
        .args(["plan", "install-agent", "--dry-run"])
        .env("PATH", &path)
        .output()
        .expect("dry run");
    assert_eq!(dry.status.code(), Some(0));
    assert!(
        !home.path().join("Library").exists(),
        "--dry-run writes nothing"
    );
    let plist = String::from_utf8_lossy(&dry.stdout).into_owned();
    let want = format!("<string>{}</string>", console.join("ta").display());
    assert!(plist.contains(&want), "the ta beside the console: {plist}");

    let out = common::ta(&home)
        .args(["plan", "install-agent"])
        .env("PATH", &path)
        .output()
        .expect("install");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    assert!(
        stdout.contains(&format!("wrote {}", file.display())),
        "{stdout}"
    );
    assert!(stdout.contains("not loaded"), "{stdout}");
    assert_eq!(std::fs::read_to_string(&file).expect("plist"), plist);
}

/// Stub `ta` and `trusty-console` in one directory; the PATH for it.
fn stub_path(bins: &Path) -> std::ffi::OsString {
    std::fs::create_dir_all(bins).expect("dir");
    for name in ["ta", "trusty-console"] {
        let path = bins.join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    std::env::join_paths([bins]).expect("PATH")
}

/// An ask agent plist like the live ones, with `data` as its data dir.
fn ask_agent(home: &Path, id: &str, data: Option<&Path>) {
    let pairs: Vec<(&str, &Path)> = data
        .map(|d| ("TRUSTY_DATA_DIR_OVERRIDE", d))
        .into_iter()
        .collect();
    ask_agent_env(home, id, &pairs);
}

/// An ask agent plist like the live ones, setting each `(key, path)` pair.
fn ask_agent_env(home: &Path, id: &str, pairs: &[(&str, &Path)]) {
    let dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&dir).expect("dir");
    let env: String = pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "\t\t<key>{key}</key>\n\t\t<string>{}</string>\n",
                value.display()
            )
        })
        .collect();
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n{env}\t</dict>\n\t<key>Label</key>\n\t<string>com.trusty.assistants.ask.{id}</string>\n</dict>\n</plist>\n"
    );
    std::fs::write(
        dir.join(format!("com.trusty.assistants.ask.{id}.plist")),
        body,
    )
    .expect("plist");
}

/// Critic fix 3: the runner's data dir is the live ask agents' one, printed,
/// and a different one is refused.
#[test]
fn install_agent_takes_the_live_ask_agents_data_dir() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let live = home.path().join("live-data");
    ask_agent(home.path(), "demo-a", Some(&live));
    ask_agent(home.path(), "demo-b", Some(&live));
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");

    let other = home.path().join("other-data");
    let refused = common::ta(&home)
        .args(["plan", "install-agent", "--data-dir"])
        .arg(&other)
        .env("PATH", &path)
        .output()
        .expect("refused");
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a dir other than the live one"
    );
    assert!(!plist.exists(), "a refused install writes nothing");

    for extra in [&[][..], &["--data-dir".as_ref(), live.as_os_str()][..]] {
        let out = common::ta(&home)
            .args(["plan", "install-agent"])
            .args(extra)
            .env("PATH", &path)
            .output()
            .expect("install");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains(&format!("data dir: {}", live.display())),
            "{stdout}"
        );
        let body = std::fs::read_to_string(&plist).expect("plist");
        let want = format!(
            "<key>TRUSTY_DATA_DIR_OVERRIDE</key><string>{}</string>",
            live.display()
        );
        assert!(body.contains(&want), "{body}");
    }
}

/// Critic fix 3: ask agents that disagree on the data dir are refused.
#[test]
fn install_agent_refuses_ask_agents_that_disagree() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    ask_agent(home.path(), "demo-a", Some(&home.path().join("one")));
    ask_agent(home.path(), "demo-b", None);
    let out = common::ta(&home)
        .args(["plan", "install-agent"])
        .env("PATH", &path)
        .output()
        .expect("install");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("data dir"));
}

/// #13141: `--dry-run --load` prints the plist and the launchctl steps for
/// each state, and writes and loads nothing.
#[test]
fn install_agent_load_dry_run_prints_the_steps_and_runs_nothing() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let out = common::ta(&home)
        .args(["plan", "install-agent", "--dry-run", "--load"])
        .env("PATH", &path)
        .output()
        .expect("dry run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        !home.path().join("Library").exists(),
        "--dry-run writes nothing"
    );
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    let bootstrap = format!("launchctl bootstrap gui/{}", id_u());
    assert!(
        stderr.contains(&format!("if not loaded: {bootstrap} {}", plist.display())),
        "{stderr}"
    );
    assert!(
        stderr.contains("if loaded: launchctl bootout gui/"),
        "{stderr}"
    );
    // #13141: no load stamp yet, so the plist or ta counts as changed.
    assert!(stderr.contains("the plist or ta is changed"), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("<key>Label</key>"));
}

/// This process's uid, read from `id -u`.
fn id_u() -> String {
    let out = std::process::Command::new("id")
        .arg("-u")
        .output()
        .expect("id -u");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// #13141: the runner's `TA_ASSISTANTS_DIR` is the live ask agents' one, so
/// it reads the plan stores the ask daemons (and the console) write, and a
/// different one in the installer's environment is refused.
#[test]
fn install_agent_takes_the_live_ask_agents_root() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let live = home.path().join("live-root");
    for id in ["demo-a", "demo-b"] {
        ask_agent_env(home.path(), id, &[("TA_ASSISTANTS_DIR", &live)]);
    }
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");

    let refused = common::ta(&home)
        .args(["plan", "install-agent"])
        .env("PATH", &path)
        .env("TA_ASSISTANTS_DIR", home.path().join("other-root"))
        .output()
        .expect("refused");
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a root other than the live one"
    );
    assert!(!plist.exists(), "a refused install writes nothing");

    let out = common::ta(&home)
        .args(["plan", "install-agent"])
        .env("PATH", &path)
        .output()
        .expect("install");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = std::fs::read_to_string(&plist).expect("plist");
    let want = format!(
        "<key>TA_ASSISTANTS_DIR</key><string>{}</string>",
        live.display()
    );
    assert!(body.contains(&want), "{body}");
}

/// #13389: a reinstall names the variables it keeps and never prints a value,
/// in a dry run or a real one.
#[test]
fn kept_names_are_printed_and_values_are_not() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let install = |extra: &[&str]| {
        common::ta(&home)
            .args(["plan", "install-agent"])
            .args(extra)
            .env("PATH", &path)
            .output()
            .expect("install")
    };
    assert_eq!(install(&[]).status.code(), Some(0));
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    let fresh = std::fs::read_to_string(&plist).expect("plist");
    let block = "<key>EnvironmentVariables</key>\n  <dict>\n";
    let added = "<key>EXTRA_ONE</key><string>hunter2</string>\n<key>EXTRA_TWO</key><string>hunter2</string>\n";
    let edited = fresh.replacen(block, &format!("{block}{added}"), 1);
    assert_ne!(edited, fresh);
    std::fs::write(&plist, &edited).expect("edit");

    let named = "kept environment variables from the existing file: EXTRA_ONE, EXTRA_TWO";
    for extra in [&["--dry-run"][..], &[][..]] {
        let out = install(extra);
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(0), "{printed}");
        assert!(printed.contains(named), "{printed}");
        assert!(!printed.contains("hunter2"), "{printed}");
        let body = std::fs::read_to_string(&plist).expect("plist");
        assert_eq!(body.matches("hunter2").count(), 2, "{body}");
    }
}

/// #13389: an existing plist that cannot be parsed fails before any launchctl
/// step. `--dry-run` keeps the test from ever reaching launchctl.
#[test]
fn a_malformed_plist_stops_before_any_load_step() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    std::fs::create_dir_all(plist.parent().expect("dir")).expect("mkdir");
    std::fs::write(&plist, "<plist>hunter2").expect("plist");
    let out = common::ta(&home)
        .args(["plan", "install-agent", "--dry-run", "--load"])
        .env("PATH", &path)
        .output()
        .expect("install");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&plist.display().to_string()) && stderr.contains("cannot be parsed"),
        "{stderr}"
    );
    assert!(!stderr.contains("launchctl"), "{stderr}");
    assert!(!stderr.contains("hunter2"), "{stderr}");
}

/// #13389, #8236: a kept variable named like a credential stays, with one
/// warning that shows its name and not its value; other names get none.
#[test]
fn a_kept_credential_is_warned_about_by_name() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let path = stub_path(&bins.path().join("bin"));
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    std::fs::create_dir_all(plist.parent().expect("dir")).expect("mkdir");
    let added = "<key>DEMO_API_KEY</key><string>hunter2</string>";
    let plain = "<key>TA_ASK_USAGE_LOG</key><string>hunter2</string>";
    let old = format!(
        "<plist version=\"1.0\"><dict><key>EnvironmentVariables</key><dict>{added}{plain}</dict></dict></plist>"
    );
    std::fs::write(&plist, old).expect("plist");
    for extra in [&["--dry-run"][..], &[][..]] {
        let out = common::ta(&home)
            .args(["plan", "install-agent"])
            .args(extra)
            .env("PATH", &path)
            .output()
            .expect("install");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{stderr}");
        let warnings: Vec<&str> = stderr
            .lines()
            .filter(|line| line.contains("tm doctor --fix-launchd-secrets"))
            .collect();
        assert_eq!(warnings.len(), 1, "{stderr}");
        assert!(warnings[0].contains("DEMO_API_KEY"), "{stderr}");
        assert!(!stderr.contains("hunter2"), "{stderr}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("hunter2"));
        let body = std::fs::read_to_string(&plist).expect("read");
        assert!(body.contains(added), "{body}");
    }
}
