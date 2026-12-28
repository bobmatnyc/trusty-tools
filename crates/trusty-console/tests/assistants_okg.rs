//! The read routes over an assistant's knowledge tree, through the real
//! router (#14392).
//!
//! Why: each route runs `ta okg` as a subprocess; these cases prove the
//! argument lists, the status of each refusal, the limits and that a newer
//! typeahead ends an older one, with no real `ta` and no user data.
//! What: the fake `ta` of `support/settings_ta.rs`; requests go through the
//! production loopback guard.
//! Test: this file IS the test.
#![cfg(unix)]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

#[path = "support/settings_ta.rs"]
mod settings_ta;

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use settings_ta::{Case, SELF, call, refuse, respond, words};
use trusty_console::server::AppState;

const VERBS: [&str; 6] = ["types", "list", "suggest", "search", "neighbours", "show"];

/// An answer as `ta okg … --json` prints one (synthetic values).
fn page() -> Value {
    json!({"version": 1, "command": "list", "instance": "izzie", "total": 1,
           "limit": 50, "next_cursor": null, "skipped": {"total": 0, "reasons": {}},
           "items": [{"id": "people/one", "title": "One", "type": "person"}]})
}

/// A responder printing the JSON refusal of `kind` and exiting `code`.
fn json_refusal(kind: &str, code: i32) -> String {
    let line = json!({"version": 1, "error": {"kind": kind, "message": "no entry people/one"}});
    format!("printf '%s' '{line}'\necho 'Error: no entry people/one' >&2\nexit {code}\n")
}

/// A smallest body `verb` accepts.
fn body_of(verb: &str) -> Value {
    match verb {
        "suggest" | "search" => json!({"query": "har"}),
        "neighbours" | "show" => json!({"id": "people/one"}),
        _ => json!({}),
    }
}

async fn read(state: AppState, verb: &str, body: &Value) -> (StatusCode, Value) {
    let uri = format!("/api/console/assistants/izzie/okg/{verb}");
    call(state, "POST", &uri, Some(&body.to_string()), Some(SELF)).await
}

/// [`read`] as a task of its own.
fn spawn_read(
    state: &AppState,
    verb: &'static str,
) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    let state = state.clone();
    tokio::spawn(async move { read(state, verb, &body_of(verb)).await })
}

/// Wait up to 20 s for `done`.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} did not happen");
}

/// Whether process `pid` still runs; a killed one may stay a zombie for a while.
fn runs(pid: &str) -> bool {
    let ps = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&ps.stdout).trim().to_owned();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// Every field of a request reaches `ta` as one argument, and the answer is
/// served as `ta` printed it.
#[tokio::test]
async fn each_read_runs_its_ta_verb() {
    let paged = |fields: Value| {
        let mut body = json!({"limit": 20, "cursor": "20.0123456789abcdef"});
        for (key, value) in fields.as_object().expect("an object") {
            body[key] = value.clone();
        }
        body
    };
    let rows: [(&str, Value, &[&str]); 6] = [
        ("types", json!({}), &[]),
        ("list", json!({"type": "person"}), &["--type=person"]),
        ("suggest", json!({"query": "har"}), &["--", "har"]),
        (
            "search",
            json!({"query": "harbour fees"}),
            &["--", "harbour fees"],
        ),
        (
            "neighbours",
            json!({"id": "people/one"}),
            &["--", "people/one"],
        ),
        ("show", json!({"id": "people/one"}), &["--", "people/one"]),
    ];
    for (verb, fields, tail) in rows {
        let case = Case::new(&["izzie"], &respond(&page()));
        for body in [fields.clone(), paged(fields)] {
            let (status, reply) = read(case.state(), verb, &body).await;
            assert_eq!(status, StatusCode::OK, "{verb}: {reply}");
            assert_eq!(reply, page(), "{verb}");
        }
        let plain = [&["okg", verb, "izzie", "--json"][..], tail].concat();
        let flags = ["--limit=20", "--cursor=20.0123456789abcdef"];
        let full = [&["okg", verb, "izzie", "--json"][..], &flags[..], tail].concat();
        assert_eq!(case.calls(), [words(&plain), words(&full)], "{verb}");
    }
}

