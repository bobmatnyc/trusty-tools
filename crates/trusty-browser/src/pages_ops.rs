//! Running a validated page op (`Pages.run`, `send`, `leased`, `switch`).
//!
//! Why: every op must stay inside its grant and lease whatever the worker
//! does, and no mutating op may run twice: a journaled `request_id` answers
//! before the lease is checked (#11239), so an `OutcomeUnknown` that dropped
//! the lease still never repeats.
//! What: [`run`] dispatches one op; [`send`] is one worker command with the
//! contract's lease and grant fate on refusal; `pages_select.rs` takes or
//! renews a lease; [`switch`] focuses the leased tab on a profile grant.
//! Claim state lives in `Inner.claims` and is changed only between awaits.
//! Test: `page_ops_replay_byte_identically` in `tests/parity_pages.rs`;
//! `an_idle_lease_expires_and_a_busy_one_does_not` in `src/leases.rs`.

use std::sync::Arc;

use crate::broker::{Claim, Core};
use crate::grants::Grant;
use crate::leases::{JOURNAL_LIMIT, Journal, TTL};
use crate::pages::{self, HISTORY, Shape, Stop};
use crate::pages_capture::{self as capture, Capture};
use crate::pages_url::host;
use crate::panel_pages::Pin;
use crate::peer_conn::Peer;
use crate::pyjson::Json;
use crate::refusal::{MUTATING, Refusal, request_string};

/// One attached agent.
pub struct Session {
    /// Session id (`SessionRef.id`).
    pub id: u64,
    /// Owner token (`Session.owner`).
    pub owner: String,
    /// The grant it acts under.
    pub grant: String,
    /// Replies by `request_id`.
    pub journal: Journal,
    /// Screenshots a coordinate action may name, oldest first (#11211).
    pub captures: Vec<Capture>,
    /// Tabs this session opened with `open_tab`, by `pages_capture::opener_key`; only these
    /// close (#11208, #13361).
    pub opened: Vec<(String, i64)>,
    /// #14813: the connected process, for `panel_page`'s caller check.
    pub pid: Option<i32>,
}

/// A reply, the operated tab and the result host.
pub type Ran = (Json, Option<i64>, Option<String>);

/// #11808: the actions whose `ref` may be frame-scoped, so whose result may carry `frame`.
const FRAME_OPS: &[&str] = &[
    "page_click",
    "page_hover",
    "page_type",
    "page_replace_text",
    "page_press",
    "page_select",
    "page_scroll",
];

/// Worker refusals that keep the lease (`KEEP_LEASE`).
const KEEP_LEASE: &[&str] = &[
    "PermissionNeeded",
    "DocumentChanged",
    "NavigationPending",
    "StaleElement",
    "NotEditable",
    "TextDropped",
    "NotSelectable",
    "NoSuchOption",
    "Obscured",
    "DebuggerBusy",
    "NotDraggable",
    "InvalidUrl",
    "InvalidRequest",
    "InvalidOperation",
    "NoHistory",
    // #11211: a stale or out-of-view coordinate, or an oversized capture, keeps the lease.
    "StaleCapture",
    "OutOfViewport",
    "CaptureTooLarge",
    // #12246, #12437: a focus the keys cannot reach keeps the lease.
    "NotTypable",
    // #14053: the tab still shows the lease's document, changed or not.
    "TextNotFound",
    "AmbiguousText",
    "LinkInRange",
    "EmbeddedContent",
    "TextDamaged",
    // #12440: a hidden tab's read that forced no frame changed nothing.
    crate::pages_frames::NOT_PAINTED,
    // #12983: the tab the user cancelled stays leased, so each op names that until a new select.
    crate::refusal::TAB_CANCELLED,
    // #14814: refused before anything ran; the page is still the attached one.
    crate::pages_dom::READ_ENDED,
    // #14813: nothing ran.
    crate::panel_pages::NOT_ALLOWED,
    // #14546: a refused reload keeps the page.
    "ReloadRefused",
    // #11213: refused before anything ran.
    crate::pages_console::TOO_OLD,
    // #14340: a refused value changed nothing.
    "InvalidValue",
];

