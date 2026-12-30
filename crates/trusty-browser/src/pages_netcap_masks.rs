//! What a `page_capture_network` file must hide of the extra request headers (#14102).
//!
//! Why: the shared redaction rules know secrets by common names and shapes; a
//! header set by `page_headers` may have any name, and a server may echo its
//! value anywhere. What: [`CaptureMasks`] is one capture's list of active
//! names and values. `headers::ActiveHeaders` fills it, at the start and with
//! every later set, and nothing removes from it, so a clear during the capture
//! cannot unmask what was already recorded. [`CaptureMasks::entry`] masks one
//! raw worker entry before any other broker rule runs.
//!
//! This is the second check. The extension redacts before it sends an entry,
//! and its rules can cut a value (`token=CANARY one two` becomes
//! `token=[REDACTED] one two`); the broker cannot recognise the rest. So the
//! extension must mask the values first, as `headers.rs` asks of it.
//!
//! Found: the value as it is, percent-encoded (repeated too, `+` for a space)
//! and JSON-escaped; after an authorization scheme such as `Bearer`, also the
//! part that follows alone. Not found: base64, hex, a hash, HTML entities,
//! changed letter case, and a value split over several fields.
//!
//! Limits of the part after a scheme (#14102 D6): only the schemes in
//! `SCHEMES` are split, so after `Api-Key`, `JWT`, `SSWS` or `Negotiate` only
//! the whole value is found; the user and password inside a `Basic` value and
//! the single parameters of a `Digest` value are not found on their own. A
//! short value or part masks unrelated text: `Token 200` hides every 200, and
//! a capture whose status is 200 is then refused. That fails closed.
//! Test: `src/pages_netcap_masks_tests.rs`.

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use trusty_secrets::SecretValue;

use crate::pages_netcap_names::{normalize, percent_decode};
use crate::pages_netcap_redact::{Counts, MASK, NAME_FIELDS, SCAN_CAP, STRING_DEPTH, lower_in};
use crate::pages_netcap_scan::strip_xssi;
use crate::pyjson::Json;

/// The authorization schemes whose credential is a secret without the scheme.
const SCHEMES: [&str; 6] = ["apikey", "basic", "bearer", "digest", "dpop", "token"];

struct Mask {
    /// The name as `normalize` writes it, so `xPreviewId` is `X-Preview-Id`.
    name: String,
    value: SecretValue,
}

/// One capture's header names and values; `Debug` shows neither.
#[derive(Default)]
pub(crate) struct CaptureMasks(Mutex<Vec<Mask>>);

impl fmt::Debug for CaptureMasks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CaptureMasks(<redacted>)")
    }
}

impl CaptureMasks {
    fn list(&self) -> MutexGuard<'_, Vec<Mask>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hide `name` and `value` for the rest of this capture.
    ///
    /// What: of a `Bearer <token>` value the token alone is hidden as well,
    /// since a server may echo only that. A mask already listed is not added
    /// again, because each one costs a scan of every text (#14102 D5).
    /// Test: `the_part_after_a_scheme_is_masked_alone`,
    /// `a_repeated_set_adds_no_second_mask`.
    pub(crate) fn add(&self, name: &str, value: &SecretValue) {
        // An empty value would match at every position.
        if value.is_empty() {
            return;
        }
        let mut list = self.list();
        let mut push = |value: SecretValue| {
            let name = normalize(name);
            let same = |m: &Mask| m.name == name && m.value.expose() == value.expose();
            if !list.iter().any(same) {
                list.push(Mask { name, value });
            }
        };
        push(value.clone());
        if let Some((scheme, rest)) = value.expose().split_once(' ')
            && lower_in(scheme, &SCHEMES)
            && !rest.trim_start().is_empty()
        {
            push(SecretValue::new(rest.trim_start()));
        }
    }

    /// `text` with every exact value masked, or the mask alone past [`MAX_WORK`] steps (#11213).
    ///
    /// Why: a page writes console text, so its cost needs a bound, as `header_masks.js` has one.
    /// Test: `the_shared_table_gives_the_listed_answers`,
    /// `hostile_64_kib_texts_end_in_bounded_time` in `src/console_text_tests.rs`.
    pub(crate) fn text(&self, text: &str) -> String {
        let (list, mut out, mut work) = (self.list(), text.to_owned(), MAX_WORK);
        mask_within(&list, &mut out, &mut work);
        if work == 0 { MASK.to_owned() } else { out }
    }

