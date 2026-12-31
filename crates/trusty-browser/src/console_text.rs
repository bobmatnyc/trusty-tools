//! What a console read hides in page text, in the broker (#11213, controls 2, 3, 6 and 7; DOC-97 4.8).
//!
//! Why: the console holds text the page never shows, written by code that logs
//! tokens and by hostile pages; the capture rules were built for headers, URLs
//! and JSON, not for sentences. The broker trusts no masking
//! of the extension, so it applies every rule again.
//! What: [`clean`] runs, in order: active header values, removal of control
//! and invisible characters, header values again, PEM private keys, URLs
//! (`console_text_urls`), JWTs, then `console_text_secrets` (provider prefixes, named secrets, card
//! numbers, opaque tokens), then the cut. [`clean_url`] reduces a field that is
//! one URL. `extension/console_text.js` mirrors every rule. Masking cannot find
//! every secret, so the answer stays untrusted page text. Every scan is linear,
//! since the page controls the text.
//! `page_capture_network` does not use this module.
//! Test: `src/console_text_tests.rs`, over `tests/fixtures/console_text.json`.

use crate::console_text_secrets::{mask_cards, mask_keyed, mask_opaque, mask_prefixed};
use crate::console_text_urls::{
    drop_queries, mask_every_url, mask_paths, scheme_byte, web, web_url,
};
use crate::pages_netcap_masks::CaptureMasks;
use crate::pages_netcap_redact::MASK;
use crate::pages_netcap_scan::scrub_jwts;

/// Raw text over this many bytes is dropped whole.
pub(crate) const MAX_RAW: usize = 64 * 1024;
/// Longest text kept, in bytes.
pub(crate) const MAX_TEXT: usize = 2048;

/// A text after every rule; `cut` when its end was left out.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cleaned {
    pub(crate) text: String,
    pub(crate) cut: bool,
}

/// `raw` ready for a reply of at most `limit` bytes; `None` over [`MAX_RAW`], which the caller counts.
///
/// Test: `the_shared_table_gives_the_listed_answers`, `hostile_64_kib_texts_end_in_bounded_time`.
pub(crate) fn clean(raw: &str, limit: usize, headers: &CaptureMasks) -> Option<Cleaned> {
    if raw.len() > MAX_RAW {
        return None;
    }
    let mut text = opened(raw, headers);
    let passes: [&dyn Fn(&str) -> String; 9] = [
        &mask_pem,
        &mask_every_url,
        &drop_queries,
        &mask_paths,
        &scrub_jwts,
        &mask_prefixed,
        &mask_keyed,
        &mask_cards,
        &mask_opaque,
    ];
    for pass in passes {
        text = pass(&text);
    }
    Some(cut_to(text, limit))
}

/// A field that is one URL: origin and path for the web, else the scheme; empty for anything else.
///
/// Test: `a_whole_url_field_is_reduced`.
pub(crate) fn clean_url(raw: &str, headers: &CaptureMasks) -> String {
    if raw.len() > MAX_RAW {
        return String::new();
    }
    let text = opened(raw, headers);
    let Some((scheme, rest)) = text.split_once(':') else {
        return String::new();
    };
    let named = scheme.starts_with(|c: char| c.is_ascii_alphabetic());
    if !named || !scheme.bytes().all(scheme_byte) {
        return String::new();
    }
    let scheme = scheme.to_ascii_lowercase();
    match rest.strip_prefix("//") {
        Some(rest) if web(&scheme) => {
            let end = rest.find(['?', '#']).unwrap_or(rest.len());
            web_url(&format!("{scheme}://"), &rest[..end])
        }
        Some(_) => format!("{scheme}://"),
        None => format!("{scheme}:"),
    }
}

/// Header values first, since a later rule can cut one; again after [`strip`], which can join a split one.
fn opened(raw: &str, headers: &CaptureMasks) -> String {
    headers.text(&strip(&headers.text(raw)))
}

