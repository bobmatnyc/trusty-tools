//! Refusals: the `{"ok":false,"error":<name>,...}` replies of every socket.
//!
//! Why: clients branch on the error name and on the few detail fields the
//! contract names (`protocol.py` `Refusal`, `PAGE_ERRORS`, `REFUSAL_FIELDS`).
//! What: [`Refusal`] keeps the name and ordered details; the constant sets
//! mirror Python's, and [`request_string`]/[`need_request_id`] port the
//! request-field checks that name `request_id` (#11239, Architect ar-T6s).
//! Test: `captured_refusal_replies_rebuild_byte_identically` in
//! `tests/parity_frames.rs`, plus the unit tests below.

use crate::pyjson::Json;

/// One refusal; `response()` is the reply frame.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{code}")]
pub struct Refusal {
    /// Error name, e.g. `InvalidRequest`.
    pub code: String,
    /// Detail fields, in the order they were added.
    pub details: Vec<(String, Json)>,
}

impl Refusal {
    /// A bare refusal.
    pub fn new(code: impl Into<String>) -> Refusal {
        Refusal {
            code: code.into(),
            details: Vec::new(),
        }
    }

    /// Add one detail field.
    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Json>) -> Refusal {
        self.details.push((key.into(), value.into()));
        self
    }

    /// `{"ok": false, "error": code, **details}`.
    pub fn response(&self) -> Json {
        let mut out = Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from(&*self.code)),
        ]);
        for (k, v) in &self.details {
            out.insert(k.clone(), v.clone());
        }
        out
    }
}

/// Page ops whose lost reply is `OutcomeUnknown` (they may have run).
pub const MUTATING: &[&str] = &[
    "page_back",
    "page_forward",
    "page_reload",
    "page_click",
    "page_hover",
    "page_type",
    "page_replace_text",
    "page_press",
    "page_select",
    "page_scroll",
    "page_navigate",
    "page_upload",
    "page_drag",
    // #11208, #11211: tab lifecycle and coordinate input change browser state.
    "open_tab",
    "close_tab",
    "page_open_tab",
    "page_close_tab",
    "page_click_at",
    "page_type_at",
    // #12977: closes tabs; a retried request_id answers from the journal.
    "close_orphans",
];

/// The only worker refusal fields relayed to the agent, in relay order;
/// [`with_capture_sizes`] adds two to a `CaptureTooLarge`.
// #12244: `holder`, `cause` and `next` name who refused the debugger and the next step.
// #12438: `stage` names the click step a refusal was reached at.
// #12446: `fallback` says why the script click did not run after a refused attach.
// #14053: `matches` counts what page_replace_text found; `before` and `after` are the damaged blocks.
pub const REFUSAL_FIELDS: &[&str] = &[
    "tab", "origin", "access", "document", "typed", "accepted", "entered", "holder", "cause",
    "next", "stage", "fallback", "matches", "before", "after",
];

/// The sizes a `CaptureTooLarge` refusal names, in relay order: the captured
/// image and the limit, both in base64 characters (`pages.js` `CAPTURE_BUDGET`).
pub const CAPTURE_SIZE_FIELDS: &[&str] = &["captured_base64_chars", "limit_base64_chars"];

/// Add the worker's [`CAPTURE_SIZE_FIELDS`] to a `CaptureTooLarge` refusal.
///
/// Why: a bare `CaptureTooLarge` told the agent neither the size nor the limit (#12777).
/// What: copies each field that is a positive integer from `observed`, the
/// worker's reply; any other value, or any other refusal, adds nothing.
/// Test: `a_capture_too_large_refusal_tells_the_agent_the_size_and_the_limit`
/// in `tests/parity_pages.rs`.
pub fn with_capture_sizes(mut refusal: Refusal, observed: &Json) -> Refusal {
    if refusal.code != "CaptureTooLarge" {
        return refusal;
    }
    for key in CAPTURE_SIZE_FIELDS {
        if let Some(size @ Json::Int(1..)) = observed.get(key) {
            refusal = refusal.with(*key, size.clone());
        }
    }
    refusal
}

