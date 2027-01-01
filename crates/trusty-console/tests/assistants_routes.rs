//! `GET /api/console/assistants` and `/api/console/assistants/{id}/turns`
//! through the real router (#11747).
//!
//! Why: the Trusty Assistants page reads both routes; these cases prove the
//! listing rule `ta list` applies, the turn tail, and the refusals.
//! What: a temp assistants root per case, seeded with fake instance homes and
//! turn logs, and a `build_router` pointed at it through
//! `AppState::with_assistants_root`, served behind the loopback guard.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Serve `router` as a real loopback listener's guard would (#11748: the
/// assistants routes answer only a request a gated listener admitted).
/// Returns the guarded router and the `Host` it answers to.
async fn on_loopback(router: axum::Router) -> (axum::Router, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(router, &listener).expect("loopback guard");
    (router, host)
}

async fn get(root: &Path, uri: &str) -> (StatusCode, Value) {
    let (router, host) = on_loopback(build_router(
        AppState::new(vec![]).with_assistants_root(root.to_path_buf()),
    ))
    .await;
    let resp = router
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", host)
                // #14320: the console page's read header.
                .header("x-ta-console-read", "1")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("{uri}: not JSON ({e}): {}", String::from_utf8_lossy(&bytes)));
    (status, body)
}

/// An instance home: a directory holding `instructions.md`.
fn instance(root: &Path, id: &str) {
    let home = root.join(id);
    std::fs::create_dir_all(&home).expect("mkdir");
    std::fs::write(home.join("instructions.md"), "be helpful\n").expect("write");
}

fn turn(n: usize) -> String {
    format!(r#"{{"v":1,"at":"2026-11-23T00:00:{n:02}Z","question":"q{n}","answer":"a{n}"}}"#)
}

fn write_log(root: &Path, id: &str, body: &str) {
    let stores = root.join(id).join("stores");
    std::fs::create_dir_all(&stores).expect("mkdir");
    std::fs::write(stores.join("ask-turns.jsonl"), body).expect("write");
}

/// AC1: exactly what `ta list` names; non-instance entries are absent.
#[tokio::test]
async fn list_names_only_instance_homes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    instance(root, "izzie");
    instance(root, "bob");
    std::fs::create_dir_all(root.join("OKG")).expect("mkdir");
    std::fs::write(root.join("OKG").join("instructions.md"), "x").expect("write");
    std::fs::create_dir_all(root.join("bob-kb")).expect("mkdir");
    std::fs::write(root.join("memory-bindings.lock"), "").expect("write");
    std::fs::write(root.join("README.md"), "# root\n").expect("write");
    // A directory whose `instructions.md` is itself a directory is no home.
    std::fs::create_dir_all(root.join("hollow").join("instructions.md")).expect("mkdir");

    let (status, body) = get(root, "/api/console/assistants").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "instances": [{ "id": "bob" }, { "id": "izzie" }] })
    );
}

#[tokio::test]
async fn list_on_a_missing_root_is_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (status, body) = get(&dir.path().join("absent"), "/api/console/assistants").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "instances": [] }));
}

/// AC2: more than N records returns N — the newest, oldest first.
#[tokio::test]
async fn turns_returns_the_last_n_oldest_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let log: String = (1..=5).map(|n| turn(n) + "\n").collect();
    write_log(dir.path(), "izzie", &log);

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "instance": "izzie",
            "order": "oldest_first",
            "limit": 2,
            "total": 5,
            "skipped": 0,
            "truncated": false,
            "turns": [
                { "at": "2026-11-23T00:00:04Z", "question": "q4", "answer": "a4" },
                { "at": "2026-11-23T00:00:05Z", "question": "q5", "answer": "a5" },
            ],
        })
    );

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], 20);
    assert_eq!(body["turns"].as_array().map(Vec::len), Some(5));

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// #13112: a logged `asked_at` is served; an older line without one still
/// reads and is served without the key.
#[tokio::test]
async fn turns_serves_asked_at_and_reads_a_line_without_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let new = r#"{"v":1,"at":"2026-11-23T05:01:00Z","asked_at":"2026-11-23T04:59:00Z","question":"q2","answer":"a2"}"#;
    write_log(dir.path(), "izzie", &format!("{}\n{new}\n", turn(1)));

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (body["total"].clone(), body["skipped"].clone()),
        (json!(2), json!(0))
    );
    assert_eq!(
        body["turns"],
        json!([
            { "at": "2026-11-23T00:00:01Z", "question": "q1", "answer": "a1" },
            {
                "at": "2026-11-23T05:01:00Z",
                "asked_at": "2026-11-23T04:59:00Z",
                "question": "q2",
                "answer": "a2",
            },
        ])
    );
}

