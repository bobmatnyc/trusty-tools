//! Unit tests for [`super`] (`poll::mod`) — split into a `tests.rs` file
//! (recognized test-file path, 1500-SLOC cap) so the production poll logic
//! in `mod.rs` stays under the 500-SLOC production cap once the #2470
//! failure-streak tests were added.
//!
//! Why: `mod.rs` shares its private items via `use super::*;`, so this file
//! is a plain extraction (behavior unchanged) — see git history for the
//! pre-split version. Split out during #2470's fix rather than at the
//! (already exercised, #2476) `rows` split point, since these tests are
//! specific to `refresh_activity`/`refresh_deliverables`/`project_ctl_poll_daemon`,
//! not the pure row projections `rows.rs` covers.
//! What: daemon-down / stale-keep branches against a guaranteed-dead client
//! (mirroring `tui::coordinator::poll::tests::poll_marks_unreachable_clears_sessions`),
//! plus the #2470 failure-classification and failure-streak state-machine
//! tests.
//! Test: this *is* the test module.

use super::*;
use crate::client::ManagedSessionSummary;
use crate::tui::project_ctl::state::ProjectRow;

fn summary(id: &str, state: &str) -> ManagedSessionSummary {
    ManagedSessionSummary {
        id: id.to_string(),
        name: format!("s-{id}"),
        state: state.to_string(),
        persisted_state: None,
        workspace_path: None,
        repo_url: None,
        branch: Some("main".to_string()),
        created_at: None,
        last_activity_at: None,
        pending_decision: None,
        proposed_default: None,
        source_id: None,
        task: Some("do the thing".to_string()),
        cwd: None,
        conversation_lost: None,
        claude_session_id: None,
        deliverable_id: None,
        pane_id: None,
        injection_status: None,
        unresumable: false,
        stale_assets: false,
        stale_assets_unchecked: false,
        sandbox_not_enforcing: None,
        attached: false,
        slot: 0,
        deleted: false,
        auto_resume_parked: None,
        kind: None,
        parent_session_id: None,
        search_index_warning: None,
    }
}

// ---- daemon-down branches (guaranteed-dead client, no live daemon needed) ---

// #4306/#4415: the dead-address fixture used to be a local bind-an-ephemeral-
// port-then-drop-it helper, whose "nothing can be listening here" premise
// expired the moment the OS re-handed that port to another binder. All three
// former copies now share ONE fixture whose guarantee does not depend on
// winning a port race — see `crate::test_support::dead_loopback_url`.
use crate::test_support::dead_loopback_url;

// #9556: serial — resolution reads TRUSTY_DATA_DIR_OVERRIDE, which serial tests set.
#[tokio::test]
#[serial_test::serial]
async fn poll_marks_unreachable_clears_state() {
    let discovered = crate::core::resolve_daemon_url(None);
    let probe = DaemonClient::new(discovered.clone());
    if probe.is_healthy().await {
        eprintln!("skipping: a reachable daemon was discovered at {discovered}");
        return;
    }

    let mut state = ProjectCtlState {
        projects: vec![ProjectRow {
            name: "widget".to_string(),
            repo_url: "https://github.com/acme/widget".to_string(),
            live_count: 1,
            total_count: 1,
            decommissioned: false,
        }],
        daemon_reachable: true, // pretend a prior poll had succeeded
        ..Default::default()
    };
    state
        .sessions_by_project
        .insert("widget".to_string(), vec![]);
    let mut client = DaemonClient::new(dead_loopback_url());

    project_ctl_poll_daemon(&mut state, &mut client).await;

    assert!(!state.daemon_reachable);
    assert!(state.projects.is_empty());
    assert!(state.sessions_by_project.is_empty());
}

/// Why (#9556): the multipane TUI (`tm tui`'s default) re-discovered after one
/// failed poll and replaced an explicit `--url` with the lock-file or default
/// daemon.
/// Test: itself.
#[test]
fn rediscover_keeps_explicit_url() {
    // Never dialled: re-discovery only compares and re-points URLs.
    let dead = "http://127.0.0.1:1".to_string();
    let mut client = DaemonClient::new(dead.clone()).with_pinned_base_url(true);
    assert!(
        !rediscover(&mut client, false),
        "a pinned URL is never re-resolved"
    );
    assert_eq!(client.base_url(), dead);
}