/// The `next` step of a tab without access, the same text as `pages.js` `ACCESS_NEXT`.
///
/// Why: grants are profile-wide, so a missing host means an installed extension whose
/// manifest predates it; only a reload installs the hosts, and Connect requests them (#12639).
/// Test: `no_access_names_the_reload_and_connect_remedy`.
pub const ACCESS_NEXT: &str =
    "Reload the Trusty Browser extension in chrome://extensions, then click Connect in its popup";

/// Add `next` = [`ACCESS_NEXT`] to a `PermissionNeeded` refusal a worker sent without one.
///
/// Why: an extension older than the broker sends no `next`, and that stale extension is
/// exactly the case the remedy covers (#12639).
/// Test: `no_access_names_the_reload_and_connect_remedy`.
pub fn with_access_next(refusal: Refusal) -> Refusal {
    let named = refusal.details.iter().any(|(k, _)| k == "next");
    if refusal.code == "PermissionNeeded" && !named {
        refusal.with("next", ACCESS_NEXT)
    } else {
        refusal
    }
}

/// The `policy` an `InvalidUrl` refusal names: the URL floor of `pages_url::floor_host`.
pub const URL_POLICY: &str = "https_or_loopback_http";

/// The `next` step of an `InvalidUrl` refusal: how to make the origin one the URL floor admits.
pub const URL_NEXT: &str = "Serve the page over https, or over http on 127.0.0.1 or localhost \
(any port), with no user:password@ part; no other http origin is admitted";

/// The `InvalidUrl` refusal of a URL below the floor, naming [`URL_POLICY`] and [`URL_NEXT`].
///
/// Why: a bare `InvalidUrl` named neither the policy nor how to allow the origin (#12639 AC6).
/// Test: `an_invalid_url_names_the_policy_and_how_to_allow_the_origin` in `pages_tests.rs`.
pub fn url_refusal() -> Refusal {
    with_url_policy(Refusal::new("InvalidUrl"))
}

/// Add `policy` and `next` to an `InvalidUrl` refusal that has no `policy` (a worker's is bare).
/// Test: `an_invalid_url_names_the_policy_and_how_to_allow_the_origin` in `pages_tests.rs`.
pub fn with_url_policy(refusal: Refusal) -> Refusal {
    let named = refusal.details.iter().any(|(k, _)| k == "policy");
    if refusal.code != "InvalidUrl" || named {
        return refusal;
    }
    let refusal = refusal.with("policy", URL_POLICY);
    if refusal.details.iter().any(|(k, _)| k == "next") {
        refusal
    } else {
        refusal.with("next", URL_NEXT)
    }
}

/// The `next` step when the extension predates an op the broker sends.
pub const RELOAD_NEXT: &str = "The loaded Trusty Browser extension is older than this operation and changed nothing. Reload the extension in chrome://extensions, then browser_select the tab and try again";

/// Add `next` = [`RELOAD_NEXT`] to an `InvalidOperation` answer to
/// `page_replace_text`, `page_headers`, `page_console_read` or `page_dom`, which an older extension lacks.
///
/// Why: an extension without the op answers a bare `InvalidOperation`, which names no remedy (#14053).
/// Test: `page_replace_text_on_an_older_extension_names_the_reload`,
/// `a_worker_refusal_of_a_set_reaches_the_agent` in `tests/parity_pages.rs`.
pub fn with_reload_next(op: &str, refusal: Refusal) -> Refusal {
    let newer = matches!(
        op,
        "page_replace_text" | crate::headers::OP | crate::pages_console::OP | crate::pages_dom::OP
    );
    if newer && refusal.code == "InvalidOperation" {
        refusal.with("next", RELOAD_NEXT)
    } else {
        refusal
    }
}