#[tokio::test]
async fn turns_on_a_missing_log_is_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["turns"], json!([]));
    assert_eq!(
        (body["total"].clone(), body["skipped"].clone()),
        (json!(0), json!(0))
    );
}

/// Fail-open check: a bad line is skipped and counted, never a 500 or silent.
#[tokio::test]
async fn turns_counts_a_malformed_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_log(
        dir.path(),
        "izzie",
        &format!("{}\n{{\"v\":1,\"at\":\n{}\n", turn(1), turn(2)),
    );
    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);
    assert_eq!(body["skipped"], 1);
    assert_eq!(body["turns"].as_array().map(Vec::len), Some(2));
}

/// AC3: an unknown id is 404 naming the available instances.
#[tokio::test]
async fn turns_for_an_unknown_id_is_404_with_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    instance(dir.path(), "bob");
    std::fs::create_dir_all(dir.path().join("bob-kb")).expect("mkdir");
    for id in ["ghost", "bob-kb"] {
        let (status, body) = get(dir.path(), &format!("/api/console/assistants/{id}/turns")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert_eq!(body["id"], id);
        assert_eq!(body["available"], json!(["bob", "izzie"]));
        assert!(body["error"].as_str().is_some_and(|e| e.contains(id)));
    }
}

/// Traversal and invalid ids are 400 before any filesystem access: the root
/// here is a regular file, so any read of it would answer 500, not 400.
#[tokio::test]
async fn turns_refuses_traversal_before_the_filesystem() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("not-a-directory");
    std::fs::write(&root, "").expect("write");
    for id in ["..", "%2E%2E", "..%2Fetc", "a%2Fb", "Izzie", "a%20b", "%00"] {
        let (status, body) = get(&root, &format!("/api/console/assistants/{id}/turns")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}: {body}");
        assert!(body["error"].is_string(), "{id}: {body}");
    }
    // The control: a valid id does reach the filesystem, and fails there.
    let (status, _) = get(&root, "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

/// #11747: a log larger than the 4 MiB window answers its newest records,
/// says it was truncated, and counts only whole lines inside the window — the
/// partial first line is dropped, not skipped.
#[tokio::test]
async fn turns_reads_only_the_tail_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    // ~1 KiB lines; 5000 of them is ~5 MiB, past the 4 MiB window, and the
    // window edge lands inside a line because the width does not divide it.
    let pad = "x".repeat(1000);
    let log: String = (0..5000)
        .map(|n| format!(r#"{{"v":1,"at":"t{n}","question":"{pad}","answer":"a{n}"}}"#) + "\n")
        .collect();
    assert!(log.len() > 4 * 1024 * 1024);
    write_log(dir.path(), "izzie", &log);

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["truncated"], true);
    assert_eq!(
        body["skipped"], 0,
        "the window's partial first line is not a bad line"
    );
    let total = body["total"].as_u64().expect("total");
    assert!(
        total < 5000 && total > 3000,
        "only the window is counted: {total}"
    );
    let ats: Vec<_> = body["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .map(|t| t["at"].clone())
        .collect();
    assert_eq!(ats, [json!("t4998"), json!("t4999")]);
}

/// #11747: a FIFO at the log path must not hang the request.
#[cfg(unix)]
#[tokio::test]
async fn turns_on_a_fifo_returns_promptly() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let stores = dir.path().join("izzie").join("stores");
    std::fs::create_dir_all(&stores).expect("mkdir");
    let fifo = std::ffi::CString::new(
        stores
            .join("ask-turns.jsonl")
            .into_os_string()
            .into_encoded_bytes(),
    )
    .expect("path");
    // SAFETY: `fifo` is a valid NUL-terminated path for the call's duration.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");

    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        get(dir.path(), "/api/console/assistants/izzie/turns"),
    )
    .await;
    let Ok((status, body)) = answer else {
        // Release a reader stuck on the blocking pool, so the runtime's drop
        // does not hang the suite, then fail.
        drop(
            std::fs::OpenOptions::new()
                .write(true)
                .open(stores.join("ask-turns.jsonl")),
        );
        panic!("a FIFO log must not hang the request");
    };
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        body["error"],
        "cannot read the turn log: the turn log is not a regular file"
    );
}

