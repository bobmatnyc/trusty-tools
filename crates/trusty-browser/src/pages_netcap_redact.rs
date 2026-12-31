//! The broker's own redaction pass over `page_capture_network` entries (#13580).
//!
//! Why: the capture holds a signed-in page's headers and bodies, and the
//! broker must not trust the extension to have stripped secrets before it
//! writes them to disk; this pass runs whatever the worker sent.
//! What: [`entry`] rebuilds one worker entry from the contract's keys only and
//! redacts it: [`header_denied`] headers are masked, URLs (the entry's, the
//! URL headers and `:path`) go through [`redact_url`], and bodies through
//! [`redact_body`]: only JSON is kept (R1), masked by [`redact_json`] whole
//! and then dropped as `too_large` past `max_body_bytes`, never cut (R5).
//! [`Counts`] counts each masked position.
//! Test: `the_broker_pass_alone_strips_a_canary_from_every_place`,
//! `header_denylist_matches_names_case_insensitively`,
//! `an_unparsed_json_body_is_dropped_by_the_broker_pass_alone`,
//! `name_value_pairs_and_nested_json_strings_are_masked`,
//! `non_json_bodies_are_skipped_by_the_broker_pass_alone` in `src/pages_netcap_tests.rs`.

use crate::pages_netcap_masks::CaptureMasks;
pub use crate::pages_netcap_names::header_denied;
use crate::pages_netcap_names::{Class, card_code, card_object, class_in, plain};
pub use crate::pages_netcap_scan::scrub_text;
use crate::pages_netcap_scan::{json_mime, run, strip_xssi, url_edits};
use crate::pyjson::Json;
use crate::refusal::Refusal;
use crate::secret_text::{common, prefixed, uuid};
use std::sync::Arc;

/// What a redacted value is replaced with.
pub const MASK: &str = "[REDACTED]";

/// Headers whose value is a URL: their query is masked like the entry's.
const URL_HEADERS: [&str; 5] = ["referer", "location", "content-location", "origin", ":path"];
/// Largest header object kept.
const MAX_HEADERS: usize = 256;
/// Longest string field other than a body.
const MAX_FIELD: usize = 8192;
/// Longest URL kept; a longer one ends the capture rather than being cut silently.
const MAX_URL: usize = 65_536;
/// Body kinds the worker may name as skipped.
const SKIPPED: [&str; 8] = [
    "binary",
    "not_requested",
    "filtered",
    "unavailable",
    "budget",
    "unparsed",
    "not_json",  // #13580 R1: only JSON bodies are kept.
    "too_large", // #13580 R5: a masked body over `max_body_bytes` is dropped whole.
];
/// A parsed JSON body nested deeper than this is dropped as `unparsed` (netcapture.js `MAX_DEPTH`).
const MAX_DEPTH: usize = 100;
/// Raw body text longer than this is dropped as `too_large` before any scan (R2): twice the largest body.
pub const SCAN_CAP: usize = 2 * crate::pages_netcap::MAX_BODY_BYTES as usize;
/// How many JSON-in-a-string layers are parsed and masked (R4).
pub(crate) const STRING_DEPTH: usize = 3;
/// Field names that name a pair object's secret, and the fields holding its value (R4, case-insensitive).
pub(crate) const NAME_FIELDS: [&str; 9] = [
    "name", "key", "id", "field", "param", "setting", "label", "header", "k",
];
const VALUE_FIELDS: [&str; 6] = ["value", "val", "v", "data", "text", "content"];
const TARGETS: [&str; 3] = ["tab", "iframe", "worker"];

/// Masked positions, by kind, as the summary reports them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Header values masked or scrubbed.
    pub headers: u64,
    /// Query values, user info and fragments masked.
    pub query: u64,
    /// Body values masked under a secret key or scrubbed from text.
    pub body_keys: u64,
}

/// What the request asked for, which bounds what an entry may carry.
#[derive(Debug, Clone)]
pub struct Limits {
    /// The capture's trace id, written on every entry.
    pub trace: String,
    /// `include_bodies`; when false every body is dropped.
    pub bodies: bool,
    /// `url_filter`: an entry whose origin plus path lacks it is dropped.
    pub url_filter: Option<String>,
    /// `max_body_bytes`.
    pub max_body: usize,
    /// #14102: the `page_headers` names and values this capture hides.
    pub masks: Arc<CaptureMasks>,
}

