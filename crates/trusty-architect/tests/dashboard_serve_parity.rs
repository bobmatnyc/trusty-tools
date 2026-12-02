//! Parity of the dashboard server port (#12302 W5b) against goldens the
//! frozen `dashboard-serve.py` wrote (`tests/fixtures/serve/record.py`).
//!
//! Each case is sent as raw HTTP/1.0 to a server bound on 127.0.0.1 port 0
//! over a temp copy of `fixtures/serve/tree`, with [`FakeViews`] returning
//! the same fixed or echoed bodies the recorder's Python fakes returned.
//! Status line, header names, order and values, and the body must match;
//! `Date`, `Server`, the temp path, a store add's random id and a gzip
//! body's length are normalised as the recorder normalised them; the length
//! of a body that carries the temp path is too (it varies with the path).

mod golden_source;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use trusty_architect::dashboard::serve::{
    Attachment, DashServer, DiskSwr, Exchange, OwnRoute, PaneOutcome, ServeOptions, ViewError,
    Views, session_config,
};
use trusty_architect::{FakeClock, SystemClock};

const MTIME: u64 = 4_070_908_800;
/// The recorder's harness clock (`NOW`).
const HARNESS_NOW: f64 = 4_070_908_860.0;
const TAILNET: &str = "tail.example.ts.net";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/serve")
        .join(name)
}

fn load(name: &str) -> Value {
    let text = std::fs::read_to_string(fixture(name)).expect("fixture");
    serde_json::from_str(&text).expect("fixture JSON")
}

fn js(s: &str) -> String {
    serde_json::to_string(s).expect("string")
}

/// The recorder's fakes, rule for rule.
struct FakeViews {
    bodies: HashMap<String, String>,
    root: PathBuf,
    /// Fails the cancel route's Build view lookup.
    fail_lookup: bool,
}

impl FakeViews {
    fn body(&self, k: &str) -> String {
        self.bodies.get(k).cloned().expect("view body")
    }
}

