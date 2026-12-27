//! What a sent mail says in its sender's own words, and whom it went to.
//! #14391
//!
//! Why: a mail carries the text of others: the quoted thread, a forwarded
//! mail, the invitation a calendar reply answers. The knowledge tree of its
//! sender must not hold those as if the sender wrote them.
//! What: [`own_text`], [`cut`], [`clean`] and the address rule are those of
//! the two conversions that made the first entries, so an entry they made and
//! one made today read the same. [`body`] picks the plain text, else the HTML
//! with its quote blocks cut off.
//! [`recipients`] gives one entry per exact address.
//! Test: `super::tests::text_tests`.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use encoding_rs::Encoding;
use regex::Regex;
use trusty_okf::import::sent_mail::names::unquote;

use crate::ask::archive_eligibility::html_text;

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern compiles")
}

/// The line that starts a quoted or forwarded mail.
static QUOTE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:On .{4,200}wrote:|-{2,} ?(?:Forwarded message|Original Message).*|_{8,}|Begin forwarded message:|From: .+@.+)\s*$",
    )
});

/// The same start when a mail client broke it over up to three lines.
static QUOTE_OVER_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"^On .{4,240}?wrote:"));

/// The answer a calendar reply gives; all after it is the invitation.
static REPLY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\S.{0,200}?has (?:tentatively )?(?:accepted|declined|replied)[^.\n]{0,80}?invitation\.?",
    )
});

/// An address inside other text.
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| regex(r"[\w.+'-]+@[\w-]+(?:\.[\w-]+)+"));

/// A whole address, as it stands alone or between `<` and `>`.
static WHOLE_ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"^[^\s<>@"(),;:]+@[\w-]+(?:\.[\w-]+)+$"#));

/// The parts of an HTML mail that are no text.
static UNSEEN: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?is)<head\b.*?</head\s*>|<style\b.*?</style\s*>|<script\b.*?</script\s*>|<title\b.*?</title\s*>|<!--.*?-->",
    )
});

/// The names a mail client gives the block that holds the quoted mail.
const HTML_MARK: &str = "gmail_quote|gmail_attr|gmail_extra|yahoo_quoted|divRplyFwdMsg|\
                         appendonsend|moz-cite-prefix|OutlookMessageHeader|reply-intro|\
                         protonmail_quote|freshdesk_quote";

/// The tag that opens the quoted mail: any `blockquote`, or one whose class
/// or id is a mark.
static HTML_QUOTE: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r#"(?i)<blockquote\b|<[a-z][^>]*\s(?:class|id)\s*=\s*(?:"[^"]*(?:{HTML_MARK})|'[^']*(?:{HTML_MARK})|[^\s>"']*(?:{HTML_MARK}))"#
    ))
});

/// A tag that ends a line.
static HTML_LINE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)</?(?:p|div|br|hr|li|tr|h[1-6]|table|ul|ol|section|pre|blockquote)\b[^>]*>")
});

/// The first line of a copied mail header, in the languages seen.
static HEAD: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^[\s*_]*(?:From|De|Von|Da|Van)[\s*_]*:[\s*_]*\S"));

/// A further line of such a header.
static HEAD_NEXT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^[\s*_]*(?:Sent|Date|To|Cc|Subject|Envoyé|À|Objet|Gesendet|Datum|An|Betreff|Enviado|Para|Asunto|Fecha|Inviato|Oggetto|Data)[\s*_]*:",
    )
});

/// A copied header on one line.
static HEAD_IN_ONE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\bFrom[\s*]*:.{0,200}\b(?:Sent|Date)[\s*]*:"));

/// The line above a forwarded or quoted mail.
static ANNOUNCED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^\W*(?:original message|forwarded message|begin forwarded message|message d'origine|ursprüngliche nachricht|mensaje original)\b\W*",
    )
});

/// How a reply line ends.
static WROTE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(?:\bwrote|\ba écrit|\bschrieb\b.{0,120}|\bescribió|\bha scritto|\bschreef\b.{0,120})\s*:\s*$",
    )
});

/// How a reply line starts, or what stands in one: a date, a time, an address.
static REPLY_START: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^\W*(?:On|Le|Am|El|Il|Op|Em)\s|\d{4}|\d{1,2}[:.]\d{2}|<?[\w.+-]+@[\w.-]+")
});

/// A reply line without a verb: a date, then an address in brackets.
static BY_DATE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\d{1,2}.{0,80}<[^<>\s]+@[^<>\s]+>\s*:\s*$"));

/// One encoded word of a header: charset, form and content (RFC 2047).
static ENCODED: LazyLock<Regex> = LazyLock::new(|| regex(r"=\?([^?]*)\?([bBqQ])\?(.*?)\?="));

/// Any run of white space.
static SPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));