/// #12777: the `next` step of a read with `attributes` the worker refused `InvalidRequest`.
pub const ATTRIBUTES_NEXT: &str = "Use refs exactly as a read returned them. If they are, the loaded extension is older than `attributes`: reload it in chrome://extensions, browser_select the tab and read again, or leave `attributes` out";

/// Add `next` = [`ATTRIBUTES_NEXT`] to an `InvalidRequest` when `attributes` was `asked`.
///
/// Test: `attributes_on_an_older_extension_name_the_reload` in `tests/parity_pages/attributes.rs`.
pub fn with_attributes_next(asked: bool, refusal: Refusal) -> Refusal {
    if asked && refusal.code == "InvalidRequest" {
        refusal.with("next", ATTRIBUTES_NEXT)
    } else {
        refusal
    }
}

/// Add `next` = [`ACCESS_NEXT`] to a tab result that reports `access: false` (#12639).
/// Test: `no_access_names_the_reload_and_connect_remedy`.
pub fn name_access_next(result: &mut Json) {
    if result.get("access") == Some(&Json::Bool(false)) && result.get("next").is_none() {
        result.insert("next", Json::from(ACCESS_NEXT));
    }
}

/// [`name_access_next`] for a navigation or history result, only once it `settled`.
///
/// Why: `settled:false` is a page still loading, whose `access:false` is no missing grant;
/// a settled one is, and a bare `access:false` there gives no remedy (#12639).
/// Test: `no_access_names_the_reload_and_connect_remedy`,
/// `a_settled_landing_without_access_names_the_remedy`.
pub fn name_landed_access_next(result: &mut Json) {
    if result.get("settled") == Some(&Json::Bool(true)) {
        name_access_next(result);
    }
}

/// Worker names for a command it could not finish; relayed with only
/// [`UNFINISHED_FIELDS`] (and a well-formed `frame`).
pub const UNFINISHED: &[&str] = &["OutcomeUnknown", "BrowserDisconnected"];

/// The only fields an unfinished refusal relays, in relay order, each a
/// [`diagnostic_ok`] token.
// #12255: `reason` and `site` name the check that could not confirm the outcome;
// `landed` says where the top document saw a click a child frame missed.
// #12438: `stage` names the click step reached when the outcome was lost.
// #14034: `exception` names a `worker_exception`'s class (`type_error`), never its message.
// Test: `a_worker_exception_names_its_class_and_drops_free_text` in `tests/parity_pages.rs`.
pub const UNFINISHED_FIELDS: &[&str] = &["reason", "site", "landed", "stage", "exception"];

/// #12660: the `reason` of a command whose reply the broker stopped waiting for (`PAGE_WAIT`).
pub const REPLY_TIMEOUT: &str = "reply_timeout";

/// #12983: the `reason` of a command the user ended with Cancel in the tab's banner.
pub const USER_CANCELLED: &str = "user_cancelled";

/// #12983: every op on a tab the user cancelled, until `cancel.js` ends that state.
///
/// Its `next` comes from the extension, which owns the rule that ends the state.
pub const TAB_CANCELLED: &str = "UserCancelled";

/// The `next` of a cancelled `page_headers` set whose clear did not bring the
/// extension's own text (#12983).
///
/// Test: `a_cancelled_header_set_names_the_user` in `tests/parity_pages/headers.rs`.
pub(crate) const CANCEL_NEXT: &str =
    "The user cancelled work on this tab. Ask the user before you act on it again";

/// Whether an unfinished refusal is the user's Cancel.
fn user_cancelled(refusal: &Refusal) -> bool {
    let found = refusal.details.iter().find(|(k, _)| k == "reason");
    found.and_then(|(_, v)| v.as_str()) == Some(USER_CANCELLED)
}

