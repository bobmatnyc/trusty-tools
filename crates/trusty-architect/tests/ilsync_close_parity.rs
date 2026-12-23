//! #12294 C4b: the `il_dashboard_sync.close_task` golden replays against the port.
//!
//! Why: `ilsync::close::close_task` shipped without a parity golden; a close
//! that answers differently from the script leaves a dashboard item open with
//! the wrong line, or none.
//! What: `fixtures/ilsync_close/gen.py` ran the frozen `close_task` (freeze
//! `8f07e79e0f`, #12294) with `datetime.now` pinned and a scripted dashboard-db. Each
//! case here replays the same answers through a [`DashDb`] fake at the same
//! time, and must match every call (its arguments and timeout) and the
//! returned `[(ok, line)]`. A recorded `TimeoutExpired` is replayed with the
//! text the script printed.
//! Test: `ilsync_close_golden_records_its_source`,
//! `ilsync_close_golden_replays_against_the_port`.

mod golden_source;

use std::cell::RefCell;
use std::path::Path;
use std::time::{Duration, Instant};

use golden_source::source_problems;
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::il::Json;
use trusty_architect::ilcron::Crash;
use trusty_architect::ilsync::acquire;
use trusty_architect::ilsync::close::{Bound, Dash, DashDb, close_task};
use trusty_architect::ilsync::run::Proc;

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ilsync_close/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// The case's recorded answers, handed out in order; every call is logged.
struct Scripted {
    answers: RefCell<Vec<Value>>,
    calls: RefCell<Vec<Value>>,
}

impl DashDb for Scripted {
    fn run(&self, args: &[String], timeout: Option<Duration>) -> Result<Proc, Crash> {
        self.calls.borrow_mut().push(json!({
            "args": args,
            "timeout": timeout.map(|t| t.as_secs()),
        }));
        let mut answers = self.answers.borrow_mut();
        assert!(
            !answers.is_empty(),
            "a call the script did not make: {args:?}"
        );
        let a = answers.remove(0);
        if a["timeout"].as_bool() == Some(true) {
            return Err(Crash::new(
                "TimeoutExpired",
                a["text"].as_str().expect("text"),
            ));
        }
        Ok(Proc {
            code: i32::try_from(a["code"].as_i64().expect("code")).expect("i32"),
            stdout: a["stdout"].as_str().expect("stdout").to_owned(),
            stderr: a["stderr"].as_str().expect("stderr").to_owned(),
        })
    }
}

/// Why: a golden is parity evidence only against the frozen script it came from.
/// What: `source` names the freeze and `il_dashboard_sync.py`.
/// Test: `ilsync_close_golden_records_its_source`.
#[test]
fn ilsync_close_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert!(g["source"]["scripts"].get("il_dashboard_sync.py").is_some());
}

/// Why: the port closes a dashboard item as the script does, or the next sync run disagrees with it.
/// What: replays each recorded case; see the module doc.
/// Test: `ilsync_close_golden_replays_against_the_port`.
#[test]
fn ilsync_close_golden_replays_against_the_port() {
    let g = golden();
    let clock = FakeClock::new(g["now_unix"].as_f64().expect("now_unix"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let tmpdir = tmp.path().to_string_lossy().into_owned();
    let root = tmp.path().join("oq");
    std::fs::create_dir(&root).expect("mkdir");
    let root = root.to_string_lossy().into_owned();
    let env = move |k: &str| (k == "TMPDIR").then(|| tmpdir.clone());
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let db = Scripted {
            answers: RefCell::new(case["answers"].as_array().expect("answers").clone()),
            calls: RefCell::new(Vec::new()),
        };
        let d = Dash {
            db: &db,
            env: &env,
            clock: &clock,
            checkout: None,
        };
        let t = Json::parse(&case["t"].to_string()).expect("t");
        let wait = Duration::from_secs(case["wait_s"].as_u64().expect("wait_s"));
        let call = case["timeout"].as_u64().map(Duration::from_secs);
        let bound = match (case["deadline"].as_str().expect("deadline"), call) {
            ("none", _) => None,
            ("far", Some(c)) => Some(Bound {
                call: c,
                deadline: Instant::now() + Duration::from_secs(1000),
            }),
            ("passed", Some(c)) => Some(Bound {
                call: c,
                deadline: Instant::now(),
            }),
            other => panic!("{name}: unknown bound {other:?}"),
        };
        let held = if case["hold_lock"].as_bool() == Some(true) {
            Some(
                acquire(&root, Duration::ZERO, &env)
                    .expect("lock")
                    .expect("held"),
            )
        } else {
            None
        };
        let got: Vec<Value> = close_task(&d, &root, &t, wait, bound)
            .into_iter()
            .map(|(ok, line)| json!([ok, line]))
            .collect();
        drop(held);
        if Value::Array(got.clone()) != case["result"] {
            problems.push(format!(
                "{name}: result\n  want {}\n  got  {}",
                case["result"],
                Value::Array(got)
            ));
        }
        let calls = Value::Array(db.calls.into_inner());
        if calls != case["calls"] {
            problems.push(format!(
                "{name}: calls\n  want {}\n  got  {calls}",
                case["calls"]
            ));
        }
        let left = db.answers.into_inner();
        if !left.is_empty() {
            problems.push(format!("{name}: {} answers unused", left.len()));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
