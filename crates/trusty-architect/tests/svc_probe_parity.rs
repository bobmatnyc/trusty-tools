//! #12294 C4a: `svc_probe.poll` (process, route and log-class checks, the
//! confirm and clear rules, the state file) against goldens recorded from the
//! freeze by `tests/fixtures/svc_probe/gen.py`, with scripted `ps` and HTTP.

use std::path::Path;

use serde_json::{Map, Value, json};
use trusty_architect::poller::svc_probe::{ProbeIo, poll};

mod golden_source;

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/svc_probe/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn svc_probe_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

/// A file's text as `gen.py` writes it (`{"repeat", "count", "tail"}` expands).
fn file_text(spec: &Value) -> String {
    match spec {
        Value::Object(o) => {
            let line = o["repeat"].as_str().unwrap();
            let mut s: String = (0..o["count"].as_u64().unwrap())
                .map(|i| line.replace("{i}", &i.to_string()))
                .collect();
            s.push_str(o["tail"].as_str().unwrap());
            s
        }
        text => text.as_str().unwrap().to_owned(),
    }
}

fn run_case(case: &Value) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let tmp = home.to_string_lossy().into_owned();
    let state = home.join("state/svc-probe-state.json");
    if let Some(text) = case["state"].as_str() {
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, text.replace("$TMP", &tmp)).unwrap();
    }
    for (rel, spec) in case["files"].as_object().into_iter().flatten() {
        let p = home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, file_text(spec)).unwrap();
    }
    let checks: Map<String, Value> =
        serde_json::from_str(&case["checks"].to_string().replace("$TMP", &tmp)).unwrap();
    let mut out = Vec::new();
    for step in case["steps"].as_array().unwrap() {
        for (rel, text) in step["append"].as_object().into_iter().flatten() {
            let p = home.join(rel);
            let mut old = std::fs::read_to_string(&p).unwrap_or_default();
            old.push_str(text.as_str().unwrap());
            std::fs::write(&p, old).unwrap();
        }
        let mut ps = || -> Result<Vec<String>, String> {
            match step["ps"].as_array() {
                Some(lines) => Ok(lines
                    .iter()
                    .map(|l| l.as_str().unwrap().to_owned())
                    .collect()),
                None => Err("RuntimeError: ps failed".to_owned()),
            }
        };
        let mut http = |url: &str| -> (i64, String) {
            match step["http"].get(url) {
                Some(a) => (a[0].as_i64().unwrap(), a[1].as_str().unwrap().to_owned()),
                None => (0, "ConnectionRefusedError".to_owned()),
            }
        };
        let mut io = ProbeIo {
            ps: &mut ps,
            http: &mut http,
            home: &home,
        };
        let dry = step["dry_run"] == json!(true);
        let (alerts, raised) =
            match poll(step["now"].as_f64().unwrap(), dry, &checks, &state, &mut io) {
                Ok(a) => (
                    serde_json::from_str::<Value>(
                        &serde_json::to_string(&a).unwrap().replace(&tmp, "$TMP"),
                    )
                    .unwrap(),
                    Value::Null,
                ),
                Err(e) => (json!([]), json!(e.to_string())),
            };
        let text =
            std::fs::read_to_string(&state).map_or(Value::Null, |t| json!(t.replace(&tmp, "$TMP")));
        out.push(json!({"alerts": alerts, "raised": raised, "state": text}));
    }
    out
}

/// Every step's alerts, raised error and exact state file text must equal the freeze's.
#[test]
fn svc_probe_matches_the_freeze_goldens() {
    let g = golden();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 12, "every recorded case");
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

/// Why: `real_read` seeks to the stored offset and reads at most `MAX_READ_BYTES` (8 MiB); the port
/// must not load a larger log whole (#12294).
/// What: a log that grows by 8 MiB of filler and then one ERROR line: the next poll stops at 8 MiB
/// and alerts on nothing; the poll after it reads the rest and alerts once.
/// Test: `svc_probe_reads_at_most_eight_mib_of_an_over_cap_log`.
#[test]
fn svc_probe_reads_at_most_eight_mib_of_an_over_cap_log() {
    const CAP: u64 = 8 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let log = home.join("big.log");
    let key = log.to_string_lossy().into_owned();
    std::fs::write(&log, "").unwrap();
    let state = home.join("state/svc-probe-state.json");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    let checks: Map<String, Value> = serde_json::from_value(json!({"services": [{
        "id": "ta", "owner": "tm-ta", "assistants_url": "http://127.0.0.1:9/api/assistants",
        "fallback_assistants": [], "process": {"binary": "ta", "subcommand": "ask-daemon"},
        "routes": [], "logs": [key], "alert_levels": ["ERROR"], "benign": [],
        "confirm_cycles": 2, "quiet_s": 600
    }]}))
    .unwrap();
    let mut ps = || -> Result<Vec<String>, String> { Ok(Vec::new()) };
    let mut http = |_: &str| -> (i64, String) { (0, "ConnectionRefusedError".to_owned()) };
    let mut io = ProbeIo {
        ps: &mut ps,
        http: &mut http,
        home: &home,
    };
    let offset = |state: &Path| -> u64 {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(state).unwrap()).unwrap();
        v["logs"][&key]["offset"].as_u64().unwrap()
    };
    let now = 1_791_600_000.0;
    assert!(
        poll(now, false, &checks, &state, &mut io)
            .unwrap()
            .is_empty()
    );
    assert_eq!(offset(&state), 0, "an empty log");
    let filler = format!("{}\n", "x".repeat(63)).repeat(usize::try_from(CAP / 64).unwrap());
    let error = "2026-10-10T02:39:00Z ERROR worker 7 failed\n";
    std::fs::write(&log, format!("{filler}{error}")).unwrap();
    let first = poll(now + 60.0, false, &checks, &state, &mut io).unwrap();
    assert!(
        first.is_empty(),
        "the ERROR line lies past the cap: {first:?}"
    );
    assert_eq!(offset(&state), CAP, "one read takes 8 MiB");
    let second = poll(now + 120.0, false, &checks, &state, &mut io).unwrap();
    assert_eq!(second.len(), 1, "the rest is read next: {second:?}");
    assert_eq!(offset(&state), CAP + error.len() as u64);
}