fn seeded_activity_state(session_id: &str) -> ProjectCtlState {
    let mut state = ProjectCtlState {
        projects: vec![ProjectRow {
            name: "widget".to_string(),
            repo_url: "https://github.com/acme/widget".to_string(),
            live_count: 1,
            total_count: 1,
            decommissioned: false,
        }],
        daemon_reachable: true,
        ..Default::default()
    };
    state.sessions_by_project.insert(
        "widget".to_string(),
        vec![session_to_row(summary(session_id, "active"))],
    );
    state.focus_session(session_id);
    state
}

/// `refresh_activity` is called directly (bypassing `project_ctl_poll_daemon`'s
/// own health probe) so this test stays deterministic regardless of whether
/// a real daemon happens to be discoverable on this machine — it only needs
/// the `/activity` HTTP call itself to fail, which a dead loopback port
/// guarantees.
#[tokio::test]
async fn refresh_activity_marks_existing_activity_stale_on_fetch_failure() {
    let mut state = seeded_activity_state("s1");
    state.activity = Some(ActivityInfo {
        session_id: "s1".to_string(),
        state: "working".to_string(),
        summary: "last known summary".to_string(),
        pending_decision: None,
        proposed_default: None,
        raw_pane_tail: vec!["$ cargo test".to_string()],
        stale: false,
    });
    let client = DaemonClient::new(dead_loopback_url());

    refresh_activity(&mut state, &client).await;

    let activity = state
        .activity
        .expect("last-known activity must be kept, not discarded");
    assert!(activity.stale, "a failed fetch must mark it stale");
    assert_eq!(
        activity.summary, "last known summary",
        "the last-known data must be kept, not cleared"
    );
}

#[tokio::test]
async fn refresh_activity_clears_when_no_session_is_selected() {
    let mut state = ProjectCtlState {
        daemon_reachable: true,
        activity: Some(ActivityInfo {
            session_id: "orphaned".to_string(),
            state: "working".to_string(),
            summary: "stale from a since-deselected session".to_string(),
            pending_decision: None,
            proposed_default: None,
            raw_pane_tail: vec![],
            stale: false,
        }),
        ..Default::default()
    };
    let client = DaemonClient::new(dead_loopback_url());

    refresh_activity(&mut state, &client).await;

    assert!(state.activity.is_none());
}

// ---- #2470: classification + the pure failure-streak state machine ----

fn activity_response(state: &str, summary: &str) -> ManagedActivityResponse {
    ManagedActivityResponse {
        raw_pane: String::new(),
        runtime_active: true,
        pane_stale: false,
        state: state.to_string(),
        summary: summary.to_string(),
        confidence: 0.9,
        cache_hit: false,
        input_tokens: 0,
        output_tokens: 0,
        latency_ms: 0,
        total_input_tokens: 0,
        total_output_tokens: 0,
        classification: None,
        pending_decision: None,
        proposed_default: None,
        input_box: None,
    }
}

/// Mirrors the plain `anyhow` message
/// [`crate::client::http_client::error::response_or_body_error`] bails
/// with on a non-success status — no `reqwest::Error` in the chain — so
/// it must classify as non-transport (404, malformed body, etc. all take
/// this shape).
#[test]
fn classify_status_error_is_non_transport() {
    let err = anyhow::anyhow!("404 Not Found: session not found");
    assert_eq!(
        classify_activity_error(&err),
        ActivityFetchFailure::NonTransport
    );
}

/// A genuine connection-refused `reqwest::Error` (same dead-loopback
/// fixture the daemon-down tests above use) must classify as transport.
#[tokio::test]
async fn classify_connect_error_is_transport() {
    let client = DaemonClient::new(dead_loopback_url());
    let err = client
        .managed_session_activity("s1")
        .await
        .expect_err("a dead loopback port must fail the request");
    assert_eq!(
        classify_activity_error(&err),
        ActivityFetchFailure::Transport
    );
}