/// The refusal for the unfinished worker answer `observed`, whose tokens are in `refusal`.
///
/// Why: a read the user cancelled may have run in part, and a bare
/// `BrowserDisconnected` would send the agent straight back to the tab (#12983).
/// What: the user's Cancel is `OutcomeUnknown` for every op and keeps the
/// extension's `next`; any other refusal is unchanged.
/// Test: `a_cancelled_read_is_an_unknown_outcome` in `tests/parity_pages/cancel.rs`.
pub(crate) fn with_user_cancel(mut refusal: Refusal, observed: &Json) -> Refusal {
    if !user_cancelled(&refusal) {
        return refusal;
    }
    refusal.code = "OutcomeUnknown".to_owned();
    match cancel_next(observed.get("next")) {
        Some(next) => refusal.with("next", next),
        None => refusal,
    }
}

/// The refusal an op result carries when the tab is cancelled, if it is.
///
/// Why: the broker itself resets the emulation and clears the headers of a
/// cancelled tab with the same commands an agent sends, so the extension runs
/// them and says so in the result; the agent's own call is still refused (#12983).
/// What: [`TAB_CANCELLED`] with `tab` and the `next` in `result.user_cancelled`.
/// Test: `an_agents_reset_and_clear_on_a_cancelled_tab_are_refused` in
/// `tests/parity_pages/cancel.rs`.
pub(crate) fn cancelled_result(result: &Json, tab: i64) -> Option<Refusal> {
    let next = cancel_next(result.get("user_cancelled"))?;
    Some(
        Refusal::new(TAB_CANCELLED)
            .with("tab", tab)
            .with("next", next),
    )
}

/// The extension's text, bounded as every relayed one.
fn cancel_next(value: Option<&Json>) -> Option<Json> {
    let fits = |v: &&Json| v.as_str().is_some_and(|s| s.chars().count() <= 512);
    value.filter(fits).cloned()
}

/// #12660: the `cause` of an action that outran the worker's 5 s bound (`pages.js` `act.bound`).
pub const ACT_TIMEOUT_CAUSE: &str =
    "The page did not finish the action within 5 s; its main thread is likely busy";

/// #12660: the `cause` of a reply the broker stopped waiting for after `PAGE_WAIT` (8 s).
pub const REPLY_TIMEOUT_CAUSE: &str = "The browser did not answer within 8 s; the tab's page is likely busy. The browser link stays connected";

/// #13486: the `reason` of a `page_timing` observation that outran its window plus the worker's bound.
pub const OBSERVER_TIMEOUT: &str = "observer_timeout";

/// #13486: the `cause` of [`OBSERVER_TIMEOUT`] (`timing.js` `timing.bound`).
pub const OBSERVER_TIMEOUT_CAUSE: &str = "The page did not return its timings within the window plus 6 s; its main thread is likely busy. The browser link stays connected";

/// #12660: the `next` step after a timeout, the same for every op.
pub const TIMEOUT_NEXT: &str = "Wait for the page to settle, then page_read on the same lease to check what happened before retrying; if that answers StaleLease, browser_select the tab again";

