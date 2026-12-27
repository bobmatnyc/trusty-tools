//! Text scanners of the broker's `page_capture_network` redaction pass (#13580).
//!
//! Why: a header value, a URL or a JSON string can carry a secret in many
//! shapes, and the broker must strip each of them whatever the extension did;
//! `extension/netcapture.js` mirrors every rule here.
//! What: [`json_mime`] names the only bodies kept (R1); [`redact_url`] keeps
//! IDs, dates and slugs and masks secret-named query and `;name=value` values,
//! JWTs and opaque tokens ([`tokenish`]); [`scrub_text`] masks, in order, URLs
//! found in text, JWTs, keyed `name=value` / `name: value` secrets and
//! `Bearer`/`Basic` credentials, then runs trusty-common's `scrub_secret_like`.
//! Name rules live in `pages_netcap_names`. Every scanner is linear (R2).
//! Test: `short_secret_keys_and_jwt_values_are_masked`,
//! `url_strings_inside_bodies_get_url_masking`,
//! `url_path_parameters_and_token_segments_are_masked`,
//! `a_repeated_jwt_prefix_body_is_redacted_in_linear_time` in `src/pages_netcap_tests.rs`.

use std::borrow::Cow;

use trusty_common::catchup::secret_scrub::scrub_secret_like;

use crate::pages_netcap_names::{class, masks_text, percent_decode};
use crate::pages_netcap_redact::{Counts, MASK};

/// A path segment or bare query word this long, mixing upper, lower and digits, is an opaque token (R6).
const TOKEN_MIN: usize = 32;

fn b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

pub(crate) fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Length of the JWT opening `bytes` (`eyJ`, 5+ base64url, `.`, 5+ base64url, then an optional `.` signature).
fn jwt_len(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"eyJ") {
        return None;
    }
    let run = |from: usize| {
        bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|b| b64url(**b))
            .count()
    };
    let head = run(3);
    if head < 5 || bytes.get(3 + head) != Some(&b'.') {
        return None;
    }
    let body = run(4 + head);
    if body < 5 {
        return None;
    }
    let mut end = 4 + head + body;
    if bytes.get(end) == Some(&b'.') {
        end += 1 + run(end + 1);
    }
    Some(end)
}

/// A whole JWT, or an opaque token: [`TOKEN_MIN`]+ base64url bytes with an upper, a lower and a digit (R6).
///
/// UUIDs, numeric IDs, 40-hex commit IDs and slugs lack an upper-case letter or the length, so they are kept.
pub fn tokenish(text: &str) -> bool {
    let b = text.as_bytes();
    jwt_len(b) == Some(b.len())
        || (b.len() >= TOKEN_MIN
            && b.iter().all(|c| b64url(*c))
            && b.iter().any(u8::is_ascii_digit)
            && b.iter().any(u8::is_ascii_uppercase)
            && b.iter().any(u8::is_ascii_lowercase))
}

/// Does `text` hold a JWT anywhere?
fn has_jwt(text: &str) -> bool {
    scrub_jwts(text).1 > 0
}

/// `name=value` with the value masked when the decoded name is secret ([`masks_text`]) or the
/// decoded value is token-shaped or holds a JWT; a bare token-shaped word masked; else kept.
fn mask_pair(pair: &str, counts: &mut Counts) -> String {
    let (name, value) = match pair.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (pair, None),
    };
    let secret = match value {
        Some("") => false,
        Some(v) => {
            let value = percent_decode(v);
            masks_text(&percent_decode(name), &value) || tokenish(&value) || has_jwt(&value)
        }
        None => tokenish(&percent_decode(name)),
    };
    if !secret {
        return pair.to_owned();
    }
    counts.query += 1;
    match value {
        Some(_) => format!("{name}={MASK}"),
        None => MASK.to_owned(),
    }
}

