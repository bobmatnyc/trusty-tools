//! Tabs an ended session opened and left open: the broker's orphan list (#12716).
//!
//! Why: an agent's session ends without closing every tab it opened, and its
//! owner token never returns, so no later session can tell those tabs from the
//! user's. Closing them at session end would destroy a page the user may be
//! reading, so the broker only remembers them and `browser_tabs` names them.
//! What: [`record`] adds a session's `opened` tabs to `Inner.orphans` at
//! session end and closes none; [`marked`] prunes the list against a live
//! `page_tabs` result and the connected workers' generations, then adds
//! `"orphaned": true` to the listed entries it still holds. The list is in
//! memory only: a broker restart loses it, as a browser restart loses the tab ids.
//! [`close`] (`close_orphans`, #12977) closes the caller's orphans that no
//! session leases, and drops an entry only when the worker confirms the close.
//! Headers another session set on such a tab are cleared before its close (#14102).
//! Test: `a_detached_sessions_opened_tab_is_listed_orphaned`,
//! `an_orphan_the_worker_no_longer_lists_is_pruned`,
//! `close_orphans_closes_every_orphan_and_reports_them` in `tests/parity_pages.rs`;
//! `prune_drops_closed_tabs_and_ended_generations` in this file.

use std::sync::Arc;

use crate::broker::{Core, Inner};
use crate::entropy::token_urlsafe;
use crate::grants::Grant;
use crate::leases::JOURNAL_LIMIT;
use crate::pages::{self, Stop};
use crate::pages_capture::{journal, opener_key, tab_scope};
use crate::pages_ops::{Ran, Session, claim_for, peer_of, send};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// Ids one `close_orphans` `tabs` list may name.
pub const MAX_TABS: usize = 100;
/// Skip reason of a listed id that is not an orphan of the caller's profile.
const NOT_ORPHANED: &str = "NotOrphaned";
/// Skip reason of an orphan some session leases.
const LEASED: &str = "TabClaimed";
/// Skip reason of an orphan the call had no time left for.
const TIME_LIMIT: &str = "TimeLimit";
/// Seconds after which [`close`] starts no further close, so it answers within
/// the agent's own wait (`mcp_session::TAKEOVER_TIMEOUT`, #14102).
pub(crate) const CLOSE_BUDGET: f64 = 60.0;

/// A tab an ended session opened: worker generation and Chrome tab id.
pub(crate) type Orphan = (String, i64);

/// Record the tabs an ending session opened; no tab closes.
///
/// `opened` is keyed by `opener_key`; each tab is recorded under the generation of
/// the connected worker with that key. A tab with no such worker is not recorded,
/// as [`prune`] would drop it (#13361).
/// Test: `a_session_end_closes_no_tab`, `a_selected_user_tab_is_never_orphaned`
/// in `tests/parity_pages.rs`.
pub(crate) fn record(inner: &mut Inner, opened: &[(String, i64)]) {
    for (key, tab) in opened {
        let peer = inner.peers.iter().find(|p| opener_key(p) == *key);
        let Some(orphan) = peer.map(|p| (p.generation.clone(), *tab)) else {
            continue;
        };
        if !inner.orphans.contains(&orphan) {
            inner.orphans.push(orphan);
        }
    }
}

/// Keep an orphan only while its worker is connected and, for `generation`,
/// while `live` still lists its tab.
///
/// Test: `prune_drops_closed_tabs_and_ended_generations`.
fn prune(orphans: &mut Vec<Orphan>, connected: &[String], generation: &str, live: &[i64]) {
    orphans.retain(|(g, t)| connected.contains(g) && (g != generation || live.contains(t)));
}