/// Add `cause` and `next` to an unfinished refusal that timed out.
///
/// Why: a bare `reason:"timed_out"` told the agent neither why nor what to do,
/// so it retried into the same stalled page (#12660).
/// What: reason `timed_out` at site `act.bound` gets [`ACT_TIMEOUT_CAUSE`],
/// reason [`REPLY_TIMEOUT`] gets [`REPLY_TIMEOUT_CAUSE`], reason
/// [`OBSERVER_TIMEOUT`] at site `timing.bound` gets [`OBSERVER_TIMEOUT_CAUSE`]
/// (#13486); each gets [`TIMEOUT_NEXT`]. Any other refusal, or one already
/// naming a `cause`, is unchanged.
/// Test: `a_timed_out_click_names_its_cause_and_next_step`,
/// `page_timing_keeps_the_lease_when_the_observer_times_out` in `tests/parity_pages.rs`,
/// `timeouts_name_a_cause_and_next_step`.
pub fn with_timeout_next(refusal: Refusal) -> Refusal {
    let cause = {
        let detail = |key: &str| {
            let found = refusal.details.iter().find(|(k, _)| k == key);
            found.and_then(|(_, v)| v.as_str())
        };
        match (detail("reason"), detail("site"), detail("cause")) {
            (_, _, Some(_)) => None,
            (Some("timed_out"), Some("act.bound"), None) => Some(ACT_TIMEOUT_CAUSE),
            (Some(REPLY_TIMEOUT), _, None) => Some(REPLY_TIMEOUT_CAUSE),
            // #13486: a page_timing observation that outran its bound.
            (Some(OBSERVER_TIMEOUT), Some("timing.bound"), None) => Some(OBSERVER_TIMEOUT_CAUSE),
            _ => None,
        }
    };
    match cause {
        Some(cause) => refusal.with("cause", cause).with("next", TIMEOUT_NEXT),
        None => refusal,
    }
}

/// Whether `exc`, an unfinished refusal of page op `op`, keeps the op's lease
/// although `KEEP_LEASE` omits its code.
///
/// Why: a click the worker stopped and answered `OutcomeUnknown` itself (it
/// names a `reason`) ended before the reply, so its lease can still read what
/// the click did (#12660). A read the broker stopped waiting for changed
/// nothing, so its lease must survive the stalled page too (#12660); so does a
/// click's, since the worker ends every click at its 5 s bound, before the 8 s
/// wait runs out. After any other op the tab's document and origin may have
/// changed, or a mutating op may still be running, so the lease is dropped.
/// What: true for `page_click` and `page_click_at` with code `OutcomeUnknown`
/// and any `reason`; true for a non-[`MUTATING`] op whose reason is
/// [`REPLY_TIMEOUT`]. A lost reply with no `reason`, and another mutating op's
/// [`REPLY_TIMEOUT`], answer false. #13486: true for `page_timing`'s
/// `ObserveUnsupported` and its [`OBSERVER_TIMEOUT`], which changed nothing.
/// #12983: true for the user's Cancel on any op: the tab answers
/// [`TAB_CANCELLED`] from then on, which a dropped lease would hide.
/// Test: `unfinished_clicks_and_reads_keep_their_lease`,
/// `a_cancelled_action_is_journaled_and_every_op_after_it_is_refused`,
/// `an_unknown_click_naming_its_reason_keeps_the_lease`,
/// `an_unknown_navigate_naming_its_reason_drops_the_lease`,
/// `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link`,
/// `page_timing_keeps_the_lease_when_the_page_cannot_be_observed`,
/// `page_timing_keeps_the_lease_when_the_observer_times_out` in `tests/parity_pages.rs`.
pub(crate) fn unfinished_keeps_lease(op: &str, exc: &Refusal) -> bool {
    let reason = exc.details.iter().find(|(k, _)| k == "reason");
    if user_cancelled(exc) {
        return true;
    }
    // #13486: an observer that could not read the page, or outran its bound, changed nothing.
    if op == crate::pages_timing::OP
        && (exc.code == crate::pages_timing::OBSERVE_UNSUPPORTED
            || reason.and_then(|(_, v)| v.as_str()) == Some(OBSERVER_TIMEOUT))
    {
        return true;
    }
    match reason.map(|(_, v)| v.as_str()) {
        None => false,
        // #12660: the broker stopped waiting; a read changed nothing, a click ended at its 5 s
        // bound, another mutating op may still run.
        Some(Some(REPLY_TIMEOUT)) if !MUTATING.contains(&op) => true,
        // #12660: clicks only; a navigate or close_tab keeps its old drop.
        Some(_) => matches!(op, "page_click" | "page_click_at") && exc.code == "OutcomeUnknown",
    }
}