/// `url` with user info and fragment dropped, secret query values and
/// `;name=value` path parameters masked, and token-shaped path segments masked.
///
/// Why: a URL carries session ids and signed tokens in its query and its path
/// (#13580 S4, S6), but the consumer needs its IDs and dates (R6). What: names
/// are percent-decoded and kept; a value is masked by [`mask_pair`]; a path
/// segment only when [`tokenish`]. A path-only URL (the HTTP/2 `:path`) is
/// masked the same way. Each mask counts once in `counts.query`.
/// Test: `secret_query_values_are_masked_and_others_kept`,
/// `url_path_parameters_and_token_segments_are_masked`, `a_hotel_payload_survives_byte_for_byte`.
pub fn redact_url(url: &str, counts: &mut Counts) -> String {
    let head = match url.split_once('#') {
        Some((h, _)) => {
            counts.query += 1;
            h
        }
        None => url,
    };
    let (base, query) = match head.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (head, None),
    };
    let (prefix, path) = match base.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(end);
            let host = match authority.rsplit_once('@') {
                Some((_, host)) => {
                    counts.query += 1;
                    host
                }
                None => authority,
            };
            (format!("{scheme}://{host}"), path)
        }
        None => (String::new(), base),
    };
    let segments: Vec<String> = path
        .split('/')
        .map(|seg| {
            let mut parts = seg.split(';');
            let first = parts.next().unwrap_or_default();
            let mut out = if tokenish(&percent_decode(first)) {
                counts.query += 1;
                MASK.to_owned()
            } else {
                first.to_owned()
            };
            for param in parts {
                out.push(';');
                out.push_str(&mask_pair(param, counts));
            }
            out
        })
        .collect();
    let masked = format!("{prefix}{}", segments.join("/"));
    let Some(query) = query else {
        return masked;
    };
    let pairs: Vec<String> = query.split('&').map(|p| mask_pair(p, counts)).collect();
    format!("{masked}?{}", pairs.join("&"))
}

/// Is a body of this MIME type kept? `application/json` or any `*/*+json`, parameters allowed (R1).
///
/// Test: `only_json_bodies_are_kept`.
pub fn json_mime(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    let lower = essence.to_ascii_lowercase();
    let Some((kind, sub)) = lower.split_once('/') else {
        return false;
    };
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    token(kind)
        && token(sub)
        && ((kind == "application" && sub == "json") || (sub.len() > 5 && sub.ends_with("+json")))
}

/// `text` without an XSSI prefix (`)]}'` and the rest of its line).
pub fn strip_xssi(text: &str) -> &str {
    let t = text.trim_start();
    match t.strip_prefix(")]}'") {
        Some(rest) => rest.split_once('\n').map_or("", |(_, after)| after),
        None => text,
    }
}

/// Each `http(s)://` or `ws(s)://` URL in `text` through [`redact_url`] (#13580 S5).
fn scrub_urls(text: &str) -> (String, u64) {
    let b = text.as_bytes();
    let (mut out, mut copied, mut hits) = (String::with_capacity(text.len()), 0, 0u64);
    for (at, _) in text.match_indices("://") {
        if at < copied {
            continue;
        }
        let start = at - b[..at].iter().rev().take_while(|c| word(**c)).count();
        let scheme = text[start..at].to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
            continue;
        }
        let end = text[at + 3..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | '\\'))
            .map_or(text.len(), |(i, _)| at + 3 + i);
        if end == at + 3 {
            continue;
        }
        let mut c = Counts::default();
        let masked = redact_url(&text[start..end], &mut c);
        if c.query > 0 {
            hits += 1;
        }
        out.push_str(&text[copied..start]);
        out.push_str(&masked);
        copied = end;
    }
    out.push_str(&text[copied..]);
    (out, hits)
}

/// Every JWT in `text` masked (#13580 S1).
///
/// R2: a JWT starts only where a base64url run starts, and a run that is not
/// one is skipped whole, so each byte is read a bounded number of times.
fn scrub_jwts(text: &str) -> (String, u64) {
    let b = text.as_bytes();
    let (mut out, mut copied, mut hits, mut i) = (String::with_capacity(text.len()), 0, 0u64, 0);
    while i < b.len() {
        if !b64url(b[i]) {
            i += 1;
            continue;
        }
        match jwt_len(&b[i..]) {
            Some(n) => {
                out.push_str(&text[copied..i]);
                out.push_str(MASK);
                hits += 1;
                i += n;
                copied = i;
            }
            None => i += b[i..].iter().take_while(|c| b64url(**c)).count(),
        }
    }
    out.push_str(&text[copied..]);
    (out, hits)
}

