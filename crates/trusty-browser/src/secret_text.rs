//! The secret shapes masked in free text (#13580; DOC-97 4.8.1).
//!
//! Why: a sentence, a log line or a JSON string holds a secret without the name
//! or the place the rules for headers, URLs and JSON look for. The broker trusts
//! no masking of the extension, so it applies every shape itself.
//! What: each function answers the [`Edit`]s of one shape, in order and apart:
//! [`pem`] PEM private keys, [`other_urls`] what follows a scheme other than http(s)
//! and ws(s), [`joined`] the values that `secret_names::keyed_spans` finds,
//! [`prefixed`] tokens with a provider's prefix, [`cards`] payment card numbers,
//! [`coded`] and [`opaque`] unnamed tokens and [`common`] what trusty-common's
//! `scrub_secret_like` replaces. `extension/secret_text.js` mirrors each. Unnamed secrets and
//! personal data can still pass. A page writes this text, so every scan is linear.
//! Test: `the_shared_text_table_gives_the_listed_answers` and
//! `hostile_texts_end_in_bounded_time`, and `common_finds_what_scrub_secret_like_replaces`, in `src/pages_netcap_text_tests.rs`.

use crate::pages_netcap_redact::MASK;
use crate::secret_edits::{Edit, mask};

/// The character a text is shortened with.
const DOTS: &str = "\u{2026}";
/// Longest run of letters alone that is read as a token.
const MAX_LETTERS: usize = 4096;

/// The first position from `at` on whose character `ends`, else the length.
pub(crate) fn find(text: &str, at: usize, ends: impl Fn(char) -> bool) -> usize {
    text[at..].find(ends).map_or(text.len(), |i| at + i)
}

/// Is `s` 8-4-4-4-12 hexadecimal digits?
pub(crate) fn uuid(s: &[u8]) -> bool {
    s.len() == 36
        && s.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

pub(crate) fn token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Where the web URL at the start of `text` ends; `None` when none starts there.
fn link(text: &str) -> Option<usize> {
    let scheme = ["https://", "http://", "wss://", "ws://"];
    let from = scheme.iter().find(|s| text.starts_with(**s))?.len();
    let ends = |c: char| c.is_whitespace() || "\"'<>`\\".contains(c);
    Some(find(text, from, ends))
}

/// The spans `next` answers as edits. `next` reads from a position on and answers the span and where
/// to go on; an empty span, or one that is a mask, is no edit.
fn each(text: &str, next: impl Fn(usize) -> Option<(usize, usize)>) -> Vec<Edit> {
    let (mut edits, mut at) = (Vec::new(), 0);
    while let Some((from, to)) = next(at) {
        if to > from && &text[from..to] != MASK {
            edits.push(mask(from, to));
        }
        at = to;
    }
    edits
}

/// Every PEM private key masked, to the end of the text when its last line is missing.
pub(crate) fn pem(text: &str) -> Vec<Edit> {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    const RULE: &str = "-----";
    each(text, |at| {
        let start = at + text[at..].find(BEGIN)?;
        let from = start + BEGIN.len();
        let label = &text.as_bytes()[from..text.len().min(start + 80)];
        let shut = label.windows(RULE.len()).position(|w| w == RULE.as_bytes());
        if !shut.is_some_and(|n| text[from..from + n].contains("PRIVATE KEY")) {
            return Some((from, from));
        }
        let end = text[start..].find(END).and_then(|i| {
            let from = start + i + END.len();
            text[from..].find(RULE).map(|n| from + n + RULE.len())
        });
        // What is glued to it goes too.
        let glued = |c: &&u8| token_byte(**c) || **c == b'.';
        let back = text.as_bytes()[at..start].iter().rev().take_while(glued);
        Some((start - back.count(), end.unwrap_or(text.len())))
    })
}

/// What follows `scheme://` masked, for every scheme but the web's, whose URLs `redact_url` reads.
///
/// Why: a database URL holds a password. What: the scheme stays, and so does the punctuation
/// that closes a sentence or a bracket after the URL.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn other_urls(text: &str) -> Vec<Edit> {
    let b = text.as_bytes();
    let part = |c: &&u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-');
    each(text, |at| {
        let mark = at + text[at..].find("://")?;
        let from = mark + 3;
        let back = b[at..mark].iter().rev().take_while(part).count();
        let lead = b[mark - back..mark].iter();
        let start = mark - back + lead.take_while(|c| !c.is_ascii_alphabetic()).count();
        let scheme = text[start..mark].to_ascii_lowercase();
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        let glued = start > 0 && word(b[start - 1]);
        let web = matches!(scheme.as_str(), "http" | "https" | "ws" | "wss");
        if scheme.is_empty() || (web && !glued) {
            return Some((from, from));
        }
        let end = find(text, from, |c| {
            c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
        });
        let tail = b[from..end].iter().rev();
        let stop = end - tail.take_while(|c| b")]},;.!:'\\".contains(c)).count();
        let masked = text[from..].starts_with(MASK) && stop + 1 == from + MASK.len();
        Some((if masked { stop } else { from }, stop))
    })
}

