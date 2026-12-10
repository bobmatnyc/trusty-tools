//! #12298: `il::fresh_checked` replays the golden recorded from `datg.py op_fresh` at Architect `78fc1e2888`.
//!
//! Why: the Architect made `fresh` fail closed after the S3 freeze (#12298,
//! Architect `82c838b8b2` and `78fc1e2888`): an act log that exists but cannot be read is stale, and so is a
//! SESSION block older than the newest act by more than the gap. The port must
//! give the same exit code, stdout message and stderr lines.
//! What: `tests/fixtures/fresh/gen.py` ran `datg.op_fresh` from the Architect
//! scripts at freeze `78fc1e288861491591234216a2dc5647ba689f47` on SYNTHETIC
//! ledgers in a temp dir at a fixed clock; each case lays the same files out,
//! runs [`fresh_checked`] and compares `[code, message, err lines]`, with the
//! temp dir as `{tmp}`. A second test pins the wired `datg fresh` verb printing
//! the notes on stderr. No `python3` is needed.
//! Test: `fresh_golden_replays_against_the_port`, `fresh_golden_records_its_source`,
//! `the_fresh_verb_prints_the_gap_note_on_stderr`.

mod golden_source;
mod il_support;

use std::fs;
use std::path::Path;

use golden_source::source_problems;
use il_support::run_at;
use serde_json::{Value, json};
use trusty_architect::il::{Env, Paths, fresh_checked};

type R = Result<(), Box<dyn std::error::Error>>;

const DATG: &str = "proj/.trusty-mpm/datg";

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fresh/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

/// Writes a case's files under `tmp`: text, or `{"dir": true}`.
fn lay_out(tmp: &Path, files: &Value) -> R {
    for (rel, body) in files.as_object().ok_or("files")? {
        let path = tmp.join(rel);
        fs::create_dir_all(path.parent().ok_or("parent")?)?;
        if body["dir"] == json!(true) {
            fs::create_dir_all(&path)?;
        } else {
            fs::write(&path, body.as_str().ok_or("text")?)?;
        }
    }
    Ok(())
}

/// #12298: every case's `[code, message, err lines]` equals the port's answer.
#[test]
fn fresh_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let now = g["now"].as_f64().ok_or("now")?;
    let mut bad = Vec::new();
    let cases = g["cases"].as_array().ok_or("cases")?;
    for c in cases {
        let name = c["name"].as_str().ok_or("name")?;
        let t = tempfile::tempdir()?;
        lay_out(t.path(), &c["files"])?;
        let paths = Paths::at(t.path().join(DATG));
        let mut err = Vec::new();
        let (code, msg) = fresh_checked(
            &paths,
            c["since"].as_str(),
            c["max_age"].as_f64(),
            now,
            &mut err,
        );
        let tmp = t.path().to_string_lossy().into_owned();
        let fill = |s: &str| s.replace(&tmp, "{tmp}");
        let err: Vec<String> = err.iter().map(|l| fill(l)).collect();
        let got = json!({ "ok": [code, fill(&msg), err] });
        if c["result"] != got {
            bad.push(format!("{name}:\n want {}\n  got {got}", c["result"]));
        }
    }
    assert!(cases.len() >= 40, "{} cases", cases.len());
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
    Ok(())
}

/// #12298: the golden names the freeze it was recorded from.
#[test]
fn fresh_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["commit"],
        "78fc1e288861491591234216a2dc5647ba689f47"
    );
    Ok(())
}

/// #12298: the wired `datg fresh` prints the verdict on stdout and the gap note on stderr, exit 1.
#[test]
fn the_fresh_verb_prints_the_gap_note_on_stderr() -> R {
    let t = tempfile::tempdir()?;
    let dir = t.path().join(DATG);
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("state.json"),
        r#"{"code":"zq","v":3,"next":{},"goals":[],"items":[],"tasks":[],"session":{"task":"zq-T01","written_at":"2026-12-02T22:00Z"}}"#,
    )?;
    fs::write(
        dir.join("log.jsonl"),
        "{\"ts\":\"2026-12-03T00:00Z\",\"kind\":\"act\",\"who\":\"pm\",\"what\":\"x\"}\n",
    )?;
    let proj = t.path().join("proj");
    let p = proj.to_str().ok_or("path")?;
    let out = run_at(
        &["datg", "--project", p, "fresh"],
        "",
        &Env::bare(t.path()),
        1_796_256_000,
    );
    assert_eq!(out.code, 1);
    assert_eq!(
        out.stdout,
        "stale: SESSION block 120 min older than the newest act 2026-12-03T00:00Z; written_at=2026-12-02T22:00Z\n"
    );
    assert_eq!(
        out.stderr,
        "datg fresh: SESSION written_at=2026-12-02T22:00Z is 120 min older than the newest act 2026-12-03T00:00Z (gap 60 min); write the SESSION block\n"
    );
    Ok(())
}
