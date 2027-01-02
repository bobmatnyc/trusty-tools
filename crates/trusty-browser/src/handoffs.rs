//! #14815: the holder of a lease on an attached page passes it, once, to one named session.
//!
//! Why: the Architect opens the page the owner attached, and a helper session
//! does the work there. The lease must move: never two holders, never another page.
//! What: [`OFFER`] gives the holder a code for the session `to`. The holder keeps
//! the lease, and may use it, until [`ACCEPT`] moves it. [`ACCEPT`] checks the
//! caller's processes as `panel_page` does, asks the browser for the attached
//! document and address, and then changes the owner, the token and the pin in one
//! step under the broker's lock ([`transfer`]); a failure before that step leaves
//! the holder's lease as it was, and a code that was not used. A code lives
//! [`CODE_VALID_SECS`] seconds, is kept as a hash and stands in no log. What the
//! receiver holds is the same [`Pin`] with `handed` set: the same ops, the same
//! 30 minutes from the owner's send, and no second handoff.
//! Lock order: the broker's `Inner`, the offers, the messages, the pins.
//! Test: `tests/panel_page/handoff.rs`; `handoffs_tests.rs`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::broker::Core;
use crate::entropy::token_urlsafe;
use crate::grants::{Grant, with};
use crate::leases::TTL;
use crate::pages::{self, Stop};
use crate::pages_ops::{Ran, Session, leased, opt_str, peer_of, send};
use crate::panel_open::{LINK_LOST, RESTARTED, WRONG_PROFILE, architect, is_session, with_next};
use crate::panel_pages::{CHANGED, IDLE, NOTICE, Page, Pin, TOKEN_PREFIX, ended};
use crate::pyjson::Json;
use crate::refusal::{Refusal, request_string};

/// The op that offers the lease; with a `browser_` prefix the tool, as for [`ACCEPT`].
pub(crate) const OFFER: &str = "handoff";
/// The worker command that drops what `page_dom` holds of a tab.
const DOM_STOP: &str = "page_dom_stop";
/// The op that takes it.
pub(crate) const ACCEPT: &str = "accept_handoff";

/// What the owner's panel says beside a page before the message goes: word for
/// word `RULE` of `extension/architect_page.js`.
///
/// Why: a page goes to a second session only if the owner was told of one. The
/// panel sends the text it shows with the message as `told`, so an extension
/// with other words, or none, allows no handoff.
/// Test: `the_sentence_is_the_one_the_panel_shows`,
/// `a_page_sent_without_the_sentence_is_not_handed_over` in `tests/panel_page/handoff_ends.rs`.
pub(crate) const SENTENCE: &str = "This gives the Architect, and one session it names, access to this page only, hidden content, field values such as passwords and the frames Trusty Browser can read included, for 30 minutes at most and not after it changes. Their other browser access stays as it is.";

/// Seconds from the offer in which the code can be used; the giver's lease is held as long.
/// Not the life of any lease in use: see [`HANDED_LEASE_IDLE_SECS`].
pub(crate) const CODE_VALID_SECS: f64 = 300.0;
/// Seconds a handed-over lease lives past its last use, and the one place that says so.
/// They run on both clocks: the wall clock counts while the Mac sleeps
/// ([`crate::panel_pages::Pages::entries`]), the lease clock when the wall clock was changed.
///
/// Why: longer than [`TTL`], since the receiver cannot open the page again after
/// its lease ended. It never outlives the 30 minutes from the owner's send.
/// Test: `a_handed_over_lease_ends_after_its_idle_time`,
/// `the_thirty_minutes_end_before_the_idle_time` in `handoffs_tests.rs`.
pub(crate) const HANDED_LEASE_IDLE_SECS: f64 = 300.0;
/// Codes kept, used ones included; the oldest is forgotten first.
const KEPT: usize = 64;
/// Longest session name.
const MAX_NAME: usize = 64;

