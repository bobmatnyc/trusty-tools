//! #12298: `ledger_spec` replays the golden recorded from the frozen Architect `ledger_spec_check.py`.
//!
//! Why: the script's contract is its result lines, their order, the summary and the exit code;
//! owner ruling Q3 ports the script's own checks while the guards it runs stay Python.
//! What: `tests/fixtures/ledger_spec/gen.py` ran the frozen `main(args)`, with `run(spec, module)`
//! called on a SYNTHETIC spec and SYNTHETIC unittest modules, from the Architect scripts at freeze
//! `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07; the script's last content commit is
//! `65c507a0b2`, 2026-11-19). The module the real script loads, `test_ledger_spec.py` @ `65c507a0b2`
//! (stable), and the spec it reads, `docs/specs/SPEC-ARCHITECT-LEDGER.md` @ `65c507a0b2`, were
//! recorded by blob and never run or read. Through `test_ledger_spec.py` the real script reaches the
//! CHANGING `datg.py` @ `ae391108b3` (2026-12-07) and `il_dashboard_sync.py` @ `f300c69ccb`
//! (2026-12-07), and the stable `task_reconcile.py` @ `3c6b0d11c2`, `test_dashboard_tasks.py` @
//! `972caae44f` and `test_task_reconcile.py` @ `3c6b0d11c2`; none of them ran. Each case is rebuilt
//! here in a temp dir (`spec.md`, modules under `scripts/`) and the port runs with an environment of
//! `PATH` (this process's, for `python3`), `PYTHONUTF8=1` and `PYTHONDONTWRITEBYTECODE=1` only.
//! Compared per case: stdout bytes, exit code, whether stderr is empty (its text for the `cli-`
//! cases), and `run()`'s rows and stale names. Needs `python3` on the host.
//! Test: `ledger_spec_golden_replays_against_the_port`, `ledger_spec_golden_records_its_source`.
#![cfg(unix)]

mod golden_source;

use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::ledger_spec::run::Runner;
use trusty_architect::ledger_spec::{Context, check, render, run};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order (#12298).
const CASES: [&str; 21] = [
    "twelve-all-pass",
    "twelve-spec-order-shuffled",
    "suffix-id-and-duplicate",
    "no-test",
    "stale",
    "pass-fail-error-skip",
    "long-detail-cut",
    "detail-last-line",
    "failures-before-errors",
    "expected-failure-and-unexpected-success",
    "inherited-from-imported-base",
    "test-prints-to-stdout",
    "module-missing",
    "empty-spec-no-tests",
    "empty-spec-with-tests",
    "spec-line-shapes",
    "spec-missing",
    "import-crash",
    "cli-help",
    "cli-unknown-option",
    "cli-spec-without-value",
];

/// The frozen blobs the golden must name (`git rev-parse <commit>:scripts/<name>`).
const BLOBS: [(&str, &str); 2] = [
    (
        "ledger_spec_check.py",
        "69e5f32b5a6387185c941043c70b905ccb457df8",
    ),
    (
        "test_ledger_spec.py",
        "7da16cbe929674b35a15e9d11e24c502de3b338a",
    ),
];

/// The frozen spec the real script reads by default.
const VIEW: (&str, &str) = (
    "docs/specs/SPEC-ARCHITECT-LEDGER.md",
    "79df77c4253d8a0de03a442f7cd45e9aa786a090",
);

fn golden() -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ledger_spec/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// `run()`'s rows as the golden holds them: `[id, status, detail]`, the id as decimal text.
fn rows_of(v: &Value) -> Result<Vec<(String, String, String)>, E> {
    v.as_array()
        .ok_or("rows")?
        .iter()
        .map(|r| -> Result<(String, String, String), E> {
            Ok((
                r[0].as_u64().ok_or("row id")?.to_string(),
                text(&r[1], "row status")?.to_owned(),
                text(&r[2], "row detail")?.to_owned(),
            ))
        })
        .collect()
}

#[test]
fn ledger_spec_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("cases")?;
    // #12298: every case is pinned by name, so one dropped, filtered or added fails here.
    let names = cases
        .iter()
        .map(|c| c["name"].as_str().ok_or("name"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(names, CASES, "the golden's case set changed");
    let env = vec![
        ("PATH".to_owned(), std::env::var("PATH")?),
        ("PYTHONUTF8".to_owned(), "1".to_owned()),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
    ];
    for case in cases {
        let name = text(&case["name"], "name")?;
        let tmp = tempfile::tempdir()?;
        let spec = tmp.path().join("spec.md");
        let scripts = tmp.path().join("scripts");
        std::fs::create_dir_all(&scripts)?;
        if let Some(s) = case["spec"].as_str() {
            std::fs::write(&spec, s)?;
        }
        for (file, src) in case["modules"].as_object().ok_or("modules")? {
            std::fs::write(scripts.join(file), text(src, "module source")?)?;
        }
        let spec_text = spec.to_str().ok_or("temp path is not UTF-8")?;
        let args = case["args"]
            .as_array()
            .ok_or("args")?
            .iter()
            .map(|a| text(a, "arg").map(|a| a.replace("{spec}", spec_text)))
            .collect::<Result<Vec<_>, _>>()?;
        let module = text(&case["module"], "module")?;
        let got = run(&Context {
            args: &args,
            prog: "ledger_spec_check.py",
            checkout: tmp.path(),
            module,
            env: &env,
        });
        let stderr = String::from_utf8_lossy(&got.stderr);
        let want = text(&case["stdout"], "stdout")?;
        assert_eq!(
            String::from_utf8_lossy(&got.stdout),
            want,
            "{name}: stdout (stderr: {stderr})"
        );
        assert_eq!(got.stdout, want.as_bytes(), "{name}: stdout bytes");
        assert_eq!(
            Some(i64::from(got.code)),
            case["exit"].as_i64(),
            "{name}: exit"
        );
        assert_eq!(
            Some(got.stderr.is_empty()),
            case["stderr_empty"].as_bool(),
            "{name}: stderr empty ({stderr})"
        );
        if let Some(want_err) = case["stderr"].as_str() {
            assert_eq!(stderr, want_err, "{name}: stderr");
        }
        if case["rows"].is_null() {
            continue;
        }
        // #12298: run()'s return value, row by row, as the frozen run(spec, module) gave it.
        let report = check(
            &spec,
            &Runner {
                scripts_dir: &scripts,
                module,
                env: &env,
            },
        )
        .map_err(|e| format!("{name}: check: {e}"))?;
        let got_rows: Vec<(String, String, String)> = report
            .rows
            .iter()
            .map(|r| {
                (
                    r.id.to_string(),
                    r.status.as_str().to_owned(),
                    r.detail.clone(),
                )
            })
            .collect();
        assert_eq!(got_rows, rows_of(&case["rows"])?, "{name}: rows");
        let want_stale = case["stale"]
            .as_array()
            .ok_or("stale")?
            .iter()
            .map(|s| text(s, "stale name").map(str::to_owned))
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(report.stale, want_stale, "{name}: stale");
        let (lines, code) = render(&report);
        assert!(want.ends_with(&lines), "{name}: rendered lines");
        assert_eq!(
            Some(i64::from(code)),
            case["exit"].as_i64(),
            "{name}: render exit"
        );
    }
    Ok(())
}

#[test]
fn ledger_spec_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for (script, blob) in BLOBS {
        assert_eq!(
            g["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    assert_eq!(
        g["frozen_view"][VIEW.0].as_str(),
        Some(VIEW.1),
        "the spec is not recorded at its frozen blob"
    );
    Ok(())
}
