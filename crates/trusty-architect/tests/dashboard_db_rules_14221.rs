//! #14221: two rules the live `dashboard-db.py` gained after the frozen recordings.
//!
//! A `brief_pending` decision may have a short `detail`, and an `interactive`
//! decision counts as answered. The expected values follow from reading
//! `default_item_fields`, `tally`, `decision_counts` and `summary_lines`; they
//! are not a recording. The recordings are listed in
//! `fixtures/dashboard-db/awaiting.json`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{Kick, Options, run};

/// 2026-10-10T02:40:00Z.
const NOW: f64 = 1_791_600_000.0;
const SHORT: &str = "dashboard-db: invalid_argument: a D item needs `detail` (alias `context`) of at least 120 characters: a few plain-language sentences on the decision context\n";

/// Runs the command line on the store `<root>/oq`: exit code, stdout, stderr.
fn go(root: &Path, args: &[&str]) -> (i32, String, String) {
    let env = |_: &str| -> Option<String> { None };
    let kick: Kick = Arc::new(|| Err("the kick must not run here".into()));
    let o = Options {
        checkout: root.to_path_buf(),
        cwd: root.to_path_buf(),
        env: &env,
        clock: Arc::new(FakeClock::new(NOW)),
        datg: "datg".into(),
        kick,
        kick_timeout: Duration::from_secs(5),
    };
    let mut argv = vec!["--root".to_owned(), root.join("oq").display().to_string()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    let out = run(&argv, &mut std::io::empty(), &o);
    (out.code, out.stdout, out.stderr)
}

fn create_d(root: &Path, body: &Value) -> (i32, String, String) {
    go(root, &["create", "items", "D", "--json", &body.to_string()])
}

fn stored(root: &Path, id: &str) -> Value {
    let text = std::fs::read_to_string(root.join(format!("oq/items/{id}.json"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn brief_pending_decisions_are_exempt_from_the_detail_minimum() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("oq")).unwrap();
    // Short `detail`, short `context`, and a `summary` with no `detail`.
    for (id, extra) in [
        ("D01", json!({"detail": "short"})),
        ("D02", json!({"context": "short"})),
        ("D03", json!({"summary": "short"})),
    ] {
        let mut body = json!({"title": "Pick a plan", "status": "brief_pending"});
        for (k, v) in extra.as_object().unwrap() {
            body[k.as_str()] = v.clone();
        }
        let (code, out, err) = create_d(&root, &body);
        assert_eq!((code, err.as_str()), (0, ""), "{id}: {out}");
        assert_eq!(stored(&root, id)["status"], "brief_pending", "{id}");
    }
    // The exemption is the exact status only; the default status is `open`.
    for status in [
        None,
        Some(json!("open")),
        Some(json!("Brief_pending")),
        Some(json!(null)),
    ] {
        let mut body = json!({"title": "Pick a plan", "detail": "short"});
        if let Some(s) = &status {
            body["status"] = s.clone();
        }
        let (code, out, err) = create_d(&root, &body);
        assert_eq!((code, out.as_str(), err.as_str()), (2, "", SHORT), "{body}");
    }
    // The title and description rule still holds for a `brief_pending` item.
    let (code, _, err) = create_d(
        &root,
        &json!({"title": "Pick a plan", "status": "brief_pending"}),
    );
    assert_eq!(code, 2);
    assert!(err.contains("a decision needs a non-empty \"summary\" or \"detail\""));
}

/// The interactive rule goes by the `D` id prefix, not by `kind`.
#[test]
fn interactive_decisions_count_as_answered() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let items = root.join("oq/items");
    std::fs::create_dir_all(&items).unwrap();
    for (id, mut doc) in [
        ("B01", json!({"kind": "blocker", "status": "interactive"})),
        ("D01", json!({"kind": "decision", "status": "open"})),
        ("D02", json!({"kind": "decision", "status": "interactive"})),
        // Relayed: in `interactive`, but no longer waiting for the Architect.
        (
            "D03",
            json!({"kind": "decision", "status": "interactive", "relayed_at": "2026-10-09T00:00:00Z"}),
        ),
        // `parked` parks an open item only, so this one is still answered.
        (
            "D04",
            json!({"kind": "question", "status": "interactive", "parked": true}),
        ),
        // A self-test canary is never counted.
        (
            "D05",
            json!({"kind": "decision", "status": "interactive", "selftest": true}),
        ),
        // A decision under another prefix stays open.
        ("Q01", json!({"kind": "decision", "status": "interactive"})),
    ] {
        doc["title"] = json!("Sample");
        doc["version"] = json!(1);
        std::fs::write(items.join(format!("{id}.json")), doc.to_string()).unwrap();
    }
    let (code, out, err) = go(&root, &["tally", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"open": 2, "questions": 2, "actions": 0, "tasks": 0, "answered_unrelayed": 2,
               "parked": 0, "decisions": 1, "blockers": 1, "interactive": 5, "running": 0})
    );
    assert_eq!(go(&root, &["tally"]).1, "1 decisions, 1 blockers\n");
    let (code, out, _) = go(&root, &["summary"]);
    assert_eq!(code, 0);
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines.contains(&"asked interactively: B01, D02, D03, D04, D05, Q01"),
        "{out}"
    );
    assert!(
        lines.contains(&"decisions: 1 to decide, 2 answered, waiting for the Architect"),
        "{out}"
    );
}
