//! Parity of the `task_pulse.py` port with the bundled script (#12293).
//!
//! Expected values were printed by Python 3 running the bundled script on
//! synthetic inputs over a fake store and fake ledgers:
//! `tests/fixtures/tasks_w3d2/gen_pulse.py`.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::pulse::{epoch, flags_for, note_of};
use trusty_architect::tasks::track::pulse_run::{Outcome, Pass, load_state, run};
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::steer::Item;
use trusty_architect::tasks::track::tag_pulse::Pulse;

const NOW: f64 = 1_795_176_000.0;

fn fixture() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d2/pulse.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn items(f: &Json) -> Vec<Item> {
    f.arr("items")
        .iter()
        .map(|i| Item {
            id: i.s("id").to_owned(),
            version: i.i("version").expect("version"),
            data: i.get("data").expect("data").clone(),
        })
        .collect()
}

fn outcomes(rs: &[Outcome]) -> Json {
    Json::Arr(
        rs.iter()
            .map(|r| {
                Json::Obj(vec![
                    ("task".into(), r.task.as_str().into()),
                    ("status".into(), r.status.as_str().into()),
                    ("detail".into(), r.detail.as_str().into()),
                ])
            })
            .collect(),
    )
}

fn lines(f: &Json, key: &str) -> String {
    let v: Vec<&str> = f
        .arr(key)
        .iter()
        .map(|l| l.as_str().expect("line"))
        .collect();
    v.join("\n")
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[test]
fn pulse_rules_match_python() {
    let f = fixture();
    for c in f.arr("flags") {
        let c = c.as_arr().expect("case");
        let a = c[0].as_arr().expect("args");
        let (flags, since) = flags_for(
            &a[0],
            a[1].as_i64(),
            Some(&a[2]).filter(|v| **v != Json::Null),
            NOW,
        );
        let got = Json::Arr(vec![
            Json::Arr(flags.into_iter().map(Json::Str).collect()),
            since.map_or(Json::Null, Json::Str),
        ]);
        assert_eq!(got, c[1], "{:?}", a);
    }
    for c in f.arr("notes") {
        let c = c.as_arr().expect("case");
        let t = &c[1];
        let s = |k: &str| t.get(k).and_then(Json::as_str).map(str::to_owned);
        let tag = Pulse {
            done: s("done"),
            est: s("est"),
            remaining: s("remaining"),
            pct: t.get("pct").and_then(Json::as_i64),
            ..Pulse::default()
        };
        assert_eq!(Json::Str(note_of(c[0].as_str().expect("who"), &tag)), c[2]);
    }
    for c in f.arr("epochs") {
        let c = c.as_arr().expect("case");
        let s = c[0].as_str().expect("s");
        assert_eq!(epoch(s).map_or(Json::Null, Json::Float), c[1], "{s}");
    }
}

#[test]
fn pulse_run_matches_python() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let inbox = tmp.path().join("inbox");
    std::fs::create_dir_all(&inbox).expect("inbox");
    let pm = inbox.join("pm-messages.jsonl");
    let partial = r#"{"ts": "2026-11-20T10:30:00Z", "session": "tm-z", "text": "Task: T94"#;
    std::fs::write(&pm, format!("{}\n{partial}", lines(&f, "lines1"))).expect("pm");
    let shadow = ShadowRoot::new(tmp.path());
    let ledgers = f.get("ledgers").expect("ledgers").clone();
    let mut look = |code: &str| match code {
        "bad" => Some(Err("state.json: corrupt".to_owned())),
        c => ledgers.get(c).cloned().map(Ok),
    };
    let all = |_: &str| true;
    let mut pass = Pass {
        items: items(&f),
        ledger: &mut look,
        il_writable: &all,
        shadow: &shadow,
        dry: false,
        now: NOW,
        ledgers: Vec::new(),
    };
    let r1 = run(&mut pass, &inbox, None).expect("run 1");
    assert_eq!(outcomes(&r1), *f.get("run1").expect("run1"));
    assert_eq!(read(&shadow.pulse_state()), f.s("state1"));
    let (items1, ledgers1) = (pass.items, pass.ledgers);

    let mut tail = std::fs::OpenOptions::new()
        .append(true)
        .open(&pm)
        .expect("pm");
    std::io::Write::write_all(
        &mut tail,
        format!(" | pct: 3\n{}\n", lines(&f, "lines2")).as_bytes(),
    )
    .expect("append");
    let own = |c: &str| c == "zyx";
    let mut none = |_: &str| None;
    let mut pass = Pass {
        items: items1,
        ledger: &mut none,
        il_writable: &own,
        shadow: &shadow,
        dry: false,
        now: NOW + 3.0 * 3600.0,
        ledgers: ledgers1,
    };
    let r2 = run(&mut pass, &inbox, None).expect("run 2");
    assert_eq!(outcomes(&r2), *f.get("run2").expect("run2"));
    assert_eq!(read(&shadow.pulse_state()), f.s("state2"));

    let writes: Vec<Json> = read(&shadow.dashboard_writes())
        .lines()
        .map(|l| Json::parse(l).expect("write"))
        .collect();
    assert_eq!(Json::Arr(writes), *f.get("writes").expect("writes"));
    let ops: Vec<Json> = read(&shadow.dir().join("pulse-il-ops.jsonl"))
        .lines()
        .map(|l| {
            let mut op = Json::parse(l).expect("op");
            let code = op.remove("ledger").expect("ledger");
            Json::Obj(vec![
                ("ledger".into(), code),
                ("ops".into(), Json::Arr(vec![op])),
            ])
        })
        .collect();
    assert_eq!(Json::Arr(ops), *f.get("il_ops").expect("il_ops"));
    assert_eq!(read(&shadow.pulse_rejects()), f.s("rejects"));
    assert_eq!(read(&shadow.pulse_orphans()), f.s("orphans"));

    let state = read(&shadow.pulse_state());
    let items2 = pass.items;
    let mut pass = Pass {
        items: items2,
        ledger: &mut none,
        il_writable: &all,
        shadow: &shadow,
        dry: true,
        now: NOW + 4.0 * 3600.0,
        ledgers: Vec::new(),
    };
    let r3 = run(&mut pass, &inbox, Some(("Task: T94 | pct: 99", "tm-e"))).expect("dry");
    assert_eq!(outcomes(&r3), *f.get("dry_text").expect("dry_text"));
    assert_eq!(
        read(&shadow.pulse_state()),
        state,
        "a dry run saves nothing"
    );
    let names: Vec<String> = std::fs::read_dir(tmp.path())
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "inbox")
        .collect();
    assert_eq!(
        names,
        vec!["shadow".to_owned()],
        "writes only under shadow/"
    );
}