/// #11747: a symlink to a directory or a device is refused, not read, and the
/// body names no path.
#[cfg(unix)]
#[tokio::test]
async fn turns_refuses_a_non_regular_log() {
    for target in ["dir", "/dev/null"] {
        let dir = tempfile::tempdir().expect("tempdir");
        instance(dir.path(), "izzie");
        let stores = dir.path().join("izzie").join("stores");
        std::fs::create_dir_all(&stores).expect("mkdir");
        let target = if target == "dir" {
            let d = dir.path().join("elsewhere");
            std::fs::create_dir_all(&d).expect("mkdir");
            d
        } else {
            std::path::PathBuf::from(target)
        };
        std::os::unix::fs::symlink(&target, stores.join("ask-turns.jsonl")).expect("symlink");

        let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{target:?}: {body}"
        );
        let error = body["error"].as_str().expect("error");
        assert_eq!(
            error,
            "cannot read the turn log: the turn log is not a regular file"
        );
        assert!(!error.contains('/'), "the body names no path: {error}");
    }
}

/// A `ta` thread file body: one turn in `state`, with `reply` when done.
fn thread_json(origin: &str, key: &str, state: &str, at: &str, reply: Option<&str>) -> String {
    let mut turn = json!({
        "turn_id": "t1",
        "text": format!("run {key}"),
        "at": at,
        "reply": reply,
        "state": state,
    });
    if state == "failed" {
        turn["error"] = json!("no reply within 60 s");
    }
    json!({
        "id": "thr_0000000000000000",
        "assistant": "izzie",
        "origin": origin,
        "key": key,
        "created": "2026-11-23T00:00:00+00:00",
        "turns": [turn],
    })
    .to_string()
}

/// Write `body` as `<home>/stores/threads/<name>`.
fn write_thread(root: &Path, id: &str, name: &str, body: &str) {
    let threads = root.join(id).join("stores").join("threads");
    std::fs::create_dir_all(&threads).expect("mkdir");
    std::fs::write(threads.join(name), body).expect("write");
}

