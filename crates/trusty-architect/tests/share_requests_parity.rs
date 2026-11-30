//! W1b: the `share_requests.py` port against the frozen script's goldens.
//!
//! What: each case in `tests/fixtures/share/requests_cases.json` seeds a temp
//! inbox and share log, runs `share::requests_cli::run` on the case's argv at
//! the generator's fixed clock, and compares stdout, stderr, the exit code,
//! the files left behind and the queue and log bytes with what the script did.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use trusty_architect::share::requests::{alert_rows, enqueue, last_shares, queued};
use trusty_architect::share::requests_cli::{Options, run};

const NOW: &str = "2026-11-01T12:00:00Z";

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/share")
        .join(name);
    let text = fs::read_to_string(&p).expect("fixture readable");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn listing(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn read_opt(p: &Path) -> Value {
    fs::read_to_string(p).map_or(Value::Null, Value::String)
}

#[test]
fn share_requests_cli_matches_python_goldens() {
    let cases = fixture("requests_cases.json");
    let cases = cases.as_array().expect("case list");
    assert!(cases.len() >= 19, "every golden case is present");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for (rel, content) in case["before"].as_object().expect("before") {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(&p, content.as_str().expect("text")).expect("seed");
        }
        let argv: Vec<String> = case["argv"]
            .as_array()
            .expect("argv")
            .iter()
            .map(|a| a.as_str().expect("arg").to_owned())
            .collect();
        let now = || NOW.to_owned();
        let opts = Options {
            inbox: root.join("inbox"),
            log: root.join(case["log_rel"].as_str().expect("log_rel")),
            now: &now,
        };
        let out = run(&argv, &opts);
        assert_eq!(
            out.stdout,
            case["stdout"].as_str().expect("stdout"),
            "{name}: stdout"
        );
        assert_eq!(
            out.stderr,
            case["stderr"].as_str().expect("stderr"),
            "{name}: stderr"
        );
        assert_eq!(
            i64::from(out.code),
            case["code"].as_i64().expect("code"),
            "{name}: code"
        );
        let files: Vec<String> = case["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|f| f.as_str().expect("file").to_owned())
            .collect();
        assert_eq!(listing(root), files, "{name}: files left behind");
        let queue = read_opt(&root.join("inbox/share-requests.jsonl"));
        assert_eq!(queue, case["requests_after"], "{name}: queue bytes");
        assert_eq!(read_opt(&opts.log), case["log_after"], "{name}: log bytes");
    }
}

#[test]
fn share_requests_enqueue_dedupes_and_alert_rows_format() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let inbox = tmp.path().join("inbox");
    let hex = || "0a1b2c3d".to_owned();
    let (req, created) = enqueue(
        &inbox,
        "slack",
        "proj-a",
        "notes/a.md",
        None,
        "A brief",
        NOW,
        &hex,
    )
    .expect("enqueue");
    assert!(created);
    assert_eq!(
        req.dumps(),
        r#"{"id": "sr0a1b2c3d", "ts": "2026-11-01T12:00:00Z", "target": "slack", "project": "proj-a", "path": "notes/a.md", "mb_id": "", "title": "A brief", "status": "queued"}"#
    );
    let other = || "ffffffff".to_owned();
    let (again, created) = enqueue(
        &inbox,
        "slack",
        "proj-a",
        "notes/a.md",
        Some("MB1"),
        "x",
        NOW,
        &other,
    )
    .expect("enqueue again");
    assert!(!created, "one queued request per project+path+target");
    assert_eq!(again, req);
    enqueue(
        &inbox,
        "notion",
        "proj-a",
        "notes/a.md",
        Some("MB2"),
        "A brief",
        NOW,
        &other,
    )
    .expect("second target");
    assert_eq!(queued(&inbox).expect("queued").len(), 2);
    assert_eq!(
        alert_rows(&inbox).expect("alerts"),
        vec![
            ("sr0a1b2c3d".to_owned(), "slack - A brief".to_owned()),
            ("srffffffff".to_owned(), "notion MB2 A brief".to_owned()),
        ]
    );
    let log = tmp.path().join("share-log.jsonl");
    fs::write(
        &log,
        concat!(
            r#"{"ts": "t1", "path": "proj-a/notes/a.md", "target": "slack", "url": "u1"}"#,
            "\n",
            r#"{"ts": "t2", "path": "proj-a/notes/a.md", "target": "email", "url": "u2"}"#,
            "\n",
            r#"{"ts": "t3", "path": "proj-a/notes/a.md", "target": "slack", "url": "u3", "ext_id": "E3"}"#,
            "\n"
        ),
    )
    .expect("seed log");
    assert_eq!(
        last_shares("proj-a", "notes/a.md", &log)
            .expect("last shares")
            .dumps(),
        r#"{"slack": {"url": "u3", "ext_id": "E3", "ts": "t3"}}"#
    );
}

#[test]
fn share_requests_binary_lists_an_empty_inbox() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let inbox: PathBuf = tmp.path().join("inbox");
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-share-requests"))
        .arg("list")
        .env("SUPERVISOR_INBOX_DIR", &inbox)
        .env("SHARE_LOG", tmp.path().join("log.jsonl"))
        .current_dir(tmp.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}