    /// `raw` with every active name's value and every exact value masked;
    /// `None` when no header was active.
    ///
    /// What: a header named like an active one is masked whole. URLs lose the
    /// value and any parameter with an active name; bodies are masked as
    /// parsed JSON; every other string loses the value. A body that is not
    /// JSON is left as it is, because `redact_body` drops it.
    /// Test: `an_active_header_is_masked_in_every_place`.
    pub(crate) fn entry(&self, raw: &Json, counts: &mut Counts) -> Option<Json> {
        let list = self.list();
        let Json::Object(pairs) = raw else {
            return None;
        };
        if list.is_empty() {
            return None;
        }
        let mut out = pairs.clone();
        for (key, v) in &mut out {
            match (key.as_str(), v) {
                ("request_headers" | "response_headers", Json::Object(headers)) => {
                    counts.headers += mask_headers(&list, headers);
                }
                ("request_body" | "response_body", Json::Str(s)) => {
                    counts.body_keys += mask_body(&list, s);
                }
                ("url", Json::Str(s)) => counts.query += mask_url(&list, s),
                (_, v) => counts.body_keys += mask_json(&list, v, 0),
            }
        }
        Some(Json::Object(out))
    }
}

fn named(list: &[Mask], name: &str) -> bool {
    let norm = normalize(name);
    !norm.is_empty() && list.iter().any(|m| m.name == norm)
}

fn mask_headers(list: &[Mask], headers: &mut [(String, Json)]) -> u64 {
    let mut hits = 0;
    for (name, value) in headers {
        if named(list, name) {
            *value = Json::from(MASK);
            hits += 1;
        } else if let Json::Str(s) = value {
            hits += mask_url(list, s);
        }
        hits += mask_text(list, name);
    }
    hits
}

/// The value anywhere, then the value of each `name=value` parameter with an active name.
fn mask_url(list: &[Mask], url: &mut String) -> u64 {
    let mut hits = mask_text(list, url);
    let mut out = String::with_capacity(url.len());
    for part in url.split_inclusive(['?', '&', ';', '#']) {
        let end = part.trim_end_matches(['?', '&', ';', '#']);
        match end.split_once('=') {
            Some((name, value)) if value != MASK && named(list, &percent_decode(name)) => {
                hits += 1;
                out.push_str(&format!("{name}={MASK}{}", &part[end.len()..]));
            }
            _ => out.push_str(part),
        }
    }
    *url = out;
    hits
}

fn mask_body(list: &[Mask], text: &mut String) -> u64 {
    // A longer body is dropped whole by `redact_body`.
    if text.len() > SCAN_CAP {
        return 0;
    }
    let Ok(mut parsed) = Json::parse(strip_xssi(text).as_bytes()) else {
        return 0;
    };
    let hits = mask_json(list, &mut parsed, STRING_DEPTH);
    if hits > 0 {
        // Text that cannot be written back is emptied, never kept unmasked.
        *text = parsed.dumps(false).unwrap_or_default();
    }
    hits
}