/// #13112: a finished scheduled run is served with `origin: "scheduled"`,
/// in time order with the ordinary turns; a failed run and a non-plan thread
/// are not served, and an ordinary turn carries no origin.
#[tokio::test]
async fn turns_serves_finished_scheduled_turns_with_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ordinary = r#"{"v":1,"at":"2026-11-23T00:00:30+00:00","question":"q1","answer":"a1"}"#;
    write_log(dir.path(), "izzie", &format!("{ordinary}\n"));
    let done = thread_json(
        "task",
        "plan_p1@100",
        "done",
        "2026-11-23T00:00:10+00:00",
        Some("ok"),
    );
    write_thread(dir.path(), "izzie", "thr_aaaaaaaaaaaaaaaa.json", &done);
    let failed = thread_json(
        "task",
        "plan_p2@100",
        "failed",
        "2026-11-23T00:00:20+00:00",
        None,
    );
    write_thread(dir.path(), "izzie", "thr_bbbbbbbbbbbbbbbb.json", &failed);
    let architect = thread_json(
        "architect",
        "plan_p3@100",
        "done",
        "2026-11-23T00:00:40+00:00",
        Some("no"),
    );
    write_thread(dir.path(), "izzie", "thr_cccccccccccccccc.json", &architect);

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["total"].clone(), body["skipped"].clone()),
        (json!(2), json!(0))
    );
    assert_eq!(
        body["turns"],
        json!([
            {
                "at": "2026-11-23T00:00:10+00:00",
                "asked_at": "2026-11-23T00:00:00+00:00",
                "question": "run plan_p1@100",
                "answer": "ok",
                "origin": "scheduled",
                "plan": "p1",
            },
            { "at": "2026-11-23T00:00:30+00:00", "question": "q1", "answer": "a1" },
        ])
    );

    // The limit keeps the newest of the merged turns.
    let (_, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=1").await;
    assert_eq!(body["turns"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["turns"][0]["question"], "q1");
}

/// A `created` line of a plan as `ta` writes one; `check` for a routine check.
fn created(id: &str, title: &str, check: bool) -> Value {
    let mut line = json!({
        "kind": "created", "v": 1, "id": id, "at": "2026-11-23T00:00:00Z",
        "assistant": "izzie", "title": title, "instruction": "Tell me what is new",
        "rule": {"kind": "every", "secs": 900}, "tz": "UTC", "next_run": null,
    });
    if check {
        line["check"] = json!({"source": "email", "account": "demo", "selection": ["INBOX"]});
    }
    line
}

/// A `settled` line of `id`; `items` for a look that worked, else the reason.
fn settled(id: &str, minute: u32, end: Result<u32, &str>) -> Value {
    let at = format!("2026-11-23T00:{minute:02}:05.250Z");
    let slot = format!("2026-11-23T00:{minute:02}:00Z");
    let mut line = json!({"kind": "settled", "v": 1, "id": id, "at": at, "slot": slot});
    match end {
        Ok(items) => {
            line["state"] = json!("done");
            line["check"] = json!({"items": items, "position": {"after": slot}});
        }
        Err(why) => {
            line["state"] = json!("failed");
            line["error"] = json!(why);
        }
    }
    line
}

/// Write `lines` as `<home>/stores/plans.jsonl`.
fn write_plans(root: &Path, id: &str, lines: &[Value]) {
    let stores = root.join(id).join("stores");
    std::fs::create_dir_all(&stores).expect("mkdir");
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(stores.join("plans.jsonl"), text).expect("write");
}

/// #14492: an answer of the Architect is served as it is recorded, with the
/// key of the chat that asked; no other line of the request file is served.
#[tokio::test]
async fn turns_serves_an_answer_of_the_architect_with_its_chat() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_log(dir.path(), "izzie", &format!("{}\n", turn(1)));
    let line = |kind: &str, thread: &str, text: &str| {
        json!({"kind": kind, "v": 1, "at": "2026-11-23T00:01:00+00:00", "key": "k", "thread": thread,
               "id": "arch-1", "ts": "t", "text": text})
    };
    let lines = [
        line("intent", "ta-ask:izzie:thr_a", "Task: new\nx"),
        line("answer", "ta-ask:izzie:thr_a", "Yes.\n**Merge** it."),
        line("answer", "ta-ask:izzie", "asked outside a chat"),
    ];
    let mut text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    text.push_str("not json\n");
    let path = dir.path().join("izzie/stores/architect-requests.jsonl");
    std::fs::write(path, text).expect("write");

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["total"].clone(), body["skipped"].clone()),
        (json!(3), json!(1))
    );
    let question = "Message arch-1 to the Architect";
    let at = "2026-11-23T00:01:00+00:00";
    assert_eq!(
        body["turns"],
        json!([
            {"at": "2026-11-23T00:00:01Z", "question": "q1", "answer": "a1"},
            {"at": at, "question": question, "answer": "Yes.\n**Merge** it.",
             "origin": "architect", "thread_key": "thr_a"},
            {"at": at, "question": question, "answer": "asked outside a chat",
             "origin": "architect"},
        ])
    );
}