/// Origin plus path of `url`, the part `url_filter` is matched against.
pub fn filter_target(url: &str) -> &str {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    &url[..end]
}

fn mask_one(v: &mut Json) -> u64 {
    *v = Json::from(MASK);
    1
}

/// Is `value` under the name `name` a secret? Strong always; weak only as a non-[`plain`] string.
/// #14496: `card` when the name sits directly in a card object.
fn secret_json(name: &str, value: &Json, card: bool) -> bool {
    match class_in(name, card) {
        Some(Class::Strong) => true,
        Some(Class::Weak) => value.as_str().is_some_and(|s| !plain(s)),
        None => false,
    }
}

pub(crate) fn lower_in(name: &str, set: &[&str]) -> bool {
    set.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// Mask every secret in a parsed JSON value, at any depth; returns the count.
///
/// Why: a key names what its value is, and the consumer's IDs, dates and
/// numbers must survive (#13580 R3, R4, R6). What: a value under a secret
/// name ([`secret_json`]) is masked; in a pair object, the value field
/// ([`VALUE_FIELDS`]) beside a name field ([`NAME_FIELDS`]) holding a secret
/// name; in a 2-element array, the second element after a secret name. A
/// string that parses as a JSON object or array is masked inside, up to
/// `depth` layers, and re-serialized only when something was masked; any
/// other string but a UUID alone goes through [`scrub_text`]. GraphQL variables follow the
/// same rules as any object.
/// Test: `name_value_pairs_and_nested_json_strings_are_masked`, `a_hotel_payload_survives_byte_for_byte`.
pub fn redact_json(value: &mut Json, depth: usize) -> u64 {
    redact_in(value, depth, false)
}

/// [`redact_json`]; #14496: `card` when `value` is a card object ([`card_object`]), a list of
/// them, or JSON text of either, which makes a bare `number` or `exp` directly in it a secret name.
/// An object with a security code key of its own ([`card_code`]) is a card object too, in any key order.
fn redact_in(value: &mut Json, depth: usize, card: bool) -> u64 {
    match value {
        Json::Object(pairs) => {
            let card = card || pairs.iter().any(|(k, _)| card_code(k));
            let pair_name = pairs
                .iter()
                .filter(|(k, _)| lower_in(k, &NAME_FIELDS))
                .find_map(|(_, v)| v.as_str().filter(|n| class_in(n, card).is_some()))
                .map(str::to_owned);
            pairs
                .iter_mut()
                .map(|(k, v)| {
                    let beside = pair_name
                        .as_deref()
                        .is_some_and(|n| lower_in(k, &VALUE_FIELDS) && secret_json(n, v, card));
                    if secret_json(k, v, card) || beside {
                        mask_one(v)
                    } else {
                        redact_in(v, depth, card_object(k))
                    }
                })
                .sum()
        }
        Json::Array(items) => {
            if let [Json::Str(name), second] = items.as_mut_slice()
                && secret_json(name, second, card)
            {
                return mask_one(second);
            }
            items.iter_mut().map(|v| redact_in(v, depth, card)).sum()
        }
        Json::Str(s) => {
            if let Some(hits) = nested(s, depth, card) {
                return hits;
            }
            // A UUID alone is an ID (R6).
            if uuid(s.as_bytes()) {
                return 0;
            }
            let (text, hits) = scrub_text(s);
            if hits > 0 {
                *s = text;
            }
            hits
        }
        _ => 0,
    }
}

/// A string holding a JSON object or array, masked inside (#13580 R4); `None` when it is not one.
fn nested(s: &mut String, depth: usize, card: bool) -> Option<u64> {
    if depth == 0 || !s.trim_start().starts_with(['{', '[']) {
        return None;
    }
    let mut parsed = Json::parse(s.as_bytes()).ok()?;
    if too_deep(&parsed, 1) {
        return None;
    }
    let lost = u64::from(lossy(s, &parsed));
    let hits = lost + redact_in(&mut parsed, depth - 1, card);
    if hits > 0 {
        *s = parsed.dumps(false).ok()?;
    }
    Some(hits)
}

/// Did parsing the valid JSON `text` to `parsed` drop a value? Of a repeated key only the last
/// value is kept, so the text then holds one that no rule saw.
///
/// What: compares the colons outside the strings of `text`, one per member, with the members kept.
/// Test: `the_shared_text_table_gives_the_listed_bodies_and_urls`.
fn lossy(text: &str, parsed: &Json) -> bool {
    fn kept(v: &Json) -> usize {
        match v {
            Json::Object(pairs) => pairs.iter().map(|(_, x)| 1 + kept(x)).sum(),
            Json::Array(items) => items.iter().map(kept).sum(),
            _ => 0,
        }
    }
    let (mut members, mut quoted) = (0, false);
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b':' if !quoted => members += 1,
            _ => {}
        }
    }
    members != kept(parsed)
}

