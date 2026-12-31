//! The URLs in console text (#11213, control 6; DOC-97 4.8).
//!
//! Why: a URL can hold a password, a token or an ID, and text holds it bare,
//! escaped by JSON, percent-encoded or without its scheme. What:
//! [`mask_every_url`] reduces each to its origin and path, [`drop_queries`] and
//! [`mask_paths`] do the same for a path alone. `extension/console_text.js` mirrors each.
//! Test: `src/console_text_tests.rs`, over `tests/fixtures/console_text.json`.

use crate::console_text::{find, runs, token_byte, uuid};
use crate::console_text_secrets::mask_keyed;
use crate::pages_netcap_redact::MASK;

pub(crate) fn web(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss")
}

pub(crate) fn scheme_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')
}

/// Where a URL ends in a text: at whitespace, `"`, `<`, `>` or a backtick.
fn url_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
}

/// Where the punctuation that closes a sentence or a bracket after a URL starts; with `lines`, a
/// `:line:column` before it too. A mask's own bracket stays with the mask.
fn tail_start(text: &str, lines: bool) -> usize {
    let b = text.as_bytes();
    let closes = |c: &&u8| b")]},;.!:'\\".contains(c);
    let mut end = b.len() - b.iter().rev().take_while(closes).count();
    if b.get(end) == Some(&b']') && text[..=end].ends_with(MASK) {
        end += 1;
    }
    let mut at = end;
    for _ in 0..if lines { 2 } else { 0 } {
        let digits = b[..at].iter().rev().take(7);
        let n = digits.take_while(|c| c.is_ascii_digit()).count();
        if n == 0 || at == n || b[at - n - 1] != b':' {
            return end;
        }
        at -= n + 1;
    }
    at
}

/// The ID-like parts of a segment as `:id`: a whole segment by DOC-97 4.8, a part of one only with a
/// digit, so a file name stays readable.
fn ids(s: &str) -> String {
    let b = s.as_bytes();
    let long = b.len() >= 20 && b.iter().all(|c| token_byte(*c));
    let digits = !b.is_empty() && b.iter().all(u8::is_ascii_digit);
    if digits
        || uuid(b)
        || (long
            && b.iter()
                .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()))
    {
        return ":id".to_owned();
    }
    runs(s, token_byte, |_, p| {
        (p.len() >= 20 && p.bytes().any(|c| c.is_ascii_digit())).then(|| ":id".to_owned())
    })
}

