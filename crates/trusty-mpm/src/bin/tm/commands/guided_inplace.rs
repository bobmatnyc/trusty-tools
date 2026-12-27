//! Bare-`tm` in-pane relaunch of the CURRENT managed session (#2023 component C).
//!
//! Why: components A and B (already landed) leave a managed pane alive as a
//! bare shell when its `claude` process exits, with `TM_MANAGED_SESSION_ID`
//! exported into that shell's live environment. If the operator then types
//! bare `tm` from inside THAT pane, the ordinary guided flow would be wrong on
//! two counts: (1) it would show a picker/attach flow for a session the
//! operator is already sitting inside, and (2) if it happened to select
//! "restart", the daemon's `/resume` route unconditionally kills any surviving
//! tmux session and creates a fresh one — which would tear down the very pane
//! the operator is running `tm` from. This module detects that specific
//! situation and relaunches `claude` directly back into the CURRENT process's
//! pane via `exec`, bypassing the daemon kill+recreate path entirely.
//!
//! What: [`try_inplace_relaunch`] is the top-level entry point `guided::
//! run_guided_default` calls FIRST, before any project detection or picker
//! logic. [`plan_inplace`] is the pure decision (env var present, the record's
//! pane confirmed as this pane, AND its state is `"stopped"` or, since #9034,
//! `"active"` → [`super::guided_resume::ResumeAction::InPlace`]; otherwise
//! `None`, meaning "fall through to the normal guided flow"). The record is
//! fetched via
//! [`fetch_managed_session_until_stopped`] (#2148), which retries
//! [`fetch_managed_session`] over a short bounded budget so a record that is
//! still transitioning `Active` -> `Stopped` (the `SessionEnd` stop racing this
//! exact invocation) is not mistaken for "not stopped" on a single unlucky
//! read. [`reactivate_managed_session`] and the process-replacing exec
//! ([`exec_claude_in_place`]) are the rest of the I/O driver, sequenced by
//! [`run_inplace_relaunch`] as: resolve the `claude` binary + build the resume
//! command (pure, local — can fail on a missing binary before anything is
//! mutated) → reactivate on the daemon (network — a 404/409/unreachable
//! daemon ABORTS the whole in-place path and falls through to the picker,
//! never exec'ing against an unconfirmed record) → exec.
//!
//! Why the ordering matters (safety boundary, code-critic WARN on #2027): a
//! stale/leaked `TM_MANAGED_SESSION_ID` (e.g. inherited into an unrelated
//! subshell) must never cause this process to chdir+exec `claude` into the
//! wrong workspace. Two gates enforce that: (1) [`plan_inplace`] only selects
//! `InPlace` for a `"stopped"` or `"active"` record whose `pane_id` is THIS
//! pane — another pane's record, an Errored/Decommissioned record, or an
//! unresolved id all fall through to the ordinary picker; (2) the daemon's own
//! `mark_reactivated` Stopped-only guard (reached for an Active record through
//! its pane-claim reconcile, #2794)
//! is honored by actually checking the reactivate response — a 404/409/network
//! failure aborts rather than proceeding to exec regardless.
//!
//! Test: `plan_inplace_*` cover the pure decision; `reactivate_managed_session`'s
//! success/409/404 outcomes are exercised against a local one-shot `TcpListener`
//! mock (#2027, mirroring `core::sm::providers`' mock convention — no external
//! mock-server crate); the full exec path is not unit-tested — it requires a
//! live daemon and a real `claude` binary, mirroring the rest of the
//! guided-resume I/O surface.
//!
//! #2157 item 2/6: [`try_inplace_relaunch`] no longer trusts the process
//! environment alone for `TM_MANAGED_SESSION_ID` — a sibling pane/window in the
//! same tmux session (or a pane spawned before the durable `tmux
//! set-environment` publish existed) never had the export line run in its
//! shell. [`read_tmux_env_managed_session_id`] falls back to `tmux
//! show-environment` when the process env is empty; its parsing half,
//! [`parse_show_environment_value`], is pure and exhaustively unit-tested. Every
//! rejected gate now also emits a `tracing::debug!` so a stuck-in-the-picker
//! report is diagnosable from `RUST_LOG=debug` output without code archaeology.
//!
//! #2453: [`run_inplace_relaunch`] and [`InPlaceOutcome`] are `pub(crate)` so
//! `super::guided::run_guided_default`'s nested-session guard can drive this
//! SAME primitive for a second, distinct entry point, independent of
//! [`try_inplace_relaunch`]'s env-var + Stopped-state gate. This closes the
//! bare-`tm` self-switch (no-op) bug: previously that call site trusted a
//! possibly-stale `record.state == "active"` and unconditionally attached/
//! switch-cliented, which is a guaranteed no-op when the operator is already
//! sitting in that exact pane. See `run_inplace_relaunch`'s doc for the safety
//! argument (the daemon's reactivate round-trip remains the sole authority).
//! CORRECTION (#2456 review finding 1, ROUND 2): the nested-session guard's
//! OWN match is by tmux SESSION name alone — every window/pane in a tmux
//! session shares the same session name, so that match is NOT pane-level
//! identity. A first attempt at closing this gap re-derived the process-scoped
//! `TM_MANAGED_SESSION_ID` env var this module's own primary gate
//! ([`read_env_managed_session_id`]) uses — that was EMPIRICALLY DISPROVEN:
//! the healing step in `SessionManager::mark_runtime_exited_stopped` calls
//! `tmux set-environment -t <session>` (SESSION-scoped), and tmux applies a
//! session's stored environment to the process env of every NEW pane/window
//! created in that session AFTERWARD — a genuinely different sibling window
//! inherits the SAME env value, defeating an env-var-only gate. `guided.rs`
//! now compares tmux's own stable `pane_id` (`super::tmux_attach::
//! current_tmux_pane_id`) against the matched record's `pane_id`
//! (`SessionRecord::pane_id`, captured at spawn/reconcile time) — a signal
//! that is NEVER inherited across panes — before calling
//! [`run_inplace_relaunch`] at all. A session-name-only match, a missing
//! `pane_id` (legacy record), or a pane_id mismatch all fall back to the
//! pre-existing refuse+switch-client behavior instead.

use anyhow::Context as _;
use trusty_mpm::core::workspace_liveness::workspace_liveness;

use super::guided_resume::ResumeAction;

