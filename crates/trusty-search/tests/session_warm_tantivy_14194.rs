//! Smoke test: both #14194 switches on, through the real `serve` and daemon.
//!
//! Why: every other test holds one half of the path. Here a session starts, the
//! daemon opens that session's word files, and nothing else is loaded.
//! What: the real daemon indexes two word-only projects on Tantivy and stops.
//! A second daemon keeps both cold (`TRUSTY_WARMBOOT_MAX_INDEXES=0`). The real
//! `serve` is started for one of them and asked for a search. No embedder is
//! needed: both indexes are `lexical_only`.
//! Test: `cargo test -p trusty-search --test integration session_warm_tantivy_14194::`.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use trusty_search::allowlist::{AllowlistConfig, AllowlistEntry};
use trusty_search::service::daemon_client::DaemonClient;

use crate::test_daemon::{self, DaemonGuard};

const BOUND: Duration = Duration::from_secs(90);
const WORD: &str = "smoke_word_14194";

fn approve(file: &Path, roots: &[&Path]) {
    let mut cfg = AllowlistConfig::default();
    for root in roots {
        cfg.upsert(AllowlistEntry {
            path: root.to_path_buf(),
            name: None,
            exclude: Vec::new(),
            extensions: Vec::new(),
            skip_kg: false,
            allow_sensitive_path: false,
            sensitive_classes: Vec::new(),
            download_cloud_docs: None,
        });
    }
    cfg.save_to(file).expect("seed allowlist");
}

/// Make `root` its own git repo with one commit named `name`.
///
/// Why (#14906): a root with no repo of its own takes the identity of the
/// checkout around `CARGO_TARGET_TMPDIR`, as in CI, so both roots become
/// siblings and the pin's warm adds the other one.
/// What: `git init` and one commit; the distinct message gives each root a
/// distinct `content:<root-commit>` identity. Redirecting `GIT_*` variables
/// are removed so `-C root` alone picks the repo.
fn own_repo(root: &Path, name: &str) {
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} in {}", root.display());
    };
    git(&["init", "-q"]);
    git(&["add", "lib.rs"]);
    git(&["commit", "-q", "-m", name]);
}

