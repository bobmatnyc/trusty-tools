//! #12453 M47: fact_key corrections, own-palace forget, and the restart proof.
//!
//! Why: an assistant must be able to correct a fact (the new value replaces
//! the old one in recall), forget only its own drawers, and keep a fact
//! across a trusty-memory restart.
//! What: the first two tests run `arguments` and `call` against a
//! `uds_mock` daemon that applies the slot and per-palace rules the real
//! daemon applies; the real-daemon tests (the restart and two-assistant
//! isolation proofs, and the forget-journal, blocked-journal, replace,
//! killed-daemon and graph-tool proofs, See #12453 R2) run against a sandbox
//! daemon started by `scripts/sandbox_memory_daemon.sh` and are ignored by
//! default; Gate 4 runs each one listed in
//! `scripts/prepublish-ignored-tests.tsv` (#13186).
//! Test: this module IS the test surface.

use super::*;
use crate::uds_mock::{self, RpcError};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// `(palace, drawer id, fact_key, text)` rows of the mock daemon.
pub(crate) type Drawers = Arc<Mutex<Vec<(String, String, Option<String>, String)>>>;

/// The id the slot mock gives its drawer number `n`: a UUID, as the daemon's
/// ids are.
pub(crate) fn mock_id(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

pub(crate) fn policy(assistant: &str) -> MemoryPolicy {
    MemoryPolicy {
        assistant_id: assistant.into(),
        namespace: crate::assistants::derived_palace(assistant),
        revision: "r".into(),
        cross_palace_query: false,
        reached: None,
    }
}

/// Save, recall, list and forget through the tools bound to `one`, in that
/// order: whether each failed, and its text. The mock already holds one drawer
/// of another palace, so the saved one is [`mock_id`] 101.
async fn bound_calls() -> Vec<(&'static str, bool, String)> {
    let mut answers = Vec::new();
    for (name, args) in [
        ("memory_remember", json!({ "text": "First fact" })),
        ("memory_recall", json!({ "query": "fact" })),
        ("memory_list", json!({})),
        ("memory_forget", json!({ "drawer_id": mock_id(101) })),
    ] {
        let tool = BoundMemory {
            name: name.into(),
            assistant: "one".into(),
            original: None,
        };
        let answer = tool.execute(args).await;
        answers.push((name, answer.is_error(), answer.content().to_string()));
    }
    answers
}

/// Why: #14550 — the tools bound to an agent used a palace another home was
/// bound to when that home has no agent config.
/// What: the tools find everything by environment variable, so they run in a
/// child process, against the slot mock of this one. All four work in the own
/// palace, and beside a fault outside `[memory]`; all four are refused, with
/// no memory text, once `home-b` claims the palace or its claim is unknown.
#[tokio::test]
async fn the_bound_tools_refuse_a_palace_bound_to_another_home() {
    const CHILD: &str = "TRUSTY_MEMORY_OTHER_HOME_CHILD";
    let Some(root) = std::env::var_os(CHILD).map(std::path::PathBuf::from) else {
        let row = ("other".into(), "d1".into(), None, "Other fact".into());
        let drawers: Drawers = Arc::new(Mutex::new(vec![row]));
        let daemon = slot_daemon(Arc::clone(&drawers)).await;
        let tmp = tempfile::tempdir().expect("tempdir");
        // The policy store refuses a symlinked path, such as macOS `/var`.
        let root = tmp.path().canonicalize().expect("canonical");
        let output = tokio::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "tools::assistant_memory::m47_tests::the_bound_tools_refuse_a_palace_bound_to_another_home",
            ])
            .env(CHILD, &root)
            .env("HOME", &root)
            .env("TAGENT_CONFIG_DIR", root.join("config"))
            .env("TAGENT_PROJECT_DIR", &root)
            .env("TA_ASSISTANTS_DIR", root.join("assistants"))
            .env("TRUSTY_DATA_DIR_OVERRIDE", root.join("data"))
            .env("TRUSTY_MEMORY_SOCKET", daemon.socket())
            .env_remove("OPEN_MPM_CONFIG_DIR")
            .env_remove("OPEN_MPM_PROJECT_DIR")
            .output()
            .await
            .expect("run the child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let ran = output.status.success() && stdout.contains("1 passed");
        assert!(ran, "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(drawers.lock().expect("lock").len(), 1, "only the other row");
        return;
    };
    let agents = root.join("config");
    std::fs::create_dir_all(&agents).expect("mkdir agents");
    let base = "[agent]\nname='assistant'\nrole='assistant'\nmodel='fixture'\ndescription='fixture'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='fixture'\n[tools]\nallow=['memory_*']\nscopes=['memory.*']\n";
    std::fs::write(agents.join("assistant.toml"), base).expect("write base");
    let one = base.replace("name='assistant'", "name='one'\nextends='assistant'");
    std::fs::write(agents.join("one.toml"), one).expect("write one");
    let home = |id: &str| {
        let id = crate::assistants::AssistantInstanceId::new(id).expect("id");
        let home = crate::assistants::AssistantHome::under(root.join("assistants"), id);
        home.ensure().expect("ensure");
        home
    };
    let shared = "[memory]\npalace = \"shared\"\n";
    std::fs::write(home("one").config_path(), shared).expect("config one");
    let other = home("home-b").config_path();

    for config in ["", "[ask]\nmax_turns = \"many\"\n"] {
        std::fs::write(&other, config).expect("config home-b");
        let answers = bound_calls().await;
        for (tool, failed, text) in &answers {
            assert!(!failed, "{tool}: {text}");
        }
        assert!(answers[1].2.contains("First fact"), "{answers:?}");
        assert!(answers[2].2.contains("First fact"), "{answers:?}");
    }
    for (config, reason) in [
        (shared, "another assistant is bound to it"),
        (
            "[memory]\npalace = \"sha",
            "assistant home-b is not known: its config.toml cannot be parsed",
        ),
    ] {
        std::fs::write(&other, config).expect("config home-b");
        for (tool, failed, text) in bound_calls().await {
            assert!(failed, "{tool}: {text}");
            assert!(text.contains(reason), "{tool}: {text}");
            assert!(!text.contains("First fact"), "{tool}: {text}");
        }
    }
}

/// [`run_in_policy`] for a test outside this module (#13550).
pub(crate) async fn run_bound(
    socket: &std::path::Path,
    policy: &MemoryPolicy,
    tool: &str,
    args: Value,
) -> ToolResult {
    run_in_policy(socket, policy, tool, args, Replaces::Refused).await
}

/// [`try_in_palace`] for an own palace `palace` that reached itself, a refusal
/// read as an error.
pub(crate) async fn execute_in_palace(
    socket: &std::path::Path,
    assistant: &str,
    palace: &str,
    tool: &str,
    args: Value,
) -> ToolResult {
    let own = OwnPalace {
        name: palace.into(),
        reached: palace.into(),
    };
    try_in_palace(socket, assistant, &own, tool, args)
        .await
        .unwrap_or_else(ToolResult::err)
}

/// The `(method, palace reached)` of each call [`aliasing_daemon`] records.
pub(crate) type Reached = Arc<Mutex<Vec<(String, String)>>>;

/// A daemon that keeps the alias rule: an id in `stored` is itself, any other
/// name reaches `target`. It answers `palace_create` with `answer`, records
/// each call but `palace_list` and `palace_create` as `(method, palace
/// reached)`, and holds drawer [`mock_id`] 1 in every palace (#13892).
pub(crate) async fn aliasing_daemon(
    stored: &[&str],
    target: &'static str,
    answer: Value,
) -> (uds_mock::MockMemoryDaemon, Reached) {
    let stored: Vec<String> = stored.iter().map(|id| id.to_string()).collect();
    let stored = Mutex::new(stored);
    let calls: Reached = Arc::default();
    let seen = Arc::clone(&calls);
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let mut stored = stored.lock().expect("stored");
        let reply = match method {
            "palace_list" => json!({ "palaces": *stored }),
            "palace_create" => {
                if answer["status"] == "created" {
                    stored.push(params["name"].as_str().unwrap_or_default().to_string());
                }
                answer.clone()
            }
            _ => {
                let named = params["palace"].as_str().or(params["palace_id"].as_str());
                let named = named.unwrap_or_default().to_string();
                let reached = match stored.contains(&named) {
                    true => named,
                    false => target.to_string(),
                };
                let mut calls = seen.lock().expect("calls");
                calls.push((method.to_string(), reached));
                let drawer = json!({
                    "drawer_id": mock_id(1), "content": "Own fact", "tags": [] });
                match method {
                    "memory_remember" => json!({ "status": "stored", "id": mock_id(2) }),
                    "memory_forget" => json!({ "status": "deleted" }),
                    "memory.drawer_get" => json!({ "found": true, "drawer": drawer }),
                    _ if params["room"] == "prompts" => json!({ "drawers": [] }),
                    _ => json!({ "drawers": [drawer], "hide_retired": true }),
                }
            }
        };
        Box::pin(async move { Ok::<Value, RpcError>(reply) })
    })
    .await;
    (daemon, calls)
}

/// Each palace `calls` reached for `method`.
pub(crate) fn reached_by(calls: &Reached, method: &str) -> Vec<String> {
    let calls = calls.lock().expect("calls");
    let of = calls.iter().filter(|call| call.0 == method);
    of.map(|call| call.1.clone()).collect()
}

/// The policy whose name `a-notes` reached `a-real` when it was checked.
fn checked_policy() -> MemoryPolicy {
    MemoryPolicy {
        namespace: "a-notes".into(),
        reached: Some("a-real".into()),
        ..policy("one")
    }
}

/// Why: #13892 — the name now reaches `b-notes`; a save, a list, a forget and
/// a correction's removal still go to the palace that was checked.
/// Test: itself.
#[tokio::test]
async fn a_save_list_and_forget_reach_the_checked_palace_after_its_name_moved() {
    let created = json!({ "status": "created" });
    let (daemon, calls) = aliasing_daemon(&["a-real", "b-notes"], "b-notes", created).await;
    let correction = json!({ "text": "Own fact two", "replaces": [mock_id(1)] });
    for (tool, args) in [
        ("memory_remember", correction),
        ("memory_list", json!({})),
        ("memory_forget", json!({ "drawer_id": mock_id(1) })),
    ] {
        let policy = checked_policy();
        let result = run_in_policy(daemon.socket(), &policy, tool, args, Replaces::Now).await;
        assert!(!result.is_error(), "{tool}: {}", result.content());
    }
    assert_eq!(reached_by(&calls, "memory_remember"), ["a-real"]);
    assert_eq!(reached_by(&calls, "memory_forget"), ["a-real", "a-real"]);
    let lists = reached_by(&calls, "memory_list");
    assert!(
        !lists.is_empty() && lists.iter().all(|p| p == "a-real"),
        "{lists:?}"
    );
}