/// The text the sender wrote, from the plain body, else from the HTML one.
///
/// Test: `super::tests::text_tests::the_text_of_others_is_left_out`.
pub(super) fn body(plain: Option<&str>, html: Option<&str>) -> String {
    let text = match plain.filter(|p| !p.trim().is_empty()) {
        Some(plain) => clean(plain),
        None => clean(&lines_of(html.unwrap_or_default())),
    };
    cut(&own_text(&text)).trim().to_string()
}

/// `text` with `\n` for every line end, without control characters and
/// without the code points that stand for no character.
///
/// Why: an entry with one of those cannot be read back by every reader.
/// Test: `super::tests::text_tests::odd_characters_are_left_out`.
pub(super) fn clean(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let ends = ['\r', '\u{85}', '\u{2028}', '\u{2029}'];
    let odd = |c: char| {
        let code = u32::from(c);
        c.is_control() || code & 0xfffe == 0xfffe || (0xfdd0..=0xfdef).contains(&code)
    };
    text.replace(ends, "\n")
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !odd(*c))
        .collect()
}

/// `text` cleaned and on one line.
pub(super) fn line(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `address` without the `+tag` of its first part: the mailbox it reaches.
pub(super) fn untag(address: &str) -> String {
    match address.split_once('@') {
        Some((user, host)) => {
            let user = user.split_once('+').map_or(user, |(user, _)| user);
            format!("{user}@{host}")
        }
        None => address.to_string(),
    }
}

/// `text` up to a copied header or a reply line in a form that
/// [`starts_quote`] does not know: with stars, in another language, without
/// a verb, or broken over up to four lines.
///
/// Test: `super::tests::text_tests::quotes_in_every_known_form_are_cut`.
fn cut(text: &str) -> &str {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut start = 0;
    for (i, line) in lines.iter().enumerate() {
        let near = lines[i + 1..].iter().take(8);
        let mut near = near.filter(|l| !l.trim().is_empty()).take(4);
        let header = HEAD.is_match(line) && near.any(|l| HEAD_NEXT.is_match(l));
        if header
            || HEAD_IN_ONE.is_match(line)
            || ANNOUNCED.is_match(line)
            || (REPLY_START.is_match(line) && is_reply_line(&lines[i..]))
        {
            return &text[..start];
        }
        start += line.len() + 1;
    }
    text
}

/// Whether the first one to four of `lines` together are a reply line.
fn is_reply_line(lines: &[&str]) -> bool {
    (1..=4).any(|n| {
        let some: Vec<&str> = lines.iter().take(n).map(|l| l.trim()).collect();
        let joined = some.join(" ");
        joined.chars().count() < 400 && (WROTE.is_match(&joined) || BY_DATE.is_match(&joined))
    })
}

/// `text` up to the first quoted or forwarded mail, without `>` lines; of a
/// calendar reply only the answer.
///
/// Test: `super::tests::text_tests::the_text_of_others_is_left_out`,
/// `super::tests::text_tests::a_calendar_reply_keeps_only_its_answer`.
fn own_text(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let near: Vec<&str> = lines[i..].iter().take(3).map(|l| l.trim()).collect();
        let joined = near.join(" ");
        if starts_quote(line.trim(), &joined, &near) {
            break;
        }
        if let Some(reply) = REPLY.find(&joined) {
            out.push(reply.as_str().to_string());
            break;
        }
        if !line.trim_start().starts_with('>') {
            out.push(line.trim_end().to_string());
        }
    }
    out.join("\n").trim().to_string()
}

/// Whether a quoted or forwarded mail starts at `line`; `near` is it and the
/// two lines after it, `joined` the same as one line.
fn starts_quote(line: &str, joined: &str, near: &[&str]) -> bool {
    // Outlook puts no mark before the header of the mail it quotes.
    let header = |l: &&str| l.starts_with("Sent:") || l.starts_with("Date:");
    QUOTE.is_match(line)
        || (line.starts_with("On ") && QUOTE_OVER_LINES.is_match(joined))
        || (line.starts_with("From:") && near.iter().skip(1).any(header))
}

/// The text of an HTML mail before its quote block, one line per block.
fn lines_of(html: &str) -> String {
    let html = UNSEEN.replace_all(html, " ");
    let own = HTML_QUOTE
        .find(&html)
        .map_or(&*html, |m| &html[..m.start()]);
    let own = SPACE.replace_all(own, " ");
    let own = html_text(&HTML_LINE.replace_all(&own, "\n"), "");
    let mut out: Vec<&str> = Vec::new();
    for line in own.split('\n').map(str::trim) {
        // One empty line between paragraphs, however many tags stood there.
        if !(line.is_empty() && out.last().is_none_or(|l| l.is_empty())) {
            out.push(line);
        }
    }
    out.join("\n")
}

/// The people in the `To` and `Cc` header values: `(name, address)`, the
/// address in lower case, one per exact address in order of appearance.
///
/// Test: `super::tests::text_tests::each_address_is_one_recipient`.
pub(super) fn recipients(headers: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, address) in headers.iter().flat_map(|h| parts(h)).flat_map(read) {
        match out.iter().position(|(_, a)| *a == address) {
            Some(at) if out[at].0.is_empty() => out[at].0 = name,
            Some(_) => {}
            None => out.push((name, address)),
        }
    }
    out
}

