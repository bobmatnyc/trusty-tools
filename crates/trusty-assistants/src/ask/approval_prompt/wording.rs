//! How the presence dialog's line shows one value, a list and a time.
//!
//! Why: every kind of action cuts, counts and codes its facts the same way.
//! What: [`fit`] and [`list`] keep a value and a list in their room and count
//! what they leave out; [`codes`] shows hidden characters; [`span`] is a time.
//! Test: `crate::ask::tests::approval_prompt_tests` — the whole module.

use chrono::{DateTime, NaiveDate, Timelike};

use super::{FIELD, Item, LIMIT, Line, MIN_CUT};
use crate::ask::approval::escaped;

/// As many of `items` as fit in `max`, in order, then how many more there
/// are; when not even the first fits, it is cut. The first always shows.
/// Test: `crate::ask::tests::approval_prompt_tests::a_long_line_counts_what_it_leaves_out`.
pub(super) fn list(items: &[Item], max: usize, noun: &str, each: usize) -> String {
    let Some((label, first)) = items.first() else {
        return format!("no {noun}s");
    };
    let more = |left: usize| match left {
        0 => String::new(),
        n => format!(" and {n} more {noun}{}", plural(n)),
    };
    // Never more items than the line has characters.
    let first_items = items.iter().take(LIMIT);
    let shown: Vec<String> = first_items
        .map(|(label, value)| format!("{label}{}", fit(value, each, false)))
        .collect();
    let line = |n: usize| format!("{}{}", shown[..n].join(", "), more(items.len() - n));
    let mut lines = (1..=shown.len()).rev().map(line);
    let whole = lines.find(|line| width(line) <= max);
    whole.unwrap_or_else(|| {
        let tail = match items.len() - 1 {
            // The line says before the names that they are people.
            n if n > 0 && each == LIMIT => format!(" and {n} more"),
            n => more(n),
        };
        let room = max.saturating_sub(width(label) + width(&tail)).min(each);
        let mut shown = fit(first, room, false);
        if room < FIELD && is_cut(&shown) {
            // More of the value instead of the count of its characters.
            shown = fit(first, room.min(MIN_CUT - 1), false);
        }
        format!("{label}{shown}{tail}")
    })
}

/// `value` as shown, in quotes when `quote` or when it is not one plain word,
/// cut to `max` characters with the count of the characters left out; below
/// [`MIN_CUT`] an ellipsis alone marks the cut.
///
/// What: every character is shown as [`codes`] shows it, and a code is never
/// split. The result is longer than `max` only when `max` is too small for
/// the mark itself.
/// Test: `crate::ask::tests::approval_prompt_tests::a_long_line_counts_what_it_leaves_out`,
/// `crate::ask::tests::approval_prompt_tests::hidden_characters_and_breaks_are_shown_as_codes`.
pub(super) fn fit(value: &str, max: usize, quote: bool) -> String {
    let mark = if quote || value.is_empty() || !value.chars().all(plain) {
        "\""
    } else {
        ""
    };
    let whole = format!("{mark}{}{mark}", codes(value));
    if width(&whole) <= max {
        return whole;
    }
    let total = value.chars().count();
    let cut = |kept: usize| {
        let head: String = value.chars().take(kept).collect();
        let head = format!("{mark}{}\u{2026}{mark}", codes(&head));
        if max < MIN_CUT {
            return head;
        }
        format!("{head} (+{})", count(total - kept, "character"))
    };
    let mut best = cut(0);
    for kept in 1..total.min(max) {
        let longer = cut(kept);
        if width(&longer) > max {
            break;
        }
        best = longer;
    }
    best
}

/// Whether the text `shown` carries the mark of a cut.
pub(super) fn is_cut(shown: &str) -> bool {
    shown.contains('\u{2026}')
}

/// Whether `c` may stand in a value shown without quotes.
pub(super) fn plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || "@.-_+:/".contains(c)
}

/// `value` with hidden characters as the chat shows them ([`escaped`]), and
/// as a code too: each line break, tab or space other than U+0020, each
/// double quote or its look-alike, and each backslash. So a value stays one
/// line, only its own quotes end it, and a backslash always starts a code.
/// Test: `crate::ask::tests::approval_prompt_tests::quotes_and_backslashes_are_shown_as_codes`.
pub(crate) fn codes(value: &str) -> String {
    let coded = |c: char| match u32::from(c) {
        // The double quotes U+201C to U+201F, the double prime and the
        // full-width quote.
        0x201C..=0x201F | 0x2033 | 0xFF02 => true,
        _ => c == '"' || c == '\\' || (c != ' ' && c.is_whitespace()),
    };
    value
        .chars()
        .map(|c| {
            if coded(c) {
                format!("\\u{{{:x}}}", u32::from(c))
            } else {
                escaped(&c.to_string())
            }
        })
        .collect()
}

/// `start` to `end`, RFC 3339 times or whole days, as the owner reads them:
/// the end in the offset of the start, its date only when it differs.
/// Test: `crate::ask::tests::approval_prompt_tests::a_time_shows_its_date_and_offset`.
pub(crate) fn span(start: &str, end: &str) -> Line {
    let day = |raw: &str| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    if let (Some(from), Some(until)) = (day(start), day(end)) {
        return Ok(format!("all day from {from} until {until}"));
    }
    let time = |raw: &str| {
        DateTime::parse_from_rfc3339(raw).map_err(|_| "its time could not be read".to_string())
    };
    let from = time(start)?;
    let to = time(end)?.with_timezone(from.offset());
    let clock = if from.second() == 0 && to.second() == 0 {
        "%H:%M"
    } else {
        "%H:%M:%S"
    };
    let dated = format!("%Y-%m-%d {clock}");
    let until = if from.date_naive() == to.date_naive() {
        clock
    } else {
        dated.as_str()
    };
    Ok(format!(
        "{} to {} ({})",
        from.format(&dated),
        to.format(until),
        from.offset()
    ))
}

/// `n` and `noun`, in the plural unless `n` is 1.
pub(super) fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", plural(n))
}

pub(super) fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The characters `text` takes in the dialog.
pub(super) fn width(text: &str) -> usize {
    text.chars().count()
}
