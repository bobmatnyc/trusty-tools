//! Which key, header and parameter names hold a secret in a
//! `page_capture_network` capture (#13580 second round, R3/R6).
//!
//! Why: a name is the best sign of a secret, but a substring test on a short
//! name masks the consumer's data ("opinion" holds `pin`, "keyboard" holds
//! `key`), and a separator (`api-key`, `api.key`, `apiKey`) must not hide one.
//! What: [`normalize`] lowercases a name and drops every byte that is not a
//! letter or digit; [`segments`] splits it on separators and camelCase
//! boundaries. [`class`] is [`Class::Strong`] when the normalized name holds
//! one of [`PARTS`], or when the whole name or its first or last segment is
//! one of [`SHORT`]; [`Class::Weak`] when the same holds for [`WEAK`]. A strong
//! name's value is always masked; a weak name's only when [`plain`] fails.
//! `extension/netcapture.js` mirrors every rule here.
//! Test: `secret_names_are_normalized_and_short_names_match_whole_segments`,
//! `weak_names_keep_plain_words_and_mask_opaque_values` in `src/pages_netcap_tests.rs`.

/// A normalized name containing one of these holds a secret.
const PARTS: [&str; 26] = [
    "token",
    "secret",
    "passw",
    "passphrase",
    "auth",
    "session",
    "sessid",
    "connectsid",
    "csrf",
    "xsrf",
    "cookie",
    "apikey",
    "credential",
    "privatekey",
    "jwt",
    "signature",
    "ticket",
    "saml",
    "relaystate",
    "bearer",
    "totp",
    "hmac",
    "pswd",
    "pword",
    "codeverifier",
    "assertion",
];
/// Short secret names: a match only as the whole normalized name or its first or last segment.
const SHORT: [&str; 13] = [
    "pw", "pin", "sid", "otp", "psk", "tkn", "pass", "pwd", "sess", "mfa", "sig", "sso", "refresh",
];
/// Names that are secrets only when their value is not a [`plain`] word (R6).
const WEAK: [&str; 3] = ["key", "code", "access"];
/// Longest weak-name value kept as a plain word.
const PLAIN_MAX: usize = 15;

/// How strongly a name marks its value as a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// The value is masked whatever it is.
    Strong,
    /// The value is masked unless it is a [`plain`] word.
    Weak,
}

/// `name` lowercased with every non-alphanumeric byte removed (`X-Api.Key` is `xapikey`).
pub fn normalize(name: &str) -> String {
    name.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| char::from(b.to_ascii_lowercase()))
        .collect()
}

/// `name`'s lowercased segments, split at non-alphanumeric bytes and at a lower-to-upper case change.
pub fn segments(name: &str) -> Vec<String> {
    let (mut out, mut cur, mut prev_lower) = (Vec::new(), String::new(), false);
    for b in name.bytes() {
        if !b.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if b.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = b.is_ascii_lowercase() || b.is_ascii_digit();
        cur.push(char::from(b.to_ascii_lowercase()));
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn short_match(name: &str, norm: &str, set: &[&str]) -> bool {
    let segs = segments(name);
    set.contains(&norm)
        || segs.first().is_some_and(|s| set.contains(&s.as_str()))
        || segs.last().is_some_and(|s| set.contains(&s.as_str()))
}

/// Does `name` mark a secret, and how strongly? `None` for an ordinary name.
///
/// Test: `secret_names_are_normalized_and_short_names_match_whole_segments`.
pub fn class(name: &str) -> Option<Class> {
    let norm = normalize(name);
    if norm.is_empty() {
        return None;
    }
    if PARTS.iter().any(|p| norm.contains(p)) || short_match(name, &norm, &SHORT) {
        Some(Class::Strong)
    } else if short_match(name, &norm, &WEAK) {
        Some(Class::Weak)
    } else {
        None
    }
}

/// A weak name's value kept: 1 to [`PLAIN_MAX`] bytes of letters, digits, `_`, `-` or `.`, with a letter.
///
/// Test: `weak_names_keep_plain_words_and_mask_opaque_values`.
pub fn plain(value: &str) -> bool {
    let b = value.as_bytes();
    (1..=PLAIN_MAX).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'_' | b'-' | b'.'))
        && b.iter().any(u8::is_ascii_alphabetic)
}

/// Is the text `value` under `name` masked? Strong always; weak unless [`plain`].
pub fn masks_text(name: &str, value: &str) -> bool {
    match class(name) {
        Some(Class::Strong) => true,
        Some(Class::Weak) => !plain(value),
        None => false,
    }
}

/// Is a header with this name masked? A fixed list, a strong name, or a last segment `key`.
///
/// Test: `header_denylist_matches_names_case_insensitively`.
pub fn header_denied(name: &str) -> bool {
    const DENIED: [&str; 6] = [
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "sec-websocket-protocol", // #13580 S3: a WebSocket subprotocol can carry a bearer token.
    ];
    let lower = name.to_ascii_lowercase();
    DENIED.contains(&lower.as_str())
        || class(name) == Some(Class::Strong)
        || segments(name).last().is_some_and(|s| s == "key")
}

/// A URL name or value percent-decoded, `+` as a space.
pub fn percent_decode(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    let hex = |c: u8| char::from(c).to_digit(16);
    while i < b.len() {
        match (
            b[i],
            b.get(i + 1).copied().and_then(hex),
            b.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b'+', _, _) => {
                out.push(b' ');
                i += 1;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
