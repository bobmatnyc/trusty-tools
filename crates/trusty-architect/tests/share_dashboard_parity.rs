//! W3g (#12296): the `dashboard_share.py` route port against the frozen script's goldens.
//!
//! What: each case in `tests/fixtures/share/dashboard_share_cases.json` seeds
//! a temp tree (projects, inbox, share log, a dir-format dashboard store),
//! calls `share::dashboard::handle` with the case's method, query, body and
//! recorded guard result, and compares the status, the JSON body and every
//! file left behind with what the script's handler did. The path check is
//! the generator's `_resolve` stand-in (`resolve_doc` belongs to the
//! dashboard server port).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_architect::dashboard::{Format, Store};
use trusty_architect::share::dashboard::{Request, Route, handle};

const NOW: &str = "2026-11-01T12:00:00Z";

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/share")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).expect("fixture readable"))
        .expect("fixture is JSON")
}

fn snapshot(root: &Path, tmp: &str) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, tmp: &str, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, tmp, out);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                let text =
                    String::from_utf8_lossy(&fs::read(&p).expect("read")).replace(tmp, "<TMP>");
                out.insert(rel.to_string_lossy().into_owned(), text);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, tmp, &mut out);
    out
}

/// The generator's `Handler._resolve`.
fn resolver(root: PathBuf) -> impl Fn(&str, &str) -> Option<PathBuf> {
    move |project: &str, path: &str| {
        let segs: Vec<&str> = path.split('/').collect();
        if segs.iter().any(|s| ["", ".", ".."].contains(s))
            || !segs.last().is_some_and(|s| s.ends_with(".md"))
        {
            return None;
        }
        let mut p = root.join("projects").join(project);
        p.extend(&segs);
        p.is_file().then_some(p)
    }
}

#[test]
fn share_dashboard_matches_python_goldens() {
    let cases = fixture("dashboard_share_cases.json");
    let cases = cases.as_array().expect("case list");
    assert!(cases.len() >= 22, "every golden case is present");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonical tmp");
        let tmp = root.to_string_lossy().into_owned();
        for (rel, content) in case["before"].as_object().expect("before") {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(&p, content.as_str().expect("text").replace("<TMP>", &tmp)).expect("seed");
        }
        let store = Store::new(root.join("q"), Format::Dir);
        let resolve = resolver(root.clone());
        let now = || NOW.to_owned();
        let hex8 = || "0a1b2c3d".to_owned();
        let inbox = root.join("inbox");
        let log = root.join("share-log.jsonl");
        let route = Route {
            mode: case["mode"].as_str().expect("mode"),
            inbox: &inbox,
            log: &log,
            store: &store,
            resolve: &resolve,
            now: &now,
            hex8: &hex8,
        };
        let parts: Vec<&str> = case["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .map(|p| p.as_str().expect("part"))
            .collect();
        let req = Request {
            method: case["method"].as_str().expect("method"),
            parts: &parts,
            query: case["query"].as_str().expect("query"),
            body: case["body"].as_str().expect("body").as_bytes(),
        };
        let guard = case["guard"].as_array().map(|g| {
            (
                u16::try_from(g[0].as_u64().expect("status")).expect("u16"),
                g[1].as_str().expect("code").to_owned(),
                g[2].as_str().expect("message").to_owned(),
            )
        });
        let reply = handle(&route, &req, || guard);
        assert_eq!(
            u64::from(reply.status),
            case["status"].as_u64().expect("status"),
            "{name}: status"
        );
        assert_eq!(
            reply.body.replace(&tmp, "<TMP>"),
            case["reply"].as_str().expect("reply"),
            "{name}: body"
        );
        assert_eq!(reply.log, None, "{name}: no internal error");
        let want: BTreeMap<String, String> = case["after"]
            .as_object()
            .expect("after")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("text").to_owned()))
            .collect();
        assert_eq!(snapshot(&root, &tmp), want, "{name}: files after");
    }
}
