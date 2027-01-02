//! The canonical session-target resolver.
//!
//! Why: four call sites historically resolved an operator's fuzzy session
//! reference (a UUID, a friendly name, or a name prefix) to a definitive target,
//! each with subtly different precedence: the executor's `resolve_session`
//! (`executor/mod.rs`), the CLI's `classify_managed_target` and
//! `resolve_managed_id` (`bin/tm/commands/managed.rs`), and the CLI's
//! `resolve_session_id` (`bin/tm/commands/session.rs`). Divergent precedence is
//! a latent correctness bug: the same argument could resolve differently across
//! UIs. [`resolve_target`] is the one pure resolver every surface adopts so the
//! id-exact / name-exact / name-prefix precedence is defined exactly once.
//! What: a generic pure function over any list of items that expose an id-match
//! predicate and a name (via [`Resolvable`]) plus a query string. It applies a
//! fixed precedence — id-exact, then name-exact, then unambiguous name-prefix —
//! and returns the matched item. The executor's managed and project paths both
//! call it; the CLI resolvers adopt it in Phase 1B.
//! Test: `resolve_target_precedence`, `resolve_target_prefix`,
//! `resolve_target_no_match`, `resolve_target_prefix_is_unambiguous`.

use crate::core::session::SessionStatus;
use crate::session_manager::ManagedSessionState;

/// How alive a session row is, lowest first (#14104).
///
/// Why: a decommissioned record keeps its name, so a name alone does not say
/// which record an operator means.
/// Test: `a_shared_name_resolves_to_the_live_record_14104`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Liveness {
    /// A decommissioned or deleted tombstone.
    Terminal,
    /// Stopped or errored: it can be resumed, nothing runs.
    Dormant,
    /// Provisioning, active, or in a state this build does not know.
    Live,
}

impl Liveness {
    /// The liveness of a managed row, from its wire state words.
    ///
    /// Why: the displayed `state` can read `active` for a stopped record,
    /// because a live tmux session of the same name exists; `persisted` can
    /// read `active` for a session whose tmux session is gone.
    /// What: the lower of the two; `state` alone when `persisted` is `None`.
    /// Test: `a_shared_name_resolves_to_the_live_record_14104`,
    /// `the_lower_of_displayed_and_persisted_state_decides_14104`.
    pub fn of_managed(state: &str, persisted: Option<&str>) -> Self {
        let of = |word: &str| match ManagedSessionState::from_wire(word) {
            Some(s) if s.is_terminal() => Self::Terminal,
            Some(ManagedSessionState::Stopped | ManagedSessionState::Errored) => Self::Dormant,
            _ => Self::Live,
        };
        persisted.map_or(Self::Live, of).min(of(state))
    }

    /// The liveness of a project session, from its status.
    ///
    /// Test: `delete_by_shared_name_removes_the_live_session_on_both_transports_14104`.
    pub fn of_project(status: SessionStatus) -> Self {
        match status {
            SessionStatus::Stopped => Self::Dormant,
            _ => Self::Live,
        }
    }
}

/// Something a [`resolve_target`] query can match: it knows its id and name.
///
/// Why: the resolver must work over both [`crate::client::http_client::SessionRow`]
/// (project sessions, keyed by a UUID newtype + `tmux_name`) and
/// [`crate::client::http_client::ManagedSessionSummary`] (managed sessions,
/// keyed by a `String` id + `name`) without duplicating the precedence logic or
/// forcing an allocation to stringify the UUID. `id_matches` (a predicate, not
/// an accessor) lets the UUID newtype compare against the query in place.
/// What: an `id_matches` predicate for id-exact comparison and a `resolve_name`
/// accessor for the friendly name (may be empty).
/// Test: implemented for the two session shapes and exercised by the resolver
/// tests via a local stub.
pub trait Resolvable {
    /// True when `query` exactly equals this item's canonical id.
    fn id_matches(&self, query: &str) -> bool;
    /// The item's friendly name (may be empty).
    fn resolve_name(&self) -> &str;
    /// The canonical id an ambiguity message lists (#14104).
    fn resolve_id(&self) -> String {
        self.resolve_name().to_string()
    }
    /// How alive this item is; the most alive holder of a name wins (#14104).
    fn liveness(&self) -> Liveness {
        Liveness::Live
    }
    /// Whether this item wins an exact-name tie of equal liveness against an
    /// item that answers `false`. For a list merged from two stores (#14104).
    fn wins_tie(&self) -> bool {
        true
    }
}

