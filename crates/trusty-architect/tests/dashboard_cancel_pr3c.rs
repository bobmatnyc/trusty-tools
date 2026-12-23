//! `POST /api/build/cancel` through `Dashboard::handle` over the production
//! `LiveViews` (#12717 PR3c-1).
//!
//! Why: until PR3c-1 the cancel answered 403 to every request, a valid token
//! too. It now runs the CSRF guard, then `build::cancel_reply` over the live
//! Build view and `gh run cancel`, and must answer the Python goldens
//! (`tests/fixtures/build/cancel`), write its audit row before it answers,
//! and fail closed.
//! What: the Build view reads one seeded repo (`org-a/alpha`) from a fresh
//! `build-repos.json` (run 11 in progress, run 12 finished), found through a
//! fake tmux and git. `gh` is a fake script on `PATH` that logs its argv and
//! fails while a `fail` marker exists; the real `gh` is never reached.
//! This file holds one test on purpose: it sets `PATH`, which is process
//! state, and an integration test file is its own process.

mod exec_stub;
mod live_views_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use live_views_support::{build_sources, live, options, serve_tree, sources};
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::build::refresh::CmdOut;
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, Views};

const NOW: f64 = 1_795_784_400.0;
const TS: &str = "2026-11-27T13:00:00Z";
const ORIGIN: &str = "http://127.0.0.1:7890";
const GH: &str = "#!/bin/sh\nd=${0%/*}\necho \"$*\" >> \"$d/calls.log\"\n\
if [ -e \"$d/fail\" ]; then exit 1; fi\n\
echo 'Request to cancel workflow submitted.'\n";

fn run(id: u32, status: &str, conclusion: &str) -> Value {
    serde_json::json!({
        "databaseId": id, "displayTitle": format!("t{id}"), "status": status,
        "conclusion": conclusion, "headBranch": "feat/x", "headSha": "s0", "event": "push",
        "createdAt": "2026-11-27T12:00:00Z", "startedAt": "2026-11-27T12:00:00Z",
        "updatedAt": "2026-11-27T12:30:00Z", "url": format!("https://example.invalid/r/{id}"),
        "workflowName": "CI"
    })
}

struct Rig {
    _dir: tempfile::TempDir,
    inbox: PathBuf,
    dash: Dashboard,
}

/// A fresh dashboard; `gh` (in `bin`) forgets its calls and its fail marker.
fn rig(bin: &Path) -> Rig {
    let _ = std::fs::remove_file(bin.join("calls.log"));
    let _ = std::fs::remove_file(bin.join("fail"));
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tree = serve_tree(&root);
    let cache = root.join("cache");
    std::fs::create_dir_all(&cache).expect("cache");
    let runs = vec![run(11, "in_progress", ""), run(12, "completed", "failure")];
    let extra = serde_json::json!({"prs_at": NOW, "jobs": {}, "releases": [], "errors": []});
    let seed = serde_json::json!({"schema": 2, "repos": {"org-a/alpha": [NOW, runs, [], extra]}});
    std::fs::write(cache.join("build-repos.json"), seed.to_string()).expect("seed");
    let inbox = root.join("inbox");
    std::fs::create_dir_all(&inbox).expect("inbox");
    std::fs::create_dir_all(root.join("il")).expect("il");
    let mut src = sources(&root);
    src.clock = Arc::new(FakeClock::new(NOW));
    src.build = build_sources();
    src.build.run = Arc::new(|argv: &[String]| {
        let out = match argv.first().map(String::as_str) {
            Some("tmux") => "tm-alpha\t/repos/alpha\n",
            Some("git") => "https://github.com/org-a/alpha.git\n",
            _ => return Err("unexpected command".to_owned()),
        };
        Ok(CmdOut {
            code: 0,
            stdout: out.to_owned(),
            stderr: String::new(),
        })
    });
    let mut opts = options(
        &tree,
        vec![("architect".into(), tree.clone())],
        inbox.clone(),
    );
    opts.viz_cache_dir = Some(cache);
    opts.clock = Arc::new(FakeClock::new(NOW));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    Rig {
        _dir: dir,
        inbox,
        dash,
    }
}

