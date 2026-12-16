//! The guarded ledger writes PR3b serves (#12717): the session token,
//! `POST /api/add`, `POST /api/remind` and `POST /api/projects/<verb>`,
//! each through `Dashboard::handle` over the production `LiveViews`.
//!
//! Why: these routes change the Intent Ledger, the store and checkouts.
//! Each must answer the Python handler's status table, refuse a request
//! without this instance's token, and leave every file unchanged when it
//! does not answer 2xx.
//! What: a copy of the serve fixture tree, an IL under the scratch root, and
//! a fake `datg` on the `PATH` the sources' environment names (never the
//! real one): `show` prints the IL state, a write verb appends its argv to
//! the IL log, `batch` appends its ops unless the `fail-op-2` marker exists.
//! The lifecycle runs over `lifecycle_support`'s fake ports and real git.
//! Every state is synthetic.

mod exec_stub;
mod lifecycle_support;
mod live_views_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lifecycle_support::{Fake, FakeState, World, ctx, world};
use live_views_support::{live, options, serve_tree, sources};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::serve::live_views::LiveSources;
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, Views};

/// The fake ports' shared state.
type Shared = Arc<Mutex<FakeState>>;

const NOW: f64 = 1_795_784_400.0;
const HOST: &str = "127.0.0.1:7890";
const ORIGIN: &str = "http://127.0.0.1:7890";
const CSRF: &str = "X-Dash-Secrets-CSRF";

/// The IL state: one task with a fired reminder (#1) and a done one (#2).
const STATE: &str = r#"{"goals": [{"id": "tt-G01", "title": "Ship", "rank": 1, "maps": "G01"}],
 "tasks": [{"id": "tt-T01", "goal": "tt-G01", "title": "Write docs", "status": "open",
   "done_when": "README updated",
   "reminders": [{"n": 1, "at": "2026-11-28T09:00Z", "note": "call", "state": "fired", "every": null},
                 {"n": 2, "at": "2026-11-27T09:00Z", "note": "old", "state": "done", "every": null}]}]}"#;

const DATG: &str = "#!/bin/sh\nd=${0%/*}\necho \"$*\" >> \"$d/calls.log\"\n\
st=\"$2/.trusty-mpm/datg/state.json\"\nlog=\"$2/.trusty-mpm/datg/log.jsonl\"\n\
case \"$3\" in\n\
  show) /bin/cat \"$st\" ;;\n\
  add) echo \"$*\" >> \"$log\"; echo tt-T01 ;;\n\
  update) echo \"$*\" >> \"$log\"; echo ok ;;\n\
  batch) ops=$(/bin/cat)\n\
    if [ -e \"$d/fail-op-2\" ]; then echo \"datg: op 2 (remind): at is in the past\" >&2; exit 1; fi\n\
    printf '%s\\n' \"$ops\" >> \"$log\" ;;\n\
  *) echo \"datg: unknown verb $3\" >&2; exit 2 ;;\n\
esac\n";

/// One dashboard over a scratch root, its IL, store and fake `datg`.
struct Rig {
    _dir: tempfile::TempDir,
    il: PathBuf,
    store: PathBuf,
    bin: PathBuf,
    dash: Dashboard,
}

/// The rig with `state` as the IL state; `edit` changes the sources.
fn rig_with(state: &str, edit: impl FnOnce(&mut LiveSources, &Path)) -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tree = serve_tree(&root);
    let il = root.join("il");
    let datg_dir = il.join(".trusty-mpm/datg");
    std::fs::create_dir_all(&datg_dir).expect("il");
    std::fs::write(datg_dir.join("state.json"), state).expect("state");
    std::fs::write(datg_dir.join("log.jsonl"), "").expect("log");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    exec_stub::write_executable(&bin.join("datg"), DATG).expect("fake datg");
    std::fs::create_dir_all(root.join("arch")).expect("checkout");
    let mut src = sources(&root);
    src.architect_il = il.clone();
    src.clock = Arc::new(FakeClock::new(NOW));
    let path = bin.to_string_lossy().into_owned();
    src.env = Arc::new(move |k: &str| (k == "PATH").then(|| path.clone()));
    edit(&mut src, &root);
    let projects = vec![("architect".to_owned(), tree.clone())];
    let opts = options(&tree, projects, root.join("inbox"));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    Rig {
        _dir: dir,
        il,
        store: tree.join("store"),
        bin,
        dash,
    }
}