/// The parts of an address header: cut at `,` and `;` outside quotes,
/// comments and angle brackets.
fn parts(header: &str) -> Vec<&str> {
    let (mut out, mut from) = (Vec::new(), 0);
    let (mut quoted, mut angle, mut round, mut skip) = (false, false, 0usize, false);
    for (at, c) in header.char_indices() {
        if skip {
            skip = false;
            continue;
        }
        match c {
            '\\' => skip = true,
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' => round += 1,
            ')' => round = round.saturating_sub(1),
            '<' => angle = true,
            '>' => angle = false,
            ',' | ';' if !angle && round == 0 => {
                out.push(&header[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    out.push(&header[from..]);
    out
}

/// The people one part names: a name with its address, a bare address, or
/// every address found when the part has another form. Quotes around an
/// address are not part of it. #14461
fn read(part: &str) -> Vec<(String, String)> {
    let part = part.trim();
    if let Some(open) = part.rfind('<')
        && let Some(close) = part[open..].find('>')
    {
        let address = unquote(&part[open + 1..open + close]);
        if WHOLE_ADDRESS.is_match(address) {
            return vec![(name_of(&part[..open]), address.to_lowercase())];
        }
    }
    let bare = unquote(part);
    if WHOLE_ADDRESS.is_match(bare) {
        return vec![(String::new(), bare.to_lowercase())];
    }
    ADDRESS
        .find_iter(part)
        .map(|m| (String::new(), unquote(m.as_str()).to_lowercase()))
        .collect()
}

/// A display name, decoded and without its quotes; empty when there is none.
///
/// Fail-Open Check: a name that cannot be decoded is no name. The person then
/// keeps the mark for an unknown name, which is what a reader sees, and the
/// run goes on; no other text takes the place of the name.
/// Test: `super::tests::text_tests::the_shared_name_cases_hold`,
/// `super::tests::text_tests::a_name_that_cannot_be_decoded_is_no_name`.
pub(super) fn name_of(raw: &str) -> String {
    let Some(name) = decoded(&raw.replace('\\', "")) else {
        return String::new();
    };
    let name = line(&name);
    let name = unquote(&name);
    if name.trim_matches(['"', '\'', '`', ' ']).is_empty() {
        return String::new();
    }
    name.to_string()
}

/// `raw` with its encoded words as text; `None` when one cannot be decoded.
///
/// What: neighbours of one charset are decoded together, because a letter can
/// be split over two of them; the white space between two encoded words is
/// not part of the text.
fn decoded(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut open: Option<(&'static Encoding, Vec<u8>)> = None;
    let mut end = 0;
    for word in ENCODED.captures_iter(raw) {
        let whole = word.get(0)?;
        let between = &raw[end..whole.start()];
        end = whole.end();
        let charset = Encoding::for_label_no_replacement(word[1].as_bytes())?;
        let bytes = match &word[2] {
            "b" | "B" => {
                let content = word[3].trim_end_matches('=');
                STANDARD_NO_PAD.decode(content).ok()?
            }
            _ => unescaped(&word[3]),
        };
        if let Some((before, all)) = &mut open
            && between.trim().is_empty()
            && *before == charset
        {
            all.extend(bytes);
            continue;
        }
        if let Some((before, all)) = open.replace((charset, bytes)) {
            out.push_str(&text_of(before, &all)?);
        }
        if !between.trim().is_empty() {
            out.push_str(between);
        }
    }
    if let Some((charset, all)) = open {
        out.push_str(&text_of(charset, &all)?);
    }
    out.push_str(&raw[end..]);
    // What still looks encoded has another form than the standard's.
    (!out.contains("=?")).then_some(out)
}

/// `bytes` in `charset` as text; `None` when they are not in it.
fn text_of(charset: &'static Encoding, bytes: &[u8]) -> Option<String> {
    let text = charset.decode_without_bom_handling_and_without_replacement(bytes)?;
    Some(text.into_owned())
}

/// The bytes of a word in the "Q" form: `_` is a space and `=41` one byte.
fn unescaped(word: &str) -> Vec<u8> {
    let bytes = word.as_bytes();
    let hex = |b: &u8| char::from(*b).to_digit(16);
    let (mut out, mut at) = (Vec::new(), 0);
    while let Some(b) = bytes.get(at) {
        let high = bytes.get(at + 1).and_then(hex);
        let low = bytes.get(at + 2).and_then(hex);
        let code = high.zip(low).filter(|_| *b == b'=');
        match code.and_then(|(high, low)| u8::try_from(high * 16 + low).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(if *b == b'_' { b' ' } else { *b });
                at += 1;
            }
        }
    }
    out
}
