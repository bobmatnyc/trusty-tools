//! `ta okg import-contacts` against the built binary (#14462).
//!
//! Why: the console reads the exit status, the one line on stdout and the
//! text on stderr, and only the binary shows all three. The contacts are
//! invented and every run is under a temporary `$HOME`.
//! Test: this file IS the test.

mod common;

use std::io::Write as _;
use std::process::Stdio;

use tempfile::TempDir;

/// The exit code, stdout and stderr of one verb with `body` on stdin.
fn ask(home: &TempDir, verb: &str, body: &str) -> (Option<i32>, String, String) {
    let mut cmd = common::ta(home);
    cmd.args(["okg", "import-contacts", verb])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("run ta");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(body.as_bytes()).expect("write");
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn the_binary_answers_with_counts_and_refuses_with_a_kind() {
    let home = tempfile::tempdir().expect("home");
    let one = home.path().join("trusty-agents/one");
    std::fs::create_dir_all(&one).expect("instance");
    let contact = r#"{"id": "c1", "name": "Sample One", "addresses": ["one@example.org"]"#;
    let good = format!(r#"{{"contacts": [{contact}}}]}}"#);
    let (code, out, err) = ask(&home, "preview", &good);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("Error: not_set: "), "{err}");

    let table = "[okg.contacts]\nsource = \"apple\"\n";
    std::fs::write(one.join("config.toml"), table).expect("config");
    let note = format!(r#"{{"contacts": [{contact}, "note": "Sample note"}}]}}"#);
    let (code, _, err) = ask(&home, "preview", &note);
    assert_eq!(code, Some(2));
    assert!(err.contains("Error: invalid: "), "{err}");

    let (code, out, err2) = ask(&home, "preview", &good);
    assert_eq!(code, Some(0), "{err2}");
    let shown: serde_json::Value = serde_json::from_str(&out).expect("one JSON object");
    assert_eq!(
        (&shown["new"], &shown["dry_run"]),
        (&1.into(), &true.into())
    );
    for said in [err, out, err2] {
        assert!(!said.contains("Sample") && !said.contains("example.org"));
    }
}