/// `text` through every scanner in the module order; returns it and how many spans changed.
///
/// Test: `the_broker_pass_alone_strips_a_canary_from_every_place`,
/// `url_strings_inside_bodies_get_url_masking`, `a_repeated_jwt_prefix_body_is_redacted_in_linear_time`.
pub fn scrub_text(text: &str) -> (String, u64) {
    let mut hits = 0;
    let mut out = text.to_owned();
    for pass in [scrub_urls, scrub_jwts, scrub_keyed] {
        let (next, n) = pass(&out);
        hits += n;
        out = next;
    }
    let scrubbed = scrub_secret_like(&out);
    if scrubbed != out {
        hits += 1;
    }
    (scrubbed.into_owned(), hits)
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Ends a masked value: a delimiter of form, cookie, JSON or header text.
fn value_end(b: u8) -> bool {
    matches!(
        b,
        b'&' | b';' | b',' | b'"' | b'\'' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t'
    )
}

/// Where a bracketed name goes on after its first word ending at `from` (`card[number]`,
/// `card%5Bnumber%5D`), over at most 4 brackets so a scan stays linear (R2); `from` when none follows (#14496).
fn brackets(bytes: &[u8], from: usize) -> usize {
    let mark = |at: usize, plain: u8, hex: u8| match bytes.get(at..) {
        Some([c, ..]) if *c == plain => 1,
        Some([b'%', b'5', c, ..]) if c.eq_ignore_ascii_case(&hex) => 3,
        _ => 0,
    };
    let mut end = from;
    for _ in 0..4 {
        let open = mark(end, b'[', b'b');
        let inner = end + open;
        let word = bytes[inner..].iter().take_while(|b| word_byte(**b));
        let shut = inner + word.count();
        let close = mark(shut, b']', b'd');
        if open == 0 || close == 0 {
            break;
        }
        end = shut + close;
    }
    end
}

/// Where the value after the name ending at `from` starts: past an optional quote, a `=` or
/// `:` between whitespace, and an optional quote. `None` when no separator follows.
fn value_start(bytes: &[u8], from: usize) -> Option<usize> {
    let quote = |j: usize| usize::from(matches!(bytes.get(j), Some(b'"' | b'\'')));
    let blank = |j: usize| {
        let rest = bytes[j..].iter();
        j + rest.take_while(|b| b.is_ascii_whitespace()).count()
    };
    let at = blank(from + quote(from));
    if !matches!(bytes.get(at), Some(b'=' | b':')) {
        return None;
    }
    let start = blank(at + 1);
    Some(start + quote(start))
}

/// The keyed `name=value` / `name: value` and credential-scheme part of
/// [`scrub_text`]; a value already masked is left alone. R8: whitespace,
/// newlines included, may sit on either side of the separator (`token:\nX`).
/// #14496: a bracketed name ([`brackets`]) is read whole first, then its first word alone.
fn scrub_keyed(text: &str) -> (String, u64) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied, mut hits) = (0, 0, 0u64);
    while i < bytes.len() {
        if !word_byte(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && word_byte(bytes[i]) {
            i += 1;
        }
        // Word bytes are ASCII, so `start..i` lies on char boundaries.
        let mut word = Cow::Borrowed(&text[start..i]);
        let full = brackets(bytes, i);
        if full > i {
            let name = percent_decode(&text[start..full]);
            if class(&name).is_some() && value_start(bytes, full).is_some() {
                (word, i) = (Cow::Owned(name), full);
            }
        }
        let scheme = word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic");
        let mut j = i;
        if scheme {
            if j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            } else {
                continue;
            }
        } else if class(&word).is_some() {
            let Some(value) = value_start(bytes, i) else {
                continue;
            };
            j = value;
        } else {
            continue;
        }
        if text[j..].starts_with(MASK) {
            i = j + MASK.len();
            continue;
        }
        let from = j;
        while j < bytes.len() && !value_end(bytes[j]) {
            j += 1;
        }
        // A value is read once: masked, or (a weak name's plain word) skipped whole.
        let whole = text.is_char_boundary(from) && text.is_char_boundary(j);
        if j > from && whole && (scheme || masks_text(&word, &text[from..j])) {
            out.push_str(&text[copied..from]);
            out.push_str(MASK);
            copied = j;
            hits += 1;
        }
        i = j.max(i);
    }
    out.push_str(&text[copied..]);
    (out, hits)
}
