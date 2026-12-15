//! Parity of the W3d2 tasks part 2 ports with the frozen scripts (#12293).
//!
//! Every expected value was printed by Python 3 running the Architect's
//! scripts on synthetic inputs: `tests/fixtures/tasks_w3d2/gen_*.py` (see
//! the README there). Rig values the scripts hard-code are replaced with
//! synthetic ones in both the generator and these tests.

mod golden_source;

use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::work_driver::{
    DriverPorts, DriverRig, Gates, Multi, il_unblocked, skipped_by_name, step, unblocked_work,
};

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_w3d2")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

/// A serde value as the crate's ordered JSON (key order of the fixture file
/// is sorted; the parity inputs do not depend on it).
fn to_json(v: &Value) -> Json {
    Json::parse(&v.to_string()).expect("json")
}

fn rig() -> DriverRig {
    DriverRig {
        skip_globs: vec!["tm-skip-*".into(), "tm-arch?".into(), "tm-[xy]z".into()],
        owner_who: vec!["owner".into(), "lead".into()],
    }
}

#[test]
fn unblocked_work_matches_python() {
    let f = fixture("driver.json");
    for c in f["unblocked"].as_array().expect("cases") {
        let (n, why) = unblocked_work(&to_json(&c["state"]), &rig());
        assert_eq!(json!([n, why]), c["expected"], "{}", c["state"]);
    }
    for c in f["globs"].as_array().expect("globs") {
        let name = c["name"].as_str().expect("name");
        assert_eq!(
            json!(skipped_by_name(name, &rig())),
            c["expected"],
            "{name}"
        );
    }
    assert_eq!(
        il_unblocked(Some(&Json::Arr(vec![])), &rig()),
        (0, "IL missing or unreadable".to_owned()),
        "a non-object ledger fails closed"
    );
    assert_eq!(il_unblocked(None, &rig()).0, 0);
}

struct Ports<'a> {
    case: &'a Value,
    sends: Vec<Value>,
}

impl DriverPorts for Ports<'_> {
    fn il_unblocked(&mut self, s: &str) -> (usize, String) {
        match self.case["il"].get(s) {
            Some(v) => (
                usize::try_from(v[0].as_u64().expect("n")).expect("n"),
                v[1].as_str().expect("why").to_owned(),
            ),
            None => (0, "IL missing or unreadable".to_owned()),
        }
    }
    fn il_stamp(&mut self, s: &str) -> Option<f64> {
        self.case["stamps"].get(s).and_then(Value::as_f64)
    }
    fn idle_now(&mut self, s: &str) -> bool {
        self.case["idle"]
            .get(s)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }
    fn send(&mut self, s: &str, text: &str) -> (bool, String) {
        self.sends.push(json!([s, text]));
        match self.case["send"].get(s) {
            Some(v) => (
                v[0].as_bool().expect("ok"),
                v[1].as_str().expect("msg").to_owned(),
            ),
            None => (true, "sent".to_owned()),
        }
    }
}

