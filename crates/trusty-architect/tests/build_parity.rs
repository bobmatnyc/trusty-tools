//! Parity of the build port (#12284) against goldens the frozen Python wrote.
//! Regenerate with `tests/fixtures/build/gen.py` (see its README).

use std::path::{Path, PathBuf};
use std::process::Command;

use trusty_architect::build::{BuildRig, cancel_reply, context_json, pipeline_json};
use trusty_architect::dashboard::Format;

fn dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/build")
        .join(sub)
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn rig() -> BuildRig {
    BuildRig {
        owner_label: "Owner".into(),
        runner_host: "GATE".into(),
        runner_match: "evo".into(),
    }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("fixture JSON")
}

#[test]
fn build_pipeline_matches_python_goldens() {
    for case in ["with-ext", "no-ext"] {
        let input = read(&dir("pipeline").join(format!("{case}.input.json")));
        let want = read(&dir("pipeline").join(format!("{case}.expected.json")));
        let got = pipeline_json(&input, &rig()).expect("pipeline");
        assert_eq!(format!("{got}\n"), want, "case {case}");
    }
}

#[test]
fn build_pipeline_bin_prints_the_golden() {
    let input = dir("pipeline").join("with-ext.input.json");
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-build-pipeline"))
        .arg(&input)
        .args([
            "--owner-label",
            "Owner",
            "--runner-host",
            "GATE",
            "--runner-match",
            "evo",
        ])
        .output()
        .expect("run the bin");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        read(&dir("pipeline").join("with-ext.expected.json"))
    );
    let bad = Command::new(env!("CARGO_BIN_EXE_trusty-architect-build-pipeline"))
        .arg(&input)
        .output()
        .expect("run the bin");
    assert_eq!(bad.status.code(), Some(2), "the rig names are required");
}

#[test]
fn build_context_matches_python_goldens() {
    let d = dir("context");
    let root = d.to_string_lossy().into_owned();
    let cases = json(&read(&d.join("cases.json")));
    let want = json(&read(&d.join("expected.json")));
    for (case, exp) in cases
        .as_array()
        .expect("cases")
        .iter()
        .zip(want.as_array().expect("expected"))
    {
        let name = case["name"].as_str().expect("name");
        let store = format!(
            "{root}/{}",
            case.get("store")
                .and_then(|s| s.as_str())
                .unwrap_or("store")
        );
        let metas = match &case["metas"] {
            serde_json::Value::String(e) => Err(e.clone()),
            m => Ok(m
                .as_array()
                .expect("metas")
                .iter()
                .map(|p| {
                    (
                        p[0].as_str().expect("s").to_owned(),
                        format!("{root}/{}", p[1].as_str().expect("p")),
                    )
                })
                .collect()),
        };
        let got = context_json(&store, Format::Dir, metas).replace(&root, "<ROOT>");
        assert_eq!(got, exp["out"].as_str().expect("out"), "case {name}");
    }
}

#[test]
fn build_cancel_matches_python_goldens() {
    let d = dir("cancel");
    let cases = json(&read(&d.join("cases.json")));
    let want = json(&read(&d.join("expected.json")));
    let items = cases["items"].to_string();
    for (case, exp) in cases["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .zip(want.as_array().expect("expected"))
    {
        let name = case["name"].as_str().expect("name");
        let inbox = tempfile::tempdir().expect("tempdir");
        let ok = case["gh_ok"].as_bool().expect("gh_ok");
        let detail = case["gh_detail"].as_str().expect("detail").to_owned();
        let mut called = false;
        let reply = cancel_reply(
            &case["body"].to_string(),
            || Ok::<_, String>(items.clone()),
            |_, _| {
                called = true;
                (ok, detail)
            },
            inbox.path(),
            "<TS>",
            "local:http://127.0.0.1:1",
        )
        .expect("reply");
        assert_eq!(
            u64::from(reply.status),
            exp["status"].as_u64().expect("status"),
            "case {name}"
        );
        assert_eq!(
            reply.body,
            exp["body"].as_str().expect("body"),
            "case {name}"
        );
        let rows: Vec<&str> = exp["audit"]
            .as_array()
            .expect("audit")
            .iter()
            .map(|r| r.as_str().expect("row"))
            .collect();
        assert_eq!(
            reply.audit.as_deref().into_iter().collect::<Vec<_>>(),
            rows,
            "case {name}"
        );
        let log = inbox.path().join("build-cancels.jsonl");
        let on_disk = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            on_disk.lines().collect::<Vec<_>>(),
            rows,
            "case {name}: log file"
        );
        assert_eq!(
            called,
            reply.status == 200 || reply.status == 502,
            "case {name}: cancel ran"
        );
    }
}

