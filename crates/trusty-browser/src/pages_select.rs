//! `select`: a session takes, or keeps, the lease on a tab (`Pages.select`).
//!
//! Why: the lease is what lets a session act on a tab, so whatever the last
//! holder left there must be gone before it is granted.
//! What: [`select`] claims the tab (one controller per tab, `TabClaimed`
//! otherwise), resets the last holder's emulation (#11371), clears another
//! session's request headers (#14102), and then probes the tab.
//! Test: `page_ops_replay_byte_identically` in `tests/parity_pages.rs`;
//! `tests/parity_pages/headers_takeover.rs`.

use std::sync::Arc;

use crate::broker::Core;
use crate::entropy::token_urlsafe;
use crate::grants::Grant;
use crate::leases::TTL;
use crate::pages::{self, Stop};
use crate::pages_ops::{Held, Ran, Session, claim_for, hosted, opt_str, peer_of, reply_with, send};
use crate::panel_pages::{CHANGED, Pin, TOKEN_PREFIX};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// Take or return this session's lease on a tab; one controller per tab (`Pages.select`).
///
/// Why: two agents driving one tab would race each other's clicks. What: a
/// tab another session holds answers `TabClaimed` with its holder and expiry;
/// a new lease is taken before the `page_tab` probe and dropped if the probe
/// fails; an existing one keeps its token. A tab whose emulation reset failed
/// answers `EmulationResetPending` before any probe (#11371). Headers another
/// session set there are cleared before the probe, or the lease is refused (#14102).
/// Test: `page_ops_replay_byte_identically` (`b-select-claimed`, `b-select-repeat`,
/// `select-malformed-probe`), `select_refuses_a_tab_whose_emulation_reset_failed`,
/// `a_tab_taken_after_a_release_loses_the_headers_first`,
/// `a_takeover_holds_its_tab_while_the_clear_runs`.
pub(crate) async fn select(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    tab: i64,
) -> Result<Ran, Stop> {
    let taken = take(core, session, grant, tab, None).await?;
    let head = vec![
        ("ok", Json::Bool(true)),
        ("lease", Json::from(taken.token)),
        ("tab", Json::Int(tab)),
    ];
    let where_ = if taken.seen.get("access") == Some(&Json::Bool(true)) {
        hosted(opt_str(taken.seen.get("origin")).as_deref())?
    } else {
        None
    };
    let mut reply = reply_with(head, taken.seen);
    crate::refusal::name_access_next(&mut reply); // #12639: never a bare `access: false`.
    Ok((reply, Some(tab), where_))
}

/// A lease [`take`] gave, with what the probe saw.
pub(crate) struct Taken {
    /// The lease token.
    pub(crate) token: String,
    /// The worker's [`pages::PROBE`].
    pub(crate) seen: Json,
}

/// The `next` step of a tab this session already leases the other way.
const RELEASE_NEXT: &str = "This session already has a lease on this tab: browser_release it first";