fn gates(c: &Value) -> Gates {
    Gates {
        band: c["band"].as_str().map(str::to_owned),
        projection: c["projection"].as_f64(),
        multi: c.get("multi").filter(|m| !m.is_null()).map(|m| Multi {
            pct: m["pct"].as_f64(),
            left: m["left"].as_f64().expect("left"),
        }),
        quiet: c
            .get("quiet")
            .and_then(Value::as_array)
            .map(|q| {
                q.iter()
                    .map(|x| x.as_str().expect("q").to_owned())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn panes(c: &Value) -> Vec<(String, Option<f64>)> {
    c["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .map(|p| (p[0].as_str().expect("s").to_owned(), p[1].as_f64()))
        .collect()
}

fn read(p: &Path) -> Value {
    std::fs::read_to_string(p).map_or(Value::Null, Value::String)
}

#[test]
fn work_driver_matches_python() {
    let f = fixture("driver.json");
    let mut ran = 0;
    for c in f["step"].as_array().expect("steps") {
        let (case, want) = (&c["case"], &c["expected"]);
        let name = case["name"].as_str().expect("name");
        if matches!(name, "corrupt_state" | "list_state") {
            continue; // fail closed here: `work_driver_corrupt_state_fails_closed`
        }
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        if let Some(s) = case["state_in"].as_str() {
            std::fs::create_dir_all(shadow.dir()).expect("mkdir");
            std::fs::write(shadow.work_driver_state(), s).expect("state");
        }
        let mut ports = Ports {
            case,
            sends: Vec::new(),
        };
        let dry = case["dry_run"].as_bool().unwrap_or(false);
        let now = case["now"].as_f64().expect("now");
        let out = step(
            &shadow,
            now,
            &panes(case),
            &gates(case),
            &mut ports,
            dry,
            &rig(),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let alerts: Vec<Value> = out
            .alerts
            .iter()
            .map(|a| json!({"kind": a.kind, "fp": a.fingerprint, "detail": a.detail, "session": a.session}))
            .collect();
        assert_eq!(Value::Array(alerts), want["alerts"], "{name} alerts");
        assert_eq!(Value::Array(ports.sends), want["sends"], "{name} sends");
        assert_eq!(json!(out.printed), want["printed"], "{name} printed");
        assert_eq!(read(&shadow.work_driver_log()), want["log"], "{name} log");
        if dry {
            assert_eq!(
                read(&shadow.work_driver_state()),
                case["state_in"],
                "{name}: a dry run writes nothing"
            );
        } else {
            assert_eq!(
                read(&shadow.work_driver_state()),
                want["state"],
                "{name} state"
            );
        }
        ran += 1;
    }
    // #12294 C4b: three cap cases at freeze 052219389e.
    assert_eq!(ran, 28, "every non-error case ran");
}

/// Why: `driver.json` is parity evidence only against the frozen script it came from (#12294 C4b).
/// What: its `source` names the freeze and `work_driver.py`.
/// Test: `work_driver_golden_records_its_source`.
#[test]
fn work_driver_golden_records_its_source() {
    let f = fixture("driver.json");
    assert_eq!(golden_source::source_problems(&f), Vec::<String>::new());
    assert!(f["source"]["scripts"].get("work_driver.py").is_some());
}

/// Why: a state file written before Architect `068c6d5478` carries `maxed_alerted`; it must still load (#12294).
/// What: a capped pane whose record holds a number or a non-number there logs the info `cap` row
/// once, raises no alert, and keeps the field as it was.
/// Test: `work_driver_old_maxed_alerted_is_ignored`.
#[test]
fn work_driver_old_maxed_alerted_is_ignored() {
    let now = 1_795_176_000.0;
    let case = json!({"il": {"tm-a": [1, "1 unblocked"]}, "idle": {}, "send": {}, "stamps": {}});
    let g = Gates {
        band: Some("open".into()),
        projection: Some(10.0),
        ..Gates::default()
    };
    for old in ["\"x\"", "1795175990.0", "[1]"] {
        let text = format!(
            r#"{{"tm-a": {{"sent": [{}, {}, {}], "maxed_alerted": {old}}}}}"#,
            now - 10.0,
            now - 20.0,
            now - 30.0
        );
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        std::fs::create_dir_all(shadow.dir()).expect("mkdir");
        std::fs::write(shadow.work_driver_state(), &text).expect("state");
        let mut ports = Ports {
            case: &case,
            sends: Vec::new(),
        };
        let panes = [("tm-a".to_owned(), Some(now - 1000.0))];
        for round in 0..2 {
            let out = step(&shadow, now, &panes, &g, &mut ports, false, &rig())
                .unwrap_or_else(|e| panic!("{old}: an old maxed_alerted is tolerated: {e}"));
            assert!(out.alerts.is_empty(), "{old}: no alert");
            let want = usize::from(round == 0);
            assert_eq!(out.log.len(), want, "{old} round {round}: {:?}", out.log);
        }
        assert!(ports.sends.is_empty(), "{old}: nothing sent at the cap");
        let log = std::fs::read_to_string(shadow.work_driver_log()).expect("log");
        let row: Value = serde_json::from_str(log.trim_end()).expect("one row");
        assert_eq!(row["level"], "info", "{log}");
        assert_eq!(row["reason"], "cap 3/24h", "{log}");
        let state: Value = serde_json::from_str(
            &std::fs::read_to_string(shadow.work_driver_state()).expect("state"),
        )
        .expect("state json");
        let kept: Value = serde_json::from_str(old).expect("old");
        assert_eq!(
            state["tm-a"]["maxed_alerted"], kept,
            "{old}: carried unread"
        );
    }
}

#[test]
fn work_driver_corrupt_state_fails_closed() {
    // #12293 departure: the script read a corrupt state as {} (forgetting the
    // cap) and raised on a list; the port refuses both before any send.
    let f = fixture("driver.json");
    let corrupt = f["step"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|c| c["case"]["name"] == "corrupt_state")
        .expect("case");
    assert_eq!(
        corrupt["expected"]["sends"].as_array().map(Vec::len),
        Some(1),
        "the script sent a cue on a corrupt state"
    );
    for text in ["{not json", "[1, 2]", "{\"tm-a\": {\"sent\": [\"x\"]}}"] {
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        std::fs::create_dir_all(shadow.dir()).expect("mkdir");
        std::fs::write(shadow.work_driver_state(), text).expect("state");
        let mut ports = Ports {
            case: &corrupt["case"],
            sends: Vec::new(),
        };
        let r = step(
            &shadow,
            1_795_176_000.0,
            &[("tm-a".to_owned(), Some(1_795_175_300.0))],
            &gates(&corrupt["case"]),
            &mut ports,
            false,
            &rig(),
        );
        assert!(r.is_err(), "{text}: fails closed");
        assert!(ports.sends.is_empty(), "{text}: nothing sent");
        assert_eq!(
            read(&shadow.work_driver_state()),
            json!(text),
            "state untouched"
        );
        assert!(!shadow.work_driver_log().exists(), "no log line");
    }
}

#[test]
fn work_driver_write_failure_is_an_error() {
    // The script swallowed a failed write (the cap history was lost); the
    // port reports it.
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.work_driver_log()).expect("a directory where the log goes");
    let case = json!({"il": {"tm-a": [1, "1 unblocked"]}, "idle": {}, "send": {}, "stamps": {}});
    let mut ports = Ports {
        case: &case,
        sends: Vec::new(),
    };
    let g = Gates {
        band: Some("open".into()),
        projection: Some(10.0),
        ..Gates::default()
    };
    let r = step(
        &shadow,
        1_795_176_000.0,
        &[("tm-a".to_owned(), Some(1_795_175_000.0))],
        &g,
        &mut ports,
        false,
        &rig(),
    );
    assert!(r.is_err(), "a failed log append is an error");
    // #12293: the send is counted in the saved state before the log error
    // surfaces, so the 24 h cap still binds.
    assert_eq!(ports.sends.len(), 1, "the cue was sent");
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(shadow.work_driver_state()).expect("state saved"),
    )
    .expect("state json");
    assert_eq!(
        state["tm-a"]["sent"].as_array().map(Vec::len),
        Some(1),
        "the send is saved: {state}"
    );
}

#[test]
fn work_driver_corrupt_later_pane_fails_before_any_send() {
    // #12293: a corrupt record for a later pane must not surface after an
    // earlier pane was cued, or that cue is never saved and the cap is lost.
    // #12294 C4b: a malformed `maxed_alerted` is no longer a failure (`work_driver_old_maxed_alerted_is_ignored`).
    let now = 1_795_176_000.0;
    let states = [
        r#"{"tm-b": {"sent": "x"}}"#.to_owned(),
        r#"{"tm-b": {"sent": ["x"]}}"#.to_owned(),
    ];
    let case = json!({
        "il": {"tm-a": [1, "1 unblocked"], "tm-b": [1, "1 unblocked"]},
        "idle": {}, "send": {}, "stamps": {}
    });
    let g = Gates {
        band: Some("open".into()),
        projection: Some(10.0),
        ..Gates::default()
    };
    let panes = [
        ("tm-a".to_owned(), Some(now - 1000.0)),
        ("tm-b".to_owned(), Some(now - 1000.0)),
    ];
    for text in &states {
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        std::fs::create_dir_all(shadow.dir()).expect("mkdir");
        std::fs::write(shadow.work_driver_state(), text).expect("state");
        let mut ports = Ports {
            case: &case,
            sends: Vec::new(),
        };
        let r = step(&shadow, now, &panes, &g, &mut ports, false, &rig());
        assert!(r.is_err(), "{text}: fails closed");
        assert!(
            ports.sends.is_empty(),
            "{text}: no pane cued: {:?}",
            ports.sends
        );
        assert_eq!(
            read(&shadow.work_driver_state()),
            json!(text),
            "{text}: state untouched"
        );
    }
}

mod goals {
    use super::*;
    use std::collections::BTreeSet;
    use trusty_architect::tasks::track::goal_reconcile::{
        Doc, il_tasks, improvement_status, line, plan_notes, reconcile, record_notes,
        sync_due_marker,
    };

    fn docs(v: &Value) -> Vec<Doc> {
        v.as_array()
            .expect("docs")
            .iter()
            .map(|d| Doc {
                id: d["id"].as_str().expect("id").to_owned(),
                data: to_json(&d["data"]),
            })
            .collect()
    }

    fn recs(f: &Value) -> Vec<Json> {
        let il = il_tasks(&to_json(&f["il_state"])).expect("il");
        let live: BTreeSet<String> = f["live"]
            .as_array()
            .expect("live")
            .iter()
            .map(|s| s.as_str().expect("s").to_owned())
            .collect();
        reconcile(
            &docs(&f["goals"]),
            &docs(&f["items"]),
            &il,
            &live,
            f["now"].as_f64().expect("now"),
        )
    }

    #[test]
    fn goal_reconcile_matches_python() {
        let f = fixture("goals.json");
        let il = il_tasks(&to_json(&f["il_state"])).expect("il");
        let got: Vec<Value> = il.iter().map(|(g, t)| json!([g, t.s("id")])).collect();
        assert_eq!(Value::Array(got), f["il"], "il_tasks");
        let lines: Vec<String> = recs(&f).iter().map(line).collect();
        assert_eq!(json!(lines), f["lines"]);
        let bad = Json::parse(r#"{"tasks": [{"status": "open", "maps": 7}], "goals": []}"#)
            .expect("json");
        assert!(il_tasks(&bad).is_err(), "a non-string maps is an error");
    }

    #[test]
    fn improvement_status_matches_python() {
        let f = fixture("goals.json");
        let now = f["now"].as_f64().expect("now");
        for c in f["improvements"].as_array().expect("cases") {
            let name = c["name"].as_str().expect("name");
            let tmp = tempfile::tempdir().expect("tmp");
            let imp = tmp.path().join("imp");
            std::fs::create_dir_all(imp.join("runs")).expect("mkdir");
            for r in c["runs"].as_array().expect("runs") {
                std::fs::write(imp.join("runs").join(r.as_str().expect("r")), "").expect("w");
            }
            if let Some(l) = c["ledger"].as_str() {
                std::fs::write(imp.join("ledger.jsonl"), l).expect("w");
            }
            let st = improvement_status(&imp, now).expect("status");
            let want = &c["expected"];
            assert_eq!(
                serde_json::from_str::<Value>(&st.dump()).expect("json"),
                want["status"],
                "{name}"
            );
            let shadow = ShadowRoot::new(&tmp.path().join("cache"));
            assert_eq!(
                json!(sync_due_marker(&shadow, &st, now).expect("marker")),
                want["wrote"],
                "{name}"
            );
            assert_eq!(read(&shadow.consolidation_due()), want["marker"], "{name}");
            assert_eq!(
                std::fs::read_dir(tmp.path()).expect("rd").count(),
                if want["wrote"] == json!(true) { 2 } else { 1 },
                "{name}: only the shadow dir is added"
            );
        }
    }

    #[test]
    fn improvement_status_fails_on_an_unreadable_ledger() {
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::write(tmp.path().join("ledger.jsonl"), b"{\"ts\": \"\xff\"}\n").expect("w");
        assert!(improvement_status(tmp.path(), 0.0).is_err(), "bad UTF-8");
        std::fs::remove_file(tmp.path().join("ledger.jsonl")).expect("rm");
        std::fs::create_dir(tmp.path().join("ledger.jsonl")).expect("a dir");
        assert!(improvement_status(tmp.path(), 0.0).is_err(), "unreadable");
    }

    #[test]
    fn goal_notes_write_only_the_shadow_log() {
        let f = fixture("goals.json");
        let now = f["now"].as_f64().expect("now");
        let recs = recs(&f);
        for c in f["notes"].as_array().expect("notes") {
            let mut notes = Json::Obj(Vec::new());
            for k in c["order"].as_array().expect("order") {
                let k = k.as_str().expect("k");
                notes.set(k, to_json(&c["notes"][k]));
            }
            let tmp = tempfile::tempdir().expect("tmp");
            let shadow = ShadowRoot::new(tmp.path());
            match plan_notes(&notes, &recs, now) {
                Ok(plan) => {
                    let ids = record_notes(&shadow, &plan).expect("record");
                    assert_eq!(json!(ids), c["ids"]);
                    let want: Vec<String> = c["written"]
                        .as_array()
                        .expect("w")
                        .iter()
                        .map(|w| {
                            format!(
                                "{{\"coll\":\"goals\",\"id\":\"{}\",\"data\":{}}}\n",
                                w[2].as_str().expect("id"),
                                Json::parse(w[4].as_str().expect("j")).expect("j").dump()
                            )
                        })
                        .collect();
                    assert_eq!(read(&shadow.dashboard_writes()), json!(want.concat()));
                }
                Err(e) => {
                    // #12293: the script wrote the goals before the bad one;
                    // the port writes none.
                    assert_eq!(json!(e), c["error"]);
                    assert!(!shadow.dir().exists(), "nothing written");
                }
            }
        }
    }
}

/// A fixture as the crate's ordered JSON (key order as Python wrote it).
fn fixture_json(name: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_w3d2")
        .join(name);
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

mod steering {
    use super::*;
    use trusty_architect::tasks::track::steer::{
        Item, Write, find_task, plan_answers, plan_append, plan_sweep, record_writes, write_line,
    };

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

    fn plan_json(w: Option<&Write>) -> Json {
        match w {
            None => Json::Null,
            Some(w) => Json::Obj(vec![
                ("id".into(), w.id.as_str().into()),
                ("version".into(), Json::Int(w.if_version)),
                ("patch".into(), w.patch.clone()),
            ]),
        }
    }

    #[test]
    fn steer_matches_python() {
        let f = fixture_json("steer.json");
        let (its, now) = (items(&f), f.s("now").to_owned());
        for (r, want) in f.get("find").expect("find").entries() {
            let got = find_task(&its, r).map_or(Json::Null, |i| i.id.as_str().into());
            assert_eq!(&got, want, "find {r}");
        }
        for c in f.arr("appends") {
            let a = c.arr("args");
            let got = plan_append(
                &its,
                a[0].as_str().expect("r"),
                a[1].as_str().expect("t"),
                a[2].as_str().expect("b"),
                &now,
            );
            assert_eq!(
                &plan_json(got.as_ref()),
                c.get("expected").expect("e"),
                "{a:?}"
            );
        }
        let answers: Vec<Json> = plan_answers(&its, "Owner")
            .into_iter()
            .map(|(i, v, r, t)| Json::Arr(vec![i.into(), Json::Int(v), r.into(), t.into()]))
            .collect();
        assert_eq!(&Json::Arr(answers), f.get("answers").expect("answers"));
        for (key, dry) in [("sweep", false), ("dry", true)] {
            let want = f.get(key).expect("sweep");
            let sw = plan_sweep(&its, "Owner", &now, dry);
            let writes: Vec<Json> = sw
                .writes
                .iter()
                .map(|w| {
                    Json::Obj(vec![
                        ("id".into(), w.id.as_str().into()),
                        ("if_version".into(), Json::Int(w.if_version)),
                        ("patch".into(), w.patch.clone()),
                    ])
                })
                .collect();
            assert_eq!(&Json::Arr(writes), want.get("writes").expect("w"), "{key}");
            assert_eq!(
                Json::Arr(sw.printed.iter().map(|p| p.as_str().into()).collect()),
                *want.get("printed").expect("p"),
                "{key}"
            );
            assert_eq!(Some(sw.logged as i64), want.i("n"), "{key}");
        }
    }

    #[test]
    fn steer_writes_only_the_shadow_log() {
        let f = fixture_json("steer.json");
        let its = items(&f);
        let sw = plan_sweep(&its, "Owner", f.s("now"), false);
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        record_writes(&shadow, &sw.writes).expect("record");
        let text = std::fs::read_to_string(shadow.dashboard_writes()).expect("log");
        assert_eq!(text.lines().count(), 6);
        assert_eq!(
            text.lines().next(),
            Some(write_line(&sw.writes[0]).as_str())
        );
        assert!(text.is_ascii(), "ensure_ascii");
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .expect("rd")
            .flatten()
            .collect();
        assert_eq!(names.len(), 1, "only shadow/");
        std::fs::remove_file(shadow.dashboard_writes()).expect("rm");
        std::fs::create_dir(shadow.dashboard_writes()).expect("dir in the way");
        assert!(
            record_writes(&shadow, &sw.writes).is_err(),
            "a failed append is an error"
        );
    }

    /// #12471: `task_steer.py` keeps 1300 characters (`TEXT_MAX`), not 300.
    #[test]
    fn steer_entry_keeps_1300_characters() {
        use trusty_architect::tasks::track::steer::entry;
        let now = "2026-11-20T12:00:00Z";
        let long = "é".repeat(1400);
        let e = entry(&long, "relay", now);
        assert_eq!(e.s("text").chars().count(), 1300, "cut at 1300");
        let short = "a".repeat(400);
        assert_eq!(entry(&short, "relay", now).s("text"), short, "400 is kept");
    }

    /// #12471: an empty plan leaves no trial log, as the script logs nothing.
    #[test]
    fn steer_records_no_log_for_no_writes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        record_writes(&shadow, &[]).expect("record");
        assert!(!shadow.dashboard_writes().exists(), "no empty log");
    }
}

mod reconciling {
    use super::*;
    use std::process::Command;
    use trusty_architect::FakeClock;
    use trusty_architect::tasks::track::reconcile::{
        actual, by_model_json, k, models_label, open_ro, plan_push, push, reconcile, rollup,
        rollup_line, unattributed,
    };

    /// Builds the fixture's `tasks.db`; needs the host `sqlite3` and fails
    /// loudly without it.
    fn db(dir: &Path, sql: &str) -> std::path::PathBuf {
        let p = dir.join("tasks.db");
        let out = Command::new("sqlite3")
            .arg(&p)
            .arg(sql)
            .output()
            .expect("the host sqlite3 is required for this test");
        assert!(
            out.status.success(),
            "sqlite3: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        p
    }

    fn tasks(f: &Json) -> Vec<Json> {
        f.get("state").expect("state").arr("tasks").to_vec()
    }

    #[test]
    fn reconcile_matches_python() {
        let f = fixture_json("reconcile.json");
        let tmp = tempfile::tempdir().expect("tmp");
        let p = db(tmp.path(), f.s("sql"));
        assert!(open_ro(&p).expect("open"), "usage columns");
        assert!(!open_ro(&tmp.path().join("absent.db")).expect("absent"));
        let mut all = tasks(&f);
        all.push(Json::parse(r#"{"id": "zyx-T99"}"#).expect("j"));
        let shows: Vec<Json> = all
            .iter()
            .map(|t| reconcile(&p, t).expect("show"))
            .collect();
        assert_eq!(&Json::Arr(shows.clone()), f.get("show").expect("show"));
        assert_eq!(shows[0].dump_pretty(), f.s("show_text"));
        assert_eq!(
            by_model_json(&unattributed(&p).expect("u")).dump_pretty(),
            f.s("unattributed")
        );
        let ts = tasks(&f);
        let rows = rollup(&p, &ts).expect("rollup");
        assert_eq!(&Json::Arr(rows.clone()), f.get("rollup").expect("rollup"));
        let text: Vec<String> = rows.iter().map(rollup_line).collect();
        assert_eq!(text.join("\n"), f.s("rollup_text"));
        for t in &ts {
            let label = models_label(&actual(&p, t.s("id")).expect("a").by_model);
            assert_eq!(
                label,
                f.get("labels").expect("l").s(t.s("id")),
                "{}",
                t.s("id")
            );
        }
        for (n, want) in f.get("ks").expect("ks").entries() {
            assert_eq!(k(n.parse().expect("n")), want.as_str().expect("s"), "{n}");
        }
        let now = f.get("now").and_then(|n| match n {
            Json::Float(x) => Some(*x),
            _ => None,
        });
        let now = now.expect("now");
        let live: Vec<Json> = ts
            .iter()
            .filter(|t| matches!(t.s("status"), "open" | "running"))
            .cloned()
            .collect();
        let last = Json::parse(&format!(
            "{{\"zyx-T02\": {}, \"zyx-T01\": {}}}",
            now - 100.0,
            now - 400.0
        ))
        .expect("last");
        let plan: Vec<Json> = plan_push(&p, &live, &last, now)
            .expect("plan")
            .into_iter()
            .map(|(t, i, o, m)| {
                Json::Arr(vec![
                    t.into(),
                    Json::Obj(vec![
                        ("act_in".into(), Json::Int(i)),
                        ("act_out".into(), Json::Int(o)),
                        ("act_models".into(), m.into()),
                    ]),
                ])
            })
            .collect();
        assert_eq!(&Json::Arr(plan), f.get("plan").expect("plan"));
        let bad = Json::parse(r#"[{"id": "zyx-T02", "est_in": "3000"}]"#).expect("j");
        assert!(
            rollup(&p, bad.as_arr().expect("a")).is_err(),
            "a string estimate raises"
        );
    }

    fn seed(shadow: &ShadowRoot, f: &Json, push_state: &str) {
        let il = shadow.progress_il();
        std::fs::create_dir_all(&il).expect("mkdir");
        std::fs::write(
            il.join("state.json"),
            f.get("state").expect("s").dump_spaced(),
        )
        .expect("state");
        std::fs::write(shadow.reconcile_push_state(), push_state).expect("push state");
    }

    #[test]
    fn reconcile_push_writes_only_the_shadow() {
        let f = fixture_json("reconcile.json");
        let now = 1_795_176_000.0;
        let tmp = tempfile::tempdir().expect("tmp");
        let p = db(&tmp.path().join("db").tap_mkdir(), f.s("sql"));
        let shadow = ShadowRoot::new(&tmp.path().join("cache"));
        seed(&shadow, &f, &format!("{{\"zyx-T02\": {:?}}}", now - 100.0));
        let pushed = push(&shadow, &p, false, &FakeClock::new(now)).expect("push");
        let got: Vec<Json> = pushed.iter().map(|(t, ..)| t.as_str().into()).collect();
        let want: Vec<Json> = f
            .arr("push")
            .iter()
            .map(|p| p.as_arr().expect("p")[0].clone())
            .collect();
        assert_eq!(got, want);
        assert_eq!(
            std::fs::read_to_string(shadow.reconcile_push_state()).expect("state"),
            f.s("push_state")
        );
        let st = Json::parse(
            &std::fs::read_to_string(shadow.progress_il().join("state.json")).expect("ledger"),
        )
        .expect("ledger json");
        for t in st.arr("tasks") {
            let want = f.get("after").expect("after").get(t.s("id")).expect("task");
            for key in ["act_in", "act_out", "act_models"] {
                assert_eq!(
                    t.get(key).unwrap_or(&Json::Null),
                    want.get(key).expect("k"),
                    "{} {key}",
                    t.s("id")
                );
            }
        }
        let again = push(&shadow, &p, false, &FakeClock::new(now + 1000.0)).expect("again");
        let ids: Vec<&str> = again.iter().map(|(t, ..)| t.as_str()).collect();
        assert_eq!(
            ids,
            vec!["zyx-T02"],
            "{}",
            f.get("push_again").expect("a").dump()
        );
        let top: Vec<String> = std::fs::read_dir(tmp.path().join("cache"))
            .expect("rd")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(top, vec!["shadow".to_owned()], "nothing outside shadow/");
    }

    #[test]
    fn reconcile_push_state_corrupt_fails_closed() {
        let f = fixture_json("reconcile.json");
        let tmp = tempfile::tempdir().expect("tmp");
        let p = db(&tmp.path().join("db").tap_mkdir(), f.s("sql"));
        let shadow = ShadowRoot::new(&tmp.path().join("cache"));
        seed(&shadow, &f, "{corrupt");
        let before = std::fs::read_to_string(shadow.progress_il().join("state.json")).expect("s");
        assert!(push(&shadow, &p, false, &FakeClock::new(1_795_176_000.0)).is_err());
        assert_eq!(
            std::fs::read_to_string(shadow.progress_il().join("state.json")).expect("s"),
            before,
            "no ledger write"
        );
    }

    trait TapMkdir {
        fn tap_mkdir(self) -> Self;
    }
    impl TapMkdir for std::path::PathBuf {
        fn tap_mkdir(self) -> Self {
            std::fs::create_dir_all(&self).expect("mkdir");
            self
        }
    }
}
