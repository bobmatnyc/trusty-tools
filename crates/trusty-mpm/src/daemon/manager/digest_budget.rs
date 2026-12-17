//! Size cap for the digest prompt's status snapshot (#13624).
//!
//! Why: `build_digest_messages` sent the whole portfolio status to the model as
//! pretty JSON with no cap, so a large portfolio could overflow the model's
//! context window.
//! What: [`fit_user_message`] renders the snapshot as compact JSON and, when the
//! prompt is over budget, first collapses idle projects to a count, then drops
//! the oldest active projects and states how many it dropped. Tokens are
//! estimated as bytes / 4 (architect ruling, #13624).
//! Test: `an_oversize_portfolio_fits_the_budget_with_a_dropped_line_13624`,
//! `idle_projects_collapse_before_the_oldest_active_is_dropped_13624`,
//! `an_in_budget_snapshot_is_the_compact_status_13624` in `digest_tests.rs`.

use serde::Serialize;

use super::status::{PortfolioStatusResponse, PortfolioTotals};
use crate::daemon::managed_routes::ProjectStatusResponse;

/// Estimated token count of `bytes` bytes of prompt text (bytes / 4, rounded up).
pub fn estimate_tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

/// Idle projects reduced to a count once the full snapshot is over budget.
#[derive(Serialize)]
struct IdleSummary {
    /// Number of idle projects (no active or provisioning session).
    count: usize,
}

/// The trimmed snapshot shape sent once the full snapshot is over budget.
#[derive(Serialize)]
struct TrimmedSnapshot<'a> {
    project_count: usize,
    totals: &'a PortfolioTotals,
    projects: Vec<&'a ProjectStatusResponse>,
    idle_projects: IdleSummary,
}

/// A project is idle when it has no active and no provisioning session.
fn is_idle(p: &ProjectStatusResponse) -> bool {
    p.sessions.active == 0 && p.sessions.provisioning == 0
}

/// The line appended when active projects were dropped.
fn dropped_line(dropped: usize) -> String {
    format!(
        "\n\nNote: {dropped} active project(s) dropped from this snapshot to fit the \
         prompt budget (oldest activity first); the totals still cover every project."
    )
}

/// Build the digest user message so system + user fits `budget_tokens`.
///
/// Why: see the module doc (#13624).
/// What: an in-budget snapshot is the compact JSON of `status`, unchanged. Over
/// budget: idle projects become `idle_projects.count`; then active projects are
/// dropped oldest `last_activity_at` first (no activity counts as oldest) and a
/// "N active project(s) dropped" line is appended. The configured budget is used
/// exactly. When even the fixed text (system prompt + totals with every project
/// dropped) exceeds it, a `warn!` names the budget and that minimum, and the
/// user message is cut to the bytes left after the system prompt (empty if the
/// system prompt alone exceeds the budget). Postcondition:
/// `estimate_tokens(system_bytes + result.len()) <= budget` whenever the system
/// prompt alone fits the budget.
/// Test: `an_oversize_portfolio_fits_the_budget_with_a_dropped_line_13624`,
/// `idle_projects_collapse_before_the_oldest_active_is_dropped_13624`,
/// `a_sub_floor_budget_is_used_exactly_with_a_warning_13624`.
pub fn fit_user_message(
    scope: &str,
    status: &PortfolioStatusResponse,
    system_bytes: usize,
    budget_tokens: usize,
) -> String {
    // #13624: the configured budget is honoured exactly, never raised.
    let budget_bytes = budget_tokens.saturating_mul(4);
    let prefix = format!("Scope: {scope}\n\nDeterministic status snapshot (JSON):\n");
    let fits = |user: &str| system_bytes + user.len() <= budget_bytes;

    // #13624: compact JSON, not pretty; in-budget input is otherwise unchanged.
    let full = format!("{prefix}{}", compact(status));
    if fits(&full) {
        return full;
    }

    // Step 1: idle projects → a count. Step 2: drop the oldest active projects.
    let active: Vec<&ProjectStatusResponse> =
        status.projects.iter().filter(|p| !is_idle(p)).collect();
    let idle = status.projects.len() - active.len();
    let mut drop_order: Vec<usize> = (0..active.len()).collect();
    drop_order.sort_by(|&a, &b| {
        (active[a].last_activity_at, &active[a].project_name)
            .cmp(&(active[b].last_activity_at, &active[b].project_name))
    });

    let render = |dropped: usize| -> String {
        let gone = &drop_order[..dropped];
        let kept = active
            .iter()
            .enumerate()
            .filter(|(i, _)| !gone.contains(i))
            .map(|(_, p)| *p)
            .collect();
        let snapshot = TrimmedSnapshot {
            project_count: status.project_count,
            totals: &status.totals,
            projects: kept,
            idle_projects: IdleSummary { count: idle },
        };
        let note = if dropped > 0 {
            dropped_line(dropped)
        } else {
            String::new()
        };
        format!("{prefix}{}{note}", compact(&snapshot))
    };

    // Estimate the drop count from per-project sizes so the render loop below
    // runs a bounded few times rather than once per project.
    let base = render(0).len();
    let sizes: Vec<usize> = active.iter().map(|p| compact(p).len() + 1).collect();
    let mut dropped = 0;
    let mut est = base;
    let note_len = |n: usize| if n == 0 { 0 } else { dropped_line(n).len() };
    while dropped < active.len() && system_bytes + est + note_len(dropped) > budget_bytes {
        est -= sizes[drop_order[dropped]].min(est);
        dropped += 1;
    }
    // The estimate may be under by a comma or digit; confirm against a render.
    let mut user = render(dropped);
    while !fits(&user) && dropped < active.len() {
        dropped += 1;
        user = render(dropped);
    }
    if !fits(&user) {
        tracing::warn!(
            budget_tokens,
            minimum_tokens = estimate_tokens(system_bytes + user.len()),
            "manager digest prompt budget is below the fixed-text size; truncating the snapshot"
        );
        let mut cut = budget_bytes.saturating_sub(system_bytes).min(user.len());
        while !user.is_char_boundary(cut) {
            cut -= 1;
        }
        user.truncate(cut);
    }
    user
}

/// Compact JSON of a snapshot; a serialization failure becomes an error object.
fn compact<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "{\"error\":\"snapshot serialization failed\"}".to_string())
}
