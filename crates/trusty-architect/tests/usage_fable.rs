//! #12294 C3: the Fable 95% usage alert (`usage.py` at freeze 2b2096bf06)
//! against goldens recorded from the freeze by `tests/fixtures/usage_fable/gen.py`.
//! A golden `{"raises": ...}` row requires a Rust error; the class is not
//! compared (as `tests/parity_usage.rs`).

use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::poller::steps::usage::{UtcTime, rows_from_values, usage_alerts};

mod golden_source;

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usage_fable/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn usage_fable_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

#[test]
fn fable_alert_matches_the_freeze_goldens() {
    let g = golden();
    let now = UtcTime::parse_iso(g["now"].as_str().unwrap()).unwrap();
    let mut failed = Vec::new();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 19, "every recorded case");
    for case in cases {
        let rows = rows_from_values(case["rows"].as_array().unwrap().clone()).unwrap();
        let got = usage_alerts(&rows, now, "a@x");
        let ok = match (&got, case["expect"].get("raises")) {
            (Err(_), Some(_)) => true,
            (Ok(alerts), None) => json!(alerts) == case["expect"],
            _ => false,
        };
        if !ok {
            failed.push(format!(
                "{}: got {got:?}, want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
