//! #12471 item f: an unreadable or unparseable per-ledger `state.json` met
//! by `pulse::resolve` is an error that holds the `task_pulse run` cursor,
//! never an orphan the cursor moves past.
//!
//! Synthetic inputs only: ledger code `zyx`, sender `pm-a`.

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::pulse_run::{Pass, run};
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::steer::Item;

const NOW: f64 = 1_795_176_000.0;

fn read(p: &std::path::Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// Two PM lines: the tag under test, then a plain line the cursor must not pass.
fn inbox(dir: &std::path::Path, tag: &str) {
    let line = |text: &str| {
        Json::Obj(vec![
            ("ts".into(), "2026-11-20T08:00:00Z".into()),
            ("sender".into(), "pm-a".into()),
            ("text".into(), text.into()),
        ])
        .dump()
    };
    let body = format!("{}\n{}\n", line(tag), line("no tag here"));
    std::fs::write(dir.join("pm-messages.jsonl"), body).expect("pm");
}

fn dash_item() -> Item {
    Item {
        id: "T93".into(),
        version: 3,
        data: Json::parse(
            r#"{"kind": "task", "status": "open", "created": "2026-11-19T10:00:00Z", "il": "zyx-T0b"}"#,
        )
        .expect("item"),
    }
}

fn run_with_unreadable_ledger(tag: &str, items: Vec<Item>) -> (ShadowRoot, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tmp");
    inbox(tmp.path(), tag);
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    // #12471: the lookup found the ledger directory, but its state.json does not parse.
    let mut look = |_: &str| Some(Err("state.json: expected value at byte 0".to_owned()));
    let all = |_: &str| true;
    let mut pass = Pass {
        items,
        ledger: &mut look,
        il_writable: &all,
        shadow: &shadow,
        dry: false,
        now: NOW,
        ledgers: Vec::new(),
    };
    let r = run(&mut pass, tmp.path(), None).expect("run");
    assert_eq!(r.len(), 1, "the pass stops at the failed line: {r:?}");
    assert_eq!(r[0].status, "error", "{r:?}");
    assert!(r[0].detail.contains("ledger unreadable"), "{r:?}");
    (shadow, tmp)
}

#[test]
fn pulse_unreadable_il_ledger_holds_the_cursor() {
    let (shadow, _tmp) = run_with_unreadable_ledger("Task: zyx-T0b@1119 | pct: 40", Vec::new());
    assert_eq!(
        read(&shadow.pulse_state()),
        "{\"offset\": 0, \"seen\": {}}",
        "the cursor holds before the line whose ledger could not be read"
    );
    assert!(
        !shadow.pulse_orphans().exists(),
        "an unreadable ledger is not an orphan"
    );
}

#[test]
fn pulse_unreadable_ledger_of_a_dashboard_task_holds_the_cursor() {
    let (shadow, _tmp) = run_with_unreadable_ledger("Task: T93 | pct: 40", vec![dash_item()]);
    assert_eq!(
        read(&shadow.pulse_state()),
        "{\"offset\": 0, \"seen\": {}}",
        "the dashboard write waits with the IL note"
    );
    assert!(
        !shadow.dashboard_writes().exists(),
        "no half-applied pulse: the dashboard item is not written either"
    );
}