/// A query, an id or a type that looks like a flag or a shell word arrives as
/// that text.
#[tokio::test]
async fn text_that_looks_like_a_flag_stays_text() {
    let case = Case::new(&["izzie"], &respond(&page()));
    let texts = ["--limit", "-h", "--", "$(touch x)", "a'b\"c;d", "ä ö"];
    for text in texts {
        let (status, reply) = read(case.state(), "suggest", &json!({"query": text})).await;
        assert_eq!(status, StatusCode::OK, "{text}: {reply}");
        let (status, reply) = read(case.state(), "show", &json!({"id": text})).await;
        assert_eq!(status, StatusCode::OK, "{text}: {reply}");
        let (status, reply) = read(case.state(), "list", &json!({"type": text})).await;
        assert_eq!(status, StatusCode::OK, "{text}: {reply}");
    }
    let mut expected = Vec::new();
    for text in texts {
        expected.push(words(&["okg", "suggest", "izzie", "--json", "--", text]));
        expected.push(words(&["okg", "show", "izzie", "--json", "--", text]));
        let kind = format!("--type={text}");
        expected.push(words(&["okg", "list", "izzie", "--json", &kind]));
    }
    assert_eq!(case.calls(), expected);
}

/// Refused with `400` before `ta` runs; the reply repeats no value.
#[tokio::test]
async fn a_bad_request_is_refused_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&page()));
    let long = "x".repeat(257);
    let long_id = "x".repeat(1_025);
    let rows = [
        ("types", json!([])),
        ("types", json!({"query": "zebra"})),
        ("types", json!({"limit": 0})),
        ("types", json!({"limit": 201})),
        ("types", json!({"limit": -1})),
        ("types", json!({"cursor": "1.\u{e9}"})),
        ("types", json!({"cursor": "1".repeat(65)})),
        ("list", json!({"id": "zebra"})),
        ("list", json!({"type": ""})),
        ("suggest", json!({})),
        ("suggest", json!({"query": "  "})),
        ("suggest", json!({"query": long})),
        ("suggest", json!({"query": "zebra\u{0}"})),
        ("suggest", json!({"query": "-V"})),
        ("search", json!({"query": "--version"})),
        ("search", json!({"query": "zebra", "type": "person"})),
        ("search", json!({"query": "zebra", "zebra": 1})),
        ("neighbours", json!({"query": "zebra"})),
        ("show", json!({"id": "-V"})),
        ("show", json!({"id": long_id})),
    ];
    for (verb, body) in rows {
        let (status, reply) = read(case.state(), verb, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{verb} {body}: {reply}");
        assert_eq!(reply["kind"], "invalid_input", "{verb} {body}");
        assert!(!reply.to_string().contains("zebra"), "{verb}: {reply}");
    }
    let query = "x".repeat(9_000);
    let (status, reply) = read(case.state(), "search", &json!({"query": query})).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{reply}");
    assert_eq!(reply["kind"], "too_large");
    assert_eq!(case.calls().len(), 0);
}

/// An assistant that is not listed, or no id at all, is refused by the check
/// the other assistant routes use, before `ta` runs.
#[tokio::test]
async fn an_unknown_assistant_is_refused_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&page()));
    for verb in VERBS {
        let body = body_of(verb).to_string();
        for (id, expected) in [("ghost", 404), ("..%2Fizzie", 400), ("IZZIE", 400)] {
            let uri = format!("/api/console/assistants/{id}/okg/{verb}");
            let (status, reply) = call(case.state(), "POST", &uri, Some(&body), Some(SELF)).await;
            assert_eq!(status.as_u16(), expected, "{uri}: {reply}");
        }
    }
    assert_eq!(case.calls().len(), 0);
}

#[tokio::test]
async fn each_refusal_kind_has_its_status() {
    for (kind, code, expected) in [
        ("not_found", 2, 404),
        ("ambiguous", 2, 409),
        ("changed", 2, 409),
        ("invalid_input", 2, 400),
        ("unreadable", 1, 500),
    ] {
        let case = Case::new(&["izzie"], &json_refusal(kind, code));
        for verb in VERBS {
            let (status, reply) = read(case.state(), verb, &body_of(verb)).await;
            assert_eq!(status.as_u16(), expected, "{verb} {kind}: {reply}");
            assert_eq!(reply["kind"], kind, "{verb}");
            assert_eq!(reply["instance"], "izzie", "{verb}");
            // The text is the console's own: `ta`'s can hold an entry id.
            assert!(reply["error"].as_str().is_some_and(|t| !t.is_empty()));
            assert!(!reply.to_string().contains("people/one"), "{reply}");
        }
    }
}