/// Per-request timeout for the in-pane reachability probe (GET existence
/// check; the POST reactivate uses [`REACTIVATE_TIMEOUT`], #12012), matching
/// the 2s daemon-reachability convention used elsewhere in this binary
/// (`pm_guard.rs`, `misc.rs`'s hook relay).
///
/// Why: this path runs on EVERY bare `tm` invocation inside a managed pane —
/// a hung daemon must not add a long stall before falling through to the
/// ordinary guided default.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Timeout for the POST reactivate (#12012): the route may wait on
/// trusty-search to reload a parked index, up to the daemon's
/// `REACTIVATE_STEPS_BUDGET`. Giving up sooner would read a refusal while the
/// daemon still finishes, so this waits for the route's own answer.
const REACTIVATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(
    trusty_mpm::daemon::managed_routes::reactivate::REACTIVATE_STEPS_BUDGET.as_secs() + 15,
);

/// Environment variable exported into a managed pane's shell (#2023 B) that
/// identifies which managed session bare `tm`, run after `claude` exits,
/// belongs to.
const MANAGED_SESSION_ID_ENV: &str = "TM_MANAGED_SESSION_ID";

/// Total time budget for polling the managed-session fetch while the record is
/// transitioning `Active` -> `Stopped` (#2148 race hardening).
///
/// Why: `SessionEnd` marks the record `Stopped` asynchronously (via
/// `mark_runtime_exited_stopped`) at roughly the same moment bare `tm` runs in
/// the just-vacated pane. A single unlucky fetch can observe the record still
/// `"active"`, causing [`plan_inplace`] to reject the in-place path and fall
/// through to the destructive guided-picker `/resume` — exactly the pane loss
/// #2148 is about. A short, bounded poll absorbs that race without adding a
/// human-perceptible delay to every bare-`tm` invocation.
const FETCH_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_millis(400);

/// Delay between polls within [`FETCH_RETRY_BUDGET`].
///
/// Why: a handful of short polls (400ms / 80ms ≈ up to 5 attempts) is enough
/// to ride out the `SessionEnd` race without noticeably slowing the common
/// case, where the very first fetch already sees `"stopped"`.
const FETCH_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(80);

