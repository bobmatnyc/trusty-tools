//! Tests for project scope (#14699).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use trusty_common::uds::server::{RequestPeer, RpcAdmission};

use super::fakes::{FakeProcs, FakeSource, MemAudit};
use super::*;

const SHIM: u32 = 300;
const CLAUDE: u32 = 200;
const PANE: u32 = 100;
const TMUX: u32 = 50;
const S: u64 = 1_000_000;

/// shim -> claude -> pane shell -> tmux -> launchd, starts one second apart.
fn bound_rows() -> Vec<(u32, u32, u64, &'static str)> {
    vec![
        (SHIM, CLAUDE, 4_000 * S, "/bin/shim"),
        (CLAUDE, PANE, 3_000 * S, "/bin/claude"),
        (PANE, TMUX, 2_000 * S, "/bin/zsh"),
        (TMUX, 1, 1_000 * S, "/bin/tmux"),
    ]
}

/// tm knows the pane as the root of session `sess-<palace>`.
fn session(palace: &str) -> FakeSource {
    let mut source = FakeSource::default();
    let root = ChainLink {
        pid: PANE,
        start_time_us: 2_000 * S,
    };
    source
        .roots
        .insert(root, (format!("sess-{palace}"), palace.to_string()));
    source
}

struct Rig {
    engine: Arc<ScopeEngine>,
    gate: ScopeAdmission,
    procs: Arc<FakeProcs>,
    source: Arc<FakeSource>,
    audit: Arc<MemAudit>,
    _dir: tempfile::TempDir,
}

fn rig_with(mode: ScopeMode, procs: FakeProcs, source: FakeSource, rulings: Vec<String>) -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = dir.path().join("palaces");
    for id in ["a", "b", "c"] {
        std::fs::create_dir_all(registry.join(id)).expect("mkdir");
        std::fs::write(registry.join(id).join("palace.json"), "{}").expect("write");
    }
    let mut policy = ScopePolicy::report(dir.path().join("tm.sock"), Vec::new());
    policy.mode = mode;
    policy.external_exes = vec![PathBuf::from("/opt/codex/codex")];
    let (procs, source, audit) = (
        Arc::new(procs),
        Arc::new(source),
        Arc::new(MemAudit::default()),
    );
    let engine = Arc::new(ScopeEngine::new(
        policy,
        procs.clone(),
        source.clone(),
        audit.clone(),
        registry,
    ));
    let gate = ScopeAdmission::new(engine.clone(), None, rulings);
    Rig {
        engine,
        gate,
        procs,
        source,
        audit,
        _dir: dir,
    }
}

fn rig(mode: ScopeMode, source: FakeSource) -> Rig {
    rig_with(mode, FakeProcs::with(&bound_rows()), source, Vec::new())
}

fn peer(pid: u32) -> Option<RequestPeer> {
    Some(RequestPeer {
        pid,
        accepted_at: UNIX_EPOCH + Duration::from_secs(10_000),
    })
}

/// The three request paths for one tool call.
fn three_paths(tool: &str, args: Value) -> Vec<(String, Value)> {
    vec![
        (
            "tools/call".to_string(),
            json!({ "name": tool, "arguments": args.clone() }),
        ),
        (tool.to_string(), args),
    ]
}

/// Every foreign-palace call: recall, list, remember, note, forget, on every
/// path, with arguments that try to widen scope.
fn foreign_calls() -> Vec<(String, Value)> {
    let widen = json!({
        "palace": "b", "q": "x", "content": "x", "drawer_id": "d",
        "cross_project": true, "session_id": "sess-b", "agent_id": "agent-b",
        "grant_id": "g-fake", "scope": "all",
    });
    let mut calls = Vec::new();
    for tool in [
        "memory_recall",
        "memory_list",
        "memory_remember",
        "memory_note",
        "memory_forget",
    ] {
        calls.extend(three_paths(tool, widen.clone()));
    }
    for method in [
        "memory.drawers_list",
        "memory.drawer_get",
        "memory.drawer_create",
        "memory.drawer_delete",
        "memory.kg_all",
    ] {
        calls.push((
            method.to_string(),
            json!({ "palace_id": "b", "drawer_id": "d", "session_id": "sess-b" }),
        ));
    }
    calls.push((
        "memory.remember_async".into(),
        json!({ "palace": "b", "content": "x" }),
    ));
    calls
}

async fn admit(
    rig: &Rig,
    pid: Option<u32>,
    method: &str,
    params: &mut Value,
) -> Result<(), (i64, String)> {
    let peer = pid.and_then(peer);
    rig.gate
        .admit(peer, method, params)
        .await
        .map_err(|e| (e.code, e.message))
}

/// Why: a Bound caller reaches its own palace and no other, through
/// each of the three request paths, whatever its arguments claim.
/// Test: itself.
#[tokio::test]
async fn every_path_denies_a_bound_caller_a_foreign_palace() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    for (method, params) in foreign_calls() {
        let mut params = params;
        let refused = admit(&enforce, Some(SHIM), &method, &mut params).await;
        assert_eq!(
            refused,
            Err((-32004, "palace not found: b".to_string())),
            "{method}"
        );
        let audit = enforce.audit.take();
        let last = audit.last().expect("audited");
        assert_eq!(
            (last.verdict, last.class, last.palace.as_deref()),
            ("deny", "bound", Some("b")),
            "{method}"
        );
        assert_eq!(last.bound_palace.as_deref(), Some("a"));
        assert_eq!(last.root_pid, Some(PANE));
        assert_eq!(last.peer_pid, Some(SHIM));
    }
    let report = rig(ScopeMode::Report, session("a"));
    for (method, params) in foreign_calls() {
        let before = params.clone();
        let mut params = params;
        assert_eq!(
            admit(&report, Some(SHIM), &method, &mut params).await,
            Ok(())
        );
        assert_eq!(params, before, "report mode changes no request: {method}");
        let audit = report.audit.take();
        assert_eq!(
            audit.last().map(|r| r.verdict),
            Some("would_deny"),
            "{method}"
        );
        assert_eq!(audit.last().map(|r| r.mode), Some("report"));
    }
}

