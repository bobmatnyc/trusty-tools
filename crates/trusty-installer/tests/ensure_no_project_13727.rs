//! `tctl ensure` outside a project folder, through the real binary (#13727, #13454).
//!
//! Why: the human rows, the `--json` shape and the exit code must agree, and
//! only a process run shows all three.
//! What: runs the binary in a temp folder with `HOME`, the data directory
//! and both daemon sockets inside a second temp folder.
//! Test: this file is the tests.

use std::path::Path;
use std::process::{Command, Output};

/// Run `tctl <args>` in `cwd` with every write location inside `sandbox`.
fn tctl(cwd: &Path, sandbox: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-installer"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sandbox)
        .env("TRUSTY_DATA_DIR_OVERRIDE", sandbox.join("data"))
        .env("TRUSTY_SEARCH_SOCKET", sandbox.join("search.sock"))
        .env("TRUSTY_MEMORY_SOCKET", sandbox.join("memory.sock"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn trusty-installer")
}

/// Why: `ensure` refuses root before any stage (#10320), so a root run of this
/// file cannot reach the behaviour under test.
fn running_as_root() -> bool {
    // SAFETY: geteuid(2) takes no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// REGRESSION: outside a project `tctl ensure` exited 2 on `palace-create`.
#[test]
fn ensure_outside_a_project_reports_the_skip_and_exits_0() {
    if running_as_root() {
        return;
    }
    let cwd = tempfile::tempdir().expect("tempdir");
    let sandbox = tempfile::tempdir().expect("tempdir");

    let human = tctl(cwd.path(), sandbox.path(), &["ensure"]);
    let text = String::from_utf8_lossy(&human.stdout);
    assert_eq!(human.status.code(), Some(0), "{text}");
    for stage in ["mcp-json", "index-register", "palace-create"] {
        let row = text
            .lines()
            .find(|l| l.contains(stage))
            .unwrap_or_else(|| panic!("no {stage} row in:\n{text}"));
        assert!(
            row.contains("skipped, no project folder; run `tctl ensure` inside"),
            "{row}"
        );
    }

    let json = tctl(cwd.path(), sandbox.path(), &["--json", "ensure"]);
    assert_eq!(json.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let stages = v["stages"].as_array().expect("stages");
    assert_eq!(stages.len(), 3, "{v}");
    for stage in stages {
        assert_eq!(stage["skipped"], "no project folder", "{stage}");
    }
    assert_eq!(v["members"], serde_json::json!([]));
    assert_eq!(names_in(cwd.path()), Vec::<String>::new());
}

/// The sorted names of every entry in `dir`.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// REGRESSION (#13454): outside a project `tctl ensure` added its servers to an
/// existing `.mcp.json` and left a `.mcp.json.bak`.
///
/// What: the file stays byte-identical, nothing appears beside it, exit 0.
#[test]
fn ensure_outside_a_project_leaves_mcp_json_untouched_13454() {
    if running_as_root() {
        return;
    }
    let cwd = tempfile::tempdir().expect("tempdir");
    let sandbox = tempfile::tempdir().expect("tempdir");
    let path = cwd.path().join(".mcp.json");
    let before = "{ \"mcpServers\": {\"mine\": {\"command\":\"mine\"}} }\n\n";
    std::fs::write(&path, before).expect("write");

    let out = tctl(cwd.path(), sandbox.path(), &["ensure"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
    assert_eq!(names_in(cwd.path()), [".mcp.json"]);
}

/// REGRESSION (#13454): `tctl ensure` patched `.mcp.json` in a folder it could
/// not examine, which may be no project.
///
/// What: a `.git` link to itself makes the folder check fail. No file is
/// written, an existing one stays byte-identical, and all three stages fail
/// with the reason. `ensure` refuses root earlier, so a root run returns early;
/// `an_unanswerable_folder_test_fails_the_stages` covers the check as root.
#[test]
fn ensure_in_an_unexaminable_folder_writes_nothing_and_exits_2_13454() {
    if running_as_root() {
        return;
    }
    let before = "{ \"mcpServers\": {} }\n\n";
    for seeded in [false, true] {
        let cwd = tempfile::tempdir().expect("tempdir");
        let sandbox = tempfile::tempdir().expect("tempdir");
        let git = cwd.path().join(".git");
        std::os::unix::fs::symlink(&git, &git).expect("symlink");
        let mcp = cwd.path().join(".mcp.json");
        if seeded {
            std::fs::write(&mcp, before).expect("write");
        }

        let out = tctl(cwd.path(), sandbox.path(), &["--json", "ensure"]);
        assert_eq!(out.status.code(), Some(2));
        let after = std::fs::read_to_string(&mcp).ok();
        assert_eq!(after.as_deref(), seeded.then_some(before));
        assert!(!cwd.path().join(".mcp.json.bak").exists());

        let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let stages = v["stages"].as_array().expect("stages");
        assert_eq!(stages.len(), 3, "{v}");
        assert_eq!(stages[0]["stage"], "mcp-json");
        for stage in stages {
            assert_eq!(stage["ok"], false, "{stage}");
            let detail = stage["detail"].as_str().expect("detail");
            assert!(detail.contains("cannot tell"), "{stage}");
        }
    }
}

/// Why: a folder that cannot be examined is a failure, never "no project".
/// What: runs `ensure` from a working directory that was deleted; every stage
/// reports a failure with no `skipped` field, and the exit code is 2.
#[test]
fn ensure_from_a_deleted_folder_fails_and_skips_nothing() {
    if running_as_root() {
        return;
    }
    let cwd = tempfile::tempdir().expect("tempdir");
    let sandbox = tempfile::tempdir().expect("tempdir");
    let out = Command::new("/bin/sh")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sandbox.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", sandbox.path().join("data"))
        .env("TRUSTY_SEARCH_SOCKET", sandbox.path().join("search.sock"))
        .env("TRUSTY_MEMORY_SOCKET", sandbox.path().join("memory.sock"))
        .current_dir(cwd.path())
        .args([
            "-c",
            "mkdir gone && cd gone && rmdir ../gone && exec \"$0\" --json ensure",
        ])
        .arg(env!("CARGO_BIN_EXE_trusty-installer"))
        .output()
        .expect("spawn sh");
    assert_eq!(out.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    for stage in v["stages"].as_array().expect("stages") {
        assert_eq!(stage["ok"], false, "{stage}");
        assert!(stage.get("skipped").is_none(), "{stage}");
    }
}

/// REGRESSION: a home folder holding a project marker read as a project.
///
/// What: runs `--json ensure` with `HOME` set to a temp folder holding
/// `.trusty-tools` or a git repository, from that folder, from a plain folder
/// below it and with `HOME` spelled through a symlink; every stage is skipped
/// and no `.mcp.json` is written (#13454). From a git repository below that
/// home, no stage is skipped and `.mcp.json` is written.
#[test]
fn the_home_folder_is_skipped_and_a_repository_below_it_is_not() {
    if running_as_root() {
        return;
    }
    let git_init = |dir: &Path| {
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .expect("run git");
        assert!(status.success());
    };
    let mut wrong = Vec::new();
    for marker in [".trusty-tools", ".git"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let plain = home.join("Downloads");
        let repo = home.join("repo");
        for dir in [&plain, &repo] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        git_init(&repo);
        if marker == ".git" {
            git_init(&home);
        } else {
            std::fs::create_dir(home.join(marker)).expect("mkdir");
        }
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&home, &link).expect("symlink");
        for (case, cwd, home, skipped) in [
            ("home", &home, &home, true),
            ("plain folder below home", &plain, &home, true),
            ("symlinked home", &home, &link, true),
            ("repository below home", &repo, &home, false),
        ] {
            let out = tctl(cwd, home, &["--json", "ensure"]);
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
            let stages = v["stages"].as_array().expect("stages");
            // The third row is the skipped `.mcp.json` patch (#13454).
            let rows = if skipped { 3 } else { 2 };
            let as_expected = stages.len() == rows
                && cwd.join(".mcp.json").exists() != skipped
                && stages
                    .iter()
                    .all(|s| (s["skipped"] == "no project folder") == skipped);
            if out.status.code() != Some(0) || !as_expected {
                wrong.push(format!("{marker}, {case}"));
            }
        }
    }
    assert!(wrong.is_empty(), "wrong answer for: {wrong:#?}");
}
