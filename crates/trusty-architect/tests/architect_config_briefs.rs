//! #12294 C3: `briefs_archive_root` of `architect_config.py` (freeze 2b2096bf06)
//! against goldens recorded from the freeze by
//! `tests/fixtures/architect_config_briefs/gen.py`.

use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::architect_config::{briefs_archive_root, load};

mod golden_source;

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/architect_config_briefs/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn architect_config_briefs_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

#[test]
fn briefs_archive_root_matches_the_freeze_goldens() {
    let g = golden();
    let mut failed = Vec::new();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 14, "every recorded case");
    for case in cases {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        if let Some(text) = case["file"].as_str() {
            std::fs::create_dir(root.join("local")).unwrap();
            std::fs::write(root.join("local/architect.json"), text).unwrap();
        }
        let mut vars: Vec<(String, String)> = Vec::new();
        for src in [&g["base_env"], &case["env"]] {
            for (k, v) in src.as_object().into_iter().flatten() {
                vars.retain(|(n, _)| n != k);
                vars.push((k.clone(), v.as_str().unwrap().to_owned()));
            }
        }
        let env = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let r = root.to_string_lossy().into_owned();
        let got = match (briefs_archive_root(&root, &env), load(&root, &env)) {
            (Ok(b), Ok(c)) => json!({"briefs_archive_root": b, "unknown": c.unknown}),
            (Err(a), Err(b)) if a == b => json!({"error": a.0.replace(&r, "$ROOT")}),
            (a, b) => json!({"mismatch": format!("{a:?} / {:?}", b.map(|c| c.unknown))}),
        };
        if got != case["expect"] {
            failed.push(format!(
                "{}: got {got}, want {}",
                case["name"], case["expect"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
