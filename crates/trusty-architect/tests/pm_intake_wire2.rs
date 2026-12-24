//! #12301 wire-2: the PM intake's `triage.jsonl` records and `pm-digest.py`,
//! against goldens `fleet-poll.py`'s own scripts recorded.
//!
//! `tests/fixtures/pm_intake_wire2/gen.py` ran `pm_intake.poll_step` and
//! `pm-digest.py main` from an export of the Architect checkout (the golden's
//! `source` names the sha and each script's blob). Every file here lives in a
//! tempdir.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};
use trusty_architect::classify::{Alert, alert};
use trusty_architect::inbox::cursor::Inbox;
use trusty_architect::inbox::digest;
use trusty_architect::poller::pm_intake::pm_intake_step;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pm_intake_wire2/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// Appends `lines` to `path`, one per line, as the generator did.
fn append(path: &Path, lines: &[Value]) -> std::io::Result<()> {
    let mut body = fs::read_to_string(path).unwrap_or_default();
    for l in lines {
        body.push_str(text(l));
        body.push('\n');
    }
    fs::write(path, body)
}

/// `pm_intake.poll_step`, cycle by cycle: the wake fingerprints, the
/// `triage.jsonl` bytes each cycle added (none at all in a dry run), the
/// printed held lines and the offset.
#[test]
fn triage_records_match_python_goldens() -> TestResult {
    let g = golden()?;
    for case in arr(&g["triage"]) {
        let name = text(&case["name"]);
        for run in arr(&case["runs"]) {
            let dry = run["dry_run"].as_bool().unwrap_or_default();
            let dir = tempfile::tempdir()?;
            let inbox = Inbox {
                dir: dir.path().to_path_buf(),
            };
            append(&inbox.path("pm-acks.jsonl"), arr(&case["ack_rows"]))?;
            append(&inbox.path("mcp-replies.jsonl"), arr(&case["reply_rows"]))?;
            let (queue, triage) = (inbox.path("pm-messages.jsonl"), inbox.path("triage.jsonl"));
            let mut state = Map::new();
            for (i, step) in arr(&run["steps"]).iter().enumerate() {
                let at = format!("{name} dry={dry} step {i}");
                let now = step["now"].as_f64().unwrap_or_default();
                append(&queue, arr(&step["lines"]))?;
                let before = fs::read_to_string(&triage).unwrap_or_default();
                let mut log = Vec::new();
                let got = pm_intake_step(
                    &mut state,
                    &queue,
                    &inbox,
                    &triage,
                    "tm-architect",
                    now,
                    dry,
                    &mut log,
                );
                assert!(got.failing.is_none(), "{at}: {:?}", got.failing);
                let fps: Vec<Value> = got
                    .alerts
                    .iter()
                    .map(|a| Value::from(a.fingerprint.clone()))
                    .collect();
                assert_eq!(fps, arr(&step["alerts"]), "{at}: wake fingerprints");
                let added = fs::read_to_string(&triage)
                    .ok()
                    .map(|after| Value::from(&after[before.len()..]));
                assert_eq!(
                    added.unwrap_or(Value::Null),
                    step["triage_added"],
                    "{at}: triage.jsonl"
                );
                let printed: Vec<Value> = log.into_iter().map(Value::from).collect();
                assert_eq!(printed, arr(&step["printed"]), "{at}: printed lines");
                assert_eq!(state.get("pm_offset"), Some(&step["pm_offset"]), "{at}");
            }
        }
    }
    Ok(())
}

