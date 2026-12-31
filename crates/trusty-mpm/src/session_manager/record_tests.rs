//! Unit tests for [`super`]'s session-record types (extracted from
//! `record.rs` to keep that production file under the 500-SLOC cap).
//!
//! Test: this file IS the test module for `session_manager::record`.

use super::*;

#[test]
fn managed_session_id_round_trip() {
    let id = ManagedSessionId::new();
    let json = serde_json::to_string(&id).expect("serialize");
    let back: ManagedSessionId = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(id, back);
    assert_eq!(id.as_uuid(), back.as_uuid());
}

#[test]
fn state_display() {
    assert_eq!(
        ManagedSessionState::Provisioning.to_string(),
        "provisioning"
    );
    assert_eq!(ManagedSessionState::Active.to_string(), "active");
    assert_eq!(ManagedSessionState::Stopped.to_string(), "stopped");
    assert_eq!(ManagedSessionState::Errored.to_string(), "errored");
    assert_eq!(
        ManagedSessionState::Decommissioned.to_string(),
        "decommissioned"
    );
    assert_eq!(ManagedSessionState::Deleted.to_string(), "deleted");
}

#[test]
fn record_serde_round_trip() {
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-quiet-falcon".into(),
        cwd: PathBuf::from("/tmp/project"),
        task: "implement feature X".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: Some(Utc::now()),
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.id, record.id);
    assert_eq!(back.tmux_name, record.tmux_name);
    assert_eq!(back.state, record.state);
}

#[test]
fn stopped_state_survives_serde() {
    // Why: reconciliation persists Stopped state; this guards the serde
    // round-trip for the new variant.
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-test".into(),
        cwd: PathBuf::from("/tmp"),
        task: "task".into(),
        state: ManagedSessionState::Stopped,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: Some(PathBuf::from("/tmp/ws")),
        repo_url: Some("https://github.com/owner/repo".into()),
        branch: Some("main".into()),
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.state, ManagedSessionState::Stopped);
    assert_eq!(back.workspace_path, record.workspace_path);
}

#[test]
fn decommissioned_state_survives_serde() {
    // Why: tombstone records for decommissioned sessions must survive restarts.
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-gone".into(),
        cwd: PathBuf::from("/tmp"),
        task: "task".into(),
        state: ManagedSessionState::Decommissioned,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None, // removed from disk
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.state, ManagedSessionState::Decommissioned);
    assert!(back.workspace_path.is_none());
}

#[test]
fn record_without_runtime_field_defaults_to_claude_code() {
    // Why: #1203 added `runtime` with `#[serde(default)]`; records persisted
    // before this field existed (no `runtime` key) must still deserialize
    // and resume on the pre-#1203 default (claude-code).
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "active",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": null,
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert_eq!(back.runtime, crate::runtime::RuntimeKind::ClaudeCode);
}

