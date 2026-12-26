//! Whether one Gmail message is direct mail to the owner, so it starts an
//! assistant turn (#12453 M24).
//!
//! Why: the owner ruled (2026-12-06) which mail is a direct message. Mail with
//! a `List-Unsubscribe` or `List-Id` header, or `Precedence: bulk`, or in the
//! Promotions, Updates, Social or Forums tab, starts no turn; every other
//! message does. The accepted plan adds that sent mail, drafts and mail that is
//! not in the inbox start no turn. This module encodes exactly that rule and
//! nothing more, so a later widening is a visible change to it.
//! What: [`classify`] reads the Gmail API message resource (`labelIds` and
//! `payload.headers`) and answers a [`Verdict`]. A skip names the rule that
//! fired as a [`SkipReason`]. Malformed input is skipped, never direct.
//! Test: `a_plain_message_is_direct`, `the_first_matching_rule_wins_in_documented_order`,
//! `malformed_input_is_skipped_never_direct`.

// #12453: M24.A1 owner ruling of 2026-12-06 on which mail starts an event turn.

use serde_json::Value;

// Gmail system label ids. Source: Google's Gmail API documentation, "Manage
// labels" (developers.google.com/gmail/api/guides/labels), the system label
// table; not defined anywhere in this repo. The primary tab is
// `CATEGORY_PERSONAL`, which no rule names, so primary-tab mail is direct.
const INBOX: &str = "INBOX";
const SENT: &str = "SENT";
const DRAFT: &str = "DRAFT";

/// The four tabs the ruling excludes, in the order they are checked.
const TABS: [(&str, SkipReason); 4] = [
    ("CATEGORY_PROMOTIONS", SkipReason::PromotionsTab),
    ("CATEGORY_UPDATES", SkipReason::UpdatesTab),
    ("CATEGORY_SOCIAL", SkipReason::SocialTab),
    ("CATEGORY_FORUMS", SkipReason::ForumsTab),
];

/// Whether a message starts an assistant turn.
///
/// Why: a later poller needs one answer per message, and a skip must say why
/// for its status line.
/// Test: `a_plain_message_is_direct`, `sent_and_draft_are_never_direct`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Direct mail to the owner: it starts a turn.
    Direct,
    /// Not direct: it starts no turn, for the named reason.
    Skipped(SkipReason),
}

/// The rule that made a message start no turn.
///
/// Why: a typed reason lets a caller count skips per rule and lets a test name
/// the rule that fired, which a free-text reason would not.
/// What: one variant per rule; [`SkipReason::as_str`] is its stable text form.
/// Test: `skip_reasons_have_stable_text`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkipReason {
    /// `labelIds` or `payload` is missing or has the wrong shape.
    Malformed,
    /// The message carries the `SENT` label.
    Sent,
    /// The message carries the `DRAFT` label.
    Draft,
    /// The message lacks the `INBOX` label (archived, spam, trash).
    NotInInbox,
    /// The message is in the Promotions tab.
    PromotionsTab,
    /// The message is in the Updates tab.
    UpdatesTab,
    /// The message is in the Social tab.
    SocialTab,
    /// The message is in the Forums tab.
    ForumsTab,
    /// The message carries a `List-Unsubscribe` header.
    ListUnsubscribe,
    /// The message carries a `List-Id` header.
    ListId,
    /// The message carries `Precedence: bulk`.
    PrecedenceBulk,
}

impl SkipReason {
    /// Short stable text for a status line; never changes once shipped.
    ///
    /// Test: `skip_reasons_have_stable_text`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Sent => "sent",
            Self::Draft => "draft",
            Self::NotInInbox => "not-in-inbox",
            Self::PromotionsTab => "tab-promotions",
            Self::UpdatesTab => "tab-updates",
            Self::SocialTab => "tab-social",
            Self::ForumsTab => "tab-forums",
            Self::ListUnsubscribe => "list-unsubscribe",
            Self::ListId => "list-id",
            Self::PrecedenceBulk => "precedence-bulk",
        }
    }
}

