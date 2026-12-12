//! #11881 differential fixture: one scratch owner-queue store, read by the
//! Rust owner-kind derivation (`poller::owner_kinds`, #12448) and by
//! `fleet-poll.py`'s six owner alert functions (`owner_feedback_alerts`,
//! `owner_unpark_alerts`, `owner_command_alerts`, `owner_interactive_alerts`,
//! `owner_effort_alerts`, `owner_steer_alerts`). Kind, fingerprint
//! (`<id>@<at>`), detail and display must agree row for row.
//!
//! The documents are `tests/owner_kinds_11881.rs`'s pending fixtures, one
//! per kind (three for `steer`: an item steer, an IL steer and a page ask).
//!
//! Needs the Architect checkout, outside this repo: set
//! `ARCHITECT_FLEET_POLL` to its `scripts/fleet-poll.py`; `python3` comes
//! from `PATH` unless `ARCHITECT_PYTHON` names another. Ignored by default;
//! run it with `--include-ignored`. Run without the variable, or with no
//! Python, it fails: it never passes on a missing dependency. The Python
//! side runs `-I -B` with a cleared environment, `HOME` and
//! `SUPERVISOR_INBOX_DIR` in the temp dir, so it writes nothing outside it.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use trusty_architect::dashboard::Format;
use trusty_architect::poller::owner_answers::AnswerStore;
use trusty_architect::poller::owner_kinds::owner_kind_alerts;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// `(kind, fingerprint, detail, display)`.
type Row = (String, String, String, String);

/// 2026-12-01T14:00:33Z: `Tgi`'s park (until 14:00:00Z) is due.
const NOW: f64 = 1_796_133_633.0;

const NO_SCRIPT: &str =
    "ARCHITECT_FLEET_POLL is not set: point it at the Architect checkout's scripts/fleet-poll.py";

const DRIVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/owner_kinds_11881/fleet_poll_owner_kinds.py"
);

/// Writes `doc` as `<store>/<coll>/<id>.json` (dir format).
fn put(store: &Path, coll: &str, id: &str, doc: &Value) -> TestResult {
    let dir = store.join(coll);
    fs::create_dir_all(&dir)?;
    let text = serde_json::to_string_pretty(doc)? + "\n";
    fs::write(dir.join(format!("{id}.json")), text)?;
    Ok(())
}

/// One pending document per owner kind.
fn seed(store: &Path) -> TestResult {
    let docs = [
        (
            "items",
            "T07",
            json!({"status": "done", "title": "T07",
                   "feedback": {"status": "new", "at": "2026-10-09T13:29:31.870Z",
                                "note": "Status?", "to": "task"}}),
        ),
        (
            "items",
            "Tgi",
            json!({"status": "open", "title": "Tgi",
                   "parked": {"at": "2026-11-30T14:00:00Z", "until": "2026-12-01T14:00:00Z"}}),
        ),
        (
            "items",
            "Bpx",
            json!({"status": "interactive", "answered_at": "2026-11-26T19:26:56.943Z",
                   "title": "Sample session: pick any one open question from the example list, then say which one to take up next."}),
        ),
        (
            "items",
            "Ta8",
            json!({"status": "open", "title": "Ta8",
                   "steer_requests": [{"text": "I want the demo checklist as a local browser page so I can sort it by hand.",
                                       "at": "2026-11-12T16:33:21.410Z"}]}),
        ),
        (
            "effort_tunes",
            "E02",
            json!({"status": "new", "goal": "G01", "direction": "more", "bias_after": 2,
                   "at": "2026-10-11"}),
        ),
        (
            "il_steers",
            "L02",
            json!({"status": "new", "text": "focus on tests", "task": "T9", "session": "alpha",
                   "at": "2026-10-11T02:00Z"}),
        ),
        (
            "il_steers",
            "L05",
            json!({"status": "new", "text": "Add a nightly backup check", "ask_type": "task",
                   "by": "", "filed_as": "T42", "dash": "S01", "at": "2026-11-20T10:00:00Z"}),
        ),
        (
            "sessions",
            "S0a",
            json!({"name": "alpha",
                   "command": {"status": "new", "type": "activate", "text": "go",
                               "at": "2026-10-11T00:00Z"}}),
        ),
    ];
    for (coll, id, doc) in &docs {
        put(store, coll, id, doc)?;
    }
    Ok(())
}

/// The Rust rows, sorted.
fn rust_rows(store: &Path) -> TestResult<Vec<Row>> {
    let s = AnswerStore {
        root: store.to_path_buf(),
        format: Format::Dir,
        ilio_trial: false,
    };
    let alerts = owner_kind_alerts(&s, NOW)?;
    let mut rows: Vec<Row> = alerts
        .into_iter()
        .map(|a| (a.kind, a.fingerprint, a.detail, a.display))
        .collect();
    rows.sort();
    Ok(rows)
}

/// The Python rows, sorted; `Err` when the variable is unset, Python is
/// missing, or the driver fails (a store read error included).
fn python_rows(store: &Path, scratch: &Path) -> TestResult<Vec<Row>> {
    let script = std::env::var("ARCHITECT_FLEET_POLL").map_err(|_| NO_SCRIPT)?;
    let python = std::env::var("ARCHITECT_PYTHON")
        .unwrap_or_else(|_| "python3".to_owned());
    let inbox = scratch.join("inbox");
    fs::create_dir_all(&inbox)?;
    let out = Command::new(&python)
        .args(["-I", "-B", DRIVER, script.as_str()])
        .arg(store)
        .arg(NOW.to_string())
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", scratch)
        .env("SUPERVISOR_INBOX_DIR", &inbox)
        .env("DASHBOARD_ROOT", store)
        .env("TZ", "UTC")
        .output()
        .map_err(|e| format!("{python} did not start: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("driver exited {}: {err}", out.status).into());
    }
    let mut rows = Vec::new();
    for line in String::from_utf8(out.stdout)?.lines() {
        let v: Value = serde_json::from_str(line)?;
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        rows.push((s("kind"), s("fingerprint"), s("detail"), s("display")));
    }
    rows.sort();
    Ok(rows)
}

/// #11881: the same store gives the same six kinds' rows in Rust and in
/// `fleet-poll.py`. Eight documents, eight rows on each side, so an empty
/// read on both sides fails rather than matching.
#[test]
#[ignore = "needs the architect checkout: set ARCHITECT_FLEET_POLL to its scripts/fleet-poll.py"]
fn owner_kinds_match_fleet_poll_on_one_store() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let store = tmp.path().join("owner-queue");
    seed(&store)?;
    let rust = rust_rows(&store)?;
    let python = python_rows(&store, tmp.path())?;
    assert_eq!(rust.len(), 8, "one row per document: {rust:#?}");
    let kinds: BTreeSet<&str> = rust.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(kinds.len(), 6, "all six kinds: {kinds:?}");
    for (r, p) in rust.iter().zip(&python) {
        assert_eq!(r, p, "Rust (left) differs from fleet-poll.py (right)");
    }
    assert_eq!(rust.len(), python.len(), "Python rows: {python:#?}");
    Ok(())
}
