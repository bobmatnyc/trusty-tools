//! #12030 P3c1 parity: `usage.py`'s `format_plan` (with `format_runway`)
//! and `format_summary` against `tests/fixtures/9801/format.jsonl`, written
//! by the prototype's Python (`regen_9801.py`).
//!
//! What: every `alerts` and `format` case of `corpus_9801.json` is rendered
//! both ways and compared byte for byte; a golden `{"raises": ...}` side
//! requires a Rust error. The one divergence (`weekly_models_keys_sorted`)
//! is pinned against the prototype's text in `rulings.jsonl`, and the
//! Fail-Open tests pin an error where a plan's fields disagree.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};
use trusty_architect::poller::steps::usage::{
    Plan, Reading, UtcTime, format_plan, format_runway, format_summary, hm, plan, rows_from_values,
};
use trusty_architect::to_python_json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/9801")
        .join(name)
}

fn corpus() -> TestResult<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(fixture(
        "corpus_9801.json",
    ))?)?)
}

fn t(s: &str) -> TestResult<UtcTime> {
    Ok(UtcTime::parse_iso(s)?)
}

/// `read_ledger`'s order: rows sorted by `ts`.
fn rows(case: &Value) -> TestResult<Vec<Reading>> {
    Ok(rows_from_values(
        case["rows"].as_array().cloned().unwrap_or_default(),
    )?)
}

/// One side of a golden: `{"ok": text}` or `{"raises": class}`.
#[derive(Serialize)]
#[serde(untagged)]
enum Side {
    Ok { ok: String },
    Raises { raises: String },
}

fn side(got: TestResult<String>, want: &Value) -> Side {
    match got {
        Ok(text) => Side::Ok { ok: text },
        // A Rust error stands for any Python class: copy the golden's.
        Err(_) => Side::Raises {
            raises: want["raises"].as_str().unwrap_or("<missing>").to_owned(),
        },
    }
}

#[derive(Serialize)]
struct FormatRow {
    plan: Side,
    summary: Side,
}

fn render(case: &Value) -> (TestResult<String>, TestResult<String>) {
    let current = case["current"].as_str();
    let now = || t(case["now"].as_str().unwrap_or_default());
    let p = (|| Ok(format_plan(&plan(&rows(case)?, now()?, current)?)?))();
    let s = (|| Ok(format_summary(&rows(case)?, now()?, current)?))();
    (p, s)
}

#[test]
fn format_matches_python_goldens() -> TestResult {
    let c = corpus()?;
    let cases: Vec<Value> = ["alerts", "format"]
        .iter()
        .flat_map(|k| c[*k].as_array().cloned().unwrap_or_default())
        .collect();
    let text = fs::read_to_string(fixture("format.jsonl"))?;
    let gold: Vec<&str> = text.lines().collect();
    assert_eq!(gold.len(), cases.len(), "one golden per case");
    for (line, case) in gold.iter().zip(&cases) {
        let want: Value = serde_json::from_str(line)?;
        let name = case["name"].as_str().unwrap_or_default();
        assert_eq!(want[0], name, "format.jsonl is in corpus order");
        let (p, s) = render(case);
        let row = FormatRow {
            plan: side(p, &want[1]["plan"]),
            summary: side(s, &want[1]["summary"]),
        };
        let got = to_python_json(&(name, row), false)?;
        assert_eq!(
            got, *line,
            "format.jsonl {name}: Rust (left) differs from Python (right)"
        );
    }
    Ok(())
}

/// Ruling `weekly_models_keys_sorted`: the ledger's `weekly_models` object
/// is read without its key order, so the port prints the keys sorted where
/// the prototype keeps the line's order. Only the `models {…}` text differs.
#[test]
fn summary_prints_weekly_models_keys_sorted() -> TestResult {
    let c = corpus()?;
    let case = &c["models_order"];
    let got = format_summary(
        &rows(case)?,
        t(case["now"].as_str().unwrap_or_default())?,
        case["current"].as_str(),
    )?;
    let ruling = fs::read_to_string(fixture("rulings.jsonl"))?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|r| r["ruling"] == "weekly_models_keys_sorted")
        .ok_or("rulings.jsonl: no weekly_models_keys_sorted row")?;
    let proto = ruling["prototype"]["summary"].as_str().unwrap_or_default();
    assert!(proto.contains("models {'zeta': 1, 'alpha': 2}"), "{proto}");
    assert_eq!(
        got,
        proto.replace("{'zeta': 1, 'alpha': 2}", "{'alpha': 2, 'zeta': 1}")
    );
    Ok(())
}

/// `_hm`: one decimal, a negative span as zero.
#[test]
fn hm_rounds_to_a_tenth_and_floors_at_zero() {
    assert_eq!(hm(-5.0), "0.0 h");
    assert_eq!(hm(0.0), "0.0 h");
    assert_eq!(hm(5400.0), "1.5 h");
    assert_eq!(hm(174_000.0), "48.3 h");
}

fn healthy_plan() -> TestResult<Plan> {
    let rows = rows(&json!({"rows": [
        {"ts": "2026-10-07T16:00:00Z", "account": "a@x", "pctwk": 100, "resetwk": "2026-10-12T00:00:00Z", "source": "manual"},
        {"ts": "2026-10-07T16:05:00Z", "account": "b@x", "pctwk": 40, "resetwk": "2026-10-20T00:00:00Z", "source": "manual"},
    ]}))?;
    Ok(plan(&rows, t("2026-10-07T16:20:00Z")?, Some("a@x"))?)
}

/// Fail-Open Check: a plan that needs a cutover but carries no switch time,
/// or a ranked account with no weekly percent, is an error (Python raises
/// `TypeError`), never text with a made-up time or percent.
#[test]
fn format_plan_refuses_fields_that_disagree() -> TestResult {
    let good = healthy_plan()?;
    assert!(good.need, "the base plan needs a cutover");
    assert!(format_plan(&good)?.contains("Cut over now"));
    let mut no_time = good.clone();
    no_time.switch_at = None;
    assert!(format_plan(&no_time).is_err());
    let mut no_pct = good.clone();
    if let Some((_, e)) = no_pct.next.as_mut() {
        e.pctwk = None;
    }
    assert!(format_plan(&no_pct).is_err());
    let mut rw = good.runway.clone().ok_or("runway")?;
    rw.rate = Some(2.0);
    rw.runway_h = None;
    assert!(format_runway(&rw).is_err());
    Ok(())
}

/// Fail-Open Check: one malformed row (a bad `ts`, a non-number weekly
/// percent, a bad reset) fails the whole summary, as the prototype raises,
/// rather than printing the other accounts as if the ledger were valid.
#[test]
fn format_summary_refuses_a_malformed_reading() -> TestResult {
    let now = t("2026-10-07T16:20:00Z")?;
    for bad in [
        json!({"ts": "garbage", "account": "a@x", "pctwk": 1}),
        json!({"ts": "2026-10-07T16:00:00Z", "account": "a@x", "pctwk": "lots"}),
        json!({"ts": "2026-10-07T16:00:00Z", "account": "a@x", "pctwk": 1, "resetwk": "soon"}),
    ] {
        let good = json!({"ts": "2026-10-07T16:01:00Z", "account": "b@x", "pctwk": 5});
        let rows = rows(&json!({ "rows": [good, bad.clone()] }))?;
        assert!(format_summary(&rows, now, Some("b@x")).is_err(), "{bad}");
    }
    Ok(())
}