/// (a) N consecutive non-transport ("404-class") failures for the same
/// session must eventually flip [`ProjectCtlState::activity_unavailable_for_selected`]
/// to `true`, but not before the threshold is reached.
#[test]
fn apply_activity_outcome_non_transport_failures_reach_unavailable_threshold() {
    let mut state = seeded_activity_state("s1");

    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        !state.activity_unavailable_for_selected(),
        "1 failure must not yet flip to unavailable"
    );

    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        !state.activity_unavailable_for_selected(),
        "2 failures must not yet flip to unavailable"
    );

    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        state.activity_unavailable_for_selected(),
        "3 consecutive non-transport failures must flip to unavailable"
    );
}

/// (b) a success after failures must show the fresh data AND actually
/// reset the streak (not merely mask it while `Some` data exists).
#[test]
fn apply_activity_outcome_success_after_failures_resets_streak_and_shows_data() {
    let mut state = seeded_activity_state("s1");
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );

    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Ok(activity_response("working", "back online")),
    );

    assert!(
        !state.activity_unavailable_for_selected(),
        "a success must reset the streak"
    );
    let activity = state
        .activity
        .as_ref()
        .expect("a successful fetch must populate activity");
    assert_eq!(activity.summary, "back online");
    assert!(!activity.stale);

    // Two MORE failures alone (not three) must still fall short of the
    // threshold -- proving the streak was actually zeroed, not masked.
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        !state.activity_unavailable_for_selected(),
        "the streak must have restarted from zero after the success"
    );
}

/// (c) transport-class failures (the whole daemon looks down) must never
/// advance the non-transport streak, however many occur in a row or
/// interleaved with real non-transport failures.
#[test]
fn apply_activity_outcome_transport_failure_never_advances_streak() {
    let mut state = seeded_activity_state("s1");
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );

    for _ in 0..5 {
        apply_activity_outcome(
            &mut state,
            "s1".to_string(),
            Err(ActivityFetchFailure::Transport),
        );
    }
    assert!(
        !state.activity_unavailable_for_selected(),
        "transport failures must never advance the non-transport streak"
    );

    // The ORIGINAL streak of 2 non-transport failures is still intact --
    // one more completes it to 3.
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        state.activity_unavailable_for_selected(),
        "the non-transport streak must have survived the interleaved transport failures"
    );
}

/// (d) switching the Sessions-pane selection to a different session must
/// not let that session inherit the previous session's failure count.
#[test]
fn apply_activity_outcome_session_switch_starts_a_fresh_streak() {
    let mut state = seeded_activity_state("s1");
    state
        .sessions_by_project
        .get_mut("widget")
        .unwrap()
        .push(session_to_row(summary("s2", "active")));
    state.rebuild_tree();
    assert_eq!(state.selected_session().unwrap().id, "s1");

    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    apply_activity_outcome(
        &mut state,
        "s1".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        !state.activity_unavailable_for_selected(),
        "2 failures for s1 must not yet be unavailable"
    );

    // The operator moves the Sessions-pane selection to "s2".
    state.focus_session("s2");
    assert_eq!(state.selected_session().unwrap().id, "s2");
    assert!(
        !state.activity_unavailable_for_selected(),
        "s2 has no failure history of its own yet"
    );

    // One failure for s2 must NOT inherit s1's count-of-2.
    apply_activity_outcome(
        &mut state,
        "s2".to_string(),
        Err(ActivityFetchFailure::NonTransport),
    );
    assert!(
        !state.activity_unavailable_for_selected(),
        "s2's own streak must start from zero, not resume s1's count"
    );
}

#[tokio::test]
async fn refresh_deliverables_clears_when_no_project_selected() {
    let mut state = ProjectCtlState {
        daemon_reachable: true,
        deliverables: Some(vec![]),
        ..Default::default()
    };
    let client = DaemonClient::new(dead_loopback_url());

    refresh_deliverables(&mut state, &client).await;

    assert!(state.deliverables.is_none());
}