fn too_deep(v: &Json, depth: usize) -> bool {
    depth > MAX_DEPTH
        || match v {
            Json::Object(pairs) => pairs.iter().any(|(_, x)| too_deep(x, depth + 1)),
            Json::Array(items) => items.iter().any(|x| too_deep(x, depth + 1)),
            _ => false,
        }
}

/// A redacted body kept, or the `body_skipped` reason it was dropped.
#[derive(Debug, PartialEq, Eq)]
pub enum Body {
    /// The masked JSON text.
    Kept(String),
    /// Why it was dropped: `not_json`, `too_large` or `unparsed`.
    Skipped(&'static str),
}

/// One body redacted, or why it was dropped.
///
/// Why: only JSON carries the consumer's data, and every other body type
/// needs its own secret scanner (#13580 R1); a body cut at a byte count can
/// split a key from its value, so a large one is dropped whole (R5).
/// What: a body whose `mime` is not [`json_mime`] is `not_json`; raw text
/// over [`SCAN_CAP`] is `too_large` unscanned; it is parsed without an XSSI
/// prefix (`unparsed` when it does not parse or nests past [`MAX_DEPTH`]),
/// masked by [`redact_json`], kept byte-for-byte when nothing was masked and
/// parsing dropped nothing ([`lossy`]), re-serialized otherwise, and `too_large` when the result exceeds `max`.
/// Test: `an_unparsed_json_body_is_dropped_by_the_broker_pass_alone`,
/// `non_json_bodies_are_skipped_by_the_broker_pass_alone`,
/// `a_json_body_over_the_cap_is_dropped_whole_after_masking`.
pub fn redact_body(
    text: &str,
    mime: &str,
    max: usize,
    counts: &mut Counts,
) -> Result<Body, Refusal> {
    if !json_mime(mime) {
        return Ok(Body::Skipped("not_json"));
    }
    if text.len() > SCAN_CAP {
        return Ok(Body::Skipped("too_large"));
    }
    let inner = strip_xssi(text);
    if inner.trim().is_empty() {
        return Ok(Body::Kept(String::new()));
    }
    let mut parsed = match Json::parse(inner.as_bytes()) {
        Ok(parsed) if !too_deep(&parsed, 1) => parsed,
        _ => return Ok(Body::Skipped("unparsed")),
    };
    let lost = lossy(inner, &parsed);
    let hits = redact_json(&mut parsed, STRING_DEPTH) + u64::from(lost);
    counts.body_keys += hits;
    let out = if hits == 0 {
        inner.to_owned()
    } else {
        parsed.dumps(false).map_err(|_| refused())?
    };
    if out.len() > max {
        return Ok(Body::Skipped("too_large"));
    }
    Ok(Body::Kept(out))
}

/// A byte of a MIME type with parameters (`application/json; charset=utf-8`).
fn mime_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+' | b'.' | b'-' | b'_' | b';' | b'=' | b' ')
}

fn refused() -> Refusal {
    Refusal::new("BrowserRefused")
}

/// A URL through [`url_edits`], then every credential with a known prefix or form anywhere in it.
/// Each masked place counts in `counts.query`.
///
/// #13580 F2: a `ghp_`/`AKIA`/`sk_live_`/long-hex word in a path or under a plain query name.
/// Test: `known_format_credentials_in_urls_are_masked`,
/// `the_shared_text_table_gives_the_listed_bodies_and_urls`.
pub(crate) fn redact_url(url: &str, counts: &mut Counts) -> String {
    let (mut state, hits) = run(url, &[url_edits, prefixed, common]);
    // A prefix can hold the name that `common` needs, so both ways are read (see `scrub_text`).
    counts.query += hits + state.cover(&run(url, &[url_edits, common]).0);
    state.out
}