/// #13775: the stored bytes of a record for each runtime. An older `tm` loads
/// all three, and writes the first two byte for byte the same.
#[test]
fn the_stored_runtime_form_is_pinned_and_round_trips() {
    use crate::runtime::RuntimeKind;
    const RECORD: &str = concat!(
        r#"{"id":"11111111-2222-3333-4444-555555555555","tmux_name":"tm-a","cwd":"/tmp/a","#,
        r#""task":"t","state":"active","created_at":"2026-12-19T00:00:00Z","#,
        r#""last_activity_at":null,"workspace_path":null,"repo_url":null,"branch":null,"#,
        r#""pending_decision":null,"proposed_default":null,"correlation":{"worktree":null,"#,
        r#""branch":null,"pr_id":null,"issue_id":null},@RUNTIME,"ephemeral":false,"#,
        r#""workspace_owned":false,"source_id":null,"claude_session_id":null,"#,
        r#""scrollback_path":null,"last_cwd":null,"deliverable_id":null,"pane_id":null,"#,
        r#""tmux_server":null,"injection_status":"not_applicable","worktree_owner":null,"#,
        r#""terminal_at":null,"stop_cause":null,"kind":"ordinary"}"#,
    );
    for (kind, stored) in [
        (RuntimeKind::ClaudeCode, r#""runtime":"claude-code""#),
        (RuntimeKind::Tcode, r#""runtime":"tcode""#),
        (
            RuntimeKind::TcodeMicro,
            r#""runtime":"tcode","runtime_micro":true"#,
        ),
    ] {
        let json = RECORD.replace("@RUNTIME", stored);
        let record: SessionRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(record.runtime, kind);
        assert_eq!(serde_json::to_string(&record).expect("serialize"), json);
    }
}

#[test]
fn record_round_trips_tcode_runtime() {
    // Why: a tcode-backed session must persist its runtime so `resume`
    // re-spawns on tcode, not claude-code.
    let mut record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-tcode".into(),
        cwd: PathBuf::from("/tmp"),
        task: "task".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    record.runtime = crate::runtime::RuntimeKind::Tcode;
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.runtime, crate::runtime::RuntimeKind::Tcode);
}

#[test]
fn record_without_ephemeral_field_defaults_to_false() {
    // Why (#1508): the 239 legacy records — and every other pre-#1508 record —
    // have no `ephemeral` key; they MUST deserialize as non-ephemeral so the
    // automatic teardown/auto-reap paths never touch them. This pins the
    // `#[serde(default)]` → false backward-compat contract.
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "stopped",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": null,
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert!(
        !back.ephemeral,
        "a record with no `ephemeral` key must default to false (non-ephemeral)"
    );
}

#[test]
fn record_round_trips_ephemeral_true() {
    // Why (#1508): a session tagged ephemeral at creation must persist the flag
    // so the bulk-teardown + age-based reap paths can later target it.
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-ephemeral".into(),
        cwd: PathBuf::from("/tmp"),
        task: "throwaway".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: true,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert!(back.ephemeral, "ephemeral=true must round-trip");
}

#[test]
fn record_without_workspace_owned_field_defaults_to_false() {
    // Why (#1511): every pre-#1511 record has no `workspace_owned` key; they
    // MUST deserialize as unowned (false) so the decommission path never
    // auto-deletes a workspace it did not provision. "Prefer not deleting" is
    // the safe direction — a lost workspace can be cleaned up manually.
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "stopped",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": "/tmp/some-workspace",
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert!(
        !back.workspace_owned,
        "a record with no `workspace_owned` key must default to false (unowned — safe)"
    );
}

#[test]
fn record_without_scrollback_fields_defaults_to_none() {
    // Why (#1816): pre-#1816 records have no `scrollback_path` or `last_cwd`
    // keys; they MUST deserialize with both as `None` so resume continues to
    // work from workspace_path/cwd as before — zero behavior change.
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "stopped",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": "/tmp/ws",
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert!(
        back.scrollback_path.is_none(),
        "scrollback_path must default to None for legacy records"
    );
    assert!(
        back.last_cwd.is_none(),
        "last_cwd must default to None for legacy records"
    );
}

#[test]
fn record_round_trips_scrollback_fields() {
    // Why (#1816): records written after idle auto-stop must persist both
    // scrollback_path and last_cwd so resume can restore context.
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-snap".into(),
        cwd: PathBuf::from("/home/user/project"),
        task: "add feature".into(),
        state: ManagedSessionState::Stopped,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: Some(PathBuf::from("/managed/ws")),
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: true,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: Some(PathBuf::from("/managed/ws/.trusty-mpm/scrollback.txt")),
        last_cwd: Some(PathBuf::from("/managed/ws/src")),
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
        back.scrollback_path,
        Some(PathBuf::from("/managed/ws/.trusty-mpm/scrollback.txt"))
    );
    assert_eq!(back.last_cwd, Some(PathBuf::from("/managed/ws/src")));
}

#[test]
fn record_round_trips_workspace_owned_true() {
    // Why (#1511): a clone-provisioned session must persist workspace_owned=true
    // so decommission knows it is safe to remove the workspace.
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-clone".into(),
        cwd: PathBuf::from("/managed/root/owner/repo/abc"),
        task: "fix bug".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: Some(PathBuf::from("/managed/root/owner/repo/abc")),
        repo_url: Some("https://github.com/owner/repo".into()),
        branch: Some("fix/thing".into()),
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: true,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert!(back.workspace_owned, "workspace_owned=true must round-trip");
}