pub(crate) fn hosted(origin: Option<&str>) -> Result<Option<String>, Stop> {
    host(origin).map_err(|_| Stop::Close)
}

/// The leased tab a page op acts on, as `leased` found it.
pub(crate) struct Leased {
    pub(crate) token: String,
    pub(crate) tab: i64,
    pub(crate) document: Option<String>,
    pub(crate) origin: Option<String>,
    pub(crate) peer: Arc<Peer>,
    /// #14813: the page the owner attached, which this lease is fixed to.
    pub(crate) pin: Option<Pin>,
}

impl Leased {
    pub(crate) fn key(&self) -> Option<Held> {
        Some(Held {
            generation: self.peer.generation.clone(),
            tab: self.tab,
            pin: self.pin.clone(),
        })
    }
}

/// The leased tab a worker command runs on.
///
/// Why: the pin of a lease on an attached page (#14813) goes with the lease into
/// [`send`], so no op can reach the worker without it.
pub(crate) struct Held {
    pub(crate) generation: String,
    pub(crate) tab: i64,
    pub(crate) pin: Option<Pin>,
}

impl Held {
    /// A tab under an ordinary lease.
    pub(crate) fn of(generation: &str, tab: i64) -> Held {
        Held {
            generation: generation.to_owned(),
            tab,
            pin: None,
        }
    }
}

pub(crate) fn peer_of(core: &Core, grant: &Grant) -> Result<Arc<Peer>, Refusal> {
    let peer = core.lock().peer(&grant.route.profile);
    peer.filter(|p| Some(p.generation.as_str()) == grant.generation.as_deref())
        .ok_or_else(|| Refusal::new("BrowserDisconnected"))
}

/// One page command with the contract's grant and lease fate on refusal (`Pages.send`).
///
/// #14813: under a lease on an attached page the command carries the pin, and
/// what the worker refuses is noted on the message it came from.
///
/// Test: `an_unknown_click_naming_its_reason_keeps_the_lease`,
/// `an_unknown_navigate_naming_its_reason_drops_the_lease`,
/// `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link` in `tests/parity_pages.rs`.
pub(crate) async fn send(
    core: &Core,
    grant: &Grant,
    claim: Option<Held>,
    peer: &Arc<Peer>,
    op: &str,
    mut args: Vec<(&str, Json)>,
) -> Result<Json, Refusal> {
    let pin = claim.as_ref().and_then(|c| c.pin.clone());
    args.extend(pin.as_ref().map(Pin::arg));
    let claim = claim.map(|c| (c.generation, c.tab));
    let set_busy = |busy: bool| {
        if let Some((generation, tab)) = &claim {
            let mut inner = core.lock();
            let held = inner.claims.iter_mut();
            if let Some(c) = held
                .into_iter()
                .find(|c| &c.generation == generation && c.tab == *tab)
            {
                c.busy = busy;
            }
        }
    };
    if let (Some((generation, tab)), Some(pin)) = (&claim, &pin) {
        crate::handoffs::begin(core, generation, *tab, pin)?; // #14815
    }
    set_busy(true);
    let result = peer.page(&*core.entropy, op, &grant.ident, args).await;
    set_busy(false);
    let Err(mut exc) = result else {
        return result;
    };
    let mut ended = false;
    if let Some(pin) = &pin {
        ended = core.pages.saw(&pin.row_id, &exc, core.wall_clock.now());
        exc = crate::panel_pages::not_allowed(exc);
    }
    if let Some(pin) = pin.as_ref().filter(|_| ended) {
        exc = crate::panel_open::with_next(exc);
        crate::handoffs::let_go(core, &pin.row_id); // #14815
    }
    if KEEP_LEASE.contains(&exc.code.as_str()) {
        return Err(exc);
    }
    crate::headers_op::tab_gone(core, claim.as_ref(), &exc); // #14102
    let mut inner = core.lock();
    // #12660: a click the worker answered OutcomeUnknown itself (it names a `reason`) ended
    // before the reply, and a read the broker stopped waiting for changed nothing, so the
    // lease stays usable. Any other op, or a lost reply (no `reason`), still drops it.
    // #14813: a lease whose attached page is gone stays, so each later op names what ended it.
    let answered = ended || crate::refusal::unfinished_keeps_lease(op, &exc);
    if let Some((generation, tab)) = claim.as_ref().filter(|_| !answered) {
        inner
            .claims
            .retain(|c| !(&c.generation == generation && c.tab == *tab));
    }
    let gone_peer = inner
        .peer(&grant.route.profile)
        .is_none_or(|p| !Arc::ptr_eq(&p, peer));
    let live = inner.grant(&grant.ident).cloned();
    let lost = matches!(exc.code.as_str(), "BrowserDisconnected" | "OutcomeUnknown")
        && gone_peer
        && live
            .as_ref()
            .is_some_and(|g| !g.away && g.generation.as_deref() == Some(peer.generation.as_str()));
    if exc.code == "TabNotFound" && grant.scope == "tab" {
        core.retire(&mut inner, &grant.ident, "tab_closed");
    } else if exc.code == "UnknownGrant" || lost {
        core.retire(&mut inner, &grant.ident, "browser_gone");
    }
    Err(exc)
}

