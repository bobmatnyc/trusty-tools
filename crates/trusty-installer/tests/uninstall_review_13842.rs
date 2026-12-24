//! `tctl uninstall trusty-review` through the real binary (#13842).
//!
//! Why: the exit codes, the single `--json` object, the non-TTY refusal and
//! the "no reinstall afterwards" contract are properties of the binary, not of
//! one function.
//! What: runs the binary with `env_clear`, a temp `HOME`/`CARGO_HOME`/`TMPDIR`
//! and data dir, every proxy at a closed loopback port, and `PATH` holding stub
//! `launchctl` and `tm` ahead of `/usr/bin:/bin`. The `launchctl` stub keeps
//! its "loaded" state in a sandbox file, so the real launchd domain is never
//! reached.
//! Test: `refusals_exit_3_and_change_nothing_13842`,
//! `dry_run_json_is_one_object_and_changes_nothing_13842`,
//! `full_uninstall_then_no_reinstall_13842`.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

const M: &str = "trusty-review";

fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("local addr").port()
}

fn stub(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

struct Sandbox {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical");
        for dir in ["home", "cargo/bin", "tmp", "bin", "data", "work/proj"] {
            std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        }
        let r = root.display();
        stub(
            &root.join("bin/launchctl"),
            &format!(
                "echo \"$*\" >> {r}/launchctl.log\ncase \"$1\" in\n  print) [ -f {r}/loaded ] && \
                 exit 0; exit 113;;\n  bootout) rm -f {r}/loaded; exit 0;;\nesac\nexit 0"
            ),
        );
        stub(
            &root.join("bin/tm"),
            &format!(
                "echo \"$*\" >> {r}/tm.log\n[ \"$1\" = --version ] && echo 'tm 2.1.0'\nexit 0"
            ),
        );
        Self { _tmp: tmp, root }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn record(&self) -> PathBuf {
        self.p("data/trusty-installer/deployment.json")
    }

    /// Review and search installed and recorded, a loaded retired unit, and a
    /// project `.mcp.json` naming review.
    fn install(&self) {
        let mut members = serde_json::Map::new();
        for bin in [M, "trusty-search"] {
            let path = self.p("cargo/bin").join(bin);
            stub(&path, "exit 1");
            members.insert(
                bin.to_owned(),
                json!([{"name": bin, "path": path, "version": "1.0.0", "sha256": null}]),
            );
        }
        std::fs::create_dir_all(self.p("data/trusty-installer")).expect("mkdir");
        let record = json!({"schema": 1, "members": members});
        std::fs::write(self.record(), record.to_string()).expect("record");
        let plist = self.p("home/Library/LaunchAgents/com.trusty.review.plist");
        std::fs::create_dir_all(plist.parent().expect("parent")).expect("mkdir");
        std::fs::write(&plist, "<plist/>").expect("plist");
        std::fs::write(self.p("loaded"), "").expect("loaded");
        let mcp = json!({"mcpServers": {M: {"command": M}, "trusty-search": {"command": "s"}}});
        std::fs::write(self.p("work/proj/.mcp.json"), mcp.to_string()).expect("mcp");
    }

    fn tctl(&self, args: &[&str]) -> Run {
        let proxy = format!("http://127.0.0.1:{}", closed_port());
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-installer"));
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.p("bin").display()))
            .env("HOME", self.p("home"))
            .env("CARGO_HOME", self.p("cargo"))
            .env("TMPDIR", self.p("tmp"))
            .env("TRUSTY_NO_UPDATE_CHECK", "1")
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.p("data"))
            .env("TRUSTY_SEARCH_SOCKET", self.p("search.sock"))
            .env("TRUSTY_MEMORY_SOCKET", self.p("memory.sock"))
            .current_dir(self.p("work/proj"));
        for var in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
        ] {
            cmd.env(var, &proxy);
        }
        let out = cmd.args(args).output().expect("spawn trusty-installer");
        Run {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Every entry outside `tmp`: path to bytes, link target or `dir`.
    fn snapshot(&self) -> BTreeMap<PathBuf, String> {
        fn walk(dir: &Path, skip: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
                let path = entry.path();
                if path == skip {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&path).expect("meta");
                let value = if meta.is_dir() {
                    walk(&path, skip, out);
                    "dir".to_owned()
                } else {
                    String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned()
                };
                out.insert(path, value);
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.root, &self.p("tmp"), &mut out);
        out
    }

    fn record_members(&self) -> Value {
        let text = std::fs::read_to_string(self.record()).expect("record");
        serde_json::from_str::<Value>(&text).expect("json")["members"].clone()
    }
}

fn object(run: &Run) -> Value {
    let v: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("one JSON object ({e}):\n{}\n{}", run.stdout, run.stderr));
    assert!(v.is_object(), "{v}");
    v
}

/// Why (AC4, AC5): a bare run, another member, or no terminal without `-y`
/// must exit 3 and change nothing.
/// What: each exits 3 with the sandbox unchanged; `--json` prints one
/// `usage_error` object.
/// Test: This is the test.
#[test]
fn refusals_exit_3_and_change_nothing_13842() {
    let sb = Sandbox::new();
    sb.install();
    let before = sb.snapshot();
    for args in [
        &["uninstall"][..],
        &["uninstall", "trusty-search"],
        &["uninstall", "trusty-analyze"],
        &["uninstall", M],
    ] {
        let run = sb.tctl(args);
        assert_eq!(
            run.code,
            Some(3),
            "{args:?}: {}\n{}",
            run.stdout,
            run.stderr
        );
        assert_eq!(sb.snapshot(), before, "{args:?} changed the sandbox");
    }
    let json = object(&sb.tctl(&["--json", "uninstall"]));
    assert_eq!(json["status"], "usage_error");
    assert_eq!(json["exit_code"], 3);
}