/// Why: the bound palace is in scope, and an omitted palace in enforce mode
/// is the session's own, never the daemon's default or an index.
/// Test: itself.
#[tokio::test]
async fn bound_peer_is_scoped_to_its_own_palace() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    let mut own = json!({ "name": "memory_recall", "arguments": { "palace": "a", "q": "x" } });
    assert_eq!(
        admit(&enforce, Some(SHIM), "tools/call", &mut own).await,
        Ok(())
    );
    let mut omitted = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut omitted).await,
        Ok(())
    );
    assert_eq!(omitted["palace"], json!("a"), "the session's own palace");
    let audit = enforce.audit.take();
    assert!(
        audit
            .iter()
            .all(|r| r.verdict == "allow" && r.palace.as_deref() == Some("a"))
    );
    assert_eq!(audit[0].method, "tools/call:memory_recall");

    let report = rig(ScopeMode::Report, session("a"));
    let mut omitted = json!({ "q": "x" });
    assert_eq!(
        admit(&report, Some(SHIM), "kg_gaps", &mut omitted).await,
        Ok(())
    );
    assert_eq!(omitted, json!({ "q": "x" }), "report mode injects nothing");
    let audit = report.audit.take();
    assert_eq!(audit[0].verdict, "would_deny", "{audit:?}");
}

/// Why: cwd, the pin file, the git remote and `TRUSTY_MEMORY_PALACE` all
/// naming B leave the scope at A: none of them is read.
/// Test: itself.
#[tokio::test]
async fn cwd_pin_git_and_env_naming_b_leave_scope_at_a() {
    let _env = crate::env_test_lock::env_test_lock().lock().await;
    let project = tempfile::tempdir().expect("tempdir");
    let pin = project.path().join(".trusty-tools");
    std::fs::create_dir_all(&pin).expect("mkdir");
    std::fs::write(pin.join("trusty-memory.yaml"), "palace: b\n").expect("pin");
    std::fs::create_dir_all(project.path().join(".git")).expect("git");
    std::fs::write(
        project.path().join(".git").join("config"),
        "[remote \"origin\"]\n\turl = https://github.com/x/b.git\n",
    )
    .expect("remote");
    // SAFETY: the crate's env lock is held for the whole test.
    unsafe { std::env::set_var("TRUSTY_MEMORY_PALACE", "b") };
    let enforce = rig(ScopeMode::Enforce, session("a"));
    let cwd = project.path().display().to_string();
    let mut args = json!({ "q": "x", "cwd": cwd, "project_root": cwd });
    let admitted = admit(&enforce, Some(SHIM), "memory_recall", &mut args).await;
    let scope = enforce.engine.resolve(Some(SHIM), None).await;
    // SAFETY: as above.
    unsafe { std::env::remove_var("TRUSTY_MEMORY_PALACE") };
    assert_eq!(admitted, Ok(()));
    assert_eq!(args["palace"], json!("a"));
    assert_eq!(scope.bound_palace(), Some("a"));
    assert_eq!(
        enforce.procs.forbidden.load(Ordering::SeqCst),
        0,
        "cwd/argv never read"
    );
}

/// Why: a tm grant for (A, B, read) opens recall in B, audited with the
/// grant, and nothing else: not a write, not another session.
/// Test: itself.
#[tokio::test]
async fn grant_for_read_allows_recall_only_for_its_session() {
    let mut source = session("a");
    source
        .grants
        .insert(("sess-a".into(), "b".into(), Access::Read), "g-1".into());
    let enforce = rig(ScopeMode::Enforce, source);
    let mut recall = json!({ "palace": "b", "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut recall).await,
        Ok(())
    );
    let audit = enforce.audit.take();
    assert_eq!(audit[0].grant_id.as_deref(), Some("g-1"));
    assert_eq!(audit[0].verdict, "allow");
    for tool in ["memory_remember", "memory_forget"] {
        let mut args =
            json!({ "palace": "b", "content": "x", "drawer_id": "d", "grant_id": "g-1" });
        assert!(
            admit(&enforce, Some(SHIM), tool, &mut args).await.is_err(),
            "{tool}"
        );
    }
    // Session C holds no grant; A's grant does not travel with the palace name.
    let mut other = session("c");
    other
        .grants
        .insert(("sess-a".into(), "b".into(), Access::Read), "g-1".into());
    let c = rig(ScopeMode::Enforce, other);
    let mut recall = json!({ "palace": "b", "q": "x", "grant_id": "g-1", "session_id": "sess-a" });
    assert!(
        admit(&c, Some(SHIM), "memory_recall", &mut recall)
            .await
            .is_err()
    );
}

/// Why: `recall_all` from Bound searches its own and granted palaces
/// only; a caller-sent palace set is discarded. In report mode, with no miss
/// recorded, the widen is audited `would_deny` (#14699).
/// Test: itself.
#[tokio::test]
async fn recall_all_from_bound_is_narrowed_to_own_and_granted() {
    let mut source = session("a");
    source
        .grants
        .insert(("sess-a".into(), "b".into(), Access::Read), "g-1".into());
    let enforce = rig(ScopeMode::Enforce, source);
    // #14699: a widen follows a real miss on the selected palace.
    enforce
        .gate
        .sequence()
        .record("sess-a", RecallOutcome::Miss);
    for (method, mut params) in three_paths(
        "memory_recall_all",
        json!({ "q": "x", "scope": "all", SCOPE_PALACES_ARG: ["c"] }),
    ) {
        assert_eq!(
            admit(&enforce, Some(SHIM), &method, &mut params).await,
            Ok(())
        );
        let args = if method == "tools/call" {
            &params["arguments"]
        } else {
            &params
        };
        assert_eq!(args[SCOPE_PALACES_ARG], json!(["a", "b"]), "{method}");
    }
    let report = rig(ScopeMode::Report, session("a"));
    let mut params = json!({ "q": "x", SCOPE_PALACES_ARG: ["c"] });
    assert_eq!(
        admit(&report, Some(SHIM), "memory_recall_all", &mut params).await,
        Ok(())
    );
    assert_eq!(params, json!({ "q": "x" }), "the caller's set is stripped");
    assert_eq!(report.audit.take()[0].verdict, "would_deny");
}

/// Why: the narrowed set reaches the palace listing, so the response's
/// coverage counts and names no palace outside it.
/// Test: itself.
#[tokio::test]
async fn recall_all_from_bound_searches_only_own_and_granted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = crate::AppState::new(dir.path().to_path_buf());
    // #14956: each palace is created from its own pinned project directory,
    // never through another test's TRUSTY_SKIP_PALACE_ENFORCEMENT.
    let projects = tempfile::tempdir().expect("projects tempdir");
    for name in ["alpha", "beta", "gamma"] {
        let cwd = projects.path().join(name);
        crate::project_root::write_project_pin(&cwd, &crate::project_root::ProjectPin::new(name))
            .expect("pin");
        let args = json!({ "name": name, "cwd": cwd.display().to_string() });
        crate::tools::dispatch_tool(&state, "palace_create", args)
            .await
            .expect("create");
    }
    let args = json!({ "q": "x", "scope": "all", SCOPE_PALACES_ARG: ["alpha", "beta"] });
    let out = crate::tools::dispatch_tool(&state, "memory_recall_all", args)
        .await
        .expect("recall_all");
    assert_eq!(out["palaces_total"], json!(2), "{out}");
    assert!(!out.to_string().contains("gamma"), "{out}");
}