/// The session's live lease named by the frame, inside the grant's scope (`Pages.leased`).
pub(crate) fn leased(
    core: &Core,
    session: &Session,
    grant: &Grant,
    request: &Json,
) -> Result<Leased, Refusal> {
    let token = request_string(request, "lease")?;
    crate::handoffs::settle(core); // #14815: a handed-over lease that idled out is over.
    let wall = core.wall_clock.now();
    let idled = || core.pages.idled(token, wall);
    let stale = || idled().unwrap_or_else(|| Refusal::new("StaleLease"));
    let now = core.lease_clock.now();
    let mut inner = core.lock();
    let Some(claim) = inner
        .claims
        .iter()
        .find(|c| c.owner == session.owner && c.token == token)
        .cloned()
    else {
        return Err(stale());
    };
    if inner
        .active(&claim.generation, claim.tab, now)
        .is_none_or(|c| c.token != claim.token)
    {
        return Err(stale());
    }
    let peer = inner
        .peer(&grant.route.profile)
        .filter(|p| p.generation == claim.generation);
    let Some(peer) = peer else {
        inner.drop_claim(&claim.token);
        return Err(stale());
    };
    if grant.scope == "tab" && Some(claim.tab) != grant.tab {
        inner.drop_claim(&claim.token);
        return Err(Refusal::new("OutOfScope").with("tab", claim.tab));
    }
    drop(inner);
    let pin = core.pages.admit(&claim.token, claim.tab, request, wall)?; // #14813
    Ok(Leased {
        token: claim.token,
        tab: claim.tab,
        document: claim.document,
        origin: claim.origin,
        peer,
        pin,
    })
}

pub(crate) fn opt_str(v: Option<&Json>) -> Option<String> {
    v.and_then(Json::as_str).map(str::to_owned)
}

pub(crate) fn reply_with(head: Vec<(&str, Json)>, result: Json) -> Json {
    let mut reply = Json::object(head);
    if let Json::Object(pairs) = result {
        for (k, v) in pairs {
            reply.insert(k, v);
        }
    }
    reply
}

pub(crate) fn ok_tab(tab: i64) -> Vec<(&'static str, Json)> {
    vec![("ok", Json::Bool(true)), ("tab", Json::Int(tab))]
}