/// Read [`MANAGED_SESSION_ID_ENV`] from the environment, treating a blank
/// value the same as absent.
///
/// Why: an exported-but-empty env var (never expected in practice, but cheap
/// to guard) must not be mistaken for a real session id.
/// What: `std::env::var` filtered to non-blank (after trim).
/// Test: exercised indirectly via [`plan_inplace`]'s tests (which take the
/// already-read `Option<&str>` directly, keeping the env read itself outside
/// the pure/testable seam).
fn read_env_managed_session_id() -> Option<String> {
    std::env::var(MANAGED_SESSION_ID_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// Fallback read of [`MANAGED_SESSION_ID_ENV`] from the current tmux SESSION's
/// environment via `tmux show-environment` (#2157 item 2).
///
/// Why: [`read_env_managed_session_id`] only sees the id when the CURRENT
/// process's own environment carries it — true for the exact shell that ran
/// the `export TM_MANAGED_SESSION_ID=…;` prefix, but NOT for a sibling
/// pane/window in the same tmux session, nor for a pane spawned by a
/// pre-#2157 build that never got the durable `tmux set-environment` publish
/// either. Since `tm` running bare here is, by definition, inside a tmux
/// client (`$TMUX` is set) whenever this path is reachable at all, querying
/// the SESSION's own environment table is a reliable second source — durably
/// published at spawn/resume time by `runtime::claude_code::
/// ClaudeCodeAdapter::publish_session_env` and healed for stale panes by
/// `SessionManager::mark_runtime_exited_stopped` (item 3).
/// What: when `$TMUX` is unset (not inside tmux), returns `None` immediately
/// — there is no session to query. Otherwise shells out to
/// `tmux show-environment TM_MANAGED_SESSION_ID` (via
/// `core::tmux::show_environment_argv`/`run_tmux_argv_with_bin` — #2414) and
/// parses the id via [`parse_show_environment_value`]. Any I/O failure,
/// non-zero exit, or the variable being unset in the session (`tmux` prints
/// `-NAME` for an unset variable) folds into `None` — the caller then falls
/// through exactly as if no env var was found anywhere.
/// Test: the I/O shell-out is not unit-tested (requires a live tmux server);
/// [`parse_show_environment_value`] covers the pure parsing logic exhaustively.
fn read_tmux_env_managed_session_id() -> Option<String> {
    let inside_tmux = std::env::var("TMUX")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !inside_tmux {
        return None;
    }
    // #2414: routes through the shared tmux binary-resolution + TCC-disclaim
    // spawn primitive instead of a bare, unresolved `Command::new("tmux")`.
    let tmux_bin = trusty_mpm::core::tmux::resolve_tmux_binary_or_bare();
    let argv = trusty_mpm::core::tmux::show_environment_argv(None, MANAGED_SESSION_ID_ENV);
    let output = trusty_mpm::core::tmux::run_tmux_argv_with_bin(&tmux_bin, &argv).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_show_environment_value(&String::from_utf8_lossy(&output.stdout))
}

/// Resolve [`MANAGED_SESSION_ID_ENV`] from EITHER the process environment or
/// the tmux SESSION environment — the exact two-source lookup
/// [`try_inplace_relaunch`] itself performs (issue #4061).
///
/// Why (#4061): the guided-default's non-git fallback (`guided::
/// fallback_protected`'s `CwdProject::NotGit` arm) previously printed the
/// "not in a git project" hint unconditionally whenever `derive_project`
/// found no usable git root — including for a managed pane whose bare `tm`
/// happened to run from a non-git cwd while the daemon's Active -> Stopped
/// settle race (the same one [`fetch_managed_session_until_stopped`] guards
/// against) had not yet resolved by the time [`try_inplace_relaunch`]'s own
/// bounded retry gave up. That produced the reported two-invocation UX: a
/// scary "not in a git project" error on the first bare `tm`, then success on
/// an immediate retry once the daemon's record had settled. Exposing the
/// SAME env-var resolution `try_inplace_relaunch` uses lets that fallback ask
/// "does ANY signal say this pane belongs (or very recently belonged) to a
/// managed session?" before ever blaming "not a git project" — without
/// duplicating the process-env-then-tmux-env chain a second time.
/// What: [`read_env_managed_session_id`] first (the exact shell that ran the
/// `export` prefix), falling back to [`read_tmux_env_managed_session_id`] (a
/// sibling pane/window in the same tmux session, or a pane spawned before the
/// durable `tmux set-environment` publish existed). `None` when neither
/// source has it — meaning there is no evidence at all that this pane is a
/// managed one, so the ordinary "not in a git project" hint is exactly right.
/// Test: `resolve_env_managed_session_id_prefers_process_env`,
/// `resolve_env_managed_session_id_none_when_unset` in `guided_inplace/tests.rs`.
pub(crate) fn resolve_env_managed_session_id() -> Option<String> {
    read_env_managed_session_id().or_else(read_tmux_env_managed_session_id)
}

/// Parse the id out of `tmux show-environment <name>`'s stdout.
///
/// Why: separating the parse from the process spawn makes the format-handling
/// logic exhaustively unit-testable without a live tmux server.
/// What: `tmux show-environment NAME` prints `NAME=value` when the variable is
/// set in the session, or `-NAME` when it is explicitly unset. Returns
/// `Some(value)` (trimmed, non-empty) only for the `NAME=value` form;
/// everything else (unset `-NAME` form, empty output, an empty value, or
/// unrecognised text) is `None`.
/// Test: `parse_show_environment_value_extracts_id`,
/// `parse_show_environment_value_none_when_unset`,
/// `parse_show_environment_value_none_when_empty`.
fn parse_show_environment_value(stdout: &str) -> Option<String> {
    let line = stdout.lines().next()?;
    let value = line.strip_prefix(&format!("{MANAGED_SESSION_ID_ENV}="))?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Decide whether bare `tm`'s in-pane environment signals an in-place
/// relaunch (#2023 component C).
///
/// Why: the actual daemon lookup ("does this id resolve to a known managed
/// session, and is it this pane's?") is I/O; separating the DECISION from the
/// lookup makes the decision itself exhaustively unit-testable. Folding the
/// state and pane checks in HERE (rather than trusting the daemon's
/// `mark_reactivated` guard alone) closes the hijack window a code-critic WARN
/// flagged on #2027: a record from a leaked/stale env var pointing at some
/// OTHER session must fall through to the ordinary picker, not attempt an
/// in-place `exec`. #9034: an `Active` record whose recorded pane IS this pane
/// is the operator's own session with a lagging state — the case the
/// nested-session guard in `guided.rs` already relaunches — so the pane gate,
/// not the `Stopped` state, is what tells it apart from another pane's session.
/// What: `Some(ResumeAction::InPlace)` when `env_session_id` is `Some`,
/// `pane_confirmed` is `true` (`guided::pane_identity_confirmed` matched this
/// pane to the record), AND `record_state` is `"stopped"` or `"active"`. `None`
/// otherwise — no env var, an id unknown to the daemon (`record_state` is
/// `None`), a record on another pane, or any other state — every one of which
/// falls through to the ordinary guided picker rather than error.
/// Test: `plan_inplace_selected_when_env_set_and_stopped`,
/// `plan_inplace_selects_active_when_pane_confirmed`,
/// `plan_inplace_none_when_env_absent`,
/// `plan_inplace_none_when_env_set_but_unresolved`,
/// `plan_inplace_none_when_resolved_but_not_stopped`.
pub(crate) fn plan_inplace(
    env_session_id: Option<&str>,
    record_state: Option<&str>,
    pane_confirmed: bool,
) -> Option<ResumeAction> {
    // #9034: "active" is eligible only behind the pane gate, like "stopped".
    let state_eligible = matches!(record_state, Some("stopped" | "active"));
    (env_session_id.is_some() && pane_confirmed && state_eligible).then_some(ResumeAction::InPlace)
}

/// What [`try_inplace_target`] hands [`try_inplace_relaunch`] once the
/// in-place path is selected (#9034).
pub(crate) struct InPlaceTarget {
    /// The fetched record, confirmed to belong to this pane.
    pub(crate) record: trusty_mpm::client::ManagedSessionSummary,
    /// This process's tmux pane id, forwarded to the daemon's reactivate.
    pub(crate) current_pane_id: Option<String>,
    /// `true` for an `Active` record: the daemon's `mark_reactivated` refuses a
    /// non-`Stopped` record unless the caller asserts its own pane (#2794).
    pub(crate) pane_confirmed_dead: bool,
}

/// Resolve `env_id` to a record this pane may relaunch in place (#9034).
///
/// Why: the decision half of [`try_inplace_relaunch`], split from the exec so a
/// test can drive it against a mock daemon with an injected pane id — the
/// binary's tests must not mutate the environment (#5544).
/// What: fetches the record via [`fetch_managed_session_until_stopped`], reads
/// this pane's id from `current_pane_id` only once a record resolved, and asks
/// [`plan_inplace`]. `Some` carries the record, the pane id, and whether the
/// record is `Active`; `None` means fall through to the guided default.
/// Test: `try_inplace_active_record_other_pane_falls_through`.
pub(crate) async fn try_inplace_target(
    client: &reqwest::Client,
    url: &str,
    env_id: &str,
    current_pane_id: impl FnOnce() -> Option<String>,
) -> Option<InPlaceTarget> {
    // #2148: bounded retry absorbs the Active->Stopped transition race instead
    // of giving up on a single unlucky fetch — see `fetch_managed_session_until_stopped`.
    let record = fetch_managed_session_until_stopped(client, url, env_id, FETCH_RETRY_BUDGET).await;
    let Some(record) = record else {
        tracing::debug!(
            id = %env_id,
            "tm: in-place relaunch gate: session id did not resolve to a known managed \
             session — falling through to guided default"
        );
        return None;
    };
    // #2453 review finding 1 (round 2): `env_id` alone only proves SOME shell
    // in this tmux session carries `TM_MANAGED_SESSION_ID` — a sibling pane can
    // inherit it via tmux's session-scoped healing `set-environment` (see
    // `guided::pane_identity_confirmed`). Only the stable tmux `pane_id` proves
    // THIS pane is the one bound to `record`. #9101: the server half of the
    // proof is the daemon's reactivate.
    let current_pane_id = current_pane_id();
    let pane_confirmed = super::guided::pane_identity_confirmed(
        current_pane_id.as_deref(),
        record.pane_id.as_deref(),
    );
    if plan_inplace(Some(env_id), Some(record.state.as_str()), pane_confirmed).is_none() {
        tracing::debug!(
            id = %env_id,
            state = %record.state,
            pane_confirmed,
            "tm: in-place relaunch gate: record is not a Stopped or Active session bound \
             to this pane — falling through to guided default"
        );
        return None;
    }
    // #9034: an Active record reaches `mark_reactivated` only through the
    // daemon's stale-Active reconcile, which needs the caller's pane claim.
    let pane_confirmed_dead = record.state == "active";
    Some(InPlaceTarget {
        record,
        current_pane_id,
        pane_confirmed_dead,
    })
}

/// GET `/api/v1/sessions/managed/{id}` — resolve the env-supplied id to a record.
///
/// Why: the in-place path must confirm the daemon still knows this session
/// (the env var can go stale — e.g. the record was decommissioned after the
/// pane was left alive) before reactivating/relaunching it.
/// What: `Some(summary)` on HTTP 2xx, `None` on any failure (network error,
/// 404, non-2xx, or an undeserializable body) — every failure mode folds into
/// the same "fall through to the picker" outcome via [`plan_inplace`].
/// Test: I/O path; not unit-tested (requires a live daemon).
async fn fetch_managed_session(
    client: &reqwest::Client,
    url: &str,
    id: &str,
) -> Option<trusty_mpm::client::ManagedSessionSummary> {
    let resp = trusty_mpm::client::DaemonClient::with_client(client.clone(), url)
        .get(format!("/api/v1/sessions/managed/{id}"))
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json().await.ok()
}

/// Poll [`fetch_managed_session`] until the record reads `"stopped"` or
/// `budget` is exhausted (#2148 race hardening).
///
/// Why: [`plan_inplace`] requires the FIRST fetch to already show `"stopped"`;
/// a record that is transitioning `Active` -> `Stopped` (the `SessionEnd` stop
/// racing this exact bare-`tm` invocation) would otherwise be seen as
/// unresolved/non-stopped and fall through to the destructive guided-picker
/// `/resume` path — the very pane loss #2148 fixes. Retrying a few times over
/// a small, bounded budget lets the transition land before giving up.
/// What: fetches once immediately; returns as soon as `state == "stopped"`.
/// Otherwise sleeps [`FETCH_RETRY_INTERVAL`] and retries, stopping the moment
/// the elapsed time reaches `budget` — returning whatever the LAST attempt
/// produced (`Some` non-stopped record, or `None` if the fetch itself kept
/// failing). Never blocks longer than the budget, so a genuinely
/// unresolved/unknown id still falls through promptly.
///
/// `budget` is a parameter rather than a read of [`FETCH_RETRY_BUDGET`]
/// (#5840): the production 400ms is short enough that one slow first fetch on
/// a loaded CI runner can exhaust it, in which case this returns after a
/// single attempt — correct behaviour, but it made
/// `fetch_until_stopped_gives_up_after_budget_when_never_stopped`'s "it
/// retried" assertion a coin flip. The tests pass a budget no single loopback
/// round trip can consume, so the retry they assert is the code's, not the
/// scheduler's. The one production call site passes [`FETCH_RETRY_BUDGET`].
/// Test: `fetch_until_stopped_returns_immediately_when_already_stopped`,
/// `fetch_until_stopped_retries_past_transitioning_state`,
/// `fetch_until_stopped_gives_up_after_budget_when_never_stopped` (all use a
/// local one-shot/counting mock, mirroring `spawn_mock`'s convention).
async fn fetch_managed_session_until_stopped(
    client: &reqwest::Client,
    url: &str,
    id: &str,
    budget: std::time::Duration,
) -> Option<trusty_mpm::client::ManagedSessionSummary> {
    let start = std::time::Instant::now();
    loop {
        let record = fetch_managed_session(client, url, id).await;
        if record.as_ref().map(|r| r.state.as_str()) == Some("stopped") {
            return record;
        }
        if start.elapsed() >= budget {
            return record;
        }
        tokio::time::sleep(FETCH_RETRY_INTERVAL).await;
    }
}

/// The one line printed before the reactivate request (#12019).
///
/// Why: the route may wait up to `REACTIVATE_STEPS_BUDGET` for the project's
/// search index to reload, and a silent wait reads as a hang.
/// Test: `reactivate_wait_notice_is_one_line_naming_the_session_12019`.
fn reactivate_wait_notice(id: &str) -> String {
    format!(
        "tm: reactivating session {id}; waiting for the daemon to restore the project \
         index (up to {}s)...",
        REACTIVATE_TIMEOUT.as_secs()
    )
}

/// POST `/api/v1/sessions/managed/{id}/reactivate` — flip Stopped -> Active
/// in place, with no tmux mutation (#2023 C step 3).
///
/// Why: the daemon's `mark_reactivated` is the second half of the
/// Stopped-only safety guard — [`plan_inplace`] already checked the record
/// was `Stopped` at fetch time, but that is a TOCTOU-prone read; the daemon
/// re-validates atomically against its own current state and can legitimately
/// refuse (404 the id vanished, 409 it is no longer `Stopped`, or the daemon
/// may simply be unreachable). This result MUST be honored, not logged and
/// ignored (code-critic WARN on #2027): exec'ing into `claude` after a
/// refused/failed reactivate would let a hijacked/stale env var drive a
/// relaunch the daemon never actually confirmed.
/// What: returns `true` only on an HTTP 2xx response — the daemon record IS
/// now `Active`. Returns `false` on any other outcome (4xx/5xx or a network
/// error), each logged with the concrete reason; the caller ABORTS the
/// in-place path on `false` and falls through to the ordinary guided picker.
/// When `caller_pane_id` is `Some`, it is forwarded as a `?caller_pane_id=`
/// query param (#2789) so the daemon's stale-`Active` reconcile can treat THIS
/// pane — whose foreground command is the requesting `tm` itself — as idle
/// instead of counting it as a live runtime and returning 409. When
/// `pane_confirmed_dead` is set (#2794), a `?pane_confirmed_dead=true` param is
/// also forwarded: it tells the daemon the caller is asserting — matched via
/// stable tmux `pane_id`, `guided::pane_identity_confirmed`, not independently
/// re-verified by the daemon — that it is this record's OWN pane and the agent
/// has exited, so the reconcile trusts that claim over its tmux-pane liveness
/// probe for the caller's own pane (bounded by an independent sibling-pane
/// check, #2157) — closing the residual zombie-`Active` 409 dead-end where the
/// probe still counted the requesting `tm` (or a not-yet-reaped child) as live.
/// Test: I/O path; not unit-tested (requires a live daemon).
async fn reactivate_managed_session(
    client: &reqwest::Client,
    url: &str,
    id: &str,
    caller_pane_id: Option<&str>,
    pane_confirmed_dead: bool,
) -> bool {
    let mut req = trusty_mpm::client::DaemonClient::with_client(client.clone(), url)
        .post(format!("/api/v1/sessions/managed/{id}/reactivate"))
        .timeout(REACTIVATE_TIMEOUT); // #12012: outlast the route's steps budget
    if let Some(pane_id) = caller_pane_id.filter(|s| !s.is_empty()) {
        req = req.query(&[("caller_pane_id", pane_id)]);
    }
    if pane_confirmed_dead {
        // #6288: typed, so the socket's params struct decodes it.
        req = req.query(&[("pane_confirmed_dead", true)]);
    }
    eprintln!("{}", reactivate_wait_notice(id)); // #12019: a long wait is not a hang
    let result = req.send().await;
    match result {
        Ok(resp) if resp.status().is_success() => {
            resp.index_warning(crate::commands::managed_route::print_index_warning);
            true
        }
        Ok(resp) => {
            let status = resp.status();
            eprintln!(
                "tm: daemon refused to reactivate session {id} ({status}) — \
                 aborting in-place relaunch, falling back to the guided picker"
            );
            false
        }
        Err(e) => {
            eprintln!(
                "tm: could not reach daemon to reactivate session {id}: {e} — \
                 aborting in-place relaunch, falling back to the guided picker"
            );
            false
        }
    }
}

/// Replace the CURRENT process image with `cmd` (Unix `exec`), never returning
/// on success.
///
/// Why: the in-place relaunch must put `claude` directly into THIS process's
/// controlling terminal/pane — spawning a child and waiting would leave the
/// `tm` process (and an extra layer of signal/Ctrl-C indirection) sitting
/// between the pane and `claude`, unlike every other managed-session launch
/// path where the daemon's tmux pane runs `claude` as the pane's direct child.
/// What: Unix — `std::os::unix::process::CommandExt::exec` replaces the
/// process image; a return from `exec` is always a failure (it never returns
/// on success), so the error is propagated as `Err`. Non-Unix — no `exec`
/// syscall exists; falls back to spawn+wait and exits this process with the
/// child's status code, which is observably equivalent from the terminal's
/// perspective (just one extra, short-lived process in between).
/// Test: not unit-tested — replacing/exiting the test process is not
/// observable from within the test itself.
#[cfg(unix)]
fn exec_claude_in_place(mut cmd: std::process::Command) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let err = cmd.exec();
    Err(anyhow::anyhow!("failed to exec claude in place: {err}"))
}

/// Non-Unix fallback for [`exec_claude_in_place`] (see its doc for rationale).
#[cfg(not(unix))]
fn exec_claude_in_place(mut cmd: std::process::Command) -> anyhow::Result<()> {
    let status = cmd.status().context("failed to run claude")?;
    std::process::exit(status.code().unwrap_or(1));
}

/// The result of [`run_inplace_relaunch`] — distinguishes a hard failure
/// (surfaced to the operator, non-zero exit) from a safety-gate abort (must
/// fall through to the ordinary picker exactly like an unresolved id).
///
/// Why: the daemon's reactivate response MUST be honored (#2027 code-critic
/// WARN) — a refused/failed reactivate is NOT a hard error to report and
/// exit on, it is "this in-place attempt is not safe to proceed with,"
/// which is exactly the same outcome as [`plan_inplace`] returning `None`.
/// Separating the two outcomes lets [`try_inplace_relaunch`] route a
/// reactivate failure back into the `None`/fall-through path instead of
/// wrapping it in `Some(Err(..))`. `pub(crate)` (#2453): `super::guided::
/// run_guided_default`'s nested-session-guard branch also drives this enum
/// directly — see [`run_inplace_relaunch`]'s doc for why.
pub(crate) enum InPlaceOutcome {
    /// The exec attempt concluded (never returns on success; carries the
    /// error when `exec` itself failed, or when command resolution failed
    /// before any daemon mutation occurred).
    Result(anyhow::Result<()>),
    /// The daemon refused/failed to confirm reactivation — abort, fall
    /// through to the ordinary guided picker (no exec attempted).
    FallThrough,
    /// #9092: a supervisor session, which only `tm fleet relaunch` may
    /// relaunch; every caller exits 1 with this text, never falls through.
    Refused(String),
}

/// Drive the full in-place relaunch once [`plan_inplace`] selected it — OR
/// once `guided::run_guided_default`'s nested-session guard confirms the
/// current tmux pane belongs to a managed record (#2453).
///
/// Why: separated from [`try_inplace_relaunch`] so the "should we take this
/// path at all" decision and the "how do we execute it" mechanics are
/// distinct, readable steps. `pub(crate)` (#2453): the nested-session guard in
/// `guided.rs` matches a record by tmux SESSION name, then — ONLY when it can
/// additionally confirm pane-level identity via tmux's own stable `pane_id`
/// (`super::tmux_attach::current_tmux_pane_id` vs. the record's
/// `SessionRecord::pane_id`; see the `#2456 review finding 1, ROUND 2`
/// correction in this module's top doc comment for why the process-env
/// signal this paragraph used to describe was proven insufficient) — drives
/// this function; a session-name-only match never reaches here) BEFORE the
/// record's `state` is known to be `Stopped` —
/// its `record.state` field can lag reality by up to 60s (the same staleness
/// race #2148 hardens [`fetch_managed_session_until_stopped`] against).
/// Rather than duplicate the Stopped-only gate [`plan_inplace`] enforces for
/// the env-var entry point, that call site drives this function directly
/// with whatever record it matched (any state) and trusts the SAME safety
/// boundary every caller of this function already relies on:
/// [`reactivate_managed_session`]'s daemon round-trip (backed, as of #2453,
/// by the daemon's own independent pane-idle reconciliation — see
/// `daemon::managed_routes::reactivate::reconcile_stale_active_then_reactivate`)
/// is the single source of truth, and a refused/failed reactivate here folds
/// into [`InPlaceOutcome::FallThrough`] exactly as it does for the env-var
/// path — never an unconditional exec. Note (#2456 review finding 2): unlike
/// [`try_inplace_relaunch`]'s own contract (a command-build failure there is
/// a deliberate hard error), the nested-guard caller treats EVERY
/// `InPlaceOutcome::Result(Err(_))` from THIS call site — pre-mutation
/// (cwd/binary resolution) or post-reactivate (`exec` itself failing) alike
/// — as a fall-back-to-reconnect condition, matching that call site's
/// pre-#2453 behavior of never hard-failing.
/// What, IN ORDER (#2027 exec-ordering fix, extended by #2790 and #4204): (0)
/// #9092: returns [`InPlaceOutcome::Refused`] for a supervisor session
/// ([`super::guided_supervisor_guard::refusal`] over `record.name`, its
/// workdir, `fw.root` and `stamp`), before any output or daemon call; (1)
/// prints a one-line notice; (2) resolves the workdir; (2a) #2790/#4204
/// CRITICAL: verifies the resolved workdir IS STILL LIVE via
/// [`trusty_mpm::core::workspace_liveness::workspace_liveness`] — a
/// Decommissioned record's workspace may have been removed by `decommission()`
/// while the record's `workspace_path`/`cwd` still names it, and (#4204) a
/// worktree may have been GUTTED, keeping its directory node while losing its
/// `.git` and source tree, which the previous bare `is_dir()` test could not
/// see; either verdict returns [`InPlaceOutcome::FallThrough`] here, BEFORE any
/// daemon call, so a dead workspace can never be masked by a durably-committed
/// `Active` record nor exec'd into; (3) builds the resume argv via
/// [`trusty_mpm::runtime::build_inplace_resume_command`] (the SAME
/// `--resume`-existence-check → fresh-spawn fallback logic the
/// tmux-pane resume path uses, #2013, #6765) — this is PURE/local (resolving the
/// `claude` binary can fail with `BinaryNotFound`) and runs BEFORE any daemon
/// mutation, so a missing binary never flips the record to a false `Active`;
/// (4) reactivates the record on the daemon (step 3 of #2023 C — see
/// [`reactivate_managed_session`]), immediately before exec — on a
/// refused/failed reactivate this returns [`InPlaceOutcome::FallThrough`]
/// rather than proceeding; (5) execs `claude` in place.
/// Test: `run_inplace_relaunch_never_reactivates_when_command_build_fails`,
/// `run_inplace_relaunch_falls_through_on_gutted_worktree`,
/// `run_inplace_relaunch_serves_live_linked_worktree`,
/// `run_inplace_relaunch_refuses_a_supervisor_session_before_any_daemon_call`,
/// `run_inplace_relaunch_still_serves_a_pm_session`. The argv/environment the
/// final step hands to `exec` is pinned by [`build_inplace_exec_command`]'s own
/// tests (#4336). The exec CALL itself is still not
/// unit-tested (it replaces the process image); the gate-2a tests pin the
/// decision by asserting the daemon mock records ZERO hits, which is only true
/// when the fall-through happened before any daemon mutation. The FSM invariant
/// gate 2a protects is separately proven at the daemon layer
/// (defense-in-depth, so the guard holds even for a future caller that skips
/// this CLI-side check) by
/// `mark_reactivated_refuses_when_workspace_removed_by_decommission` in
/// `session_manager::reactivate_tests`.
// #9092: the eighth argument is the stamp reader, the guard's test seam.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_inplace_relaunch(
    client: &reqwest::Client,
    url: &str,
    id: &str,
    record: trusty_mpm::client::ManagedSessionSummary,
    caller_pane_id: Option<&str>,
    pane_confirmed_dead: bool,
    // #8545: the layout the resume command provisions; production passes the default.
    fw: &trusty_mpm::core::paths::FrameworkPaths,
    // #9092: the session's launch-stamp reader; production reads tmux.
    stamp: super::guided_supervisor_guard::StampReader,
) -> InPlaceOutcome {
    // #9092: an in-place exec writes no Architect launch record; refuse first.
    let guard_cwd = record
        .workspace_path
        .as_deref()
        .or(record.cwd.as_deref())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok());
    if let Some(why) =
        super::guided_supervisor_guard::refusal(&record.name, guard_cwd.as_deref(), &fw.root, stamp)
    {
        return InPlaceOutcome::Refused(why);
    }
    eprintln!("tm: this pane belongs to managed session {id} — relaunching in place…");

    let cwd = match record
        .workspace_path
        .or(record.cwd)
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .context("cannot resolve a working directory for the in-place relaunch")
    {
        Ok(cwd) => cwd,
        Err(e) => return InPlaceOutcome::Result(Err(e)),
    };

    // #2790 code-critic CRITICAL: a Decommissioned record's workspace may have
    // been deleted from disk by `decommission()` (the FSM invariant in
    // `session_manager::record` — only Decommissioned means the workspace is
    // gone) while `workspace_path`/`cwd` on the record still names the
    // now-removed path. Confirm the resolved directory ACTUALLY EXISTS before
    // any daemon mutation: reactivating (which durably flips the record to
    // `Active`) then discovering the `cd`/exec target is gone would commit a
    // ghost `Active` record that can never be attached to again. Folding a
    // missing workspace into `FallThrough` here — zero daemon calls made —
    // keeps the invariant intact and routes the operator to the same honest
    // self-relaunch hint a refused reactivate would.
    // #4204 EXTENSION of the #2790 gate above: `is_dir()` is not a liveness
    // check. A worktree whose `.git` and source tree have been stripped keeps
    // its directory node, so the bare `is_dir()` test passed and this function
    // exec'd `claude` into the husk — observed 2026-07-27 with PID 63302 (plus
    // four MCP children) still parked on the dead cwd of
    // `.base/.worktrees/f443c12d-…`.
    //
    // `ManagedSessionSummary` carries no `workspace_owned` flag, so `false` is
    // passed for it and the helper falls back to its NARROW path-shape rule
    // (`.worktrees/<id>`). That is deliberate, not a shortcut: such a directory
    // is only ever produced by `git worktree add`, so a missing `.git` there is
    // unambiguous evidence of destruction — while an operator's plain,
    // non-git working directory (reachable here via `record.cwd` or
    // `current_dir()`) is owed no `.git` and is never refused.
    let workspace_owned_unknown = false;
    let liveness = workspace_liveness(&cwd, workspace_owned_unknown);
    if liveness.is_dead() {
        eprintln!(
            "tm: workspace for session {id} is {liveness} ({}) — cannot relaunch in place",
            cwd.display()
        );
        return InPlaceOutcome::FallThrough;
    }

    // #4752: refresh the project's compiled prompt BEFORE building the resume
    // command, and treat a failure as FATAL — the same policy `prepare_session`
    // and `resume_managed` apply.
    //
    // This path is the THIRD entry point that hands a runtime a prompt, and it
    // calls neither of those two: its only daemon call is `reactivate` below,
    // which does no prompt work. Until this call existed, the sole compiled write
    // here was `build_prompt_file`'s best-effort refresh, so a bare-`tm` relaunch
    // in a managed pane was the one way to start a session on a stale or missing
    // compiled prompt where a fresh launch would have refused.
    //
    // #4873: the PROMPT is the only thing this path had to refresh by hand.
    // Agents and skills are already covered — `build_inplace_resume_command`
    // below calls `runtime::claude_code::prepare_managed_config`, which runs
    // `core::managed_config::ensure_managed_config_dir` and redeploys both
    // rosters. Read the "only daemon call is `reactivate`" line above as being
    // about DAEMON calls specifically; it is not a claim that this path skips
    // asset deployment.
    //
    // Ordered BEFORE `build_inplace_resume_command` so a refusal costs nothing
    // and, like the other two sites, cannot half-provision the pane.
    //
    // #4832: scoped to THIS session's id, so the refreshed file is the one
    // `build_inplace_resume_command` is about to hand the runtime.
    // #8545: the savings row lands under `fw`, not the process home.
    if let Err(msg) = trusty_mpm::core::instruction_pipeline::refresh_compiled_prompt_in(
        &fw.root,
        &cwd,
        &record.id.to_string(),
    ) {
        return InPlaceOutcome::Result(Err(anyhow::anyhow!("{msg}")));
    }

    let resume = match named_inplace_resume(
        trusty_mpm::runtime::build_inplace_resume_command_under(
            fw,
            &cwd,
            record.claude_session_id.as_deref(),
        ),
        &record.name,
    ) {
        Ok(resume) => resume,
        Err(e) => return InPlaceOutcome::Result(Err(e)),
    };

    // #8233 review (HIGH): resolve the session workspace's pinned `gh` identity
    // — the pane shell stopped carrying it when the launch moved into a spec.
    // #9750: before reactivating, so a pinned login the keyring cannot prove
    // refuses the relaunch (plan Q1) without leaving the record Active.
    let gh_env = match crate::gh_identity::relaunch_gh_env(&cwd) {
        Ok(gh_env) => gh_env,
        Err(refusal) => return InPlaceOutcome::Result(Err(anyhow::anyhow!("{refusal}"))),
    };

    // Reactivate immediately before exec — and HONOR the result (#2027):
    // a refused/failed reactivate aborts rather than proceeding to exec.
    // #2789: forward this pane's own id so the daemon's stale-`Active`
    // reconcile does not count the requesting `tm` process as a live runtime.
    // #2794: `pane_confirmed_dead` additionally carries the caller's
    // proof-of-death for a zombie-`Active` record whose pane the probe would
    // otherwise still read as busy.
    if !reactivate_managed_session(client, url, id, caller_pane_id, pane_confirmed_dead).await {
        return InPlaceOutcome::FallThrough;
    }

    InPlaceOutcome::Result(exec_claude_in_place(inplace_exec_command_for(
        // #8405: the operator's config decides the renderer.
        trusty_mpm::core::alt_screen::operator_config_root().as_deref(),
        &resume,
        &cwd,
        &gh_env,
    )))
}

