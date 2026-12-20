//! The rendering timing observer `page_timing` (#13486, DOC-97 section 5).
//!
//! Why: an agent must learn how a leased page renders (navigation, paint, LCP,
//! interaction and layout-shift timings) without a general script-execution
//! tool; the request carries settings as data only (DOC-97 4.2).
//! What: [`validate`] checks the settings; [`run`] sends them with the lease's
//! tab and document to the worker's fixed observer (`extension/timing.js`),
//! then [`shaped`] rebuilds the result from the contract's keys only and
//! redacts it again: origin plus path, element tag names, rounded numbers
//! (DOC-97 4.8). The op is not in `MUTATING`: a lost reply changed nothing.
//! [`extra_wait`] lets the broker wait out the observation window.
//! Test: `page_timing_settings_are_data_only`, `the_broker_rebuilds_a_redacted_result`
//! in `src/pages_timing_tests.rs`; `page_timing_round_trip_relays_the_typed_result`
//! in `tests/parity_pages.rs`; `page_timing_tool_sends_the_op_and_returns_its_result`
//! in `tests/parity_mcp.rs`.
//!
//! # Spec References
//! - [`SPEC-BROWSEOBS-05~draft`](docs/specs/DOC-97-trusty-browser-observe-capabilities.md#SPEC-BROWSEOBS-05~draft)

use std::sync::Arc;

use crate::broker::Core;
use crate::entropy::uuid4;
use crate::grants::Grant;
use crate::pages::Stop;
use crate::pages_ops::{Leased, Ran, Session, hosted, leased, renew, send};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The op name, on `agent.sock` and as the MCP tool.
pub const OP: &str = "page_timing";
/// The kinds a request may name, in result order.
pub const KINDS: [&str; 5] = ["navigation", "paint", "lcp", "interaction", "layout_shift"];
/// Longest observation window, in milliseconds.
pub const MAX_WINDOW_MS: i64 = 30_000;
/// Highest `max_entries`.
pub const MAX_ENTRIES: i64 = 200;
/// `max_entries` when the request leaves it out.
pub const DEFAULT_ENTRIES: i64 = 50;
/// The refusal of a document the observer cannot read, such as a `chrome:` page.
pub const OBSERVE_UNSUPPORTED: &str = "ObserveUnsupported";

/// The result key of each kind in [`KINDS`].
const KEYS: [&str; 5] = ["navigation", "paint", "lcp", "interactions", "layout_shift"];
const NAV_TYPES: [&str; 4] = ["navigate", "reload", "back_forward", "prerender"];
const DRAWN_REASONS: [&str; 3] = ["hidden_tab", "debugger_busy", "background_load"];

/// The optional settings and their defaults; `pages::validate` refuses any other field.
pub(crate) fn defaults() -> Vec<(&'static str, Json)> {
    vec![
        ("kinds", Json::Null),
        ("window_ms", Json::Int(0)),
        ("max_entries", Json::Int(DEFAULT_ENTRIES)),
        ("focus_emulation", Json::Bool(false)), // #13486: off unless asked.
        ("trace_id", Json::Null),
    ]
}

fn int_within(value: Option<&Json>, low: i64, high: i64) -> bool {
    match value {
        None => true,
        Some(Json::Int(n)) => (low..=high).contains(n),
        Some(_) => false,
    }
}

fn kinds_ok(items: &[Json]) -> bool {
    let names: Vec<&str> = items.iter().filter_map(Json::as_str).collect();
    let unique = names
        .iter()
        .enumerate()
        .all(|(i, k)| !names[..i].contains(k));
    !items.is_empty()
        && names.len() == items.len()
        && unique
        && names.iter().all(|k| KINDS.contains(k))
}

