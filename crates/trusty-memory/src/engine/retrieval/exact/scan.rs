//! Read every live drawer in scope for the literals of a question (#14232).
//!
//! Why: the vector search returns a few nearest drawers, and the one that
//! holds the number asked for is often not among them. Every drawer is already
//! in memory, so all of them can be read.
//! What: [`run_scan`] runs [`scan_drawers`] on the blocking pool under one
//! time limit. Room, wing and expiry are applied before anything is counted.
//! Test: `recall_tests`, `a_scan_past_its_limit_is_a_failure_and_not_a_zero`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use uuid::Uuid;

use super::literal::Literal;
use super::matcher::{Match, Matcher};
use super::report::TextSearchReason;
use crate::engine::decay::DecayConfig;
use crate::engine::palace::Drawer;
use crate::engine::retired_marker::is_retirement_tag;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::scope::{RecallScope, RoomGate};

/// Longest a recall waits for the scan.
pub(super) const SCAN_BUDGET: Duration = Duration::from_millis(500);

/// Tag namespace that names who wrote a drawer; not searched.
const CREATOR_TAG_PREFIX: &str = "creator:";

/// Where in a drawer a literal was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MatchedIn {
    Content,
    Tag,
    FactKey,
}

/// A drawer that holds at least one literal.
#[derive(Debug, Clone)]
pub(super) struct Holder {
    pub(super) drawer: Drawer,
    /// Importance after decay, as the vector lane scores with.
    pub(super) importance: f32,
    /// Index of each literal it holds, and where.
    pub(super) matched: Vec<(usize, MatchedIn)>,
}

/// What a finished scan found.
#[derive(Debug, Default)]
pub(super) struct Scan {
    pub(super) holders: Vec<Holder>,
    /// Per literal, the drawers that hold only its plain number.
    pub(super) plain: Vec<HashSet<Uuid>>,
    /// Live drawers in scope.
    pub(super) live: usize,
    /// A room of the scope could not be read, so its drawers were not checked.
    pub(super) rooms_unread: bool,
}

/// Scan the palace for `literals` within `budget`.
///
/// Why: the scan takes the drawer lock and reads megabytes of text, so it
/// never runs on an async worker.
/// What: the scope is resolved on the blocking pool too. A scope that cannot
/// be resolved, a timeout and an error are each a [`TextSearchReason`] that
/// makes the state `Failed`; the detail is logged.
/// Test: `a_scan_past_its_limit_is_a_failure_and_not_a_zero`.
pub(super) async fn run_scan(
    handle: &PalaceHandle,
    scope: &RecallScope,
    literals: &[Literal],
    budget: Duration,
) -> Result<Scan, TextSearchReason> {
    let deadline = Instant::now() + budget;
    let (kg, drawers) = (Arc::clone(&handle.kg), Arc::clone(&handle.drawers));
    let (scope, decay, literals) = (
        scope.clone(),
        handle.decay_config.clone(),
        literals.to_vec(),
    );
    let palace = handle.id.as_str();
    let work = tokio::task::spawn_blocking(move || {
        // A redb read; made before the drawer lock is taken.
        let gate = scope.gate(&kg);
        scan_blocking(&gate, &drawers, &decay, &literals, deadline)
    });
    // The pool can be full, so the wait has the limit as well as the work.
    match tokio::time::timeout(budget, work).await {
        Ok(Ok(done)) => done,
        Ok(Err(e)) => {
            tracing::warn!(palace, "#14232: exact lookup scan join error: {e}");
            Err(TextSearchReason::ScanFailed)
        }
        Err(_) => Err(TextSearchReason::ScanTimedOut),
    }
}

/// The blocking body of [`run_scan`].
///
/// Test: `an_unreadable_scope_is_a_failure_and_not_a_zero`.
pub(super) fn scan_blocking(
    gate: &RoomGate,
    drawers: &RwLock<Vec<Drawer>>,
    decay: &DecayConfig,
    literals: &[Literal],
    deadline: Instant,
) -> Result<Scan, TextSearchReason> {
    if !gate.is_resolved() {
        return Err(TextSearchReason::ScopeUnresolved);
    }
    let matcher = Matcher::new(literals).map_err(|e| {
        tracing::warn!("#14232: the literals make no usable pattern: {e}");
        TextSearchReason::ScanFailed
    })?;
    scan_drawers(drawers, decay, gate, &matcher, literals.len(), deadline)
        .ok_or(TextSearchReason::ScanTimedOut)
}

/// Read the drawers; `None` when `deadline` passed.
fn scan_drawers(
    drawers: &RwLock<Vec<Drawer>>,
    decay: &DecayConfig,
    gate: &RoomGate,
    matcher: &Matcher,
    literals: usize,
    deadline: Instant,
) -> Option<Scan> {
    let in_time = || Instant::now() < deadline;
    let drawers = drawers.try_read_until(deadline)?;
    let now = chrono::Utc::now();
    let mut scan = Scan {
        plain: vec![HashSet::new(); literals],
        rooms_unread: gate.has_unread_rooms(),
        ..Scan::default()
    };
    for drawer in drawers.iter() {
        if !in_time() {
            return None;
        }
        // Scope and expiry come before any count.
        if !gate.admits(drawer.room_id) || drawer.is_expired_at(now) {
            continue;
        }
        scan.live += 1;
        let mut best = vec![Match::None; literals];
        let mut matched = Vec::new();
        for (text, place) in searched_texts(drawer) {
            if !matcher.scan(text, &mut best, in_time) {
                return None;
            }
            for (i, found) in best.iter().enumerate() {
                if *found == Match::Exact && !matched.iter().any(|(at, _)| *at == i) {
                    matched.push((i, place));
                }
            }
        }
        for (plain, found) in scan.plain.iter_mut().zip(&best) {
            if *found == Match::Plain && drawer.retired_by().is_none() {
                plain.insert(drawer.id);
            }
        }
        if !matched.is_empty() {
            let age = DecayConfig::age_days(drawer.created_at);
            let boost = drawer.accumulated_boost(decay);
            scan.holders.push(Holder {
                importance: decay.effective_importance(drawer.importance, age, boost),
                drawer: drawer.clone(),
                matched,
            });
        }
    }
    Some(scan)
}

/// The texts of `drawer` a literal may be in: content, tags, `fact_key`.
///
/// What: leaves out the `creator:` and `superseded-by:` tags, which are about
/// the row and not about its subject.
fn searched_texts(drawer: &Drawer) -> impl Iterator<Item = (&str, MatchedIn)> {
    let tags = drawer
        .tags
        .iter()
        .filter(|t| !t.starts_with(CREATOR_TAG_PREFIX) && !is_retirement_tag(t))
        .map(|t| (t.as_str(), MatchedIn::Tag));
    std::iter::once((drawer.content(), MatchedIn::Content))
        .chain(tags)
        .chain(drawer.fact_key.as_deref().map(|k| (k, MatchedIn::FactKey)))
}