/// #12800: the result of a routine check is served with the check's name; the
/// messages its turn carried are not. Every other event thread stays out,
/// also one whose key looks like a plan's.
#[tokio::test]
async fn turns_serves_a_check_result_and_no_other_event() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let plans = [
        created("c1", "New post", true),
        created("p1", "Plain", false),
    ];
    write_plans(dir.path(), "izzie", &plans);
    for (n, key) in [
        "plan_c1@100",
        "handoff_finished:k1",
        "plan_p1@100",
        "plan_unknown@100",
        "plan_c1@soon",
    ]
    .iter()
    .enumerate()
    {
        let at = "2026-11-23T00:15:09+00:00";
        let body = thread_json("event", key, "done", at, Some("2 new messages"));
        write_thread(dir.path(), "izzie", &format!("thr_{n:016}.json"), &body);
    }

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["turns"],
        json!([{
            "at": "2026-11-23T00:15:09+00:00",
            "asked_at": "2026-11-23T00:00:00+00:00",
            "question": "Routine check \"New post\"",
            "answer": "2 new messages",
            "origin": "scheduled",
            "plan": "c1",
            "check": {"title": "New post", "failed": false},
        }])
    );
    assert_eq!((&body["total"], &body["skipped"]), (&json!(1), &json!(0)));
}

/// #12800: a check that failed is served as a failure, once per reason until
/// it works again, also with no thread file at all. Nothing new, a plan the
/// owner paused meanwhile and the failure of an ordinary plan are not served.
#[tokio::test]
async fn turns_serves_a_check_failure_once_and_nothing_new_never() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let home = dir.path().join("izzie");
    let path = format!("cannot read {}/config.toml or /srv/other/x", home.display());
    let lines = [
        created("c1", "New post", true),
        created("p1", "Plain", false),
        settled("c1", 15, Ok(0)),
        settled("c1", 16, Err("no answer in 30 s")),
        settled("c1", 17, Err("no answer in 30 s")),
        settled("p1", 18, Err("an ordinary plan")),
        settled(
            "c1",
            19,
            Err("plan deleted or paused after its claim; not posted"),
        ),
        settled("c1", 20, Err(&path)),
        settled("c1", 21, Ok(0)),
        settled("c1", 22, Err("no answer in 30 s")),
    ];
    write_plans(dir.path(), "izzie", &lines);

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let turns = body["turns"].as_array().expect("turns");
    let shown: Vec<(&str, &str)> = turns
        .iter()
        .filter_map(|t| Some((t["at"].as_str()?, t["answer"].as_str()?)))
        .collect();
    let failed = |why: &str| {
        format!("This check failed: {why}. The next run looks for the same messages again.")
    };
    let (hang, hidden) = (
        failed("no answer in 30 s"),
        failed("cannot read <assistant home>/config.toml or <path>"),
    );
    assert_eq!(
        shown,
        [
            ("2026-11-23T00:16:05.250Z", hang.as_str()),
            ("2026-11-23T00:20:05.250Z", hidden.as_str()),
            ("2026-11-23T00:22:05.250Z", hang.as_str()),
        ]
    );
    for turn in turns {
        assert_eq!(turn["check"], json!({"title": "New post", "failed": true}));
        assert_eq!(turn["plan"], "c1");
    }
    let (_, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=1").await;
    assert_eq!(body["turns"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["total"], 3);
}

/// #13112: more finished plan threads than `limit` keep only the newest
/// `limit` turns; `total` still counts every finished one read.
#[tokio::test]
async fn turns_keeps_only_the_newest_limit_scheduled_turns() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    for (n, file) in ["aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb", "cccccccccccccccc"]
        .iter()
        .enumerate()
    {
        let done = thread_json(
            "task",
            &format!("plan_p{n}@100"),
            "done",
            &format!("2026-11-23T00:00:{:02}+00:00", 10 * (n + 1)),
            Some("ok"),
        );
        write_thread(dir.path(), "izzie", &format!("thr_{file}.json"), &done);
    }

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["total"].clone(), body["skipped"].clone()),
        (json!(3), json!(0))
    );
    let questions: Vec<&str> = body["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .filter_map(|t| t["question"].as_str())
        .collect();
    assert_eq!(questions, ["run plan_p1@100", "run plan_p2@100"]);
}