/// Resolve a fuzzy session reference to a single matched item.
///
/// Why: every UI accepts "id, name, or prefix" and must resolve it the same way;
/// centralizing the precedence here removes the per-call-site drift that let the
/// same argument resolve differently across the CLI, TUI, and bot.
/// What: returns the first item whose id equals `query` (id-exact), else the
/// one most alive item whose `resolve_name` equals `query` (name-exact; two
/// equally alive ones resolve to `None`, #14104), else — only when
/// **exactly one** item's non-empty name starts with `query` — that unambiguous
/// prefix match. An ambiguous prefix (two or more matches) resolves to `None` so
/// a UI never silently picks the wrong session. An empty `query` never matches.
/// Test: `resolve_target_precedence`, `resolve_target_prefix`,
/// `resolve_target_prefix_is_unambiguous`, `resolve_target_no_match`.
pub fn resolve_target<'a, T: Resolvable>(items: &'a [T], query: &str) -> Option<&'a T> {
    match classify_target(items, query) {
        TargetMatch::Found(item) => Some(item),
        TargetMatch::Ambiguous(_) | TargetMatch::NotFound => None,
    }
}

/// The outcome of [`classify_target`].
///
/// Why (#9162): [`resolve_target`] folds "ambiguous prefix" into `None`, so a
/// caller cannot tell it from "no such session" and reports the wrong error.
#[derive(Debug)]
pub enum TargetMatch<'a, T> {
    /// Exactly one item matched, by the [`resolve_target`] precedence.
    Found(&'a T),
    /// Two or more items share the queried name prefix, or are equally alive
    /// holders of the queried exact name (never guessed).
    /// [`shared_name_refusal`] tells the two apart.
    Ambiguous(Vec<&'a T>),
    /// Nothing matched, or `query` was empty.
    NotFound,
}

/// [`resolve_target`] with the ambiguous-prefix case kept distinct.
///
/// What: the same precedence — id-exact, name-exact, unambiguous name-prefix —
/// but two or more prefix matches return [`TargetMatch::Ambiguous`] with every
/// candidate. #14104: of several items with the exact name, the highest
/// ([`Resolvable::liveness`], [`Resolvable::wins_tie`]) is found; a tie at the
/// top is ambiguous.
/// Test: `classify_target_separates_ambiguous_from_not_found`,
/// `a_shared_name_resolves_to_the_live_record_14104`,
/// `two_live_records_of_one_name_are_ambiguous_14104`.
pub fn classify_target<'a, T: Resolvable>(items: &'a [T], query: &str) -> TargetMatch<'a, T> {
    if query.is_empty() {
        return TargetMatch::NotFound;
    }
    // 1. id-exact.
    if let Some(item) = items.iter().find(|i| i.id_matches(query)) {
        return TargetMatch::Found(item);
    }
    // 2. name-exact.
    // #14104: tombstones keep their name, so the most alive holder wins.
    let mut exact: Vec<&T> = items.iter().filter(|i| i.resolve_name() == query).collect();
    if let Some(top) = exact.iter().map(|i| (i.liveness(), i.wins_tie())).max() {
        exact.retain(|i| (i.liveness(), i.wins_tie()) == top);
        return match exact.as_slice() {
            [one] => TargetMatch::Found(*one),
            _ => TargetMatch::Ambiguous(exact),
        };
    }
    // 3. unambiguous name-prefix.
    let mut prefix_matches: Vec<&T> = items
        .iter()
        .filter(|i| !i.resolve_name().is_empty() && i.resolve_name().starts_with(query))
        .collect();
    match prefix_matches.len() {
        0 => TargetMatch::NotFound,
        1 => TargetMatch::Found(prefix_matches.remove(0)),
        _ => TargetMatch::Ambiguous(prefix_matches),
    }
}