#[test]
fn record_without_deliverable_id_field_defaults_to_none() {
    // Why (#2379): every record persisted before this field existed has no
    // `deliverable_id` key; it MUST deserialize as `None` (unbound) — no
    // session created before the Deliverable layer existed was ever bound
    // to one. This pins the `#[serde(default)]` back-compat contract that
    // lets an old store load cleanly under the new binary, and (by the
    // same additive-field contract) lets an OLD binary reading a NEWER
    // store simply ignore the extra key it does not know about.
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "active",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": null,
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert!(
        back.deliverable_id.is_none(),
        "a record with no `deliverable_id` key must default to None (unbound)"
    );
}

#[test]
fn record_round_trips_deliverable_id() {
    // Why (#2379): a session bound via `tm sessions new --deliverable <id>`
    // must persist the link so `resume`/`ls`/`status` all see it.
    let did = crate::deliverable::DeliverableId::new();
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-bound".into(),
        cwd: PathBuf::from("/tmp"),
        task: "implement WI-13".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: Some(did),
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.deliverable_id, Some(did));
}

#[test]
fn record_without_worktree_owner_field_defaults_to_none() {
    // Why (#3649): every pre-#3649 record has no `worktree_owner` key; it MUST
    // deserialize as `None` (owner-unknown) — the safe default that never
    // auto-enables GC deletion or blocks a caller-gated decommission.
    let legacy_json = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "active",
        "created_at": Utc::now().to_rfc3339(),
        "last_activity_at": null,
        "workspace_path": null,
        "repo_url": null,
        "branch": null,
        "pending_decision": null,
        "proposed_default": null
    })
    .to_string();
    let back: SessionRecord = serde_json::from_str(&legacy_json).expect("deserialize legacy");
    assert!(
        back.worktree_owner.is_none(),
        "a record with no `worktree_owner` key must default to None (owner-unknown)"
    );
}

#[test]
fn record_round_trips_worktree_owner() {
    // Why (#3649): a session provisioned after this field existed must
    // persist its own id as `worktree_owner` so the owner gate and orphan-GC
    // can resolve ownership from the registry without a disk read.
    let owner = ManagedSessionId::new();
    let record = SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: owner,
        tmux_name: "tmpm-owned".into(),
        cwd: PathBuf::from("/tmp"),
        task: "task".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: Some(owner),
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    };
    let json = serde_json::to_string(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.worktree_owner, Some(owner));
}

#[test]
fn is_terminal_covers_tombstones() {
    // Terminal tombstones — must never be offered for resume/attach/restart.
    assert!(ManagedSessionState::Decommissioned.is_terminal());
    assert!(ManagedSessionState::Deleted.is_terminal());
    // Live / resumable states are NOT terminal.
    assert!(!ManagedSessionState::Provisioning.is_terminal());
    assert!(!ManagedSessionState::Active.is_terminal());
    assert!(!ManagedSessionState::Stopped.is_terminal());
    assert!(!ManagedSessionState::Errored.is_terminal());
}

#[test]
fn from_wire_round_trips_every_variant() {
    // `from_wire` is the inverse of Display for every variant, and rejects junk.
    for state in [
        ManagedSessionState::Provisioning,
        ManagedSessionState::Active,
        ManagedSessionState::Stopped,
        ManagedSessionState::Errored,
        ManagedSessionState::Decommissioned,
        ManagedSessionState::Deleted,
    ] {
        assert_eq!(
            ManagedSessionState::from_wire(&state.to_string()),
            Some(state.clone()),
            "from_wire must round-trip {state:?}"
        );
    }
    assert_eq!(ManagedSessionState::from_wire("bogus"), None);
    assert_eq!(ManagedSessionState::from_wire(""), None);
}