/// DOC-97 4.7: 1 to 64 characters of `A-Za-z0-9._-`.
pub(crate) fn trace_ok(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `page_timing`'s settings, else `InvalidRequest` naming the field.
///
/// Why: settings are data only (DOC-97 4.2, 5.2); a field outside the table is
/// already refused by `pages::validate`. What: `kinds` null or a non-empty
/// unique subset of [`KINDS`]; `window_ms` 0 to [`MAX_WINDOW_MS`];
/// `max_entries` 1 to [`MAX_ENTRIES`]; `focus_emulation` a boolean;
/// `trace_id` null or [`trace_ok`]. Any other op passes.
/// Test: `page_timing_settings_are_data_only`.
pub(crate) fn validate(op: &str, request: &Json) -> Result<(), Refusal> {
    if op != OP {
        return Ok(());
    }
    let bad = |field: &'static str| Refusal::new("InvalidRequest").with("field", field);
    match request.get("kinds") {
        None | Some(Json::Null) => {}
        Some(Json::Array(items)) if kinds_ok(items) => {}
        Some(_) => return Err(bad("kinds")),
    }
    if !int_within(request.get("window_ms"), 0, MAX_WINDOW_MS) {
        return Err(bad("window_ms"));
    }
    if !int_within(request.get("max_entries"), 1, MAX_ENTRIES) {
        return Err(bad("max_entries"));
    }
    if request
        .get("focus_emulation")
        .is_some_and(|v| !matches!(v, Json::Bool(_)))
    {
        return Err(bad("focus_emulation"));
    }
    match request.get("trace_id") {
        None | Some(Json::Null) => Ok(()),
        Some(Json::Str(id)) if trace_ok(id) => Ok(()),
        Some(_) => Err(bad("trace_id")),
    }
}

/// Seconds past `PAGE_WAIT` the broker waits for an `op` reply: the window of
/// a `page_timing` command, else none (#13486).
/// Test: `extra_wait_covers_the_window_only_for_page_timing`.
pub fn extra_wait(op: &str, args: &[(&str, Json)]) -> f64 {
    if op != OP {
        return 0.0;
    }
    match args.iter().find(|(k, _)| *k == "window_ms") {
        Some((_, Json::Int(ms))) => (*ms).clamp(0, MAX_WINDOW_MS) as f64 / 1000.0,
        _ => 0.0,
    }
}

/// The requested kinds, all five when `kinds` is absent or null.
fn requested(request: &Json) -> Vec<&'static str> {
    match request.get("kinds") {
        Some(Json::Array(items)) => KINDS
            .iter()
            .copied()
            .filter(|k| items.iter().any(|i| i.as_str() == Some(*k)))
            .collect(),
        _ => KINDS.to_vec(),
    }
}

fn given(request: &Json, key: &str, default: Json) -> Json {
    match request.get(key) {
        None | Some(Json::Null) => default,
        Some(v) => v.clone(),
    }
}

/// The worker command's fields: the lease's tab and document and the settings; `trace_id` stays here.
fn command(claim: &Leased, request: &Json, kinds: &[&str]) -> Vec<(&'static str, Json)> {
    let document = claim.document.clone().map_or(Json::Null, Json::from);
    vec![
        ("tab", Json::Int(claim.tab)),
        ("document", document),
        (
            "kinds",
            Json::Array(kinds.iter().map(|k| Json::from(*k)).collect()),
        ),
        ("window_ms", given(request, "window_ms", Json::Int(0))),
        (
            "max_entries",
            given(request, "max_entries", Json::Int(DEFAULT_ENTRIES)),
        ),
        (
            "focus_emulation",
            given(request, "focus_emulation", Json::Bool(false)),
        ),
    ]
}

/// Run `page_timing` on the session's lease (DOC-97 5).
///
/// Why: one bounded reply, no run handle (DOC-97 5.5). What: `leased` checks
/// the lease; the worker runs its fixed observer for `window_ms`; the busy
/// claim keeps the lease from expiring meanwhile, and the reply renews it.
/// `trace_id` is the request's, else a fresh uuid4 (DOC-97 4.7). Not journaled:
/// the op changes nothing, so a retry simply observes again.
/// Test: `page_timing_round_trip_relays_the_typed_result`,
/// `page_timing_keeps_the_lease_when_the_page_cannot_be_observed` in `tests/parity_pages.rs`.
pub(crate) async fn run(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    request: &Json,
) -> Result<Ran, Stop> {
    let claim = leased(core, session, grant, request)?;
    let trace = match request.get("trace_id") {
        Some(Json::Str(id)) => id.clone(),
        _ => uuid4(&*core.entropy),
    };
    let kinds = requested(request);
    let args = command(&claim, request, &kinds);
    let raw = send(core, grant, claim.key(), &claim.peer, OP, args).await?;
    let observed = Observed {
        kinds: &kinds,
        max: match request.get("max_entries") {
            Some(Json::Int(n)) => *n,
            _ => DEFAULT_ENTRIES,
        },
        window: given(request, "window_ms", Json::Int(0)),
    };
    let result = shaped(&raw, &observed)?;
    renew(core, &claim.token);
    let mut reply = Json::object([("ok", Json::Bool(true)), ("trace_id", Json::Str(trace))]);
    if let Json::Object(pairs) = result {
        for (k, v) in pairs {
            reply.insert(k, v);
        }
    }
    Ok((reply, Some(claim.tab), hosted(claim.origin.as_deref())?))
}

