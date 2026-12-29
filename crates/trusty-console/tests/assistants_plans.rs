//! The plan routes under `/api/console/assistants/{id}/plans` through the
//! real router (#12865).
//!
//! Why: each route runs `ta plan` as a subprocess; these cases prove the
//! argument lists, the exit-status mapping, the per-assistant plan check and
//! the guards, with no real `ta` and no real assistant data.
//! What: one fake `ta` (a shell script written once per test binary) records
//! its arguments under `$TA_ASSISTANTS_DIR/.fake-ta/calls/<n>` and sources
//! that case's `respond.sh`. The console sets `TA_ASSISTANTS_DIR` to each
//! case's temp root, so cases never share state. Requests go through the
//! production loopback guard; the ungated case serves the bare router.
//! Test: this file IS the test.
#![cfg(unix)]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Stands for the listener's own origin.
const SELF: &str = "self";

/// The fake `ta`, written once before any case spawns a process, so no
/// child inherits its open write handle (`ETXTBSY`).
fn fake_ta() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("ta");
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             d=\"$TA_ASSISTANTS_DIR/.fake-ta\"\n\
             n=$(ls \"$d/calls\" | wc -l | tr -d ' ')\n\
             printf '%s\\0' \"$@\" > \"$d/calls/$n\"\n\
             . \"$d/respond.sh\"\n",
        )
        .expect("write fake ta");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, bin)
    })
    .1
}

/// One case: a temp assistants root with instance homes and a responder.
struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// Homes `ids` and `respond`, a shell fragment run with `ta`'s arguments.
    fn new(ids: &[&str], respond: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("assistants");
        for id in ids {
            std::fs::create_dir_all(root.join(id)).expect("mkdir");
            std::fs::write(root.join(id).join("instructions.md"), "be helpful\n").expect("write");
        }
        let fake = root.join(".fake-ta");
        std::fs::create_dir_all(fake.join("calls")).expect("mkdir");
        std::fs::write(fake.join("respond.sh"), respond).expect("write respond");
        Self { _dir: dir, root }
    }

    fn state(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_ta_bin(fake_ta().to_path_buf())
    }

    /// Every `ta` call's arguments, in call order.
    fn calls(&self) -> Vec<Vec<String>> {
        let dir = self.root.join(".fake-ta/calls");
        let mut found: Vec<(usize, Vec<String>)> = std::fs::read_dir(&dir)
            .expect("read calls")
            .map(|e| {
                let path = e.expect("entry").path();
                let n = path.file_name().and_then(|n| n.to_str()).expect("name");
                let raw = std::fs::read(&path).expect("read call");
                let args = raw
                    .split(|b| *b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8(a.to_vec()).expect("utf8"))
                    .collect();
                (n.parse().expect("number"), args)
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, args)| args).collect()
    }
}

/// `method uri` with `body` and `origin` on the loopback listener.
async fn call(
    state: AppState,
    method: &str,
    uri: &str,
    body: Option<&str>,
    origin: Option<&str>,
) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host.clone())
        .header("content-type", "application/json");
    if let Some(origin) = origin {
        let origin = if origin == SELF {
            format!("http://{host}")
        } else {
            origin.to_owned()
        };
        req = req.header("origin", origin);
    }
    let resp = router
        .oneshot(
            req.body(Body::from(body.unwrap_or_default().to_owned()))
                .expect("request"),
        )
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{status}: not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

const PLANS: &str = "/api/console/assistants/izzie/plans";

/// A plan view as `ta plan list --json` prints one (synthetic values).
fn plan(id: &str) -> Value {
    json!({
        "id": id, "assistant": "izzie", "title": "Monthly report",
        "instruction": "Write the monthly report", "rule": {"kind": "monthly", "day": 1, "at": "09:00"},
        "tz": "America/New_York", "state": "active", "created_at": "2026-12-01T12:00:00Z",
        "next_run": "2027-01-01T14:00:00Z", "next_run_local": "2027-01-01T09:00:00-05:00",
        "cadence": "monthly on day 1 at 09:00", "last_slot": null, "last_state": null,
        "last_thread": null, "last_error": null, "monitor": false, "misses": 0,
    })
}