/// `spans` of `text` as edits, those that overlap or touch as one.
///
/// Why: finders of values read the same text, and none may hide a name from another.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn joined(text: &str, mut spans: Vec<(usize, usize)>) -> Vec<Edit> {
    spans.sort_unstable();
    let mut edits: Vec<Edit> = Vec::with_capacity(spans.len());
    for (from, to) in spans {
        match edits.last_mut() {
            Some(last) if from <= last.to => last.to = last.to.max(to),
            _ => edits.push(mask(from, to)),
        }
    }
    edits.retain(|e| e.to > e.from && &text[e.from..e.to] != MASK);
    edits
}

/// What ends a credential's name in [`common`], in any case.
const CREDENTIAL: [&str; 8] = [
    "api_key", "apikey", "token", "secret", "password", "passwd", "auth", "bearer",
];

/// What trusty-common's `scrub_secret_like` replaces: values of 16 or more characters after a
/// credential's name, known prefixes and hex longer than a commit ID.
///
/// Why: that function answers a text and not the places, and [`Edit`]s need the places. So this
/// holds the same rules and calls none of its code: a change there makes the test fail.
/// Test: `common_finds_what_scrub_secret_like_replaces`.
pub(crate) fn common(text: &str) -> Vec<Edit> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut edits = Vec::new();
    let mut at = find(text, 0, word);
    while at < text.len() {
        let end = find(text, at, |c| !word(c));
        let name = &text[at..end];
        let span = if CREDENTIAL.iter().any(|key| ends_with(name, key)) {
            credential_value(text.as_bytes(), end)
        } else {
            let hex = name.len() > 40 && name.bytes().all(|b| b.is_ascii_hexdigit());
            let known = name.len() >= 20 && COMMON.iter().any(|p| name.starts_with(p));
            (hex || known).then_some((at, end))
        };
        if let Some((from, to)) = span {
            edits.push(mask(from, to));
        }
        at = find(text, span.map_or(end, |(_, to)| to), word);
    }
    edits
}

/// Does the ASCII `name` end with `key`, in any case?
fn ends_with(name: &str, key: &str) -> bool {
    let from = name.len().checked_sub(key.len());
    from.is_some_and(|from| name[from..].eq_ignore_ascii_case(key))
}

/// The value after a credential's name that ends at `at`: 16 or more characters, dots inside it
/// included, after `=`, `:` or, when it holds a digit, blanks alone.
/// Test: `common_finds_what_scrub_secret_like_replaces`.
fn credential_value(text: &[u8], at: usize) -> Option<(usize, usize)> {
    let is = |i: usize, set: &[u8]| text.get(i).is_some_and(|b| set.contains(b));
    let value = |i: usize| is(i, b"_-+/=") || text.get(i).is_some_and(u8::is_ascii_alphanumeric);
    let blanks = |mut i: usize| {
        while is(i, b" \t") {
            i += 1;
        }
        i
    };
    // The quote that closes the name, when a separator follows it.
    let closes = is(at, b"\"'") && is(blanks(at + 1), b"=:");
    let mut from = blanks(at + usize::from(closes));
    let separated = is(from, b"=:");
    if separated {
        from = blanks(from + 1);
    }
    from += usize::from(is(from, b"\"'"));
    let mut to = from;
    while value(to) || (is(to, b".") && value(to + 1)) {
        to += 1;
    }
    let keyed = separated || text[from..to].iter().any(u8::is_ascii_digit);
    (to - from >= 16 && keyed).then_some((from, to))
}