/// What the request asked for: the kinds, the list cap and the window it echoes.
pub(crate) struct Observed<'a> {
    /// The requested kinds, in [`KINDS`] order.
    pub(crate) kinds: &'a [&'static str],
    /// `max_entries`.
    pub(crate) max: i64,
    /// `window_ms`, echoed in the result.
    pub(crate) window: Json,
}

fn refused() -> Refusal {
    Refusal::new("BrowserRefused")
}

fn number(v: Option<&Json>) -> Option<f64> {
    match v {
        Some(Json::Int(i)) => Some(*i as f64),
        Some(Json::UInt(u)) => Some(*u as f64),
        Some(Json::Float(f)) if f.is_finite() => Some(*f),
        _ => None,
    }
}

/// A non-negative time, rounded to 0.1 ms.
fn ms(v: Option<&Json>) -> Result<Json, Refusal> {
    let t = number(v).filter(|t| *t >= 0.0).ok_or_else(refused)?;
    Ok(Json::Float((t * 10.0).round() / 10.0))
}

/// A non-negative layout-shift value, rounded to four places.
fn share(v: Option<&Json>) -> Result<Json, Refusal> {
    let s = number(v).filter(|s| *s >= 0.0).ok_or_else(refused)?;
    Ok(Json::Float((s * 10_000.0).round() / 10_000.0))
}

fn count(v: Option<&Json>) -> Result<Json, Refusal> {
    match v {
        Some(Json::Int(n)) if *n >= 0 => Ok(Json::Int(*n)),
        _ => Err(refused()),
    }
}

/// An element's lowercase tag name; anything else is page data and becomes null (DOC-97 4.8).
fn tag(v: Option<&Json>) -> Json {
    let ok = |s: &str| {
        (1..=64).contains(&s.len())
            && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    match v.and_then(Json::as_str) {
        Some(s) if ok(s) => Json::from(s),
        _ => Json::Null,
    }
}

/// A path segment masked as `:id` (DOC-97 4.8): digits, a UUID, or (#13486) an
/// opaque token of 20 or more `[A-Za-z0-9_-]` with a digit or an uppercase
/// letter, the same rule as `timing.js`. A lowercase word slug such as
/// `portfolio-summary-dashboard` is kept.
fn id_like(segment: &str) -> bool {
    let b = segment.as_bytes();
    let digits = !b.is_empty() && b.iter().all(u8::is_ascii_digit);
    let uuid = b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        });
    let opaque = b.len() >= 20
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && b.iter()
            .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    digits || uuid || opaque
}

/// `url` as origin plus path: no user info, query or fragment, id-like segments `:id`.
///
/// Test: `the_broker_rebuilds_a_redacted_result`, `a_page_path_masks_ids_and_opaque_tokens`.
pub(crate) fn redact_page(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "https" | "http") {
        return None;
    }
    let cut = rest.find(['?', '#']).unwrap_or(rest.len());
    let rest = &rest[..cut];
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    let path: Vec<&str> = path
        .split('/')
        .map(|s| if id_like(s) { ":id" } else { s })
        .collect();
    Some(format!("{scheme}://{host}{}", path.join("/")))
}

fn object(v: Option<&Json>) -> Result<Option<&Json>, Refusal> {
    match v {
        Some(Json::Null) => Ok(None),
        Some(o @ Json::Object(_)) => Ok(Some(o)),
        _ => Err(refused()),
    }
}

fn kind(v: &Json, key: &str, max: i64) -> Result<Json, Refusal> {
    let field = |k: &str| v.get(k);
    let Some(o) = object(field(key))? else {
        return Ok(Json::Null);
    };
    let get = |k: &str| o.get(k);
    Ok(match key {
        "navigation" => {
            let ty = get("type").and_then(Json::as_str);
            let ty = ty.filter(|t| NAV_TYPES.contains(t)).ok_or_else(refused)?;
            Json::object([
                ("type", Json::from(ty)),
                ("ttfb_ms", ms(get("ttfb_ms"))?),
                ("dom_content_loaded_ms", ms(get("dom_content_loaded_ms"))?),
                ("load_ms", ms(get("load_ms"))?),
                ("transfer_size", count(get("transfer_size"))?),
            ])
        }
        "paint" => {
            let opt = |k: &str| match get(k) {
                Some(Json::Null) => Ok(Json::Null),
                other => ms(other),
            };
            Json::object([
                ("first_paint_ms", opt("first_paint_ms")?),
                (
                    "first_contentful_paint_ms",
                    opt("first_contentful_paint_ms")?,
                ),
            ])
        }
        "lcp" => Json::object([
            ("time_ms", ms(get("time_ms"))?),
            ("size", count(get("size"))?),
            ("element", tag(get("element"))),
        ]),
        _ => shifts(o, max)?,
    })
}

