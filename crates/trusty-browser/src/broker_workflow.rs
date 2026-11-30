//! Workflow mode on `agent.sock`: `open`, `claim`, `snapshot`, `click`, `release`.
//!
//! Why: workflow mode is restored (#11207) under design B: each workflow verb runs as an existing page op under a Connect
//! grant, so a workflow session gets no access a code session lacks, and no
//! `routes` row or ticket digest authorizes anything.
//! What: [`open`] checks the hello's shape and attaches to the one live grant
//! through `Core::attach_to`, which writes the fail-closed `attach` line
//! tagged `op: open`. [`dispatch`] maps each verb to page ops run by
//! `broker_agent::dispatch`, so liveness, the audit lines, leases and the
//! journal are the page ops' own: `claim` is `tabs` then `select`,
//! `snapshot` is `page_read`, `click` is `page_click` with the marker as the
//! element ref, `release` is `release`. Any other frame is `InvalidRequest`.
//! Test: `tests/broker_workflow.rs`; `workflow_exchange_replays_byte_identically`
//! in `tests/parity_mcp.rs`.

use std::sync::Arc;

use crate::broker::{Core, Inner};
use crate::broker_agent;
use crate::leases::JOURNAL_LIMIT;
use crate::pages::{Stop, py_eq};
use crate::pages_ops::Session;
use crate::pairing::key_set_is;
use crate::pyjson::Json;
use crate::refusal::{Refusal, request_string};

/// The exact key set of each workflow verb, as the MCP server sends it.
const VERBS: &[(&str, &[&str])] = &[
    ("claim", &["op"]),
    ("snapshot", &["op", "lease", "request_id"]),
    ("click", &["op", "lease", "request_id", "marker"]),
    ("release", &["op", "lease"]),
];

fn invalid() -> Refusal {
    Refusal::new("InvalidRequest")
}

/// Open a workflow session on the Connect grant (`{"op":"open","workflow","ticket"}`).
///
/// Why: a workflow session must never be grant-free or unaudited (#11239), so
/// it is an attach under another name (#11207 design B).
/// What: exactly the keys `op`, `workflow` and `ticket`, a valid workflow
/// name and a non-empty ticket string, else `InvalidRequest`; then the
/// `attach` refusals (`NotConnected`, `ProfileChoiceRequired`) and its
/// fail-closed line (`AuditUnavailable`). Returns the grant and session ids.
/// The ticket is checked for shape only: the grant, not the ticket, authorizes.
/// Test: `open_attaches_to_the_connect_grant_and_audits_it`,
/// `a_malformed_open_is_refused_and_opens_no_session`,
/// `open_without_a_connect_grant_is_not_connected`,
/// `open_with_two_connected_profiles_requires_a_choice`,
/// `open_fails_closed_when_the_audit_log_is_unwritable`.
pub(crate) fn open(core: &Core, inner: &mut Inner, hello: &Json) -> Result<(String, u64), Refusal> {
    if !key_set_is(hello, &["op", "workflow", "ticket"]) {
        return Err(invalid());
    }
    let workflow = request_string(hello, "workflow")?;
    if !crate::legacy::workflow_ok(workflow) {
        return Err(invalid());
    }
    request_string(hello, "ticket")?;
    core.attach_to(inner, None, Some("open"))
}

/// Run one workflow verb as page ops (`Leases.dispatch` under design B).
///
/// Why: workflow verbs must keep every page-op guarantee: liveness, the
/// fail-closed `admitted` line, one controller per tab and the journal.
/// What: a frame whose key set is not its verb's exact set, or any page op,
/// runs as an unknown op, so it is audited and answered `InvalidRequest`
/// after the grant checks, as a code session's unknown op is.
/// Test: `a_workflow_session_refuses_page_ops_and_malformed_verbs`.
pub(crate) async fn dispatch(
    core: &Arc<Core>,
    session: &mut Session,
    request: &Json,
) -> Result<Json, Stop> {
    let op = request.get("op").and_then(Json::as_str);
    let verb = VERBS
        .iter()
        .find(|(name, keys)| Some(*name) == op && key_set_is(request, keys))
        .map(|(name, _)| *name);
    let field = |k: &str| request.get(k).cloned().unwrap_or(Json::Null);
    match verb {
        Some("claim") => claim(core, session).await,
        Some("snapshot") => snapshot(core, session, request).await,
        Some("click") => {
            let page = Json::object([
                ("op", Json::from("page_click")),
                ("lease", field("lease")),
                ("request_id", field("request_id")),
                ("ref", field("marker")),
            ]);
            broker_agent::dispatch(core, session, &page).await
        }
        Some("release") => broker_agent::dispatch(core, session, request).await,
        _ => {
            broker_agent::dispatch(
                core,
                session,
                &Json::object([("op", Json::from("invalid"))]),
            )
            .await
        }
    }
}