/// Classify one Gmail message resource as direct or skipped.
///
/// Why: the owner's ruling decides which mail starts a turn; this is its one
/// implementation, so the poller and its tests cannot disagree on it.
/// What: the input is the Gmail API message resource as JSON. Shape first: a
/// missing or non-array `labelIds`, a non-string label, a missing or
/// non-object `payload`, a non-array `payload.headers`, or a header with no
/// string `name` or a non-string `value` is [`SkipReason::Malformed`]. A
/// missing `payload.headers` is not malformed (a metadata fetch may return
/// none); the message is then classified on its labels alone. The first rule
/// that matches wins, in this order:
///
/// 1. mailbox state: `SENT`, then `DRAFT`, then no `INBOX`;
/// 2. tab: Promotions, Updates, Social, Forums;
/// 3. headers: `List-Unsubscribe`, `List-Id`, `Precedence: bulk`.
///
/// Header names match without case. A `List-Unsubscribe` or `List-Id` header
/// counts when present, even with an empty value. `Precedence` counts only
/// when its value, trimmed, is `bulk` without case; `list` and `junk` do not.
/// No match is [`Verdict::Direct`].
///
/// Test: `the_first_matching_rule_wins_in_documented_order`,
/// `header_names_match_without_case`, `precedence_bulk_is_bulk`,
/// `precedence_other_than_bulk_is_direct`, `auto_submitted_is_direct`,
/// `missing_headers_classify_on_labels_alone`,
/// `malformed_input_is_skipped_never_direct`.
pub(crate) fn classify(message: &Value) -> Verdict {
    verdict(message, true)
}

/// [`classify`] for mail found under labels the owner chose for a routine
/// check (#12800).
///
/// Why: a chosen label stands in for the inbox. A mail filter may file direct
/// mail under it without `INBOX`, and [`SkipReason::NotInInbox`] would then
/// leave out everything the owner asked for.
/// What: every rule of [`classify`] but that one, in the same order.
/// Test: `crate::plan::tests::check_mail_tests::the_classifier_decides_which_mail_is_left_out`.
pub(crate) fn classify_selected(message: &Value) -> Verdict {
    verdict(message, false)
}

/// The one rule set behind [`classify`] and [`classify_selected`].
fn verdict(message: &Value, needs_inbox: bool) -> Verdict {
    match read_shape(message) {
        None => Verdict::Skipped(SkipReason::Malformed),
        Some(shape) => match first_rule(&shape, needs_inbox) {
            Some(reason) => Verdict::Skipped(reason),
            None => Verdict::Direct,
        },
    }
}

/// The parts of a message resource the rule reads.
struct Shape<'a> {
    labels: Vec<&'a str>,
    headers: Vec<(&'a str, &'a str)>,
}

/// Read labels and headers, or `None` when the resource is malformed.
fn read_shape(message: &Value) -> Option<Shape<'_>> {
    let labels = message
        .get("labelIds")?
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    let payload = message.get("payload")?.as_object()?;
    let headers = match payload.get("headers") {
        None => Vec::new(),
        Some(list) => list
            .as_array()?
            .iter()
            .map(read_header)
            .collect::<Option<Vec<_>>>()?,
    };
    Some(Shape { labels, headers })
}

/// One `{name, value}` header; an absent `value` reads as empty.
fn read_header(entry: &Value) -> Option<(&str, &str)> {
    let name = entry.get("name")?.as_str()?;
    let value = match entry.get("value") {
        None => "",
        Some(value) => value.as_str()?,
    };
    Some((name, value))
}

/// The first skip rule that matches, in the order [`classify`] documents.
fn first_rule(shape: &Shape<'_>, needs_inbox: bool) -> Option<SkipReason> {
    let has_label = |wanted: &str| shape.labels.contains(&wanted);
    let has_header = |wanted: &str| {
        shape
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
    };
    if has_label(SENT) {
        return Some(SkipReason::Sent);
    }
    if has_label(DRAFT) {
        return Some(SkipReason::Draft);
    }
    if needs_inbox && !has_label(INBOX) {
        return Some(SkipReason::NotInInbox);
    }
    for (label, reason) in TABS {
        if has_label(label) {
            return Some(reason);
        }
    }
    if has_header("List-Unsubscribe") {
        return Some(SkipReason::ListUnsubscribe);
    }
    if has_header("List-Id") {
        return Some(SkipReason::ListId);
    }
    let bulk = shape.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Precedence") && value.trim().eq_ignore_ascii_case("bulk")
    });
    if bulk {
        return Some(SkipReason::PrecedenceBulk);
    }
    None
}

#[cfg(test)]
#[path = "classify_tests.rs"]
mod classify_tests;