/// Mask a JSON value in place; `depth` layers of JSON in strings are parsed.
///
/// What: a member with an active name, the other members of an object whose
/// name field holds one (`{"name": .., "value": ..}`), the second of a
/// `[name, value]` pair, a number equal to the value, and the exact value in
/// any string or key. Test: `a_json_body_is_masked_by_name_and_by_value`.
fn mask_json(list: &[Mask], value: &mut Json, depth: usize) -> u64 {
    let whole = |v: &mut Json| {
        *v = Json::from(MASK);
        1
    };
    match value {
        Json::Object(pairs) => {
            let is_name = |k: &str, v: &Json| {
                lower_in(k, &NAME_FIELDS) && v.as_str().is_some_and(|n| named(list, n))
            };
            let paired = pairs.iter().any(|(k, v)| is_name(k, v));
            let mut hits = 0;
            for (k, v) in pairs {
                hits += if named(list, k) || (paired && !is_name(k, v)) {
                    whole(v)
                } else {
                    mask_json(list, v, depth)
                };
                hits += mask_text(list, k);
            }
            hits
        }
        Json::Array(items) => {
            if let [Json::Str(name), second] = items.as_mut_slice()
                && named(list, name)
            {
                return whole(second);
            }
            items.iter_mut().map(|v| mask_json(list, v, depth)).sum()
        }
        Json::Str(s) => {
            let mut hits = 0;
            if depth > 0
                && s.trim_start().starts_with(['{', '['])
                && let Ok(mut inner) = Json::parse(s.as_bytes())
            {
                hits = mask_json(list, &mut inner, depth - 1);
                if hits > 0 {
                    *s = inner.dumps(false).unwrap_or_default();
                }
            }
            hits + mask_text(list, s)
        }
        Json::Int(_) | Json::UInt(_) | Json::Float(_) => {
            // As numbers, so `1e3` or a rounded long number is still found.
            let number = |t: &str| t.parse::<f64>().ok();
            let seen = value.dumps(false).ok().and_then(|t| number(&t));
            let same = |m: &Mask| seen.is_some() && number(m.value.expose()) == seen;
            if list.iter().any(same) {
                whole(value)
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// Replace every exact value in `text`, the longest first; returns how many.
///
/// Test: `the_value_is_found_in_its_encoded_forms`.
fn mask_text(list: &[Mask], text: &mut String) -> u64 {
    mask_within(list, text, &mut { usize::MAX })
}

/// Most steps [`CaptureMasks::text`] spends on one text.
const MAX_WORK: usize = 4_000_000;

/// [`mask_text`] that spends `work`, one step per position tried, and stops at zero.
fn mask_within(list: &[Mask], text: &mut String, work: &mut usize) -> u64 {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at, mut hits) = (String::new(), 0, 0, 0u64);
    while at < b.len() {
        let end = list
            .iter()
            .filter_map(|m| match_end(b, at, m.value.expose().as_bytes(), work))
            .max();
        // A value is ASCII, so a match starts and ends on char boundaries.
        match end {
            Some(end) => {
                out.push_str(&text[copied..at]);
                out.push_str(MASK);
                (copied, at) = (end, end);
                hits += 1;
            }
            None => at += 1,
        }
    }
    if hits > 0 {
        out.push_str(&text[copied..]);
        *text = out;
    }
    hits
}

/// Where the longest spelling of `value` starting at `at` ends, if one does.
///
/// Why: one byte may be written several ways and `%25` is ambiguous, so every
/// reading is followed. What: advances the set of reachable positions one
/// value byte at a time.
fn match_end(text: &[u8], at: usize, value: &[u8], work: &mut usize) -> Option<usize> {
    let mut reached = vec![at];
    for want in value {
        let mut next = Vec::new();
        *work = work.saturating_sub(reached.len());
        if *work == 0 {
            return None;
        }
        for from in reached {
            spellings(text, from, *want, &mut next);
        }
        next.sort_unstable();
        next.dedup();
        if next.is_empty() {
            return None;
        }
        reached = next;
    }
    reached.into_iter().max()
}

/// Most backslashes read as one escape: a quote four JSON layers deep has 15.
const MAX_ESCAPE: usize = 16;

/// The positions after each spelling of the byte `want` at `at`: itself, `+`
/// for a space, `%XX` with any number of `%25` layers, and a JSON escape
/// behind at most [`MAX_ESCAPE`] backslashes.
///
/// Why: this runs at every byte of page-controlled text, so an unbounded run
/// of backslashes would cost its length squared. Deeper JSON nesting is not
/// matched: a quote past four layers, a backslash in the value past three.
/// Test: `a_long_run_of_backslashes_is_scanned_in_bounded_time`,
/// `a_quote_four_layers_deep_is_matched`.
fn spellings(text: &[u8], at: usize, want: u8, out: &mut Vec<usize>) {
    let Some(first) = text.get(at) else { return };
    let hex = |i: usize| {
        let pair = text.get(i..i + 2)?;
        let digit = |b: u8| char::from(b).to_digit(16);
        Some(digit(pair[0])? * 16 + digit(pair[1])?)
    };
    if *first == want || (want == b' ' && *first == b'+') {
        out.push(at + 1);
    }
    if *first == b'%' {
        let mut i = at + 1;
        loop {
            if hex(i) == Some(u32::from(want)) {
                out.push(i + 2);
            }
            if hex(i) != Some(0x25) {
                break;
            }
            i += 2;
        }
    }
    if *first == b'\\' {
        let escape = text[at..].iter().take(MAX_ESCAPE);
        let run = escape.take_while(|b| **b == b'\\').count();
        let after = at + run;
        if want == b'\\' {
            let doubled = [2, 4, 8].into_iter().filter(|n| *n <= run);
            out.extend(doubled.map(|n| at + n));
        } else if matches!(want, b'"' | b'/') && text.get(after) == Some(&want) {
            out.push(after + 1);
        }
        if text.get(after..after + 3) == Some(b"u00") && hex(after + 3) == Some(u32::from(want)) {
            out.push(after + 5);
        }
    }
}

#[cfg(test)]
#[path = "pages_netcap_masks_tests.rs"]
mod tests;