/// Provider prefixes with a body of 12 or more that is not a plain name (`npm_config_registry`).
const NAMED: [&str; 6] = ["sk_live_", "AIza", "ya29.", "npm_", "SG.", "hvs."];
/// The prefixes of trusty-common's `secret_scrub`, by its length: 20 or more in all.
const COMMON: [&str; 13] = [
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "sk-",
    "xoxa-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "ASIA",
];

/// Every token with a provider's prefix masked; one shortened with "…" counts from 4 characters on.
///
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn prefixed(text: &str) -> Vec<Edit> {
    let b = text.as_bytes();
    let opens = |i: usize| {
        let bare = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        let has = |set: &[&'static str]| {
            let rest = &b[i..];
            set.iter().copied().find(|p| rest.starts_with(p.as_bytes()))
        };
        let named = has(&NAMED).map(|p| (p, true));
        bare.then(|| named.or_else(|| has(&COMMON).map(|p| (p, false))))?
    };
    each(text, |at| {
        let (start, (prefix, named)) = (at..b.len()).find_map(|i| Some((i, opens(i)?)))?;
        let from = start + prefix.len();
        let body = b[from..].iter();
        let mut end = from + body.take_while(|c| token_byte(**c) || **c == b'.').count();
        let cut = text[end..].starts_with(DOTS) && end - from >= 4;
        end -= b[from..end]
            .iter()
            .rev()
            .take_while(|c| **c == b'.')
            .count();
        let long = if named {
            end - from >= 12
        } else {
            end - start >= 20
        };
        let odd = |c: &u8| c.is_ascii_digit() || c.is_ascii_uppercase();
        Some(
            if cut || (long && (!named || b[from..end].iter().any(odd))) {
                (start, end)
            } else if long {
                (end, end) // Read once: a run of `npm_` stays linear.
            } else {
                (from, from)
            },
        )
    })
}

/// A card's length and first digit.
fn is_card(length: usize, lead: u8) -> bool {
    match length {
        13 => lead == b'4',
        14 | 15 => lead == b'3',
        16 => (b'2'..=b'6').contains(&lead),
        17..=19 => (b'4'..=b'6').contains(&lead),
        _ => false,
    }
}

/// Every payment card number masked: 13 to 19 digits with a valid check digit (Luhn), in groups
/// split by one space or hyphen.
///
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn cards(text: &str) -> Vec<Edit> {
    let b = text.as_bytes();
    let digits_at = |at: usize| {
        let rest = b.get(at..).unwrap_or_default();
        rest.iter().take_while(|c| c.is_ascii_digit()).count()
    };
    each(text, |at| {
        let start = at + b[at..].iter().position(u8::is_ascii_digit)?;
        let first = start + digits_at(start);
        let decimals = start >= 2 && b[start - 1] == b'.' && b[start - 2].is_ascii_digit();
        if decimals {
            return Some((first, first));
        }
        // `sum` is the check sum of the digits so far, `twin` the same with the last digit doubled.
        let (mut from, mut to, mut card) = (start, first, None);
        let (mut n, mut sum, mut twin) = (0, 0u32, 0u32);
        while to > from && n + to - from <= 19 {
            n += to - from;
            for c in &b[from..to] {
                let d = u32::from(c - b'0');
                let double = if d > 4 { d * 2 - 9 } else { d * 2 };
                (sum, twin) = (twin + d, sum + double);
            }
            if sum % 10 == 0 && is_card(n, b[start]) {
                card = Some(to);
            }
            if !matches!(b.get(to), Some(b' ' | b'-')) {
                break;
            }
            from = to + 1;
            let rest = b[from..].iter().take(20);
            to = from + rest.take_while(|c| c.is_ascii_digit()).count();
        }
        Some(card.map_or((first, first), |end| (start, end)))
    })
}