/// Control, zero-width, bidirectional and other characters that draw nothing.
fn hidden(c: char) -> bool {
    matches!(c,
        '\0'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{ad}' | '\u{34f}' | '\u{61c}'
        | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// `text` without ANSI codes and [`hidden`] characters; every kind of line break becomes `\n`.
///
/// A terminal string (`ESC ]`, a title or a link) goes up to its end or the end of the line.
fn strip(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut cr = false;
    while let Some(c) = chars.next() {
        let (mut csi, mut string) = (
            c == '\u{9b}',
            matches!(c, '\u{90}' | '\u{98}' | '\u{9d}'..='\u{9f}'),
        );
        if c == '\u{1b}' {
            csi = chars.next_if_eq(&'[').is_some();
            string = !csi
                && chars
                    .next_if(|c| matches!(c, ']' | 'P' | 'X' | '^' | '_'))
                    .is_some();
            if !csi && !string {
                while chars.next_if(|c| matches!(c, ' '..='/')).is_some() {}
                chars.next_if(|c| matches!(c, '0'..='~'));
            }
        }
        if csi {
            while chars.next_if(|c| matches!(c, '0'..='?')).is_some() {}
            while chars.next_if(|c| matches!(c, ' '..='/')).is_some() {}
            chars.next_if(|c| matches!(c, '@'..='~'));
        } else if string {
            let inside = |c: &char| !matches!(c, '\u{7}' | '\u{1b}' | '\u{9c}' | '\r' | '\n');
            while chars.next_if(inside).is_some() {}
            // `ESC \` ends it too: the next turn of the loop removes that pair.
            chars.next_if(|c| matches!(c, '\u{7}' | '\u{9c}'));
        } else {
            // `\r\n` is one break, also with an ANSI code between, as in the extension.
            let paired = cr && c == '\n';
            cr = c == '\r';
            if matches!(c, '\r' | '\u{85}' | '\u{2028}' | '\u{2029}') {
                out.push('\n');
            } else if !hidden(c) && !paired {
                out.push(c);
            }
        }
    }
    out
}

/// Every PEM private key masked, to the end of the text when its last line is missing.
fn mask_pem(text: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    const RULE: &str = "-----";
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(start) = text[at..].find(BEGIN).map(|i| at + i) {
        let from = start + BEGIN.len();
        let label = &text.as_bytes()[from..text.len().min(start + 80)];
        let shut = label.windows(RULE.len()).position(|w| w == RULE.as_bytes());
        let private = shut.is_some_and(|n| text[from..from + n].contains("PRIVATE KEY"));
        if !private {
            at = from;
            continue;
        }
        let end = text[start..].find(END).and_then(|i| {
            let from = start + i + END.len();
            text[from..].find(RULE).map(|n| from + n + RULE.len())
        });
        out.push_str(&text[copied..start]);
        out.push_str(MASK);
        copied = end.unwrap_or(text.len());
        at = copied;
    }
    out + &text[copied..]
}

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

/// `text` with each longest run of `inside` bytes (ASCII only) replaced by what `edit` answers for
/// its position and itself; `None` keeps it.
pub(crate) fn runs(
    text: &str,
    inside: impl Fn(u8) -> bool,
    edit: impl Fn(usize, &str) -> Option<String>,
) -> String {
    let b = text.as_bytes();
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while at < b.len() {
        let end = at + b[at..].iter().take_while(|c| inside(**c)).count();
        if end > at
            && let Some(new) = edit(at, &text[at..end])
        {
            out.push_str(&text[copied..at]);
            out.push_str(&new);
            copied = end;
        }
        at = end.max(at + 1);
    }
    out + &text[copied..]
}

/// The first `limit` bytes of `text`: no character and no mask in two.
fn cut_to(mut text: String, limit: usize) -> Cleaned {
    let cut = text.len() > limit;
    if cut {
        let mut end = text.floor_char_boundary(limit);
        let near = text.floor_char_boundary(end.saturating_sub(MASK.len()));
        let mask = text[near..].find(MASK).map(|i| near + i);
        if let Some(start) = mask
            && start < end
            && start + MASK.len() > end
        {
            end = start;
        }
        text.truncate(end);
    }
    Cleaned { text, cut }
}

#[cfg(test)]
#[path = "console_text_tests.rs"]
mod tests;