/// #13300: every wake alert, detail and session, equals the alert
/// `fleet-poll.py`'s `alert()` builds from what `pm_intake.step` passed it
/// at the pin: the `[pm]` tag, the bracket map, `kind?`, `session?`, the
/// owner-panel tag and the row_id dedupe. An owner-panel row's status (the
/// broker verifier's output, not ported) is compared without its suffix,
/// `detail_without_status`. Red on origin/main 108e78d6a8: no `[pm]` tag, raw
/// brackets, and a repeated owner text with a new row_id held as a duplicate.
#[test]
fn wake_alerts_match_python_render_goldens() -> TestResult {
    let g = golden()?;
    let mut checked = 0;
    for case in arr(&g["triage"]) {
        let name = text(&case["name"]);
        for run in arr(&case["runs"]) {
            let dry = run["dry_run"].as_bool().unwrap_or_default();
            let dir = tempfile::tempdir()?;
            let inbox = Inbox {
                dir: dir.path().to_path_buf(),
            };
            append(&inbox.path("pm-acks.jsonl"), arr(&case["ack_rows"]))?;
            append(&inbox.path("mcp-replies.jsonl"), arr(&case["reply_rows"]))?;
            let (queue, triage) = (inbox.path("pm-messages.jsonl"), inbox.path("triage.jsonl"));
            let mut state = Map::new();
            for (i, step) in arr(&run["steps"]).iter().enumerate() {
                let at = format!("{name} dry={dry} step {i}");
                let now = step["now"].as_f64().unwrap_or_default();
                append(&queue, arr(&step["lines"]))?;
                let mut log = Vec::new();
                let got = pm_intake_step(
                    &mut state,
                    &queue,
                    &inbox,
                    &triage,
                    "tm-architect",
                    now,
                    dry,
                    &mut log,
                );
                let want: Vec<Alert> = arr(&step["alert_rows"])
                    .iter()
                    .map(|r| {
                        let detail = r.get("detail_without_status").unwrap_or(&r["detail"]);
                        alert(
                            "pm_message",
                            text(&r["fingerprint"]),
                            text(detail),
                            text(&r["session"]),
                            "",
                            now,
                        )
                    })
                    .collect();
                assert_eq!(got.alerts, want, "{at}: wake alerts");
                checked += want.len();
            }
        }
    }
    assert!(checked > 0, "the golden carries no alert_rows");
    Ok(())
}

/// `pm-digest.py main(argv)`: stdout, stderr, the exit code and the
/// `digest-state.json` left behind.
#[test]
fn digest_matches_python_goldens() -> TestResult {
    let g = golden()?;
    for case in arr(&g["digest"]) {
        let name = text(&case["name"]);
        let dir = tempfile::tempdir()?;
        let inbox = dir.path().join("inbox");
        fs::create_dir_all(&inbox)?;
        append(&inbox.join("pm-messages.jsonl"), arr(&case["lines"]))?;
        let state = inbox.join("digest-state.json");
        if let Some(s) = case["state"].as_str() {
            fs::write(&state, s)?;
        }
        let dir_text = inbox.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "ARCHITECT_INBOX_DIR").then(|| dir_text.clone());
        let argv: Vec<String> = arr(&case["argv"])
            .iter()
            .map(|a| text(a).to_owned())
            .collect();
        let now = case["now"].as_f64().unwrap_or_default();
        let out = digest::run(&argv, &env, None, now);
        assert_eq!(out.stdout, text(&case["stdout"]), "{name}: stdout");
        assert_eq!(out.stderr, text(&case["stderr"]), "{name}: stderr");
        assert_eq!(
            Some(i64::from(out.code)),
            case["code"].as_i64(),
            "{name}: exit"
        );
        let after = fs::read_to_string(&state).ok().map(Value::from);
        assert_eq!(
            after.unwrap_or(Value::Null),
            case["state_after"],
            "{name}: state"
        );
    }
    Ok(())
}

/// No inbox and no checkout: exit 1 before any read, as the inbox verbs do.
#[test]
fn digest_without_an_inbox_exits_one() {
    let out = digest::run(&[], &|_| None, None, 0.0);
    assert_eq!(out.code, 1);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr
            .starts_with("pm-digest.py: no Architect checkout"),
        "{}",
        out.stderr
    );
}