impl Views for FakeViews {
    fn il(&self) -> Result<String, ViewError> {
        Ok(self.body("il"))
    }
    fn architect_ctx(
        &self,
        _projects_dir: &Path,
        _root: Option<&str>,
    ) -> Result<String, ViewError> {
        Ok(self.body("archctx"))
    }
    fn pane(&self, session: &str, lines: Option<&str>) -> Result<PaneOutcome, ViewError> {
        Ok(match session {
            "tm-gone" => PaneOutcome::NotFound,
            "tm-down" => PaneOutcome::Unavailable("tmux not reachable".into()),
            "tm-boom" => return Err(ViewError::Failed("fake pane failure".into())),
            s => PaneOutcome::Body(format!(
                "{{\"session\": {}, \"lines\": {}, \"text\": \"masked pane text\"}}",
                js(s),
                lines.map_or_else(|| "null".to_owned(), js)
            )),
        })
    }
    fn fleet_il(&self, sessions: &str) -> Result<String, ViewError> {
        let v: Value = serde_json::from_str(sessions).expect("sessions JSON");
        let mut names: Vec<String> = v
            .as_object()
            .map(|m| m.keys().map(|k| js(k)).collect())
            .unwrap_or_default();
        names.sort();
        Ok(format!("{{\"fake_il\": [{}]}}", names.join(", ")))
    }
    fn projects(&self, ids: &str) -> Result<String, ViewError> {
        Ok(format!("{{\"projects\": [], \"session_ids\": {ids}}}"))
    }
    fn key_names(&self, refresh: bool) -> Result<String, ViewError> {
        Ok(format!("{{\"keys\": [], \"refresh\": {refresh}}}"))
    }
    fn cli_profiles(&self, refresh: bool) -> Result<Result<String, String>, ViewError> {
        Ok(if refresh {
            Err("profiles file unreadable".into())
        } else {
            Ok("{\"profiles\": [], \"refresh\": false}".into())
        })
    }
    fn build(&self, days: i64) -> Result<String, ViewError> {
        Ok(format!("{{\"view\": \"build\", \"days\": {days}}}"))
    }
    fn build_items(&self) -> Result<String, ViewError> {
        if self.fail_lookup {
            return Err(ViewError::Failed("gh unreachable".into()));
        }
        Ok(self.body("build_items"))
    }
    fn cancel_run(&self, _repo: &str, id: &str) -> (bool, String) {
        if id == "13" {
            (false, "fake gh failure".into())
        } else {
            (true, "cancel requested".into())
        }
    }
    fn write_refusal(
        &self,
        _method: &str,
        _verb: &str,
        header: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        header("X-Fake-Refuse").filter(|v| !v.is_empty()).map(|_| {
            (
                403,
                "permission_denied".into(),
                "CSRF token missing or stale; reload the page".into(),
            )
        })
    }
    fn tasks_stream(&self, since: Option<f64>) -> Result<String, ViewError> {
        let s = since.map_or_else(|| "null".to_owned(), |f| format!("{f:?}"));
        Ok(format!("{{\"view\": \"stream\", \"since\": {s}}}"))
    }
    fn tasks(&self, days: i64) -> Result<String, ViewError> {
        Ok(format!("{{\"view\": \"tasks\", \"days\": {days}}}"))
    }
    fn viz(&self, _cache: &DiskSwr, days: i64) -> Result<String, ViewError> {
        Ok(format!("{{\"view\": \"viz\", \"days\": {days}}}"))
    }
    fn annotate_items(&self, docs: String) -> Result<String, ViewError> {
        Ok(docs)
    }
    fn media_rows(&self, want: &[String]) -> Result<String, ViewError> {
        let rows: Vec<String> = want
            .iter()
            .map(|t| format!("{{\"type\": {}}}", js(t)))
            .collect();
        Ok(format!("[{}]", rows.join(", ")))
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        Ok(self.body("briefs"))
    }
    fn resolve_media(&self, project: &str, segs: &[String]) -> Option<(PathBuf, String)> {
        (project == "architect" && segs == ["media", "x.svg"])
            .then(|| (self.root.join("media/x.svg"), "image/svg+xml".into()))
    }
    fn archive_roots(&self, project: &str, rel: &[String]) -> Vec<PathBuf> {
        let arch = self.root.join("archive").join(project);
        let briefs = rel.len() >= 2 && rel[0] == "local" && rel[1] == "briefs";
        if briefs && arch.is_dir() {
            vec![arch]
        } else {
            Vec::new()
        }
    }
    fn archive_media(&self, id: &str) -> Result<String, ViewError> {
        Ok(format!("{{\"archived\": {}}}", js(id)))
    }
    fn doc_sync(&self, _real: &Path, _refresh: bool) -> Result<Option<String>, ViewError> {
        Ok(None)
    }
    fn attachment(&self, _item: &str, name: &str) -> Result<Attachment, ViewError> {
        Ok(Attachment {
            data: b"attached bytes\n".to_vec(),
            ctype: "text/plain; charset=utf-8".into(),
            inline: name.ends_with(".txt"),
        })
    }
    fn attach_max_bytes(&self) -> u64 {
        64
    }
    fn attach_upload(
        &self,
        item: &str,
        name: &str,
        body: &[u8],
        actor: &str,
    ) -> Result<String, ViewError> {
        Ok(format!(
            "{{\"item\": {}, \"name\": {}, \"bytes\": {}, \"actor\": {}}}",
            js(item),
            js(name),
            body.len(),
            js(actor)
        ))
    }
    fn check_updates(&self, _item: &str) -> Result<String, ViewError> {
        Ok("{\"added\": 1, \"pending\": 0, \"errors\": []}".into())
    }
    fn handle(
        &self,
        route: OwnRoute,
        parts: &[String],
        ex: &mut dyn Exchange,
    ) -> std::io::Result<()> {
        let name = match route {
            OwnRoute::Alerts => {
                let since = ex
                    .query()
                    .iter()
                    .find(|(k, _)| k == "since")
                    .map_or(String::new(), |(_, v)| v[0].clone());
                let body = format!("{{\"route\": \"alerts\", \"since\": {}}}", js(&since));
                return ex.send_json(200, &body);
            }
            OwnRoute::Secrets => "secrets",
            OwnRoute::Lifecycle => "lifecycle",
            OwnRoute::Add => "add",
            OwnRoute::Remind => "remind",
            OwnRoute::Share => "share",
        };
        let parts: Vec<String> = parts.iter().map(|p| js(p)).collect();
        let body = format!(
            "{{\"route\": \"{name}\", \"method\": {}, \"parts\": [{}]}}",
            js(ex.method()),
            parts.join(", ")
        );
        ex.send_json(200, &body)
    }
}