/// #13112: an unreadable thread file is skipped and counted, never a 500.
#[tokio::test]
async fn turns_skips_and_counts_a_malformed_thread_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_log(dir.path(), "izzie", &format!("{}\n", turn(1)));
    write_thread(
        dir.path(),
        "izzie",
        "thr_aaaaaaaaaaaaaaaa.json",
        "{\"origin\":",
    );
    let done = thread_json(
        "task",
        "plan_p1@100",
        "done",
        "2026-11-23T00:00:10Z",
        Some("ok"),
    );
    write_thread(dir.path(), "izzie", "thr_bbbbbbbbbbbbbbbb.json", &done);

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skipped"], 1);
    assert_eq!(body["total"], 2);
    assert_eq!(body["turns"][1]["origin"], "scheduled");
    assert_eq!(body["turns"][1]["answer"], "ok");
}

/// #13112: a thread-file symlink that leaves the stores directory is not
/// read; it is skipped and counted.
#[cfg(unix)]
#[tokio::test]
async fn turns_refuses_a_thread_symlink_outside_the_stores() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let outside = dir.path().join("outside.json");
    let done = thread_json(
        "task",
        "plan_p1@100",
        "done",
        "2026-11-23T00:00:10Z",
        Some("leak"),
    );
    std::fs::write(&outside, done).expect("write");
    let threads = dir.path().join("izzie").join("stores").join("threads");
    std::fs::create_dir_all(&threads).expect("mkdir");
    std::os::unix::fs::symlink(&outside, threads.join("thr_aaaaaaaaaaaaaaaa.json"))
        .expect("symlink");

    let (status, body) = get(dir.path(), "/api/console/assistants/izzie/turns").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["turns"], json!([]));
    assert_eq!(body["skipped"], 1);
}

// ─── #14811: GET /api/console/assistants/{id}/status ─────────────────────────

/// A root holding `izzie` and a `0700` data dir for its socket.
struct StatusRig {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl StatusRig {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        instance(root.path(), "izzie");
        let data = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        Self { root, data }
    }

    /// A `0600` daemon socket for `izzie` that answers one connection with
    /// `reply` and returns the request line it read.
    fn daemon(&self, reply: &str) -> tokio::task::JoinHandle<String> {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let path = self.data.path().join("trusty-agents-izzie.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let reply = format!("{reply}\n");
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read)
                .read_line(&mut line)
                .await
                .expect("read");
            write.write_all(reply.as_bytes()).await.expect("write");
            line
        })
    }

    /// GET `uri`, with the page's read header when `page` is set.
    async fn get(&self, uri: &str, page: bool) -> (StatusCode, Value) {
        let state = AppState::new(vec![])
            .with_assistants_root(self.root.path().to_path_buf())
            .with_assistants_data_dir(self.data.path().to_path_buf());
        let (router, host) = on_loopback(build_router(state)).await;
        let mut req = Request::builder().uri(uri).header("host", host);
        if page {
            req = req.header("x-ta-console-read", "1");
        }
        let resp = router
            .oneshot(req.body(Body::empty()).expect("request"))
            .await
            .expect("router response");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!("{uri}: not JSON ({e}): {}", String::from_utf8_lossy(&bytes))
        });
        (status, body)
    }
}