/// [`select`]'s lease, or with `pin` one fixed to the page the owner attached (#14813).
///
/// Why: both must meet the same holder check, emulation reset, header clear and
/// Cancel rule. What: an ordinary lease and a fixed one never turn into each
/// other: while this session has the one, asking for the other is `TabClaimed`.
/// A fixed lease of another message is replaced. With `pin` the worker answers
/// only for that document and address, and the lease keeps both.
/// Test: `an_ordinary_lease_and_a_fixed_one_never_turn_into_each_other` in
/// `tests/panel_page.rs`; those of [`select`].
pub(crate) async fn take(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    tab: i64,
    pin: Option<&Pin>,
) -> Result<Taken, Stop> {
    if grant.scope == "tab" && Some(tab) != grant.tab {
        return Err(Refusal::new("OutOfScope").with("tab", tab).into());
    }
    let peer = peer_of(core, grant)?;
    crate::handoffs::settle(core); // #14815: an idled-out lease holds no tab, also after a sleep.
    let now = core.lease_clock.now();
    let (token, created) = {
        let mut inner = core.lock();
        // #14813: this session's fixed lease of an earlier message on this tab gives way.
        let earlier = inner.active(&peer.generation, tab, now).filter(|c| {
            let row = core.pages.row_of(&c.token);
            c.owner == session.owner && row.is_some() && row != pin.map(|p| p.row_id.clone())
        });
        if let Some(token) = earlier.map(|c| c.token.clone()).filter(|_| pin.is_some()) {
            inner.drop_claim(&token);
        }
        match inner.active(&peer.generation, tab, now) {
            Some(c) if c.owner != session.owner => {
                let expires = core.wall_clock.now() + (c.deadline - now).max(0.0);
                return Err(Refusal::new("TabClaimed")
                    .with("holder", c.owner.as_str())
                    .with("expires_at", Json::Float(expires))
                    .into());
            }
            // #14813: a fixed lease is not made an ordinary one, nor the reverse.
            Some(c) if c.token.starts_with(TOKEN_PREFIX) != pin.is_some() => {
                return Err(Refusal::new("TabClaimed")
                    .with("holder", c.owner.as_str())
                    .with("next", RELEASE_NEXT)
                    .into());
            }
            Some(c) => (c.token.clone(), false),
            None => {
                let mut token = token_urlsafe(&*core.entropy, 24);
                if let Some(pin) = pin {
                    token.insert_str(0, TOKEN_PREFIX);
                    let live: Vec<_> = inner.claims.iter().map(|c| c.token.clone()).collect();
                    core.pages.fix(&token, pin.clone(), &live);
                }
                let mut claim = claim_for(session, &peer.generation, tab, token.clone(), now);
                // #14102: in use until the probe's `send` ends, so the lease cannot
                // expire, and the tab change hands, while a reset or clear is awaited.
                claim.busy = true;
                inner.claims.push(claim);
                (token, true)
            }
        }
    };
    // #11371: a tab left emulated by an ended lease resets before the new holder sees it.
    crate::emulation::reconcile(core).await;
    if core.emulation.pending(&peer.generation, tab, &token) {
        if created {
            core.lock().drop_claim(&token);
        }
        return Err(Refusal::new(crate::refusal::EMULATION_RESET_PENDING)
            .with("tab", tab)
            .with("retryable", Json::Bool(true))
            .into());
    }
    // #14102: another session's headers go before this one acts on the tab.
    let taken = crate::headers_op::take_over(core, session, &peer.generation, tab).await;
    if let Err(uncleared) = taken {
        core.lock().drop_claim(&token);
        return Err(uncleared.into());
    }
    let key = Some(Held {
        generation: peer.generation.clone(),
        tab,
        pin: pin.cloned(),
    });
    let args = vec![("tab", Json::Int(tab))];
    let probed = send(core, grant, key, &peer, "page_tab", args)
        .await
        .and_then(|seen| pages::shaped(&seen, pages::PROBE))
        .and_then(|seen| match pin {
            // #14813: a worker that did not check the pin gives no lease.
            Some(pin) if opt_str(seen.get("document")).as_ref() != Some(&pin.document) => {
                Err(Refusal::new(CHANGED).with("tab", tab))
            }
            _ => Ok(seen),
        });
    let mut inner = core.lock();
    let still = inner
        .claims
        .iter()
        .any(|c| c.generation == peer.generation && c.tab == tab && c.token == token);
    let seen = match probed.and_then(|p| {
        if still {
            Ok(p)
        } else {
            Err(Refusal::new("StaleLease"))
        }
    }) {
        Ok(p) => p,
        Err(r) => {
            if created {
                inner.drop_claim(&token);
            }
            return Err(r.into());
        }
    };
    let access = seen.get("access") == Some(&Json::Bool(true));
    let origin = opt_str(seen.get("origin"));
    let deadline = core.lease_clock.now() + TTL;
    inner.with_claim(&token, |c| {
        c.document = opt_str(seen.get("document"));
        c.deadline = c.deadline.max(deadline); // #14815: an offer holds it longer.
        c.origin = origin.clone().filter(|_| access);
    });
    drop(inner);
    Ok(Taken { token, seen })
}