fn post(dash: &Dashboard, body: &str, token: Option<&str>, origin: &str) -> (u16, String) {
    let mut headers: Vec<(String, String)> = [
        ("Host", "127.0.0.1:7890"),
        ("Origin", origin),
        ("Content-Type", "application/json"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    headers.push(("Content-Length".into(), body.len().to_string()));
    if let Some(t) = token {
        headers.push(("X-Dash-Secrets-CSRF".into(), t.to_owned()));
    }
    let req = DashRequest {
        method: "POST".into(),
        target: "/api/build/cancel".into(),
        headers,
    };
    let resp = dash.handle(req, body.as_bytes().to_vec());
    (
        resp.status,
        String::from_utf8_lossy(&resp.body).into_owned(),
    )
}

fn token(dash: &Dashboard) -> String {
    let req = DashRequest {
        method: "POST".into(),
        target: "/api/projects/session".into(),
        headers: [
            ("Host", "127.0.0.1:7890"),
            ("Origin", ORIGIN),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect(),
    };
    let resp = dash.handle(req, b"{}".to_vec());
    let v: Value = serde_json::from_slice(&resp.body).expect("session JSON");
    v["csrf"].as_str().expect("csrf").to_owned()
}

/// Every file under `dir`, by path, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.map(|e| e.expect("entry")) {
            let p = e.path();
            if e.file_type().expect("type").is_dir() {
                todo.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).expect("read"));
            }
        }
    }
    out
}

fn golden() -> BTreeMap<String, Value> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build/cancel");
    let cases: Value =
        serde_json::from_str(&std::fs::read_to_string(p.join("cases.json")).expect("cases"))
            .expect("cases JSON");
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(p.join("expected.json")).expect("want"))
            .expect("expected JSON");
    cases["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .zip(want.as_array().expect("expected"))
        .map(|(c, w)| {
            let mut w = w.clone();
            w["request"] = c["body"].clone();
            (c["name"].as_str().expect("name").to_owned(), w)
        })
        .collect()
}