const STATUS_URI: &str = "/api/console/assistants/izzie/status";

/// A current daemon's status reply, with `features` as given (`None`: no key).
fn status_reply(features: Option<Value>) -> String {
    let mut reply = json!({
        "instance": "izzie", "version": "0.9.0", "commit": "abc1234",
        "commit_full": "abc1234abc1234abc1234abc1234abc1234abcde",
        "commit_date": "2026-12-22T06:00:00-05:00", "dirty": false, "pid": 77
    });
    if let Some(features) = features {
        reply["features"] = features;
    }
    reply.to_string()
}

/// #14811: the daemon's list passes through unchanged, unknown strings and
/// order included; the console adds and drops nothing. The route sends the
/// status request, and needs the owner rule of `/turns`.
#[tokio::test]
async fn status_passes_the_daemons_features_verbatim() {
    let rig = StatusRig::new();
    let features = json!(["later_feature", "spoken_turn_v1", "zz-unknown"]);
    let daemon = rig.daemon(&status_reply(Some(features.clone())));
    let (status, body) = rig.get(STATUS_URI, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "instance": "izzie", "running": true, "features": features })
    );
    let sent = daemon.await.expect("daemon");
    assert_eq!(sent, "{\"protocol\":6,\"op\":\"status\"}\n");

    // A list without the feature passes through as it is, so it reads as no.
    let rig = StatusRig::new();
    let _daemon = rig.daemon(&status_reply(Some(json!(["other"]))));
    let (_, body) = rig.get(STATUS_URI, true).await;
    assert_eq!(body["features"], json!(["other"]), "{body}");

    // The owner guard: no page header and no Origin is refused before any dial.
    let rig = StatusRig::new();
    let (status, body) = rig.get(STATUS_URI, false).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// #14811: a daemon with no `features` key (#13064 up to #14811), one built
/// before the status op (its `protocol_mismatch` refusal), and an unreadable
/// or malformed reply all have no features.
#[tokio::test]
async fn status_of_an_older_daemon_has_no_features() {
    let mismatch = json!({"protocol": 4, "daemon_pid": 9, "outcome": "error",
        "kind": "protocol_mismatch", "message": "this daemon speaks 1 to 5"})
    .to_string();
    for (reply, running) in [
        (status_reply(None), true),
        (mismatch, false),
        ("not json".to_string(), false),
        (status_reply(Some(json!("spoken_turn_v1"))), false),
        (status_reply(Some(json!([1, "spoken_turn_v1"]))), false),
    ] {
        let rig = StatusRig::new();
        let _daemon = rig.daemon(&reply);
        let (status, body) = rig.get(STATUS_URI, true).await;
        assert_eq!(status, StatusCode::OK, "{reply}: {body}");
        assert_eq!(
            body,
            json!({ "instance": "izzie", "running": running, "features": [] }),
            "{reply}"
        );
    }
}

/// #14811: no socket, or one nobody serves, is not running with no features.
#[tokio::test]
async fn status_with_no_daemon_is_not_running_and_has_no_features() {
    let rig = StatusRig::new();
    let (status, body) = rig.get(STATUS_URI, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "instance": "izzie", "running": false, "features": [] })
    );
    let path = rig.data.path().join("trusty-agents-izzie.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).expect("bind"));
    let (status, body) = rig.get(STATUS_URI, true).await;
    assert_eq!(
        (status, body["running"].clone()),
        (StatusCode::OK, json!(false))
    );
}

/// #14811: an unknown id is `404` with the names, and a bad id `400`.
#[tokio::test]
async fn status_for_an_unknown_id_is_404() {
    let rig = StatusRig::new();
    let (status, body) = rig.get("/api/console/assistants/ghost/status", true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["available"], json!(["izzie"]));
    let (status, body) = rig.get("/api/console/assistants/..%2Fx/status", true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}