/// #6116: the predicate's whole job is telling an ADOPTED test session apart
/// from one the daemon created, so the matrix is asserted rather than assumed.
///
/// Why: keying on the reserved name alone would tombstone — and refuse to
/// resume — the sessions of a project legitimately named `xtest-…`.
/// Test: this function IS the test.
#[test]
fn leaked_test_adoption_requires_both_a_reserved_name_and_an_adopted_task() {
    let reserved = format!(
        "{}deadrt1234-01",
        trusty_common::session_naming::RESERVED_TEST_PREFIX
    );

    let mut adopted = terminal_fixture();
    adopted.tmux_name = reserved.clone();
    adopted.task = ADOPTED_TASK.into();
    assert!(adopted.is_leaked_test_adoption());

    // `mark_errored` appends to the task, which must not shed the provenance.
    let mut errored = adopted.clone();
    errored.task = format!("{ADOPTED_TASK} [error: boom]");
    assert!(errored.is_leaked_test_adoption());

    // A session the daemon CREATED for a project named `xtest-…`.
    let mut created = terminal_fixture();
    created.tmux_name = reserved;
    created.task = "implement feature X".into();
    assert!(
        !created.is_leaked_test_adoption(),
        "a created session in the namespace is real work, not a leak"
    );

    // An ordinary adoption keeps every ordinary privilege.
    let mut ordinary = terminal_fixture();
    ordinary.tmux_name = "tm-trusty-tools-01".into();
    ordinary.task = ADOPTED_TASK.into();
    assert!(!ordinary.is_leaked_test_adoption());
}

/// #6116: the supervisor's per-tick sweep asks `is_auto_resumable`, and a `yes`
/// there is what RECREATED a leaked test pane after the reaper stopped it —
/// the loop that ran three times in one day's daemon log.
///
/// What: the exact record shape the reaper leaves behind (`Stopped` +
/// `Unexpected`) for both a leaked adoption and a created session in the same
/// namespace; only the first is refused.
/// Test: this function IS the test.
#[test]
fn a_stopped_leaked_test_adoption_is_never_auto_resumable() {
    let reserved = format!(
        "{}deadrt1234-01",
        trusty_common::session_naming::RESERVED_TEST_PREFIX
    );

    let mut leaked = terminal_fixture();
    leaked.tmux_name = reserved.clone();
    leaked.task = ADOPTED_TASK.into();
    leaked.state = ManagedSessionState::Stopped;
    leaked.stop_cause = Some(StopCause::Unexpected);
    assert!(
        !leaked.is_auto_resumable(),
        "resuming this recreates the tmux session the next reconcile re-adopts"
    );

    let mut created = leaked.clone();
    created.task = "implement feature X".into();
    assert!(
        created.is_auto_resumable(),
        "an ordinary session in the namespace keeps post-reboot restore"
    );
}

/// Build a minimal Active record for the `set_lifecycle_state` cases.
fn terminal_fixture() -> SessionRecord {
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tm-terminal-fixture".into(),
        cwd: PathBuf::from("/tmp"),
        task: "t".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    }
}

/// Why: a second decommission of an already-tombstoned record must not push its
/// eviction date forward — that would let a repeatedly-touched record outlive
/// the retention window indefinitely.
/// What: stamps once, then re-enters the same terminal state at a later instant
/// and asserts the original stamp survives.
/// Test: this test.
#[test]
fn set_lifecycle_state_stamps_once() {
    let mut r = terminal_fixture();
    let first = Utc::now();
    r.set_lifecycle_state(ManagedSessionState::Decommissioned, first);
    assert_eq!(r.state, ManagedSessionState::Decommissioned);
    assert_eq!(r.terminal_at, Some(first));

    let later = first + chrono::Duration::days(3);
    r.set_lifecycle_state(ManagedSessionState::Decommissioned, later);
    assert_eq!(
        r.terminal_at,
        Some(first),
        "re-entering a terminal state must not extend retention"
    );
}