/// Call `method` until `done` accepts the answer; the last answer on a timeout.
async fn poll(
    client: &DaemonClient,
    method: &str,
    params: Value,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let give_up = Instant::now() + BOUND;
    loop {
        let last = match client.call(method, params.clone()).await {
            Ok(answer) if done(&answer) => return answer,
            Ok(answer) => answer.to_string(),
            Err(e) => e.to_string(),
        };
        assert!(Instant::now() < give_up, "{method} {params}: {last}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait until the forced reindex of `id` has committed.
///
/// Why (#14194): until then the word files follow the empty staging corpus, so
/// a stop saves files that the restarted daemon must rebuild.
/// What: an accepted reindex reads `indexing` from its answer until its task
/// ends, which is after the staging corpus is renamed over the live one;
/// `ready` then means it committed. Panics after `BOUND`.
async fn wait_for_commit(client: &DaemonClient, id: &str) {
    let give_up = Instant::now() + BOUND;
    loop {
        let answer = client
            .call("search.index.status", json!({ "index_id": id }))
            .await;
        let last = match answer {
            Ok(s) if s["status"] == "ready" => return,
            Ok(s) => format!("status {}", s["status"]),
            Err(e) => e.to_string(),
        };
        assert!(
            Instant::now() < give_up,
            "the forced reindex of {id} did not commit within {BOUND:?}: {last}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Both indexes are registered and neither is loaded: the daemon lists a loaded
/// index in `indexes` and a cold one in `parked`.
fn parks_both(answer: &Value) -> bool {
    let rows = answer["parked"].as_array().into_iter().flatten();
    let parked: BTreeSet<_> = rows.filter_map(|r| r["id"].as_str()).collect();
    answer["indexes"] == json!([]) && parked == BTreeSet::from(["smoke-other", "smoke-own"])
}

fn own_row(status: &Value) -> Value {
    let rows = status["session"]["indexes"].as_array();
    let row = rows.and_then(|r| r.iter().find(|r| r["index_id"] == "smoke-own"));
    row.cloned().unwrap_or(Value::Null)
}

/// Why: see the module doc.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_warms_only_its_own_index_with_both_switches_on() {
    let tmp = tempfile::tempdir().expect("scratch dir");
    let base = std::fs::canonicalize(tmp.path()).expect("canonical");
    // #14906: the denylist refuses OS temp dirs, so the roots sit under
    // `CARGO_TARGET_TMPDIR`; the data dir stays short for the socket path.
    let roots = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("roots dir");
    let roots_base = std::fs::canonicalize(roots.path()).expect("canonical roots");
    let data = base.join("d");
    let (own, other) = (roots_base.join("own"), roots_base.join("other"));
    for dir in [&data, &own, &other] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    for (root, name) in [(&own, "own"), (&other, "other")] {
        let text = format!("pub fn {WORD}() {{}}\n");
        std::fs::write(root.join("lib.rs"), text).expect("source");
        own_repo(root, name);
    }
    approve(&data.join("allowlist.toml"), &[&own, &other]);
    let switches = [
        ("TRUSTY_LEXICAL_ENGINE", "tantivy"),
        ("TRUSTY_SESSION_WARM", "on"),
        ("TRUSTY_WARMBOOT_MAX_INDEXES", "0"),
    ];
    let client = DaemonClient::at(data.join("trusty-search.sock"));

    let mut first = DaemonGuard::spawn_with(&data, &switches);
    poll(&client, "search.health", json!({}), |h| {
        h["embedder"].is_string() && h["embedder"] != "initializing"
    })
    .await;
    for (id, root) in [("smoke-own", &own), ("smoke-other", &other)] {
        let create = json!({ "id": id, "root_path": root, "lexical_only": true });
        let made = client.call("search.index.create", create).await;
        made.expect("create");
        let reindex = json!({ "index_id": id, "body": { "force": true } });
        // A create may already be indexing; ask again until this one starts.
        poll(&client, "search.index.reindex", reindex, |_| true).await;
        // #14194: a stop before the commit leaves word files for staging.
        wait_for_commit(&client, id).await;
        let query = json!({ "index_id": id, "body": { "text": WORD } });
        poll(&client, "search.query", query, |a| {
            a["results"].as_array().is_some_and(|r| !r.is_empty())
        })
        .await;
        poll(
            &client,
            "search.index.status",
            json!({ "index_id": id }),
            |s| s["lexical_state"] == "ready",
        )
        .await;
    }
    drop(client.call("search.admin.stop", json!({})).await);
    assert!(first.exited_within(BOUND), "the first daemon stops");
    drop(first);

    let _second = DaemonGuard::spawn_with(&data, &switches);
    poll(&client, "search.health", json!({}), |h| {
        h["embedder"].is_string() && h["embedder"] != "initializing"
    })
    .await;
    poll(&client, "search.indexes.list", json!({}), parks_both).await;
    let status = client.call("search.warm.status", json!({})).await;
    let status = status.expect("warm status");
    assert_eq!(status["session"]["session_warm"], "on");
    assert_eq!(status["session"]["indexes"], json!([]), "nobody asked yet");

    let mut serve = test_daemon::command()
        .args(["serve", "--index", "smoke-own"])
        .current_dir(&base)
        .env("TRUSTY_DATA_DIR", &data)
        .env("HOME", data.join("home"))
        .env("XDG_CONFIG_HOME", data.join("home"))
        .env_remove("TRUSTY_INDEX")
        .env_remove("TRUSTY_DATA_DIR_OVERRIDE")
        .env_remove("TRUSTY_SEARCH_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve");
    // The session start alone: `serve` has been sent nothing yet.
    let warmed = poll(&client, "search.warm.status", json!({}), |s| {
        let state = own_row(s)["state"].clone();
        state == "warmed" || state == "failed" || state == "skipped"
    })
    .await;
    let status = json!({ "index_id": "smoke-own" });
    let own_status = client.call("search.index.status", status).await;
    let status = json!({ "index_id": "smoke-other" });
    let other_before = client.call("search.index.status", status.clone()).await;

    let mut stdin = serve.stdin.take().expect("stdin");
    let stdout = serve.stdout.take().expect("stdout");
    let initialize = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": { "name": "t", "version": "0" } } });
    let search = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "search", "arguments": { "query": WORD } } });
    writeln!(stdin, "{initialize}\n{search}").expect("write");
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let answers = tokio::task::spawn_blocking(move || {
        while let Ok(line) = lines.recv_timeout(BOUND) {
            let answer: Value = serde_json::from_str(&line).expect("json");
            if answer["id"] == 2 {
                return answer;
            }
        }
        Value::Null
    })
    .await;
    let other_after = client.call("search.index.status", status).await;
    drop(stdin);
    let _ = serve.kill();
    let _ = serve.wait();

    assert_eq!(own_row(&warmed)["state"], "warmed", "{warmed}");
    let rows = warmed["session"]["indexes"].as_array().map(Vec::len);
    assert_eq!(rows, Some(1), "only its own index: {warmed}");
    let own_status = own_status.expect("the warmed index is loaded");
    assert_eq!(own_status["lexical_engine"], "tantivy");
    assert_eq!(own_status["lexical_state"], "ready", "{own_status}");
    assert_eq!(own_status["lexical_rebuild_reason"], Value::Null);
    for (when, answer) in [("before", other_before), ("after", other_after)] {
        let refusal = answer.expect_err("the other index stays cold");
        let refusal = format!("{refusal:?}");
        assert!(refusal.contains("index_not_resident"), "{when}: {refusal}");
    }
    let found = answers.expect("reader");
    assert_ne!(found["result"]["isError"], json!(true), "{found}");
    let text = found["result"]["content"][0]["text"].as_str();
    let body: Value = serde_json::from_str(text.expect("text")).expect("search body");
    let results = body["results"].as_array().expect("results");
    assert!(results.iter().any(|r| r.to_string().contains(WORD)));
    assert_ne!(body["meta"]["bm25_lane_degraded"], json!(true), "{body}");
}