/// Why (AC4): `--dry-run` lists every step, changes nothing, and `--json`
/// prints one object.
/// What: exit 0, status `planned`, eight steps, sandbox unchanged, no tm or
/// launchctl call that changes anything.
/// Test: This is the test.
#[test]
fn dry_run_json_is_one_object_and_changes_nothing_13842() {
    let sb = Sandbox::new();
    sb.install();
    let before = sb.snapshot();
    let run = sb.tctl(&["--json", "uninstall", M, "--dry-run"]);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let v = object(&run);
    assert_eq!(v["status"], "planned");
    assert_eq!(v["steps"].as_array().map(Vec::len), Some(8), "{v}");
    let mut after = sb.snapshot();
    // tm --version may be logged; nothing else may appear.
    after.remove(&sb.p("tm.log"));
    assert_eq!(after, before);
    let log = std::fs::read_to_string(sb.p("tm.log")).unwrap_or_default();
    assert!(!log.contains("mcp remove"), "{log}");
    assert!(
        !sb.p("launchctl.log").exists(),
        "a dry run must not reach launchctl"
    );
}

/// Why (AC1, AC2, AC3, AC9, AC10): the full run, a repeat, and no reinstall.
/// What: `-y uninstall` exits 0; review's binary, record entry, plist and
/// project key are gone and tm was asked to remove its entry; search's entry
/// and binary stay. A second run exits 0. Afterwards `stack health` has no
/// review row or finding, bare `install --dry-run` and `updates` do not name
/// review, and `install trusty-review --dry-run` selects it again.
/// Test: This is the test.
#[test]
fn full_uninstall_then_no_reinstall_13842() {
    let sb = Sandbox::new();
    sb.install();
    let search_before = sb.record_members()["trusty-search"].clone();

    let run = sb.tctl(&["-y", "uninstall", M]);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(!sb.p("cargo/bin").join(M).exists());
    assert!(sb.p("cargo/bin/trusty-search").exists());
    let members = sb.record_members();
    assert!(members.get(M).is_none(), "{members}");
    assert_eq!(members["trusty-search"], search_before);
    let mcp: Value =
        serde_json::from_str(&std::fs::read_to_string(sb.p("work/proj/.mcp.json")).expect("mcp"))
            .expect("json");
    assert_eq!(
        mcp,
        json!({"mcpServers": {"trusty-search": {"command": "s"}}})
    );
    let tm_log = std::fs::read_to_string(sb.p("tm.log")).expect("tm log");
    assert!(tm_log.contains("mcp remove trusty-review"), "{tm_log}");
    if cfg!(target_os = "macos") {
        assert!(!sb
            .p("home/Library/LaunchAgents/com.trusty.review.plist")
            .exists());
        assert!(
            !sb.p("loaded").exists(),
            "the retired unit must be booted out"
        );
    }

    let again = sb.tctl(&["--json", "-y", "uninstall", M]);
    assert_eq!(again.code, Some(0), "{}\n{}", again.stdout, again.stderr);
    assert_eq!(object(&again)["status"], "already_absent");

    let health = object(&sb.tctl(&["--json", "stack", "health"]));
    let text = health.to_string();
    assert!(!text.contains(M), "stack health still names review: {text}");

    let bare = object(&sb.tctl(&["--json", "install", "--dry-run"]));
    assert!(!bare.to_string().contains(M), "{bare}");
    let named = object(&sb.tctl(&["--json", "install", M, "--dry-run"]));
    assert!(named.to_string().contains(M), "{named}");
    let updates = sb.tctl(&["updates"]);
    assert!(
        !format!("{}{}", updates.stdout, updates.stderr).contains(M),
        "{}",
        updates.stdout
    );
}

/// Why (#13842 review): for `uninstall`, exit 2 means "a step failed", so a
/// clap usage error there must exit 3; other subcommands keep clap's 2.
/// What: unknown flags on `uninstall` exit 3 and change nothing, and with
/// `--json` print one `usage_error` object; `install --bogus` and `stack health
/// --bogus` still exit 2; `uninstall --help` and `--version` exit 0.
/// Test: This is the test.
#[test]
fn uninstall_usage_errors_exit_3_and_other_subcommands_keep_2_13842() {
    let sb = Sandbox::new();
    sb.install();
    let before = sb.snapshot();
    for args in [
        &["uninstall", M, "--force"][..],
        &["-y", "uninstall", "--bogus"],
    ] {
        let run = sb.tctl(args);
        assert_eq!(
            run.code,
            Some(3),
            "{args:?}: {}\n{}",
            run.stdout,
            run.stderr
        );
        assert_eq!(sb.snapshot(), before, "{args:?} changed the sandbox");
    }
    let json = object(&sb.tctl(&["--json", "uninstall", M, "--nope"]));
    assert_eq!(
        (json["status"].as_str(), json["exit_code"].as_i64()),
        (Some("usage_error"), Some(3))
    );
    for args in [&["install", "--bogus"][..], &["stack", "health", "--bogus"]] {
        let run = sb.tctl(args);
        assert_eq!(run.code, Some(2), "{args:?}: {}", run.stderr);
    }
    for args in [&["uninstall", "--help"][..], &["--version"]] {
        let run = sb.tctl(args);
        assert_eq!(run.code, Some(0), "{args:?}: {}", run.stderr);
    }
    assert_eq!(sb.snapshot(), before);
}