/// The recorder's `os.utime` to `MTIME`, for a file or a directory.
fn set_mtime(p: &Path) {
    let t = std::time::UNIX_EPOCH + Duration::from_secs(MTIME);
    std::fs::File::open(p)
        .expect("open")
        .set_modified(t)
        .expect("mtime");
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for e in std::fs::read_dir(src).expect("read_dir") {
        let e = e.expect("entry");
        let to = dst.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            copy_tree(&e.path(), &to);
            set_mtime(&to);
        } else {
            std::fs::copy(e.path(), &to).expect("copy");
            let t = std::time::UNIX_EPOCH + Duration::from_secs(MTIME);
            let f = std::fs::File::options()
                .write(true)
                .open(&to)
                .expect("open");
            f.set_modified(t).expect("mtime");
        }
    }
}

struct Running {
    server: DashServer,
    tree: PathBuf,
    _dir: tempfile::TempDir,
}

fn start(kind: &str, bodies: &HashMap<String, String>) -> Running {
    start_with(kind, bodies, false)
}

fn start_with(kind: &str, bodies: &HashMap<String, String>, fail_lookup: bool) -> Running {
    let dir = tempfile::tempdir().expect("tempdir");
    let tree = dir.path().join("tree");
    copy_tree(&fixture("tree"), &tree);
    set_mtime(&tree);
    let tpl = tree.join("templates/dashboard");
    let config = if kind == "session" {
        session_config("Fixture IL", "https://example.invalid/briefs/", "tm-alpha")
    } else {
        [
            ("mode", "architect".to_owned()),
            ("title", "Architect Dashboard".to_owned()),
            ("briefs_base", String::new()),
            ("storage_key", "architect-dashboard".to_owned()),
            (
                "briefs_abs",
                format!("{}/", tree.join("local/briefs").display()),
            ),
            ("tailnet", String::new()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    };
    let projects: Vec<(String, PathBuf)> = if kind == "session" {
        Vec::new()
    } else {
        vec![("architect".to_owned(), tree.clone())]
    };
    let opts = ServeOptions {
        bind: "127.0.0.1:0".parse().expect("addr"),
        store_root: tree.join("store"),
        store_format: "dir".into(),
        schema_dir: tree.join("schemas/dashboard"),
        page: tpl.join(if kind == "broken" {
            "missing.html"
        } else {
            "index.html"
        }),
        live_page: tpl.join("live.html"),
        static_dir: tpl.clone(),
        vendor_dir: tpl.join("vendor"),
        vendor_fallback: None,
        briefs: tree.join("local/briefs"),
        ledger: tree.join("local/usage/ledger.jsonl"),
        nav_file: tree.join("local/il-dashboards.json"),
        inbox: tree.join("inbox"),
        config,
        projects: Arc::new(move || projects.clone()),
        tailnet_names: vec![TAILNET.to_owned()],
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: tree.join("claude"),
        tmux: Arc::new(|| Some(["tm-alpha", "tm-gamma"].map(String::from).into())),
        harness_clock: Arc::new(FakeClock::new(HARNESS_NOW)),
    };
    let views = Arc::new(FakeViews {
        bodies: bodies.clone(),
        root: tree.clone(),
        fail_lookup,
    });
    let server = DashServer::start(opts, views).expect("server starts");
    Running {
        server,
        tree,
        _dir: dir,
    }
}

fn send(port: u16, raw: &[u8], sse: bool) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20)))
        .expect("timeout");
    s.write_all(raw).expect("send");
    let mut data = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = s.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if sse && data.windows(8).any(|w| w == b": open\n\n") {
            break;
        }
    }
    data
}

fn gunzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .read_to_end(&mut out)
        .expect("valid gzip");
    out
}

