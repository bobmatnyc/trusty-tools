//! Text scanners of the broker's `page_capture_network` redaction pass (#13580).
//!
//! Why: a header value, a URL or a JSON string can carry a secret in many
//! shapes, and the broker must strip each of them whatever the extension did;
//! `extension/netcapture.js` mirrors every rule here.
//! What: [`json_mime`] names the only bodies kept (R1); [`url_edits`] keeps
//! IDs, dates and slugs and masks secret-named query and `;name=value` values,
//! JWTs and opaque tokens ([`tokenish`]); [`scrub_text`] masks, in order, PEM
//! private keys, URLs found in text, JWTs, keyed secrets and `Bearer`/`Basic`
//! credentials, URLs of other schemes, provider prefixes, unnamed tokens and card
//! numbers (the shapes in `secret_text`), then what trusty-common's `scrub_secret_like` replaces; the rules
//! before those shapes ([`OLDER`]) read the same text, and what they hide is hidden too.
//! Name rules live in `pages_netcap_names`. Every scanner is linear (R2).
//! Test: `short_secret_keys_and_jwt_values_are_masked`,
//! `url_strings_inside_bodies_get_url_masking`,
//! `url_path_parameters_and_token_segments_are_masked`,
//! `a_repeated_jwt_prefix_body_is_redacted_in_linear_time` in `src/pages_netcap_tests.rs`.

use std::borrow::Cow;

use crate::pages_netcap_names::{class, masks_text, percent_decode};
use crate::pages_netcap_redact::MASK;
use crate::secret_edits::{Edit, Shown, mask};
use crate::secret_names::keyed_spans;
use crate::secret_text::{cards, coded, common, joined, opaque, other_urls, pem, prefixed};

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
    !jwts(text).is_empty()
}

/// The masked part of `name=value`: the value when the decoded name is secret ([`masks_text`]) or
/// the decoded value is token-shaped or holds a JWT; a bare token-shaped word whole; else `None`.
fn pair_edit(pair: &str) -> Option<Edit> {
    let from = match pair.split_once('=') {
        Some((_, "")) => return None,
        Some((name, v)) => {
            let value = percent_decode(v);
            let secret = masks_text(&percent_decode(name), &value);
            (secret || tokenish(&value) || has_jwt(&value)).then_some(name.len() + 1)
        }
        None => tokenish(&percent_decode(pair)).then_some(0),
    };
    from.map(|from| mask(from, pair.len()))
}