/// The `browser_tabs` entries with `"orphaned": true` on each recorded orphan
/// of `generation`; `entries` is the whole `page_tabs` list the worker sent.
///
/// Why: a later session must see which tabs an ended agent left behind without
/// any change to the other entries (#12716).
/// What: prunes `Inner.orphans` (see [`prune`]), then marks the matching
/// entries of `tabs`; every other entry is returned unchanged. Called only
/// after `page_tabs` answered, so a failed listing leaves the list untouched.
/// Test: `a_detached_sessions_opened_tab_is_listed_orphaned`,
/// `an_orphan_the_worker_no_longer_lists_is_pruned`,
/// `lease_expiry_with_the_session_alive_orphans_no_tab` in `tests/parity_pages.rs`.
pub(crate) fn marked(
    core: &Core,
    generation: &str,
    entries: &[Json],
    tabs: Vec<Json>,
) -> Vec<Json> {
    let tab_of = |e: &Json| match e.get("tab") {
        Some(Json::Int(t)) => Some(*t),
        _ => None,
    };
    let live: Vec<i64> = entries.iter().filter_map(tab_of).collect();
    let orphaned: Vec<i64> = {
        let mut inner = core.lock();
        let connected: Vec<String> = inner.peers.iter().map(|p| p.generation.clone()).collect();
        prune(&mut inner.orphans, &connected, generation, &live);
        inner
            .orphans
            .iter()
            .filter(|(g, _)| g == generation)
            .map(|(_, t)| *t)
            .collect()
    };
    tabs.into_iter()
        .map(|mut e| {
            if tab_of(&e).is_some_and(|t| orphaned.contains(&t)) {
                e.insert("orphaned", Json::Bool(true));
            }
            e
        })
        .collect()
}

/// `close_orphans`' `tabs`: absent, `null`, or at most [`MAX_TABS`] non-negative ids.
///
/// Test: `close_orphans_closes_only_listed_orphans`.
pub(crate) fn validate(request: &Json) -> Result<(), Refusal> {
    let id = |t: &Json| matches!(t, Json::Int(t) if *t >= 0);
    match request.get("tabs") {
        None | Some(Json::Null) => Ok(()),
        Some(Json::Array(ids)) if ids.len() <= MAX_TABS && ids.iter().all(id) => Ok(()),
        Some(_) => Err(Refusal::new("InvalidRequest")),
    }
}

/// A busy claim on a tab without a lease while its close is in flight:
/// [`close`] on an orphan, `close_tab` on a tab whose lease ended.
///
/// Why: the claim must end on every path, a cancelled call included, or the
/// tab stays claimed for good: a busy claim never expires (#12977).
/// What: dropping it drops the claim with its token. Never dropped under `core.lock()`.
/// Test: `close_orphans_leaves_no_claim_behind`.
pub(crate) struct Held<'a> {
    core: &'a Core,
    token: String,
}

impl<'a> Held<'a> {
    /// Claim `tab`, which `inner` shows without a live lease, for `session`.
    pub(crate) fn new(
        core: &'a Core,
        inner: &mut Inner,
        session: &Session,
        (generation, tab): (&str, i64),
        now: f64,
    ) -> Held<'a> {
        let token = token_urlsafe(&*core.entropy, 24);
        let mut claim = claim_for(session, generation, tab, token.clone(), now);
        claim.busy = true;
        inner.claims.push(claim);
        Held { core, token }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.core.lock().drop_claim(&self.token);
    }
}

/// Claim orphan `tab` of `generation` for `session`, or the reason it is skipped.
///
/// Why: between the lease check and the close no other session may lease the
/// tab, and a leased tab never closes (#12977).
/// What: under one lock: a tab not in `Inner.orphans` for `generation` is
/// [`NOT_ORPHANED`]; a tab with a live lease of any session is [`LEASED`];
/// otherwise a busy claim owned by `session` is pushed, so `select` answers
/// `TabClaimed` until the returned [`Held`] drops.
/// Test: `close_orphans_never_closes_a_tab_another_session_leases`,
/// `close_orphans_closes_only_listed_orphans`,
/// `close_orphans_refuses_a_lease_while_the_close_is_in_flight`.
fn hold<'a>(
    core: &'a Core,
    session: &Session,
    generation: &str,
    tab: i64,
) -> Result<Held<'a>, &'static str> {
    let now = core.lease_clock.now();
    let mut inner = core.lock();
    if !inner
        .orphans
        .iter()
        .any(|(g, t)| g == generation && *t == tab)
    {
        return Err(NOT_ORPHANED);
    }
    // #12977: a live lease, the caller's own included, keeps the tab open.
    if inner.active(generation, tab, now).is_some() {
        return Err(LEASED);
    }
    Ok(Held::new(core, &mut inner, session, (generation, tab), now))
}

