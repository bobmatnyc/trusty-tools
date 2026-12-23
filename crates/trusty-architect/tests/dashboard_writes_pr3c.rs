//! The share and media-archive writes PR3c-1 serves (#12717): `GET`/`POST
//! /api/share` and `POST /api/media-archive/<id>`, each through
//! `Dashboard::handle` over the production `LiveViews`.
//!
//! Why: both routes answered 404 until PR3c-1. Each must answer the Python
//! contract (the share goldens in `tests/fixtures/share`, the media archive
//! of `dashboard_media.archive_media`), and a refused or failed request
//! must leave every file byte-identical.
//! What: the share goldens run through the live server with this
//! instance's CSRF token (the recorded guard refusal is the request without
//! one); the store, inbox, share log and project root are the golden's,
//! the request id is normalized. The media archive runs over a dir store
//! holding one `media` document and a project with one diagram. Every state
//! is synthetic.

mod live_views_support;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use live_views_support::{live, options, serve_tree, sources, write_store};
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, ServeOptions, Views};
use trusty_architect::il::Json;

const HOST: &str = "127.0.0.1:7890";
const ORIGIN: &str = "http://127.0.0.1:7890";
/// 2026-11-01T12:00:00Z, the share goldens' `NOW`.
const SHARE_NOW: f64 = 1_793_534_400.0;
/// 2026-11-27T13:00:00Z.
const NOW: f64 = 1_795_784_400.0;

/// One request; `token` goes in the CSRF header, `origin` in `Origin`.
fn send(
    dash: &Dashboard,
    method: &str,
    target: &str,
    body: &str,
    token: Option<&str>,
    origin: Option<&str>,
) -> (u16, String) {
    let mut headers: Vec<(String, String)> = vec![("Host".into(), HOST.into())];
    if let Some(o) = origin {
        headers.push(("Origin".into(), o.into()));
    }
    if method == "POST" {
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("Content-Length".into(), body.len().to_string()));
    }
    if let Some(t) = token {
        headers.push(("X-Dash-Secrets-CSRF".into(), t.into()));
    }
    let req = DashRequest {
        method: method.into(),
        target: target.into(),
        headers,
    };
    let resp = dash.handle(req, body.as_bytes().to_vec());
    (
        resp.status,
        String::from_utf8_lossy(&resp.body).into_owned(),
    )
}

/// `POST /api/projects/session`: this instance's token.
fn token(dash: &Dashboard) -> String {
    let (status, text) = send(
        dash,
        "POST",
        "/api/projects/session",
        "{}",
        None,
        Some(ORIGIN),
    );
    assert_eq!(status, 200, "{text}");
    let v: Value = serde_json::from_str(&text).expect("session JSON");
    v["csrf"].as_str().expect("csrf").to_owned()
}

/// Every file under `root`, by relative path, with its bytes as text.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.map(|e| e.expect("entry")) {
            let p = e.path();
            if e.file_type().expect("type").is_dir() {
                todo.push(p);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                let text = String::from_utf8_lossy(&std::fs::read(&p).expect("read")).into_owned();
                out.insert(rel.to_string_lossy().into_owned(), text);
            }
        }
    }
    out
}

/// Every `"sr<8 hex>"` request id as the goldens' `"sr0a1b2c3d"`.
fn norm_ids(t: &str) -> String {
    let b = t.as_bytes();
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    while i < b.len() {
        let id = b.get(i..i + 12).filter(|w| {
            w.starts_with(b"\"sr") && w[11] == b'"' && w[3..11].iter().all(u8::is_ascii_hexdigit)
        });
        if id.is_some() {
            out.push_str("\"sr0a1b2c3d\"");
            i += 12;
        } else {
            out.push(char::from(b[i]));
            i += 1;
        }
    }
    out
}

fn share_cases() -> Vec<Value> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/share/dashboard_share_cases.json");
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("fixture")).expect("JSON");
    v.as_array().expect("cases").clone()
}