fn rig() -> Rig {
    rig_with(STATE, |_, _| {})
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

/// A loopback POST with JSON `body`; `token` goes in the CSRF header.
fn post(dash: &Dashboard, path: &str, body: &str, token: Option<&str>) -> (u16, Value) {
    let mut headers: Vec<(String, String)> = [
        ("Host", HOST),
        ("Origin", ORIGIN),
        ("Content-Type", "application/json"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    headers.push(("Content-Length".into(), body.len().to_string()));
    if let Some(t) = token {
        headers.push((CSRF.into(), t.to_owned()));
    }
    let req = DashRequest {
        method: "POST".into(),
        target: path.into(),
        headers,
    };
    let resp = dash.handle(req, body.as_bytes().to_vec());
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    let v = serde_json::from_str(&text).unwrap_or_else(|_| json!({"raw": text}));
    (resp.status, v)
}

fn get(dash: &Dashboard, path: &str) -> (u16, Value) {
    let req = DashRequest {
        method: "GET".into(),
        target: path.into(),
        headers: vec![("Host".into(), HOST.into())],
    };
    let resp = dash.handle(req, Vec::new());
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    (
        resp.status,
        serde_json::from_str(&text).unwrap_or(Value::Null),
    )
}

/// `POST /api/projects/session`: this instance's token.
fn token(dash: &Dashboard) -> String {
    let (status, body) = post(dash, "/api/projects/session", "{}", None);
    assert_eq!(status, 200, "{body}");
    body["csrf"].as_str().expect("csrf").to_owned()
}

fn err(status: u16, code: &str, msg: &str) -> (u16, Value) {
    (status, json!({"error": msg, "code": code}))
}

/// AC2: one instance gives one token; two instances give two; each admits
/// only its own; a token in the wrong header name is no token.
#[test]
fn session_token_is_stable_per_instance() {
    let (a, b) = (rig(), rig());
    let ta = token(&a.dash);
    assert_eq!(token(&a.dash), ta, "same instance, same token");
    let tb = token(&b.dash);
    assert_ne!(ta, tb, "two instances, two tokens");
    let bad = r#"{"id": "tt-T01", "n": 1}"#;
    let (status, _) = post(&a.dash, "/api/remind", bad, Some(&ta));
    assert_eq!(status, 400, "own token passes the guard to the body check");
    let stale = err(
        403,
        "permission_denied",
        "CSRF token missing or stale; reload the page",
    );
    assert_eq!(post(&a.dash, "/api/remind", bad, Some(&tb)), stale);
    assert_eq!(post(&a.dash, "/api/remind", bad, None), stale);
    assert_eq!(post(&a.dash, "/api/remind", bad, Some("")), stale);
}

/// AC1: no token, every write route 403 and no file changes. #12717 PR3c-1:
/// with a valid token the cancel passes the guard to its body check (400).
#[test]
fn writes_without_a_token_change_nothing() {
    let r = rig();
    let (il, store) = (snapshot(&r.il), snapshot(&r.store));
    let stale = err(
        403,
        "permission_denied",
        "CSRF token missing or stale; reload the page",
    );
    let add = r#"{"kind": "task", "title": "T", "done_when": "D"}"#;
    assert_eq!(post(&r.dash, "/api/add", add, None), stale);
    let remind = r#"{"id": "tt-T01", "n": 1, "action": "done"}"#;
    assert_eq!(post(&r.dash, "/api/remind", remind, None), stale);
    let run = r#"{"action": "archive", "project": "o/proj", "token": "t"}"#;
    assert_eq!(post(&r.dash, "/api/projects/run", run, None), stale);
    let cancel = r#"{"repo": "org-a/alpha", "id": "1"}"#;
    assert_eq!(post(&r.dash, "/api/build/cancel", cancel, None).0, 403);
    let t = token(&r.dash);
    let bad = r#"{"repo": "org-a/alpha", "id": "1a"}"#;
    assert_eq!(
        post(&r.dash, "/api/build/cancel", bad, Some(&t)).0,
        400,
        "a valid token reaches the cancel's body check"
    );
    assert_eq!(snapshot(&r.il), il, "the IL changed");
    assert_eq!(snapshot(&r.store), store, "the store changed");
    assert!(!r.bin.join("calls.log").exists(), "datg ran");
}

/// AC3: the add status table through the route: 201, 400 (field, body not
/// JSON, body not an object), 502 (no `datg`) and 500 (uncaught). Every
/// non-2xx leaves the IL and the store byte-identical.
#[test]
fn add_reproduces_the_status_table() {
    let r = rig();
    let t = token(&r.dash);
    let (il, store) = (snapshot(&r.il), snapshot(&r.store));
    let cases = [
        (
            r#"{"kind": "task", "done_when": "D"}"#,
            err(400, "bad_request", "title is required"),
        ),
        (
            r#"{"kind": "epic", "title": "T"}"#,
            err(400, "bad_request", "kind must be task or goal"),
        ),
        (
            "not json",
            err(400, "bad_request", "request body is not valid JSON"),
        ),
        (
            "[1]",
            err(400, "bad_request", "request body must be a JSON object"),
        ),
    ];
    for (body, want) in cases {
        assert_eq!(post(&r.dash, "/api/add", body, Some(&t)), want, "{body}");
        assert_eq!(snapshot(&r.il), il, "{body}: the IL changed");
        assert_eq!(snapshot(&r.store), store, "{body}: the store changed");
    }
    let body =
        r#"{"kind": "task", "title": "Write docs", "done_when": "README updated", "by": "page"}"#;
    let (status, got) = post(&r.dash, "/api/add", body, Some(&t));
    assert_eq!(status, 201, "{got}");
    assert_eq!(
        (got["ok"].clone(), got["id"].clone()),
        (json!(true), json!("tt-T01"))
    );
    let log = std::fs::read_to_string(r.il.join(".trusty-mpm/datg/log.jsonl")).expect("log");
    assert!(log.contains("add T --title Write docs"), "{log}");
    assert_ne!(
        snapshot(&r.store),
        store,
        "a 201 wrote the item and the notice"
    );

    let none = rig_with(STATE, |src, root| {
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).expect("empty");
        let p = empty.to_string_lossy().into_owned();
        src.env = Arc::new(move |k: &str| (k == "PATH").then(|| p.clone()));
    });
    let t = token(&none.dash);
    let (il, store) = (snapshot(&none.il), snapshot(&none.store));
    assert_eq!(
        post(&none.dash, "/api/add", body, Some(&t)),
        err(
            502,
            "write_failed",
            "nothing was added: [Errno 2] No such file or directory: 'datg'"
        )
    );
    assert_eq!((snapshot(&none.il), snapshot(&none.store)), (il, store));
}

/// AC3: a failed add still invalidates the listing caches (the Python's
/// `finally`): a brief written after the first `/briefs` read is listed after
/// the failed add, within the 30 s cache lifetime.
#[test]
fn a_failed_add_still_invalidates_the_caches() {
    let r = rig();
    let t = token(&r.dash);
    let (status, before) = get(&r.dash, "/briefs");
    assert_eq!(status, 200, "{before}");
    let tree = r.store.parent().expect("tree");
    let fresh = tree.join("docs").join("briefs").join("fresh-note.md");
    std::fs::write(fresh, "# Fresh\n").expect("brief");
    let (_, cached) = get(&r.dash, "/briefs");
    assert_eq!(cached, before, "the listing is cached");
    let bad = r#"{"kind": "task", "done_when": "D"}"#;
    assert_eq!(post(&r.dash, "/api/add", bad, Some(&t)).0, 400);
    let (_, after) = get(&r.dash, "/briefs");
    assert!(after.to_string().contains("fresh-note.md"), "{after}");
}

/// The `.json` names under `dir`.
fn json_names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    out.sort();
    out
}

/// #13585: an add writes through the live views' own store, not the one
/// `GET /api/items` reads; the dispatch still drops that store's list memo,
/// so the next list shows the new item (it did not on 1fed4e4323).
#[test]
fn an_add_is_in_the_next_items_list() {
    let r = rig();
    let t = token(&r.dash);
    let items = r.store.join("items");
    std::fs::create_dir_all(&items).expect("items");
    // A minute-old directory: the first list is settled and memoised.
    let past = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&items)
        .and_then(|f| f.set_modified(past))
        .expect("backdate items");
    let (status, before) = get(&r.dash, "/api/items");
    assert_eq!(status, 200, "{before}");
    assert_eq!(get(&r.dash, "/api/items").1, before, "the memo answers");
    let names = json_names(&items);
    let body =
        r#"{"kind": "task", "title": "Write docs", "done_when": "README updated", "by": "page"}"#;
    let (status, got) = post(&r.dash, "/api/add", body, Some(&t));
    assert_eq!(status, 201, "{got}");
    let added: Vec<String> = json_names(&items)
        .into_iter()
        .filter(|n| !names.contains(n))
        .map(|n| n.trim_end_matches(".json").to_owned())
        .collect();
    assert!(!added.is_empty(), "the add wrote an item");
    let (_, after) = get(&r.dash, "/api/items");
    let ids: Vec<&str> = after["docs"]
        .as_array()
        .expect("docs")
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    for id in &added {
        assert!(ids.contains(&id.as_str()), "{id} missing from {ids:?}");
    }
}