/// A header object redacted: denied names masked, URL values' queries masked,
/// every other value scrubbed. Null stays null; anything else is refused.
pub fn redact_headers(value: Option<&Json>, counts: &mut Counts) -> Result<Json, Refusal> {
    let pairs = match value {
        None | Some(Json::Null) => return Ok(Json::Null),
        Some(Json::Object(pairs)) if pairs.len() <= MAX_HEADERS => pairs,
        _ => return Err(refused()),
    };
    let mut out = Vec::with_capacity(pairs.len());
    for (name, v) in pairs {
        let Some(text) = v.as_str() else {
            return Err(refused());
        };
        if name.is_empty() || name.len() > 256 {
            return Err(refused());
        }
        let kept = if header_denied(name) {
            counts.headers += 1;
            MASK.to_owned()
        } else if URL_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            redact_url(text, counts)
        } else {
            let (scrubbed, hits) = scrub_text(text);
            counts.headers += hits;
            scrubbed
        };
        out.push((name.clone(), Json::Str(kept)));
    }
    Ok(Json::Object(out))
}

/// A short label (`resource_type`, `mime_type`): one outside `ok` or `max` is null, not an error.
fn label(v: Option<&Json>, max: usize, ok: fn(u8) -> bool) -> Result<Json, Refusal> {
    match v {
        None | Some(Json::Null) => Ok(Json::Null),
        Some(Json::Str(s)) if s.len() <= max && s.bytes().all(ok) => Ok(Json::from(s.as_str())),
        Some(Json::Str(_)) => Ok(Json::Null),
        _ => Err(refused()),
    }
}

fn short(v: Option<&Json>, max: usize, ok: fn(u8) -> bool) -> Result<Json, Refusal> {
    match v {
        None | Some(Json::Null) => Ok(Json::Null),
        Some(Json::Str(s)) if s.len() <= max && s.bytes().all(ok) => Ok(Json::from(s.as_str())),
        _ => Err(refused()),
    }
}

fn number(v: Option<&Json>, nullable: bool) -> Result<Json, Refusal> {
    let n = match v {
        Some(Json::Int(i)) if *i >= 0 => *i as f64,
        Some(Json::UInt(u)) => *u as f64,
        Some(Json::Float(f)) if f.is_finite() && *f >= 0.0 => *f,
        None | Some(Json::Null) if nullable => return Ok(Json::Null),
        _ => return Err(refused()),
    };
    Ok(Json::Float((n * 10.0).round() / 10.0))
}

fn text_field(v: Option<&Json>, counts: &mut Counts) -> Result<Json, Refusal> {
    match v {
        None | Some(Json::Null) => Ok(Json::Null),
        Some(Json::Str(s)) if s.len() <= MAX_FIELD => {
            let (out, hits) = scrub_text(s);
            counts.body_keys += hits;
            Ok(Json::Str(out))
        }
        _ => Err(refused()),
    }
}

/// The `Content-Type` of a raw header object, or "".
fn content_type(headers: Option<&Json>) -> &str {
    match headers {
        Some(Json::Object(pairs)) => pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .and_then(|(_, v)| v.as_str())
            .unwrap_or_default(),
        _ => "",
    }
}

/// One body: dropped unless asked for, else through [`redact_body`] (#13580 R1, R5).
/// A drop sets `body_skipped` (a `not_json` mark never overrides another
/// reason) and `too_large` also sets `body_truncated`.
fn body(
    v: Option<&Json>,
    mime: &str,
    limits: &Limits,
    counts: &mut Counts,
    marks: (&mut bool, &mut Json),
) -> Result<Json, Refusal> {
    let (cut, skipped) = marks;
    let text = match v {
        None | Some(Json::Null) => return Ok(Json::Null),
        Some(Json::Str(s)) => s,
        _ => return Err(refused()),
    };
    if !limits.bodies {
        return Ok(Json::Null);
    }
    match redact_body(text, mime, limits.max_body, counts)? {
        Body::Kept(out) => Ok(Json::Str(out)),
        Body::Skipped(why) => {
            if why != "not_json" || *skipped == Json::Null {
                *skipped = Json::from(why);
            }
            *cut |= why == "too_large";
            Ok(Json::Null)
        }
    }
}