/// Run a validated op; returns the reply, the operated tab and the result host (`Pages.run`).
pub async fn run(
    core: &Arc<Core>,
    session: &mut Session,
    grant: &Grant,
    op: &str,
    request: &Json,
) -> Result<Ran, Stop> {
    if op == "tabs" {
        return Ok(tabs(core, grant).await?);
    }
    if op == crate::versions::LINK_CHECK {
        return Ok(crate::versions::loaded(core, grant).await?); // #14980
    }
    if op == "select" {
        let Some(Json::Int(tab)) = request.get("tab").cloned() else {
            return Err(Refusal::new("InvalidRequest").into());
        };
        let ran = crate::pages_select::select(core, session, grant, tab).await?;
        if let Ok(peer) = peer_of(core, grant) {
            crate::marks::show(core, session, &peer, tab); // #12983
        }
        return Ok(ran);
    }
    if op == crate::panel_open::OP {
        return crate::panel_open::open(core, session, grant, request).await; // #14813
    }
    if let Some(ran) = crate::handoffs::route(core, session, grant, op, request).await {
        return ran; // #14815
    }
    if MUTATING.contains(&op) {
        let rid = request_string(request, "request_id")?;
        if let Some((copy, reply)) = session.journal.get(rid) {
            if !pages::py_eq(&pages::remembered(request), copy) {
                return Err(Refusal::new("Conflict").into());
            }
            let seen = match reply.get("tab") {
                Some(Json::Int(t)) => Some(*t),
                _ => None,
            };
            return Ok((reply.clone(), seen, None));
        }
    }
    if let Some(ran) = capture::route(core, session, grant, op, request).await {
        return ran;
    }
    let claim = leased(core, session, grant, request)?;
    let tab = claim.tab;
    match op {
        "release" => {
            crate::handoffs::released(core, claim.pin.as_ref()); // #14815
            core.lock().drop_claim(&claim.token);
            crate::emulation::reconcile(core).await; // #11371: reset on release.
            crate::marks::released(core, session, &claim.peer, tab); // #12983
            return Ok((Json::object([("ok", Json::Bool(true))]), Some(tab), None));
        }
        "switch" => return switch(core, grant, &claim).await,
        "page_read" | "page_find" => return query(core, grant, &claim, op, request).await,
        "page_downloads" => return downloads(core, grant, &claim).await,
        crate::headers::OP => {
            return crate::headers_op::run(core, session, grant, &claim, request).await;
        }
        "page_emulate" => {
            let (token, peer, origin) = (&claim.token, &claim.peer, claim.origin.as_deref());
            return crate::emulation::run(core, grant, token, tab, peer, origin, request).await;
        }
        _ => {}
    }
    let rid = request_string(request, "request_id")?.to_owned();
    if session.journal.len() >= JOURNAL_LIMIT {
        return Err(Refusal::new("SessionFull").into());
    }
    let args = crate::pages_args::action(op, request, tab, claim.document.as_deref())?;
    let raw = match send(core, grant, claim.key(), &claim.peer, op, args).await {
        Ok(raw) => raw,
        Err(exc) => {
            // #11352: TextDropped reports typing that ran, so a retry must not type again.
            // #14053: so does TextDamaged.
            let exc = crate::refusal::with_reload_next(op, exc);
            if matches!(
                exc.code.as_str(),
                "OutcomeUnknown" | "TextDropped" | "TextDamaged"
            ) {
                let copy = pages::remembered(request);
                session.journal.insert(rid, (copy, exc.response()));
            }
            return Err(exc.into());
        }
    };
    let (result, where_) = if op == "page_navigate" || HISTORY.contains(&op) {
        let mut result = pages::shaped(&raw, pages::LANDED)?;
        crate::refusal::name_landed_access_next(&mut result); // #12639
        let document = opt_str(result.get("document"));
        let access = result.get("access") == Some(&Json::Bool(true));
        let origin = opt_str(result.get("origin")).filter(|_| access);
        core.lock().with_claim(&claim.token, |c| {
            c.document = document;
            c.origin = origin.clone();
        });
        (result, hosted(origin.as_deref())?)
    } else {
        // #11808: an action on a frame-scoped ref names the child frame it ran in.
        let (raw, frame) = if FRAME_OPS.contains(&op) {
            crate::pages_frames::acted(&raw)?
        } else {
            (raw, None)
        };
        let cut = matches!(op, "page_type" | "page_press") && raw.get("truncated").is_some();
        let shape: Shape = match op {
            "page_replace_text" => pages::REPLACED,
            "page_scroll" => pages::SCROLLED,
            // #14496: a secret select answers like a secret value field.
            "page_select" if raw.get("value") == Some(&Json::Null) => pages::TYPED,
            "page_select" => pages::SELECTED,
            "page_drag" => pages::DRAGGED,
            "page_type" if raw.get("value").is_some() => pages::TYPED, // #14340
            _ if cut => pages::CUT,
            _ => pages::DONE,
        };
        let mut result = if op == "page_click" {
            pages::clicked(&raw)?
        } else {
            pages::shaped(&raw, shape)?
        };
        if let Some(frame) = frame {
            result.insert("frame", frame);
        }
        (result, hosted(claim.origin.as_deref())?)
    };
    renew(core, &claim.token);
    let reply = reply_with(ok_tab(tab), result);
    session
        .journal
        .insert(rid, (pages::remembered(request), reply.clone()));
    Ok((reply, Some(tab), where_))
}

