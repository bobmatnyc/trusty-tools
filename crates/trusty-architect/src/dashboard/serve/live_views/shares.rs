//! The token `shares` and session `names` the production [`Movement`] reads.
//!
//! Why: `movement.tokens.unattr_pct` is the item's tmux session's share of
//! unattributed tokens; with empty `shares` and `names` the Rust dashboard
//! always answered null where the Python server answers a number (#13676).
//! What: [`sessions_dir`] is `token_watch.SESSIONS_DIR`; [`ShareCache`] is
//! `dashboard-serve.py`'s `token_shares` (the 7-day `session_share` folded by
//! registry name, cached 60 s) and its `names` is `token_watch.session_names`.
//! The registry is read with no live tmux list, so no `tmux` or `tm` runs.
//! Test: `fold_sums_sids_by_registry_name_and_keeps_unregistered_ids`,
//! `sessions_dir_prefers_the_env_then_the_config_dir`,
//! `registry_names_stay_unexpanded_and_a_missing_dir_is_empty`,
//! `share_cache_holds_for_sixty_seconds_of_the_threaded_now`,
//! `no_registry_keys_every_share_by_its_session_id`,
//! `promotion_folds_by_the_registry_read_at_promotion`,
//! `annotate_with_a_registry_runs_no_tmux_or_tm` (live_views/tests.rs),
//! `production_views_fill_unattr_pct_from_the_registry` (live_views/tests.rs).
//!
//! [`Movement`]: crate::tasks::track::annotate::Movement
// #13676: the token shares and session names of the production views.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::poller::token::session_names;
use crate::tasks::track::token_ledger::TokenLedger;

/// `token_watch.SESSIONS_DIR` under the config dir.
const SESSIONS_REL: [&str; 4] = [".trusty-tools", "trusty-mpm", "claude-config", "sessions"];
/// `token_shares`' window: `session_share(7 * 86400)`.
const SHARE_WINDOW_S: f64 = 7.0 * 86400.0;
/// `token_shares`' cache life.
const SHARE_TTL_S: f64 = 60.0;

/// `{tmux session: (total units, unattributed units)}`.
pub(super) type Shares = BTreeMap<String, (f64, f64)>;

/// Why: the registry the oracle reads is `token_watch.SESSIONS_DIR`.
/// What: a non-empty `SESSIONS_DIR`, else
/// `<config dir>/.trusty-tools/trusty-mpm/claude-config/sessions` with the
/// config dir [`crate::install_paths::config_dir`] resolves over `HOME`, as
/// `annotated::transcript_base` does. `Ok(None)` when `HOME`
/// is unset or empty.
/// Test: `sessions_dir_prefers_the_env_then_the_config_dir`.
///
/// # Errors
/// The config dir does not resolve (a relative override, a broken
/// `install.toml`).
pub(super) fn sessions_dir(
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<PathBuf>, String> {
    if let Some(d) = env("SESSIONS_DIR").filter(|d| !d.is_empty()) {
        return Ok(Some(PathBuf::from(d)));
    }
    let Some(home) = env("HOME").filter(|h| !h.is_empty()) else {
        return Ok(None);
    };
    let dir = crate::install_paths::config_dir(Path::new(&home), env).map_err(|e| e.to_string())?;
    Ok(Some(SESSIONS_REL.iter().fold(dir.path, |p, s| p.join(s))))
}

/// [`sessions_dir`] for the server: an unresolvable dir is `None` (no
/// names, every sid keyed by itself) with a warn line.
/// Test: `no_registry_keys_every_share_by_its_session_id`.
pub(super) fn registry_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    sessions_dir(env)
        .inspect_err(|e| tracing::warn!("dashboard-serve: session registry: {e}"))
        .ok()
        .flatten()
}

/// Why: `names` must be the oracle's `session_names()` with no tmux probe.
/// What: `{sessionId: tmux session}` from the registry at `dir`, with an
/// empty live list so a name is never expanded; no dir is `{}`. It takes
/// no tmux or tm runner, by design: the dashboard path must not spawn one.
/// Test: `registry_names_stay_unexpanded_and_a_missing_dir_is_empty`,
/// `annotate_with_a_registry_runs_no_tmux_or_tm` (live_views/tests.rs).
pub(super) fn registry(dir: Option<&Path>) -> BTreeMap<String, String> {
    // #13676: `live = &[]`: no `tmux` and no `tm` call on the dashboard path.
    dir.map(|d| session_names(d, &[])).unwrap_or_default()
}