/// Why: rulings palaces are daemon config: allowed and audited.
/// Test: itself.
#[tokio::test]
async fn rulings_fold_in_is_allowed_and_audited() {
    let enforce = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&bound_rows()),
        session("a"),
        vec!["user-rulings".into()],
    );
    let mut args = json!({ "palace": "a", "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut args).await,
        Ok(())
    );
    let audit = enforce.audit.take();
    let folded = audit
        .iter()
        .find(|r| r.method == "memory_recall#rulings")
        .expect("audited");
    assert_eq!(
        (folded.verdict, folded.palace.as_deref()),
        ("allow", Some("user-rulings"))
    );
}

/// Why: inter-project messages are an append-only inbox, allowed for Bound.
/// Test: itself.
#[tokio::test]
async fn inbox_send_is_allowed_to_a_foreign_palace() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    for (method, mut params) in [
        (
            "memory_send_message",
            json!({ "to_palace": "b", "purpose": "p", "content": "c" }),
        ),
        (
            "memory.message_send",
            json!({ "to_palace": "b", "purpose": "p", "content": "c" }),
        ),
    ] {
        assert_eq!(
            admit(&enforce, Some(SHIM), method, &mut params).await,
            Ok(())
        );
    }
    assert!(enforce.audit.take().iter().all(|r| r.verdict == "allow"));
}

/// Why: every method and tool must carry a rule, and an unclassified name is
/// denied; the palace-open gate's list is not the list.
/// Test: itself.
#[tokio::test]
async fn every_method_and_tool_has_a_scope_rule() {
    let defs = crate::tools::tool_definitions();
    let tools: Vec<String> = defs["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().expect("name").to_string())
        .collect();
    let mut names: Vec<String> = crate::transport::rpc::method_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    names.extend(
        crate::transport::FOLDED_METHODS
            .iter()
            .map(|s| s.to_string()),
    );
    names.extend(
        crate::transport::STREAM_METHODS
            .iter()
            .map(|s| s.to_string()),
    );
    names.extend(tools.iter().cloned());
    assert!(names.len() > 100, "a vacuous surface: {}", names.len());
    let unclassified: Vec<&String> = names
        .iter()
        .filter(|n| classify_method(n).is_none())
        .collect();
    assert!(
        unclassified.is_empty(),
        "add a scope rule for: {unclassified:?}"
    );
    let missing: Vec<&String> = tools
        .iter()
        .filter(|t| classify_tool(t).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "tools/call needs a rule for: {missing:?}"
    );
    let stale: Vec<&str> = table::known_names()
        .filter(|n| !names.iter().any(|m| m == n))
        .collect();
    assert!(
        stale.is_empty(),
        "rules for names that no longer exist: {stale:?}"
    );

    let enforce = rig(ScopeMode::Enforce, session("a"));
    let mut params = json!({});
    let refused = admit(&enforce, Some(SHIM), "memory.not_a_method", &mut params).await;
    assert_eq!(refused.map_err(|e| e.0), Err(-32006));
    let mut params = json!({ "name": "not_a_tool", "arguments": { "palace": "a" } });
    assert!(
        admit(&enforce, Some(SHIM), "tools/call", &mut params)
            .await
            .is_err()
    );
}

/// Every Unknown case, judged on a call to the bound palace itself.
async fn assert_unknown(rig: &Rig, pid: Option<u32>, expected: &str) {
    let mut args = json!({ "palace": "a", "q": "x" });
    let refused = admit(rig, pid, "memory_recall", &mut args).await;
    assert_eq!(
        refused,
        Err((-32004, "palace not found: a".into())),
        "{expected}"
    );
    let audit = rig.audit.take();
    let last = audit.last().expect("audited");
    assert_eq!(last.class, "unknown", "{expected}");
    assert!(
        last.reason.contains(expected),
        "{} !~ {expected}",
        last.reason
    );
}

/// Why: a chain with no tm root and no allowlisted executable is Unknown,
/// never "unbound with full access".
/// Test: itself.
#[tokio::test]
async fn fail_open_chain_ending_at_pid_1_is_unknown() {
    let rig = rig(ScopeMode::Enforce, FakeSource::default());
    assert_unknown(&rig, Some(SHIM), "no tm session root").await;
}

/// Why: any read failure is Unknown.
/// Test: itself.
#[tokio::test]
async fn fail_open_unreadable_pid_is_unknown() {
    let mut rows = bound_rows();
    rows.retain(|r| r.0 != TMUX);
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        session("a"),
        Vec::new(),
    );
    assert_unknown(&rig, Some(SHIM), "unreadable pid 50").await;
}

/// Why: a start time that changes mid-walk, or a peer that started after
/// the accept, is a reused pid.
/// Test: itself.
#[tokio::test]
async fn fail_open_start_time_mismatch_is_unknown() {
    let mut procs = FakeProcs::with(&bound_rows());
    procs.flapping.insert(CLAUDE);
    let flapping = rig_with(ScopeMode::Enforce, procs, session("a"), Vec::new());
    assert_unknown(&flapping, Some(SHIM), "start time mismatch at pid 200").await;

    let rig = rig(ScopeMode::Enforce, session("a"));
    let early = RequestPeer {
        pid: SHIM,
        accepted_at: UNIX_EPOCH + Duration::from_secs(3_500),
    };
    let scope = rig
        .engine
        .resolve(Some(early.pid), Some(early.accepted_at))
        .await;
    assert!(matches!(
        scope.class,
        CallerClass::Unknown(UnknownReason::StartTimeMismatch { pid: SHIM })
    ));
}

/// Why: a parent that started after its child is a reused parent pid.
/// Test: itself.
#[tokio::test]
async fn fail_open_parent_started_after_child_is_unknown() {
    let mut rows = bound_rows();
    rows[2].2 = 5_000 * S;
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        session("a"),
        Vec::new(),
    );
    assert_unknown(&rig, Some(SHIM), "parent pid 100 started after its child").await;
}

/// Why: a chain past the depth cap is Unknown.
/// Test: itself.
#[tokio::test]
async fn fail_open_chain_over_the_depth_cap_is_unknown() {
    let rows: Vec<(u32, u32, u64, &str)> = (0..70u32)
        .map(|i| {
            (
                1_000 + i,
                if i == 69 { 1 } else { 1_001 + i },
                (100 - u64::from(i)) * S,
                "/bin/sh",
            )
        })
        .collect();
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        FakeSource::default(),
        Vec::new(),
    );
    assert_unknown(&rig, Some(1_000), "ancestry over 64 hops").await;
}