/// Why: a record moved back to a live state carries no death time — leaving a
/// stale one would make a resurrected session evictable.
/// What: stamps, revives to `Stopped`, asserts the stamp is cleared; then a
/// fresh terminal transition stamps again.
/// Test: this test.
#[test]
fn set_lifecycle_state_clears_stamp_on_revival() {
    let mut r = terminal_fixture();
    let died = Utc::now();
    r.set_lifecycle_state(ManagedSessionState::Decommissioned, died);
    r.set_lifecycle_state(
        ManagedSessionState::Stopped,
        died + chrono::Duration::hours(1),
    );
    assert_eq!(r.terminal_at, None, "a revived record has no death time");

    let again = died + chrono::Duration::days(2);
    r.set_lifecycle_state(ManagedSessionState::Deleted, again);
    assert_eq!(r.terminal_at, Some(again), "a fresh death restamps");
}

/// #10101: a record written before `tmux_socket` existed loads as the default
/// server, keeps its `tmux_server` process identity apart from it, and
/// re-saves without the key; a stored socket path round-trips.
/// Test: this function IS the test.
#[test]
fn tmux_socket_round_trips_and_old_records_load() {
    let old = r#"{
        "id": "0708af71-2b5e-5dab-8c92-739ebdb04941",
        "task": "PM",
        "tmux_name": "tm-proj",
        "cwd": "/",
        "state": "stopped",
        "created_at": "2026-09-30T00:00:00Z",
        "pane_id": "%3",
        "tmux_server": "41:1700000000"
    }"#;
    let mut record: SessionRecord = serde_json::from_str(old).expect("old record loads");
    assert_eq!(record.tmux_socket, None);
    assert_eq!(record.tmux_server.as_deref(), Some("41:1700000000"));
    let resaved = serde_json::to_string(&record).expect("serializes");
    assert!(!resaved.contains("tmux_socket"), "{resaved}");

    let socket = std::path::PathBuf::from("/private/tmp/tmux-501/tm-ws-proj-0123456789ab");
    record.tmux_socket = Some(socket.clone());
    let json = serde_json::to_string(&record).expect("serializes");
    let back: SessionRecord = serde_json::from_str(&json).expect("reloads");
    assert_eq!(back.tmux_socket, Some(socket));
    assert_eq!(back.tmux_server, record.tmux_server);
}

/// #12077 (d): a record written before `claude_sandbox` existed reads `false`
/// and re-saves without the key; an opted-in record round-trips `true`.
/// Test: this function IS the test.
#[test]
fn claude_sandbox_round_trips_and_old_records_read_false_12077() {
    let old = r#"{
        "id": "0708af71-2b5e-5dab-8c92-739ebdb04941",
        "task": "PM",
        "tmux_name": "tm-proj",
        "cwd": "/",
        "state": "stopped",
        "created_at": "2026-09-30T00:00:00Z"
    }"#;
    let mut record: SessionRecord = serde_json::from_str(old).expect("old record loads");
    assert!(!record.claude_sandbox, "an old record is off");
    let resaved = serde_json::to_string(&record).expect("serializes");
    assert!(!resaved.contains("claude_sandbox"), "{resaved}");

    record.claude_sandbox = true;
    let json = serde_json::to_string(&record).expect("serializes");
    assert!(json.contains(r#""claude_sandbox":true"#), "{json}");
    let back: SessionRecord = serde_json::from_str(&json).expect("reloads");
    assert!(back.claude_sandbox);
}

/// #13833: a record written before `Completed` existed still loads, with the
/// cause it had, and the new cause round-trips.
#[test]
fn a_record_from_before_completed_still_loads() {
    let legacy = serde_json::json!({
        "id": ManagedSessionId::new(),
        "tmux_name": "tmpm-legacy",
        "cwd": "/tmp",
        "task": "legacy task",
        "state": "stopped",
        "created_at": Utc::now().to_rfc3339(),
        "stop_cause": "unexpected"
    });
    let mut record: SessionRecord = serde_json::from_value(legacy.clone()).expect("legacy loads");
    assert_eq!(record.stop_cause, Some(StopCause::Unexpected));
    assert!(record.is_auto_resumable());

    let mut no_cause = legacy;
    no_cause
        .as_object_mut()
        .expect("object")
        .remove("stop_cause");
    let back: SessionRecord = serde_json::from_value(no_cause).expect("no cause loads");
    assert_eq!(back.stop_cause, None);

    record.stop_cause = Some(StopCause::Completed);
    let json = serde_json::to_value(&record).expect("serialize");
    let back: SessionRecord = serde_json::from_value(json).expect("completed loads");
    assert_eq!(back.stop_cause, Some(StopCause::Completed));
    assert!(!back.is_auto_resumable(), "a finished run is never resumed");
}

/// The tm-2.0 `StopCause`, copied as it was before #13833.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum OldStopCause {
    Deliberate,
    Unexpected,
    ResumeFlapping,
}