/// Why: `unattr_pct` looks the item's tmux session up, but the ledger keys
/// its share by Claude session id.
/// What: `token_shares`' fold: each sid's `(units, unattributed)` summed
/// under `names[sid]`, or under the sid itself when it is unregistered;
/// the turn count is dropped.
/// Test: `fold_sums_sids_by_registry_name_and_keeps_unregistered_ids`.
pub(super) fn fold(
    share: &BTreeMap<String, (f64, f64, i64)>,
    names: &BTreeMap<String, String>,
) -> Shares {
    let mut out = Shares::new();
    for (sid, (units, unattr, _turns)) in share {
        let o = out
            .entry(names.get(sid).unwrap_or(sid).clone())
            .or_insert((0.0, 0.0));
        o.0 += units;
        o.1 += unattr;
    }
    out
}

/// The raw `session_share` [`ShareCache::offer`] took, not yet folded.
struct Pending {
    /// The `now` it was computed at; it becomes the cache stamp.
    at: f64,
    /// The ledger generation and the hour of `at` it was computed for.
    key: (u64, i64),
    /// `{Claude session id: (units, unattributed units, turns)}`.
    share: BTreeMap<String, (f64, f64, i64)>,
}

/// The cache stamp, the cached map and the offered one.
struct State {
    at: f64,
    shares: Shares,
    pending: Option<Pending>,
}

/// Why: `token_shares` reads the ledger, but [`Movement`] asks for shares
/// while the views hold the ledger lock, so the closure cannot lock it.
/// What: the views call [`Self::offer`] with the ledger and the `now` they
/// already threaded; when the 60 s stamp is stale it takes the ledger's
/// raw 7-day `session_share` and holds it. [`Self::shares`] (the `shares`
/// closure, called only when the movement recomputes, as Python's) folds a
/// held share by the registry read at that call, caches it stamped with
/// the held `now`, and answers the cached map. A held share is retaken when
/// the ledger generation or the hour of `now` moved, so a promoted map is
/// the one Python would compute at that call.
/// Test: `share_cache_holds_for_sixty_seconds_of_the_threaded_now`,
/// `promotion_folds_by_the_registry_read_at_promotion`.
///
/// [`Movement`]: crate::tasks::track::annotate::Movement
pub(super) struct ShareCache {
    dir: Option<PathBuf>,
    state: Mutex<State>,
}

impl ShareCache {
    /// An empty cache over the registry at `dir` (stamp 0, as `_shares`).
    pub(super) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            state: Mutex::new(State {
                at: 0.0,
                shares: Shares::new(),
                pending: None,
            }),
        }
    }

    /// The `names` closure: the registry, read on every call as Python does.
    pub(super) fn names(&self) -> BTreeMap<String, String> {
        registry(self.dir.as_deref())
    }

    /// Holds `ledger`'s raw share at `now` when the stamp is 60 s old.
    pub(super) fn offer(&self, ledger: &TokenLedger, now: f64) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if now - s.at < SHARE_TTL_S {
            s.pending = None;
            return;
        }
        let key = (ledger.generation, (now / 3600.0).floor() as i64);
        if s.pending.as_ref().is_some_and(|p| p.key == key) {
            return;
        }
        s.pending = Some(Pending {
            at: now,
            key,
            share: ledger.session_share(SHARE_WINDOW_S, Some(now)),
        });
    }

    /// The `shares` closure: folds and caches a held share, then answers
    /// the cached map.
    pub(super) fn shares(&self) -> Shares {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = s.pending.take() {
            // #13676: fold at promotion, so the registry is read when the
            // oracle's `token_shares` reads it.
            s.at = p.at;
            s.shares = fold(&p.share, &self.names());
        }
        s.shares.clone()
    }
}

#[cfg(test)]
#[path = "shares_tests.rs"]
mod tests;