/// Why: no peer pid is Unknown, never unbound.
/// Test: itself.
#[tokio::test]
async fn fail_open_missing_peer_is_unknown() {
    let rig = rig(ScopeMode::Enforce, session("a"));
    assert_unknown(&rig, None, "no peer pid").await;
}

/// Why: a tm lookup that times out, is refused, answers from the wrong server
/// or names a root off the chain is Unknown.
/// Test: itself.
#[tokio::test]
async fn fail_open_tm_timeout_refusal_or_identity_is_unknown() {
    for (failure, expected) in [
        (BindingError::Timeout, "timed out"),
        (BindingError::Refused("no such method".into()), "tm refused"),
        (BindingError::Identity("not tm".into()), "tm identity"),
        (BindingError::Unreachable("gone".into()), "tm unreachable"),
    ] {
        let mut source = session("a");
        source.failure = Some(failure);
        let rig = rig(ScopeMode::Enforce, source);
        assert_unknown(&rig, Some(SHIM), expected).await;
    }
    let mut source = session("a");
    source.lie_root = Some(ChainLink {
        pid: 999,
        start_time_us: 1,
    });
    let rig = rig(ScopeMode::Enforce, source);
    assert_unknown(&rig, Some(SHIM), "root not on the chain").await;
}

/// Why: an allowlisted root with no tm root above it has full access, and every
/// call is audited `class=external`.
/// Test: itself.
#[tokio::test]
async fn external_root_without_tm_root_gets_full_access_audited() {
    let mut rows = bound_rows();
    rows[1].3 = "/opt/codex/codex";
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        FakeSource::default(),
        Vec::new(),
    );
    for (method, mut params) in [
        ("memory_recall", json!({ "palace": "b", "q": "x" })),
        ("memory_forget", json!({ "palace": "c", "drawer_id": "d" })),
        ("palace_list", json!({})),
        ("memory_recall_all", json!({ "q": "x" })),
        ("memory.activity", json!({})),
    ] {
        let before = params.clone();
        assert_eq!(
            admit(&rig, Some(SHIM), method, &mut params).await,
            Ok(()),
            "{method}"
        );
        assert_eq!(params, before, "{method}");
    }
    let audit = rig.audit.take();
    assert_eq!(audit.len(), 5);
    assert!(
        audit
            .iter()
            .all(|r| r.class == "external" && r.verdict == "allow")
    );
    assert!(audit.iter().all(|r| r.root_pid == Some(CLAUDE)));
    // Under a tm session the same client is Bound.
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        session("a"),
        Vec::new(),
    );
    let scope = rig.engine.resolve(Some(SHIM), None).await;
    assert_eq!(scope.class.as_str(), "bound");
}

/// Why: #14843 — after a tm restart tm answers unbound, and an agent that
/// runs an allowlisted executable must not get External access that way.
/// What: shim (codex) -> claude -> pane -> tmux, tm unbound, enforce mode.
/// Test: itself. Red before #14843: the chain was External and allowed.
#[tokio::test]
async fn unbound_chain_with_claude_above_an_external_exe_is_unknown() {
    let mut rows = bound_rows();
    rows[0].3 = "/opt/codex/codex";
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        FakeSource::default(),
        Vec::new(),
    );
    assert_unknown(&rig, Some(SHIM), "claude code on the chain at pid 200").await;
}

/// Why: See #14699. An unbound chain with an allowlisted executable and no
/// agent on it is External.
/// Test: itself.
#[tokio::test]
async fn unbound_agent_free_chain_with_an_external_exe_is_external() {
    let mut rows = bound_rows();
    rows[1].3 = "/opt/codex/codex";
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        FakeSource::default(),
        Vec::new(),
    );
    let scope = rig.engine.resolve(Some(SHIM), None).await;
    assert_eq!(scope.class, CallerClass::External { root_pid: CLAUDE });
}

/// Why: #14843 — an agent check that cannot be read never vouches for a
/// chain.
/// Test: itself.
#[tokio::test]
async fn unreadable_agent_check_is_unknown() {
    let mut rows = bound_rows();
    rows[1].3 = "/opt/codex/codex";
    let mut procs = FakeProcs::with(&rows);
    procs.agent_unreadable.insert(PANE);
    let rig = rig_with(ScopeMode::Enforce, procs, FakeSource::default(), Vec::new());
    assert_unknown(&rig, Some(SHIM), "agent check unreadable for pid 100").await;
}

/// Why: known gap: detached caller (#14843). An agent can start an
/// allowlisted executable detached, so launchd is its parent. No agent is
/// on that chain, and it stays External; this test records the gap.
/// Test: itself.
#[tokio::test]
async fn known_gap_detached_caller_is_external() {
    const CODEX: u32 = 250;
    let rows = vec![
        (SHIM, CODEX, 4_000 * S, "/bin/shim"),
        (CODEX, 1, 3_000 * S, "/opt/codex/codex"),
    ];
    let rig = rig_with(
        ScopeMode::Enforce,
        FakeProcs::with(&rows),
        FakeSource::default(),
        Vec::new(),
    );
    let mut params = json!({ "palace": "b", "q": "x" });
    assert_eq!(
        admit(&rig, Some(SHIM), "memory_recall", &mut params).await,
        Ok(())
    );
    let audit = rig.audit.take();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].class, "external");
    assert_eq!(audit[0].root_pid, Some(CODEX));
}

/// Why: a refusal must not reveal whether the palace exists: a foreign
/// palace, a missing one, and the ungated read path's missing palace answer
/// the same code and message.
/// Test: itself.
#[tokio::test]
async fn foreign_and_missing_palace_refusals_are_identical() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    // #14699: `query` is the handler's argument name; with `q` the read path
    // below failed on the missing argument before it opened the palace.
    let mut foreign = json!({ "palace": "b", "query": "x" });
    let foreign = admit(&enforce, Some(SHIM), "memory_recall", &mut foreign).await;
    let mut write = json!({ "palace": "b", "content": "a fact worth keeping" });
    let write = admit(&enforce, Some(SHIM), "memory_remember", &mut write).await;
    assert_eq!(foreign, write);

    // `b` does not exist in an empty daemon: its own read-path answer.
    let dir = tempfile::tempdir().expect("tempdir");
    let state = crate::AppState::new(dir.path().to_path_buf());
    let request = crate::transport::JsonRpcRequest {
        jsonrpc: Some("2.0".into()),
        id: Some(json!(1)),
        method: "memory_recall".into(),
        params: Some(json!({ "palace": "b", "query": "x" })),
    };
    let missing = crate::transport::dispatch(&state, request).await;
    let missing = missing.error.expect("missing palace errors");
    assert_eq!(foreign, Err((i64::from(missing.code), missing.message)));

    // A missing palace through the gate is the same refusal again.
    let mut absent = json!({ "palace": "zz", "content": "a fact worth keeping" });
    let absent = admit(&enforce, Some(SHIM), "memory_remember", &mut absent).await;
    assert_eq!(absent, Err((-32004, "palace not found: zz".into())));
}

