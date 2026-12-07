//! #12298: `il::ready::op_ready` replays the golden recorded from the bundled `datg_ready.op_ready`.
//!
//! Why: the port claims Python's exit code, reasons and info record, not the exit code alone.
//! What: `tests/fixtures/ready/gen.py` ran the bundled scripts on one synthetic project per case;
//! each case is rebuilt in a temp dir and the port's code, every reason line (with `<P>` set to
//! the project path) and the info record must equal the golden.
//! Test: `ready_golden_replays_against_the_port`, `ready_golden_records_its_source`.

mod golden_source;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use golden_source::bundled_source_problems;
use serde_json::Value;
use trusty_architect::il::ready::op_ready;
use trusty_architect::il::store::Paths;

type R = Result<(), Box<dyn std::error::Error>>;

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
    let names: Vec<&str> = cases.iter().filter_map(|c| c["name"].as_str()).collect();
    for want in [
        "ready",
        "ready-with-hold",
        "task-missing",
        "next-placeholder",
        "owed-missing",
        "crons-missing",
        "no-open-work",
        "stale-stamp",
        "stale-max-age",
        "stale-since-iso",
        "hold-only",
        "several-reasons",
        "missing-state-dir",
        "state-is-a-directory",
        "state-not-json",
        "state-bad-shape",
        "since-unreadable",
        // #12298: `owed_none` is read by truthiness; each falsy value leaves owed unrecorded.
        "owed-none-null",
        "owed-none-zero",
        "owed-none-zero-float",
        "owed-none-empty-string",
        "owed-none-empty-list",
        "owed-none-empty-object",
        "ready-owed-none-one",
        "ready-owed-none-overflow",
    ] {
        assert!(names.contains(&want), "golden lacks the {want} case");
    }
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
