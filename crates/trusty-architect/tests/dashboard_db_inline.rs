//! #12294 C3: `dashboard-db.py`'s owner-item check (`check_inline_command`)
//! and title and description rule (`check_item_text`, the `item-text-*` cases)
//! on create, set, update and batch, against goldens recorded by running the
//! script at freeze 8f07e79e0f (`tests/fixtures/dashboard-db-inline/gen.py`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{Kick, Options, run};

mod golden_source;

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dashboard-db-inline/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn dashboard_db_inline_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

/// One step as the golden records it: rc, stderr, and stdout on a failure.
fn step(tmp: &Path, argv: &[String], stdin: &str) -> Value {
    let t = tmp.to_string_lossy().into_owned();
    let vars = [("HOME", t.clone()), ("PATH", "/usr/bin:/bin".to_owned())];
    let env = move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let kick: Kick = Arc::new(|| Ok(()));
    let opts = Options {
        checkout: tmp.to_path_buf(),
        cwd: tmp.to_path_buf(),
        env: &env,
        clock: Arc::new(FakeClock::new(1_791_600_000.0)),
        datg: "datg".into(),
        kick,
        kick_timeout: Duration::from_secs(5),
    };
    let mut args = vec!["--root".to_owned(), format!("{t}/oq")];
    args.extend_from_slice(argv);
    let out = run(&args, &mut stdin.as_bytes(), &opts);
    let mut rec = json!({"rc": out.code, "stderr": out.stderr.replace(&t, "$TMP")});
    if out.code != 0 {
        rec["stdout"] = json!(out.stdout.replace(&t, "$TMP"));
    }
    rec
}

#[test]
fn dashboard_db_inline_command_matches_the_freeze_goldens() {
    let g = golden();
    let mut failed = Vec::new();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 15, "every recorded case");
    for case in cases {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut got = Vec::new();
        for s in case["steps"].as_array().unwrap() {
            let (argv, stdin) = match s {
                Value::Array(a) => (a, ""),
                _ => (s["argv"].as_array().unwrap(), s["stdin"].as_str().unwrap()),
            };
            let argv: Vec<String> = argv
                .iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect();
            got.push(step(&root, &argv, stdin));
        }
        let got = Value::Array(got);
        if got != case["expect"] {
            failed.push(format!(
                "{}: got {got}\n want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
