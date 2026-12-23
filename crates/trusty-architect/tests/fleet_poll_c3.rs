//! #12294 C3: `fleet-poll.py`'s `tailscale_alerts` and `account_change_alerts`
//! (freeze 2b2096bf06) against goldens recorded from the freeze by
//! `tests/fixtures/fleet_poll_c3/gen.py`, with scripted commands.

use std::path::Path;

use serde_json::{Map, Value, json};
use trusty_architect::poller::account_change::account_change_alerts;
use trusty_architect::poller::tailscale::tailscale_alerts;

mod golden_source;

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fleet_poll_c3/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn fleet_poll_c3_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

#[test]
fn tailscale_matches_the_freeze_goldens() {
    let g = golden();
    let now = g["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    let cases = g["tailscale"].as_array().unwrap();
    assert!(cases.len() >= 18, "every recorded case");
    for case in cases {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let off = root.join("tailscale-repair.off");
        if case["off"] == json!(true) {
            std::fs::write(&off, "").unwrap();
        }
        let mut seq: Vec<Value> = case["seq"].as_array().unwrap().clone();
        seq.reverse();
        let mut calls = Vec::new();
        let mut run = |argv: &[String], timeout: u64| -> Result<String, String> {
            calls.push(json!([argv, timeout]));
            let r = seq.pop().expect("a scripted response per call");
            match r.get("raise") {
                Some(class) => Err(class.as_str().unwrap().to_owned()),
                None => Ok(r["out"].as_str().unwrap().to_owned()),
            }
        };
        let mut sleeps = Vec::new();
        let mut sleep = |s: u32| sleeps.push(s);
        let mut state: Option<Map<String, Value>> = case["state"].as_object().cloned();
        let alerts = tailscale_alerts(
            state.as_mut(),
            now,
            case["dry_run"] == json!(true),
            &mut run,
            &mut sleep,
            &off,
            "/ts",
        );
        let r = root.to_string_lossy().into_owned();
        let alerts: Vec<Value> = alerts
            .iter()
            .map(|a| {
                let mut v = serde_json::to_value(a).unwrap();
                for k in ["detail", "display"] {
                    v[k] = json!(v[k].as_str().unwrap().replace(&r, "$TMP"));
                }
                v
            })
            .collect();
        let got = json!({"alerts": alerts, "state": state, "calls": calls, "sleeps": sleeps});
        if got != case["expect"] {
            failed.push(format!(
                "{}: got {got}\n want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn account_change_matches_the_freeze_goldens() {
    let g = golden();
    let now = g["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    for case in g["account_change"].as_array().unwrap() {
        let mut state = case["state"].as_object().cloned().unwrap();
        let acct = case["acct"].as_str().map(str::to_owned);
        let alerts = account_change_alerts(&mut state, now, || acct);
        let got = json!({"alerts": alerts, "state": state});
        if got != case["expect"] {
            failed.push(format!(
                "{}: got {got}\n want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `alert_triage.WAKE_KINDS` at the freeze: the three new fleet-poll kinds always wake.
#[test]
fn new_fleet_poll_kinds_always_wake() {
    use trusty_architect::classify::alert;
    use trusty_architect::poller::triage_rules::{Rules, decide};
    let rules = Rules {
        holds: &[],
        schedule: Path::new("/nonexistent/il-schedule.json"),
    };
    for kind in ["svc_error", "ids_low", "account_change"] {
        let a = alert(kind, "fp", "detail", "", "", 1_791_600_000.0);
        let d = decide(&a, &rules, 1_791_600_000.0, &mut Map::new()).expect(kind);
        assert_eq!(
            (d.wake, d.path.as_str()),
            (true, "rule:always_wake"),
            "{kind}"
        );
    }
}