/// A share rig: the golden's files under `root`, `q/` the store root,
/// `proj-a` the one project, `SHARE_LOG` the golden's log.
struct ShareRig {
    _dir: tempfile::TempDir,
    _side: tempfile::TempDir,
    root: PathBuf,
    dash: Dashboard,
}

fn share_rig(before: &Value, mode: &str) -> ShareRig {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tmp = root.to_string_lossy().into_owned();
    for (rel, content) in before.as_object().expect("before") {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        let text = content.as_str().expect("text").replace("<TMP>", &tmp);
        std::fs::write(&p, text).expect("seed");
    }
    for d in ["q", "inbox", "projects/proj-a"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    let side = tempfile::tempdir().expect("tree dir");
    let tree = serve_tree(side.path());
    let projects = vec![("proj-a".to_owned(), root.join("projects/proj-a"))];
    let mut opts: ServeOptions = options(&tree, projects, root.join("inbox"));
    opts.store_root = root.join("q");
    for (k, v) in &mut opts.config {
        if k == "mode" {
            *v = mode.to_owned();
        }
    }
    let mut src = sources(&side.path().join("src"));
    src.clock = Arc::new(FakeClock::new(SHARE_NOW));
    let log = root.join("share-log.jsonl").to_string_lossy().into_owned();
    src.env = Arc::new(move |k: &str| (k == "SHARE_LOG").then(|| log.clone()));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    ShareRig {
        _dir: dir,
        _side: side,
        root,
        dash,
    }
}

/// The files the share route owns: the inbox, the projects and the log.
fn share_files(snap: BTreeMap<String, String>, tmp: &str) -> BTreeMap<String, String> {
    snap.into_iter()
        .filter(|(k, _)| {
            k.starts_with("inbox/") || k.starts_with("projects/") || k == "share-log.jsonl"
        })
        .map(|(k, v)| (k, norm_ids(&v.replace(tmp, "<TMP>"))))
        .collect()
}

/// Why: the share route on the live server must answer each Python golden
/// cell: status, body and the files it leaves.
/// What: each case's files seeded, its request sent (a write with this
/// instance's token; the recorded guard refusal as a request without one,
/// which answers the Rust guard's message), then the status, the body
/// (request id normalized) and the inbox, project and log files compared.
/// Test: this one.
#[test]
fn share_matches_the_python_goldens_through_the_live_server() {
    let cases = share_cases();
    assert!(cases.len() >= 22, "every golden case is present");
    for case in &cases {
        let name = case["name"].as_str().expect("name");
        let rig = share_rig(&case["before"], case["mode"].as_str().expect("mode"));
        let tmp = rig.root.to_string_lossy().into_owned();
        let method = case["method"].as_str().expect("method");
        let mut target = String::from("/api/share");
        for p in case["parts"].as_array().expect("parts") {
            target.push('/');
            target.push_str(p.as_str().expect("part"));
        }
        let query = case["query"].as_str().expect("query");
        if !query.is_empty() {
            target = format!("{target}?{query}");
        }
        let refused = case["guard"].is_array();
        let tok = (method == "POST" && !refused).then(|| token(&rig.dash));
        let origin = (method == "POST").then_some(ORIGIN);
        let body = case["body"].as_str().expect("body");
        let (status, text) = send(&rig.dash, method, &target, body, tok.as_deref(), origin);
        if refused {
            assert_eq!(status, 403, "{name}");
            assert_eq!(
                text,
                r#"{"error": "CSRF token missing or stale; reload the page", "code": "permission_denied"}"#,
                "{name}: the guard's own message"
            );
        } else {
            assert_eq!(
                u64::from(status),
                case["status"].as_u64().expect("status"),
                "{name}: {text}"
            );
            if method != "HEAD" {
                assert_eq!(
                    norm_ids(&text.replace(&tmp, "<TMP>")),
                    case["reply"].as_str().expect("reply"),
                    "{name}: body"
                );
            }
        }
        let want: BTreeMap<String, String> = case["after"]
            .as_object()
            .expect("after")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("text").to_owned()))
            .collect();
        let want = share_files(want, "<TMP>");
        assert_eq!(
            share_files(snapshot(&rig.root), &tmp),
            want,
            "{name}: files after"
        );
    }
}