/// `Ok` only for a worker reply that confirms the close; else the skip reason.
///
/// Test: `close_orphans_keeps_an_orphan_the_worker_refused`,
/// `close_orphans_treats_closed_false_as_not_closed`.
fn confirmed(sent: Result<Json, Refusal>) -> Result<(), String> {
    let raw = sent.map_err(|r| r.code)?;
    match pages::shaped(&raw, pages::CLOSED) {
        // #12977: the extension answers TabNotFound for a tab still open; only `closed: true` counts.
        Ok(seen) if seen.get("closed") == Some(&Json::Bool(true)) => Ok(()),
        _ => Err("BrowserRefused".to_owned()),
    }
}

/// The ids `close` considers: the deduplicated `tabs` list, else every orphan of `generation`.
fn wanted(core: &Core, generation: &str, request: &Json) -> Vec<i64> {
    let Some(Json::Array(ids)) = request.get("tabs") else {
        let inner = core.lock();
        let mine = inner.orphans.iter().filter(|(g, _)| g == generation);
        return mine.map(|(_, t)| *t).collect();
    };
    let mut out: Vec<i64> = Vec::new();
    for id in ids {
        if let Json::Int(t) = id
            && !out.contains(t)
        {
            out.push(*t);
        }
    }
    out
}

/// Close the caller's orphaned tabs that no session leases (`close_orphans`, #12977).
///
/// Why: a tab an ended session opened stays open until the owner closes it by
/// hand; `browser_close_tab` closes only a tab the caller opened (#12977).
/// What: refuses a tab-scope grant `OutOfScope` and a gone worker
/// `BrowserDisconnected`. Considers the `tabs` ids, else every orphan of the
/// caller's connected worker; each one is claimed by [`hold`] or skipped with
/// its reason, then closed with `page_close_tab`. Only a `closed: true` reply
/// drops the orphan and lists it in `closed`; any other answer leaves it listed
/// and adds `{tab, reason}` to `skipped`. A worker that leaves mid-call ends the
/// call `BrowserDisconnected`, and headers that would not clear end it
/// `HeadersFailed`. After [`CLOSE_BUDGET`] the rest is skipped. The reply, and a refusal once a close was sent, is journaled under `request_id`, so a retry closes nothing twice.
/// Test: `close_orphans_closes_every_orphan_and_reports_them`,
/// `close_orphans_never_closes_a_tab_another_session_leases`,
/// `close_orphans_keeps_an_orphan_the_worker_refused`,
/// `close_orphans_closes_only_listed_orphans`, `close_orphans_leaves_no_claim_behind`,
/// `close_orphans_skips_what_it_has_no_time_for` in `tests/parity_pages.rs`; `close_orphans_refuses_a_tab_scope_grant` below.
pub(crate) async fn close(
    core: &Arc<Core>,
    session: &mut Session,
    grant: &Grant,
    request: &Json,
) -> Result<Ran, Stop> {
    tab_scope(grant, None)?;
    if session.journal.len() >= JOURNAL_LIMIT {
        return Err(Refusal::new("SessionFull").into());
    }
    let peer = peer_of(core, grant)?;
    let generation = peer.generation.clone();
    let (mut closed, mut skipped, mut sent) = (Vec::new(), Vec::new(), false);
    let started = core.lease_clock.now();
    for tab in wanted(core, &generation, request) {
        let skip =
            |reason: &str| Json::object([("tab", Json::Int(tab)), ("reason", Json::from(reason))]);
        if core.lease_clock.now() - started >= CLOSE_BUDGET {
            skipped.push(skip(TIME_LIMIT));
            continue;
        }
        if !peer_of(core, grant).is_ok_and(|p| Arc::ptr_eq(&p, &peer)) {
            // #12977: a worker gone mid-call ends the call; every unclosed orphan stays listed.
            let gone = Refusal::new("BrowserDisconnected");
            if sent {
                journal(session, request, &gone.response())?;
            }
            return Err(gone.into());
        }
        let held = match hold(core, session, &generation, tab) {
            Ok(held) => held,
            Err(reason) => {
                skipped.push(skip(reason));
                continue;
            }
        };
        // #14102: a tab another session set headers on closes only without them.
        let taken = crate::headers_op::take_over(core, session, &generation, tab).await;
        if let Err(uncleared) = taken {
            if sent {
                journal(session, request, &uncleared.response())?;
            }
            return Err(uncleared.into());
        }
        sent = true;
        let args = vec![("tab", Json::Int(tab))];
        match confirmed(send(core, grant, None, &peer, "page_close_tab", args).await) {
            Ok(()) => {
                let mut inner = core.lock();
                inner
                    .orphans
                    .retain(|(g, t)| !(*g == generation && *t == tab));
                closed.push(Json::Int(tab));
            }
            Err(reason) => skipped.push(skip(&reason)),
        }
        drop(held);
    }
    let reply = Json::object([
        ("ok", Json::Bool(true)),
        ("closed", Json::Array(closed)),
        ("skipped", Json::Array(skipped)),
    ]);
    journal(session, request, &reply)?;
    Ok((reply, None, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orphan(g: &str, t: i64) -> Orphan {
        (g.to_owned(), t)
    }

    /// A tab the worker no longer lists, and every tab of a generation no
    /// connected worker carries (a browser restart), leave the list.
    #[test]
    fn prune_drops_closed_tabs_and_ended_generations() {
        let mut orphans = vec![
            orphan("g1", 12),
            orphan("g1", 13),
            orphan("g0", 12),
            orphan("g2", 5),
        ];
        let connected = ["g1".to_owned(), "g2".to_owned()];
        prune(&mut orphans, &connected, "g1", &[7, 13]);
        assert_eq!(orphans, vec![orphan("g1", 13), orphan("g2", 5)]);
        prune(&mut orphans, &["g3".to_owned()], "g3", &[13, 5]);
        assert!(orphans.is_empty(), "{orphans:?}");
    }

    /// #12977: a tab-scope grant is refused `OutOfScope` before any lookup; the
    /// orphan list and the claims are untouched. No integration path mints a tab
    /// grant, so this drives [`close`] directly.
    #[tokio::test]
    async fn close_orphans_refuses_a_tab_scope_grant() {
        use std::os::unix::fs::PermissionsExt;

        use crate::broker::{Broker, BrokerOptions};
        use crate::pairing::Route;
        use crate::vault::MemoryKeyStore;

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        let options = BrokerOptions::new(dir.path(), Box::new(MemoryKeyStore::new()));
        let broker = Broker::start(options).expect("start");
        let core = Arc::clone(broker.core());
        core.lock().orphans.push(orphan("gen", 5));
        let route = Route {
            profile: "p".into(),
            email: "a@example.com".into(),
            workflow: None,
            url: None,
            account: None,
            browser_key: "k".into(),
            ticket: None,
        };
        let grant = Grant {
            ident: "g-0123456789ab".into(),
            scope: "tab".into(),
            route,
            tab: Some(5),
            generation: Some("gen".into()),
            active: true,
            sessions: Vec::new(),
            last_used: 0.0,
            reason: None,
            incarnation: None,
            away: false,
        };
        let mut session = Session {
            id: 1,
            owner: "o".into(),
            grant: grant.ident.clone(),
            journal: Default::default(),
            captures: Vec::new(),
            opened: Vec::new(),
            pid: None,
        };
        let request = Json::object([
            ("op", Json::from("close_orphans")),
            ("request_id", Json::from("r1")),
            ("tabs", Json::Null),
        ]);
        let got = close(&core, &mut session, &grant, &request).await;
        let want = Refusal::new("OutOfScope").with("tab", 5);
        assert_eq!(got.err(), Some(Stop::Refused(want)));
        assert_eq!(core.lock().orphans, vec![orphan("gen", 5)]);
        assert!(core.lock().claims.is_empty());
        assert!(session.journal.is_empty());
        broker.close().await;
    }
}
