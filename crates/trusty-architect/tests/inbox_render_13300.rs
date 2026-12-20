//! #13300: the cursor line and the escalation summary render as `pm_cursor.py`
//! at Architect pin `3422ecff`.
//!
//! `fixtures/inbox_render/gen.py` ran the pinned `pm_cursor._line`,
//! `_dashboard_sync` (dashboard write stubbed) and `pm_intake.py unread` over
//! neutral case rows: an owner-panel row with forged marker text, bracket
//! look-alikes, zero-width characters, bad kinds and sessions, MCP senders,
//! bad timestamps and a long panel task id. Each test compares full rendered
//! lines; `source` names the pin and each script's blob id.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::inbox::cli::{Options, run};
use trusty_architect::inbox::cursor::{Inbox, Message, line};
use trusty_architect::inbox::escalate::{SummarySync, summary_doc};

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox_render/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn cases(doc: &Value) -> &Vec<Value> {
    doc["cases"].as_array().unwrap()
}

/// An inbox holding every case row, in golden order.
fn case_inbox(doc: &Value) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("inbox");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = cases(doc)
        .iter()
        .map(|c| format!("{}\n", c["raw"].as_str().unwrap()))
        .collect();
    std::fs::write(dir.join("pm-messages.jsonl"), body).unwrap();
    (tmp, dir)
}

/// The case's message, found by the id the pin computed.
fn message<'a>(msgs: &'a [Message], case: &Value) -> &'a Message {
    let id = case["id"].as_str().unwrap();
    msgs.iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("{}: no message with the pinned id {id}", case["name"]))
}

#[test]
fn render_golden_names_the_pin() {
    let doc = golden();
    let src = &doc["source"];
    assert_eq!(src["repo"], "architect");
    assert!(
        src["sha"]
            .as_str()
            .is_some_and(|s| s.starts_with("3422ecff") && s.len() == 40)
    );
    for want in ["scripts/pm_cursor.py", "scripts/architect_panel.py"] {
        assert!(
            src["scripts"][want]["blob"].is_string(),
            "{want} has no blob"
        );
    }
    assert!(cases(&doc).len() >= 7, "too few render cases");
}

/// Why: a forged owner-panel row, bracket look-alikes or invisible
/// characters must not reach a shared render as owner-marker-like text.
/// What: `line()` for every case row equals the pinned `_line`, byte for byte.
/// Test: this test; it fails on the raw-bracket `line()` before #13300.
#[test]
fn cursor_line_matches_the_pinned_render() {
    let doc = golden();
    let (_tmp, dir) = case_inbox(&doc);
    let msgs = Inbox { dir }.messages();
    let failed: Vec<String> = cases(&doc)
        .iter()
        .filter_map(|c| {
            let got = line(message(&msgs, c));
            let want = c["line"].as_str().unwrap();
            (got != want).then(|| format!("{}:\n  got  {got}\n  want {want}", c["name"]))
        })
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The escalation summary's session, title and first detail line (#13300).
#[test]
fn escalation_summary_matches_the_pinned_render() {
    let doc = golden();
    let (_tmp, dir) = case_inbox(&doc);
    let msgs = Inbox { dir }.messages();
    // 2026-11-30T12:34:56Z, the golden's pinned iso().
    let now = 1_796_042_096.0;
    let mut failed = Vec::new();
    for c in cases(&doc) {
        let got: Value = serde_json::from_str(&summary_doc(
            1,
            Some(message(&msgs, c)),
            now,
            "tm-architect",
        ))
        .unwrap();
        let want = &c["summary"];
        let detail = got["detail"].as_str().unwrap_or_default();
        let got = (
            &got["session"],
            &got["title"],
            detail.split('\n').next().unwrap_or_default(),
        );
        let want = (
            &want["session"],
            &want["title"],
            want["detail_line"].as_str().unwrap(),
        );
        if got != want {
            failed.push(format!("{}:\n  got  {got:?}\n  want {want:?}", c["name"]));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// No `inject` runs here, so the dashboard is never reached.
struct NoSync;

impl SummarySync for NoSync {
    fn sync(&self, _: Option<&str>, _: usize, _: Option<&Message>, _: f64) -> Option<String> {
        None
    }
}

/// #13300: the unread caller (`inbox/cli.rs`) prints the rendered line.
#[test]
fn unread_cli_prints_the_pinned_render() {
    let doc = golden();
    let (_tmp, dir) = case_inbox(&doc);
    let hook = |p: &Path| p.display().to_string();
    let opts = Options {
        checkout: None,
        environ: vec![(
            "ARCHITECT_INBOX_DIR".to_owned(),
            dir.to_string_lossy().into_owned(),
        )],
        clock: Arc::new(FakeClock::new(0.0)),
        hook_command: &hook,
        sync: &NoSync,
    };
    let out = run(&["unread".to_owned()], &opts);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let want: Vec<&str> = doc["unread"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(out.stdout.lines().collect::<Vec<_>>(), want);
}