/// The parts of a URL that `pages_netcap_redact::redact_url` changes first: user info and the
/// fragment dropped, secret query values and `;name=value` path parameters masked, and token-shaped
/// path segments masked.
///
/// Why: a URL carries session ids and signed tokens in its query and its path
/// (#13580 S4, S6), but the consumer needs its IDs and dates (R6). What: names are
/// percent-decoded and kept; a value is masked by [`pair_edit`]; a path segment only when
/// [`tokenish`]. A path-only URL (the HTTP/2 `:path`) is masked the same way.
/// Test: `secret_query_values_are_masked_and_others_kept`,
/// `url_path_parameters_and_token_segments_are_masked`, `a_hotel_payload_survives_byte_for_byte`.
pub(crate) fn url_edits(url: &str) -> Vec<Edit> {
    let drop = |from, to| Edit { from, to, by: "" };
    let shift = |at: usize, e: Edit| Edit {
        from: at + e.from,
        to: at + e.to,
        ..e
    };
    let mut edits = Vec::new();
    let head = url.split('#').next().unwrap_or_default();
    let base = head.split('?').next().unwrap_or_default();
    let mut at = 0;
    if let Some(mark) = base.find("://") {
        let host = mark + 3;
        at = base[host..].find('/').map_or(base.len(), |i| host + i);
        if let Some(user) = base[host..at].rfind('@') {
            edits.push(drop(host, host + user + 1));
        }
    }
    for segment in base[at..].split('/') {
        for (i, part) in segment.split(';').enumerate() {
            let found = if i == 0 {
                tokenish(&percent_decode(part)).then(|| mask(0, part.len()))
            } else {
                pair_edit(part)
            };
            edits.extend(found.map(|e| shift(at, e)));
            at += part.len() + 1;
        }
    }
    if head.len() > base.len() {
        at = base.len() + 1;
        for pair in head[at..].split('&') {
            edits.extend(pair_edit(pair).map(|e| shift(at, e)));
            at += pair.len() + 1;
        }
    }
    if url.len() > head.len() {
        edits.push(drop(head.len(), url.len()));
    }
    edits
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

/// The [`url_edits`] of each `http(s)://` or `ws(s)://` URL in `text` (#13580 S5).
fn urls(text: &str) -> Vec<Edit> {
    let b = text.as_bytes();
    let (mut edits, mut done) = (Vec::new(), 0);
    for (at, _) in text.match_indices("://") {
        if at < done {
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
        let found = url_edits(&text[start..end]).into_iter();
        edits.extend(found.map(|e| Edit {
            from: start + e.from,
            to: start + e.to,
            ..e
        }));
        done = end;
    }
    edits
}

/// Where the JWTs in `text` sit (#13580 S1).
///
/// R2: a JWT starts only where a base64url run starts, and a run that is not
/// one is skipped whole, so each byte is read a bounded number of times.
fn jwts(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let (mut spans, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if !b64url(b[i]) {
            i += 1;
            continue;
        }
        match jwt_len(&b[i..]) {
            Some(n) => {
                spans.push((i, i + n));
                i += n;
            }
            None => i += b[i..].iter().take_while(|c| b64url(**c)).count(),
        }
    }
    spans
}

/// `text` with every JWT masked, for the console read's own text rules (#11213).
/// Test: `the_shared_table_gives_the_listed_answers` in `src/console_text_tests.rs`.
pub(crate) fn scrub_jwts(text: &str) -> String {
    let mut state = Shown::new(text);
    state.edit(&masks(jwts(text)));
    state.out
}

/// One rule: the edits it makes in a text.
type Rule = fn(&str) -> Vec<Edit>;
/// The rules of text, in their order: names come before shapes, since a shape can mask a part of a
/// value and end it early; so do unnamed tokens before card numbers.
const RULES: [Rule; 9] = [
    pem, urls, named, other_urls, prefixed, coded, opaque, cards, common,
];
/// The rules before #13580's text patterns, in theirs.
const OLDER: [Rule; 4] = [urls, |t| masks(jwts(t)), |t| masks(words(t)), common];

fn masks(spans: Vec<(usize, usize)>) -> Vec<Edit> {
    spans.into_iter().map(|(from, to)| mask(from, to)).collect()
}

/// `text` after `rules`, one after another, and how many edits they made.
pub(crate) fn run(text: &str, rules: &[Rule]) -> (Shown, u64) {
    let (mut state, mut hits) = (Shown::new(text), 0);
    for rule in rules {
        let edits = rule(&state.out);
        hits += edits.len() as u64;
        state.edit(&edits);
    }
    (state, hits)
}

/// `text` through every scanner in the module order; returns it and how many spans changed.
///
/// Why: a longer mask can hold the name that a later rule needs to find the next value. What:
/// [`RULES`], and [`OLDER`] on the text as it came, whose masks are laid over the result, so nothing
/// they hide is shown. The extension does the same for the two layers together.
/// Test: `the_shared_text_table_gives_the_listed_answers`,
/// `the_shared_text_table_hides_each_listed_value`, `hostile_texts_end_in_bounded_time`,
/// `the_broker_pass_alone_strips_a_canary_from_every_place`,
/// `url_strings_inside_bodies_get_url_masking`, `a_repeated_jwt_prefix_body_is_redacted_in_linear_time`.
pub fn scrub_text(text: &str) -> (String, u64) {
    let (mut state, hits) = run(text, &RULES);
    let more = state.cover(&run(text, &OLDER).0);
    (state.out, hits + more)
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
pub(crate) fn brackets(bytes: &[u8], from: usize) -> usize {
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

/// The values of secret names: one word ([`words`]), the longer ones that [`keyed_spans`] adds, and
/// [`jwts`], all in the same text, so that a value that starts with a JWT is read to its end.
fn named(text: &str) -> Vec<Edit> {
    let mut spans = keyed_spans(text);
    spans.extend(jwts(text));
    spans.extend(words(text));
    joined(text, spans)
}

/// The keyed `name=value` / `name: value` and credential-scheme part of
/// [`scrub_text`]; a value already masked is left alone. R8: whitespace,
/// newlines included, may sit on either side of the separator (`token:\nX`).
/// #14496: a bracketed name ([`brackets`]) is read whole first, then its first word alone.
/// Each value found here is one word.
fn words(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let (mut spans, mut i) = (Vec::new(), 0);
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
            spans.push((from, j));
        }
        i = j.max(i);
    }
    spans
}

#[cfg(test)]
#[path = "pages_netcap_text_tests.rs"]
mod text_tests;