#[test]
fn pulse_run_corrupt_state_fails_closed() {
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    std::fs::write(shadow.pulse_state(), "{\"offset\": ").expect("state");
    assert!(
        load_state(&shadow).is_err(),
        "the script restarted at offset 0"
    );
    std::fs::write(shadow.pulse_state(), "{\"offset\": \"x\"}").expect("state");
    assert!(load_state(&shadow).is_err(), "a non-number offset");
    let mut none = |_: &str| None;
    let all = |_: &str| true;
    let mut pass = Pass {
        items: Vec::new(),
        ledger: &mut none,
        il_writable: &all,
        shadow: &shadow,
        dry: false,
        now: NOW,
        ledgers: Vec::new(),
    };
    assert!(run(&mut pass, tmp.path(), None).is_err());
    assert_eq!(
        read(&shadow.pulse_state()),
        "{\"offset\": \"x\"}",
        "left for a person"
    );
}

#[test]
fn pulse_run_write_failure_holds_the_cursor() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let pm = tmp.path().join("pm-messages.jsonl");
    std::fs::write(&pm, format!("{}\n", lines(&f, "lines1"))).expect("pm");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    // A directory where the dashboard log goes: the first applied write fails.
    std::fs::create_dir_all(shadow.dashboard_writes()).expect("blocker");
    let ledgers = f.get("ledgers").expect("ledgers").clone();
    let mut look = |code: &str| ledgers.get(code).cloned().map(Ok);
    let all = |_: &str| true;
    let mut pass = Pass {
        items: items(&f),
        ledger: &mut look,
        il_writable: &all,
        shadow: &shadow,
        dry: false,
        now: NOW,
        ledgers: Vec::new(),
    };
    let r = run(&mut pass, tmp.path(), None).expect("run");
    assert_eq!(r.len(), 1, "the pass stops at the failed line");
    assert_eq!(r[0].status, "error");
    assert_eq!(
        read(&shadow.pulse_state()),
        "{\"offset\": 0, \"seen\": {}}",
        "the cursor and the seen-set did not move past the failure"
    );
}