/// One worker entry rebuilt from the contract's keys and redacted, `None` when
/// `url_filter` excludes it or its URL is not http(s) or ws(s).
///
/// Why: the broker writes nothing it did not rebuild itself, so a worker that
/// sent more than the contract, or sent it unredacted, cannot leak it (#13580).
/// What: keeps `trace_id`, `seq`, `target`, `method`, the [`redact_url`] URL,
/// `resource_type`, `status`, `status_text`, `mime_type`, both header objects
/// through [`redact_headers`], both bodies through [`redact_body`],
/// `body_skipped`, `body_truncated`, `encoded_bytes`,
/// `started_ms`, `duration_ms` and `failed`. A wrong type is `BrowserRefused`.
/// #14102: [`CaptureMasks::entry`] hides the active request headers
/// before the rules here; it is the second check, after the extension's own.
/// Test: `an_active_header_is_masked_in_every_place`,
/// `the_broker_pass_alone_strips_a_canary_from_every_place`,
/// `the_broker_drops_what_the_request_did_not_ask_for`, `a_redaction_error_leaves_no_file`.
pub fn entry(
    raw: &Json,
    seq: usize,
    limits: &Limits,
    counts: &mut Counts,
) -> Result<Option<Json>, Refusal> {
    let url = match raw.get("url") {
        Some(Json::Str(u)) if u.len() <= MAX_URL => u.as_str(),
        _ => return Err(refused()),
    };
    let web = ["https://", "http://", "wss://", "ws://"];
    if !web.iter().any(|p| url.starts_with(p)) {
        return Ok(None);
    }
    if let Some(filter) = &limits.url_filter
        && !filter_target(url).contains(filter.as_str())
    {
        return Ok(None);
    }
    // #14102: before every other broker rule, so none here cuts a value and keeps its tail.
    // The extension's rules ran earlier, so it must mask the values first (see `CaptureMasks`).
    let masked = limits.masks.entry(raw, counts);
    let raw = masked.as_ref().unwrap_or(raw);
    let url = raw.get("url").and_then(Json::as_str).ok_or_else(refused)?;
    let target = raw.get("target").and_then(Json::as_str);
    let target = target.filter(|t| TARGETS.contains(t)).ok_or_else(refused)?;
    let method = short(raw.get("method"), 16, |b| {
        b.is_ascii_uppercase() || b == b'-'
    })?;
    if method == Json::Null {
        return Err(refused());
    }
    let status = match raw.get("status") {
        None | Some(Json::Null) => Json::Null,
        Some(Json::Int(s)) if (0..=999).contains(s) => Json::Int(*s),
        _ => return Err(refused()),
    };
    let mut skipped = match raw.get("body_skipped") {
        None | Some(Json::Null) => Json::Null,
        Some(Json::Str(s)) if SKIPPED.contains(&s.as_str()) => Json::from(s.as_str()),
        _ => return Err(refused()),
    };
    let mut cut = match raw.get("body_truncated") {
        Some(Json::Bool(b)) => *b,
        None => false,
        _ => return Err(refused()),
    };
    let encoded = match raw.get("encoded_bytes") {
        None | Some(Json::Null) => Json::Null,
        Some(Json::Int(n)) if *n >= 0 => Json::Int(*n),
        _ => return Err(refused()),
    };
    let request_headers = redact_headers(raw.get("request_headers"), counts)?;
    let response_headers = redact_headers(raw.get("response_headers"), counts)?;
    let request_type = content_type(raw.get("request_headers"));
    let request_body = body(
        raw.get("request_body"),
        request_type,
        limits,
        counts,
        (&mut cut, &mut skipped),
    )?;
    let response_type = raw
        .get("mime_type")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let response_body = body(
        raw.get("response_body"),
        response_type,
        limits,
        counts,
        (&mut cut, &mut skipped),
    )?;
    Ok(Some(Json::object([
        ("trace_id", Json::from(limits.trace.as_str())),
        ("seq", Json::Int(i64::try_from(seq).unwrap_or(i64::MAX))),
        ("target", Json::from(target)),
        ("method", method),
        ("url", Json::Str(redact_url(url, counts))),
        (
            "resource_type",
            label(raw.get("resource_type"), 32, |b| b.is_ascii_alphanumeric())?,
        ),
        ("status", status),
        ("status_text", text_field(raw.get("status_text"), counts)?),
        ("mime_type", label(raw.get("mime_type"), 128, mime_byte)?),
        ("request_headers", request_headers),
        ("response_headers", response_headers),
        ("request_body", request_body),
        ("response_body", response_body),
        ("body_skipped", skipped),
        ("body_truncated", Json::Bool(cut)),
        ("encoded_bytes", encoded),
        ("started_ms", number(raw.get("started_ms"), false)?),
        ("duration_ms", number(raw.get("duration_ms"), true)?),
        ("failed", text_field(raw.get("failed"), counts)?),
    ])))
}