/// AC3, ruling: `Reply::Uncaught` (here a `by` over 80 characters) is an
/// explicit 500 with a JSON body, and nothing is written.
#[test]
fn an_uncaught_add_is_a_500_with_a_json_body() {
    let r = rig();
    let t = token(&r.dash);
    let (il, store) = (snapshot(&r.il), snapshot(&r.store));
    let body = json!({"kind": "task", "title": "T", "done_when": "D", "by": "b".repeat(81)});
    assert_eq!(
        post(&r.dash, "/api/add", &body.to_string(), Some(&t)),
        err(500, "internal", "internal error")
    );
    assert_eq!((snapshot(&r.il), snapshot(&r.store)), (il, store));
    assert!(!r.bin.join("calls.log").exists(), "datg ran");
}

/// AC3: the remind status table through the route: 200 (done, snooze),
/// 400, 404 (task, reminder), 409, and 500 for a state the handler did not
/// catch. Every non-2xx leaves the IL byte-identical.
#[test]
fn remind_reproduces_the_status_table() {
    let r = rig();
    let t = token(&r.dash);
    let il = snapshot(&r.il);
    let bad =
        "id (<prefix>-T..), n (integer), action (done|snooze) and minutes (5..1440) are required";
    let cases = [
        (
            r#"{"id": "tt-T01", "action": "done"}"#,
            err(400, "bad_request", bad),
        ),
        (
            r#"{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": 2}"#,
            err(400, "bad_request", bad),
        ),
        (
            r#"{"id": "tt-T99", "n": 1, "action": "done"}"#,
            err(404, "not_found", "no task tt-T99"),
        ),
        (
            r#"{"id": "tt-T01", "n": 9, "action": "done"}"#,
            err(404, "not_found", "tt-T01 has no reminder #9"),
        ),
        (
            r#"{"id": "tt-T01", "n": 2, "action": "snooze", "minutes": 5}"#,
            err(409, "conflict", "reminder #2 of tt-T01 is already done"),
        ),
    ];
    for (body, want) in cases {
        assert_eq!(post(&r.dash, "/api/remind", body, Some(&t)), want, "{body}");
        assert_eq!(snapshot(&r.il), il, "{body}: the IL changed");
    }
    let done = r#"{"id": "tt-T01", "n": 1, "action": "done"}"#;
    assert_eq!(
        post(&r.dash, "/api/remind", done, Some(&t)),
        (
            200,
            json!({"ok": true, "id": "tt-T01", "n": 1, "action": "done"})
        )
    );
    let snooze = r#"{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": 5}"#;
    let (status, got) = post(&r.dash, "/api/remind", snooze, Some(&t));
    assert_eq!(status, 200, "{got}");
    assert!(got["at"].is_string(), "{got}");
    let log = std::fs::read_to_string(r.il.join(".trusty-mpm/datg/log.jsonl")).expect("log");
    assert_eq!(log.lines().count(), 2, "one batch per action: {log}");

    let odd = rig_with(r#"{"tasks": 5}"#, |_, _| {});
    let t = token(&odd.dash);
    let il = snapshot(&odd.il);
    assert_eq!(
        post(&odd.dash, "/api/remind", done, Some(&t)),
        err(500, "internal", "internal error")
    );
    assert_eq!(snapshot(&odd.il), il);
}

/// AC3: a snooze whose `datg batch` fails on its second op is a 502, sends
/// the two ops in one call, and leaves no half change.
#[test]
fn a_failed_snooze_batch_leaves_no_half_change() {
    let r = rig();
    let t = token(&r.dash);
    std::fs::write(r.bin.join("fail-op-2"), "").expect("marker");
    let il = snapshot(&r.il);
    let snooze = r#"{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": 5}"#;
    assert_eq!(
        post(&r.dash, "/api/remind", snooze, Some(&t)),
        err(
            502,
            "write_failed",
            "the reminder was not changed: op 2 (remind): at is in the past"
        )
    );
    assert_eq!(snapshot(&r.il), il, "a half change reached the IL");
    let calls = std::fs::read_to_string(r.bin.join("calls.log")).expect("calls");
    let writes: Vec<&str> = calls.lines().filter(|l| !l.ends_with(" show")).collect();
    assert_eq!(writes.len(), 1, "one write call: {calls}");
    assert!(writes[0].ends_with(" batch"), "{calls}");
}

/// A rig whose lifecycle runs over fake ports on a fresh world.
fn lifecycle_rig() -> (Rig, Arc<World>, Shared) {
    let w = Arc::new(world());
    let (_, st) = Fake::new(&w);
    let (w2, st2) = (Arc::clone(&w), Arc::clone(&st));
    let r = rig_with(STATE, move |src, _| {
        src.lifecycle_ctx = Arc::new(move || ctx(&w2, Fake::sharing(&w2, &st2)));
    });
    (r, w, st)
}

/// The job for `body` once it is no longer `running` (bounded wait).
fn settled(dash: &Dashboard, t: &str, body: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, got) = post(dash, "/api/projects/status", body, Some(t));
        assert_eq!(status, 200, "{got}");
        if got["state"] != "running" || Instant::now() > end {
            return got;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn plan_token(dash: &Dashboard, t: &str, action: &str) -> String {
    let body = json!({"action": action, "project": "o/proj"}).to_string();
    let (status, plan) = post(dash, "/api/projects/plan", &body, Some(t));
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["refusals"], json!([]), "{plan}");
    plan["token"].as_str().expect("plan token").to_owned()
}

fn lifecycle_files(w: &World) -> [PathBuf; 4] {
    ["state.json", "ledger.jsonl", "archives", "mem"].map(|f| PathBuf::from(&w.w).join(f))
}

/// AC4: plan is a dry run (nothing written); run without a token is 400.
#[test]
fn lifecycle_plan_writes_nothing_and_run_needs_a_token() {
    let (r, w, _st) = lifecycle_rig();
    let t = token(&r.dash);
    plan_token(&r.dash, &t, "archive");
    for p in lifecycle_files(&w) {
        assert!(!p.exists(), "the plan wrote {}", p.display());
    }
    assert!(Path::new(&w.root).is_dir(), "the plan moved the checkout");
    let run = r#"{"action": "archive", "project": "o/proj"}"#;
    assert_eq!(
        post(&r.dash, "/api/projects/run", run, Some(&t)),
        err(400, "bad_request", "run needs the token a plan returned")
    );
}

/// AC4: a run updates the state file and the ledger, finishes `done`, and
/// `/config.json` reports `project_lifecycle` on.
#[test]
fn lifecycle_run_updates_state_and_ledger() {
    let (r, w, _st) = lifecycle_rig();
    let (_, cfg) = get(&r.dash, "/config.json");
    assert_eq!(cfg["features"]["project_lifecycle"], json!(true), "{cfg}");
    let t = token(&r.dash);
    let plan = plan_token(&r.dash, &t, "archive");
    let run = json!({"action": "archive", "project": "o/proj", "token": plan}).to_string();
    assert_eq!(
        post(&r.dash, "/api/projects/run", &run, Some(&t)),
        (200, json!({"state": "running"}))
    );
    let status = r#"{"action": "archive", "project": "o/proj"}"#;
    let job = settled(&r.dash, &t, status);
    assert_eq!(job["state"], "done", "{job}");
    let [state, ledger, ..] = lifecycle_files(&w);
    let st = std::fs::read_to_string(state).expect("state written");
    let v: Value = serde_json::from_str(&st).expect("state JSON");
    assert!(v["projects"]["proj"].is_object(), "{st}");
    let lg = std::fs::read_to_string(ledger).expect("ledger written");
    assert!(lg.lines().count() >= 1, "{lg}");
}

/// AC4: a second run while one runs is 409; the gated first run then ends.
#[test]
fn lifecycle_second_run_is_409() {
    let (r, _w, st) = lifecycle_rig();
    let t = token(&r.dash);
    let plan = plan_token(&r.dash, &t, "archive");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    st.lock().expect("fake state").gate = Some(Arc::clone(&gate));
    let run = json!({"action": "archive", "project": "o/proj", "token": plan}).to_string();
    assert_eq!(post(&r.dash, "/api/projects/run", &run, Some(&t)).0, 200);
    let other = r#"{"action": "restore", "project": "o/x", "token": "t"}"#;
    assert_eq!(
        post(&r.dash, "/api/projects/run", other, Some(&t)),
        err(
            409,
            "busy",
            "another archive/decommission/restore is running"
        )
    );
    *gate.0.lock().expect("gate") = true;
    gate.1.notify_all();
    let job = settled(&r.dash, &t, r#"{"action": "archive", "project": "o/proj"}"#);
    assert_ne!(job["state"], "running", "{job}");
}

/// AC4: a failing step reports `failed`, never `done`.
#[test]
fn lifecycle_failing_step_is_failed() {
    let (r, _w, st) = lifecycle_rig();
    st.lock().expect("fake state").remove_fails = true;
    let t = token(&r.dash);
    let plan = plan_token(&r.dash, &t, "archive");
    let run = json!({"action": "archive", "project": "o/proj", "token": plan}).to_string();
    assert_eq!(post(&r.dash, "/api/projects/run", &run, Some(&t)).0, 200);
    let job = settled(&r.dash, &t, r#"{"action": "archive", "project": "o/proj"}"#);
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["plan"]["ok"], json!(false), "{job}");
    let failed = job["plan"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .any(|s| s["status"] == "failed");
    assert!(failed, "{job}");
}

/// AC4: the typed-name confirm and the `_inside` path check are kept.
#[test]
fn lifecycle_keeps_the_typed_name_and_inside_checks() {
    let (r, w, st) = lifecycle_rig();
    let t = token(&r.dash);
    let plan = plan_token(&r.dash, &t, "decommission");
    let run =
        json!({"action": "decommission", "project": "o/proj", "token": plan, "confirm": "nope"})
            .to_string();
    assert_eq!(post(&r.dash, "/api/projects/run", &run, Some(&t)).0, 200);
    let job = settled(
        &r.dash,
        &t,
        r#"{"action": "decommission", "project": "o/proj"}"#,
    );
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(
        job["plan"]["refusals"],
        json!([{"code": "name-not-confirmed",
                "detail": "decommission needs the project name typed exactly: o/proj"}]),
        "{job}"
    );
    assert!(
        Path::new(&w.root).is_dir(),
        "a wrong name moved the checkout"
    );

    let body = r#"{"action": "archive", "project": "o/proj"}"#;
    st.lock().expect("fake state").tmux = vec![format!("{}-sibling", w.root)];
    let (_, plan) = post(&r.dash, "/api/projects/plan", body, Some(&t));
    assert_eq!(
        plan["refusals"],
        json!([]),
        "a sibling path is not inside: {plan}"
    );
    st.lock().expect("fake state").tmux = vec![format!("{}/sub", w.root)];
    let (_, plan) = post(&r.dash, "/api/projects/plan", body, Some(&t));
    let live = plan["refusals"]
        .as_array()
        .expect("refusals")
        .iter()
        .any(|x| x["code"] == "live-session");
    assert!(live, "a pane inside the root refuses: {plan}");
}