/// The audit log's lines, with this rig's `ts` and `who` as the goldens write them.
fn audit(inbox: &Path) -> Vec<String> {
    std::fs::read_to_string(inbox.join("build-cancels.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.replace(TS, "<TS>").replace(ORIGIN, "http://127.0.0.1:1"))
        .collect()
}

fn gh_calls(bin: &Path) -> String {
    std::fs::read_to_string(bin.join("calls.log")).unwrap_or_default()
}

/// Why: the cancel must match the Python route on the live server: the
/// guard, the goldens' status, body and audit row, and fail closed when
/// the audit row or the lookup cannot be had.
/// What: each refused request (no token, a foreign Origin, a body that is
/// not an object) leaves the inbox and gh untouched; the golden cells
/// `bad-repo`, `bad-id`, `cancelled`, `unknown`, `gh-fails` answer the
/// golden body and audit row; a finished run is 409; an audit file that
/// cannot be appended is a fixed 500 after gh ran; a lookup that fails is a
/// fixed 500 with no gh call and no audit row.
/// Test: this one.
#[test]
fn build_cancel_through_the_live_server() {
    let gh = tempfile::tempdir().expect("gh dir");
    let bin = std::fs::canonicalize(gh.path()).expect("canonical gh dir");
    exec_stub::write_executable(&bin.join("gh"), GH).expect("fake gh");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    // SAFETY: this test is the only one in its process, and no other
    // thread reads the environment while `PATH` changes.
    unsafe { std::env::set_var("PATH", path) };

    // Refusals: no file changes and gh never runs.
    let r = rig(&bin);
    let t = token(&r.dash);
    let before = snapshot(&r.inbox);
    let body = r#"{"repo": "org-a/alpha", "id": "11"}"#;
    let stale =
        r#"{"error": "CSRF token missing or stale; reload the page", "code": "permission_denied"}"#;
    assert_eq!(post(&r.dash, body, None, ORIGIN), (403, stale.to_owned()));
    let foreign = post(&r.dash, body, Some(&t), "https://evil.example");
    assert_eq!(foreign.0, 403, "{}", foreign.1);
    let not_object = r#"{"error": "request body must be a JSON object", "code": "bad_request"}"#;
    assert_eq!(
        post(&r.dash, "[1]", Some(&t), ORIGIN),
        (400, not_object.to_owned())
    );
    assert_eq!(
        snapshot(&r.inbox),
        before,
        "a refused cancel changed the inbox"
    );
    assert_eq!(gh_calls(&bin), "", "a refused cancel ran gh");

    // The golden cells.
    let g = golden();
    for name in ["bad-repo", "bad-id", "unknown", "cancelled", "gh-fails"] {
        let r = rig(&bin);
        let t = token(&r.dash);
        if name == "gh-fails" {
            std::fs::write(bin.join("fail"), "").expect("marker");
        }
        let want = &g[name];
        let (status, text) = post(&r.dash, &want["request"].to_string(), Some(&t), ORIGIN);
        assert_eq!(
            u64::from(status),
            want["status"].as_u64().expect("status"),
            "{name}: {text}"
        );
        assert_eq!(text, want["body"].as_str().expect("body"), "{name}");
        let rows: Vec<String> = want["audit"]
            .as_array()
            .expect("audit")
            .iter()
            .map(|a| a.as_str().expect("row").to_owned())
            .collect();
        assert_eq!(audit(&r.inbox), rows, "{name}: audit rows");
        let ran = matches!(name, "cancelled" | "gh-fails");
        let calls = if ran {
            "run cancel 11 -R org-a/alpha\n"
        } else {
            ""
        };
        assert_eq!(gh_calls(&bin), calls, "{name}: gh calls");
    }

    // A finished run: 409 and a refused row, no gh call.
    let r = rig(&bin);
    let t = token(&r.dash);
    let (status, text) = post(
        &r.dash,
        r#"{"repo": "org-a/alpha", "id": "12"}"#,
        Some(&t),
        ORIGIN,
    );
    assert_eq!(status, 409, "{text}");
    assert_eq!(
        text,
        r#"{"error": "run is fail; only queued or running runs can be cancelled", "code": "conflict"}"#
    );
    assert_eq!(audit(&r.inbox).len(), 1, "one refused row");
    assert_eq!(gh_calls(&bin), "");

    // The audit row cannot be written: a fixed 500, never the success.
    let r = rig(&bin);
    let t = token(&r.dash);
    std::fs::create_dir(r.inbox.join("build-cancels.jsonl")).expect("a directory in its place");
    let (status, text) = post(&r.dash, body, Some(&t), ORIGIN);
    assert_eq!(
        (status, text.as_str()),
        (
            500,
            r#"{"error": "cancel audit row not written", "code": "cancel_audit_failed"}"#
        )
    );

    // The lookup fails: a fixed 500, no gh call, no audit row.
    let r = rig(&bin);
    let t = token(&r.dash);
    std::fs::create_dir(r.inbox.join("alerts.jsonl")).expect("a directory in its place");
    let (status, text) = post(&r.dash, body, Some(&t), ORIGIN);
    assert_eq!(
        (status, text.as_str()),
        (
            500,
            r#"{"error": "build view lookup failed", "code": "build_lookup_failed"}"#
        )
    );
    assert_eq!(gh_calls(&bin), "");
    assert!(
        !r.inbox.join("build-cancels.jsonl").exists(),
        "an audit row was written"
    );
}