/// A responder printing `list` for `ta plan list` and `one` for any other verb.
fn respond(list: &Value, one: &Value) -> String {
    format!("case \"$2\" in\n list) printf '%s' '{list}' ;;\n *) printf '%s' '{one}' ;;\nesac\n")
}

/// A responder that refuses with `message`, as `ta` does on exit 2.
fn refuse(message: &str) -> String {
    format!("printf 'Error: %s\\n' '{message}' >&2\nexit 2\n")
}

/// Criterion 3: the list is `ta plan list --assistant <id> --json`, passed
/// through with title, next run, cadence, zone and state.
#[tokio::test]
async fn plans_lists_what_ta_prints_for_this_assistant() {
    let listed = json!({ "plans": [plan("a1b2c3d4e5f6")] });
    let case = Case::new(&["izzie"], &respond(&listed, &json!({})));
    let (status, body) = call(case.state(), "GET", PLANS, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, listed);
    let p = &body["plans"][0];
    for field in ["title", "next_run_local", "cadence", "tz", "state"] {
        assert!(p[field].is_string(), "{field} is served");
    }
    assert_eq!(
        case.calls(),
        vec![vec!["plan", "list", "--assistant", "izzie", "--json"]]
    );
}

/// #12800: the errors in the list name no path of this host, in the list and
/// in the answer of a write.
#[tokio::test]
async fn the_plan_list_names_no_local_path() {
    let case = Case::new(&["izzie"], "");
    let root = case.root.display().to_string();
    let mut held = plan("a1b2c3d4e5f6");
    let why = format!("cannot read {root}/izzie/config.toml: see /srv/private/log.txt");
    held["last_error"] = json!(why);
    held["check_state"] = json!({"last_result": "failed", "last_error": why});
    let respond = respond(&json!({ "plans": [held.clone()] }), &held);
    std::fs::write(case.root.join(".fake-ta/respond.sh"), respond).expect("write");

    let want = "cannot read <assistants root>/izzie/config.toml: see <path>";
    let (status, body) = call(case.state(), "GET", PLANS, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plans"][0]["last_error"], want);
    assert_eq!(body["plans"][0]["check_state"]["last_error"], want);
    let uri = format!("{PLANS}/a1b2c3d4e5f6/pause");
    let (status, body) = call(case.state(), "POST", &uri, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plan"]["check_state"]["last_error"], want);
}

/// Criterion 1: an argument list, never a shell — shell syntax in the
/// instruction reaches `ta` as one argument and runs nothing.
#[tokio::test]
async fn create_runs_ta_plan_add_with_an_argument_list() {
    let created = plan("a1b2c3d4e5f6");
    let case = Case::new(&["izzie"], &respond(&json!({"plans": []}), &created));
    let marker = case.root.join("pwned");
    let instruction = format!("report $(touch {}); echo hi | cat", marker.display());
    let request = json!({
        "instruction": instruction, "title": "Monthly report", "tz": "America/New_York",
        "rule": {"kind": "monthly", "day": 1, "at": "09:00"},
    });
    let (status, body) = call(
        case.state(),
        "POST",
        PLANS,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body, json!({ "plan": created }));
    assert_eq!(
        case.calls(),
        vec![vec![
            "plan",
            "add",
            "--assistant",
            "izzie",
            "--instruction",
            instruction.as_str(),
            "--title",
            "Monthly report",
            "--monthly",
            "1",
            "09:00",
            "--tz",
            "America/New_York",
            "--json",
        ]]
    );
    assert!(!marker.exists(), "the instruction must never reach a shell");
}

/// Criterion 2: a bad zone or rule is `400` with the CLI's message, without
/// the usage paragraph.
#[tokio::test]
async fn create_with_a_bad_zone_is_400_with_the_cli_message() {
    let case = Case::new(
        &["izzie"],
        &refuse("unknown time zone `Mars/Base`; give an IANA name such as America/New_York"),
    );
    let request =
        json!({"instruction": "x", "tz": "Mars/Base", "rule": {"kind": "daily", "at": "09:00"}});
    let (status, body) = call(
        case.state(),
        "POST",
        PLANS,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body,
        json!({
            "error": "unknown time zone `Mars/Base`; give an IANA name such as America/New_York",
            "kind": "refused", "instance": "izzie",
        })
    );
    let usage = "printf 'Error: invalid rule: time `25:00`: give HH:MM\\n\\nusage: ta plan add\\n' >&2\nexit 2\n";
    let case = Case::new(&["izzie"], usage);
    let request =
        json!({"instruction": "x", "tz": "UTC", "rule": {"kind": "daily", "at": "25:00"}});
    let (status, body) = call(
        case.state(),
        "POST",
        PLANS,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid rule: time `25:00`: give HH:MM");
}

/// #12800: a check goes to `ta plan add` with its flags, `ta`'s refusal comes
/// back with its reason, and a body the console cannot read whole runs nothing.
#[tokio::test]
async fn a_check_is_created_through_ta_or_refused_with_its_reason() {
    let body = |check: Value| {
        json!({
            "instruction": "x", "tz": "UTC",
            "rule": {"kind": "every", "secs": 900}, "check": check,
        })
        .to_string()
    };
    let good = body(json!({"source": "email", "account": "work", "selection": ["INBOX"]}));
    let created = plan("a1b2c3d4e5f6");
    let case = Case::new(&["izzie"], &respond(&json!({"plans": []}), &created));
    let (status, got) = call(case.state(), "POST", PLANS, Some(&good), Some(SELF)).await;
    assert_eq!(status, StatusCode::CREATED, "{got}");
    let calls = case.calls();
    assert_eq!(calls.len(), 1);
    let flags = "--check email --account work --select INBOX --json";
    assert!(calls[0].join(" ").ends_with(flags), "{calls:?}");

    for reason in [
        "a check runs every 5 minutes at most; give a longer interval",
        "`work` is not a mail account of this assistant",
        "`slack` is not available to an assistant as a check; only `email` is",
    ] {
        let case = Case::new(&["izzie"], &refuse(reason));
        let (status, got) = call(case.state(), "POST", PLANS, Some(&good), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{got}");
        assert_eq!(got["error"], reason);
    }

    let case = Case::new(&["izzie"], "exit 1\n");
    for bad in [
        Value::Null,
        json!({"source": "email", "account": "work", "tools": ["send"]}),
        json!({"source": "email", "account": "work", "selection": ["INBOX,News"]}),
    ] {
        let (status, got) = call(case.state(), "POST", PLANS, Some(&body(bad)), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{got}");
    }
    // Another site cannot post one in the owner's browser.
    let foreign = Some("http://attacker.example");
    let (status, got) = call(case.state(), "POST", PLANS, Some(&good), foreign).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{got}");
    assert!(case.calls().is_empty(), "nothing reached ta");
}

/// #12800: an edit keeps to `ta plan edit` on a listed plan; an account, or a
/// plan of another assistant, changes nothing.
#[tokio::test]
async fn an_edit_runs_ta_plan_edit_and_never_changes_the_account() {
    let id = "a1b2c3d4e5f6";
    let uri = format!("{PLANS}/{id}/edit");
    let listed = json!({"plans": [plan(id)]});
    let case = Case::new(&["izzie"], &respond(&listed, &plan(id)));
    let body = json!({"rule": {"kind": "every", "secs": 1800}, "selection": ["News"]}).to_string();
    let (status, got) = call(case.state(), "POST", &uri, Some(&body), Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got, json!({ "plan": plan(id) }));
    let edit = [
        "plan", "edit", id, "--every", "30m", "--select", "News", "--json",
    ];
    assert_eq!(case.calls().last().expect("a call"), &edit);

    let case = Case::new(&["izzie"], &respond(&listed, &plan(id)));
    let account = json!({"account": "home", "selection": ["News"]}).to_string();
    let (status, got) = call(case.state(), "POST", &uri, Some(&account), Some(SELF)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{got}");
    let why = got["error"].as_str().expect("error");
    assert!(why.contains("another account needs a new check"), "{why}");
    assert!(case.calls().is_empty(), "nothing reached ta");

    let other = format!("{PLANS}/ffffffffffff/edit");
    let (status, got) = call(case.state(), "POST", &other, Some(&body), Some(SELF)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{got}");
    assert!(case.calls().iter().all(|c| c[1] == "list"));
}

/// Criterion 2: no zone in the body sends no `--tz`; `ta`'s missing-zone
/// refusal comes back as a `400` with its message.
#[tokio::test]
async fn create_with_no_zone_is_400_with_the_cli_message() {
    let message = "no time zone: pass --tz <IANA zone> or set `timezone` in the user profile (ta config profile)";
    let case = Case::new(&["izzie"], &refuse(message));
    let request = json!({"instruction": "x", "rule": {"kind": "hourly"}});
    let (status, body) = call(
        case.state(),
        "POST",
        PLANS,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], message);
    assert_eq!(
        case.calls(),
        vec![vec![
            "plan",
            "add",
            "--assistant",
            "izzie",
            "--instruction",
            "x",
            "--hourly",
            "--json"
        ]]
    );
}

#[tokio::test]
async fn create_with_a_malformed_body_is_400_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&json!({"plans": []}), &json!({})));
    for bad in [
        "not json",
        r#"{"rule": {"kind": "hourly"}}"#,
        r#"{"instruction": "x", "rule": {"kind": "yearly"}}"#,
        r#"{"instruction": "x", "rule": {"kind": "hourly"}, "extra": 1}"#,
        r#"{"instruction": "x", "rule": {"kind": "every", "secs": 90}}"#,
        // See #13112: a thread link outside 1 to 64 of [A-Za-z0-9_-].
        r#"{"instruction": "x", "rule": {"kind": "hourly"}, "origin_thread": "thr/../x"}"#,
        r#"{"instruction": "x", "rule": {"kind": "hourly"}, "origin_thread": ""}"#,
        r#"{"instruction": "x", "rule": {"kind": "hourly"}, "origin_thread": 5}"#,
    ] {
        let (status, body) = call(case.state(), "POST", PLANS, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert!(body["error"].is_string(), "{bad}: {body}");
    }
    assert!(
        case.calls().is_empty(),
        "ta must not run on a malformed body"
    );
}

#[tokio::test]
async fn plans_for_an_unknown_id_is_404_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&json!({"plans": []}), &json!({})));
    let (status, body) = call(
        case.state(),
        "GET",
        "/api/console/assistants/nobody/plans",
        None,
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["available"], json!(["izzie"]));
    let (status, _) = call(
        case.state(),
        "GET",
        "/api/console/assistants/..%2Fx/plans",
        None,
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(case.calls().is_empty());
}

/// Criterion 2: no `ta` is `503` with a kind and no filesystem path.
#[tokio::test]
async fn plans_with_no_ta_binary_is_503_naming_no_path() {
    let case = Case::new(&["izzie"], "");
    let missing = case.root.join("bin").join("ta");
    let state = || case.state().with_assistants_ta_bin(missing.clone());
    let request = json!({"instruction": "x", "tz": "UTC", "rule": {"kind": "hourly"}}).to_string();
    for (method, body) in [("GET", None), ("POST", Some(request.as_str()))] {
        let (status, body) = call(state(), method, PLANS, body, Some(SELF)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method}: {body}");
        assert_eq!(body["kind"], "ta_missing");
        let text = body.to_string();
        assert!(
            !text.contains(&*case.root.to_string_lossy()),
            "{method} names a path: {text}"
        );
        assert!(!text.contains("/bin/"), "{method} names a path: {text}");
    }
}

/// Exit 1 (a store failure) is `502`; its stderr may name a path and stays
/// in the log.
#[tokio::test]
async fn a_store_failure_is_502_and_hides_stderr() {
    let case = Case::new(
        &["izzie"],
        "printf 'Error: plan store: cannot lock /tmp/secret-home/stores/plans.jsonl\\n' >&2\nexit 1\n",
    );
    let (status, body) = call(case.state(), "GET", PLANS, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["kind"], "ta_failed");
    assert!(!body.to_string().contains("secret-home"), "{body}");
    let case = Case::new(&["izzie"], "printf 'not json'\n");
    let (status, body) = call(case.state(), "GET", PLANS, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["kind"], "bad_output");
}

/// Criterion 1: delete, pause and resume run their verb with the plan id,
/// after `ta plan list` shows the plan is this assistant's.
#[tokio::test]
async fn delete_pause_and_resume_run_their_verb_on_this_assistants_plan() {
    let id = "a1b2c3d4e5f6";
    for (method, suffix, verb) in [
        ("DELETE", "", "delete"),
        ("POST", "/pause", "pause"),
        ("POST", "/resume", "resume"),
    ] {
        let changed = plan(id);
        let case = Case::new(
            &["izzie"],
            &respond(&json!({"plans": [plan(id)]}), &changed),
        );
        let uri = format!("{PLANS}/{id}{suffix}");
        let (status, body) = call(case.state(), method, &uri, None, Some(SELF)).await;
        assert_eq!(status, StatusCode::OK, "{verb}: {body}");
        assert_eq!(body, json!({ "plan": changed }));
        assert_eq!(
            case.calls(),
            vec![
                vec!["plan", "list", "--assistant", "izzie", "--json"],
                vec!["plan", verb, id, "--json"],
            ],
            "{verb}"
        );
    }
}

/// `ta plan delete <id>` finds a plan under any home, so the route checks
/// the plan is this assistant's first.
#[tokio::test]
async fn a_plan_of_another_assistant_is_404_and_unchanged() {
    let case = Case::new(
        &["izzie", "bob"],
        &respond(&json!({"plans": []}), &json!({})),
    );
    let uri = "/api/console/assistants/bob/plans/a1b2c3d4e5f6";
    let (status, body) = call(case.state(), "DELETE", uri, None, Some(SELF)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        case.calls(),
        vec![vec!["plan", "list", "--assistant", "bob", "--json"]]
    );
    let (status, _) = call(
        case.state(),
        "DELETE",
        &format!("{PLANS}/--json"),
        None,
        Some(SELF),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a plan id that reads as a flag"
    );
    assert_eq!(case.calls().len(), 1, "no ta call for a bad plan id");
}

/// Criterion 1: every write needs the console's own `Origin`; none runs `ta`.
#[tokio::test]
async fn plan_writes_need_the_consoles_origin() {
    let case = Case::new(
        &["izzie"],
        &respond(&json!({"plans": [plan("a1b2c3d4e5f6")]}), &json!({})),
    );
    let create = json!({"instruction": "x", "tz": "UTC", "rule": {"kind": "hourly"}}).to_string();
    for origin in [None, Some("http://evil.example")] {
        for (method, uri, body) in [
            ("POST", PLANS.to_owned(), Some(create.as_str())),
            ("DELETE", format!("{PLANS}/a1b2c3d4e5f6"), None),
            ("POST", format!("{PLANS}/a1b2c3d4e5f6/pause"), None),
            ("POST", format!("{PLANS}/a1b2c3d4e5f6/resume"), None),
            ("POST", format!("{PLANS}/a1b2c3d4e5f6/edit"), Some("{}")),
        ] {
            let (status, _) = call(case.state(), method, &uri, body, origin).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{method} {uri} with {origin:?}"
            );
        }
    }
    assert!(case.calls().is_empty(), "a refused write must not run ta");
}

/// Criterion 1: the bare router, with no gated listener, refuses every plan
/// route.
#[tokio::test]
async fn ungated_listener_cannot_reach_the_plan_routes() {
    let case = Case::new(
        &["izzie"],
        &respond(&json!({"plans": [plan("a1b2c3d4e5f6")]}), &json!({})),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let app = build_router(case.state());
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    for (method, path) in [
        ("GET", PLANS.to_owned()),
        ("POST", PLANS.to_owned()),
        ("DELETE", format!("{PLANS}/a1b2c3d4e5f6")),
        ("POST", format!("{PLANS}/a1b2c3d4e5f6/pause")),
        ("POST", format!("{PLANS}/a1b2c3d4e5f6/resume")),
        ("POST", format!("{PLANS}/a1b2c3d4e5f6/edit")),
    ] {
        let status = client
            .request(method.parse().expect("method"), format!("{base}{path}"))
            .header("origin", base.clone())
            .header("content-type", "application/json")
            .body(json!({"instruction": "x", "tz": "UTC", "rule": {"kind": "hourly"}}).to_string())
            .send()
            .await
            .expect("send")
            .status();
        assert_eq!(
            status.as_u16(),
            403,
            "{method} {path} on an ungated listener"
        );
    }
    server.abort();
    assert!(case.calls().is_empty());
}