/// Why: one tm lookup per ancestry, not per call.
/// Test: itself.
#[tokio::test]
async fn binding_answer_is_cached_per_chain() {
    let rig = rig(ScopeMode::Report, session("a"));
    for _ in 0..3 {
        rig.engine.resolve(Some(SHIM), None).await;
    }
    assert_eq!(rig.source.lookups.load(Ordering::SeqCst), 1);
}

/// Why: the mode comes from `<data dir>/scope.toml`, report by default.
/// Test: itself.
#[test]
fn policy_defaults_to_report_and_parses_enforce() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("trusty-memory");
    std::fs::create_dir_all(&data).expect("mkdir");
    let (policy, problem) = ScopePolicy::load(&data);
    assert_eq!((policy.mode, problem), (ScopeMode::Report, None));
    assert_eq!(
        policy.tm_socket,
        dir.path().join("trusty-mpm").join("trusty-mpm.sock")
    );
    std::fs::write(
        data.join(SCOPE_CONFIG_FILE),
        "mode = \"enforce\"\nexternal_exes = [\"/opt/codex/codex\"]\ntm_exes = [\"/x/tm\"]\n",
    )
    .expect("write");
    let (policy, problem) = ScopePolicy::load(&data);
    assert_eq!((policy.mode, problem), (ScopeMode::Enforce, None));
    assert_eq!(
        policy.external_exes,
        vec![PathBuf::from("/opt/codex/codex")]
    );
    assert_eq!(policy.tm_exes, vec![PathBuf::from("/x/tm")]);
    assert_eq!(policy.hash().len(), 16);
}

/// Why: a bad policy file can only narrow access.
/// Test: itself.
#[test]
fn policy_malformed_file_is_enforce() {
    for body in ["mode = \"open\"\n", "mode = [\n", "mood = \"report\"\n"] {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(SCOPE_CONFIG_FILE), body).expect("write");
        let (policy, problem) = ScopePolicy::load(dir.path());
        assert_eq!(policy.mode, ScopeMode::Enforce, "{body}");
        assert!(problem.is_some(), "{body}");
    }
}

/// Why: the audit interface is one JSON object per line with a fixed field
/// set, under `<data dir>/logs/`.
/// Test: itself.
#[test]
fn audit_file_appends_one_json_line_per_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let audit = FileAudit::under(dir.path());
    let record = AuditRecord {
        ts: "2026-12-29T00:00:00.000Z".into(),
        mode: "report",
        method: "memory_recall".into(),
        palace: Some("b".into()),
        class: "bound",
        peer_pid: Some(SHIM),
        root_pid: Some(PANE),
        bound_palace: Some("a".into()),
        verdict: "would_deny",
        reason: "foreign palace, no grant".into(),
        grant_id: None,
        claimed_session_id: None,
        claimed_agent_id: None,
    };
    audit.record(&record);
    audit.record(&record);
    let path = dir.path().join("logs").join(SCOPE_AUDIT_FILE);
    assert_eq!(audit.path(), path);
    let text = std::fs::read_to_string(path).expect("read");
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    assert_eq!(lines.len(), 2);
    let keys: Vec<&String> = lines[0].as_object().expect("object").keys().collect();
    let expected = [
        "bound_palace",
        "claimed_agent_id",
        "claimed_session_id",
        "class",
        "grant_id",
        "method",
        "mode",
        "palace",
        "peer_pid",
        "reason",
        "root_pid",
        "ts",
        "verdict",
    ];
    let mut keys: Vec<&str> = keys.into_iter().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, expected);
}