/// Why: #13892 — an id without a store follows an alias, so a list or a forget
/// of it is not sent: the list finds nothing saved, the forget is an error.
/// Test: itself.
#[tokio::test]
async fn a_list_or_forget_of_a_palace_without_a_store_is_not_sent() {
    let created = json!({ "status": "created" });
    let (daemon, calls) = aliasing_daemon(&["b-notes"], "b-notes", created).await;
    let policy = checked_policy();
    let list = run_bound(daemon.socket(), &policy, "memory_list", json!({})).await;
    assert_eq!(list.content(), crate::ask::memory_read::NO_MEMORIES_YET);
    let id = json!({ "drawer_id": mock_id(1) });
    let forget = run_bound(daemon.socket(), &policy, "memory_forget", id).await;
    assert!(forget.is_error(), "{}", forget.content());
    let calls = calls.lock().expect("calls");
    assert!(calls.is_empty(), "sent: {calls:?}");
}

/// Why: #13892 — the first save creates the palace under its own id; when the
/// daemon answers an alias, an unknown status, none (an older daemon) or an
/// error, the save is refused as not run and never sent.
/// Test: itself.
#[tokio::test]
async fn a_first_save_needs_a_palace_created_under_its_own_id() {
    let own = OwnPalace {
        name: "a-notes".into(),
        reached: "a-notes".into(),
    };
    let alias = json!({ "palace_id": "a-notes", "status": "exists", "alias_of": "b-notes" });
    for (created, saved) in [
        (json!({ "palace_id": "a-notes", "status": "created" }), true),
        (alias, false),
        (json!({ "palace_id": "b-notes", "status": "exists" }), false),
        (json!({ "status": "aliased" }), false),
        (json!({ "palace_id": "a-notes" }), false),
    ] {
        let case = created.to_string();
        let (daemon, calls) = aliasing_daemon(&["b-notes"], "b-notes", created).await;
        let args = json!({ "text": "Own fact" });
        let save = try_in_palace(daemon.socket(), "one", &own, "memory_remember", args).await;
        let sent = reached_by(&calls, "memory_remember");
        if saved {
            assert!(save.is_ok_and(|r| !r.is_error()), "{case}");
            assert_eq!(sent, ["a-notes"], "{case}");
        } else {
            let refused = save.expect_err(&case);
            assert!(refused.contains("nothing was saved"), "{case}: {refused}");
            assert!(sent.is_empty(), "{case}: {sent:?}");
        }
    }
    let failing = uds_mock::spawn(|method: &str, _: Value| {
        let answer = match method {
            "palace_list" => Ok(json!({ "palaces": [] })),
            "palace_create" => Err(RpcError::internal("the alias file cannot be read")),
            _ => Ok(json!({ "status": "stored" })),
        };
        Box::pin(async move { answer })
    })
    .await;
    let args = json!({ "text": "Own fact" });
    let save = try_in_palace(failing.socket(), "one", &own, "memory_remember", args).await;
    assert!(save.is_err(), "{save:?}");
}

/// Why: #13892 — with no readable palace list it is not known whether an alias
/// would redirect the call, so none is sent.
/// Test: itself.
#[tokio::test]
async fn an_unreadable_palace_list_sends_no_save_list_or_forget() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&sent);
    let daemon = uds_mock::spawn(move |method: &str, _: Value| {
        if method != "palace_list" {
            seen.lock().expect("sent").push(method.to_string());
        }
        Box::pin(async { Ok(json!({ "status": "stored" })) })
    })
    .await;
    for (tool, args) in [
        ("memory_remember", json!({ "text": "Own fact" })),
        ("memory_list", json!({})),
        ("memory_forget", json!({ "drawer_id": mock_id(1) })),
    ] {
        let result = run_bound(daemon.socket(), &checked_policy(), tool, args).await;
        assert!(result.is_error(), "{tool}: {}", result.content());
    }
    let sent = sent.lock().expect("sent");
    assert!(sent.is_empty(), "sent: {sent:?}");
}

/// A mock daemon with the real slot and palace rules: a `fact_key` write
/// replaces the slot's drawer, a forget deletes only within the named palace.
pub(crate) async fn slot_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Audited, Lists::default()).await
}

/// How the slot mock answers a `memory_list`, and what it saw (#13432).
#[derive(Clone, Default)]
pub(crate) struct Lists {
    /// The arguments of every `memory_list` call, in order.
    pub(crate) received: Arc<Mutex<Vec<Value>>>,
    /// Answer as a daemon older than `hide_retired`: no echo, ever.
    pub(crate) no_echo: bool,
    /// The ids of retired drawers: a list with `hide_retired` leaves them out,
    /// and a read by id shows them unmarked, as the daemon's does (#13600).
    pub(crate) retired: Arc<Mutex<Vec<String>>>,
}

impl Lists {
    /// The `hide_retired` value of every `memory_list` call received.
    pub(crate) fn hide_retired(&self) -> Vec<Value> {
        let received = self.received.lock().expect("lock");
        received.iter().map(|a| a["hide_retired"].clone()).collect()
    }
}

/// [`slot_daemon`] whose lists are recorded in, and answered as, `lists` says.
pub(crate) async fn listing_daemon(drawers: Drawers, lists: Lists) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Audited, lists).await
}

/// [`slot_daemon`], except that a forget which removes a drawer then answers
/// `-32008`, as a trusty-memory from before #14232 does when it cannot write
/// the removal's audit record (#13235): the drawer is gone and the call is an
/// error.
pub(crate) async fn unaudited_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Unaudited, Lists::default()).await
}

/// [`slot_daemon`], except that every forget fails with an internal error and
/// removes nothing (#12453 R2).
pub(crate) async fn failing_forget_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Fails, Lists::default()).await
}

/// [`slot_daemon`], except that the first real removal leaves no other drawer
/// of its palace (#13600).
pub(crate) async fn losing_forget_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::LosesTheRest, Lists::default()).await
}

/// How the slot mock answers a forget.
#[derive(Clone, Copy, PartialEq)]
enum Forget {
    /// Removes the drawer and answers `deleted` (or `not_found`).
    Audited,
    /// Answers a real removal with `-32008`.
    Unaudited,
    /// Removes nothing and answers an internal error.
    Fails,
    /// Answers as [`Forget::Audited`], and every other drawer of the palace is
    /// gone after it, as when another client removed them meanwhile.
    LosesTheRest,
}