/// True for a short lowercase token (`[a-z0-9_.]`, 1 to 64 characters), the
/// only shape a worker diagnostic takes, so no page text or URL is relayed.
///
/// Test: `unfinished_diagnostics_are_short_tokens`.
pub fn diagnostic_ok(value: &Json) -> bool {
    value.as_str().is_some_and(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
    })
}

/// Worker error names relayed as-is; any other name becomes `BrowserRefused`.
pub const PAGE_ERRORS: &[&str] = &[
    "OutcomeUnknown",
    "BrowserDisconnected",
    "InvalidOperation",
    "InvalidRequest",
    "ProfileMismatch",
    "UnknownGrant",
    "OutOfScope",
    "TabNotFound",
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
    "NoHistory",
    "NotDraggable",
    "InvalidUrl",
    // #11211: capture and coordinate refusals.
    "StaleCapture",
    "OutOfViewport",
    "CaptureTooLarge",
    // #12246, #12437: focus no key can reach (an unreadable frame owner, or not the clicked element).
    "NotTypable",
    // #14053: page_replace_text found no match, several, or a link or icon it would remove (nothing changed), or damaged the editor.
    "TextNotFound",
    "AmbiguousText",
    "LinkInRange",
    "EmbeddedContent",
    "TextDamaged",
    // #12983: a tab the user cancelled; nothing ran.
    TAB_CANCELLED,
    // #14102: page_headers: Chrome lacks the feature, or refused the change.
    "HeadersUnsupported",
    "HeadersFailed",
    // #14340: page_type refused a value for a date, time, color or range field; `cause` says why.
    "InvalidValue",
    // #13486: a document page_timing's observer cannot read.
    crate::pages_timing::OBSERVE_UNSUPPORTED,
    // #13580: a capture whose file could not be written; no file is left.
    crate::pages_netcap::CAPTURE_WRITE_FAILED,
    // #14546: a capture's reload would send a form again, or could not be checked; `cause` says which.
    "ReloadRefused",
    // #11213: page_console_read needs a newer Chrome.
    crate::pages_console::TOO_OLD,
    // #12440: a hidden tab's read that could not force a frame.
    crate::pages_frames::NOT_PAINTED,
    // #14813: an argument that leaves the page the owner attached; `cause` names it.
    crate::panel_pages::NOT_ALLOWED,
    // #14814: the page_dom read a cursor names is over.
    crate::pages_dom::READ_ENDED,
];

/// Broker refusal: a tab's emulation reset failed and is being retried; `select`
/// refuses the tab until it lands, so the next holder never sees the old state (#11371).
/// The MCP server relays the name as the tool error text; a later `select` may succeed.
pub const EMULATION_RESET_PENDING: &str = "EmulationResetPending";

/// Longest request string field, in code points.
pub const MAX_STRING: usize = 8192;

/// A required non-empty string field of at most 8192 code points.
///
/// Why: one check for every string field. What: anything else is
/// `InvalidRequest`; for `request_id` the refusal names the field, others stay bare.
/// Test: `request_id_refusals_name_the_field_and_others_stay_bare`.
pub fn request_string<'a>(message: &'a Json, name: &str) -> Result<&'a str, Refusal> {
    match message.get(name).and_then(Json::as_str) {
        Some(s) if !s.is_empty() && s.chars().count() <= MAX_STRING => Ok(s),
        _ if name == "request_id" => Err(Refusal::new("InvalidRequest").with("field", name)),
        _ => Err(Refusal::new("InvalidRequest")),
    }
}