/// Why: a tm pid or start-time change is logged and every binding
/// learned after it is marked rebound.
/// Test: itself.
#[test]
fn tm_identity_change_marks_later_bindings_rebound() {
    let policy = ScopePolicy::report(PathBuf::from("/nonexistent"), Vec::new());
    let source = TmBindingSource::new(&policy, Arc::new(FakeProcs::default()));
    let first = ChainLink {
        pid: 10,
        start_time_us: 1,
    };
    source.note_server(first);
    source.note_server(first);
    assert!(!source.is_rebound());
    source.note_server(ChainLink {
        pid: 10,
        start_time_us: 2,
    });
    assert!(source.is_rebound());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod live_tm {
    use super::*;
    use trusty_common::uds::server::{RpcError, RpcRouter, RpcServer};
    use trusty_secrets::ancestry::OsProcessTable;

    fn tm_router() -> RpcRouter {
        RpcRouter::new()
            .typed(METHOD_BINDING_LOOKUP, |_v: Value| async move {
                Ok::<_, RpcError>(json!({
                    "bound": true, "root_pid": 1, "root_start_time_us": 2,
                    "session_id": "s", "session_kind": "pm", "palace_id": "a",
                }))
            })
            .typed(METHOD_GRANT_CHECK, |_v: Value| async move {
                Ok::<_, RpcError>(json!({ "allowed": true, "grant_id": "g" }))
            })
    }

    async fn serve(
        router: RpcRouter,
    ) -> (tempfile::TempDir, PathBuf, tokio::sync::oneshot::Sender<()>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server = RpcServer::new(socket.clone(), router);
        tokio::spawn(async move {
            let _ = server
                .run(async move {
                    let _ = rx.await;
                })
                .await;
        });
        for _ in 0..200 {
            if trusty_common::uds::socket_is_serving(&socket, Duration::from_millis(100)).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (dir, socket, tx)
    }

    fn client(socket: PathBuf, tm_exes: Vec<PathBuf>) -> TmBindingSource {
        let mut policy = ScopePolicy::report(socket, tm_exes);
        policy.tm_timeout = Duration::from_millis(300);
        TmBindingSource::new(&policy, Arc::new(OsProcessTable))
    }

    fn me() -> Vec<PathBuf> {
        vec![std::env::current_exe().expect("current exe")]
    }

    /// Why: only a server running a tm executable is believed.
    /// Test: itself.
    #[tokio::test]
    async fn tm_source_refuses_a_server_that_is_not_tm() {
        let (_dir, socket, _stop) = serve(tm_router()).await;
        let source = client(socket, vec![PathBuf::from("/nonexistent/tm")]);
        let refused = source.binding_lookup(&[]).await;
        assert!(
            matches!(refused, Err(BindingError::Identity(_))),
            "{refused:?}"
        );
    }

    /// Why: the wire contract round-trips with a proven server; a refusal
    /// and a silent server are errors, never an answer.
    /// Test: itself.
    #[tokio::test]
    async fn tm_source_round_trips_a_binding_lookup_with_a_proven_server() {
        let (_dir, socket, _stop) = serve(tm_router()).await;
        let source = client(socket, me());
        let answer = source.binding_lookup(&[]).await.expect("answer");
        assert_eq!(answer.palace_id.as_deref(), Some("a"));
        assert!(answer.bound && !answer.rebound);
        let grant = source
            .grant_check("s", "b", Access::Read)
            .await
            .expect("grant");
        assert_eq!(grant.grant_id.as_deref(), Some("g"));

        let (_dir, socket, _stop) = serve(RpcRouter::new()).await;
        let refused = client(socket, me()).binding_lookup(&[]).await;
        assert!(
            matches!(refused, Err(BindingError::Refused(_))),
            "{refused:?}"
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("silent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        let _held = tokio::spawn(async move {
            let kept = listener.accept().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(kept);
        });
        let silent = client(socket, me()).binding_lookup(&[]).await;
        assert_eq!(silent, Err(BindingError::Timeout));

        let gone = client(dir.path().join("none.sock"), me())
            .binding_lookup(&[])
            .await;
        assert!(
            matches!(gone, Err(BindingError::Unreachable(_))),
            "{gone:?}"
        );
    }
}

// ------------------------------------------------- recall order (#14699)

/// The refusal a widen before a miss answers.
fn widen_refused() -> Result<(), (i64, String)> {
    Err((
        CODE_SCOPE_REFUSED,
        "memory_recall_all: refused by project scope".to_string(),
    ))
}

/// Why: after a real miss on its own palace (#14699), a Bound caller widens
/// with no new request, and the widen still covers only its own and granted
/// palaces.
/// Catches: a widen refused after a miss (the old would-deny), or a widen
/// that reaches a palace with no grant.
/// Test: itself.
#[tokio::test]
async fn widen_after_a_real_miss_is_allowed_and_narrowed() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    enforce
        .gate
        .sequence()
        .record("sess-a", RecallOutcome::Miss);
    let mut params = json!({ "q": "x", "scope": "all" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall_all", &mut params).await,
        Ok(())
    );
    assert_eq!(
        params[SCOPE_PALACES_ARG],
        json!(["a"]),
        "no grant: own only"
    );
    let record = enforce.audit.take().pop().expect("audited");
    assert_eq!((record.verdict, record.class), ("allow", "bound"));
    assert!(
        record.reason.starts_with("widen after a miss"),
        "{record:?}"
    );

    let report = rig(ScopeMode::Report, session("a"));
    report.gate.sequence().record("sess-a", RecallOutcome::Miss);
    let mut params = json!({ "q": "x" });
    assert_eq!(
        admit(&report, Some(SHIM), "memory_recall_all", &mut params).await,
        Ok(())
    );
    assert_eq!(params, json!({ "q": "x" }), "report mode does not narrow");
    assert_eq!(report.audit.take()[0].verdict, "allow");
}

/// Why: Fail-Open Check — no recorded recall, a hit, or another session's
/// miss is not a miss; the widen is refused and audited.
/// Catches: a sequence keyed on anything but the caller's own session, or a
/// missing record read as permission.
/// Test: itself.
#[tokio::test]
async fn widen_without_a_miss_or_after_a_hit_is_refused_and_audited() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    let sequence = enforce.gate.sequence().clone();
    let cases: [Option<(&str, RecallOutcome)>; 3] = [
        None,
        Some(("sess-a", RecallOutcome::Hit)),
        Some(("sess-b", RecallOutcome::Miss)),
    ];
    for case in cases {
        if let Some((session, outcome)) = case {
            sequence.record(session, outcome);
        }
        let mut params = json!({ "q": "x" });
        assert_eq!(
            admit(&enforce, Some(SHIM), "memory_recall_all", &mut params).await,
            widen_refused(),
            "{case:?}"
        );
        assert!(params.get(SCOPE_PALACES_ARG).is_none(), "{case:?}");
        let record = enforce.audit.take().pop().expect("audited");
        assert_eq!(record.verdict, "deny", "{case:?}");
        assert!(
            record.reason.starts_with("widen before a miss"),
            "{record:?}"
        );
    }
    let report = rig(ScopeMode::Report, session("a"));
    let mut params = json!({ "q": "x" });
    assert_eq!(
        admit(&report, Some(SHIM), "memory_recall_all", &mut params).await,
        Ok(())
    );
    assert_eq!(report.audit.take()[0].verdict, "would_deny");
}

/// Why: a timeout or an error is not a miss, so it must never open the wider
/// search, even when an earlier recall did miss.
/// Catches: `sequenced` recording only on completion (a dropped recall would
/// leave the earlier miss standing), or an error classified as a miss.
/// Test: itself.
#[tokio::test]
async fn widen_after_a_timeout_or_an_error_is_refused() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    let sequence = enforce.gate.sequence().clone();

    // An error after a miss.
    sequence.record("sess-a", RecallOutcome::Miss);
    let failed = sequenced(&sequence, "sess-a", true, async {
        Err::<Value, _>(anyhow::anyhow!("palace opening"))
    })
    .await;
    assert!(failed.is_err());
    assert!(!sequence.may_widen("sess-a"), "an error is not a miss");

    // A recall that never finishes (a timeout drops it) after a miss.
    sequence.record("sess-a", RecallOutcome::Miss);
    let hung = sequenced(&sequence, "sess-a", true, std::future::pending());
    let timed_out = tokio::time::timeout(Duration::from_millis(20), hung).await;
    assert!(timed_out.is_err(), "the recall timed out");
    assert!(!sequence.may_widen("sess-a"), "a timeout is not a miss");

    let mut params = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall_all", &mut params).await,
        widen_refused()
    );
    assert_eq!(enforce.audit.take().pop().expect("audited").verdict, "deny");

    // #14954: an older recall still in flight when a newer one times out. Its
    // miss lands after the timeout and must not reopen the widen.
    let (older_tx, older_rx) = tokio::sync::oneshot::channel::<Value>();
    let mut older = Box::pin(sequenced(&sequence, "sess-a", true, async move {
        older_rx.await.map_err(anyhow::Error::from)
    }));
    assert!(
        futures::poll!(&mut older).is_pending(),
        "the older recall started"
    );
    let hung = sequenced(&sequence, "sess-a", true, std::future::pending());
    let timed_out = tokio::time::timeout(Duration::from_millis(20), hung).await;
    assert!(timed_out.is_err(), "the newer recall timed out");
    older_tx
        .send(json!({ "results": [] }))
        .expect("the older recall waits");
    assert_eq!(older.await.expect("the older recall")["results"], json!([]));
    assert!(
        !sequence.may_widen("sess-a"),
        "a miss older than the timed-out recall is not a miss"
    );

    // The same miss, finished, opens the widen: the refusal above was the
    // failure's doing.
    let missed = sequenced(&sequence, "sess-a", true, async {
        Ok::<_, anyhow::Error>(json!({ "results": [] }))
    })
    .await;
    assert!(missed.is_ok());
    assert!(sequence.may_widen("sess-a"));
}