/// The recorder's `<ID>` rule: a store add's uuid4-shaped 20-hex id.
fn norm_ids(text: &str) -> String {
    let key = "\"id\": \"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(key) {
        out.push_str(&rest[..i + key.len()]);
        rest = &rest[i + key.len()..];
        let cand = rest.get(..21).unwrap_or("");
        let b = cand.as_bytes();
        let hex = |c: &u8| c.is_ascii_digit() || (b'a'..=b'f').contains(c);
        if b.len() == 21
            && b[20] == b'"'
            && b[..20].iter().all(hex)
            && b[12] == b'4'
            && b"89ab".contains(&b[16])
        {
            out.push_str("<ID>\"");
            rest = &rest[21..];
        }
    }
    out.push_str(rest);
    out
}

struct Got {
    status_line: String,
    headers: Vec<(String, String)>,
    gzip: bool,
    body: String,
}

fn parse(data: &[u8], tree: &Path) -> Got {
    let split = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("head end");
    let head = String::from_utf8_lossy(&data[..split]).into_owned();
    let mut body = data[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status").to_owned();
    let raw: Vec<(String, String)> = lines
        .map(|l| {
            let (k, v) = l.split_once(": ").unwrap_or((l, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect();
    let gz = raw
        .iter()
        .any(|(k, v)| k == "Content-Encoding" && v == "gzip");
    if gz {
        body = gunzip(&body);
    }
    // A tree that does not exist (the cancel test) normalises its plain path only.
    let real = std::fs::canonicalize(tree).unwrap_or_else(|_| tree.to_owned());
    let (real, plain) = (real.to_string_lossy(), tree.to_string_lossy());
    let fix = |s: &str| s.replace(&*real, "<ROOT>").replace(&*plain, "<ROOT>");
    let headers = raw
        .iter()
        .map(|(k, v)| {
            let v = match k.as_str() {
                "Date" => "<DATE>".to_owned(),
                "Server" => "<SERVER>".to_owned(),
                "Content-Length" if gz => "<GZ-LEN>".to_owned(),
                _ => fix(v),
            };
            (k.clone(), v)
        })
        .collect();
    let raw_len = body.len();
    let body = norm_ids(&fix(&String::from_utf8(body).expect("utf-8 body")));
    let headers = root_len(headers, &body, gz, Some(raw_len));
    Got {
        status_line,
        headers,
        gzip: gz,
        body,
    }
}

/// A body that carries the temp tree path has a length that depends on that
/// path (Python's `mkdtemp` and `tempfile` name it differently, and so do
/// hosts), so its `Content-Length` becomes `<ROOT-LEN>`. On the Rust side the
/// header must first equal the raw body's length.
fn root_len(
    headers: Vec<(String, String)>,
    body: &str,
    gz: bool,
    raw_len: Option<usize>,
) -> Vec<(String, String)> {
    if gz || !body.contains("<ROOT>") {
        return headers;
    }
    headers
        .into_iter()
        .map(|(k, v)| {
            if k != "Content-Length" {
                return (k, v);
            }
            if let Some(n) = raw_len {
                assert_eq!(v, n.to_string(), "Content-Length matches the raw body");
            }
            (k, "<ROOT-LEN>".to_owned())
        })
        .collect()
}

fn fill(s: &str, port: u16, plan_sha: &str, etags: &HashMap<String, String>) -> String {
    let mut s = s
        .replace("{host}", &format!("127.0.0.1:{port}"))
        .replace("{port}", &port.to_string())
        .replace("{plan_sha}", plan_sha);
    while let Some(i) = s.find("{etag:") {
        let end = s[i..].find('}').expect("etag close") + i;
        let name = &s[i + 6..end];
        let tag = etags.get(name).cloned().expect("an earlier ETag");
        s.replace_range(i..=end, &tag);
    }
    s
}

fn request(case: &Value, port: u16, etags: &HashMap<String, String>) -> Vec<u8> {
    let sha = if case["name"] == "doc-put-ok" {
        plan_sha(port)
    } else {
        String::new()
    };
    let f = |s: &str| fill(s, port, &sha, etags);
    let mut headers: Vec<(String, String)> = case["headers"]
        .as_array()
        .expect("headers")
        .iter()
        .map(|h| {
            (
                h[0].as_str().expect("k").to_owned(),
                f(h[1].as_str().expect("v")),
            )
        })
        .collect();
    let body = match (case["body"].as_str(), case["raw_body"].as_str()) {
        (Some(b), _) => {
            let b = f(b);
            if !headers.iter().any(|(k, _)| k == "Content-Length") {
                headers.push(("Content-Length".into(), b.len().to_string()));
            }
            b
        }
        (None, Some(r)) => r.to_owned(),
        _ => String::new(),
    };
    let mut raw = format!(
        "{} {} HTTP/1.0\r\n",
        case["method"].as_str().expect("method"),
        f(case["path"].as_str().expect("path"))
    );
    for (k, v) in &headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(&body);
    send(port, raw.as_bytes(), case["sse"].as_bool() == Some(true))
}

/// The doc's sha256 as the server reports it (`X-Doc-Sha256`).
fn plan_sha(port: u16) -> String {
    let raw =
        format!("GET /doc/architect/notes/plan.md HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    let data = send(port, raw.as_bytes(), false);
    let head = String::from_utf8_lossy(&data).into_owned();
    head.lines()
        .find_map(|l| l.strip_prefix("X-Doc-Sha256: "))
        .map(str::to_owned)
        .unwrap_or_default()
}

#[test]
fn dashboard_serve_golden_records_its_source() {
    let golden = load("expected.json");
    let bad = golden_source::source_problems(&golden);
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn dashboard_serve_matches_python_goldens() {
    let golden = load("expected.json");
    let cases = load("cases.json");
    let bodies: HashMap<String, String> = golden["view_bodies"]
        .as_object()
        .expect("view_bodies")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("body").to_owned()))
        .collect();
    let servers: HashMap<&str, Running> = ["architect", "session", "broken"]
        .into_iter()
        .map(|k| (k, start(k, &bodies)))
        .collect();
    let want = golden["cases"].as_array().expect("cases");
    let mut etags = HashMap::new();
    let mut failures = Vec::new();
    for (case, exp) in cases.as_array().expect("cases").iter().zip(want) {
        let name = case["name"].as_str().expect("name");
        assert_eq!(exp["name"].as_str(), Some(name), "case order");
        let r = &servers[case["server"].as_str().unwrap_or("architect")];
        let got = parse(&request(case, r.server.addr().port(), &etags), &r.tree);
        if let Some((_, tag)) = got.headers.iter().find(|(k, _)| k == "ETag") {
            etags.insert(name.to_owned(), tag.clone());
        }
        let exp_headers: Vec<(String, String)> = exp["headers"]
            .as_array()
            .expect("headers")
            .iter()
            .map(|h| {
                (
                    h[0].as_str().unwrap_or("").to_owned(),
                    h[1].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect();
        let exp_headers = root_len(
            exp_headers,
            exp["body"].as_str().unwrap_or(""),
            exp["gzip"].as_bool().unwrap_or(false),
            None,
        );
        let mut diff = Vec::new();
        if got.status_line != exp["status_line"].as_str().unwrap_or("") {
            diff.push(format!(
                "status {:?} != {:?}",
                got.status_line, exp["status_line"]
            ));
        }
        if got.headers != exp_headers {
            diff.push(format!(
                "headers\n  got  {:?}\n  want {exp_headers:?}",
                got.headers
            ));
        }
        if got.gzip != exp["gzip"].as_bool().unwrap_or(false) {
            diff.push(format!("gzip {} != {}", got.gzip, exp["gzip"]));
        }
        if got.body != exp["body"].as_str().unwrap_or("") {
            diff.push(format!(
                "body\n  got  {:?}\n  want {:?}",
                got.body, exp["body"]
            ));
        }
        if !diff.is_empty() {
            failures.push(format!("case {name}: {}", diff.join("\n")));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        want.len(),
        failures.join("\n\n")
    );
}

/// The server refuses a non-loopback bind before it binds anything.
#[test]
fn dashboard_serve_refuses_a_non_loopback_bind() {
    let bodies = HashMap::new();
    let views = Arc::new(FakeViews {
        bodies,
        root: PathBuf::new(),
        fail_lookup: false,
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let opts = ServeOptions {
        bind: "0.0.0.0:0".parse().expect("addr"),
        store_root: dir.path().join("store"),
        store_format: "dir".into(),
        schema_dir: dir.path().join("schemas"),
        page: dir.path().join("index.html"),
        live_page: dir.path().join("live.html"),
        static_dir: dir.path().to_owned(),
        vendor_dir: dir.path().to_owned(),
        vendor_fallback: None,
        briefs: dir.path().to_owned(),
        ledger: dir.path().join("ledger.jsonl"),
        nav_file: dir.path().join("nav.json"),
        inbox: dir.path().join("inbox"),
        config: Vec::new(),
        projects: Arc::new(Vec::new),
        tailnet_names: Vec::new(),
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: dir.path().join("claude"),
        tmux: Arc::new(|| None),
        harness_clock: Arc::new(SystemClock),
    };
    let err = DashServer::start(opts, views).err().expect("refused");
    assert!(err.to_string().contains("loopback"), "{err}");
}

/// The hand-written gzip decodes with a reference inflater to the same bytes.
#[test]
fn gzip_round_trips_through_flate2() {
    let r = start("architect", &golden_bodies());
    let port = r.server.addr().port();
    for path in ["/", "/api/harness", "/api/sessions"] {
        let raw = format!(
            "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: gzip\r\n\r\n"
        );
        let zipped = parse(&send(port, raw.as_bytes(), false), &r.tree);
        let raw = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let plain = parse(&send(port, raw.as_bytes(), false), &r.tree);
        assert!(zipped.gzip || plain.body.len() <= 1400, "{path} gzipped");
        assert_eq!(zipped.body, plain.body, "{path}");
    }
}

fn golden_bodies() -> HashMap<String, String> {
    load("expected.json")["view_bodies"]
        .as_object()
        .expect("bodies")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
        .collect()
}

fn cancel_post(port: u16, run_id: &str) -> Got {
    let body = format!("{{\"repo\": \"org-a/alpha\", \"id\": \"{run_id}\"}}");
    let raw = format!(
        "POST /api/build/cancel HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    parse(
        &send(port, raw.as_bytes(), false),
        Path::new("/nonexistent"),
    )
}

/// #12284, #12302: a failed Build view lookup or audit append answers 500
/// and never reports the cancel as accepted; no `refused` row is written
/// for a failed lookup.
#[test]
fn cancel_answers_500_when_the_lookup_or_audit_fails() {
    let bodies = golden_bodies();
    let r = start_with("architect", &bodies, true);
    let got = cancel_post(r.server.addr().port(), "11");
    assert_eq!(got.status_line, "HTTP/1.0 500 Internal Server Error");
    assert!(got.body.contains("build_lookup_failed"), "{}", got.body);
    assert!(
        !r.tree.join("inbox/build-cancels.jsonl").exists(),
        "no audit row"
    );

    let r = start("architect", &bodies);
    std::fs::remove_dir_all(r.tree.join("inbox")).expect("clear inbox");
    std::fs::write(r.tree.join("inbox"), "a file where the inbox goes").expect("block inbox");
    let got = cancel_post(r.server.addr().port(), "11");
    assert_eq!(got.status_line, "HTTP/1.0 500 Internal Server Error");
    assert!(got.body.contains("cancel_audit_failed"), "{}", got.body);
    assert!(!got.body.contains("\"ok\": true"), "{}", got.body);
}

/// The SSE stream unsubscribes when its client leaves.
#[test]
fn events_stream_unsubscribes_a_closed_client() {
    let r = start("architect", &golden_bodies());
    let port = r.server.addr().port();
    let raw = format!("GET /api/events HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    let head = send(port, raw.as_bytes(), true);
    assert!(String::from_utf8_lossy(&head).ends_with("retry: 3000\n: open\n\n"));
    // The first heartbeat or event write after the close fails; poke the
    // store so an event is written at once.
    let write = format!(
        "PUT /api/items/D09 HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 18\r\n\r\n{{\"data\": {{\"t\": 1}}}}"
    );
    for _ in 0..400 {
        if r.server.broker().count() == 0 {
            return;
        }
        send(port, write.as_bytes(), false);
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("the broker still counts the closed client");
}