fn shifts(o: &Json, max: i64) -> Result<Json, Refusal> {
    let Some(Json::Array(items)) = o.get("entries") else {
        return Err(refused());
    };
    let keep = usize::try_from(max).unwrap_or(0);
    let entries = items
        .iter()
        .take(keep)
        .map(|e| -> Result<Json, Refusal> {
            Ok(Json::object([
                ("start_ms", ms(e.get("start_ms"))?),
                ("value", share(e.get("value"))?),
            ]))
        })
        .collect::<Result<Vec<_>, Refusal>>()?;
    Ok(Json::object([
        ("score", share(o.get("score"))?),
        ("count", count(o.get("count"))?),
        ("entries", Json::Array(entries)),
    ]))
}

fn interactions(v: Option<&Json>, max: i64) -> Result<Json, Refusal> {
    let items = match v {
        Some(Json::Null) => return Ok(Json::Null),
        Some(Json::Array(items)) => items,
        _ => return Err(refused()),
    };
    let keep = usize::try_from(max).unwrap_or(0);
    let event = |e: &Json| -> Result<Json, Refusal> {
        let name = e.get("kind").and_then(Json::as_str);
        let short =
            |s: &&str| (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase());
        let name = name.filter(short).ok_or_else(refused)?;
        Ok(Json::object([
            ("kind", Json::from(name)),
            ("start_ms", ms(e.get("start_ms"))?),
            ("duration_ms", ms(e.get("duration_ms"))?),
            ("input_delay_ms", ms(e.get("input_delay_ms"))?),
            ("processing_ms", ms(e.get("processing_ms"))?),
            ("presentation_delay_ms", ms(e.get("presentation_delay_ms"))?),
            ("target", tag(e.get("target"))),
        ]))
    };
    let out = items.iter().take(keep).map(event);
    Ok(Json::Array(out.collect::<Result<Vec<_>, Refusal>>()?))
}

/// The worker's observation rebuilt from the contract's keys only, else `BrowserRefused`.
///
/// Why: redaction runs again in the broker before the frame is relayed (DOC-97 4.8),
/// so a worker that sent more than the contract cannot leak it. What: keeps
/// `document`, `page` (through [`redact_page`]), `drawn`, `drawn_reason`,
/// the asked `window_ms`, `stopped`, the requested kinds and `truncated`; numbers are rounded and
/// element names are tag names or null; `background_load` makes `lcp` null.
/// Every other key is dropped; a wrong type is `BrowserRefused`.
/// Test: `the_broker_rebuilds_a_redacted_result`, `a_malformed_observation_is_refused`.
pub(crate) fn shaped(raw: &Json, asked: &Observed<'_>) -> Result<Json, Refusal> {
    let (kinds, max) = (asked.kinds, asked.max);
    let document = raw.get("document").and_then(Json::as_str);
    let document = document.ok_or_else(refused)?;
    let page = match raw.get("page") {
        Some(Json::Str(url)) => redact_page(url).map_or(Json::Null, Json::from),
        Some(Json::Null) => Json::Null,
        _ => return Err(refused()),
    };
    let reason = match raw.get("drawn_reason") {
        Some(Json::Null) => None,
        Some(Json::Str(r)) if DRAWN_REASONS.contains(&r.as_str()) => Some(r.as_str()),
        _ => return Err(refused()),
    };
    if raw.get("drawn") != Some(&Json::Bool(reason.is_none())) {
        return Err(refused());
    }
    let stopped = match raw.get("stopped") {
        Some(Json::Null) => Json::Null,
        Some(Json::Str(s)) if s == "cancelled" => Json::from("cancelled"),
        _ => return Err(refused()),
    };
    let mut out = Json::object([
        ("document", Json::from(document)),
        ("page", page),
        ("drawn", Json::Bool(reason.is_none())),
        ("drawn_reason", reason.map_or(Json::Null, Json::from)),
        ("window_ms", asked.window.clone()),
        ("stopped", stopped),
    ]);
    for (name, key) in KINDS.iter().zip(KEYS) {
        if !kinds.contains(name) {
            continue;
        }
        let value = match key {
            "interactions" => interactions(raw.get(key), max)?,
            "lcp" if reason == Some("background_load") => Json::Null,
            _ => kind(raw, key, max)?,
        };
        out.insert(key, value);
    }
    let cut = raw.get("truncated");
    let part = |k: &str| count(cut.and_then(|t| t.get(k)));
    out.insert(
        "truncated",
        Json::object([
            ("interactions", part("interactions")?),
            ("layout_shift", part("layout_shift")?),
        ]),
    );
    Ok(out)
}

#[cfg(test)]
#[path = "pages_timing_tests.rs"]
mod tests;
