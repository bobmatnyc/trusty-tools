//! `id_headroom.verdict` against the 2b2096bf06 freeze goldens (#12294 C2).
//!
//! Each case of `tests/fixtures/headroom/golden.json` (recorded by `gen.py` there) is rebuilt in a
//! temp store and the port's `(ok, detail)` must equal the freeze's: the hard-margin and floor
//! boundaries, the retire pass lifting the floor, two failing prefixes, and the failure paths (a
//! missing root, an unreadable collection, a document that is not JSON, a root that is a file).
//! #12294 C4a: the same stores through `id_headroom.poll` (the `ids_low` alerts or the raised error).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::ids36;
use trusty_architect::sched::headroom::{poll, verdict};

mod golden_source;

#[test]
fn headroom_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

/// Each case's `ids_low` alerts, or the raised error line, must equal the freeze's.
#[test]
fn headroom_poll_matches_the_freeze_goldens() {
    let g = golden();
    let now = g["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    for case in g["cases"].as_array().unwrap() {
        let base = tempfile::tempdir().unwrap();
        let base_path = base.path().canonicalize().unwrap();
        let root = build(case, &base_path);
        let got = poll(&root, base_path.join("schemas"), &|_| None, now);
        unlock(&base_path);
        let r = root.to_string_lossy().into_owned();
        let got = match got {
            Ok(alerts) => {
                let text = serde_json::to_string(&alerts).unwrap().replace(&r, "$ROOT");
                json!({"alerts": serde_json::from_str::<Value>(&text).unwrap(), "raised": null})
            }
            Err(line) => json!({"alerts": [], "raised": line.replace(&r, "$ROOT")}),
        };
        if got != case["poll"] {
            failed.push(format!(
                "{}: got {got}, want {}",
                case["name"], case["poll"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/headroom/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("golden JSON")
}

fn doc(kind: &str) -> String {
    let (old, new) = ("2026-09-10T00:00:00Z", "2026-10-01T00:00:00Z");
    if kind == "done" {
        format!(
            r#"{{"status": "done", "done_at": "{old}", "created": "{old}", "updated": "{old}", "version": 1}}"#
        )
    } else {
        format!(r#"{{"status": "open", "created": "{new}", "updated": "{new}", "version": 1}}"#)
    }
}

/// Builds `case` under `base` as `gen.py` does; the store root.
fn build(case: &Value, base: &Path) -> std::path::PathBuf {
    let root = base.join("oq");
    match case["root"].as_str().unwrap_or("store") {
        "file" => {
            std::fs::write(&root, "x").unwrap();
            return root;
        }
        "missing" => return root,
        _ => std::fs::create_dir_all(&root).unwrap(),
    }
    for run in case["fill"].as_array().into_iter().flatten() {
        let (prefix, kind) = (run[0].as_str().unwrap(), run[3].as_str().unwrap());
        let items = root.join("items");
        std::fs::create_dir_all(&items).unwrap();
        for n in run[1].as_i64().unwrap()..=run[2].as_i64().unwrap() {
            let id = format!("{prefix}{}", ids36::enc(n).unwrap());
            std::fs::write(items.join(format!("{id}.json")), doc(kind)).unwrap();
        }
    }
    for (rel, spec) in case["files"].as_object().into_iter().flatten() {
        let p = root.join(rel);
        match spec {
            Value::Object(o) => {
                std::fs::create_dir_all(&p).unwrap();
                let mode = o.get("mode").and_then(Value::as_u64).unwrap_or(0o755) as u32;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            text => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, text.as_str().unwrap()).unwrap();
            }
        }
    }
    root
}

/// Restores every directory's mode so the temp dir can be removed.
fn unlock(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            unlock(&p);
        }
    }
}

#[test]
fn headroom_verdict_matches_the_freeze_goldens() {
    let g = golden();
    assert_eq!(
        g["source"]["commit"].as_str().map(str::len),
        Some(40),
        "full freeze sha"
    );
    let now = g["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 13, "every recorded case");
    for case in cases {
        let base = tempfile::tempdir().unwrap();
        let base_path = base.path().canonicalize().unwrap();
        let root = build(case, &base_path);
        let (ok, detail) = verdict(&root, base_path.join("schemas"), &|_| None, now);
        unlock(&base_path);
        let detail = detail.replace(&root.to_string_lossy().into_owned(), "$ROOT");
        let want = (
            case["expect"][0].as_bool().unwrap(),
            case["expect"][1].as_str().unwrap(),
        );
        if (ok, detail.as_str()) != want {
            failed.push(format!(
                "{}: got ({ok}, {detail:?}), want {want:?}",
                case["name"]
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