/// The lease was used: it lives on for its idle time, and never shorter than it did.
/// #14815: one that was handed over and whose link ended does not.
pub(crate) fn renew(core: &Core, token: &str) {
    let pin = core.pages.pin_of(token);
    let mut inner = core.lock();
    if let Ok(idle) = core.pages.used(pin.as_ref(), core.wall_clock.now()) {
        let deadline = core.lease_clock.now() + idle;
        inner.with_claim(token, |c| c.deadline = c.deadline.max(deadline));
    }
}

async fn tabs(core: &Core, grant: &Grant) -> Result<Ran, Refusal> {
    let peer = peer_of(core, grant)?;
    let result = send(core, grant, None, &peer, "page_tabs", Vec::new()).await?;
    let Some(Json::Array(entries)) = result.get("tabs") else {
        return Err(Refusal::new("BrowserRefused"));
    };
    let keys = [
        "tab", "window", "index", "active", "access", "origin", "title",
    ];
    let in_scope = |e: &&Json| matches!(e.get("tab"), Some(Json::Int(t)) if grant.scope != "tab" || Some(*t) == grant.tab);
    let tabs = entries
        .iter()
        .filter(in_scope)
        .map(|e| Json::object(keys.map(|k| (k, e.get(k).cloned().unwrap_or(Json::Null)))))
        .collect();
    let tabs = crate::pages_orphans::marked(core, &peer.generation, entries, tabs); // #12716
    let reply = Json::object([("ok", Json::Bool(true)), ("tabs", Json::Array(tabs))]);
    Ok((reply, None, None))
}

