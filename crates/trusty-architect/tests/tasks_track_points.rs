//! #12294 C1: `tasks::track::points` replays the golden recorded from the frozen `task_progress.py`.
//!
//! Why: the points rule decides every task figure on the dashboard; the port must give the
//! script's answer for each input class, not only the common ones.
//! What: `tests/fixtures/tasks_track/gen_points.py` imported `task_progress.py` at freeze
//! `2b2096bf0670bc335aa5e5aa77835d1800997d88` and recorded `split_points`, `point_kind`,
//! `evidence_ref`, `pct_of` (a raise by class name) and `compute` over its case tables; every
//! case must replay here. A `null` text is the script's `or ""`, passed as `""`.
//! Test: `points_golden_replays_against_the_port`, `points_golden_records_its_source`,
//! `pct_of_refuses_zero_points`.

mod golden_source;

use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::tasks::track::points::{
    CAP, PointsError, Progress, Ticks, compute, evidence_ref, pct_of, point_kind, split_points,
};
use trusty_architect::tasks::track::track_events::TaskEvent;

type R = Result<(), Box<dyn std::error::Error>>;

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_track/points.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn cases<'a>(g: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    g[key]
        .as_array()
        .ok_or_else(|| format!("golden has no {key} cases"))
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn int(v: &Value) -> Result<i64, String> {
    v.as_i64().ok_or_else(|| format!("not an integer: {v}"))
}

fn event(v: &Value) -> Result<TaskEvent, String> {
    let row = v
        .as_array()
        .ok_or_else(|| format!("event is not a list: {v}"))?;
    let [eid, ts, kind, rf, msg_id] = row.as_slice() else {
        return Err(format!("event has not five fields: {v}"));
    };
    let ts = ts.as_f64().ok_or_else(|| format!("ts: {ts}"))?;
    Ok((
        int(eid)?,
        ts,
        text(kind).to_owned(),
        text(rf).to_owned(),
        text(msg_id).to_owned(),
    ))
}

fn ticks(v: &Value) -> Result<Ticks, String> {
    let mut out = Ticks::new();
    for t in v.as_array().ok_or("ticks is not a list")? {
        let [num, at, note] = t.as_array().map(Vec::as_slice).unwrap_or_default() else {
            return Err(format!("tick has not three fields: {t}"));
        };
        let num = usize::try_from(int(num)?).map_err(|e| e.to_string())?;
        out.insert(num, (at.as_f64().ok_or("done_at")?, text(note).to_owned()));
    }
    Ok(out)
}

fn progress_json(p: &Progress) -> Value {
    serde_json::json!({
        "pct": p.pct, "n": p.n, "met": p.met, "moving": p.moving,
        "met_points": p.met_points, "last_activity": p.last_activity,
    })
}

/// Every recorded case of every pure function equals the port's answer.
#[test]
fn points_golden_replays_against_the_port() -> R {
    let g = golden()?;
    assert_eq!(g["cap"].as_i64(), Some(CAP), "CAP");
    let mut bad = Vec::new();
    for c in cases(&g, "split_points")? {
        let want: Vec<String> = serde_json::from_value(c["out"].clone())?;
        let got = split_points(text(&c["in"]));
        if got != want {
            bad.push(format!("split_points({}): {got:?} != {want:?}", c["in"]));
        }
    }
    for c in cases(&g, "point_kind")? {
        let got = point_kind(text(&c["in"])).as_str();
        if Some(got) != c["out"].as_str() {
            bad.push(format!("point_kind({}): {got} != {}", c["in"], c["out"]));
        }
    }
    for c in cases(&g, "evidence_ref")? {
        let got = evidence_ref(text(&c["in"]));
        if got.as_deref() != c["out"].as_str() {
            bad.push(format!(
                "evidence_ref({}): {got:?} != {}",
                c["in"], c["out"]
            ));
        }
    }
    for c in cases(&g, "pct_of")? {
        let a = &c["in"];
        let got = pct_of(int(&a[0])?, int(&a[1])?, int(&a[2])?);
        let ok = match (&got, c["error"].as_str()) {
            (Err(PointsError::NoPoints), Some("ZeroDivisionError")) => true,
            (Ok(v), None) => Some(*v) == c["out"].as_i64(),
            _ => false,
        };
        if !ok {
            bad.push(format!("pct_of({a}): {got:?} != {c}"));
        }
    }
    for c in cases(&g, "compute")? {
        let events = c["events"]
            .as_array()
            .ok_or("events")?
            .iter()
            .map(event)
            .collect::<Result<Vec<_>, _>>()?;
        let got = compute(text(&c["done_when"]), &events, &ticks(&c["ticks"])?)?;
        let got = got.as_ref().map_or(Value::Null, progress_json);
        if got != c["out"] {
            bad.push(format!(
                "compute({}): {got} != {}",
                c["done_when"], c["out"]
            ));
        }
    }
    assert!(bad.is_empty(), "{} diffs:\n{}", bad.len(), bad.join("\n"));
    Ok(())
}

/// The golden names the frozen script it was recorded from.
#[test]
fn points_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["scripts"]["task_progress.py"].as_str(),
        Some("c60a1973b729954df4cc5237684613d0c6b26727")
    );
    Ok(())
}

/// `n == 0` is the script's `ZeroDivisionError`, never a figure.
#[test]
fn pct_of_refuses_zero_points() {
    assert_eq!(pct_of(1, 0, 0), Err(PointsError::NoPoints));
    assert_eq!(pct_of(0, 1, 1), Ok(50));
}