/// The refusal for an [`TargetMatch::Ambiguous`] exact name, or `None` when
/// `rows` only share a name prefix (#14104).
///
/// Why: a verb may try the project-session route for an ambiguous prefix, but
/// for a name two sessions hold it must act on neither.
/// What: names the count and every full id. It says "use a full id" only for
/// live rows: a project delete by a stopped row's id ends the tmux session of
/// that name, which may be another one's. The text never contains "not found",
/// which the proxy reads as a vanished session.
/// Test: `shared_name_refusal_lists_full_ids_and_ignores_a_prefix_14104`,
/// `a_refusal_of_stopped_rows_does_not_tell_to_use_an_id_14104`.
pub fn shared_name_refusal<T: Resolvable>(rows: &[&T], query: &str) -> Option<String> {
    if rows.is_empty() || rows.iter().any(|r| r.resolve_name() != query) {
        return None;
    }
    let ids: Vec<String> = rows.iter().map(|r| r.resolve_id()).collect();
    let advice = if rows.iter().all(|r| r.liveness() == Liveness::Live) {
        "nothing was done, use a full id"
    } else {
        "none of them is live, nothing was done"
    };
    Some(format!(
        "session name '{query}' is ambiguous: {} sessions share it ({}); {advice}",
        ids.len(),
        ids.join(", ")
    ))
}

/// [`resolve_target`] with an ambiguous exact name as an error (#14104).
///
/// What: `Err` is the [`shared_name_refusal`]; `Ok(None)` is no match or an
/// ambiguous prefix.
/// Test: `shared_name_refusal_lists_full_ids_and_ignores_a_prefix_14104`.
pub fn resolve_unique<'a, T: Resolvable>(
    items: &'a [T],
    query: &str,
) -> Result<Option<&'a T>, String> {
    match classify_target(items, query) {
        TargetMatch::Found(item) => Ok(Some(item)),
        TargetMatch::Ambiguous(rows) => shared_name_refusal(&rows, query).map_or(Ok(None), Err),
        TargetMatch::NotFound => Ok(None),
    }
}

/// `items` without tombstones, except one named by its exact id (#14104).
///
/// Why: a verb that acts on a session must not stop at a managed tombstone
/// when a live project session holds the same name.
/// What: when any item, a tombstone included, holds the exact name, items that
/// only share it as a prefix are dropped too. Otherwise the name of a dead
/// `api` would lead to a live `api-2`.
/// Test: `stop_of_a_tombstones_name_takes_no_prefix_match_14104`,
/// `stop_and_pause_reach_the_live_project_session_past_a_tombstone_14104`,
/// `stop_by_exact_id_still_reaches_a_record_that_is_not_live_14104`.
pub fn without_tombstones<T: Resolvable>(mut items: Vec<T>, query: &str) -> Vec<T> {
    let exact = items.iter().any(|i| i.resolve_name() == query);
    items.retain(|i| {
        i.id_matches(query)
            || (i.liveness() != Liveness::Terminal && (!exact || i.resolve_name() == query))
    });
    items
}

impl Resolvable for crate::client::http_client::SessionRow {
    /// Why: project sessions are keyed by their UUID `id` and friendly
    /// `tmux_name`; the resolver matches against both, comparing the UUID to the
    /// query string in place rather than allocating it.
    /// What: `id_matches` stringifies the UUID for the comparison; `resolve_name`
    /// returns `tmux_name`.
    /// Test: covered by the executor's `resolve_session_*` tests.
    fn id_matches(&self, query: &str) -> bool {
        self.id.0.to_string() == query
    }
    fn resolve_name(&self) -> &str {
        &self.tmux_name
    }
    fn resolve_id(&self) -> String {
        self.id.0.to_string()
    }
    fn liveness(&self) -> Liveness {
        Liveness::of_project(self.status)
    }
}

/// The daemon's own project-session record, by the same rule as its wire row
/// (#14104).
impl Resolvable for crate::core::session::Session {
    fn id_matches(&self, query: &str) -> bool {
        self.id.0.to_string() == query
    }
    fn resolve_name(&self) -> &str {
        &self.tmux_name
    }
    fn resolve_id(&self) -> String {
        self.id.0.to_string()
    }
    fn liveness(&self) -> Liveness {
        Liveness::of_project(self.status)
    }
}