fn cased(b: &[u8]) -> bool {
    b.iter().any(u8::is_ascii_uppercase) && b.iter().any(u8::is_ascii_lowercase)
}

/// Letters of both cases, with a digit or at most [`MAX_LETTERS`] long.
fn random(b: &[u8]) -> bool {
    cased(b) && (b.len() <= MAX_LETTERS || b.iter().any(u8::is_ascii_digit))
}

/// Unnamed tokens in base64: 32 or more characters, or 16 beside the "…" a text is shortened with.
/// The first pass; [`opaque`] is the second.
///
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn coded(text: &str) -> Vec<Edit> {
    let inside = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/');
    runs(text, inside, true)
}

/// The other unnamed tokens of that length.
///
/// What: UUIDs, hexadecimal, letters with digits, and any run that mixes upper and lower case, long
/// names in code too. In a web URL `redact_url` has judged each part, so there only base64 with a
/// `+` or padding is masked, and IDs stay.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn opaque(text: &str) -> Vec<Edit> {
    runs(text, token_byte, false)
}

/// The longest runs of `inside` bytes that are tokens: base64 with `coded`, else UUIDs and the
/// parts between `_` and `-`, and then the whole run.
fn runs(text: &str, inside: impl Fn(u8) -> bool, coded: bool) -> Vec<Edit> {
    let b = text.as_bytes();
    let (mut edits, mut at, mut url) = (Vec::new(), 0, 0);
    while let Some(start) = b[at..].iter().position(|c| inside(*c)).map(|i| at + i) {
        if start >= url
            && let Some(end) = link(&text[start..])
        {
            url = start + end;
            if !coded {
                at = url;
                continue;
            }
        }
        let stop = start + b[start..].iter().take_while(|c| inside(**c)).count();
        let pad = b[stop..].iter().take(2).take_while(|c| **c == b'=');
        let end = if coded { stop + pad.count() } else { stop };
        let near = text[..start].ends_with(DOTS) || text[end..].starts_with(DOTS);
        let (min, run) = (if near { 16 } else { 32 }, &b[start..stop]);
        at = end;
        if run.len() < min {
            continue;
        }
        let whole = if !coded {
            let parts = parts(&text[start..end], min);
            let found = !parts.is_empty();
            edits.extend(parts.iter().map(|e| mask(start + e.from, start + e.to)));
            !found && random(run)
        } else if end > stop || run.contains(&b'+') {
            (cased(run) && run.iter().any(u8::is_ascii_digit)) || (start >= url && random(run))
        } else {
            start >= url && run.contains(&b'/') && random(run)
        };
        if whole {
            edits.push(mask(start, end));
        }
    }
    edits
}

/// The UUIDs and the parts between `_` and `-` of one run that are tokens on their own.
fn parts(run: &str, min: usize) -> Vec<Edit> {
    let b = run.as_bytes();
    each(run, |at| {
        let start = at + b[at..].iter().position(u8::is_ascii_alphanumeric)?;
        let whole = |end: usize| !b.get(end).is_some_and(u8::is_ascii_alphanumeric);
        if b.get(start..start + 36).is_some_and(uuid) && whole(start + 36) {
            return Some((start, start + 36));
        }
        let end = start
            + b[start..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric())
                .count();
        let part = &b[start..end];
        let digit = part.iter().any(u8::is_ascii_digit);
        let coded = digit && part.iter().any(u8::is_ascii_alphabetic);
        let hit =
            part.len() >= min && (coded || random(part) || part.iter().all(u8::is_ascii_hexdigit));
        Some((if hit { start } else { end }, end))
    })
}
