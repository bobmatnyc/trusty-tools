//! W1b: the `share_links.py` port against the frozen script's goldens.
//!
//! What: each case in `tests/fixtures/share/links_cases.json` seeds a temp
//! checkout (`root/`) and data dir (`data/`), runs one store operation, and
//! compares its result or `LinkError` text, the store bytes after and the
//! files left behind; temp paths compare as `<TMP>`.

use std::fs;
use std::path::Path;

use serde_json::Value;
use trusty_architect::share::links::LinkStore;
use trusty_architect::share::{ShareError, ShareJson};

fn mask(text: &str, tmp: &Path) -> String {
    let real = fs::canonicalize(tmp).expect("canonical tmp");
    text.replace(&*real.to_string_lossy(), "<TMP>")
        .replace(&*tmp.to_string_lossy(), "<TMP>")
}

fn listing(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.push(
                    p.strip_prefix(root)
                        .expect("under root")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn json_arg(v: &Value, tmp: &Path) -> ShareJson {
    let text = serde_json::to_string(v).expect("arg serializes");
    ShareJson::parse(&text.replace("<TMP>", &tmp.to_string_lossy())).expect("arg parses")
}

fn arg(op: &[Value], i: usize) -> &str {
    op[i].as_str().expect("string argument")
}

/// Runs one operation; `Ok` is the result as the generator recorded it.
fn apply(store: &LinkStore, op: &[Value], tmp: &Path) -> Result<Value, ShareError> {
    let strings = |v: Vec<ShareJson>, sorted: bool| -> Value {
        let texts = v
            .iter()
            .map(|r| if sorted { r.dumps_sorted() } else { r.dumps() });
        Value::Array(texts.map(Value::String).collect())
    };
    Ok(match arg(op, 0) {
        "get" => Value::String(store.get(arg(op, 1))?.dumps_sorted()),
        "load_links" => strings(store.load_links()?, true),
        "upsert" => Value::String(store.upsert(&json_arg(&op[1], tmp))?.dumps_sorted()),
        "update_target" => {
            let fields = json_arg(&op[4], tmp);
            let rec = store.update_target(arg(op, 1), arg(op, 2), arg(op, 3), &fields)?;
            Value::String(rec.dumps_sorted())
        }
        "set_master_commit" => {
            let commit = json_arg(&op[2], tmp);
            Value::String(store.set_master_commit(arg(op, 1), &commit)?.dumps_sorted())
        }
        "legacy_records" => strings(store.legacy_records()?, false),
        "import_legacy" => Value::Array(
            store
                .import_legacy()?
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
        "ensure" => Value::String(store.ensure(arg(op, 1))?.dumps_sorted()),
        "find" => store
            .find(&tmp.join(arg(op, 1)))?
            .map_or(Value::Null, Value::String),
        other => panic!("unknown op {other}"),
    })
}

#[test]
fn share_links_store_matches_python_goldens() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/share/links_cases.json");
    let cases: Value =
        serde_json::from_str(&fs::read_to_string(p).expect("fixture")).expect("JSON");
    let cases = cases.as_array().expect("case list");
    assert!(cases.len() >= 34, "every golden case is present");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let tmp = dir.path();
        for (rel, content) in case["before"].as_object().expect("before") {
            let f = tmp.join(rel);
            fs::create_dir_all(f.parent().expect("parent")).expect("mkdir");
            let text = content
                .as_str()
                .expect("text")
                .replace("<TMP>", &tmp.to_string_lossy());
            fs::write(&f, text).expect("seed");
        }
        let store = LinkStore::new(tmp.join("data"), tmp.join("root"), "tm-architect".into());
        let op = case["op"].as_array().expect("op");
        let (result, error) = match apply(&store, op, tmp) {
            Ok(v) => (v, Value::Null),
            Err(ShareError::Link(m)) => (Value::Null, Value::String(m)),
            Err(e) => panic!("{name}: unexpected failure {e:?}"),
        };
        let result: Value = serde_json::from_str(&mask(&result.to_string(), tmp)).expect("masked");
        assert_eq!(result, case["result"], "{name}: result");
        assert_eq!(error, case["error"], "{name}: LinkError text");
        let after = fs::read_to_string(tmp.join("data/share-links.jsonl"))
            .map_or(Value::Null, |t| Value::String(mask(&t, tmp)));
        assert_eq!(after, case["store_after"], "{name}: store bytes");
        let files: Vec<Value> = listing(tmp).into_iter().map(Value::String).collect();
        assert_eq!(
            Value::Array(files),
            case["files"],
            "{name}: files left behind"
        );
    }
}
