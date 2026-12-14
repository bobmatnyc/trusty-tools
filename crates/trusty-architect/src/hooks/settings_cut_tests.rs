//! Unit tests for the `turn_record.py` settings cut (#12599 AC1).

use serde_json::{Value, json};

use super::{CutError, PYTHON_HOOK, ROUTER, SETTINGS, apply, cut};

const ROUTED: &str = "cd /a || exit 0; /b/.cargo/bin/trusty-architect-hooks 2>/dev/null";
const PYTHON: &str = "cd /a || exit 0; python3 scripts/turn_record.py 2>/dev/null; exit 0";

fn entry(commands: &[&str]) -> Value {
    let hooks: Vec<Value> = commands
        .iter()
        .map(|c| json!({"type": "command", "command": c, "timeout": 5}))
        .collect();
    json!({"matcher": "*", "hooks": hooks})
}

/// The live Architect shape of 2026-12-14: the router entry, then the Python one.
fn live() -> Value {
    json!({
        "env": {"A": "1"},
        "hooks": {
            "PreToolUse": [entry(&["/b/trusty-architect-hooks"])],
            "Stop": [entry(&[ROUTED]), entry(&[PYTHON])],
            "UserPromptSubmit": [entry(&[ROUTED])],
        },
        "statusLine": {"type": "command"},
    })
}

fn stop_commands(v: &Value) -> Vec<String> {
    v["hooks"]["Stop"]
        .as_array()
        .expect("Stop")
        .iter()
        .flat_map(|e| e["hooks"].as_array().expect("hooks").clone())
        .map(|h| h["command"].as_str().expect("command").to_owned())
        .collect()
}

/// Why: AC1 of #12599 failed on the live settings: Stop still ran
/// `python3 scripts/turn_record.py`. What: the cut leaves only the router on
/// Stop, drops the emptied entry, and keeps every other key, value and key
/// order; a shared entry keeps its other hooks. Test: this test.
#[test]
fn the_python_turn_record_hook_is_cut_and_the_router_kept() {
    let (text, removed) = cut(&live().to_string()).expect("cut").expect("a change");
    assert_eq!(removed, 1);
    assert!(text.ends_with("}\n"));
    let v: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(stop_commands(&v), [ROUTED]);
    assert!(!text.contains(PYTHON_HOOK), "{text}");
    let mut want = live();
    want["hooks"]["Stop"] = json!([entry(&[ROUTED])]);
    assert_eq!(v, want);
    let order: Vec<usize> = ["\"env\"", "\"hooks\"", "\"statusLine\""]
        .iter()
        .map(|k| text.find(k).expect(k))
        .collect();
    assert!(order.windows(2).all(|p| p[0] < p[1]), "{text}");

    let mut shared = live();
    shared["hooks"]["Stop"] = json!([entry(&[ROUTED, PYTHON, "echo mine"])]);
    let (text, removed) = cut(&shared.to_string()).expect("cut").expect("a change");
    assert_eq!(removed, 1);
    let v: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(stop_commands(&v), [ROUTED, "echo mine"]);
}

/// Why: a re-run of `init` on settings already cut, or never given the
/// Python hook, must change nothing. What: empty text, no `hooks`, no
/// `Stop`, and a Stop with no Python hook are each `None`. Test: this test.
#[test]
fn nothing_to_cut_is_none() {
    let mut no_python = live();
    no_python["hooks"]["Stop"] = json!([entry(&[ROUTED])]);
    for text in [
        "  \n".to_owned(),
        json!({"env": {}}).to_string(),
        json!({"hooks": {"PreToolUse": []}}).to_string(),
        no_python.to_string(),
    ] {
        assert_eq!(cut(&text), Ok(None), "{text}");
    }
}

/// Why: the cut must never guess at a shape it does not know, or report
/// success over a file it could not read (fail closed). What: each bad
/// shape is an error naming where; text that is not JSON is `Json`.
/// Test: this test.
#[test]
fn bad_shapes_refuse_and_name_the_place() {
    let cases = [
        (json!([1]), "the settings"),
        (json!({"hooks": []}), "hooks"),
        (json!({"hooks": {"Stop": {}}}), "hooks.Stop"),
        (json!({"hooks": {"Stop": ["x"]}}), "hooks.Stop[0]"),
        (
            json!({"hooks": {"Stop": [{"hooks": "x"}]}}),
            "hooks.Stop[0].hooks",
        ),
        (
            json!({"hooks": {"Stop": [entry(&[PYTHON]), {"hooks": [1]}]}}),
            "hooks.Stop[1].hooks[0]",
        ),
    ];
    for (doc, at) in cases {
        match cut(&doc.to_string()) {
            Err(CutError::Shape { at: got, .. }) => assert_eq!(got, at, "{doc}"),
            other => panic!("{doc}: {other:?}"),
        }
    }
    assert!(matches!(cut("{broken"), Err(CutError::Json(_))));
}

/// Why: removing the Python hook with no router Stop hook would drop the
/// turn record silently. What: a Python hook beside only a named verb
/// (`trusty-architect-hooks ilio-stop`) or no router at all is `NoRouter`.
/// Test: this test.
#[test]
fn no_router_stop_hook_refuses_the_cut() {
    let verb = format!("/b/{ROUTER} ilio-stop");
    for stop in [
        json!([entry(&[PYTHON])]),
        json!([entry(&[verb.as_str()]), entry(&[PYTHON])]),
    ] {
        let doc = json!({"hooks": {"Stop": stop}});
        assert_eq!(cut(&doc.to_string()), Err(CutError::NoRouter), "{doc}");
    }
}

/// Why: `init` writes the cut and must report, not skip, a file it cannot
/// use. What: `apply` rewrites the live shape once and is `None` on the
/// next run and with no file; settings that are not UTF-8, or a Python hook
/// with no router, are errors and leave the bytes as they were.
/// Test: this test.
#[test]
fn apply_rewrites_the_file_and_refuses_an_unreadable_one() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    assert_eq!(apply(root), Ok(None));
    std::fs::create_dir_all(root.join(".claude")).expect("mkdir");
    let path = root.join(SETTINGS);
    std::fs::write(&path, live().to_string()).expect("write");
    assert_eq!(apply(root), Ok(Some(1)));
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(stop_commands(&v), [ROUTED]);
    assert_eq!(apply(root), Ok(None));
    assert!(!root.join(format!("{SETTINGS}.tmp")).exists());

    let bad: &[u8] = b"{\"hooks\": \xff}";
    std::fs::write(&path, bad).expect("write");
    assert!(matches!(apply(root), Err(CutError::Read(_))));
    assert_eq!(std::fs::read(&path).expect("read"), bad);

    let lone = json!({"hooks": {"Stop": [entry(&[PYTHON])]}}).to_string();
    std::fs::write(&path, &lone).expect("write");
    assert_eq!(apply(root), Err(CutError::NoRouter));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), lone);
}