async fn query(
    core: &Core,
    grant: &Grant,
    claim: &Leased,
    op: &str,
    request: &Json,
) -> Result<Ran, Stop> {
    let document = claim.document.clone().map_or(Json::Null, Json::from);
    let mut args = vec![("tab", Json::Int(claim.tab)), ("document", document)];
    args.extend(pages::controls(request)?);
    // #12777: an older extension refuses the key, so it is sent only when true.
    let asked = args.contains(&("attributes", Json::Bool(true)));
    args.retain(|(k, _)| asked || *k != "attributes");
    let raw = send(core, grant, claim.key(), &claim.peer, op, args)
        .await
        .map_err(|exc| crate::refusal::with_attributes_next(asked, exc))?;
    let shape = if op == "page_read" {
        pages::READ
    } else {
        pages::FOUND
    };
    // #12440: an older extension's read of a hidden tab that forced no frame is refused, never answered ok.
    let raw = crate::pages_frames::painted(&raw, op == "page_read")?;
    // #14810, #14812: a read's optional counts of the text it did not collect, and its marker value.
    let (raw, text_fields) = crate::pages_frames::text_fields(&raw, op == "page_read")?;
    // #11301: the optional `frames` and `denied_frames` of a cross-origin child-frame read.
    let result = crate::pages_frames::framed(&raw, shape)?;
    let document = opt_str(result.get("document"));
    let origin = opt_str(result.get("origin"));
    let changed = document != claim.document;
    // #14813: a fixed lease never moves to another document, whatever a worker answers.
    if changed && let Some(pin) = &claim.pin {
        let moved = Refusal::new(crate::panel_pages::CHANGED).with("tab", claim.tab);
        core.pages.saw(&pin.row_id, &moved, core.wall_clock.now());
        crate::handoffs::let_go(core, &pin.row_id); // #14815
        return Err(crate::panel_open::with_next(moved).into());
    }
    core.lock().with_claim(&claim.token, |c| {
        c.document.clone_from(&document);
        c.origin.clone_from(&origin);
    });
    renew(core, &claim.token);
    let mut reply = reply_with(ok_tab(claim.tab), result);
    for (key, value) in text_fields {
        reply.insert(key, value);
    }
    reply.insert("document_changed", Json::Bool(changed));
    Ok((reply, Some(claim.tab), hosted(origin.as_deref())?))
}

async fn downloads(core: &Core, grant: &Grant, claim: &Leased) -> Result<Ran, Stop> {
    let args = vec![("tab", Json::Int(claim.tab))];
    let raw = send(
        core,
        grant,
        claim.key(),
        &claim.peer,
        "page_downloads",
        args,
    )
    .await?;
    let listed = pages::shaped(&raw, pages::LISTED)?;
    let found = match listed.get("downloads") {
        Some(Json::Array(items)) => items
            .iter()
            .take(20)
            .map(|d| pages::shaped(d, pages::DOWNLOAD))
            .collect::<Result<Vec<_>, _>>()?,
        _ => Vec::new(),
    };
    renew(core, &claim.token);
    let origin = listed.get("origin").cloned().unwrap_or(Json::Null);
    let mut reply = Json::object(ok_tab(claim.tab));
    reply.insert("origin", origin.clone());
    reply.insert("downloads", Json::Array(found));
    Ok((reply, Some(claim.tab), hosted(origin.as_str())?))
}

/// Make the leased tab the active tab of its window and focus that window (`Pages.switch`).
///
/// Why: an agent on a profile grant must reach a tab a link opened, and the
/// human must see which tab it drives (#11293). What: needs this session's own
/// lease; a tab grant answers `OutOfScope`; idempotent, so not journaled.
/// Test: `page_ops_replay_byte_identically` (`switch`, `b-switch-foreign-lease`).
async fn switch(core: &Core, grant: &Grant, claim: &Leased) -> Result<Ran, Stop> {
    if grant.scope == "tab" {
        return Err(Refusal::new("OutOfScope").with("tab", claim.tab).into());
    }
    let args = vec![("tab", Json::Int(claim.tab))];
    let raw = send(core, grant, claim.key(), &claim.peer, "page_switch", args).await?;
    let result = pages::shaped(&raw, pages::SWITCHED)?;
    renew(core, &claim.token);
    let reply = reply_with(ok_tab(claim.tab), result);
    Ok((reply, Some(claim.tab), hosted(claim.origin.as_deref())?))
}

/// A fresh code-session lease on `tab`, expiring [`TTL`] after `now`.
pub(crate) fn claim_for(
    session: &Session,
    generation: &str,
    tab: i64,
    token: String,
    now: f64,
) -> Claim {
    Claim {
        generation: generation.to_owned(),
        tab,
        owner: session.owner.clone(),
        owner_session: session.id,
        token,
        deadline: now + TTL,
        busy: false,
        document: None,
        origin: None,
        indicator: false,
    }
}