/// Why: a refused share write must change nothing (Fail-Open Check).
/// What: a request with no token, with a foreign Origin, with a stale
/// token and with a form Content-Type each answer 403 or 415 and leave
/// every file under the root, the store included, byte-identical.
/// Test: this one.
#[test]
fn share_refusals_leave_every_file_unchanged() {
    let case = share_cases()
        .into_iter()
        .find(|c| c["name"] == "post-slack-new")
        .expect("the case");
    let rig = share_rig(&case["before"], "architect");
    let before = snapshot(&rig.root);
    let body = r#"{"project": "proj-a", "path": "docs/plain.md", "target": "slack"}"#;
    let t = token(&rig.dash);
    let cases: [(Option<&str>, &str, u16); 3] = [
        (None, ORIGIN, 403),
        (Some(t.as_str()), "https://evil.example", 403),
        (Some("stale"), ORIGIN, 403),
    ];
    for (tok, origin, want) in cases {
        let (status, text) = send(&rig.dash, "POST", "/api/share", body, tok, Some(origin));
        assert_eq!(status, want, "{origin}: {text}");
        assert_eq!(snapshot(&rig.root), before, "{origin}: a file changed");
    }
    let req = DashRequest {
        method: "POST".into(),
        target: "/api/share".into(),
        headers: [
            ("Host", HOST),
            ("Origin", ORIGIN),
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("X-Dash-Secrets-CSRF", t.as_str()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .chain([("Content-Length".to_owned(), body.len().to_string())])
        .collect(),
    };
    let resp = rig.dash.handle(req, body.as_bytes().to_vec());
    assert_eq!(resp.status, 415);
    assert_eq!(snapshot(&rig.root), before, "form body: a file changed");
}

/// Why: a store failure must refuse the share, never queue it.
/// What: `meta/settings` that is not JSON makes the Notion parent check
/// fail: a fixed 500 body, and no request is queued.
/// Test: this one.
#[test]
fn share_store_error_is_a_fixed_500() {
    let case = share_cases()
        .into_iter()
        .find(|c| c["name"] == "post-notion-ok")
        .expect("the case");
    let rig = share_rig(&case["before"], "architect");
    std::fs::write(rig.root.join("q/meta/settings.json"), "{").expect("break settings");
    let before = snapshot(&rig.root);
    let t = token(&rig.dash);
    let body = r#"{"project": "proj-a", "path": "docs/a.md", "target": "notion"}"#;
    let (status, text) = send(
        &rig.dash,
        "POST",
        "/api/share",
        body,
        Some(&t),
        Some(ORIGIN),
    );
    assert_eq!(
        (status, text.as_str()),
        (500, r#"{"error": "internal error", "code": "internal"}"#)
    );
    assert_eq!(snapshot(&rig.root), before, "a file changed");
    assert!(!rig.root.join("inbox/share-requests.jsonl").exists());
}

/// A media rig: one project with `docs/d.svg` and the `media` document
/// `B0001` naming it, in the serve tree's dir store.
struct MediaRig {
    _dir: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    store: PathBuf,
    dash: Dashboard,
}

fn media_rig() -> MediaRig {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tree = serve_tree(&root);
    let project = root.join("proj-a");
    std::fs::create_dir_all(project.join("docs")).expect("docs");
    std::fs::write(project.join("docs/d.svg"), "<svg/>").expect("diagram");
    let store = tree.join("store");
    let doc = r#"{"media": [{"id": "B0001", "version": 1,
        "data": {"project": "proj-a", "path": "docs/d.svg", "status": "open"}}]}"#;
    write_store(&store, &Json::parse(doc).expect("doc JSON"));
    let projects = vec![("proj-a".to_owned(), project.clone())];
    let opts = options(&tree, projects, root.join("inbox"));
    let mut src = sources(&root);
    src.clock = Arc::new(FakeClock::new(NOW));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    MediaRig {
        _dir: dir,
        root,
        project,
        store,
        dash,
    }
}

