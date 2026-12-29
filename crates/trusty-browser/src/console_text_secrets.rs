//! The masks of secret shapes in console text (#11213, control 7).
//!
//! Why: a sentence, an error or a stack holds a secret without the name or the
//! place the capture rules look for. What: [`mask_prefixed`] masks tokens with a
//! provider's prefix, [`mask_keyed`] the value of a secret name
//! (`pages_netcap_names::class`), [`mask_cards`] payment card numbers and
//! [`mask_opaque`] unnamed tokens. `extension/console_text.js` mirrors each.
//! Test: `src/console_text_tests.rs`, over `tests/fixtures/console_text.json`.

use crate::console_text::{find, runs, token_byte, uuid};
use crate::console_text_urls::link;
use crate::pages_netcap_names::{Class, class, plain};
use crate::pages_netcap_redact::MASK;

/// The character Chrome shortens a text with.
const DOTS: &str = "\u{2026}";

/// `text` with the spans `next` answers masked. `next` reads from a position on and answers the span
/// and where to go on; an empty span masks nothing.
fn mask_spans(text: &str, next: impl Fn(usize) -> Option<(usize, usize)>) -> String {
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some((from, to)) = next(at) {
        if to > from {
            out.push_str(&text[copied..from]);
            out.push_str(MASK);
            copied = to;
        }
        at = to;
    }
    out + &text[copied..]
}

/// The prefixes of control 7: a body of 12 or more that is not a plain name (`npm_config_registry`).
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