#[tokio::test]
async fn refresh_deliverables_clears_on_daemon_down() {
    let mut state = seeded_activity_state("s1");
    state.daemon_reachable = false;
    let client = DaemonClient::new(dead_loopback_url());

    refresh_deliverables(&mut state, &client).await;

    assert!(
        state.deliverables.is_none(),
        "a project IS selected here, but daemon_reachable=false must still reset to \
         Unknown, matching state.projects/sessions_by_project's own daemon-down handling"
    );
}

/// THE review-required regression test: `daemon_reachable == true` (the
/// daemon is otherwise healthy — the earlier health probe succeeded) but
/// `list_deliverables` itself fails on this one tick. Previously this
/// cleared `state.deliverables` outright, which made
/// `deliverable_link_state` report every previously-resolved session as
/// `Dangling` — a false "the Deliverable was deleted" signal for what was
/// really just one dropped HTTP call. The fix: keep the last-known-good
/// `Some(list)` untouched, mirroring `refresh_activity`'s stale-keep
/// pattern for `ActivityInfo`.
#[tokio::test]
async fn refresh_deliverables_keeps_stale_list_on_transient_fetch_failure() {
    let mut state = seeded_activity_state("s1");
    let known_id = crate::deliverable::DeliverableId::new();
    state.deliverables = Some(vec![crate::deliverable::Deliverable {
        id: known_id,
        project_name: "widget".to_string(),
        name: "OAuth2 flow".to_string(),
        description: String::new(),
        kind: crate::deliverable::DeliverableKind::Feature,
        ticket_ref: None,
        spec_ref: None,
        status: crate::deliverable::DeliverableStatus::InProgress,
        estimated_effort: crate::deliverable::EstimationTier::M,
        created_at: chrono::Utc::now(),
        target_date: None,
    }]);
    // `seeded_activity_state` leaves `daemon_reachable = true` — the
    // failure here is scoped to `list_deliverables` alone, via a dead
    // loopback client, exactly the "endpoint fails, daemon otherwise up"
    // case the review flagged.
    let client = DaemonClient::new(dead_loopback_url());

    refresh_deliverables(&mut state, &client).await;

    let kept = state
        .deliverables
        .as_ref()
        .expect("a transient fetch failure must KEEP the last-known-good list, not clear it");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, known_id);
    assert_eq!(
        state.deliverable_link_state(&known_id.to_string()),
        crate::tui::project_ctl::state::DeliverableLinkState::Resolved,
        "a previously-resolved link must stay Resolved through one bad poll, \
         never flip to Dangling"
    );
}