/// The lease is an ordinary one.
const NOT_ATTACHED: &str = "NotAttachedPage";
/// The lease was itself handed over, or this message's page was.
pub(crate) const HANDED_OVER: &str = "PageHandedOver";
/// `to` is the caller's own session.
const TO_SELF: &str = "HandoffToSelf";
/// No such code: a wrong one, or one from before this broker's start.
const UNKNOWN: &str = "HandoffUnknown";
/// The caller is not a child of the session the code is for.
const NOT_NAMED: &str = "NotNamedSession";
/// The code took the lease already.
const USED: &str = "HandoffUsed";
/// The holder offered the lease again, which ends the earlier code.
const REPLACED: &str = "HandoffReplaced";
/// The code is too old.
const EXPIRED: &str = "HandoffExpired";
/// The holder's connection closed.
const GIVER_GONE: &str = "HandoffGiverGone";
/// The holder released the lease or let it expire, or the browser's connection was lost.
const LEASE_ENDED: &str = "HandoffLeaseEnded";
/// The holder's own op still runs.
const BUSY: &str = "HandoffBusy";
/// The receiver released its lease.
const RELEASED: &str = "HandoffReleased";
/// The receiver's lease is gone for another reason: it left, or the browser's connection was lost.
const OVER: &str = "HandoffEnded";
/// The owner's panel did not show [`SENTENCE`] when the message was sent.
const NOT_SHOWN: &str = "HandoffNotShown";
/// The `next` step of [`NOT_SHOWN`].
const SHOW_NEXT: &str = "The panel did not tell the owner that a second session can get this page; its extension is older than this broker. The page stays yours. To hand it over, ask the owner to reload the Trusty Browser extension and attach the page to a new message";

/// The `next` step of a code that gives nothing.
const NEW_CODE: &str = "Nothing was handed over by this call. Ask the session that gave the code for a new one; it needs its lease on the page, and it can only pass the page on once";

/// One offered lease.
struct Offer {
    /// The hash of the code; the code itself is only in the holder's reply.
    code: [u8; 32],
    /// The session that may take it, and the one that offered it.
    to: String,
    from: String,
    /// The holder's connection and lease.
    session: u64,
    token: String,
    row_id: String,
    profile: String,
    /// When it was offered (wall clock: it runs on while the Mac sleeps).
    made: f64,
    /// Why it gives nothing any more.
    spent: Option<&'static str>,
}

impl Offer {
    /// The refusal of a code that was used, replaced or is too old at `now`.
    fn over(&self, now: f64) -> Option<Refusal> {
        let old = !(0.0..CODE_VALID_SECS).contains(&(now - self.made));
        let code = self.spent.or(old.then_some(EXPIRED))?;
        Some(Refusal::new(code).with("next", NEW_CODE))
    }
}

/// The offers of this broker run; in memory only.
#[derive(Default)]
pub(crate) struct Offers(Mutex<VecDeque<Offer>>);

impl Offers {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Offer>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `offer` and end an earlier one of the same lease.
    fn keep(&self, offer: Offer) {
        let mut all = self.lock();
        for o in all.iter_mut().filter(|o| o.token == offer.token) {
            o.spent.get_or_insert(REPLACED);
        }
        all.push_back(offer);
        while all.len() > KEPT {
            all.pop_front();
        }
    }
}

fn hash(code: &str) -> [u8; 32] {
    Sha256::digest(code.as_bytes()).into()
}