/// Every token with a provider's prefix masked; one Chrome shortened counts from 4 characters on.
pub(crate) fn mask_prefixed(text: &str) -> String {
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
    mask_spans(text, |at| {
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

/// Backslashes (JSON inside a string) and a quote.
struct Quote {
    depth: usize,
    mark: u8,
    /// Where the quoted value starts.
    from: usize,
}

fn quote_at(b: &[u8], at: usize) -> Option<Quote> {
    let depth = b[at..].iter().take(16).take_while(|c| **c == b'\\').count();
    let mark = *b.get(at + depth)?;
    matches!(mark, b'"' | b'\'').then_some(Quote {
        depth,
        mark,
        from: at + depth + 1,
    })
}

/// Where a quoted value ends: at the same quote with no more backslashes than opened it, or at the
/// line's end.
fn quote_end(b: &[u8], q: &Quote) -> usize {
    let mut slashes = 0;
    for (i, c) in b.iter().enumerate().skip(q.from) {
        if *c == b'\n' {
            return i;
        }
        if *c == q.mark && (slashes <= q.depth || (q.depth == 0 && slashes % 2 == 0)) {
            return i - slashes.min(q.depth);
        }
        slashes = if *c == b'\\' { slashes + 1 } else { 0 };
    }
    b.len()
}

/// Is `name` a source file, so that `:12` after it is a line?
fn source(name: &str) -> bool {
    const KINDS: [&str; 20] = [
        "js", "cjs", "mjs", "ts", "cts", "mts", "jsx", "tsx", "vue", "svelte", "htm", "html",
        "css", "json", "php", "py", "rb", "go", "rs", "java",
    ];
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| KINDS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Can `value` be a credential after `Basic`? With a digit or mixed case; `basic authentication` is prose.
fn holds(value: &str) -> bool {
    // Counted as the extension counts, in UTF-16 units.
    let (b, len) = (value.as_bytes(), value.encode_utf16().count());
    let digit = len >= 4 && b.iter().any(u8::is_ascii_digit);
    let cased = len >= 8
        && b.iter().any(u8::is_ascii_lowercase)
        && b[1..].iter().any(u8::is_ascii_uppercase);
    !value.starts_with('(') && !value.contains("://") && (digit || cased)
}

/// At most three characters, none a letter or digit, as in `Unexpected token <`.
fn marks(word: &str) -> bool {
    word.chars().count() <= 3 && !word.chars().any(char::is_alphanumeric)
}

/// Is `word` the `(place)` of a stack frame, after a function with a secret name?
fn in_frame(word: &str) -> bool {
    let Some(place) = word.strip_prefix('(').and_then(|w| w.strip_suffix(')')) else {
        return false;
    };
    let number = |s: &str| (1..=7).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = place.rsplitn(3, ':');
    let numbers = parts.next().is_some_and(number) && parts.next().is_some_and(number);
    matches!(place, "<anonymous>" | "native")
        || place.ends_with("://")
        || (numbers && parts.next().is_some())
}

/// [`value_of`] for a name and a space alone, the space at `at` (#11213 F3).
///
/// Why: two logged values are joined by one space and look like prose. What: a
/// strong name masks to the closing quote or the line's end, prose too; an
/// authorization scheme only the next word; a weak name only a word that is
/// not plain.
/// Test: `the_shared_table_gives_the_listed_answers`.
fn spaced(text: &str, at: usize, name: &str, strong: bool) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let (bearer, basic) = (
        name.eq_ignore_ascii_case("bearer"),
        name.eq_ignore_ascii_case("basic"),
    );
    if source(name) || !matches!(b.get(at), Some(b' ' | b'\t')) {
        return None;
    }
    let value = find(text, at, |c| !matches!(c, ' ' | '\t'));
    if let Some(q) = quote_at(b, value) {
        let to = quote_end(b, &q);
        let inner = &text[q.from..to];
        return (strong && !marks(inner) && (!basic || holds(inner))).then_some((q.from, to));
    }
    if text[value..].starts_with(MASK) && (bearer || basic || !strong) {
        return Some((value + MASK.len(), value + MASK.len()));
    }
    let word = &text[value..find(text, value, char::is_whitespace)];
    let ends = |c: char| c.is_whitespace() || "\"'<>`,;)}]".contains(c);
    let to = find(text, value, ends);
    let token = &text[value..to];
    if marks(word) || word.contains("://") || in_frame(word) {
        return None;
    }
    if bearer || basic {
        return (bearer || holds(token)).then_some((value, to));
    }
    if strong {
        return Some((value, find(text, value, |c| c == '\n')));
    }
    let short = token.len() <= 4 && token.bytes().all(|c| c.is_ascii_digit());
    let kept = token.starts_with(['(', '[']) || plain(token) || short || marks(token);
    (!kept).then_some((value, to))
}

/// The value of the secret name `text[start..end]`, as [`mask_spans`] takes it.
///
/// What: `name: value` and `name=value` are masked to the closing quote or the
/// line's end, since a value may hold spaces; a weak name (key, code, access)
/// only over one word that is not plain nor a short number; after a name and a
/// space alone, [`spaced`]. A line number after a file name and the message of
/// a `TokenError:` are no values.
/// Test: `the_shared_table_gives_the_listed_answers`.
fn value_of(text: &str, start: usize, end: usize) -> (usize, usize) {
    let (b, name, none) = (text.as_bytes(), &text[start..end], (end, end));
    let scheme = name.eq_ignore_ascii_case("bearer") || name.eq_ignore_ascii_case("basic");
    let strong = match class(name) {
        Some(Class::Weak) => false,
        Some(Class::Strong) => true,
        None if scheme => true,
        None => return none,
    };
    let mut at = end;
    for _ in 0..4 {
        at += match &b[at..] {
            [b']', ..] => 1,
            [b'%', b'5', b'd' | b'D', ..] => 3,
            _ => 0,
        };
    }
    let shut = quote_at(b, at).map(|q| q.from);
    let mark = find(text, shut.unwrap_or(at), |c| !c.is_whitespace());
    let sep = b.get(mark).copied().unwrap_or_default();
    if matches!(sep, b':' | b'=') || (sep == b',' && shut.is_some() && strong) {
        if sep == b':' {
            let digits = b[mark + 1..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_';
            let place = (1..=7).contains(&digits) && !b.get(mark + 1 + digits).is_some_and(word);
            let error = ["Error", "Exception", "Warning"];
            if (place && source(name)) || error.iter().any(|e| name.ends_with(e)) {
                return none;
            }
        }
        let value = find(text, mark + 1, |c| !c.is_whitespace());
        let open = quote_at(b, value);
        let from = open.as_ref().map_or(value, |q| q.from);
        let masked = text[from..].starts_with(MASK);
        return match (strong, open) {
            (true, Some(q)) => (from, quote_end(b, &q)),
            (true, None) if shut.is_some() && masked => (from, from + MASK.len()),
            (true, None) if shut.is_some() => (
                from,
                find(text, from, |c| matches!(c, ',' | '}' | ']' | '\n')),
            ),
            (true, None) => (from, find(text, from, |c| c == '\n')),
            (false, _) if masked => (from + MASK.len(), from + MASK.len()),
            (false, open) => {
                let ends = |c: char| c.is_whitespace() || "&;,\"'}]".contains(c);
                let to = open.map_or_else(|| find(text, from, ends), |q| quote_end(b, &q));
                let word = text[from..to].strip_suffix(')').unwrap_or(&text[from..to]);
                let short = word.len() <= 4 && word.bytes().all(|c| c.is_ascii_digit());
                let kept = plain(word) || short || word.contains("://");
                (if kept { to } else { from }, to)
            }
        };
    }
    spaced(text, shut.unwrap_or(end), name, strong).unwrap_or(none)
}

/// The value of every secret name masked.
pub(crate) fn mask_keyed(text: &str) -> String {
    let b = text.as_bytes();
    let part = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-');
    mask_spans(text, |at| {
        let start = at + b[at..].iter().position(part)?;
        let end = start + b[start..].iter().take_while(|c| part(c)).count();
        if text[end..].starts_with("://") {
            // A URL is reduced already; its host or path names no value.
            let ends = |c: char| c.is_whitespace() || "\"'<>`\\".contains(c);
            let to = find(text, end, ends);
            return Some((to, to));
        }
        let (from, to) = value_of(text, start, end);
        Some(if to > from {
            (from, to)
        } else {
            (to.max(end), to.max(end))
        })
    })
}

/// A card's length, first digit and check digit (Luhn).
fn is_card(digits: &[u8]) -> bool {
    let lead = digits[0];
    let known = match digits.len() {
        13 => lead == b'4',
        14 | 15 => lead == b'3',
        16 => (b'2'..=b'6').contains(&lead),
        17..=19 => (b'4'..=b'6').contains(&lead),
        _ => false,
    };
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, c)| match (u32::from(c - b'0'), i % 2) {
            (d, 0) => d,
            (d, _) if d > 4 => d * 2 - 9,
            (d, _) => d * 2,
        })
        .sum();
    known && sum.is_multiple_of(10)
}

/// Every payment card number masked: 13 to 19 digits, in groups split by one space or hyphen.
pub(crate) fn mask_cards(text: &str) -> String {
    let b = text.as_bytes();
    let digits_at = |at: usize| {
        let rest = b.get(at..).unwrap_or_default();
        rest.iter().take_while(|c| c.is_ascii_digit()).count()
    };
    mask_spans(text, |at| {
        let start = at + b[at..].iter().position(u8::is_ascii_digit)?;
        let first = start + digits_at(start);
        let decimals = start >= 2 && b[start - 1] == b'.' && b[start - 2].is_ascii_digit();
        if decimals || first - start > 19 {
            return Some((first, first));
        }
        let (mut digits, mut end, mut card) = (b[start..first].to_vec(), first, None);
        while digits.len() <= 19 {
            if is_card(&digits) {
                card = Some(end);
            }
            let more = digits_at(end + 1);
            if !matches!(b.get(end), Some(b' ' | b'-')) || !(1..=19).contains(&more) {
                break;
            }
            digits.extend_from_slice(&b[end + 1..=end + more]);
            end += 1 + more;
        }
        Some(card.map_or((first, first), |end| (start, end)))
    })
}

fn cased(b: &[u8]) -> bool {
    b.iter().any(u8::is_ascii_uppercase) && b.iter().any(u8::is_ascii_lowercase)
}

/// Unnamed tokens masked, by length and form; one beside the "…" Chrome shortens with may be shorter.
///
/// What: base64 with a `+`, a slash or padding, UUIDs, hexadecimal, letters with digits, and any run
/// that mixes upper and lower case, long names in code too. A web URL is reduced already, so in one
/// only `+` or padding tells base64 from a path.
pub(crate) fn mask_opaque(text: &str) -> String {
    let min = |text: &str, at: usize, end: usize| {
        let near = text[..at].ends_with(DOTS) || text[end..].starts_with(DOTS);
        if near { 16 } else { 32 }
    };
    let b = text.as_bytes();
    let body = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/');
    let (mut plus, mut copied, mut at, mut url) = (String::with_capacity(text.len()), 0, 0, 0);
    while let Some(start) = b[at..].iter().position(|c| body(*c)).map(|i| at + i) {
        if start >= url
            && let Some(end) = link(&text[start..])
        {
            url = start + end;
        }
        let stop = start + b[start..].iter().take_while(|c| body(**c)).count();
        let end = stop + b[stop..].iter().take(2).take_while(|c| **c == b'=').count();
        let token = &b[start..stop];
        let digit = token.iter().any(u8::is_ascii_digit);
        let coded = if end > stop || token.contains(&b'+') {
            digit || start >= url
        } else {
            token.contains(&b'/') && start >= url
        };
        if coded && cased(token) && token.len() >= min(text, start, end) {
            plus.push_str(&text[copied..start]);
            plus.push_str(MASK);
            copied = end;
        }
        at = end;
    }
    plus.push_str(&text[copied..]);
    runs(&plus, token_byte, |at, all| {
        let min = min(&plus, at, at + all.len());
        if all.len() < min {
            return None;
        }
        let parts = mask_parts(all, min);
        (parts != all)
            .then_some(parts)
            .or_else(|| cased(all.as_bytes()).then(|| MASK.to_owned()))
    })
}

/// The UUIDs and the parts between `_` and `-` of one run that are tokens on their own.
fn mask_parts(run: &str, min: usize) -> String {
    let b = run.as_bytes();
    mask_spans(run, |at| {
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
            part.len() >= min && (coded || cased(part) || part.iter().all(u8::is_ascii_hexdigit));
        Some((if hit { start } else { end }, end))
    })
}