/// #10476: the tui fleet poll asks the daemon to skip the stale-assets probe
/// (`?slim=true`), while the plain `fleet_managed_sessions` — `tm projects
/// show`, the executor's `managed-fleet` — still sends no flag and so still
/// probes. `unresumable` must still reach the tui row.
/// What: a fake daemon records each fleet request's raw query string and
/// answers one session flagged `unresumable`.
#[tokio::test]
async fn tui_fleet_fetch_sends_slim_and_other_callers_do_not() {
    use std::future::IntoFuture;
    use std::sync::{Arc, Mutex};

    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let fleet_seen = Arc::clone(&seen);
    let fleet_body = serde_json::json!({"projects": [{
        "project_name": "widget",
        "repo_url": "https://github.com/acme/widget",
        "sessions": [{"id": "00000000-0000-0000-0000-0000000000aa",
                      "name": "s-dead", "state": "errored", "unresumable": true}],
    }]});
    let app = axum::Router::new()
        .route(
            "/api/v1/projects",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"projects": []})) }),
        )
        .route(
            "/api/v1/sessions/managed/fleet",
            axum::routing::get(move |uri: axum::http::Uri| {
                fleet_seen
                    .lock()
                    .expect("query log")
                    .push(uri.query().unwrap_or_default().to_string());
                std::future::ready(axum::Json(fleet_body.clone()))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    let client = DaemonClient::new(format!("http://{addr}"));

    let (_rows, sessions_by_project, _full) =
        fetch_projects_and_sessions(&client, &mut CallTimings::new())
            .await
            .expect("tui fetch");
    client
        .fleet_managed_sessions()
        .await
        .expect("plain fleet fetch");

    let seen = seen.lock().expect("query log").clone();
    assert_eq!(
        seen,
        vec!["slim=true".to_string(), String::new()],
        "the tui fetch must send slim=true; the plain method must send no query"
    );
    let widget = &sessions_by_project["widget"];
    assert_eq!(widget.len(), 1);
    assert!(
        widget[0].unresumable,
        "unresumable must still reach the tui row"
    );
}

/// #10476 (D64): two registrations of one repo (differing by case and `.git`)
/// give ONE project row, named by the same winner the fleet groups under, with
/// each session counted once. The fake daemon answers what the daemon's
/// `fleet_by_project` now emits: one group for the repo.
#[tokio::test]
async fn poll_collapses_duplicate_repo_registrations_to_one_row() {
    use std::future::IntoFuture;

    let projects_body = serde_json::json!({"projects": [
        {"name": "bta-agent-ai", "repo_url": "https://github.com/travel-bta/bta-agent-ai",
         "default_branch": "main"},
        {"name": "widget", "repo_url": "https://github.com/acme/widget",
         "default_branch": "main"},
        {"name": "BTA-agent-AI", "repo_url": "https://github.com/travel-bta/BTA-agent-AI.git",
         "default_branch": "main"},
    ]});
    let fleet_body = serde_json::json!({"projects": [
        {"project_name": "BTA-agent-AI",
         "repo_url": "https://github.com/travel-bta/BTA-agent-AI.git",
         "sessions": [
            {"id": "00000000-0000-0000-0000-0000000000a1", "name": "s-a", "state": "active"},
            {"id": "00000000-0000-0000-0000-0000000000a2", "name": "s-b", "state": "stopped"},
         ]},
        {"project_name": "widget", "repo_url": "https://github.com/acme/widget", "sessions": []},
    ]});
    let app = axum::Router::new()
        .route(
            "/api/v1/projects",
            axum::routing::get(move || std::future::ready(axum::Json(projects_body.clone()))),
        )
        .route(
            "/api/v1/sessions/managed/fleet",
            axum::routing::get(move || std::future::ready(axum::Json(fleet_body.clone()))),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    let client = DaemonClient::new(format!("http://{addr}"));

    let (rows, sessions_by_project, _full) =
        fetch_projects_and_sessions(&client, &mut CallTimings::new())
            .await
            .expect("tui fetch");

    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["BTA-agent-AI", "widget"], "one row per repo");
    assert_eq!((rows[0].total_count, rows[0].live_count), (2, 1));
    assert_eq!(sessions_by_project["BTA-agent-AI"].len(), 2);
}

/// #10476: the selected session's `/activity` is due on a new selection or
/// once `ACTIVITY_REFRESH` has passed, never on a tick in between.
#[test]
fn activity_target_serves_cache_until_refresh_is_due() {
    use std::time::{Duration, Instant};
    use tick::{ACTIVITY_REFRESH, activity_target};

    let mut state = seeded_activity_state("s1");
    let t0 = Instant::now();
    assert_eq!(activity_target(&mut state, t0).as_deref(), Some("s1"));
    assert_eq!(
        activity_target(&mut state, t0 + Duration::from_secs(1)),
        None,
        "a tick inside the refresh window serves the cache"
    );
    assert_eq!(
        activity_target(&mut state, t0 + ACTIVITY_REFRESH).as_deref(),
        Some("s1"),
        "the window elapsing makes the next tick fetch"
    );

    // A different selection is due at once.
    state.activity_attempt = Some(("other".to_string(), t0 + ACTIVITY_REFRESH));
    assert_eq!(
        activity_target(&mut state, t0 + ACTIVITY_REFRESH).as_deref(),
        Some("s1")
    );

    // A down daemon asks for nothing.
    state.daemon_reachable = false;
    state.activity_attempt = None;
    assert_eq!(activity_target(&mut state, t0), None);
}