/// `%XX` decoded, each to the character of that number.
fn percent(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        let pair = after.as_bytes().get(..2);
        let digit = |b: u8| {
            char::from(b)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        match pair.and_then(|p| Some(digit(p[0])? * 16 + digit(p[1])?)) {
            Some(code) => {
                out.push(char::from(code));
                rest = &after[2..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

/// One path segment: IDs as `:id`, no path parameter, and `name=value` with the value masked.
fn segment(raw: &str) -> String {
    let text = raw.split(';').next().unwrap_or_default();
    if text.contains('%') {
        let plain = percent(text);
        if plain.contains(['?', '#', '=', '&', ';', '@']) || ids(&plain) != plain {
            return ":id".to_owned();
        }
    }
    match text.split_once('=') {
        Some((name, value)) if !value.is_empty() => format!("{}={MASK}", ids(name)),
        _ => ids(text),
    }
}

/// `host`, `host:port` or `[ipv6]:port`.
fn is_host(host: &str) -> bool {
    let port = |p: &str| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = host.strip_prefix('[') {
        let Some((ip, after)) = rest.split_once(']') else {
            return false;
        };
        let six = |b: u8| b.is_ascii_hexdigit() || matches!(b, b':' | b'.');
        return !ip.is_empty()
            && ip.bytes().all(six)
            && (after.is_empty() || after.strip_prefix(':').is_some_and(port));
    }
    let (name, ports) = host.split_once(':').unwrap_or((host, "0"));
    let plain = |b: u8| token_byte(b) || b == b'.' || b >= 0x80;
    !name.is_empty() && name.bytes().all(plain) && port(ports)
}

/// Origin and path of `open` + `rest`, which holds no query or fragment (control 6); `open`
/// (`https://`, `//`) alone when the host is no host, since a stray `#` or `/` can leave a password there.
pub(crate) fn web_url(open: &str, rest: &str) -> String {
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or_default();
    if !is_host(host) {
        return open.to_owned();
    }
    let mut out = format!("{open}{host}");
    for part in path.split('/').skip(1) {
        out.push('/');
        out.push_str(&segment(part));
    }
    out
}

/// Every `scheme://` URL in `text`, and `//host/path` where no path goes on before it: [`web_url`]
/// for the web, the scheme alone for any other.
fn mask_urls(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(slashes) = text[at..].find("//").map(|i| at + i) {
        let (mut start, rest) = (slashes, slashes + 2);
        at = rest;
        let mut scheme = "";
        if slashes > copied && b[slashes - 1] == b':' {
            let colon = slashes - 1;
            let back = b[copied..colon].iter().rev();
            let from = colon - back.take_while(|c| scheme_byte(**c)).count();
            let lead = b[from..colon].iter();
            let from = from + lead.take_while(|c| !c.is_ascii_alphabetic()).count();
            scheme = &text[from..colon];
            if !scheme.is_empty() {
                start = from;
            }
        }
        let bare = scheme.is_empty();
        let ends = |c| url_end(c) || matches!(c, '?' | '#' | '\'' | '\\');
        let path = find(text, rest, ends);
        let goes_on = |c: &u8| token_byte(*c) || matches!(c, b'.' | b'~' | b'%' | b'/');
        if bare && (path == rest || (start > 0 && goes_on(&b[start - 1]))) {
            continue;
        }
        out.push_str(&text[copied..start]);
        let lower = scheme.to_ascii_lowercase();
        if bare || web(&lower) {
            let open = if bare {
                "//".to_owned()
            } else {
                format!("{lower}://")
            };
            let head = &text[rest..path];
            if matches!(b.get(path), Some(b'?' | b'#')) {
                out.push_str(&web_url(&open, head));
                copied = path + tail_start(&text[path..find(text, path, url_end)], true);
            } else {
                let stop = tail_start(head, true);
                out.push_str(&web_url(&open, &head[..stop]));
                copied = rest + stop;
            }
        } else {
            copied = rest + tail_start(&text[rest..find(text, rest, url_end)], false);
            out.push_str(scheme);
            out.push_str("://");
        }
        at = rest.max(copied);
    }
    out + &text[copied..]
}

/// `%XX` of a printable character as itself; without `all`, not of one that would end a URL, nor of
/// `%`, whose next layer would then be undone with this one.
fn decoded(text: &str, all: bool) -> String {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(mark) = text[at..].find('%').map(|i| at + i) {
        at = mark + 1;
        let digit = |i: usize| b.get(i).and_then(|c| char::from(*c).to_digit(16));
        let (Some(high), Some(low)) = (digit(at), digit(at + 1)) else {
            continue;
        };
        let Some(c) = char::from_u32(high * 16 + low).filter(|c| matches!(c, ' '..='~')) else {
            continue;
        };
        if !all && (url_end(c) || matches!(c, '\'' | '\\' | '%')) {
            continue;
        }
        out.push_str(&text[copied..mark]);
        out.push(c);
        at += 2;
        copied = at;
    }
    out + &text[copied..]
}

/// A slash as JSON may write it (`\/`, `\u002f`, in a string of a string too) as itself.
fn slashes(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(start) = text[at..].find('\\').map(|i| at + i) {
        at = start + b[start..].iter().take_while(|c| **c == b'\\').count();
        let coded = b.get(at..at + 5);
        let end = match b.get(at) {
            Some(b'/') => at + 1,
            _ if coded.is_some_and(|c| c.eq_ignore_ascii_case(b"u002f")) => at + 5,
            _ => continue,
        };
        out.push_str(&text[copied..start]);
        out.push('/');
        copied = end;
        at = end;
    }
    out + &text[copied..]
}

/// Every URL in `text` reduced, escaped and percent-encoded ones too (#11213 S1).
///
/// Why: a URL inside JSON or inside another URL is encoded, and `name%3Dvalue`
/// holds a value too. What: undoes one layer at a time. Before each step it
/// reduces the URLs, drops relative queries and masks named values, since a
/// `%2F` of a password is no slash, and a decoded space, quote or `&` would end
/// a value early (D1). The text comes out decoded.
/// Test: `the_shared_table_gives_the_listed_answers`.
pub(crate) fn mask_every_url(text: &str) -> String {
    let hide = |t: &str| mask_keyed(&drop_queries(&mask_urls(t)));
    // At most four layers of `%25`.
    let mut now = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('%') {
        let after = &rest[i + 1..];
        let layers = after.len() - after.trim_start_matches("25").len();
        now.push_str(&rest[..=i]);
        now.push_str(if layers >= 8 {
            "252525"
        } else {
            &after[..layers]
        });
        rest = &after[layers..];
    }
    now.push_str(rest);
    for _ in 0..8 {
        let open = decoded(&hide(&slashes(&now)), false);
        let next = decoded(&hide(&open), true);
        if next == now {
            return now;
        }
        now = next;
    }
    hide(&slashes(&now))
}

/// Where the web URL at the start of `text` ends; `None` when none starts there.
pub(crate) fn link(text: &str) -> Option<usize> {
    let scheme = ["https://", "http://", "wss://", "ws://"];
    let from = scheme.iter().find(|s| text.starts_with(**s))?.len();
    let ends = |c: char| c.is_whitespace() || "\"'<>`\\".contains(c);
    Some(find(text, from, ends))
}

/// The ID-like segments of a path without a scheme and a host as `:id` (#11213 S1).
///
/// What: `2026/12/28` and `3/4` stay. Base64 may hold a slash: a run that looks
/// like it is left whole for `mask_opaque`, which must see all of it.
pub(crate) fn mask_paths(text: &str) -> String {
    let b = text.as_bytes();
    let inside = |c: &u8| token_byte(*c) || b".~@:+*!$%/".contains(c);
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(start) = b[at..].iter().position(inside).map(|i| at + i) {
        if let Some(end) = link(&text[start..]) {
            at = start + end;
            continue;
        }
        let end = start + b[start..].iter().take_while(|c| inside(c)).count();
        at = end;
        let run = &text[start..end];
        let head = &run[..tail_start(run, true)];
        if let Some(new) = path_ids(head) {
            out.push_str(&text[copied..start]);
            out.push_str(&new);
            copied = start + head.len();
        }
    }
    out + &text[copied..]
}

/// [`mask_paths`] for one run; `None` keeps it.
fn path_ids(head: &str) -> Option<String> {
    let digits = |p: &str| p.bytes().all(|c| c.is_ascii_digit());
    if !head.contains('/') || (!head.starts_with('/') && head.split('/').all(digits)) {
        return None;
    }
    let mut kept = Vec::new();
    let mut out = Vec::new();
    for (i, p) in head.split('/').enumerate() {
        let user = p.find(':').is_some_and(|c| c > 0 && p.rfind('@') > Some(c));
        let id = if user {
            ":id".to_owned()
        } else if i == 0 && digits(p) {
            p.to_owned()
        } else {
            ids(p)
        };
        if id == p {
            kept.push(p);
        }
        out.push(id);
    }
    let any = |test: fn(&u8) -> bool| head.bytes().any(|c| test(&c));
    let base64 = head.len() >= 32
        && head
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
        && any(u8::is_ascii_uppercase)
        && any(u8::is_ascii_lowercase);
    let odd = |p: &&str| {
        let version = p.len() > 1 && p.strip_prefix('v').is_some_and(digits);
        let pairs = |w: &[u8]| w[0].is_ascii_alphabetic() && w[1].is_ascii_uppercase();
        !version
            && (p.bytes().any(|c| c.is_ascii_digit() || c == b'+')
                || p.as_bytes().windows(2).any(pairs))
    };
    (!(base64 && kept.iter().any(odd))).then(|| out.join("/"))
}

/// The query of a URL without a scheme (`GET /join?invite=x`) dropped.
pub(crate) fn drop_queries(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(mark) = text[at..].find('?').map(|i| at + i) {
        at = mark + 1;
        let path = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'/' | b'.');
        let name = |c: &&u8| token_byte(**c) || matches!(c, b'.' | b'%' | b'[' | b']');
        let n = b[at..].iter().take(65).take_while(name).count();
        let query = (1..=64).contains(&n) && b.get(at + n) == Some(&b'=');
        if mark < copied || mark == 0 || !path(&b[mark - 1]) || !query {
            continue;
        }
        out.push_str(&text[copied..mark]);
        let end = find(text, mark, url_end);
        copied = at.max(mark + tail_start(&text[mark..end], true));
        at = copied;
    }
    out + &text[copied..]
}
