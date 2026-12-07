//! #12298: `il::ready::op_ready` replays the golden recorded from the bundled `datg_ready.op_ready`.
//!
//! Why: the port claims Python's exit code, reasons and info record, not the exit code alone.
//! What: `tests/fixtures/ready/gen.py` ran the bundled scripts on one synthetic project per case;
//! each case is rebuilt in a temp dir and the port's code, every reason line (with `<P>` set to
//! the project path) and the info record must equal the golden.
//! A non-object `goals`/`tasks` item crashes the Python, so it has no golden case; the port
//! answers 2 there by ruling.
//! Test: `ready_golden_replays_against_the_port`, `ready_golden_records_its_source`,
//! `a_non_object_item_makes_op_ready_unreadable`.

mod golden_source;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use golden_source::bundled_source_problems;
use serde_json::{Value, json};
use trusty_architect::il::ready::op_ready;
use trusty_architect::il::store::Paths;

type R = Result<(), Box<dyn std::error::Error>>;

/// Every golden case, in `gen.py` order (#12298).
const CASES: [&str; 50] = [
    "ready",
    "ready-with-hold",
    "ready-open-task",
    "ready-running-task",
    "ready-owed-none",
    "ready-max-age-future-write",
    "ready-since-before-write",
    "ready-stamp-dropped-after-newer-write",
    "ready-minute-precision-same-minute",
    "task-missing",
    "task-vague",
    "task-short",
    "task-needs-owner-input",
    "task-not-a-string",
    "next-missing",
    "next-placeholder",
    "next-vague",
    "no-open-work",
    "owed-missing",
    // #12298: `owed_none` is read by truthiness; each falsy value leaves owed unrecorded.
    "owed-none-false",
    "owed-none-null",
    "owed-none-zero",
    "owed-none-zero-float",
    "owed-none-empty-string",
    "owed-none-empty-list",
    "owed-none-empty-object",
    "ready-owed-none-one",
    "ready-owed-none-text",
    "ready-owed-none-list",
    "ready-owed-none-overflow",
    "crons-missing",
    "stale-stamp",
    "stale-minute-precision",
    "stale-since-iso",
    "stale-since-epoch-equal",
    "stale-max-age",
    "stale-no-write",
    "hold-only",
    "several-reasons",
    "no-session-key",
    "missing-state-dir",
    "missing-state-file",
    "state-is-a-directory",
    "state-empty",
    "state-not-json",
    "state-extra-data",
    "state-not-utf8",
    "state-bad-shape",
    "state-session-not-object",
    "since-unreadable",
];

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ready/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

/// `bytes.fromhex`.
fn unhex(s: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    (0..s.len())
        .step_by(2)
        .map(|i| -> Result<u8, Box<dyn std::error::Error>> {
            Ok(u8::from_str_radix(s.get(i..i + 2).ok_or("odd hex")?, 16)?)
        })
        .collect()
}

/// Writes one case's directories and files under `project`, as `gen.py`'s `build` does.
fn build(project: &Path, case: &Value) -> R {
    for d in case["dirs"].as_array().into_iter().flatten() {
        std::fs::create_dir_all(project.join(d.as_str().ok_or("dir")?))?;
    }
    for (rel, body) in case["files"].as_object().into_iter().flatten() {
        let p = project.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = match body {
            Value::String(s) => s.as_bytes().to_vec(),
            other => unhex(other["hex"].as_str().ok_or("hex")?)?,
        };
        std::fs::write(p, bytes)?;
    }
    Ok(())
}

#[test]
fn ready_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("cases")?;
    // #12298: every case is pinned by name, so one dropped, filtered or added fails here.
    let names = cases
        .iter()
        .map(|c| c["name"].as_str().ok_or("name"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(names, CASES, "the golden's case set changed");
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    for case in cases {
        let name = case["name"].as_str().ok_or("name")?;
        let tmp = tempfile::tempdir()?;
        let project = tmp.path();
        build(project, case)?;
        let paths = Paths::at(project.join(".trusty-mpm").join("datg"));
        let got = op_ready(
            project,
            &paths,
            case["since"].as_str(),
            case["max_age"].as_f64(),
            now,
        );
        let shown = project.display().to_string();
        let want: Vec<String> = case["reasons"]
            .as_array()
            .ok_or("reasons")?
            .iter()
            .map(|r| r.as_str().unwrap_or_default().replace("<P>", &shown))
            .collect();
        assert_eq!(
            Some(i64::from(got.code)),
            case["code"].as_i64(),
            "{name}: code {got:?}"
        );
        assert_eq!(got.reasons, want, "{name}: reasons");
        let info: Value = serde_json::from_str(&got.info.dump())?;
        assert_eq!(info, case["info"], "{name}: info");
    }
    Ok(())
}

#[test]
fn ready_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(bundled_source_problems(&g), Vec::<String>::new());
    for s in ["datg_ready.py", "datg_read.py", "datg_store.py"] {
        assert!(
            g["bundled_source"]["scripts"].get(s).is_some(),
            "{s} has no bundled source"
        );
    }
    Ok(())
}

#[test]
fn a_non_object_item_makes_op_ready_unreadable() -> R {
    // #12298: `datg.py ready` exits 1 with a traceback here, so the golden holds no such case;
    // the port answers 2 (unreadable) by ruling, never ready.
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("cases")?;
    let base = cases
        .iter()
        .find(|c| c["name"] == "ready")
        .ok_or("ready case")?;
    let key = ".trusty-mpm/datg/state.json";
    let text = base["files"][key].as_str().ok_or("state text")?;
    let mut st: Value = serde_json::from_str(text)?;
    let goal = st["goals"][0].clone();
    st["goals"] = Value::Array(vec![goal.clone(), goal]);
    st["tasks"] = json!([{"id": "ar-T01", "status": "open"}, {"id": "ar-T02", "status": "open"}]);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    let run = |st: &Value| -> Result<(i32, Vec<String>, Value), Box<dyn std::error::Error>> {
        let mut case = base.clone();
        case["files"][key] = Value::String(st.to_string());
        let tmp = tempfile::tempdir()?;
        build(tmp.path(), &case)?;
        let paths = Paths::at(tmp.path().join(".trusty-mpm").join("datg"));
        let got = op_ready(tmp.path(), &paths, None, None, now);
        Ok((
            got.code,
            got.reasons,
            serde_json::from_str(&got.info.dump())?,
        ))
    };
    assert_eq!(run(&st)?.0, 0, "two goals and two open tasks are ready");
    for list in ["goals", "tasks"] {
        // Each list holds two objects: index 0 is first, 1 is middle, 2 is last.
        for (at, bad) in [(0, json!("x")), (1, Value::Null), (2, json!(7))] {
            let mut broken = st.clone();
            broken[list].as_array_mut().ok_or("list")?.insert(at, bad);
            let (code, reasons, info) = run(&broken)?;
            assert_eq!(code, 2, "{list}[{at}]: {reasons:?}");
            let want = format!(
                "the Intent Ledger cannot be read (state.json {list}[{at}] is not an object)"
            );
            assert_eq!(reasons, [want], "{list}[{at}]");
            assert_eq!(info, json!({}), "{list}[{at}]: info");
        }
    }
    Ok(())
}
