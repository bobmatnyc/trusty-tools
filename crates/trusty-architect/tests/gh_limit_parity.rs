//! #12294 C3: the gh cooldown stamp (`gh_limit.py` at freeze 2b2096bf06) and
//! the `gh-session-track` skip, against goldens recorded from the freeze by
//! `tests/fixtures/gh_limit/gen.py`.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::gh_limit::{skip_line, stamp_path};
use trusty_architect::gh_session_track::cli::{Options, run};

mod golden_source;

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gh_limit/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn gh_limit_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

#[test]
fn gh_limit_stamp_matches_the_freeze_goldens() {
    let g = golden();
    let now = g["now"].as_f64().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut failed = Vec::new();
    let cases = g["stamp"].as_array().unwrap();
    assert!(cases.len() >= 27, "every recorded case");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let path = tmp.path().join(format!("{name}.json"));
        if let Some(bytes) = case["bytes"].as_array() {
            let b: Vec<u8> = bytes.iter().map(|x| x.as_u64().unwrap() as u8).collect();
            std::fs::write(&path, b).unwrap();
        } else if let Some(text) = case["text"].as_str() {
            std::fs::write(&path, text).unwrap();
        }
        let got = match skip_line("gh-session-track", now, &path) {
            Ok(line) => serde_json::json!([line, null]),
            Err(e) => serde_json::json!([null, e.to_string()]),
        };
        if got != case["expect"] {
            failed.push(format!("{name}: got {got}, want {}", case["expect"]));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn gh_limit_stamp_path_matches_the_freeze_goldens() {
    let g = golden();
    let root = Path::new("/r");
    let mut failed = Vec::new();
    for case in g["paths"].as_array().unwrap() {
        let vars: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let env = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let got = stamp_path(root, &env)
            .to_string_lossy()
            .replacen("/r/", "$ROOT/", 1);
        if got != case["expect"].as_str().unwrap() {
            failed.push(format!(
                "{}: got {got}, want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A cooldown in force: one stderr line, exit 0, before the config is read.
#[test]
fn gh_session_track_skips_while_the_cooldown_holds() {
    let g = golden();
    let cli = &g["cli"];
    let co = tempfile::tempdir().unwrap();
    // No local/architect.json and no gh on PATH: a run past the skip would fail.
    let stamp = co.path().join("held.json");
    std::fs::write(&stamp, format!("{{\"until\": {}}}", cli["until"])).unwrap();
    let opts = Options {
        checkout: Some(co.path().to_path_buf()),
        environ: vec![
            (
                "GH_COOLDOWN_FILE".into(),
                stamp.to_string_lossy().into_owned(),
            ),
            ("PATH".into(), "/nonexistent".into()),
        ],
        clock: Arc::new(FakeClock::new(g["now"].as_f64().unwrap())),
    };
    let args: Vec<String> = cli["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    let out = run(&args, &opts);
    assert_eq!(
        (
            out.stdout.as_str(),
            out.stderr.as_str(),
            i64::from(out.code)
        ),
        (
            cli["stdout"].as_str().unwrap(),
            cli["stderr"].as_str().unwrap(),
            cli["rc"].as_i64().unwrap()
        )
    );
}

/// The default stamp sits in the checkout's inbox.
#[test]
fn gh_session_track_reads_the_default_stamp_in_the_inbox() {
    let co = tempfile::tempdir().unwrap();
    std::fs::create_dir(co.path().join("inbox")).unwrap();
    std::fs::write(co.path().join("inbox/gh-cooldown.json"), "{\"until\": NaN}").unwrap();
    let opts = Options {
        checkout: Some(co.path().to_path_buf()),
        environ: Vec::new(),
        clock: Arc::new(FakeClock::new(1_791_600_000.0)),
    };
    let out = run(&["--dry-run".to_owned()], &opts);
    assert_eq!(
        (out.stderr.as_str(), out.code),
        ("ValueError: Invalid value NaN (not a number)\n", 1)
    );
}
