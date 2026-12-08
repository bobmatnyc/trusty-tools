//! #12301: `poller::auto_sleep` replays the golden recorded from the frozen Architect `auto_sleep.py`.
//!
//! Why: the port claims Python's decision (fired, marked, nothing), the document it writes and the
//! change-log entry, in both store formats, not the return value alone.
//! What: `tests/fixtures/auto_sleep/gen.py` ran `auto_sleep.step` from the Architect scripts at
//! freeze `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07) on one synthetic store root per
//! case and format. Each run is rebuilt in a temp dir; the port's result or raised class, every
//! file after the step (but `.lock`) and the change-log entries (with `ts` masked) must equal the
//! golden. `version-conflict` writes the golden's `race` files between the read and the write.
//! Frozen sources: `auto_sleep.py` @ `63456f3ea6` (stable); the changing dependency
//! `dashboard_store.py` @ `12f8efcc8baf4ba8f0400a4c92574f5f04a2d30e` (2026-12-07); the stable
//! `dashboard_jsonl.py` @ `7b9a4e40de` and `dashboard_schema.py` @ `c9a9b0cbc0`.
//! Test: `auto_sleep_golden_replays_against_the_port`, `auto_sleep_golden_records_its_source`.

mod golden_source;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use golden_source::source_problems;
use serde_json::{Map, Value};
use trusty_architect::SystemClock;
use trusty_architect::poller::auto_sleep::{AutoSleep, AutoSleepError, Outcome, decide};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order (#12301).
const CASES: [&str; 33] = [
    "before-start",
    "at-start",
    "after-start",
    "already-sleeping",
    "already-sleeping-marked-today",
    "auto-on-today",
    "auto-on-yesterday",
    "fires-over-away",
    "no-user-state",
    "bad-start-out-of-range",
    "bad-start-text",
    "bad-start-no-colon",
    "bad-start-seconds",
    "bad-start-missing",
    "bad-start-number",
    "lenient-start-sign-space",
    "lenient-start-unicode-digits",
    "bad-tz-unknown",
    "bad-tz-empty",
    "bad-tz-missing",
    "bad-tz-not-normalized",
    "bad-tz-absolute",
    "bad-tz-number",
    "missing-settings",
    "settings-unreadable",
    "dst-spring-forward",
    "dst-spring-forward-before",
    "dst-fall-back-repeated-hour",
    "local-date-ahead-of-utc",
    "local-date-behind-utc-marked",
    "sub-microsecond-rounds-to-start",
    "stamp-drops-fraction",
    "version-conflict",
];

/// The store formats each case ran in.
const FORMATS: [&str; 2] = ["dir", "jsonl"];

/// The frozen blobs the golden must name (`git rev-parse <commit>:scripts/<name>`).
const BLOBS: [(&str, &str); 4] = [
    ("auto_sleep.py", "8bf77f2173da0e2461031335449f6963dc57927a"),
    (
        "dashboard_store.py",
        "9eb23d192a4f1244fc739edad8d406907883145d",
    ),
    (
        "dashboard_jsonl.py",
        "871099de2c1734a6a8e855578b3dedbb0dccfba2",
    ),
    (
        "dashboard_schema.py",
        "86d88516d389eaa4ed6c154b2e704f0f3fa22a22",
    ),
];

fn golden() -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/auto_sleep/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

/// Writes `{relative path: text}` under `root`, as `gen.py`'s `write_files` does.
fn write_files(root: &Path, files: &Value) -> R {
    for (rel, text) in files.as_object().ok_or("files")? {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, text.as_str().ok_or("file text")?)?;
    }
    Ok(())
}

/// Every file under `dir` but `.lock` and `changes.jsonl`, and the change log with `ts` masked.
fn read_files(
    root: &Path,
    dir: &Path,
    files: &mut Map<String, Value>,
    changes: &mut Vec<Value>,
) -> R {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for e in rd {
        let p = e?.path();
        if p.is_dir() {
            read_files(root, &p, files, changes)?;
            continue;
        }
        let rel = p
            .strip_prefix(root)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if rel == ".lock" {
            continue;
        }
        let text = String::from_utf8(std::fs::read(&p)?)?;
        if rel == "changes.jsonl" {
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let mut entry: Value = serde_json::from_str(line)?;
                entry["ts"] = Value::String("<TS>".to_owned());
                changes.push(entry);
            }
        } else {
            files.insert(rel, Value::String(text));
        }
    }
    Ok(())
}

/// The environment `gen.py` ran under: one format, schema checks off.
fn env_for(fmt: &'static str) -> impl Fn(&str) -> Option<String> {
    move |k: &str| match k {
        "DASHBOARD_FORMAT" => Some(fmt.to_owned()),
        "DASHBOARD_SCHEMA" => Some("off".to_owned()),
        _ => None,
    }
}

/// `step` with the golden's `race` files written between the read and the write.
fn racing_step(
    port: &AutoSleep,
    root: &Path,
    race: &Value,
    now: f64,
) -> Result<Result<Option<Outcome>, AutoSleepError>, E> {
    let settings = match port.read() {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(Ok(None)),
        Err(e) => return Ok(Err(e)),
    };
    write_files(root, race)?;
    Ok(match decide(&settings, now) {
        Ok(Some(d)) => port.write(&settings, d),
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    })
}

#[test]
fn auto_sleep_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("cases")?;
    // #12301: every case is pinned by name, so one dropped, filtered or added fails here.
    let names = cases
        .iter()
        .map(|c| c["name"].as_str().ok_or("name"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(names, CASES, "the golden's case set changed");
    for case in cases {
        let name = case["name"].as_str().ok_or("name")?;
        let now = case["now"].as_f64().ok_or("now")?;
        for fmt in FORMATS {
            let run = &case["runs"][fmt];
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().join("owner-queue");
            write_files(&root, &run["before"])?;
            let env = env_for(fmt);
            let port = AutoSleep::open(&root, PathBuf::new(), &env, Arc::new(SystemClock))?;
            let got = if run["race"].is_null() {
                port.step(Some(now))
            } else {
                racing_step(&port, &root, &run["race"], now)?
            };
            let (result, error) = match &got {
                Ok(o) => (o.map(Outcome::as_str), None),
                Err(e) => (None, Some(e.class().to_owned())),
            };
            assert_eq!(
                result,
                run["result"].as_str(),
                "{name}/{fmt}: result {got:?}"
            );
            assert_eq!(
                error.as_deref(),
                run["error"].as_str(),
                "{name}/{fmt}: raised {got:?}"
            );
            let (mut files, mut changes) = (Map::new(), Vec::new());
            read_files(&root, &root, &mut files, &mut changes)?;
            assert_eq!(
                Value::Object(files),
                run["after"],
                "{name}/{fmt}: files after"
            );
            assert_eq!(
                Value::Array(changes.clone()),
                run["changes"],
                "{name}/{fmt}: change log"
            );
            // The seed leaves no change log, so every entry is the step's own.
            for c in &changes {
                assert_eq!(c["actor"], "poller", "{name}/{fmt}: change-log actor");
            }
        }
    }
    Ok(())
}

#[test]
fn auto_sleep_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for (script, blob) in BLOBS {
        assert_eq!(
            g["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    Ok(())
}