/// A `ta` without these verbs refuses in text only; its text is not served.
#[tokio::test]
async fn a_missing_or_old_ta_is_a_clear_503() {
    let case = Case::new(&["izzie"], &refuse("unrecognized subcommand"));
    let (status, reply) = read(case.state(), "show", &body_of("show")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    assert_eq!(reply["kind"], "ta_outdated");
    assert!(!reply.to_string().contains("unrecognized"), "{reply}");
    let gone = case
        .state()
        .with_assistants_ta_bin("/nonexistent/ta".into());
    let (status, reply) = read(gone, "types", &json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    assert_eq!(reply["kind"], "ta_missing");
}

/// An answer of another assistant or version, no JSON, an unknown refusal and
/// a crash are `502`, never an empty or foreign answer.
#[tokio::test]
async fn an_unusable_answer_is_502() {
    let mut other = page();
    other["instance"] = json!("other");
    let mut newer = page();
    newer["version"] = json!(2);
    for script in [
        respond(&other),
        respond(&newer),
        respond(&json!([1])),
        "echo 'ta 9.9.9'\n".to_owned(),
        json_refusal("surprise", 2),
        "echo 'Error: secret/path' >&2\nexit 1\n".to_owned(),
        "echo 'Error: secret/path' >&2\nexit 101\n".to_owned(),
    ] {
        let case = Case::new(&["izzie"], &script);
        let (status, reply) = read(case.state(), "list", &json!({})).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{script}: {reply}");
        assert_eq!(reply["kind"], "ta_failed", "{script}");
        assert!(reply.get("items").is_none(), "{reply}");
        assert!(!reply.to_string().contains("secret"), "{reply}");
    }
}

/// The run ends at the limit; it does not wait for the rest of the output.
#[tokio::test]
async fn a_reply_over_the_limit_is_502() {
    let script = "echo $$ > \"$d/pid\"\nhead -c 1048577 /dev/zero | tr '\\0' 1\nexec sleep 60\n";
    let case = Case::new(&["izzie"], script);
    let started = std::time::Instant::now();
    let (status, reply) = read(case.state(), "show", &body_of("show")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["kind"], "ta_failed");
    assert!(started.elapsed() < Duration::from_secs(15), "it waited");
    let pid = case.note("pid").expect("ta ran");
    until("the end of ta", || !runs(&pid)).await;
}

#[tokio::test]
async fn a_slow_read_is_504() {
    let case = Case::new(&["izzie"], "echo $$ > \"$d/pid\"\nexec sleep 60\n");
    let limit = Duration::from_secs(3);
    let state = case.state().with_assistants_okg_limit(limit);
    let started = std::time::Instant::now();
    let (status, reply) = read(state, "types", &json!({})).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{reply}");
    assert_eq!(reply["kind"], "timeout");
    assert!(started.elapsed() < Duration::from_secs(15), "it waited");
    let pid = case.note("pid").expect("ta ran");
    until("the end of ta", || !runs(&pid)).await;
}

/// The first typeahead never ends by itself. The second gets its answer, the
/// first is refused at once and its `ta` is gone.
#[tokio::test]
async fn a_newer_typeahead_ends_the_older_one() {
    let script = format!(
        "if [ \"$n\" = 0 ]; then echo $$ > \"$d/pid\"; exec sleep 60; fi\n{}",
        respond(&page())
    );
    let case = Case::new(&["izzie", "ozzie"], &script);
    let state = case.state();
    let older = spawn_read(&state, "suggest");
    until("the first run", || case.note("pid").is_some()).await;
    // A request that is refused itself does not end a running one.
    let (status, _) = read(state.clone(), "suggest", &json!({"query": ""})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!older.is_finished());
    let (status, reply) = read(state, "suggest", &body_of("suggest")).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = older.await.expect("task");
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["kind"], "superseded");
    let pid = case.note("pid").expect("ta ran");
    until("the end of the older ta", || !runs(&pid)).await;
}

/// Two reads run, a third is `429` at once, typeahead is not held up, and a
/// read whose client goes away ends its `ta` and frees its place.
#[tokio::test]
async fn reads_past_the_cap_are_429_and_typeahead_still_runs() {
    let script = format!(
        "case \"$2-$n\" in search-*) echo $$ > \"$d/pid$n\"; exec sleep 60 ;; esac\n{}",
        respond(&page())
    );
    let case = Case::new(&["izzie"], &script);
    let state = case.state();
    let first = spawn_read(&state, "search");
    until("the first run", || case.note("pid0").is_some()).await;
    let second = spawn_read(&state, "search");
    until("the second run", || case.note("pid1").is_some()).await;
    for verb in ["types", "list", "search", "neighbours", "show"] {
        let (status, reply) = read(state.clone(), verb, &body_of(verb)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{verb}: {reply}");
        assert_eq!(reply["kind"], "busy");
    }
    assert_eq!(case.calls().len(), 2);
    let (status, reply) = read(state.clone(), "suggest", &body_of("suggest")).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    first.abort();
    let pid = case.note("pid0").expect("ta ran");
    until("the end of the first ta", || !runs(&pid)).await;
    let (status, reply) = read(state, "types", &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    second.abort();
}
