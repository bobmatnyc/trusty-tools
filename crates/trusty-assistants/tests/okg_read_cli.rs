//! `ta okg types|list|suggest|search|neighbours|show` against the built binary
//! (#14392).
//!
//! Why: the verbs must write nothing anywhere under the user's home, start
//! no daemon, and exit 2 on a refusal so a caller can tell it from a failure.
//! Every run is under a temporary `$HOME` with invented files.
//! Test: this file IS the test.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

/// A `$HOME` with the instances `alpha` and `beta`, one entry title shared.
fn fixture() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    for (name, body) in [("alpha", "alpha words"), ("beta", "BETAONLY words")] {
        let notes = home
            .path()
            .join("trusty-agents")
            .join(name)
            .join("okg/notes");
        std::fs::create_dir_all(&notes).expect("dirs");
        let text = format!("---\ntype: Note\ntitle: Shared\nsee: \"[[Shared]]\"\n---\n{body}\n");
        std::fs::write(notes.join("shared.md"), text).expect("entry");
    }
    home
}

fn okg(home: &TempDir, args: &[&str]) -> std::process::Output {
    let out = common::ta(home)
        .arg("okg")
        .args(args)
        .env("TRUSTY_DATA_DIR_OVERRIDE", home.path().join("data"))
        .output();
    out.expect("run ta")
}

/// Every path under `root` with its length and modification time.
fn snapshot(root: &Path) -> BTreeMap<String, (u64, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("meta");
            let stamp = (meta.len(), meta.modified().expect("mtime"));
            out.insert(path.display().to_string(), stamp);
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    out
}

/// Why (#14392): read-only is a promise about the whole home, not one folder.
/// What: all six verbs, as text and as JSON, leave every path as it was and
/// show only the named instance.
/// Test: itself.
#[test]
fn the_read_verbs_answer_and_write_nothing() {
    let home = fixture();
    let before = snapshot(home.path());
    let calls: [&[&str]; 6] = [
        &["types", "alpha"],
        &["list", "alpha", "--type", "Note"],
        &["suggest", "alpha", "sha"],
        &["search", "alpha", "words"],
        &["neighbours", "alpha", "notes/shared"],
        &["show", "alpha", "notes/shared"],
    ];
    for call in calls {
        let text = okg(&home, call);
        let stderr = String::from_utf8_lossy(&text.stderr);
        assert!(text.status.success(), "{call:?}: {stderr}");
        let stdout = String::from_utf8_lossy(&text.stdout);
        assert!(!stdout.contains("BETAONLY"), "{call:?}: {stdout}");

        let json = okg(&home, &[call, &["--json"]].concat());
        assert!(json.status.success(), "{call:?}");
        let answer: Value = serde_json::from_slice(&json.stdout).expect("one JSON answer");
        assert_eq!(answer["version"], 1);
        assert_eq!(answer["command"], call[0]);
        assert_eq!(answer["instance"], "alpha");
        let list = answer.get("links").unwrap_or(&answer);
        assert!(list["total"].as_u64().is_some_and(|n| n > 0), "{answer}");
        assert!(answer["next_cursor"].is_null());
        assert_eq!(answer["skipped"]["total"], 0);
    }
    assert_eq!(snapshot(home.path()), before);
}

/// Why (#14392): a refusal must be told apart from a failed read, and must
/// not name another assistant.
/// Test: itself.
#[test]
fn a_refused_request_exits_2_and_names_no_other_instance() {
    let home = fixture();
    let calls: [&[&str]; 5] = [
        &["list", "../beta"],
        &["list", "gamma"],
        &["neighbours", "alpha", "../../beta/okg/notes/shared"],
        &["neighbours", "alpha", "notes/absent"],
        &["list", "alpha", "--cursor", "1.x"],
    ];
    for call in calls {
        let out = okg(&home, call);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{call:?}: {stderr}");
        assert!(stderr.starts_with("Error: "), "{call:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{call:?}");
        let echo = call.concat();
        assert!(
            !stderr.contains("beta") || echo.contains("beta"),
            "{stderr}"
        );
    }
}

/// Why (#14392): a caller must tell refusals apart by `error.kind`, also when
/// the command line itself is refused.
/// What: with `--json` stdout is one JSON object, stderr keeps its line and
/// the exit code stays 2. `--json` after `--` is text, not the flag.
/// Test: itself.
#[test]
fn a_json_refusal_names_its_kind() {
    let home = fixture();
    let calls: [(&[&str], &str); 6] = [
        (&["show", "alpha", "notes/absent", "--json"], "not_found"),
        (&["list", "gamma", "--json"], "not_found"),
        (&["list", "alpha", "--json", "--cursor", "1.x"], "changed"),
        (&["search", "alpha", "--json", "--", "-"], "invalid_input"),
        (
            &["list", "alpha", "--json", "--limit", "0"],
            "invalid_input",
        ),
        (&["show", "alpha", "--json"], "invalid_input"),
    ];
    for (call, kind) in calls {
        let out = okg(&home, call);
        assert_eq!(out.status.code(), Some(2), "{call:?}");
        assert!(!out.stderr.is_empty(), "{call:?}");
        let answer: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
        assert_eq!(answer["error"]["kind"], kind, "{call:?}: {answer}");
        assert_eq!(answer["version"], 1);
        assert!(answer["error"]["message"].is_string());
    }
    let out = okg(&home, &["list", "alpha", "--limit", "0", "--", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
