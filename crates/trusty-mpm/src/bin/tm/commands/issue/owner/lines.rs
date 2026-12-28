//! The three fixed ownership lines of an issue comment (#8250).
//!
//! Why: comments are untrusted text, so ownership is read from a fixed grammar
//! only. A line that resembles one and does not parse makes the answer unclear;
//! skipping it could hide an owner.
//! What: [`scan`] reads one comment. The fixed line is the comment's first
//! non-blank line, because the rule asks for it as its own comment.
//! Test: `owner_lines_*` in `tests.rs`.

/// Starts the text of a claim that records a confirmation (#8250 B5).
///
/// Why: "confirmed" in ordinary words must not replace a holder.
pub(super) const CONFIRMED: &str = "confirmed by ";

/// A session as a fixed line names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Who {
    /// Session name: ASCII letters, digits and `. _ - /` only.
    pub(super) name: String,
    /// The 8-character short id, lowercase.
    pub(super) id: Option<String>,
}

/// One parsed ownership line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Line {
    /// `Claimed by session …`
    Claimed {
        /// The session that claims.
        who: Who,
        /// The text after the date starts with [`CONFIRMED`] and a name.
        confirmed: bool,
    },
    /// `Withdrawn by session …`
    Withdrawn(Who),
    /// `Handed off by session … to session …`
    HandedOff {
        /// The session that gives the issue up.
        from: Who,
        /// The session that receives it.
        to: Who,
    },
}

/// What one comment says about ownership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Scan {
    /// Nothing.
    Nothing,
    /// Text that resembles a fixed line and does not parse as one.
    Near,
    /// Exactly one fixed line.
    Fixed(Line),
}

/// Read one comment body.
///
/// Test: `owner_lines_parse_the_three_fixed_forms_8250`,
/// `owner_lines_near_misses_are_not_skipped_8250`.
pub(super) fn scan(body: &str) -> Scan {
    let mut lines = body
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty());
    let Some(first) = lines.next() else {
        return Scan::Nothing;
    };
    if lines.any(resembles) {
        return Scan::Near;
    }
    match parse(first) {
        Some(line) => Scan::Fixed(line),
        None if resembles(first) => Scan::Near,
        None => Scan::Nothing,
    }
}

/// Whether `line` could be meant as an ownership line.
///
/// What: a line that starts with claimed, withdrawn or handed off, or one that
/// says `claimed by session` anywhere. Old claims have no session name, for
/// example `Claimed, 2026-12-26: work has started.`
/// Test: `owner_an_old_claim_shape_is_unclear_8250`.
pub(super) fn resembles(line: &str) -> bool {
    let plain: String = line
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '~') && !super::is_hidden(*c))
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let start = plain.trim_start_matches(|c: char| !c.is_alphabetic());
    ["claimed", "withdrawn", "handed off"].iter().any(|verb| {
        let starts = start
            .strip_prefix(verb)
            .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric));
        starts || plain.contains(&format!("{verb} by session"))
    })
}

/// Parse one line against the fixed grammar.
fn parse(line: &str) -> Option<Line> {
    if let Some(rest) = line.strip_prefix("Claimed by session ") {
        let (who, rest) = who(rest)?;
        let rest = date(rest)?;
        let doing = rest.strip_prefix(" — ");
        let ends = matches!(rest, "" | ".") || doing.is_some();
        let confirmed = doing
            .and_then(|text| text.strip_prefix(CONFIRMED))
            .is_some_and(|by| !by.trim().is_empty());
        return ends.then_some(Line::Claimed { who, confirmed });
    }
    if let Some(rest) = line.strip_prefix("Withdrawn by session ") {
        let (who, rest) = who(rest)?;
        return matches!(date(rest)?, "" | ".").then_some(Line::Withdrawn(who));
    }
    let rest = line.strip_prefix("Handed off by session ")?;
    let (from, rest) = who(rest)?;
    let (to, rest) = who(rest.strip_prefix(" to session ")?)?;
    let complete = to.id.is_some() && matches!(date(rest)?, "" | ".");
    complete.then_some(Line::HandedOff { from, to })
}

/// `<name>[ (id <8 hex>)]`, and what follows it.
fn who(text: &str) -> Option<(Who, &str)> {
    let end = text.find([' ', ',']).unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    let valid = !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    if !valid {
        return None;
    }
    let (id, rest) = match rest.strip_prefix(" (id ") {
        Some(rest) => {
            let (id, rest) = rest.split_once(')')?;
            (
                Some(super::short_id(id).filter(|s| s.len() == id.len())?),
                rest,
            )
        }
        None => (None, rest),
    };
    let name = name.to_string();
    Some((Who { name, id }, rest))
}

/// `, <YYYY-MM-DD>`, and what follows it.
fn date(text: &str) -> Option<&str> {
    let text = text.strip_prefix(", ")?;
    let day = text.get(..10)?;
    let shaped = day.bytes().enumerate().all(|(i, b)| {
        if i == 4 || i == 7 {
            b == b'-'
        } else {
            b.is_ascii_digit()
        }
    });
    let real = shaped && chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok();
    real.then(|| &text[10..])
}