/// The built in-place resume command, named after the session it relaunches.
///
/// Why (#9025): this exec bypasses both spec delivery points, so the name is
/// applied here; the record's name is the tmux session's. A seam so a test
/// drives the same step `run_inplace_relaunch` runs.
/// What: maps a successful build through
/// `InPlaceResumeCommand::named_after_session`; a failure becomes the
/// "cannot build in-place relaunch command" error.
/// Test: `an_inplace_relaunch_is_named_after_its_session`.
pub(crate) fn named_inplace_resume(
    built: Result<trusty_mpm::runtime::InPlaceResumeCommand, trusty_mpm::runtime::RuntimeError>,
    session_name: &str,
) -> anyhow::Result<trusty_mpm::runtime::InPlaceResumeCommand> {
    built
        .map(|resume| resume.named_after_session(session_name))
        .map_err(|e| anyhow::anyhow!("cannot build in-place relaunch command: {e}"))
}

/// The in-place relaunch command with the renderer the config under
/// `config_root` decides (#8405).
///
/// Why: the one seam where the relaunch turns the operator's config into the
/// renderer, split out so a test can drive it from a config root.
/// What: [`build_inplace_exec_command`] with
/// [`trusty_mpm::core::alt_screen::configured_alternate_screen_in`].
/// Test: `inplace_exec_command_for_follows_the_configured_renderer`.
pub(crate) fn inplace_exec_command_for(
    config_root: Option<&std::path::Path>,
    resume: &trusty_mpm::runtime::InPlaceResumeCommand,
    cwd: &std::path::Path,
    gh_env: &trusty_mpm::core::gh_identity::GhEnv,
) -> std::process::Command {
    build_inplace_exec_command(
        resume,
        cwd,
        gh_env,
        trusty_mpm::core::alt_screen::configured_alternate_screen_in(config_root),
    )
}