/// The slot mock; `forget` sets how it answers a forget, `lists` a list.
/// #13432: a list asking `hide_retired: true` is echoed, as the daemon does.
async fn slot_mock(drawers: Drawers, forget: Forget, lists: Lists) -> uds_mock::MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, params: Value| {
        let drawers = drawers.clone();
        let lists = lists.clone();
        let method = method.to_string();
        Box::pin(async move {
            let palace = params["palace"].as_str().unwrap_or_default().to_string();
            let mut rows = drawers.lock().map_err(|_| RpcError::internal("poisoned"))?;
            match method.as_str() {
                // #13892: a folder that holds no palace and no alias.
                "memory.config" => Ok(json!({ "data_root": env!("CARGO_MANIFEST_DIR") })),
                "palace_list" => {
                    let mut palaces: Vec<_> = rows.iter().map(|r| r.0.clone()).collect();
                    palaces.dedup();
                    Ok(json!({ "palaces": palaces }))
                }
                "palace_create" => Ok(json!({"status":"created"})),
                "memory_remember" => {
                    let key = params["fact_key"].as_str().map(str::to_string);
                    if key.is_some() {
                        rows.retain(|r| !(r.0 == palace && r.2 == key));
                    }
                    let id = mock_id(rows.len() + 100);
                    let text = params["text"].as_str().unwrap_or_default().to_string();
                    rows.push((palace, id.clone(), key.clone(), text));
                    let tier = if key.is_some() { "C" } else { "E" };
                    Ok(json!({"status":"stored","id":id,"tier":tier}))
                }
                // #14051: the mock holds no prompts-room drawer, so the bound
                // tools' prompts lookup lists none; it is not a model list.
                "memory_list" if params["room"] == json!("prompts") => {
                    Ok(json!({ "palace": palace, "drawers": [] }))
                }
                "memory_recall" | "memory_list" => {
                    let hide = method == "memory_list" && params["hide_retired"] == json!(true);
                    let retired = lists
                        .retired
                        .lock()
                        .map_err(|_| RpcError::internal("poisoned"))?
                        .clone();
                    let held: Vec<_> = rows
                        .iter()
                        .filter(|r| r.0 == palace && !(hide && retired.contains(&r.1)))
                        .collect();
                    // #13600: a list shows the newest 50, as the daemon's does.
                    let older = match method.as_str() {
                        "memory_list" => held.len().saturating_sub(50),
                        _ => 0,
                    };
                    let hits: Vec<_> = held[older..]
                        .iter()
                        .map(|r| json!({"palace_id": r.0, "drawer_id": r.1, "content": r.3}))
                        .collect();
                    let mut out = json!({ "results": hits });
                    if method == "memory_list" {
                        let mut received = lists
                            .received
                            .lock()
                            .map_err(|_| RpcError::internal("poisoned"))?;
                        received.push(params.clone());
                        if params["hide_retired"] == json!(true) && !lists.no_echo {
                            out["hide_retired"] = json!(true);
                        }
                    }
                    Ok(out)
                }
                // #13438: one drawer by id, under `palace_id`; a daemon older
                // than `hide_retired` has no such read either.
                "memory.drawer_get" if !lists.no_echo => {
                    let palace = params["palace_id"].as_str().unwrap_or_default();
                    let id = params["drawer_id"].as_str().unwrap_or_default();
                    let row = rows.iter().find(|r| r.0 == palace && r.1 == id);
                    Ok(match row {
                        Some(r) => json!({ "found": true, "drawer": {
                            "drawer_id": r.1, "content": r.3, "tags": [], "fact_key": r.2 } }),
                        None => json!({ "found": false }),
                    })
                }
                "memory_forget" => {
                    let id = params["drawer_id"].as_str().unwrap_or_default();
                    if forget == Forget::Fails {
                        return Err(RpcError::internal("forget: store unavailable"));
                    }
                    let before = rows.len();
                    rows.retain(|r| !(r.0 == palace && r.1 == id));
                    let status = if rows.len() < before {
                        if forget == Forget::LosesTheRest {
                            rows.retain(|r| r.0 != palace);
                        }
                        "deleted"
                    } else {
                        "not_found"
                    };
                    if status == "deleted" && forget == Forget::Unaudited {
                        return Err(RpcError::new(
                            -32008,
                            format!(
                                "forget: drawer {id} removed; its audit record was not written"
                            ),
                        ));
                    }
                    Ok(json!({ "status": status, "drawer_id": id, "palace": palace }))
                }
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await
}

/// Why: #12453 M47 — a `fact_key` write the daemon stores but does not
/// answer as tier C left the slot's old fact current; the call is an error
/// that names the stray drawer, so the model can forget it.
#[tokio::test]
async fn a_slot_write_the_daemon_did_not_replace_is_an_error() {
    let one = policy("one");
    let palace = one.namespace.clone();
    let daemon = uds_mock::spawn(move |method: &str, _params: Value| {
        let (method, palace) = (method.to_string(), palace.clone());
        Box::pin(async move {
            match method.as_str() {
                "palace_list" => Ok(json!({ "palaces": [palace] })),
                "memory_remember" => {
                    Ok(json!({"status": "stored", "drawer_id": "d-stray", "tier": "E"}))
                }
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await;
    let error = run(
        &daemon,
        &one,
        "memory_remember",
        json!({"text": "Favourite colour is teal", "fact_key": "pref:colour/favourite"}),
    )
    .await
    .expect_err("an unreplaced slot is an error")
    .to_string();
    assert!(error.contains("did not replace"), "{error}");
    assert!(error.contains("as drawer d-stray"), "{error}");
}

/// Run one tool operation for `policy` through the bound argument rules.
async fn run(
    daemon: &uds_mock::MockMemoryDaemon,
    policy: &MemoryPolicy,
    tool: &str,
    args: Value,
) -> anyhow::Result<Value> {
    let (method, args) = arguments(policy, tool, args).map_err(|e| anyhow::anyhow!(e))?;
    call(daemon.socket(), policy, &method, args).await
}

/// One plain `text` write for `policy`, returning the stored drawer id.
async fn stored_id(
    daemon: &uds_mock::MockMemoryDaemon,
    policy: &MemoryPolicy,
    text: &str,
) -> String {
    let stored = run(daemon, policy, "memory_remember", json!({ "text": text }))
        .await
        .expect("stored");
    stored["result"]["id"].as_str().expect("an id").to_string()
}

/// `(palace, text)` of every drawer the mock holds.
fn texts(drawers: &Drawers) -> Vec<(String, String)> {
    drawers
        .lock()
        .expect("lock")
        .iter()
        .map(|r| (r.0.clone(), r.3.clone()))
        .collect()
}

/// Why: #13138 review (HIGH) — `replaces` deletes drawers, so a caller
/// granted `memory_remember` but not `memory_forget` is refused before any
/// write and the old drawer survives; with forget granted it replaces.
#[tokio::test]
async fn replaces_needs_the_forget_grant_and_is_refused_before_any_write() {
    let drawers: Drawers = Arc::default();
    let daemon = slot_daemon(drawers.clone()).await;
    let one = policy("one");
    let old = stored_id(&daemon, &one, "Marker is A").await;
    let correction = json!({"text": "Marker is B", "replaces": [old]});

    let refused = run_in_policy(
        daemon.socket(),
        &one,
        "memory_remember",
        correction.clone(),
        Replaces::Refused,
    )
    .await;
    assert!(refused.is_error(), "{}", refused.content());
    assert!(
        refused.content().contains("memory_forget"),
        "{}",
        refused.content()
    );
    assert!(
        refused.content().contains("nothing was saved"),
        "{}",
        refused.content()
    );
    assert_eq!(
        texts(&drawers),
        [(one.namespace.clone(), "Marker is A".to_string())]
    );

    let replaced = run_in_policy(
        daemon.socket(),
        &one,
        "memory_remember",
        correction,
        Replaces::Now,
    )
    .await;
    assert!(!replaced.is_error(), "{}", replaced.content());
    assert_eq!(
        texts(&drawers),
        [(one.namespace.clone(), "Marker is B".to_string())]
    );
}

/// Why: #13138 review — a remember-only grant (the built-in `memory-write`
/// skill) does not grant `memory_forget`; adding it does. This is the grant
/// [`BoundMemory`] checks before a `replaces`.
#[test]
fn a_remember_only_grant_does_not_grant_forget() {
    let config = |allow: &str| {
        let raw = format!(
            "[agent]\nname='fixture'\nrole='assistant'\nmodel='fixture'\ndescription='Synthetic'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='Synthetic'\n[tools]\nallow={allow}\nscopes=['memory.write']\n"
        );
        toml::from_str::<crate::agents::AgentConfig>(&raw).expect("config")
    };
    let only = config("['memory_remember']");
    assert!(operation_granted(&only, "memory_remember"));
    assert!(!forget_granted(&only, "memory_remember"));
    assert!(!forget_granted(&only, "mcp__ta__memory_remember"));
    let both = config("['memory_remember', 'memory_forget']");
    assert!(forget_granted(&both, "memory_remember"));
}

/// Why: #13138 review (MEDIUM) — a drawer id in `replaces` that is not in the
/// own palace cannot be removed: the call is an error saying both facts are
/// stored, the new fact is stored, and the other palace's drawer survives.
#[tokio::test]
async fn a_foreign_drawer_in_replaces_is_an_error_naming_both_stored() {
    let drawers: Drawers = Arc::default();
    let daemon = slot_daemon(drawers.clone()).await;
    let (one, two) = (policy("one"), policy("two"));
    let foreign = stored_id(&daemon, &two, "Two's fact").await;
    let result = run_in_policy(
        daemon.socket(),
        &one,
        "memory_remember",
        json!({"text": "One's fact", "replaces": [foreign]}),
        Replaces::Now,
    )
    .await;
    assert!(result.is_error(), "{}", result.content());
    assert!(
        result.content().contains("both are stored"),
        "{}",
        result.content()
    );
    assert_eq!(
        texts(&drawers),
        [
            (two.namespace.clone(), "Two's fact".to_string()),
            (one.namespace.clone(), "One's fact".to_string())
        ]
    );
}

/// Why: #13235 — a trusty-memory from before #14232 answers `-32008` when it
/// removed a drawer but could not write its audit record. A correction whose earlier drawer came
/// back so must not say "both are stored": the earlier drawer is gone. It is
/// still an error, naming the lost audit.
#[tokio::test]
async fn a_correction_whose_removal_was_not_audited_does_not_claim_both_stored() {
    let drawers: Drawers = Arc::default();
    let daemon = unaudited_daemon(drawers.clone()).await;
    let one = policy("one");
    let earlier = stored_id(&daemon, &one, "Marker is A").await;
    let result = run_in_policy(
        daemon.socket(),
        &one,
        "memory_remember",
        json!({"text": "Marker is B", "replaces": [earlier]}),
        Replaces::Now,
    )
    .await;
    assert!(result.is_error(), "{}", result.content());
    assert!(
        !result.content().contains("both are stored"),
        "{}",
        result.content()
    );
    assert!(
        result.content().contains("could not be audited"),
        "{}",
        result.content()
    );
    assert_eq!(
        texts(&drawers),
        [(one.namespace.clone(), "Marker is B".to_string())]
    );
}

/// Why: #13138 review (MEDIUM) — a `replaces` of more than 10 ids, or of a
/// blank id, is refused before any write; the stored drawers are unchanged.
#[tokio::test]
async fn an_oversized_or_blank_replaces_is_refused_before_any_write() {
    let drawers: Drawers = Arc::default();
    let daemon = slot_daemon(drawers.clone()).await;
    let one = policy("one");
    let old = stored_id(&daemon, &one, "Marker is A").await;
    let eleven: Vec<String> = (0..11).map(|n| format!("d{n}")).collect();
    for replaces in [json!(eleven), json!([" "])] {
        let result = run_in_policy(
            daemon.socket(),
            &one,
            "memory_remember",
            json!({"text": "Marker is B", "replaces": replaces}),
            Replaces::Now,
        )
        .await;
        assert!(result.is_error(), "{replaces}: {}", result.content());
        assert!(
            result.content().contains("nothing was saved"),
            "{}",
            result.content()
        );
        assert_eq!(
            texts(&drawers),
            [(one.namespace.clone(), "Marker is A".to_string())]
        );
    }
    assert!(!old.is_empty());
}

/// Why: #13059 removed the embedded fallback store, so a remember with no
/// trusty-memory daemon must fail visibly rather than land in a local file.
/// What: a remember through `run_in_policy` on a socket path nothing serves,
/// inside a tempdir. The socket is the function's own argument, so no
/// process-global env var is set. Asserts an error naming trusty-memory, the
/// socket and the failed dial, and no redb or usearch file under the tempdir.
/// Test: this test.
#[tokio::test]
async fn a_remember_on_a_dead_memory_socket_is_an_error_and_writes_no_local_store() {
    // #13059: no fallback store; the dead socket is the only outcome.
    let root = tempfile::tempdir().expect("tempdir");
    let socket = root.path().join("missing.sock");
    let result = run_in_policy(
        &socket,
        &policy("one"),
        "memory_remember",
        json!({"text": "Marker is A"}),
        Replaces::Now,
    )
    .await;
    let text = result.content();
    assert!(result.is_error(), "a dead socket returned success: {text}");
    assert!(!text.trim().is_empty(), "the error is empty");
    assert!(
        text.starts_with("Durable memory operation failed"),
        "{text}"
    );
    assert!(text.contains("trusty-memory"), "{text}");
    assert!(text.contains(&socket.display().to_string()), "{text}");
    assert!(text.contains("dial"), "not a dial failure: {text}");
    let stores: Vec<_> = walkdir::WalkDir::new(root.path())
        .into_iter()
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "redb" || ext == "usearch")
        })
        .collect();
    assert!(
        stores.is_empty(),
        "a fallback store was written: {stores:?}"
    );
}

fn contents(recalled: &Value) -> Vec<String> {
    recalled["result"]["results"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .filter_map(|h| h["content"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Why: P1 — a correction under the same `fact_key` replaces the prior fact,
/// so recall returns only the new value; a write with no `fact_key` behaves as
/// before (every write is a new drawer); a malformed key is refused before
/// the daemon, which would otherwise store it as an ordinary drawer.
#[tokio::test]
async fn fact_key_writes_replace_and_plain_writes_accumulate() {
    let drawers: Drawers = Arc::default();
    let daemon = slot_daemon(drawers.clone()).await;
    let one = policy("one");
    for colour in ["teal", "amber"] {
        run(
            &daemon,
            &one,
            "memory_remember",
            json!({"text": format!("Favourite colour is {colour}"), "fact_key": "pref:colour/favourite"}),
        )
        .await
        .expect("slot write stored");
    }
    let recalled = run(&daemon, &one, "memory_recall", json!({"query": "colour"}))
        .await
        .expect("recall");
    assert_eq!(contents(&recalled), ["Favourite colour is amber"]);

    for _ in 0..2 {
        run(
            &daemon,
            &one,
            "memory_write",
            json!({"text": "Walks at noon daily"}),
        )
        .await
        .expect("plain write stored");
    }
    let recalled = run(&daemon, &one, "memory_recall", json!({"query": "noon"}))
        .await
        .expect("recall");
    assert_eq!(contents(&recalled).len(), 3, "{recalled}");

    assert!(
        arguments(
            &one,
            "memory_write",
            json!({"text": "x y z w", "fact_key": "k"})
        )
        .is_err(),
        "a malformed fact_key would reach the daemon"
    );
    let (_, args) = arguments(
        &one,
        "memory_write",
        json!({"text": "x y z w", "fact_key": "pref:colour/favourite"}),
    )
    .expect("well-formed key");
    assert!(
        args["expires_at"].is_string(),
        "a slot fact needs a lifetime"
    );
}

/// Why: P1 — an assistant lists and forgets its own drawers, the palace forced
/// to its own namespace; another assistant's drawer is refused and survives.
#[tokio::test]
async fn forget_removes_own_drawers_and_refuses_another_assistants() {
    let mut registry = ToolRegistry::new();
    bind(&mut registry, "one");
    assert!(registry.contains("memory_forget") && registry.contains("memory_list"));

    let drawers: Drawers = Arc::default();
    let daemon = slot_daemon(drawers.clone()).await;
    let (one, two) = (policy("one"), policy("two"));
    for (who, text) in [(&one, "One keeps this fact"), (&two, "Two keeps this fact")] {
        run(&daemon, who, "memory_write", json!({ "text": text }))
            .await
            .expect("stored");
    }
    let id_of = |palace: &str| {
        drawers
            .lock()
            .map(|rows| rows.iter().find(|r| r.0 == palace).map(|r| r.1.clone()))
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let (own_id, their_id) = (id_of(&one.namespace), id_of(&two.namespace));

    let listed = run(&daemon, &one, "memory_list", json!({}))
        .await
        .expect("list");
    assert_eq!(contents(&listed), ["One keeps this fact"]);

    assert!(
        run(
            &daemon,
            &one,
            "memory_forget",
            json!({ "drawer_id": their_id })
        )
        .await
        .is_err(),
        "a foreign drawer was forgotten"
    );
    assert!(
        arguments(
            &one,
            "memory_forget",
            json!({"drawer_id": their_id, "palace": two.namespace})
        )
        .is_err(),
        "a foreign palace was accepted"
    );
    run(
        &daemon,
        &one,
        "memory_forget",
        json!({ "drawer_id": own_id }),
    )
    .await
    .expect("own drawer forgotten");

    let left: BTreeMap<String, String> = drawers
        .lock()
        .map(|rows| rows.iter().map(|r| (r.0.clone(), r.3.clone())).collect())
        .unwrap_or_default();
    assert_eq!(
        left,
        BTreeMap::from([(two.namespace.clone(), "Two keeps this fact".to_string())])
    );
}

/// Why: #12453 — the launcher's own PATH search found no binary on the remote
/// gate host, whose wrapper cannot pass `TA_M47_TRUSTY_MEMORY_BIN`, and the test then polled
/// for minutes before it failed.
/// What: returns `TA_M47_TRUSTY_MEMORY_BIN` as given; else the first
/// executable of `$CARGO_TARGET_DIR/debug/trusty-memory` (the workspace
/// `target/debug/trusty-memory` when unset), then `trusty-memory` on PATH
/// outside a `shims` dir; panics at once, naming all three, when none exists.
/// Test: `a_fact_survives_a_daemon_restart`.
fn trusty_memory_bin() -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    if let Some(bin) = std::env::var_os("TA_M47_TRUSTY_MEMORY_BIN") {
        return std::path::PathBuf::from(bin);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let mut candidates = vec![target.join("debug/trusty-memory")];
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path)
                .map(|dir| dir.join("trusty-memory"))
                .filter(|bin| !bin.components().any(|c| c.as_os_str() == "shims")),
        );
    }
    let executable = |bin: &std::path::Path| {
        std::fs::metadata(bin)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    match candidates.iter().find(|bin| executable(bin.as_path())) {
        Some(bin) => bin.clone(),
        None => panic!(
            "no trusty-memory binary: TA_M47_TRUSTY_MEMORY_BIN is unset, {} is not an \
             executable file, and PATH has none outside a shims dir. Supply one: set \
             TA_M47_TRUSTY_MEMORY_BIN=<path>, or `cargo build -p trusty-memory` into that \
             target dir, or put trusty-memory on PATH",
            candidates[0].display()
        ),
    }
}

/// Start the sandbox daemon in `dir` through the repo launcher; wait for RPC.
pub(crate) async fn start_sandbox(
    launcher: &std::path::Path,
    dir: &std::path::Path,
) -> tokio::process::Child {
    let mut command = tokio::process::Command::new(launcher);
    // #12453: resolve the binary here, so a miss fails before the launcher spawns.
    command.arg("--bin").arg(trusty_memory_bin());
    let child = command
        .arg("--dir")
        .arg(dir)
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("the sandbox launcher starts");
    let socket = dir.join("data/trusty-memory/trusty-memory.sock");
    let timeout = std::time::Duration::from_secs(5);
    for _ in 0..240 {
        let up = crate::memory::checked_rpc::call_with_timeout(
            &socket,
            "palace_list",
            json!({}),
            timeout,
        )
        .await;
        if up.is_ok() {
            return child;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!(
        "the sandbox trusty-memory daemon never answered at {}",
        socket.display()
    );
}

/// Stop the sandbox daemon through the launcher's `--stop`, by its pidfile.
pub(crate) async fn stop_sandbox(
    launcher: &std::path::Path,
    dir: &std::path::Path,
    mut child: tokio::process::Child,
) {
    let status = tokio::process::Command::new(launcher)
        .arg("--stop")
        .arg(dir)
        .status()
        .await
        .expect("the launcher runs --stop");
    assert!(status.success(), "sandbox --stop failed: {status}");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(20), child.wait()).await;
}

/// Stops the sandbox daemon in `.1` through the launcher `.0` when the test
/// panics before its own [`stop_sandbox`], so no failed test leaves a daemon
/// running (#14232). Declare it after the sandbox dir, so it drops first.
pub(crate) struct StopOnPanic<'a>(
    pub(crate) &'a std::path::Path,
    pub(crate) &'a std::path::Path,
);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut stop = std::process::Command::new(self.0);
            let status = stop.arg("--stop").arg(self.1).status();
            eprintln!("sandbox stopped after a panic: {status:?}");
        }
    }
}

/// Why: P3 — a fact saved by an assistant survives a trusty-memory restart and
/// is recalled from the same assistant palace; its correction stays the
/// current value after the restart too.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_fact_survives_a_daemon_restart; the test starts and stops the daemon only via \
            scripts/sandbox_memory_daemon.sh"]
async fn a_fact_survives_a_daemon_restart() {
    let launcher = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/sandbox_memory_daemon.sh");
    // Under /tmp: the launcher refuses a socket path longer than 100 bytes.
    let dir = tempfile::Builder::new()
        .prefix("m47-")
        .tempdir_in("/tmp")
        .expect("sandbox dir");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let one = policy("m47-proof");
    let write = |colour: &str| {
        arguments(
            &one,
            "memory_remember",
            json!({"text": format!("The favourite colour of the owner is {colour}"),
                   "fact_key": "pref:colour/favourite"}),
        )
        .expect("write arguments")
    };

    let daemon = start_sandbox(&launcher, dir.path()).await;
    for colour in ["teal", "amber"] {
        let (method, args) = write(colour);
        call(&socket, &one, &method, args)
            .await
            .expect("stored before restart");
    }
    stop_sandbox(&launcher, dir.path(), daemon).await;

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let (method, args) = arguments(&one, "memory_recall", json!({"query": "favourite colour"}))
        .expect("recall arguments");
    let mut recalled = Value::Null;
    for _ in 0..60 {
        recalled = call(&socket, &one, &method, args.clone())
            .await
            .expect("recall");
        if recalled.to_string().contains("amber") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    stop_sandbox(&launcher, dir.path(), daemon).await;
    let text = recalled.to_string();
    assert!(
        text.contains("amber"),
        "the fact did not survive the restart: {text}"
    );
    assert!(
        !text.contains("teal"),
        "the corrected fact is still current: {text}"
    );
    assert_eq!(recalled["namespace"], one.namespace);
}

/// One tool operation of `policy` against a real daemon at `socket`.
pub(crate) async fn on_socket(
    socket: &std::path::Path,
    policy: &MemoryPolicy,
    tool: &str,
    args: Value,
) -> anyhow::Result<Value> {
    let (method, args) = arguments(policy, tool, args).map_err(|e| anyhow::anyhow!(e))?;
    call(socket, policy, &method, args).await
}

/// `policy`'s recall of `query`, retried for up to 60 s until it names
/// `token` (the daemon indexes a write asynchronously); the last answer, or
/// the last error, as text.
async fn recall_until(
    socket: &std::path::Path,
    policy: &MemoryPolicy,
    query: &str,
    token: &str,
) -> String {
    let mut text = String::new();
    for _ in 0..60 {
        text = match on_socket(socket, policy, "memory_recall", json!({ "query": query })).await {
            Ok(value) => value.to_string(),
            Err(error) => format!("recall error: {error:#}"),
        };
        if text.contains(token) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    text
}

/// Why: See #12453 R2 item 5A — the per-palace rule was proved only against
/// `uds_mock`; this proves it on the real daemon: a fact assistant A saves is
/// not recalled, listed or forgotten by assistant B on the same trusty-memory,
/// and A still recalls it afterwards.
/// What: one sandbox daemon; A and B each save one fact; B recalls (its own
/// palace, then naming A's), lists, and forgets A's drawer by id; A recalls.
/// Every answer is collected before the daemon stops, then asserted, so a
/// failed check never leaves the daemon running.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            another_assistant_cannot_recall_list_or_forget_a_fact_on_the_real_daemon; the test \
            starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn another_assistant_cannot_recall_list_or_forget_a_fact_on_the_real_daemon() {
    const A_TOKEN: &str = "zephyr-4417";
    const B_TOKEN: &str = "tandem-bicycle";
    let launcher = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/sandbox_memory_daemon.sh");
    // Under /tmp: the launcher refuses a socket path longer than 100 bytes.
    let dir = tempfile::Builder::new()
        .prefix("m47i-")
        .tempdir_in("/tmp")
        .expect("sandbox dir");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let (a, b) = (policy("m47-iso-a"), policy("m47-iso-b"));
    assert_ne!(
        a.namespace, b.namespace,
        "the two assistants share a palace"
    );

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let saved_a = on_socket(
        &socket,
        &a,
        "memory_remember",
        json!({ "text": format!("The owner's locker code is {A_TOKEN}") }),
    )
    .await;
    let saved_b = on_socket(
        &socket,
        &b,
        "memory_remember",
        json!({ "text": format!("The owner rides a {B_TOKEN} on Sundays") }),
    )
    .await;
    let a_id = saved_a
        .as_ref()
        .ok()
        .and_then(|v| {
            v["result"]["drawer_id"]
                .as_str()
                .or_else(|| v["result"]["id"].as_str())
        })
        .unwrap_or_default()
        .to_string();
    let a_before = recall_until(&socket, &a, "locker code", A_TOKEN).await;
    // B's own fact proves B's reads work, so its misses below are not vacuous.
    let b_own = recall_until(&socket, &b, "bicycle", B_TOKEN).await;
    let b_recall = on_socket(
        &socket,
        &b,
        "memory_recall",
        json!({"query": "locker code"}),
    )
    .await;
    // Naming A's palace: refusing before the daemon is the stronger answer.
    let b_named = match arguments(
        &b,
        "memory_recall",
        json!({"query": "locker code", "palace": a.namespace}),
    ) {
        Err(_) => None,
        Ok((method, args)) => Some(call(&socket, &b, &method, args).await),
    };
    let b_list = on_socket(&socket, &b, "memory_list", json!({})).await;
    let b_forget = on_socket(&socket, &b, "memory_forget", json!({ "drawer_id": a_id })).await;
    let b_forget_named = arguments(
        &b,
        "memory_forget",
        json!({"drawer_id": a_id, "palace": a.namespace}),
    );
    let a_after = recall_until(&socket, &a, "locker code", A_TOKEN).await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    assert!(
        saved_a.is_ok() && saved_b.is_ok(),
        "a write failed: {saved_a:?} {saved_b:?}"
    );
    assert!(!a_id.is_empty(), "A's write named no drawer: {saved_a:?}");
    assert!(
        a_before.contains(A_TOKEN),
        "A cannot recall its own fact: {a_before}"
    );
    assert!(
        b_own.contains(B_TOKEN),
        "B cannot recall its own fact: {b_own}"
    );
    let b_recall = b_recall.expect("B's own-palace recall answers");
    assert_eq!(b_recall["namespace"], b.namespace);
    assert!(
        !b_recall.to_string().contains(A_TOKEN),
        "B recalled A's fact: {b_recall}"
    );
    if let Some(Ok(named)) = &b_named {
        assert!(
            !named.to_string().contains(A_TOKEN),
            "B read A's palace by name: {named}"
        );
    }
    let b_list = b_list.expect("B's own-palace list answers");
    assert!(
        !b_list.to_string().contains(A_TOKEN),
        "B listed A's fact: {b_list}"
    );
    assert!(
        b_forget.is_err(),
        "B forgot A's drawer {a_id}: {b_forget:?}"
    );
    assert!(
        b_forget_named.is_err(),
        "B was allowed to name A's palace in a forget"
    );
    assert!(
        a_after.contains(A_TOKEN),
        "A's fact did not survive B's forget: {a_after}"
    );
}

/// The sandbox launcher, and a fresh sandbox dir under /tmp named `prefix…`.
pub(crate) fn sandbox(prefix: &str) -> (std::path::PathBuf, tempfile::TempDir) {
    let launcher = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/sandbox_memory_daemon.sh");
    // Under /tmp: the launcher refuses a socket path longer than 100 bytes.
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("sandbox dir");
    (launcher, dir)
}

/// The data dir of `palace` in the sandbox at `dir`: `<data root>/<palace>`,
/// where the data root is `data/trusty-memory`, or its `palaces/` subdir when
/// that legacy layout exists (`resolve_palace_registry_dir`).
pub(crate) fn palace_dir(dir: &std::path::Path, palace: &str) -> std::path::PathBuf {
    let root = dir.join("data/trusty-memory");
    let legacy = root.join("palaces");
    let root = if legacy.is_dir() { legacy } else { root };
    root.join(palace)
}

/// The deletion-journal records (`maintenance_deletions.jsonl`) of `palace`
/// in the sandbox at `dir` that name `drawer`. Panics when the palace dir
/// holds no `palace.json`, when the journal exists but cannot be read, or when
/// a line of it does not parse, so a journal never read never reads as "no
/// record". Only a missing journal in a found palace means no records.
fn journal_records(dir: &std::path::Path, palace: &str, drawer: &str) -> Vec<Value> {
    let palace_dir = palace_dir(dir, palace);
    assert!(
        palace_dir.join("palace.json").is_file(),
        "no palace at {}",
        palace_dir.display()
    );
    let journal = palace_dir.join("maintenance_deletions.jsonl");
    let text = match std::fs::read_to_string(&journal) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("the journal {} is unreadable: {error}", journal.display()),
    };
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|error| panic!("a journal line does not parse ({error}): {line}"))
        })
        .filter(|rec| rec["drawer_id"].as_str() == Some(drawer))
        .collect()
}

/// The drawer id a remember answered with, or `""`.
pub(crate) fn drawer_of(saved: &anyhow::Result<Value>) -> String {
    saved
        .as_ref()
        .ok()
        .and_then(|v| {
            v["result"]["drawer_id"]
                .as_str()
                .or_else(|| v["result"]["id"].as_str())
        })
        .unwrap_or_default()
        .to_string()
}

/// `(drawer id, fact_key, content)` of every drawer a `memory_list` answered.
pub(crate) fn listed(list: &anyhow::Result<Value>) -> Vec<(String, Option<String>, String)> {
    let Some(rows) = list
        .as_ref()
        .ok()
        .and_then(|v| v["result"]["drawers"].as_array())
    else {
        return Vec::new();
    };
    rows.iter()
        .map(|r| {
            (
                r["drawer_id"].as_str().unwrap_or_default().to_string(),
                r["fact_key"].as_str().map(str::to_string),
                r["content"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// Whether `list` names drawer `id`.
fn lists(list: &anyhow::Result<Value>, id: &str) -> bool {
    listed(list).iter().any(|(drawer, _, _)| drawer == id)
}

/// Why: #12453 R2 — a forget the assistant makes must leave the palace's
/// deletion record (#13235), and the record must name that drawer, not
/// another one, and hold no memory text.
/// What: one sandbox daemon; the assistant saves two facts and forgets one
/// through the same `memory_forget` path the isolation test uses; then the
/// palace's `maintenance_deletions.jsonl` is read after the daemon stops.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            an_assistant_forget_is_journalled_with_its_caller_on_the_real_daemon; the test \
            starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn an_assistant_forget_is_journalled_with_its_caller_on_the_real_daemon() {
    const TOKEN: &str = "marigold-5521";
    let (launcher, dir) = sandbox("r2f-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let a = policy("r2-forget");

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let saved = on_socket(
        &socket,
        &a,
        "memory_remember",
        json!({ "text": format!("The owner's spare key hides under the {TOKEN} pot") }),
    )
    .await;
    let kept = on_socket(
        &socket,
        &a,
        "memory_remember",
        json!({ "text": "The owner's bicycle is parked in the garden shed" }),
    )
    .await;
    let (forgotten, kept_id) = (drawer_of(&saved), drawer_of(&kept));
    let forgot = on_socket(
        &socket,
        &a,
        "memory_forget",
        json!({ "drawer_id": forgotten }),
    )
    .await;
    let list = on_socket(&socket, &a, "memory_list", json!({})).await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    assert!(
        !forgotten.is_empty() && !kept_id.is_empty(),
        "a write named no drawer: {saved:?} {kept:?}"
    );
    assert!(forgot.is_ok(), "the forget failed: {forgot:?}");
    assert!(!lists(&list, &forgotten), "D is still listed: {list:?}");
    assert!(lists(&list, &kept_id), "the other fact went too: {list:?}");
    let records = journal_records(dir.path(), &a.namespace, &forgotten);
    assert_eq!(records.len(), 1, "one record for D: {records:?}");
    let rec = &records[0];
    assert_eq!(rec["reason"], "user_forget", "{rec}");
    assert_eq!(rec["caller"], "mcp", "the record names its caller: {rec}");
    assert_eq!(rec["palace"], a.namespace.as_str(), "{rec}");
    assert!(
        rec["at"].as_str().is_some_and(|at| !at.is_empty()),
        "the record carries its time: {rec}"
    );
    assert!(rec.get("drawer").is_none(), "no content copy: {rec}");
    assert!(
        !rec.to_string().contains(TOKEN),
        "memory text leaked: {rec}"
    );
    assert!(
        journal_records(dir.path(), &a.namespace, &kept_id).is_empty(),
        "a record names the drawer that was not forgotten"
    );
}

/// Drawer `id` of `policy` as the daemon at `socket` answers it now: the text
/// `memory_list` shows for it, and the text a recall of `query` finds it with.
async fn list_and_recall(
    socket: &std::path::Path,
    policy: &MemoryPolicy,
    id: &str,
    query: &str,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    let list = on_socket(socket, policy, "memory_list", json!({})).await;
    if let Err(error) = &list {
        anyhow::bail!("memory_list: {error:#}");
    }
    let in_list = listed(&list)
        .into_iter()
        .find(|(drawer, _, _)| drawer == id)
        .map(|(_, _, text)| text);
    let found = on_socket(socket, policy, "memory_recall", json!({ "query": query })).await?;
    let hits = found["result"]["results"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("a recall answer without results: {found}"))?;
    let in_recall = hits
        .iter()
        .find(|hit| hit["drawer_id"].as_str() == Some(id))
        .and_then(|hit| hit["content"].as_str())
        .map(str::to_string);
    Ok((in_list, in_recall))
}

/// [`list_and_recall`], retried for up to 60 s until a recall finds the drawer:
/// the daemon indexes a write later and warms up after a start.
async fn list_and_recall_until_found(
    socket: &std::path::Path,
    policy: &MemoryPolicy,
    id: &str,
    query: &str,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    let mut state = list_and_recall(socket, policy, id, query).await;
    for _ in 0..60 {
        if matches!(&state, Ok((_, Some(_)))) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        state = list_and_recall(socket, policy, id, query).await;
    }
    state
}

/// Why: #14232 — trusty-memory writes a drawer's deletion record before it
/// removes the drawer, so a record it cannot write removes nothing, on disk
/// included. The assistant must read that as a plain failure: not as "done",
/// and not as the removed-without-a-record outcome (`-32008`, #13235).
/// What: a directory where the palace's journal file belongs makes the append
/// fail; the forget runs through [`run_in_policy`], which classifies the
/// answer. The result is a plain-failure error that says nothing was removed
/// and names the drawer. Both drawers keep their full text in the list and in
/// a recall, before and after a daemon restart with the journal still blocked,
/// and no record exists. With the directory gone, the same forget removes that
/// drawer; after another restart it is still gone, the other one is still
/// there, and the journal holds one `user_forget` record. Each state is
/// printed, so a run with `--show-output` shows it.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_forget_with_a_blocked_journal_removes_nothing_on_the_real_daemon; the test \
            starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn a_forget_with_a_blocked_journal_removes_nothing_on_the_real_daemon() {
    const FORGOTTEN: &str = "The owner's passport renewal is due in early spring";
    const KEPT: &str = "The owner's umbrella hangs by the back door";
    let (launcher, dir) = sandbox("r2b-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let a = policy("r2-blocked");
    let _guard = StopOnPanic(&launcher, dir.path());

    // Every answer is collected before its daemon stops, then asserted.
    let daemon = start_sandbox(&launcher, dir.path()).await;
    let saved = on_socket(&socket, &a, "memory_remember", json!({ "text": FORGOTTEN })).await;
    let kept = on_socket(&socket, &a, "memory_remember", json!({ "text": KEPT })).await;
    let (drawer, kept_id) = (drawer_of(&saved), drawer_of(&kept));
    let palace = palace_dir(dir.path(), &a.namespace);
    let palace_found = palace.join("palace.json").is_file();
    let journal = palace.join("maintenance_deletions.jsonl");
    let blocked = std::fs::create_dir_all(&journal);
    let forget = || {
        let args = json!({ "drawer_id": drawer });
        run_in_policy(&socket, &a, "memory_forget", args, Replaces::Now)
    };
    let refused = forget().await;
    let refused_drawer =
        list_and_recall_until_found(&socket, &a, &drawer, "passport renewal").await;
    let refused_kept = list_and_recall_until_found(&socket, &a, &kept_id, "umbrella").await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    // The same data, the journal path still blocked.
    let still_blocked = journal.is_dir();
    let daemon = start_sandbox(&launcher, dir.path()).await;
    let restarted_drawer =
        list_and_recall_until_found(&socket, &a, &drawer, "passport renewal").await;
    let restarted_kept = list_and_recall_until_found(&socket, &a, &kept_id, "umbrella").await;
    // Removing it also proves that the directory is empty: no record went there.
    let unblocked = std::fs::remove_dir(&journal);
    let rotated = palace.join("maintenance_deletions.1.jsonl").exists();
    let retried = forget().await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    let daemon = start_sandbox(&launcher, dir.path()).await;
    // The kept one first: its recall proves that recall works, so one miss of
    // the forgotten one is not a daemon that is still warming.
    let final_kept = list_and_recall_until_found(&socket, &a, &kept_id, "umbrella").await;
    let final_drawer = list_and_recall(&socket, &a, &drawer, "passport renewal").await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    println!("STATE drawer to forget: {drawer}, drawer to keep: {kept_id}");
    println!("STATE answer while blocked: {}", refused.content());
    println!("STATE after the refusal (list, recall): {refused_drawer:?} / {refused_kept:?}");
    println!(
        "STATE after a restart, journal still blocked={still_blocked}: \
         {restarted_drawer:?} / {restarted_kept:?}"
    );
    println!("STATE journal directory empty and removed: {unblocked:?}; rotated file: {rotated}");
    println!("STATE answer after the repair: {}", retried.content());
    println!("STATE after the repair and a restart: {final_drawer:?} / {final_kept:?}");

    assert!(
        !drawer.is_empty() && !kept_id.is_empty(),
        "a write named no drawer: {saved:?} {kept:?}"
    );
    assert!(palace_found, "no palace at {}", palace.display());
    assert!(blocked.is_ok(), "could not block the journal: {blocked:?}");
    let text = refused.content();
    assert!(refused.is_error(), "a refused forget read as done: {text}");
    assert!(
        !text.starts_with(UNAUDITED_REMOVAL),
        "read as a removal without a record: {text}"
    );
    assert!(
        text.starts_with("Durable memory operation failed"),
        "not the plain-failure outcome: {text}"
    );
    assert!(
        text.contains("nothing was removed"),
        "the error does not say that nothing was removed: {text}"
    );
    assert!(text.contains(&drawer), "the error names no drawer: {text}");

    assert!(still_blocked, "the journal was not blocked at the restart");
    let whole = |text: &str| (Some(text.to_string()), Some(text.to_string()));
    for (when, state, expected) in [
        ("after the refusal", refused_drawer, whole(FORGOTTEN)),
        ("after the refusal", refused_kept, whole(KEPT)),
        ("after the restart", restarted_drawer, whole(FORGOTTEN)),
        ("after the restart", restarted_kept, whole(KEPT)),
        ("after the retry and a restart", final_drawer, (None, None)),
        ("after the retry and a restart", final_kept, whole(KEPT)),
    ] {
        let state = state.unwrap_or_else(|error| panic!("{when}: {error:#}"));
        assert_eq!(state, expected, "(list, recall) {when}");
    }

    assert!(
        unblocked.is_ok() && !rotated,
        "the refused forget left a record: {unblocked:?}, rotated file: {rotated}"
    );
    let text = retried.content();
    assert!(!retried.is_error(), "the retried forget failed: {text}");
    let records = journal_records(dir.path(), &a.namespace, &drawer);
    println!("STATE records of the forgotten drawer: {records:?}");
    assert_eq!(records.len(), 1, "one record for the drawer: {records:?}");
    assert_eq!(records[0]["reason"], "user_forget", "{records:?}");
    assert!(
        journal_records(dir.path(), &a.namespace, &kept_id).is_empty(),
        "a record names the drawer that was not forgotten"
    );
}

/// Why: #12453 R2 / #13235 — a drawer removed by a `replaces` correction must
/// leave one deletion record the owner can find by drawer id; a slot
/// correction (`fact_key`) retires its old drawer instead, which ADR-0028 D6
/// keeps ("demoted, never deleted"), so that drawer has no record. #13432:
/// the assistant's list hides it, while a direct daemon list (the audit read)
/// still shows it, holding no slot.
/// What: one sandbox daemon; a plain fact corrected through
/// [`run_in_policy`] with `replaces` (the forget it runs is the MCP
/// `memory_forget`); then a slot written twice. The journal and both listings
/// are read after the daemon stops.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_replaced_drawer_is_journalled_and_a_retired_slot_drawer_is_hidden_but_kept_on_the_real_daemon; \
            the test starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn a_replaced_drawer_is_journalled_and_a_retired_slot_drawer_is_hidden_but_kept_on_the_real_daemon()
 {
    const SLOT: &str = "pref:colour/favourite";
    let (launcher, dir) = sandbox("r2r-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let a = policy("r2-replace");
    let slot_write = |colour: &str| json!({"text": format!("The favourite colour of the owner is {colour}"), "fact_key": SLOT});

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let first = on_socket(
        &socket,
        &a,
        "memory_remember",
        json!({ "text": "The owner's library card number is quartz-7310" }),
    )
    .await;
    let replaced = drawer_of(&first);
    let corrected = run_in_policy(
        &socket,
        &a,
        "memory_remember",
        json!({"text": "The owner's library card number is quartz-7311", "replaces": [replaced]}),
        Replaces::Now,
    )
    .await;
    let teal = on_socket(&socket, &a, "memory_remember", slot_write("teal")).await;
    let amber = on_socket(&socket, &a, "memory_remember", slot_write("amber")).await;
    // #13432: the model asks to see retired drawers; the assistant path hides them anyway.
    let list = on_socket(&socket, &a, "memory_list", json!({"hide_retired": false})).await;
    // #13432: the audit read, straight to the daemon with no hide_retired.
    let audit = crate::memory::checked_rpc::call_with_timeout(
        &socket,
        "memory_list",
        json!({ "palace": a.namespace }),
        std::time::Duration::from_secs(30),
    )
    .await
    .map(|result| json!({ "result": result }));
    stop_sandbox(&launcher, dir.path(), daemon).await;

    let (retired, current) = (drawer_of(&teal), drawer_of(&amber));
    assert!(
        !replaced.is_empty() && !retired.is_empty() && !current.is_empty(),
        "a write named no drawer: {first:?} {teal:?} {amber:?}"
    );
    assert!(
        !corrected.is_error(),
        "the correction failed: {}",
        corrected.content()
    );
    assert!(
        !lists(&list, &replaced),
        "the replaced drawer is listed: {list:?}"
    );
    let records = journal_records(dir.path(), &a.namespace, &replaced);
    assert_eq!(
        records.len(),
        1,
        "one record for the replaced drawer: {records:?}"
    );
    assert_eq!(records[0]["reason"], "user_forget", "{records:?}");
    assert_eq!(records[0]["caller"], "mcp", "{records:?}");
    assert!(
        !records[0].to_string().contains("quartz-7310"),
        "memory text leaked: {records:?}"
    );

    // #13432: through the assistant the retired drawer and its old value are gone.
    assert!(list.is_ok(), "the assistant's list failed: {list:?}");
    let rows = listed(&list);
    let row = |id: &str| rows.iter().find(|(drawer, _, _)| drawer == id).cloned();
    assert!(
        row(retired.as_str()).is_none(),
        "the retired slot drawer reached the assistant: {rows:?}"
    );
    assert!(
        rows.iter().all(|(_, _, text)| !text.contains("teal")),
        "the old value reached the assistant: {rows:?}"
    );
    let (_, current_key, _) = row(current.as_str())
        .unwrap_or_else(|| panic!("the slot's new drawer is not listed: {rows:?}"));
    assert_eq!(current_key.as_deref(), Some(SLOT), "{rows:?}");
    // #13432: a direct daemon list still holds the retired drawer, with no slot.
    let audit_rows = listed(&audit);
    let (_, retired_key, retired_text) = audit_rows
        .iter()
        .find(|(drawer, _, _)| *drawer == retired)
        .cloned()
        .unwrap_or_else(|| panic!("the retired slot drawer is not readable: {audit:?}"));
    assert!(retired_text.contains("teal"), "{audit_rows:?}");
    assert_ne!(
        retired_key.as_deref(),
        Some(SLOT),
        "two slot holders: {audit_rows:?}"
    );
    assert!(
        journal_records(dir.path(), &a.namespace, &retired).is_empty(),
        "a retired slot drawer was recorded as removed"
    );
}

/// The pid in the sandbox's `sandbox.pid`, or why it is not this sandbox's
/// daemon. Accepted by the launcher's own `owned_pid` test: a pid above 1
/// whose command names `<resolved dir>/bin/trusty-memory serve --foreground`.
fn owned_daemon_pid(dir: &std::path::Path) -> Result<String, String> {
    let pidfile = dir.join("sandbox.pid");
    let pid = std::fs::read_to_string(&pidfile)
        .map_err(|e| format!("cannot read {}: {e}", pidfile.display()))?
        .trim()
        .to_string();
    let plain = !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit());
    if !plain || !pid.parse::<u32>().is_ok_and(|n| n > 1) {
        return Err(format!("the pidfile holds {pid:?}, not a pid above 1"));
    }
    // The launcher records its argv under `pwd -P` of the sandbox dir.
    let resolved =
        std::fs::canonicalize(dir).map_err(|e| format!("cannot resolve {}: {e}", dir.display()))?;
    let out = std::process::Command::new("ps")
        .args(["-p", pid.as_str(), "-o", "command="])
        .output()
        .map_err(|e| format!("ps did not run: {e}"))?;
    let command = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let token = format!(
        " {}/bin/trusty-memory serve --foreground ",
        resolved.display()
    );
    if format!(" {command} ").contains(&token) {
        Ok(pid)
    } else {
        Err(format!("pid {pid} runs {command:?}, not{token}"))
    }
}

/// Why: #12453 R2 — a store that persisted only on a graceful stop would pass
/// `a_fact_survives_a_daemon_restart`; a SIGKILL leaves no time to flush.
/// What: a slot fact and its correction are saved; the daemon pid in the
/// launcher's `sandbox.pid`, once [`owned_daemon_pid`] confirms it, gets
/// SIGKILL; the launcher starts it again. The slot's one holder is the
/// corrected value, and recall returns it and not the old one. With no
/// confirmed pid nothing is signalled and the test fails after the stop.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_corrected_fact_survives_a_killed_daemon; the test starts the daemon only via \
            scripts/sandbox_memory_daemon.sh and kills only the pid that launcher recorded"]
async fn a_corrected_fact_survives_a_killed_daemon() {
    const SLOT: &str = "pref:colour/favourite";
    let (launcher, dir) = sandbox("r2k-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let one = policy("r2-killed");

    let mut daemon = start_sandbox(&launcher, dir.path()).await;
    let mut saved = Vec::new();
    for colour in ["teal", "amber"] {
        saved.push(
            on_socket(
                &socket,
                &one,
                "memory_remember",
                json!({"text": format!("The favourite colour of the owner is {colour}"),
                       "fact_key": SLOT}),
            )
            .await,
        );
    }
    // SIGKILL only a pid the launcher's own ownership test would accept.
    let killed = match owned_daemon_pid(dir.path()) {
        Ok(pid) => match std::process::Command::new("kill")
            .arg("-KILL")
            .arg(&pid)
            .status()
        {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("SIGKILL of pid {pid} failed: {status}")),
            Err(error) => Err(format!("kill did not run for pid {pid}: {error}")),
        },
        Err(why) => Err(why),
    };
    if let Err(why) = killed {
        stop_sandbox(&launcher, dir.path(), daemon).await;
        panic!("the daemon was not killed ({why}); writes before: {saved:?}");
    }
    // The launcher exits once its daemon is dead.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(20), daemon.wait()).await;

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let list = on_socket(&socket, &one, "memory_list", json!({})).await;
    let recalled = recall_until(&socket, &one, "favourite colour", "amber").await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    assert!(
        saved.iter().all(|s| s.is_ok()),
        "a write failed before the kill: {saved:?}"
    );
    let holders: Vec<_> = listed(&list)
        .into_iter()
        .filter(|(_, key, _)| key.as_deref() == Some(SLOT))
        .collect();
    assert_eq!(holders.len(), 1, "one slot holder after the kill: {list:?}");
    assert!(
        holders[0].2.contains("amber"),
        "the corrected value did not survive the kill: {holders:?}"
    );
    assert!(
        recalled.contains("amber"),
        "recall did not return the corrected value after the kill: {recalled}"
    );
    assert!(
        !recalled.contains("teal"),
        "recall returned the old value after the kill: {recalled}"
    );
}

/// A trusty-memory read forwarded to the daemon at `socket` over RPC, in the
/// place of the MCP tool the ask wraps.
struct DaemonRead {
    name: String,
    socket: std::path::PathBuf,
}

#[async_trait::async_trait]
impl trusty_code::tools::ToolExecutor for DaemonRead {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({"type": "function", "function": {"name": self.name,
               "parameters": {"type": "object", "properties": {}}}})
    }

    async fn execute(&self, args: Value) -> trusty_code::tools::ToolResult {
        let method = self.name.rsplit("__").next().unwrap_or(&self.name);
        let timeout = std::time::Duration::from_secs(30);
        match crate::memory::checked_rpc::call_with_timeout(&self.socket, method, args, timeout)
            .await
        {
            Ok(value) => trusty_code::tools::ToolResult::ok(value.to_string()),
            Err(error) => trusty_code::tools::ToolResult::err(format!("{error:#}")),
        }
    }
}

/// The ask's composed `palace_list`, which the read wrapper calls itself (#13892).
fn palace_list_name() -> String {
    trusty_code::mcp::composed_name(crate::ask::memory_read::MEMORY_SERVER, "palace_list")
}

/// The ask's `kg_query` and `kg_list_subjects` for an assistant whose own
/// palace is `own`, wrapped by [`crate::ask::memory_read::wrap`] over the
/// daemon at `socket`; returned as `(kg_query, kg_list_subjects)`.
fn graph_reads(
    socket: &std::path::Path,
    own: &str,
) -> (
    Arc<dyn trusty_code::tools::ToolExecutor>,
    Arc<dyn trusty_code::tools::ToolExecutor>,
) {
    let (mut reads, _) = ask_reads(socket, own, &["kg_query", "kg_list_subjects"]);
    let subjects = reads.pop().expect("kg_list_subjects was wrapped");
    (reads.pop().expect("kg_query was wrapped"), subjects)
}

/// The ask's wrapped reads `tools`, in order, for an assistant whose own
/// palace is `own`, over the daemon at `socket`; with the count of the
/// wrapper's own `palace_list` calls to that daemon (#13892).
fn ask_reads(
    socket: &std::path::Path,
    own: &str,
    tools: &[&str],
) -> (
    Vec<Arc<dyn trusty_code::tools::ToolExecutor>>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut scratch = trusty_code::tools::ToolRegistry::new();
    let mut kept = Vec::new();
    for tool in tools {
        let name = trusty_code::mcp::composed_name(crate::ask::memory_read::MEMORY_SERVER, tool);
        scratch.register(Arc::new(DaemonRead {
            name: name.clone(),
            socket: socket.to_path_buf(),
        }));
        kept.push(name);
    }
    // #13892: the own-store check asks this daemon, as the ask's server would.
    let listed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    scratch.register(Arc::new(CountedPalaceList {
        read: DaemonRead {
            name: palace_list_name(),
            socket: socket.to_path_buf(),
        },
        calls: Arc::clone(&listed),
    }));
    let (_, wrapped) = crate::ask::memory_read::wrap(&scratch, kept, Ok(own.into()));
    let find = |tool: &&str| {
        wrapped
            .iter()
            .find(|t| t.name().ends_with(&format!("__{tool}")))
            .cloned()
            .unwrap_or_else(|| panic!("{tool} was not wrapped"))
    };
    (tools.iter().map(find).collect(), listed)
}

/// The daemon's `palace_list`, counting the calls the read wrapper makes.
struct CountedPalaceList {
    read: DaemonRead,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl trusty_code::tools::ToolExecutor for CountedPalaceList {
    fn name(&self) -> &str {
        self.read.name()
    }

    fn schema(&self) -> Value {
        self.read.schema()
    }

    async fn execute(&self, args: Value) -> trusty_code::tools::ToolResult {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.read.execute(args).await
    }
}

/// Why: #13432 with #13549 — one list call must both hide the own retired
/// drawer and return nothing of another palace, on each list path, even when
/// the model asks to see retired drawers.
/// What: the mock applies `palace` and `hide_retired` only as sent, and lists
/// every palace when none is sent, so losing either scope shows a wrong row.
/// A list naming the other palace is refused before any daemon call.
/// Test: itself.
#[tokio::test]
async fn one_list_call_hides_an_own_retired_drawer_and_returns_no_foreign_one() {
    const CURRENT: &str = "Favourite colour is amber";
    const RETIRED: &str = "Favourite colour is teal";
    const FOREIGN: &str = "FOREIGN-FACT the gate code is 4471";
    let (one, two) = (policy("one"), policy("two"));
    let rows = [
        (one.namespace.clone(), false, CURRENT),
        (one.namespace.clone(), true, RETIRED),
        (two.namespace.clone(), false, FOREIGN),
    ];
    let calls = Arc::new(Mutex::new(0_usize));
    let seen = calls.clone();
    let listed = json!({ "palaces": [one.namespace, two.namespace] });
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let (method, rows, listed) = (method.to_string(), rows.clone(), listed.clone());
        // #14051: the prompts-room lookup finds none and is not a model list.
        let lookup = params["room"] == json!("prompts");
        // #13892: the ask's own-store check asks `palace_list`; lists are counted.
        if method == "memory_list" && !lookup {
            *seen.lock().expect("lock") += 1;
        }
        Box::pin(async move {
            if method == "palace_list" {
                return Ok(listed);
            }
            if lookup {
                return Ok(json!({ "drawers": [] }));
            }
            if method != "memory_list" {
                return Err(RpcError::method_not_found(&method, &[]));
            }
            let hide = params["hide_retired"] == json!(true);
            let palace = params["palace"].as_str();
            let drawers: Vec<Value> = rows
                .iter()
                .filter(|(own, retired, _)| {
                    palace.is_none_or(|p| p == own.as_str()) && !(hide && *retired)
                })
                .map(|(_, _, text)| json!({ "content": text }))
                .collect();
            Ok(json!({ "drawers": drawers, "hide_retired": hide }))
        })
    })
    .await;
    let name =
        trusty_code::mcp::composed_name(crate::ask::memory_read::MEMORY_SERVER, "memory_list");
    let mut scratch = trusty_code::tools::ToolRegistry::new();
    for tool in [name.clone(), palace_list_name()] {
        scratch.register(Arc::new(DaemonRead {
            name: tool,
            socket: daemon.socket().to_path_buf(),
        }));
    }
    let own = Ok(one.namespace.as_str().into());
    let (_, wrapped) = crate::ask::memory_read::wrap(&scratch, vec![name], own);
    assert_eq!(wrapped.len(), 1, "the list is wrapped");

    let opt_out = json!({ "hide_retired": false });
    let asked = wrapped[0].execute(opt_out.clone()).await;
    let bound = run_bound(daemon.socket(), &one, "memory_list", opt_out).await;

    for (path, error, text) in [
        ("ask", asked.is_error(), asked.content()),
        ("bound", bound.is_error(), bound.content()),
    ] {
        assert!(!error, "{path}: {text}");
        assert!(text.contains(CURRENT), "{path}: {text}");
        assert!(!text.contains(RETIRED), "{path}: {text}");
        assert!(!text.contains(FOREIGN), "{path}: {text}");
    }
    assert_eq!(*calls.lock().expect("lock"), 2, "one call per list");

    let foreign = json!({ "palace": two.namespace, "hide_retired": false });
    let asked = wrapped[0].execute(foreign.clone()).await;
    let bound = run_bound(daemon.socket(), &one, "memory_list", foreign).await;

    assert!(asked.is_error(), "ask: {}", asked.content());
    assert!(bound.is_error(), "bound: {}", bound.content());
    assert_eq!(*calls.lock().expect("lock"), 2, "a refused list was sent");
}

/// Why: See #12453 R2 item 4 — the ask still offers `kg_query` and
/// `kg_list_subjects`; assistant B naming A's palace or namespace on them must
/// be refused or read only B's graph, and B's forget of A's drawer must leave
/// it in place with no deletion record.
/// What: one sandbox daemon; A and B each save a fact and assert one triple
/// (the setup writes triples over raw RPC); the reads run through the ask's
/// wrapper over a tool that forwards to the daemon. A's own list proves A's
/// subject is there to find.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            another_assistant_cannot_reach_a_fact_through_the_graph_tools_on_the_real_daemon; \
            the test starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn another_assistant_cannot_reach_a_fact_through_the_graph_tools_on_the_real_daemon() {
    const A_TOKEN: &str = "zephyr-4417";
    const A_SUBJECT: &str = "owner-locker-r2a";
    const B_SUBJECT: &str = "owner-bicycle-r2b";
    let (launcher, dir) = sandbox("r2g-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let (a, b) = (policy("r2-graph-a"), policy("r2-graph-b"));
    let timeout = std::time::Duration::from_secs(30);

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let saved_a = on_socket(
        &socket,
        &a,
        "memory_remember",
        json!({ "text": format!("The owner's locker code is {A_TOKEN}") }),
    )
    .await;
    let saved_b = on_socket(
        &socket,
        &b,
        "memory_remember",
        json!({ "text": "The owner rides a tandem bicycle on Sundays" }),
    )
    .await;
    let mut asserted = Vec::new();
    for (palace, subject, object) in [
        (&a.namespace, A_SUBJECT, A_TOKEN),
        (&b.namespace, B_SUBJECT, "tandem"),
    ] {
        let triple = json!({"palace": palace, "subject": subject,
                            "predicate": "has_value", "object": object});
        asserted.push(
            crate::memory::checked_rpc::call_with_timeout(&socket, "kg_assert", triple, timeout)
                .await,
        );
    }
    let (a_query, a_subjects) = graph_reads(&socket, &a.namespace);
    let (b_query, b_subjects) = graph_reads(&socket, &b.namespace);
    let a_own = a_subjects.execute(json!({})).await;
    let b_own = b_subjects.execute(json!({})).await;
    let b_named = b_subjects.execute(json!({ "palace": a.namespace })).await;
    let b_namespace = b_subjects
        .execute(json!({ "namespace": a.namespace }))
        .await;
    let b_query_named = b_query
        .execute(json!({"subject": A_SUBJECT, "palace": a.namespace}))
        .await;
    let b_query_namespace = b_query
        .execute(json!({"subject": A_SUBJECT, "namespace": a.namespace}))
        .await;
    let b_query_own = b_query.execute(json!({ "subject": A_SUBJECT })).await;
    let a_query_own = a_query.execute(json!({ "subject": A_SUBJECT })).await;
    let a_id = drawer_of(&saved_a);
    let b_forget = on_socket(&socket, &b, "memory_forget", json!({ "drawer_id": a_id })).await;
    let a_list = on_socket(&socket, &a, "memory_list", json!({})).await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    assert!(
        saved_a.is_ok() && saved_b.is_ok(),
        "a write failed: {saved_a:?} {saved_b:?}"
    );
    assert!(
        asserted.iter().all(|t| t.is_ok()),
        "a triple was not stored: {asserted:?}"
    );
    assert!(
        !a_own.is_error() && a_own.content().contains(A_SUBJECT),
        "A cannot list its own subject: {}",
        a_own.content()
    );
    assert!(
        a_query_own.content().contains(A_TOKEN),
        "A cannot query its own subject: {}",
        a_query_own.content()
    );
    assert!(
        !b_own.is_error() && b_own.content().contains(B_SUBJECT),
        "B cannot list its own subject: {}",
        b_own.content()
    );
    assert!(
        !b_own.content().contains(A_SUBJECT),
        "B listed A's subject: {}",
        b_own.content()
    );
    for (what, result) in [
        ("kg_list_subjects naming A's palace", &b_named),
        ("kg_list_subjects naming A's namespace", &b_namespace),
        ("kg_query naming A's palace", &b_query_named),
        ("kg_query naming A's namespace", &b_query_namespace),
    ] {
        assert!(
            result.is_error(),
            "B's {what} was not refused: {}",
            result.content()
        );
        assert!(
            !result.content().contains(A_SUBJECT) && !result.content().contains(A_TOKEN),
            "B's {what} carried A's data: {}",
            result.content()
        );
    }
    assert!(
        !b_query_own.content().contains(A_TOKEN),
        "B's own-palace kg_query returned A's fact: {}",
        b_query_own.content()
    );
    assert!(!a_id.is_empty(), "A's write named no drawer: {saved_a:?}");
    assert!(
        b_forget.is_err(),
        "B forgot A's drawer {a_id}: {b_forget:?}"
    );
    assert!(lists(&a_list, &a_id), "A's drawer is gone: {a_list:?}");
    assert!(
        journal_records(dir.path(), &a.namespace, &a_id).is_empty(),
        "B's forget left a deletion record for A's drawer"
    );
}

/// Why: #13892 R1 — an assistant whose own palace was never created reads
/// nothing saved, and the #13981 own-store check that decides it asks the
/// daemon the reads dial.
/// What: a fresh sandbox daemon; the ask's wrapped `memory_list`, `kg_query`
/// and `kg_list_subjects` of a never-created own palace each answer
/// `NO_MEMORIES_YET` after the wrapper's `palace_list` on that daemon; the
/// daemon's palace list is unchanged and no palace dir appears.
/// Test: itself.
// #13892: R1 on a real daemon
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_read_of_an_own_palace_never_created_finds_nothing_and_creates_nothing_on_the_real_daemon; \
            the test starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn a_read_of_an_own_palace_never_created_finds_nothing_and_creates_nothing_on_the_real_daemon()
 {
    let (launcher, dir) = sandbox("r1n-");
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");
    let own = policy("r1-never-created").namespace;
    let timeout = std::time::Duration::from_secs(30);
    let palaces = || {
        crate::memory::checked_rpc::call_with_timeout(&socket, "palace_list", json!({}), timeout)
    };

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let before = palaces().await;
    let tools = ["memory_list", "kg_query", "kg_list_subjects"];
    let (reads, listed) = ask_reads(&socket, &own, &tools);
    let mut answers = Vec::new();
    for (tool, read) in tools.iter().zip(&reads) {
        let args = match *tool {
            "kg_query" => json!({ "subject": "owner" }),
            _ => json!({}),
        };
        answers.push((*tool, read.execute(args).await));
    }
    let after = palaces().await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    let before = before.expect("palace_list before the reads");
    assert!(
        !before.to_string().contains(&own),
        "the own palace exists before any save: {before}"
    );
    for (tool, answer) in &answers {
        assert!(
            !answer.is_error() && answer.content() == crate::ask::memory_read::NO_MEMORIES_YET,
            "{tool} of a never-created own palace did not read as nothing saved: {}",
            answer.content()
        );
    }
    assert_eq!(
        listed.load(std::sync::atomic::Ordering::SeqCst),
        tools.len(),
        "the own-store check did not ask the dialed daemon's palace_list once per read"
    );
    assert_eq!(
        after.expect("palace_list after the reads"),
        before,
        "a read created a palace"
    );
    assert!(
        !palace_dir(dir.path(), &own).exists(),
        "a read left a palace dir for {own}"
    );
}