/// Why: the media pane's Archive button must move the file and free the id,
/// as `dashboard_media.archive_media` does.
/// What: `POST /api/media-archive/B0001` (Origin checked, no token) answers
/// `{id, project, path, archived_to}`, the file sits in `docs/archive/`,
/// and the `media` document is gone. A second item under the same name
/// gets the `-<stamp>` suffix.
/// Test: this one.
#[test]
fn media_archive_moves_the_file_and_frees_the_id() {
    let r = media_rig();
    let (status, text) = send(
        &r.dash,
        "POST",
        "/api/media-archive/B0001",
        "{}",
        None,
        Some(ORIGIN),
    );
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        text,
        r#"{"id": "B0001", "project": "proj-a", "path": "docs/d.svg", "archived_to": "docs/archive/d.svg"}"#
    );
    assert!(!r.project.join("docs/d.svg").exists(), "the file stayed");
    assert_eq!(
        std::fs::read_to_string(r.project.join("docs/archive/d.svg")).expect("archived"),
        "<svg/>"
    );
    assert!(
        !r.store.join("media/B0001.json").exists(),
        "the id is still taken"
    );

    // A name clash: the stamp of the views' clock, as `_stamp()`.
    let r = media_rig();
    std::fs::create_dir_all(r.project.join("docs/archive")).expect("archive");
    std::fs::write(r.project.join("docs/archive/d.svg"), "old").expect("older copy");
    let (status, text) = send(
        &r.dash,
        "POST",
        "/api/media-archive/B0001",
        "{}",
        None,
        Some(ORIGIN),
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.ends_with(r#""archived_to": "docs/archive/d-20261127T130000Z.svg"}"#),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(r.project.join("docs/archive/d.svg")).expect("older copy"),
        "old",
        "the older copy was overwritten"
    );
}

/// Why: every refused or failed archive must leave the files as they were.
/// What: a foreign Origin (403) and an unknown id (the store's 404) leave
/// every file byte-identical; a store delete that fails (the media
/// collection read-only) is a fixed 500 and moves the file back, leaving
/// the project's files and the `media` document byte-identical.
/// Test: this one.
#[test]
fn media_archive_error_arms() {
    let r = media_rig();
    let before = snapshot(&r.root);
    let (status, text) = send(
        &r.dash,
        "POST",
        "/api/media-archive/B0001",
        "{}",
        None,
        Some("https://evil.example"),
    );
    assert_eq!(
        (status, text.as_str()),
        (
            403,
            r#"{"error": "cross-origin write refused", "code": "permission_denied"}"#
        )
    );
    assert_eq!(snapshot(&r.root), before, "foreign Origin: a file changed");
    let (status, text) = send(
        &r.dash,
        "POST",
        "/api/media-archive/B9999",
        "{}",
        None,
        Some(ORIGIN),
    );
    assert_eq!(status, 404, "{text}");
    assert!(text.ends_with(r#""code": "not_found"}"#), "{text}");
    assert_eq!(snapshot(&r.root), before, "unknown id: a file changed");

    // The delete fails: the move is rolled back.
    let media = r.store.join("media");
    std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let (status, text) = send(
        &r.dash,
        "POST",
        "/api/media-archive/B0001",
        "{}",
        None,
        Some(ORIGIN),
    );
    std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
    assert_eq!(
        (status, text.as_str()),
        (500, r#"{"error": "internal error", "code": "internal"}"#)
    );
    // The store's own delete archive and lock are written before its failed
    // unlink (the store layer, as `dashboard_store.batch`); every other file,
    // the project's and the `media` document, is back as it was.
    let mut after = snapshot(&r.root);
    after.retain(|k, _| !k.starts_with("tree/owner-queue-archive/") && k != "tree/store/.lock");
    assert_eq!(after, before, "the move was not rolled back");
}