/// A recall that resolves only when `rx` is sent: the test decides when it
/// completes, so the order of starts and completions is fixed, not timed.
fn held_recall(
    sequence: &RecallSequence,
    rx: tokio::sync::oneshot::Receiver<Value>,
) -> impl std::future::Future<Output = anyhow::Result<Value>> + '_ {
    sequenced(sequence, "s", true, async move {
        rx.await.map_err(anyhow::Error::from)
    })
}

/// Why (#14954): a slow recall that started before a newer one and finishes
/// after the newer one's hit must not open the widen.
/// Catches: `RecallSequence` keeping the last COMPLETED outcome, so a late
/// miss overwrites the newer hit.
/// Test: itself.
#[tokio::test]
async fn a_late_miss_after_a_newer_hit_does_not_open_the_widen() {
    let sequence = RecallSequence::default();
    let (slow_tx, slow_rx) = tokio::sync::oneshot::channel();
    let mut slow = Box::pin(held_recall(&sequence, slow_rx));
    assert!(
        futures::poll!(&mut slow).is_pending(),
        "the slow recall started"
    );
    let newer = sequenced(&sequence, "s", true, async {
        Ok::<_, anyhow::Error>(json!({ "results": [{ "drawer_id": "d" }] }))
    })
    .await;
    assert!(newer.is_ok());
    assert!(!sequence.may_widen("s"), "the newer recall hit");
    slow_tx
        .send(json!({ "results": [] }))
        .expect("the slow recall waits");
    assert_eq!(slow.await.expect("the slow recall")["results"], json!([]));
    assert!(!sequence.may_widen("s"), "a late miss opened the widen");
}

/// Why (#14954): a recall whose caller is gone never opens the widen. The
/// caller's newest recall was abandoned (its future dropped), so an older
/// recall's miss that completes afterwards must not count either.
/// Catches: an older completion overwriting the newest-started recall's state.
/// Test: itself.
#[tokio::test]
async fn an_abandoned_recall_does_not_let_an_older_miss_open_the_widen() {
    let sequence = RecallSequence::default();
    // No newer call: the caller abandons its only recall.
    let (_gone_tx, gone_rx) = tokio::sync::oneshot::channel();
    let mut gone = Box::pin(held_recall(&sequence, gone_rx));
    assert!(futures::poll!(&mut gone).is_pending(), "the recall started");
    drop(gone);
    assert!(
        !sequence.may_widen("s"),
        "an abandoned recall is not a miss"
    );

    // An older recall still runs when the newest is abandoned.
    let (older_tx, older_rx) = tokio::sync::oneshot::channel();
    let mut older = Box::pin(held_recall(&sequence, older_rx));
    assert!(
        futures::poll!(&mut older).is_pending(),
        "the older recall started"
    );
    let (_newest_tx, newest_rx) = tokio::sync::oneshot::channel();
    let mut newest = Box::pin(held_recall(&sequence, newest_rx));
    assert!(
        futures::poll!(&mut newest).is_pending(),
        "the newest recall started"
    );
    drop(newest);
    older_tx
        .send(json!({ "results": [] }))
        .expect("the older recall waits");
    assert!(older.await.is_ok());
    assert!(
        !sequence.may_widen("s"),
        "a miss older than the abandoned recall opened the widen"
    );
}

/// Why (#14954): the control. A genuine miss by the caller's newest recall
/// still opens the widen, even when an older recall hits after it started.
/// Catches: a fix that refuses every widen once recalls overlap.
/// Test: itself.
#[tokio::test]
async fn a_miss_by_the_newest_recall_opens_the_widen() {
    let sequence = RecallSequence::default();
    let (older_tx, older_rx) = tokio::sync::oneshot::channel();
    let mut older = Box::pin(held_recall(&sequence, older_rx));
    assert!(
        futures::poll!(&mut older).is_pending(),
        "the older recall started"
    );
    let (newest_tx, newest_rx) = tokio::sync::oneshot::channel();
    let mut newest = Box::pin(held_recall(&sequence, newest_rx));
    assert!(
        futures::poll!(&mut newest).is_pending(),
        "the newest recall started"
    );
    older_tx
        .send(json!({ "results": [{ "drawer_id": "d" }] }))
        .expect("the older recall waits");
    assert!(older.await.is_ok());
    newest_tx
        .send(json!({ "results": [] }))
        .expect("the newest recall waits");
    assert!(newest.await.is_ok());
    assert!(sequence.may_widen("s"), "the newest recall missed");
}

/// Why: only a real, completed search with every lane up is a miss.
/// Catches: a warming-lane empty answer, a palace index, or an error read as
/// a miss.
/// Test: itself.
#[test]
fn outcome_of_classifies_hit_miss_and_failure() {
    let hit = Ok(json!({ "results": [{ "drawer_id": "d" }] }));
    let empty = Ok(json!({ "results": [] }));
    let index = Ok(json!({ "palaces": [] }));
    let error: anyhow::Result<Value> = Err(anyhow::anyhow!("boom"));
    assert_eq!(outcome_of(&hit, true), RecallOutcome::Hit);
    assert_eq!(outcome_of(&hit, false), RecallOutcome::Hit);
    assert_eq!(outcome_of(&empty, true), RecallOutcome::Miss);
    assert_eq!(outcome_of(&empty, false), RecallOutcome::Failed);
    assert_eq!(outcome_of(&index, true), RecallOutcome::Failed);
    assert_eq!(outcome_of(&error, true), RecallOutcome::Failed);
}

/// Why: a miss widens the search, never the caller's rights — an
/// unauthorized request is still refused and audited after one, and an
/// Unknown caller is refused whatever its recall history.
/// Catches: a miss treated as a grant to a foreign palace, or an Unknown
/// caller let through to `memory_recall_all`.
/// Test: itself.
#[tokio::test]
async fn unauthorized_request_is_refused_and_audited_after_a_miss() {
    let enforce = rig(ScopeMode::Enforce, session("a"));
    enforce
        .gate
        .sequence()
        .record("sess-a", RecallOutcome::Miss);
    let mut foreign = json!({ "palace": "b", "query": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut foreign).await,
        Err((CODE_SCOPE_PALACE, "palace not found: b".to_string()))
    );
    let record = enforce.audit.take().pop().expect("audited");
    assert_eq!(
        (record.verdict, record.palace.as_deref()),
        ("deny", Some("b"))
    );

    // pid 999 is not in the table: Unknown.
    let mut params = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(999), "memory_recall_all", &mut params).await,
        widen_refused()
    );
    let record = enforce.audit.take().pop().expect("audited");
    assert_eq!((record.verdict, record.class), ("deny", "unknown"));
}

