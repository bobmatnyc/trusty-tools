//! #12453 M47: fact_key corrections, own-palace forget, and the restart proof.
//!
//! Why: an assistant must be able to correct a fact (the new value replaces
//! the old one in recall), forget only its own drawers, and keep a fact
//! across a trusty-memory restart.
//! What: the first two tests run `arguments` and `call` against a
//! `uds_mock` daemon that applies the slot and per-palace rules the real
//! daemon applies; the last two (the restart proof and the two-assistant
//! isolation proof, See #12453 R2) run against a sandbox daemon started by
//! `scripts/sandbox_memory_daemon.sh` and are ignored by default; Gate 4
//! runs both (#13186).
//! Test: this module IS the test surface.

use super::*;
use crate::uds_mock::{self, RpcError};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// `(palace, drawer id, fact_key, text)` rows of the mock daemon.
pub(crate) type Drawers = Arc<Mutex<Vec<(String, String, Option<String>, String)>>>;

fn policy(assistant: &str) -> MemoryPolicy {
    MemoryPolicy {
        assistant_id: assistant.into(),
        namespace: crate::assistants::derived_palace(assistant),
        revision: "r".into(),
        cross_palace_query: false,
        reached: None,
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

/// A mock daemon with the real slot and palace rules: a `fact_key` write
/// replaces the slot's drawer, a forget deletes only within the named palace.
pub(crate) async fn slot_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Audited).await
}

/// [`slot_daemon`], except that a forget which removes a drawer then answers
/// `-32008`, as trusty-memory does when it cannot write the removal's audit
/// record (#13235): the drawer is gone and the call is an error.
pub(crate) async fn unaudited_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Unaudited).await
}

/// [`slot_daemon`], except that every forget fails with an internal error and
/// removes nothing (#12453 R2).
pub(crate) async fn failing_forget_daemon(drawers: Drawers) -> uds_mock::MockMemoryDaemon {
    slot_mock(drawers, Forget::Fails).await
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
}

/// The slot mock; `forget` sets how it answers a forget.
async fn slot_mock(drawers: Drawers, forget: Forget) -> uds_mock::MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, params: Value| {
        let drawers = drawers.clone();
        let method = method.to_string();
        Box::pin(async move {
            let palace = params["palace"].as_str().unwrap_or_default().to_string();
            let mut rows = drawers.lock().map_err(|_| RpcError::internal("poisoned"))?;
            match method.as_str() {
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
                    let id = format!("d{}", rows.len() + 100);
                    let text = params["text"].as_str().unwrap_or_default().to_string();
                    rows.push((palace, id.clone(), key.clone(), text));
                    let tier = if key.is_some() { "C" } else { "E" };
                    Ok(json!({"status":"stored","id":id,"tier":tier}))
                }
                "memory_recall" | "memory_list" => {
                    let hits: Vec<_> = rows
                        .iter()
                        .filter(|r| r.0 == palace)
                        .map(|r| json!({"palace_id": r.0, "drawer_id": r.1, "content": r.3}))
                        .collect();
                    Ok(json!({ "results": hits }))
                }
                "memory_forget" => {
                    let id = params["drawer_id"].as_str().unwrap_or_default();
                    if forget == Forget::Fails {
                        return Err(RpcError::internal("forget: store unavailable"));
                    }
                    let before = rows.len();
                    rows.retain(|r| !(r.0 == palace && r.1 == id));
                    let status = if rows.len() < before {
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

/// Why: #13235 — trusty-memory answers `-32008` when it removed a drawer but
/// could not write its audit record. A correction whose earlier drawer came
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
async fn start_sandbox(launcher: &std::path::Path, dir: &std::path::Path) -> tokio::process::Child {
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
async fn stop_sandbox(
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
async fn on_socket(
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