/// Whether `name` can be a session's: it goes to the audit log and the owner's
/// panel, so it is one short word without white space.
fn is_name(name: &str) -> bool {
    let known = |b: u8| b.is_ascii_alphanumeric() || b"._@:/+-".contains(&b);
    (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(known)
}

/// The refusal that the page went to the session `to`.
pub(crate) fn handed_over(to: &str) -> Refusal {
    Refusal::new(HANDED_OVER).with("session", to).with(
        "next",
        "The page was handed over, which is done once. To work on it again, ask the owner to attach the page to a new message",
    )
}

/// The audit line of an offer or a transfer: both sessions and the tab, no code and no page data.
fn record(core: &Core, grant: &Grant, offer: &Offer, tab: i64, what: &str) -> Result<(), Refusal> {
    let extra = vec![
        ("outcome", Some(Json::from(what))),
        ("tab", Some(Json::Int(tab))),
        ("from_session", Some(Json::from(offer.from.as_str()))),
        ("to_session", Some(Json::from(offer.to.as_str()))),
    ];
    core.record("handoff", &with(grant.fields(), extra))
}

/// Run [`OFFER`] or [`ACCEPT`]; `None` for any other op.
pub(crate) async fn route(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    op: &str,
    request: &Json,
) -> Option<Result<Ran, Stop>> {
    match op {
        OFFER => Some(offer(core, session, grant, request).map_err(Stop::from)),
        ACCEPT => Some(accept(core, session, grant, request).await),
        _ => None,
    }
}

/// Make a code with which the session `to` can take the caller's lease.
///
/// What: the caller keeps the lease, which is held for [`CODE_VALID_SECS`] also without
/// use. The tab is not asked: [`accept`] checks it. Nothing is offered when the
/// audit line could not be written.
/// Test: `an_offer_is_refused_by_name`, `a_new_code_ends_the_earlier_one`
/// in `tests/panel_page/handoff.rs`.
fn offer(core: &Core, session: &Session, grant: &Grant, request: &Json) -> Result<Ran, Refusal> {
    let to = request_string(request, "to")?;
    if !is_name(to) {
        return Err(Refusal::new("InvalidRequest").with("field", "to"));
    }
    let lease = leased(core, session, grant, request)?;
    let Some(pin) = lease.pin else {
        let next = "Only a lease from browser_panel_page can be handed over; another session takes an ordinary tab with browser_select after browser_release";
        return Err(Refusal::new(NOT_ATTACHED)
            .with("tab", lease.tab)
            .with("next", next));
    };
    if pin.handed {
        return Err(Refusal::new(HANDED_OVER).with("tab", lease.tab).with(
            "next",
            "This lease was handed to this session, which cannot pass it on",
        ));
    }
    if !core.pages.told(&pin.row_id, core.wall_clock.now()) {
        return Err(Refusal::new(NOT_SHOWN)
            .with("tab", lease.tab)
            .with("next", SHOW_NEXT));
    }
    let from = architect(core, session)?;
    if is_session(session.pid, to, &core.processes) {
        return Err(Refusal::new(TO_SELF).with("tab", lease.tab));
    }
    let code = token_urlsafe(&*core.entropy, 24);
    let offer = Offer {
        code: hash(&code),
        to: to.to_owned(),
        from,
        session: session.id,
        token: lease.token.clone(),
        row_id: pin.row_id,
        profile: grant.route.profile.clone(),
        made: core.wall_clock.now(),
        spent: None,
    };
    record(core, grant, &offer, lease.tab, "offered")?;
    core.pages.offers.keep(offer);
    let until = core.lease_clock.now() + CODE_VALID_SECS;
    core.lock()
        .with_claim(&lease.token, |c| c.deadline = c.deadline.max(until));
    let reply = Json::object([
        ("ok", Json::Bool(true)),
        ("code", Json::from(code)),
        ("session", Json::from(to)),
        ("tab", Json::Int(lease.tab)),
        ("expires_in_s", Json::Int(CODE_VALID_SECS as i64)),
        (
            "next",
            Json::from(
                "Give the code to that session alone; it calls browser_accept_handoff with it. Until then the lease stays yours, and your own op must not run while it is taken. Afterwards your lease no longer works",
            ),
        ),
    ]);
    Ok((reply, Some(lease.tab), None))
}

/// What [`ready`] found: the page to ask the browser for.
struct Ready {
    row_id: String,
    page: Page,
}

impl Ready {
    fn pin(&self, handed: bool) -> Pin {
        Pin {
            row_id: self.row_id.clone(),
            document: self.page.document.clone(),
            url: self.page.url.clone(),
            handed,
        }
    }
}

/// The checks of a code that need no answer of the browser, each refused by its own name.
///
/// What: a caller that is not the named session hears that first, and nothing of
/// the code's state; its try uses up nothing.
fn ready(core: &Core, session: &Session, grant: &Grant, code: &[u8; 32]) -> Result<Ready, Refusal> {
    let peer = peer_of(core, grant)?;
    let now = core.wall_clock.now();
    let unknown = || Refusal::new(UNKNOWN).with("next", NEW_CODE);
    let (to, over, row_id, profile) = {
        let offers = core.pages.offers.lock();
        let found = offers.iter().find(|o| &o.code == code);
        let o = found.ok_or_else(unknown)?;
        let (to, row, profile) = (o.to.clone(), o.row_id.clone(), o.profile.clone());
        (to, o.over(now), row, profile)
    };
    if !is_session(session.pid, &to, &core.processes) {
        return Err(Refusal::new(NOT_NAMED));
    }
    if let Some(over) = over {
        return Err(over);
    }
    if profile != grant.route.profile {
        return Err(Refusal::new(WRONG_PROFILE).with("profile", profile));
    }
    let mut entries = core.pages.entries(now);
    let entry = entries.iter_mut().find(|e| e.row_id == row_id);
    let entry = entry.ok_or_else(|| ended(LINK_LOST))?;
    if let Some(over) = entry.over() {
        return Err(over);
    }
    if entry.incarnation != peer.incarnation {
        entry.end(RESTARTED);
        return Err(ended(RESTARTED));
    }
    let page = entry.page.clone().ok_or_else(|| ended(LINK_LOST))?;
    if grant.scope == "tab" && Some(page.tab) != grant.tab {
        return Err(Refusal::new("OutOfScope").with("tab", page.tab));
    }
    Ok(Ready { row_id, page })
}

/// Take the lease the code stands for.
///
/// Why: see the module doc. What: [`holder`] first, so a code without a lease
/// behind it never asks the browser. The probe names the page as every op on the
/// lease does; a worker that answers for another document is not believed. Headers
/// another session set in the tab are cleared before the lease moves, as
/// `browser_select` does. The reply is `panel_page`'s, with `from`.
/// Test: `the_named_session_takes_the_lease_once`,
/// `a_page_that_is_gone_is_not_handed_over`.
async fn accept(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    request: &Json,
) -> Result<Ran, Stop> {
    let code = hash(request_string(request, "code")?);
    let ready = ready(core, session, grant, &code)?;
    let (tab, pin) = (ready.page.tab, ready.pin(true));
    let peer = peer_of(core, grant)?;
    holder(core, &peer.generation, tab, &code)?;
    // No lease key: the lease is the giver's, whose own ops mark it busy.
    let args = vec![("tab", Json::Int(tab)), pin.arg()];
    let probed = send(core, grant, None, &peer, "page_tab", args)
        .await
        .and_then(|seen| pages::shaped(&seen, pages::PROBE))
        .and_then(|seen| {
            if seen.get("access") != Some(&Json::Bool(true)) {
                let denied = Refusal::new("PermissionNeeded").with("tab", tab);
                Err(crate::refusal::with_access_next(denied))
            } else if opt_str(seen.get("document")).as_ref() != Some(&pin.document) {
                Err(Refusal::new(CHANGED).with("tab", tab))
            } else {
                Ok(seen)
            }
        });
    let seen = match probed {
        Ok(seen) => seen,
        Err(exc) => {
            let over = core.pages.saw(&pin.row_id, &exc, core.wall_clock.now());
            if over {
                let_go(core, &pin.row_id);
            }
            return Err(if over { with_next(exc) } else { exc }.into());
        }
    };
    crate::headers_op::take_over(core, session, &peer.generation, tab).await?;
    let origin = opt_str(seen.get("origin"));
    let (lease, from) = transfer(
        core,
        session,
        grant,
        &peer.generation,
        tab,
        &code,
        pin,
        origin,
    )?;
    // The giver's held page_dom read goes, also one still being made, before anybody has the new
    // token. The worker answers this on any page; without a worker nothing is held.
    // No answer changes nothing here: the read can then stay in the worker for up to 60 seconds,
    // and the giver cannot reach it, because its lease is gone.
    let _ = send(
        core,
        grant,
        None,
        &peer,
        DOM_STOP,
        vec![("tab", Json::Int(tab))],
    )
    .await;
    crate::marks::show(core, session, &peer, tab); // #12983
    let page = ready.page;
    let words = Json::object([
        ("origin", Json::from(page.origin)),
        ("url", Json::from(page.url)),
        ("title", Json::from(page.title)),
    ]);
    let reply = Json::object([
        ("ok", Json::Bool(true)),
        ("lease", Json::from(lease)),
        ("tab", Json::Int(tab)),
        ("document", Json::from(page.document)),
        ("from", Json::from(from)),
        ("notice", Json::from(NOTICE)),
        ("untrusted_page_output", words),
    ]);
    Ok((reply, Some(tab), None))
}

/// The giver still holds the lease behind `code`, and no op of it runs.
fn holder(core: &Core, generation: &str, tab: i64, code: &[u8; 32]) -> Result<(), Refusal> {
    let mut inner = core.lock();
    let offers = core.pages.offers.lock();
    let offer = offers.iter().find(|o| &o.code == code);
    let offer = offer.ok_or_else(|| Refusal::new(UNKNOWN).with("next", NEW_CODE))?;
    held(core, &mut inner, offer, generation, tab)
}

fn held(
    core: &Core,
    inner: &mut crate::broker::Inner,
    offer: &Offer,
    generation: &str,
    tab: i64,
) -> Result<(), Refusal> {
    let claim = inner.active(generation, tab, core.lease_clock.now());
    match claim.filter(|c| c.token == offer.token).map(|c| c.busy) {
        Some(false) => Ok(()),
        Some(true) => Err(Refusal::new(BUSY)
            .with("tab", tab)
            .with("retryable", true)
            .with("next", "The session that gave the code still works on the page. Call browser_accept_handoff again with the same code")),
        None => {
            let here = inner.sessions.iter().any(|s| s.id == offer.session);
            let code = if here { LEASE_ENDED } else { GIVER_GONE };
            Err(Refusal::new(code).with("tab", tab).with("next", NEW_CODE))
        }
    }
}

/// Move the lease to `session`: the one step in which it changes hands.
///
/// Why: at no moment may both sessions hold it, or an error leave it usable.
/// What: under the broker's lock it checks the code, the grant, the giver's lease
/// and the link once more, since all can end while the browser answers. Then it
/// writes the audit line, and refuses without it. Only after that it changes the
/// owner and the token of the lease and replaces its pin; none of this can fail.
/// The giver's token is then unknown, and an op of it that had begun is stopped by [`begin`].
/// Test: `a_link_that_ends_during_the_accept_gives_no_lease`,
/// `an_unwritten_audit_line_hands_nothing_over`.
#[allow(clippy::too_many_arguments)]
fn transfer(
    core: &Core,
    session: &Session,
    grant: &Grant,
    generation: &str,
    tab: i64,
    code: &[u8; 32],
    pin: Pin,
    origin: Option<String>,
) -> Result<(String, String), Refusal> {
    let mut inner = core.lock();
    let mut offers = core.pages.offers.lock();
    let now = core.wall_clock.now();
    let offer = offers.iter_mut().find(|o| &o.code == code);
    let offer = offer.ok_or_else(|| Refusal::new(UNKNOWN).with("next", NEW_CODE))?;
    if let Some(over) = offer.over(now) {
        return Err(over);
    }
    let live = inner.grant(&grant.ident).filter(|g| g.active);
    if live.is_none_or(|g| g.generation.as_deref() != Some(generation)) {
        return Err(Refusal::new("BrowserDisconnected"));
    }
    held(core, &mut inner, offer, generation, tab)?;
    let mut entries = core.pages.entries(now);
    let entry = entries.iter_mut().find(|e| e.row_id == pin.row_id);
    let entry = entry.ok_or_else(|| ended(LINK_LOST))?;
    if let Some(over) = entry.over() {
        return Err(over.with("tab", tab));
    }
    record(core, grant, offer, tab, "accepted")?;
    offer.spent = Some(USED);
    entry.handed = Some(offer.to.clone());
    entry.used = now;
    entry.refused = None;
    let token = format!("{TOKEN_PREFIX}{}", token_urlsafe(&*core.entropy, 24));
    let kept = inner.claims.iter().filter(|c| c.token != offer.token);
    let kept: Vec<_> = kept.map(|c| c.token.clone()).collect();
    let document = pin.document.clone();
    core.pages.fix(&token, pin, &kept);
    let deadline = core.lease_clock.now() + HANDED_LEASE_IDLE_SECS;
    inner.with_claim(&offer.token, |c| {
        c.owner.clone_from(&session.owner);
        c.owner_session = session.id;
        c.token.clone_from(&token);
        c.deadline = deadline;
        c.document = Some(document);
        c.origin = origin;
    });
    Ok((token, offer.from.clone()))
}

/// Mark the lease fixed to `pin` as in use, or refuse: another session has the page by now.
///
/// Why: an op of the giver that was admitted before the transfer, or that sends
/// several commands, must not act after it. What: the check and the mark are one
/// step, and [`transfer`] refuses a lease in use. A command is a use: the idle time
/// of a handed-over lease starts anew, unless it was over. A lost browser connection is not
/// judged here: the command itself then names it.
/// Test: `a_command_of_the_giver_after_the_transfer_is_not_sent` in `handoffs_tests.rs`.
pub(crate) fn begin(core: &Core, generation: &str, tab: i64, pin: &Pin) -> Result<(), Refusal> {
    let mut inner = core.lock();
    if !inner.peers.iter().any(|p| p.generation == generation) {
        return Ok(());
    }
    let mut claims = inner.claims.iter_mut();
    let claim = claims.find(|c| c.generation == generation && c.tab == tab);
    match claim.filter(|c| core.pages.pin_of(&c.token).as_ref() == Some(pin)) {
        Some(claim) => {
            let used = core.pages.used(Some(pin), core.wall_clock.now());
            let idle = used.map_err(|over| over.with("tab", tab))?;
            if pin.handed {
                claim.deadline = claim.deadline.max(core.lease_clock.now() + idle);
            }
            claim.busy = true;
            Ok(())
        }
        None => Err(Refusal::new("StaleLease").with("tab", tab)),
    }
}

/// The link of `row_id` ended: its lease only names that now, so it holds the tab [`TTL`] at most.
pub(crate) fn let_go(core: &Core, row_id: &str) {
    let until = core.lease_clock.now() + TTL;
    let mut inner = core.lock();
    for claim in &mut inner.claims {
        if core.pages.row_of(&claim.token).as_deref() == Some(row_id) {
            claim.deadline = claim.deadline.min(until);
        }
    }
}

/// The receiver gives the lease back: the panel can say that it is done with the page.
pub(crate) fn released(core: &Core, pin: Option<&Pin>) {
    let Some(pin) = pin.filter(|p| p.handed) else {
        return;
    };
    let mut entries = core.pages.entries(core.wall_clock.now());
    if let Some(entry) = entries.iter_mut().find(|e| e.row_id == pin.row_id) {
        entry.end(RELEASED);
    }
}

/// Bring the link and the lease of every handed-over page together.
///
/// Why: nobody can open such a page again, and the panel must not say that a
/// session holds it, nor give a wrong reason for the end.
/// What: a lease whose idle time is over on either clock goes, and its link ends
/// as [`IDLE`]. A link without a lease ends as `BrowserRestarted` when another
/// run of the browser is connected, else under the neutral [`OVER`]. A reason
/// that stands already stays.
/// Test: `the_panel_follows_who_holds_the_page`, `the_panel_hears_why_the_receiver_lost_the_page`.
pub(crate) fn settle(core: &Core) {
    let now = core.lease_clock.now();
    let mut inner = core.lock();
    let mut entries = core.pages.entries(core.wall_clock.now());
    for entry in entries.iter_mut().filter(|e| e.handed.is_some()) {
        let row = Some(&entry.row_id);
        let claim = inner
            .claims
            .iter()
            .find(|c| core.pages.row_of(&c.token).as_ref() == row);
        match claim {
            Some(c) if !c.busy && (c.deadline <= now || entry.ended == Some(IDLE)) => {
                let token = c.token.clone();
                inner.drop_claim(&token);
                entry.end(IDLE);
            }
            Some(_) => {}
            None => {
                let peer = inner.peer(&entry.profile);
                let other = peer.is_some_and(|p| p.incarnation != entry.incarnation);
                entry.end(if other { RESTARTED } else { OVER });
            }
        }
    }
}

#[cfg(test)]
#[path = "handoffs_tests.rs"]
mod tests;