/// The tm-2.0 record shape for the fields this test reads. Like the old
/// `SessionRecord`, it ignores a field it does not know.
#[derive(serde::Serialize, serde::Deserialize)]
struct OldRecord {
    id: ManagedSessionId,
    tmux_name: String,
    state: ManagedSessionState,
    #[serde(default)]
    stop_cause: Option<OldStopCause>,
}

/// The tm-2.0 `sessions.json` shape.
#[derive(serde::Deserialize)]
struct OldStore {
    sessions: std::collections::HashMap<String, OldRecord>,
}

/// #13833: `Completed` is stored as `"stop_cause":"deliberate"` plus
/// `"stop_completed":true`, `EndedInError` with `"stop_ended_in_error":true`,
/// every other cause as before. An older `tm` loads the store and reads either
/// run as deliberately stopped, and its rewrite, which drops the key, reads
/// back as `Deliberate`.
#[test]
fn a_completed_record_round_trips_and_loads_in_an_older_tm() {
    let mut record =
        crate::session_manager::tests::make_active_test_record("tmpm-done", "task", "/tmp");
    record.state = ManagedSessionState::Stopped;
    for cause in [
        None,
        Some(StopCause::Deliberate),
        Some(StopCause::Unexpected),
        Some(StopCause::ResumeFlapping),
        Some(StopCause::Completed),
        Some(StopCause::EndedInError),
    ] {
        record.stop_cause = cause;
        let json = serde_json::to_value(&record).expect("serialize");
        let completed = cause == Some(StopCause::Completed);
        assert_eq!(json.get("stop_completed").is_some(), completed, "{json}");
        let in_error = cause == Some(StopCause::EndedInError);
        assert_eq!(
            json.get("stop_ended_in_error").is_some(),
            in_error,
            "{json}"
        );
        let back: SessionRecord = serde_json::from_value(json).expect("reloads");
        assert_eq!(back.stop_cause, cause);
    }

    for (cause, key) in [
        (StopCause::Completed, "stop_completed"),
        (StopCause::EndedInError, "stop_ended_in_error"),
    ] {
        record.stop_cause = Some(cause);
        let json = serde_json::to_value(&record).expect("serialize");
        assert_eq!(json["stop_cause"], "deliberate", "{json}");
        assert_eq!(json[key], true, "{json}");
        let mut sessions = serde_json::Map::new();
        sessions.insert(record.id.to_string(), json);
        let file = serde_json::json!({ "sessions": sessions }).to_string();
        let old: OldStore = serde_json::from_str(&file).expect("an older tm loads the store");
        let old_record = &old.sessions[&record.id.to_string()];
        assert_eq!(old_record.stop_cause, Some(OldStopCause::Deliberate));
        assert_eq!(old_record.tmux_name, "tmpm-done");
        assert_eq!(old_record.state, ManagedSessionState::Stopped);
        assert_eq!(old_record.id, record.id);

        let rewritten = serde_json::to_value(old_record).expect("an older tm rewrites it");
        let mut full = serde_json::to_value(&record).expect("serialize");
        let map = full.as_object_mut().expect("object");
        map.remove(key);
        map.insert("stop_cause".into(), rewritten["stop_cause"].clone());
        let back: SessionRecord = serde_json::from_value(full).expect("reloads");
        assert_eq!(back.stop_cause, Some(StopCause::Deliberate));
    }
}