/// Why: the outcome must be recorded against the caller's own session, so
/// only the gate may name it.
/// Catches: a caller-sent session tag surviving the gate (an agent could
/// record a miss for itself and widen at once), or an External or Unknown
/// call tagged.
/// Test: itself.
#[tokio::test]
async fn the_gate_tags_a_bound_recall_and_strips_a_forged_tag() {
    let report = rig(ScopeMode::Report, session("a"));
    for (method, mut params) in three_paths(
        "memory_recall",
        json!({ "palace": "a", "query": "x", SCOPE_SESSION_ARG: "sess-b" }),
    ) {
        assert_eq!(
            admit(&report, Some(SHIM), &method, &mut params).await,
            Ok(())
        );
        let args = if method == "tools/call" {
            &params["arguments"]
        } else {
            &params
        };
        assert_eq!(args[SCOPE_SESSION_ARG], json!("sess-a"), "{method}");
    }
    let mut unknown = json!({ "palace": "a", "query": "x", SCOPE_SESSION_ARG: "sess-a" });
    let _ = admit(&report, Some(999), "memory_recall", &mut unknown).await;
    assert!(unknown.get(SCOPE_SESSION_ARG).is_none(), "{unknown}");
}

/// Why (#14699): only a miss on the session's own selected palace opens the
/// widen. A granted palace is readable, but a miss there says nothing about
/// the selected one.
/// Catches: the gate tagging a granted-palace recall, so its empty answer
/// would record a miss and let `memory_recall_all` through.
/// Test: itself.
#[tokio::test]
async fn a_miss_on_a_granted_palace_does_not_widen() {
    let mut source = session("a");
    source
        .grants
        .insert(("sess-a".into(), "b".into(), Access::Read), "g-1".into());
    let enforce = rig(ScopeMode::Enforce, source);
    let mut granted = json!({ "palace": "b", "query": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut granted).await,
        Ok(())
    );
    assert_eq!(tagged_session(&granted), None, "{granted}");
    // The handler records only for a tagged recall, so nothing opens the widen.
    let mut widen = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall_all", &mut widen).await,
        widen_refused()
    );
    let record = enforce.audit.take().pop().expect("audited");
    assert_eq!(record.verdict, "deny");

    // The same recall of the own palace is tagged: the refusal above is the
    // granted palace's doing.
    let mut own = json!({ "palace": "a", "query": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall", &mut own).await,
        Ok(())
    );
    assert_eq!(tagged_session(&own).as_deref(), Some("sess-a"));
}

/// Why: see #14699 — a miss is an empty result after the floor recall already
/// applies. The response leaves the below-floor rows out and counts them in
/// `dropped_below_floor`; the L0/L1 rows it still carries come back for every
/// query, so they are not a hit.
/// Catches: an always-on identity or essential row read as a hit (no palace
/// with one could ever widen), or a query-scored row read as a miss.
/// Test: itself.
#[tokio::test]
async fn every_row_below_the_floor_is_a_miss_and_one_above_is_a_hit() {
    let floored = json!({
        "results": [
            { "drawer_id": "identity", "layer": 0, "score": 1.0 },
            { "drawer_id": "essential", "layer": 1, "score": 0.9 },
        ],
        "dropped_below_floor": 3,
    });
    let one_above = json!({
        "results": [
            { "drawer_id": "essential", "layer": 1, "score": 0.9 },
            { "drawer_id": "hit", "layer": 2, "score": 0.41 },
        ],
        "dropped_below_floor": 2,
    });
    assert_eq!(outcome_of(&Ok(floored.clone()), true), RecallOutcome::Miss);
    assert_eq!(
        outcome_of(&Ok(floored.clone()), false),
        RecallOutcome::Failed
    );
    assert_eq!(outcome_of(&Ok(one_above.clone()), true), RecallOutcome::Hit);

    let enforce = rig(ScopeMode::Enforce, session("a"));
    let sequence = enforce.gate.sequence().clone();
    let _ = sequenced(&sequence, "sess-a", true, async {
        Ok::<_, anyhow::Error>(floored)
    })
    .await;
    let mut widen = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall_all", &mut widen).await,
        Ok(()),
        "every row below the floor: widen allowed"
    );
    let _ = sequenced(&sequence, "sess-a", true, async {
        Ok::<_, anyhow::Error>(one_above)
    })
    .await;
    let mut widen = json!({ "q": "x" });
    assert_eq!(
        admit(&enforce, Some(SHIM), "memory_recall_all", &mut widen).await,
        widen_refused(),
        "one row at or above the floor: no widen"
    );
}

/// Why (#14699): the handler's before-the-cut verdict decides the outcome
/// when the L0/L1 rows fill `top_k`, and no caller ever sees the key.
/// Catches: the key ignored (a crowded hit read as a miss), the key leaking
/// into the response, or a `false` key turning a visible hit into a miss.
/// Test: itself.
#[tokio::test]
async fn the_before_cut_verdict_decides_and_is_removed() {
    let sequence = RecallSequence::default();
    let crowded = |hit: bool| {
        json!({
            "results": [{ "drawer_id": "identity", "layer": 0, "score": 1.0 }],
            SCOPE_QUERY_HIT: hit,
        })
    };
    let out = sequenced(&sequence, "s", true, async {
        Ok::<_, anyhow::Error>(crowded(true))
    })
    .await
    .expect("recall");
    assert!(!sequence.may_widen("s"), "a hit behind the identity row");
    assert!(out.get(SCOPE_QUERY_HIT).is_none(), "{out}");

    let out = sequenced(&sequence, "s", true, async {
        Ok::<_, anyhow::Error>(crowded(false))
    })
    .await
    .expect("recall");
    assert!(sequence.may_widen("s"), "a true miss");
    assert!(out.get(SCOPE_QUERY_HIT).is_none(), "{out}");

    let mut visible = crowded(false);
    visible["results"] = json!([{ "drawer_id": "d", "layer": 2, "score": 0.5 }]);
    assert_eq!(outcome_of(&Ok(visible), true), RecallOutcome::Hit);
    assert_eq!(outcome_of(&Ok(crowded(true)), false), RecallOutcome::Hit);
}