/// Refuse a frame that omits a required `request_id`, naming the field.
pub fn need_request_id(request: &Json, required: &[&str]) -> Result<(), Refusal> {
    if required.contains(&"request_id") && request.get("request_id").is_none() {
        return Err(Refusal::new("InvalidRequest").with("field", "request_id"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(r: &Refusal) -> String {
        r.response().dumps(true).unwrap_or_default()
    }

    #[test]
    fn request_id_refusals_name_the_field_and_others_stay_bare() {
        let named = r#"{"ok":false,"error":"InvalidRequest","field":"request_id"}"#;
        for frame in [r#"{}"#, r#"{"request_id":""}"#, r#"{"request_id":7}"#] {
            let msg = Json::parse(frame.as_bytes()).unwrap_or(Json::Null);
            let err = request_string(&msg, "request_id").err();
            assert_eq!(err.as_ref().map(wire).as_deref(), Some(named), "{frame}");
        }
        let long = Json::object([("op", Json::Str("x".repeat(MAX_STRING + 1)))]);
        let bare = request_string(&long, "op").err();
        assert_eq!(
            bare.as_ref().map(wire).as_deref(),
            Some(r#"{"ok":false,"error":"InvalidRequest"}"#)
        );
        let ok = Json::object([("op", Json::Str("é".repeat(MAX_STRING)))]);
        assert!(
            request_string(&ok, "op").is_ok(),
            "limit counts code points"
        );

        let missing = need_request_id(&Json::object::<&str>([]), &["request_id"]).err();
        assert_eq!(missing.as_ref().map(wire).as_deref(), Some(named));
        assert!(need_request_id(&Json::object::<&str>([]), &["tab"]).is_ok());
    }

    // #12983: the extension and the broker name the user's Cancel alike, and only it changes a refusal.
    #[test]
    fn the_users_cancel_is_an_unknown_outcome_that_keeps_the_lease() {
        let script = include_str!("../extension/cancel.js");
        assert!(script.contains(&format!("reason:\"{USER_CANCELLED}\"")));
        assert!(script.contains(&format!("refuse(\"{TAB_CANCELLED}\"")));
        assert!(PAGE_ERRORS.contains(&TAB_CANCELLED) && !UNFINISHED.contains(&TAB_CANCELLED));
        let lost = |reason| Refusal::new("BrowserDisconnected").with("reason", reason);
        let sent = |next: &str| Json::object([("next", Json::from(next))]);
        let done = with_user_cancel(lost(USER_CANCELLED), &sent("ask"));
        assert_eq!(
            wire(&done),
            r#"{"ok":false,"error":"OutcomeUnknown","reason":"user_cancelled","next":"ask"}"#
        );
        for op in ["page_read", "page_navigate", "page_click", "page_open_tab"] {
            assert!(unfinished_keeps_lease(op, &done), "{op}");
        }
        // An older extension's or an overlong text is left out.
        let long = with_user_cancel(lost(USER_CANCELLED), &sent(&"x".repeat(513)));
        assert_eq!(long.details.len(), 1);
        let other = lost("timed_out");
        assert_eq!(with_user_cancel(other.clone(), &sent("ask")), other);
        assert_eq!(cancelled_result(&sent("ask"), 7), None);
    }

    // #12639: every surface of a tab without access names the reload and Connect, never a per-site grant.
    #[test]
    fn no_access_names_the_reload_and_connect_remedy() {
        let pages = include_str!("../extension/pages.js");
        assert!(
            pages.contains(&format!("const ACCESS_NEXT = \"{ACCESS_NEXT}\";")),
            "pages.js names another remedy"
        );
        assert!(!ACCESS_NEXT.to_lowercase().contains("allow"));
        let bare = with_access_next(Refusal::new("PermissionNeeded").with("tab", 7));
        assert_eq!(
            wire(&bare),
            format!(r#"{{"ok":false,"error":"PermissionNeeded","tab":7,"next":"{ACCESS_NEXT}"}}"#)
        );
        let named = Refusal::new("PermissionNeeded").with("next", "x");
        assert_eq!(with_access_next(named.clone()), named);
        let other = Refusal::new("StaleElement");
        assert_eq!(with_access_next(other.clone()), other);

        let parse = |s: &str| Json::parse(s.as_bytes()).unwrap_or(Json::Null);
        let mut none = parse(r#"{"tab":12,"access":false,"origin":null}"#);
        name_access_next(&mut none);
        assert_eq!(none.get("next"), Some(&Json::from(ACCESS_NEXT)));
        let mut seen = parse(r#"{"tab":12,"access":true,"origin":"https://a.test"}"#);
        name_access_next(&mut seen);
        assert_eq!(seen.get("next"), None);

        let landing = r#"{"access":false,"document":null,"origin":null,"settled":"#;
        let mut landed = parse(&format!("{landing}true}}"));
        name_landed_access_next(&mut landed);
        assert_eq!(landed.get("next"), Some(&Json::from(ACCESS_NEXT)));
        let mut loading = parse(&format!("{landing}false}}"));
        name_landed_access_next(&mut loading);
        assert_eq!(loading.get("next"), None);
    }

    // #12660: a timeout names why and what next; a cause the worker named, or another reason, is kept.
    #[test]
    fn timeouts_name_a_cause_and_next_step() {
        let unknown = |reason: &str, site: &str| {
            Refusal::new("OutcomeUnknown")
                .with("reason", reason)
                .with("site", site)
        };
        let act = with_timeout_next(unknown("timed_out", "act.bound"));
        assert_eq!(
            wire(&act),
            format!(
                r#"{{"ok":false,"error":"OutcomeUnknown","reason":"timed_out","site":"act.bound","cause":"{ACT_TIMEOUT_CAUSE}","next":"{TIMEOUT_NEXT}"}}"#
            )
        );
        let late = with_timeout_next(unknown(REPLY_TIMEOUT, "broker.wait"));
        assert_eq!(
            late.details.iter().find(|(k, _)| k == "cause"),
            Some(&("cause".to_owned(), Json::from(REPLY_TIMEOUT_CAUSE)))
        );
        let wait = format!("within {} s", crate::peer_conn::PAGE_WAIT as i64);
        assert!(REPLY_TIMEOUT_CAUSE.contains(&wait), "{REPLY_TIMEOUT_CAUSE}");
        for same in [
            unknown("click_not_witnessed", "act.witness"),
            unknown("timed_out", "act.bound").with("cause", "x"),
            Refusal::new("OutcomeUnknown"),
        ] {
            assert_eq!(with_timeout_next(same.clone()), same);
        }
    }

    // #12660: a click keeps its lease whether the worker or the broker's wait stopped it; a read
    // keeps it on a reply timeout; a navigate, or a lost reply naming no reason, drops it.
    #[test]
    fn unfinished_clicks_and_reads_keep_their_lease() {
        let unknown = |reason: &str| Refusal::new("OutcomeUnknown").with("reason", reason);
        let late_read = Refusal::new("BrowserDisconnected").with("reason", REPLY_TIMEOUT);
        let cases = [
            ("page_click", unknown(REPLY_TIMEOUT), true),
            ("page_click_at", unknown(REPLY_TIMEOUT), true),
            ("page_click", unknown("timed_out"), true),
            ("page_read", late_read, true),
            ("page_navigate", unknown(REPLY_TIMEOUT), false),
            ("page_type", unknown(REPLY_TIMEOUT), false),
            ("page_click", Refusal::new("OutcomeUnknown"), false),
        ];
        for (op, exc, keeps) in cases {
            assert_eq!(unfinished_keeps_lease(op, &exc), keeps, "{op} {exc:?}");
        }
    }

    #[test]
    fn unfinished_diagnostics_are_short_tokens() {
        let (max, long) = ("x".repeat(64), "x".repeat(65));
        for ok in ["click_not_witnessed", "act.witness", "a", max.as_str()] {
            assert!(diagnostic_ok(&Json::from(ok)), "{ok}");
        }
        for bad in ["", "https://a.test/x", "Upper", "a b", long.as_str()] {
            assert!(!diagnostic_ok(&Json::from(bad)), "{bad}");
        }
        assert!(!diagnostic_ok(&Json::Int(1)));
    }
}
