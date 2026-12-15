//! #12294 C4a: `gh_limit.poll` (log tail, cooldown stamp, REST quota meter
//! and the shared quota file) against goldens recorded from the freeze by
//! `tests/fixtures/gh_limit_poll/gen.py`, with a scripted reader.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_architect::gh_limit::poll::{PollIo, poll};
use trusty_architect::il::json::Json;

mod golden_source;

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gh_limit_poll/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn gh_limit_poll_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

fn text_of(path: &Path, tmp: &str) -> Value {
    std::fs::read_to_string(path).map_or(Value::Null, |t| json!(t.replace(tmp, "$TMP")))
}

/// Runs one recorded case step by step on a fresh temp world.
fn run_case(case: &Value) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let tmp = root.to_string_lossy().into_owned();
    let logs = root.join("logs");
    std::fs::create_dir(&logs).unwrap();
    let (stamp, quota) = (
        root.join("gh-cooldown.json"),
        root.join("usage/gh-quota.json"),
    );
    if let Some(text) = case["stamp"].as_str() {
        std::fs::write(&stamp, text).unwrap();
    }
    let mut accounts: Vec<(String, PathBuf)> = Vec::new();
    for a in case["accounts"].as_array().into_iter().flatten() {
        let name = a[0].as_str().unwrap();
        let cfg = root.join(format!("cfg-{name}"));
        if a[1] == json!(true) {
            std::fs::create_dir(&cfg).unwrap();
        }
        accounts.push((name.to_owned(), cfg));
    }
    let mut out = Vec::new();
    for step in case["steps"].as_array().unwrap() {
        for (name, text) in step["logs"].as_object().into_iter().flatten() {
            let p = logs.join(name);
            let mut old = std::fs::read_to_string(&p).unwrap_or_default();
            old.push_str(text.as_str().unwrap());
            std::fs::write(&p, old).unwrap();
        }
        let mut answers: Vec<Value> = step["reads"].as_array().cloned().unwrap_or_default();
        answers.reverse();
        let mut calls: Vec<String> = Vec::new();
        let mut reader = |cfg: &Path| -> Result<Json, String> {
            let base = cfg.file_name().unwrap().to_string_lossy().into_owned();
            calls.push(base.trim_start_matches("cfg-").to_owned());
            let a = answers.pop().expect("a scripted answer per read");
            match a.get("raise") {
                Some(class) => Err(class.as_str().unwrap().to_owned()),
                None => Ok(Json::parse(&a["resources"].to_string()).unwrap()),
            }
        };
        let mut io = PollIo {
            logdir: &logs,
            accounts: &accounts,
            reader: &mut reader,
            stamp: &stamp,
            quota: &quota,
        };
        let dry = step["dry_run"] == json!(true);
        let (alerts, raised) = match poll(step["now"].as_f64().unwrap(), dry, &mut io) {
            Ok(a) => (serde_json::to_value(a).unwrap(), Value::Null),
            Err(e) => (json!([]), json!(e.to_string())),
        };
        out.push(json!({
            "alerts": alerts,
            "raised": raised,
            "calls": calls,
            "stamp": text_of(&stamp, &tmp),
            "quota": text_of(&quota, &tmp),
        }));
    }
    out
}

/// Every step's alerts, raised error, reader calls and the exact stamp and
/// quota file text must equal the freeze's.
#[test]
fn gh_limit_poll_matches_the_freeze_goldens() {
    let g = golden();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 21, "every recorded case");
    let mut failed = Vec::new();
    for case in cases {
        let got = run_case(case);
        for (i, (got, want)) in got
            .iter()
            .zip(case["expect"].as_array().unwrap())
            .enumerate()
        {
            if got != want {
                failed.push(format!(
                    "{} step {i}:\n got  {got}\n want {want}",
                    case["name"]
                ));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Why: a daemon log can grow past what one poll should load (#12294; the Python read is unbounded).
/// What: a log with 8 MiB of filler and then one refusal: the first read stops at 8 MiB and sees no
/// refusal; the next read takes the rest and alerts once.
/// Test: `gh_limit_reads_at_most_eight_mib_of_an_over_cap_log`.
#[test]
fn gh_limit_reads_at_most_eight_mib_of_an_over_cap_log() {
    use trusty_architect::gh_limit::tail::refusal_alerts;
    const CAP: i64 = 8 * 1024 * 1024;
    let now = 1_797_318_000.0; // 2026-12-15T07:00:00Z
    let dir = tempfile::tempdir().unwrap();
    let name = "trusty-mpm.log.2026-12-15";
    let filler = format!("{}\n", "x".repeat(63)).repeat(usize::try_from(CAP / 64).unwrap());
    let refusal = "2026-12-15T06:59:00.000000Z  WARN trusty_mpm::gh: API rate limit already exceeded for user\n";
    std::fs::write(dir.path().join(name), format!("{filler}{refusal}")).unwrap();
    let size = i64::try_from(filler.len() + refusal.len()).unwrap();
    let mut state = Json::parse(&format!(r#"{{"log": "{name}", "offset": 0}}"#)).unwrap();
    let first = refusal_alerts(&mut state, now, dir.path()).unwrap();
    assert!(first.is_empty(), "the refusal lies past the cap: {first:?}");
    assert_eq!(state.get("offset"), Some(&Json::Int(CAP)), "stops at 8 MiB");
    let second = refusal_alerts(&mut state, now, dir.path()).unwrap();
    assert_eq!(second.len(), 1, "the rest is read next: {second:?}");
    assert_eq!(state.get("offset"), Some(&Json::Int(size)));
}