impl Resolvable for crate::client::http_client::ManagedSessionSummary {
    /// Why: managed sessions are keyed by their string `id` and `name`; the
    /// resolver matches against both with the shared precedence.
    /// What: `id_matches` compares the `id` string; `resolve_name` returns `name`.
    /// Test: `resolve_target_managed_precedence`.
    fn id_matches(&self, query: &str) -> bool {
        self.id == query
    }
    fn resolve_name(&self) -> &str {
        &self.name
    }
    fn resolve_id(&self) -> String {
        self.id.clone()
    }
    fn liveness(&self) -> Liveness {
        Liveness::of_managed(&self.state, self.persisted_state.as_deref())
    }
}

#[cfg(test)]
#[path = "resolver_shared_name_tests.rs"]
mod shared_name_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal stub for exercising the precedence rules directly.
    struct Stub {
        id: String,
        name: String,
    }
    impl Resolvable for Stub {
        fn id_matches(&self, query: &str) -> bool {
            self.id == query
        }
        fn resolve_name(&self) -> &str {
            &self.name
        }
    }
    fn stub(id: &str, name: &str) -> Stub {
        Stub {
            id: id.to_string(),
            name: name.to_string(),
        }
    }

    #[test]
    fn resolve_target_precedence() {
        // id-exact beats name-exact beats prefix.
        let items = vec![stub("uuid-1", "frontend"), stub("uuid-2", "backend")];
        assert_eq!(
            resolve_target(&items, "uuid-1").map(|s| s.id.as_str()),
            Some("uuid-1")
        );
        assert_eq!(
            resolve_target(&items, "backend").map(|s| s.id.as_str()),
            Some("uuid-2")
        );
    }

    #[test]
    fn resolve_target_prefix() {
        let items = vec![stub("uuid-1", "tmpm-blue-fox"), stub("uuid-2", "backend")];
        assert_eq!(
            resolve_target(&items, "tmpm-blue").map(|s| s.name.as_str()),
            Some("tmpm-blue-fox")
        );
    }

    #[test]
    fn resolve_target_prefix_is_unambiguous() {
        // Two names share a prefix → ambiguous → no match (never guess).
        let items = vec![stub("uuid-1", "frontend-a"), stub("uuid-2", "frontend-b")];
        assert!(resolve_target(&items, "frontend-").is_none());
        // But an exact name still wins even when it is a prefix of another.
        let items2 = vec![stub("uuid-1", "front"), stub("uuid-2", "frontend")];
        assert_eq!(
            resolve_target(&items2, "front").map(|s| s.id.as_str()),
            Some("uuid-1"),
            "exact name match beats the ambiguous-prefix rule"
        );
    }

    #[test]
    fn classify_target_separates_ambiguous_from_not_found() {
        let items = vec![stub("uuid-1", "frontend-a"), stub("uuid-2", "frontend-b")];
        assert!(matches!(
            classify_target(&items, "frontend-"),
            TargetMatch::Ambiguous(v) if v.len() == 2
        ));
        assert!(matches!(
            classify_target(&items, "no-such"),
            TargetMatch::NotFound
        ));
        assert!(matches!(
            classify_target(&items, "frontend-b"),
            TargetMatch::Found(s) if s.id == "uuid-2"
        ));
    }

    #[test]
    fn resolve_target_no_match() {
        let items = vec![stub("uuid-1", "frontend")];
        assert!(resolve_target(&items, "no-such").is_none());
        assert!(resolve_target(&items, "").is_none());
    }

    #[test]
    fn resolve_target_managed_precedence() {
        use crate::client::http_client::ManagedSessionSummary;
        let summary = |id: &str, name: &str| ManagedSessionSummary {
            id: id.to_string(),
            name: name.to_string(),
            state: "Running".to_string(),
            persisted_state: None,
            workspace_path: None,
            repo_url: None,
            branch: None,
            created_at: None,
            last_activity_at: None,
            pending_decision: None,
            proposed_default: None,
            source_id: None,
            task: None,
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
        };
        let items = vec![summary("m-1", "tmpm-red-owl"), summary("m-2", "api")];
        assert_eq!(
            resolve_target(&items, "m-2").map(|s| s.id.as_str()),
            Some("m-2")
        );
        assert_eq!(
            resolve_target(&items, "tmpm-red").map(|s| s.id.as_str()),
            Some("m-1")
        );
    }

    /// Managed rows of one name: `(id, display state, persisted state)`.
    fn shared(
        rows: &[(&str, &str, &str)],
    ) -> Vec<crate::client::http_client::ManagedSessionSummary> {
        let rows: Vec<_> = rows
            .iter()
            .map(|(id, state, persisted)| {
                serde_json::json!({
                    "id": id, "name": "api", "state": state, "persisted_state": persisted
                })
            })
            .collect();
        serde_json::from_value(serde_json::Value::Array(rows)).expect("managed rows")
    }

    /// #14104: the live record holds a shared name, in either list order, also
    /// when a stopped record of that name is displayed `active`.
    #[test]
    fn a_shared_name_resolves_to_the_live_record_14104() {
        let mut rows = shared(&[
            ("dead", "decommissioned", "decommissioned"),
            ("gone", "deleted", "deleted"),
            ("old", "active", "stopped"),
            ("live", "active", "active"),
        ]);
        for _ in 0..2 {
            let found = resolve_target(&rows, "api").map(|s| s.id.as_str());
            assert_eq!(found, Some("live"));
            rows.reverse();
        }
        // An exact id still reaches every record.
        for id in ["dead", "gone", "old", "live"] {
            assert_eq!(resolve_target(&rows, id).map(|s| s.id.as_str()), Some(id));
        }
    }

    /// #14104: with no live record, the one stopped record beats a tombstone.
    #[test]
    fn a_stopped_record_beats_a_tombstone_of_the_same_name_14104() {
        let rows = shared(&[
            ("dead", "decommissioned", "decommissioned"),
            ("old", "stopped", "stopped"),
        ]);
        assert_eq!(
            resolve_target(&rows, "api").map(|s| s.id.as_str()),
            Some("old")
        );
    }

    /// #14104: two live records of one name are ambiguous, never the first.
    #[test]
    fn two_live_records_of_one_name_are_ambiguous_14104() {
        let rows = shared(&[
            ("dead", "decommissioned", "decommissioned"),
            ("live-1", "active", "active"),
            ("live-2", "active", "active"),
        ]);
        match classify_target(&rows, "api") {
            TargetMatch::Ambiguous(all) => {
                let ids: Vec<_> = all.iter().map(|s| s.id.as_str()).collect();
                assert_eq!(ids, ["live-1", "live-2"]);
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }
    }

    /// #14104: a zombie (persisted active, displayed stopped) is not live, and
    /// an unknown word is.
    #[test]
    fn the_lower_of_displayed_and_persisted_state_decides_14104() {
        for (state, persisted, want) in [
            ("stopped", Some("active"), Liveness::Dormant),
            ("active", Some("stopped"), Liveness::Dormant),
            ("errored", None, Liveness::Dormant),
            ("active", Some("decommissioned"), Liveness::Terminal),
            ("provisioning", Some("provisioning"), Liveness::Live),
            ("some-new-state", None, Liveness::Live),
        ] {
            assert_eq!(Liveness::of_managed(state, persisted), want, "{state}");
        }
    }

    #[test]
    fn shared_name_refusal_lists_full_ids_and_ignores_a_prefix_14104() {
        let rows = shared(&[
            ("live-1", "active", "active"),
            ("live-2", "active", "active"),
        ]);
        let why = resolve_unique(&rows, "api").expect_err("two live holders");
        assert!(why.contains("live-1, live-2"), "{why}");
        assert!(!why.contains("not found"), "{why}");
        // Only a prefix is shared: no refusal, as before.
        assert!(matches!(resolve_unique(&rows, "ap"), Ok(None)));
        assert!(matches!(resolve_unique(&rows, "live-1"), Ok(Some(_))));
    }

    /// #14104: "use a full id" is said of live rows only; a delete by the id of
    /// a stopped row can end another session of that name.
    #[test]
    fn a_refusal_of_stopped_rows_does_not_tell_to_use_an_id_14104() {
        let rows = shared(&[
            ("off-1", "stopped", "stopped"),
            ("off-2", "stopped", "stopped"),
        ]);
        let why = resolve_unique(&rows, "api").expect_err("two stopped holders");
        assert!(why.contains("off-1, off-2"), "{why}");
        assert!(why.contains("none of them is live"), "{why}");
        assert!(!why.contains("use a full id"), "{why}");
    }
}