/// Assemble the [`std::process::Command`] the in-place relaunch execs — the
/// pure, inspectable half of the exec seam (#4336).
///
/// Why: this construction used to be inlined immediately before
/// [`exec_claude_in_place`], which is unavoidably untestable (it replaces the
/// process image). That made the LAST step before `exec` — the one that decides
/// what argv and environment `claude` actually receives — the only launch step
/// in the codebase with no coverage at all, which is precisely why #4336 could
/// be reported as "the in-place relaunch execs `claude` with zero args" and not
/// be refutable from the test suite. Splitting the construction out leaves
/// `exec` as a one-line untestable tail and puts everything that carries the
/// isolation flags, the PM persona, and the auth environment under assertion.
/// What: `Command` for `resume.claude_bin` with `resume.args` (the
/// `compose_inplace_args` argv — `--append-system-prompt-file`, the isolation
/// flags, and the resume/continue selection), rooted at `cwd`, with
/// `ANTHROPIC_API_KEY` scrubbed and `CLAUDE_CONFIG_DIR` /
/// `CLAUDE_CODE_OAUTH_TOKEN` set when resolved. Issue #2246: the token mirrors
/// the tmux-pane spawn/resume paths so an in-place relaunch does not silently
/// drop back into the `CLAUDE_CONFIG_DIR`-keyed Keychain login loop the token
/// exists to bypass. Pure — builds and returns, never spawns.
///
/// Issue #4467: the inherited Claude Code session markers are scrubbed here too,
/// via [`trusty_mpm::core::claude_env_scrub::scrub_command`]. This path execs
/// `claude` through a `Command` with no shell in between, so the `env -u` prefix
/// the tmux-pane paths use does not apply to it — but a bare `tm` relaunch run
/// from inside a Claude Code session leaks exactly the same
/// `CLAUDE_CODE_CHILD_SESSION` marker and would silently lose its transcript.
/// The scrub runs BEFORE the deliberate assignments below so it can never
/// clobber `CLAUDE_CONFIG_DIR` (#4455) even if the marker list grew wrongly.
///
/// Issues #6495/#7160/#8405: the same reasoning applies to the renderer and
/// mouse-capture defaults — the `env NAME=VALUE` operands the tmux-pane paths
/// carry cannot reach an exec, so
/// [`trusty_mpm::core::alt_screen::apply_configured_to_command`] sets both here,
/// last. The renderer is the one config `tmux.alternate_screen` decides,
/// assigned whatever this pane exports; mouse capture still yields to it.
///
/// #8233 review (HIGH): `gh_env` is the pinned `gh` identity
/// (`GH_TOKEN`/`GH_CONFIG_DIR`/`GH_HOST`, #3025/#6668), and it is applied FIRST
/// so a later deliberate assignment always wins. Before #8233 the spawn wrote
/// those exports into the PANE's shell by sourcing a temp file, so a bare-`tm`
/// relaunch inherited them for free. The launch spec now delivers the
/// environment to `claude` alone and the pane shell never sees it, so this path
/// has to resolve the binding again — otherwise every in-place relaunch silently
/// fell back to the ambient account, reintroducing #6668 for exactly this path.
/// [`trusty_mpm::core::gh_identity::GhEnv::apply_to`] also REMOVES the inherited
/// identity vars the binding outranks, which is the half a plain set would miss.
/// Test: `inplace_exec_command_forwards_every_arg_in_order`,
/// `inplace_exec_command_carries_the_pinned_gh_identity`,
/// `inplace_exec_command_clears_an_inherited_gh_token`,
/// `inplace_exec_command_clears_a_stale_token_under_a_keyring_login_9750`,
/// `inplace_exec_command_keeps_the_token_without_a_dir_login_9750`,
/// `inplace_exec_command_scrubs_api_key_and_sets_auth_env`,
/// `inplace_exec_command_scrubs_inherited_session_markers`,
/// `inplace_exec_command_carries_a_non_empty_mcp_env`,
/// `inplace_exec_command_carries_isolation_flags_and_persona_end_to_end`,
/// `inplace_exec_command_assigns_the_configured_renderer`,
/// `inplace_exec_command_defaults_the_mouse_capture_off`,
/// `inplace_pm_relaunch_trims_the_unused_tools`,
/// `an_architect_inplace_exec_drops_the_chat_tokens`.
pub(crate) fn build_inplace_exec_command(
    resume: &trusty_mpm::runtime::InPlaceResumeCommand,
    cwd: &std::path::Path,
    gh_env: &trusty_mpm::core::gh_identity::GhEnv,
    alternate_screen: bool,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(&resume.claude_bin);
    cmd.args(&resume.args)
        .current_dir(cwd)
        .env_remove("ANTHROPIC_API_KEY");
    // #8233 review: the pinned `gh` identity the pane shell no longer carries.
    gh_env.apply_to(&mut cmd);
    // #4467: strip Claude Code's inherited process-local session markers so the
    // relaunched session keeps native --resume/--continue/rewind recovery.
    trusty_mpm::core::claude_env_scrub::scrub_command(&mut cmd);
    if let Some(dir) = &resume.config_dir {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    if let Some(token) = &resume.oauth_token {
        cmd.env(trusty_mpm::core::oauth_token::OAUTH_TOKEN_ENV_VAR, token);
    }
    // #4181: the per-project MCP pins. This path execs `claude` directly, so the
    // `env NAME=VALUE` prefix the tmux-pane paths build does not reach it — the
    // assignments have to be set on the `Command` instead.
    for (name, value) in &resume.mcp_env {
        cmd.env(name, value);
    }
    // #8436: auto memory is off for every session. This
    // path bypasses `managed_env_set`, so set it here or an operator
    // `settings.local.json` `autoMemoryEnabled: true` would turn it on.
    cmd.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
    // #8453: the launch stamp for the profile the relaunched prompt carries.
    let (name, value) = trusty_mpm::core::session_profile::launch_env(resume.profile);
    cmd.env(name, value);
    // #8992: the same profile decides the tool trim's variable.
    cmd.envs(trusty_mpm::core::pm_tool_trim::trim_env(resume.profile));
    // #10127: an Architect relaunch inherits none of the chat tokens.
    for name in trusty_mpm::core::architect_lockdown::Lockdown::PRODUCTION.env_unset(resume.profile)
    {
        cmd.env_remove(name);
    }
    // #6495/#8405: the config-decided renderer, whatever this pane exports.
    trusty_mpm::core::alt_screen::apply_configured_to_command(&mut cmd, alternate_screen);
    cmd
}

/// Top-level entry point: try the in-place relaunch before any other bare-`tm`
/// logic runs (#2023 component C).
///
/// Why: `guided::run_guided_default` must check this FIRST — before project
/// detection, before the picker — because the in-pane case is a completely
/// different situation from "operator ran `tm` from a project directory to
/// pick a session": here the session is already known and already running IN
/// this exact pane.
/// What: `None` — [`MANAGED_SESSION_ID_ENV`] is unset, blank, does not resolve
/// to a known managed session, resolves to a session that is not a `Stopped`
/// or `Active` record bound to this pane (see [`try_inplace_target`] and
/// [`plan_inplace`], #9034), or the daemon refuses/fails to confirm reactivation
/// (see [`InPlaceOutcome::FallThrough`]) — means "not this path; fall through
/// to the ordinary guided default." `Some(result)` means this function took
/// over: on success it never returns (`claude` replaced this process); on
/// failure it returns `Some(Err(..))` so the caller can surface the error and
/// exit non-zero rather than silently falling through to a picker that would
/// confusingly re-offer this very session.
/// Test: `plan_inplace_*` and `try_inplace_active_record_other_pane_falls_through`
/// cover the decision this function delegates to.
pub(crate) async fn try_inplace_relaunch(
    client: &reqwest::Client,
    url: &str,
) -> Option<anyhow::Result<()>> {
    // #2157 item 2: process env is the primary source (it is set for the exact
    // shell that ran the export prefix); the tmux SESSION environment is the
    // fallback for every pane/shell that never ran it (a sibling pane/window,
    // or a pre-#2157-build pane) — see `read_tmux_env_managed_session_id`.
    let env_id = match read_env_managed_session_id() {
        Some(id) => id,
        None => match read_tmux_env_managed_session_id() {
            Some(id) => id,
            None => {
                tracing::debug!(
                    "tm: in-place relaunch gate: TM_MANAGED_SESSION_ID absent from both \
                     process env and tmux session env — falling through to guided default"
                );
                return None;
            }
        },
    };
    let target = try_inplace_target(
        client,
        url,
        &env_id,
        super::tmux_attach::current_tmux_pane_id,
    )
    .await?;
    // #2794/#9034: a Stopped record reactivates directly (`false`); an Active
    // one carries the pane claim so the daemon's stale-Active reconcile runs.
    match run_inplace_relaunch(
        client,
        url,
        &env_id,
        target.record,
        target.current_pane_id.as_deref(),
        target.pane_confirmed_dead,
        &trusty_mpm::core::paths::FrameworkPaths::default(),
        super::fleet::launch::launch_stamp,
    )
    .await
    {
        InPlaceOutcome::Result(r) => Some(r),
        // #9092: exit 1 with the refusal; never fall through to the picker.
        InPlaceOutcome::Refused(why) => Some(Err(anyhow::anyhow!("{why}"))),
        InPlaceOutcome::FallThrough => {
            tracing::debug!(
                id = %env_id,
                "tm: in-place relaunch gate: daemon reactivate refused/failed — \
                 falling through to guided default"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests;
