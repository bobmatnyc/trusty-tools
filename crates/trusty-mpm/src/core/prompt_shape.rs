//! Whether a `UserPromptSubmit` prompt is one a human typed (#9389).
//!
//! Why: `tm hook --capture-prompt` stores human prompts only. A session's
//! `UserPromptSubmit` also fires for turns no human typed: Architect and
//! supervisor relays, poller wakes, cross-session messages, task
//! notifications and `<system-reminder>` injections. The relay marker and the
//! cross-session tag were already matched by the daemon's message events
//! (`daemon::action_events::message`, `::received`); they live here now, so
//! the hook and the daemon read one definition each.
//! What: [`skip_reason`] names why a prompt is not human, or `None`;
//! [`is_human_prompt`] is its negation. [`is_short_non_answer`] is the one
//! check that needs the transcript, so the caller applies it.
//! Test: `prompt_shape_tests.rs`.

use std::sync::LazyLock;

use regex::Regex;

/// `[<Name> Architect HH:MMZ]`, or the older `supervisor` form; the last
/// minute digit may be `x` (the Architect's `relay-marker.py` grammar).
/// Anchored: a relay starts with its marker (`relay.sh`'s `MARKER_RE`).
// #9389: moved from `daemon::action_events::message`, which re-uses it.
pub static RELAY_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[(?:[A-Za-z][A-Za-z -]{0,40}? )?(?:Architect|supervisor) \d{2}:\d[\dx]Z\]")
        .expect("a literal pattern compiles")
});

/// The poller's wake, `[poll HH:MMZ] ...` (`fleet_poll_wake.py`).
pub static POLL_WAKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[poll \d{2}:\d{2}Z\]").expect("a literal pattern compiles"));

/// The opening of a cross-session message block.
// #9389: moved from `daemon::action_events::received`, which re-uses it.
pub const CROSS_SESSION_OPEN_TAG: &str = "<cross-session-message";

/// Blocks the harness injects into a prompt; a prompt that is only these is
/// not human.
const INJECTED_TAGS: [&str; 2] = ["system-reminder", "task-notification"];

/// A bare slash command: `/name` with no argument text.
static BARE_SLASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/[\w:.-]+$").expect("a literal pattern compiles"));

/// The longest prompt, in characters, that can count as a short non-answer.
pub const SHORT_NON_ANSWER_MAX_CHARS: usize = 24;

/// The most words a short non-answer has.
pub const SHORT_NON_ANSWER_MAX_WORDS: usize = 3;

/// Why a prompt is not a human prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Only `<system-reminder>` / `<task-notification>` blocks, or blank.
    SystemInjected,
    /// An Architect or supervisor relay.
    Relay,
    /// A `[poll HH:MMZ]` wake.
    PollWake,
    /// A `<cross-session-message` block.
    CrossSession,
    /// A slash command with no text.
    BareSlashCommand,
}

impl SkipReason {
    /// The ledger label for this reason.
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemInjected => "system_injected",
            Self::Relay => "relay",
            Self::PollWake => "poll_wake",
            Self::CrossSession => "cross_session",
            Self::BareSlashCommand => "bare_slash_command",
        }
    }
}

/// Why `prompt` is not one a human typed, or `None` when it is.
///
/// Why: see the module doc.
/// What: removes every injected block ([`INJECTED_TAGS`]); a blank remainder
/// is [`SkipReason::SystemInjected`]. The trimmed remainder is then matched
/// against [`RELAY_MARKER`] (first line), [`POLL_WAKE`],
/// [`CROSS_SESSION_OPEN_TAG`] and a bare `/command`, in that order.
/// Test: `each_non_human_shape_has_its_reason`, `a_typed_prompt_is_human`.
pub fn skip_reason(prompt: &str) -> Option<SkipReason> {
    let rest = strip_injected(prompt);
    let rest = rest.trim();
    if rest.is_empty() {
        return Some(SkipReason::SystemInjected);
    }
    let first = rest.lines().next().unwrap_or_default().trim();
    if RELAY_MARKER.is_match(first) {
        Some(SkipReason::Relay)
    } else if POLL_WAKE.is_match(rest) {
        Some(SkipReason::PollWake)
    } else if rest.starts_with(CROSS_SESSION_OPEN_TAG) {
        Some(SkipReason::CrossSession)
    } else if BARE_SLASH.is_match(rest) {
        Some(SkipReason::BareSlashCommand)
    } else {
        None
    }
}

/// Whether a human typed `prompt`: [`skip_reason`] found nothing.
///
/// Test: `a_typed_prompt_is_human`.
pub fn is_human_prompt(prompt: &str) -> bool {
    skip_reason(prompt).is_none()
}

/// Whether `prompt` is a short non-answer such as `ok`, `yes` or `go`.
///
/// What: at most [`SHORT_NON_ANSWER_MAX_WORDS`] words and
/// [`SHORT_NON_ANSWER_MAX_CHARS`] characters once trimmed. The caller skips it
/// only when no assistant question precedes it.
/// Test: `short_non_answers_are_recognised`.
pub fn is_short_non_answer(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    trimmed.chars().count() <= SHORT_NON_ANSWER_MAX_CHARS
        && trimmed.split_whitespace().count() <= SHORT_NON_ANSWER_MAX_WORDS
}

/// `prompt` with every `<tag ...>...</tag>` block of [`INJECTED_TAGS`] removed.
/// An unclosed tag stays: a human may type `<system-reminder>` in prose.
// #9389 (critic round): only a block with its closing tag is injected text.
fn strip_injected(prompt: &str) -> String {
    let mut out = prompt.to_string();
    for tag in INJECTED_TAGS {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        while let Some(start) = out.find(&open) {
            let Some(at) = out[start..].find(&close) else {
                break;
            };
            out.replace_range(start..start + at + close.len(), "");
        }
    }
    out
}

#[cfg(test)]
#[path = "prompt_shape_tests.rs"]
mod tests;