/// `claim`: lease the grant's tab, or the profile's one active tab.
///
/// Why: `browser_claim` names no tab, so the broker picks the one the owner
/// granted or is looking at, and never guesses between several.
/// What: `tabs` (scoped to the grant), then `select` on the only listed tab,
/// else the only active one; none is `TabNotFound`, several `AmbiguousTab`
/// (the pre-#11239 workflow refusal). `select` answers `TabClaimed` for a tab
/// another session holds and keeps this session's existing lease token.
/// Test: `claim_leases_the_active_tab_and_a_second_session_gets_tab_claimed`,
/// `claim_with_no_active_tab_is_tab_not_found`, `claim_with_two_active_tabs_is_ambiguous`.
async fn claim(core: &Arc<Core>, session: &mut Session) -> Result<Json, Stop> {
    let tabs = Json::object([("op", Json::from("tabs"))]);
    let listed = broker_agent::dispatch(core, session, &tabs).await?;
    let entries = match listed.get("tabs") {
        Some(Json::Array(entries)) => entries.as_slice(),
        // #11207: a listing with no `tabs` fails closed; no lease is implied.
        _ => return Err(Refusal::new("BrowserRefused").into()),
    };
    let active: Vec<&Json> = entries
        .iter()
        .filter(|e| entries.len() == 1 || e.get("active") == Some(&Json::Bool(true)))
        .collect();
    let tab = match active.as_slice() {
        [one] => one.get("tab").cloned().unwrap_or(Json::Null),
        [] => return Err(Refusal::new("TabNotFound").into()),
        _ => return Err(Refusal::new("AmbiguousTab").into()),
    };
    let select = Json::object([("op", Json::from("select")), ("tab", tab)]);
    broker_agent::dispatch(core, session, &select).await
}

/// `snapshot`: a fresh `page_read` of the leased tab, with the journal's retry rule.
///
/// Why: a read may repeat, but one `request_id` must name one request, so a
/// changed retry is a `Conflict` and never a read of something else.
/// What: the grant checks run first (`GrantEnded`, `BrowserDisconnected`);
/// then a missing or empty `request_id` is `InvalidRequest`, a known one with
/// a different request `Conflict`, a new one past the journal limit
/// `SessionFull`, each with a best-effort `operation` audit line; otherwise
/// the read runs again (so a stale lease answers `StaleLease`). The journal
/// keeps only the request: a retry re-reads, so the reply is never stored.
/// Test: `a_snapshot_retry_rereads_and_a_changed_retry_conflicts`,
/// `snapshot_refusals_before_the_read_are_audited`,
/// `snapshot_and_click_with_a_foreign_or_released_lease_are_stale`,
/// `snapshot_past_the_journal_limit_is_session_full`.
async fn snapshot(core: &Arc<Core>, session: &mut Session, request: &Json) -> Result<Json, Stop> {
    let grant = broker_agent::live_grant(core, session)?;
    let lease = request.get("lease").cloned().unwrap_or(Json::Null);
    let read = Json::object([("op", Json::from("page_read")), ("lease", lease)]);
    let checked = request_string(request, "request_id").and_then(|rid| {
        let mut copy = read.clone();
        copy.insert("request_id", Json::from(rid));
        match session.journal.get(rid) {
            Some((seen, _)) if !py_eq(seen, &copy) => Err(Refusal::new("Conflict")),
            None if session.journal.len() >= JOURNAL_LIMIT => Err(Refusal::new("SessionFull")),
            _ => Ok((rid.to_owned(), copy)),
        }
    });
    let (rid, copy) =
        checked.inspect_err(|exc| broker_agent::refused_before(core, &grant, "page_read", exc))?;
    let reply = broker_agent::dispatch(core, session, &read).await?;
    // #11207: a retry re-reads, so the journal holds no page content.
    session.journal.insert(rid, (copy, Json::Null));
    Ok(reply)
}
