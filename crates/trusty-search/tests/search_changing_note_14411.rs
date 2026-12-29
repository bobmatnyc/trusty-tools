//! The text output of a search says that files are being re-indexed (#14411).
//!
//! Why: during a rescan a reply can miss a file. The JSON carried the mark,
//! and the text output printed the short answer as if it were whole.
//! What: runs the real binary against a stand-in daemon on a scratch socket
//! and compares its whole standard output, for one index
//! (`meta.dropped.index_changing`) and for several (top-level
//! `index_changing`). The data directory and `HOME` are scratch ones.
//! Test: `cargo test -p trusty-search --test integration search_changing_note_14411::`.

use std::sync::Arc;

use serde_json::{json, Value};
use trusty_common::uds::server::{serve_until, RpcError, RpcFallback, RpcRouter, RpcServeOptions};

use crate::test_daemon;

/// The line a marked reply ends with.
const NOTE: &str =
    "⚠ Files are being re-indexed, so results may be incomplete. Repeat the search.\n";

/// One hit's line without its snippet; an all-index hit also names its index.
const HIT: &str = "/r/a.rs:1-2  (score: 0.500, bm25)\n";

/// Each command that prints search results, the lane verbs aside.
const SINGLE: &[&[&str]] = &[
    &["-i", "demo", "search", "needle"],
    &["query", "needle", "--indexes", "demo"],
];
const SEVERAL: &[(&[&str], &str)] = &[
    (
        &["query", "needle", "--indexes", "demo,other"],
        "demo,other",
    ),
    (&["query", "needle", "--indexes", "*"], "*"),
];

/// A daemon that answers every search with one body.
struct Canned(Value);

#[async_trait::async_trait]
impl RpcFallback for Canned {
    async fn call(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
        Ok(match method {
            "search.health" => json!({"status": "ok"}),
            "search.index.status" => json!({"search_capabilities": ["bm25", "vector", "kg"]}),
            _ => self.0.clone(),
        })
    }
}

/// The standard output of `trusty-search <args>` when every search answers
/// `body`.
async fn stdout_of(args: &[&str], body: &Value) -> String {
    let dir = tempfile::tempdir().expect("scratch dir");
    let socket = dir.path().join("ts.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind the scratch socket");
    let router = Arc::new(RpcRouter::new().fallback(Canned(body.clone())));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let out = test_daemon::command()
        .args(args)
        .current_dir(dir.path())
        .env("TRUSTY_SEARCH_SOCKET", &socket)
        .env("TRUSTY_DATA_DIR", dir.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("TRUSTY_NO_UPDATE_CHECK", "1")
        .env("NO_COLOR", "1")
        .env_remove("TRUSTY_INDEX")
        .output()
        .expect("run trusty-search");
    drop(stop);
    server.await.expect("the stand-in daemon ends");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8(out.stdout).expect("UTF-8 output")
}

/// A one-index reply with `hits` hits; `mark` is `index_changing`, or absent.
fn single(hits: usize, mark: Option<bool>) -> Value {
    let mut body = reply(hits, None);
    body["meta"] = json!({"dropped": {"out_of_root": 0}});
    if let Some(mark) = mark {
        body["meta"]["dropped"]["index_changing"] = mark.into();
    }
    body
}

/// A reply for several indexes with `hits` hits; `mark` as in [`single`].
fn several(hits: usize, mark: Option<bool>) -> Value {
    let mut body = reply(hits, Some("demo"));
    if let Some(mark) = mark {
        body["index_changing"] = mark.into();
    }
    body
}

fn reply(hits: usize, index: Option<&str>) -> Value {
    let mut hit = json!({
        "file": "/r/a.rs", "start_line": 1, "end_line": 2, "score": 0.5,
        "match_reason": "bm25", "compact_snippet": "short", "content": "whole",
    });
    if let Some(index) = index {
        hit["index_id"] = index.into();
    }
    json!({"intent": "Keyword", "latency_ms": 3, "results": vec![hit; hits]})
}

/// What `search` and `query` print for a reply without the mark.
fn unmarked(label: &str, hits: usize, tag: &str, full: bool) -> String {
    let head = format!("→ [{label}] needle (intent=Keyword, 3ms, {hits} results)\n");
    if hits == 0 {
        return format!("{head}  (no matches)\n");
    }
    let snippet = if full { "whole" } else { "short" };
    format!("{head}[1]{tag} {HIT}    {snippet}\n")
}

/// Run `args` for hits, no hits and `--full`, and compare the whole output:
/// today's text, then `note`.
async fn assert_prints(
    args: &[&str],
    label: &str,
    tag: &str,
    body: impl Fn(usize) -> Value,
    note: &str,
) {
    for (hits, full) in [(1, false), (0, false), (1, true), (0, true)] {
        let mut args = args.to_vec();
        if full {
            args.push("--full");
        }
        let want = unmarked(label, hits, tag, full) + note;
        assert_eq!(stdout_of(&args, &body(hits)).await, want, "{args:?}");
    }
}

/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn a_changing_index_is_named_after_the_results_of_one_index() {
    for args in SINGLE {
        assert_prints(args, "demo", "", |n| single(n, Some(true)), NOTE).await;
    }
}

/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn a_changing_index_is_named_after_the_results_of_several_indexes() {
    for (args, label) in SEVERAL {
        assert_prints(args, label, " [demo]", |n| several(n, Some(true)), NOTE).await;
    }
}

/// The lane verbs send the same request as `search`, so they get the mark too.
///
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn a_changing_index_is_named_after_the_results_of_each_lane_verb() {
    for verb in ["lexical", "semantic", "kg"] {
        for (hits, text) in [(1, "/r/a.rs:1-2  (0.500, bm25)\n"), (0, "(no matches)\n")] {
            let args = ["-i", "demo", verb, "needle"];
            for (mark, note) in [(None, ""), (Some(false), ""), (Some(true), NOTE)] {
                let got = stdout_of(&args, &single(hits, mark)).await;
                assert_eq!(got, format!("{text}{note}"), "{verb}: {mark:?}");
            }
        }
    }
}

/// Why: an older daemon sends no mark, and a complete answer needs no warning.
/// What: the whole text output, which must not differ from the one before
/// #14411.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_mark_the_text_output_is_as_before() {
    for mark in [None, Some(false)] {
        for args in SINGLE {
            assert_prints(args, "demo", "", |n| single(n, mark), "").await;
        }
        for (args, label) in SEVERAL {
            assert_prints(args, label, " [demo]", |n| several(n, mark), "").await;
        }
    }
}

/// `--json` prints the reply and nothing else, with the mark in it.
///
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn json_output_is_the_reply_alone() {
    let (one, all) = (single(1, Some(true)), several(0, Some(true)));
    for (args, body) in [
        (&["--json", "-i", "demo", "search", "needle"][..], &one),
        (&["--json", "query", "needle", "--indexes", "*"][..], &all),
        (&["--json", "-i", "demo", "lexical", "needle"][..], &one),
    ] {
        assert_eq!(stdout_of(args, body).await, format!("{body}\n"), "{args:?}");
    }
}