/// One accepted cancel request against `inbox`: the gh cancel succeeds.
fn accepted_cancel(inbox: &Path) -> Result<trusty_architect::build::CancelReply, String> {
    let items = r#"[{"kind": "ci", "repo": "org-a/alpha", "id": 11, "status": "running"}]"#;
    cancel_reply(
        r#"{"repo": "org-a/alpha", "id": "11"}"#,
        || Ok::<_, String>(items.to_owned()),
        |_, _| (true, "ok".to_owned()),
        inbox,
        "<TS>",
        "local:x",
    )
    .map_err(|e| e.to_string())
}

#[test]
fn cancel_reply_fails_closed_when_the_audit_log_is_unwritable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let inbox = dir.path().join("inbox");
    std::fs::write(&inbox, "a file where the inbox directory goes").expect("write");
    let got = accepted_cancel(&inbox);
    let err = got.expect_err("an unwritten audit row is an error, not a 200");
    assert!(err.contains("build-cancels.jsonl"), "{err}");
    assert!(
        err.contains("200"),
        "the error names the reply it withheld: {err}"
    );
}

#[test]
fn cancel_audit_terminates_a_torn_tail() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("build-cancels.jsonl"), "{\"ts\": \"torn").expect("write");
    let reply = accepted_cancel(dir.path()).expect("reply");
    let log = read(&dir.path().join("build-cancels.jsonl"));
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert_eq!(lines[0], "{\"ts\": \"torn");
    assert_eq!(Some(lines[1]), reply.audit.as_deref());
    assert!(log.ends_with('\n'));
}

const PIPELINE_BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-build-pipeline");

/// #12284: a missing rig flag is a usage error in any directory, a checkout
/// with a rig table included; no name is inferred.
#[test]
fn build_pipeline_bin_requires_every_rig_flag() {
    let input = dir("pipeline").join("with-ext.input.json");
    let co = tempfile::tempdir().expect("tempdir");
    std::fs::write(co.path().join("ARCHITECT.md"), "x\n").expect("marker");
    std::fs::create_dir(co.path().join("local")).expect("mkdir");
    std::fs::write(
        co.path().join("local/rig.json"),
        r#"{"owner_handles": ["Owner"], "runner_name": "GATE"}"#,
    )
    .expect("rig");
    let flags = [
        ["--owner-label", "Owner"],
        ["--runner-host", "GATE"],
        ["--runner-match", "evo"],
    ];
    for missing in 0..flags.len() {
        let mut cmd = Command::new(PIPELINE_BIN);
        cmd.current_dir(co.path()).arg(&input);
        for (i, f) in flags.iter().enumerate() {
            if i != missing {
                cmd.args(f);
            }
        }
        let out = cmd.output().expect("run");
        assert_eq!(out.status.code(), Some(2), "missing {}", flags[missing][0]);
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage:"));
    }
    let no_input = Command::new(PIPELINE_BIN)
        .current_dir(co.path())
        .args(flags.concat())
        .output()
        .expect("run");
    assert_eq!(no_input.status.code(), Some(2), "the input is required");
}

/// #12302: a failed or unreadable Build view lookup is `BuildError::Lookup`
/// (the server answers 500) and writes no `refused` audit row.
#[test]
fn cancel_reply_fails_closed_when_the_lookup_fails() {
    use trusty_architect::build::BuildError;
    let body = r#"{"repo": "org-a/alpha", "id": "11"}"#;
    for (name, looked) in [
        ("lookup error", Err("gh unreachable".to_owned())),
        ("not json", Ok("<html>".to_owned())),
        ("not a list", Ok(r#"{"items": []}"#.to_owned())),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cancelled = false;
        let got = cancel_reply(
            body,
            || looked,
            |_, _| {
                cancelled = true;
                (true, "ok".to_owned())
            },
            dir.path(),
            "<TS>",
            "local:x",
        );
        assert!(
            matches!(got, Err(BuildError::Lookup(_))),
            "case {name}: {got:?}"
        );
        assert!(!cancelled, "case {name}: no cancel after a failed lookup");
        assert!(
            !dir.path().join("build-cancels.jsonl").exists(),
            "case {name}: no audit row"
        );
    }
}
