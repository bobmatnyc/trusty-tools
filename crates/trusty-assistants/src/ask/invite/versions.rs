//! The versions of one invite and the choice of the latest (#12974).
//!
//! Why: a reschedule is a second message that carries the first one's UID,
//! and anyone who knows the UID can mail a third with any time and link.
//! Only the organizer's versions may be chosen, and the organizer is pinned
//! by the first version received.
//! What: [`Version`] is one parsed VEVENT with its Gmail message. [`first`]
//! is the earliest received organizer version; [`latest`] picks by
//! [`TIE_RULE`] among the versions whose ORGANIZER and Gmail sender match the
//! first one's; [`foreign`] lists the organizer versions that do not match.
//! Test: `crate::ask::invite::tests::ics_tests`.

use std::cmp::Ordering;

use serde_json::Value;

use super::ics::IcsEvent;

/// One version of an invite: the event and the message it came in.
#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    pub event: IcsEvent,
    pub message_id: String,
    /// Gmail's `internalDate`, milliseconds; 0 when absent.
    pub received_ms: i64,
    /// The address of the message's `From` header, lower case; `None` when
    /// the message carries none.
    pub sender: Option<String>,
}

/// The tie rule, in words, as tool answers state it.
pub const TIE_RULE: &str = "only versions whose ORGANIZER and sender match the first version \
                            received count; among them the highest SEQUENCE wins; on equal \
                            SEQUENCE the later DTSTAMP wins; then the later Gmail receipt time; \
                            then the greater message id";

/// `Name <a@b>` or `a@b` as `a@b`, lower case; `None` when empty.
fn address_of(raw: &str) -> Option<String> {
    let raw = match raw.rsplit_once('<') {
        Some((_, rest)) => rest.split('>').next().unwrap_or(""),
        None => raw,
    };
    let address = raw.trim().to_ascii_lowercase();
    (!address.is_empty()).then_some(address)
}

/// The address in a Gmail `format=full` message's `From` header.
/// Test: `a_version_from_another_organizer_or_sender_is_never_the_latest`.
pub fn sender_of(message: &Value) -> Option<String> {
    let headers = message.get("payload")?.get("headers")?.as_array()?;
    let from = headers.iter().find_map(|header| {
        let name = header.get("name").and_then(Value::as_str)?;
        if name.eq_ignore_ascii_case("from") {
            header.get("value").and_then(Value::as_str)
        } else {
            None
        }
    })?;
    address_of(from)
}

/// The ORGANIZER and sender of `version`, lower case.
fn source(version: &Version) -> (Option<String>, Option<String>) {
    let organizer = version.event.organizer.as_deref().and_then(address_of);
    (organizer, version.sender.clone())
}

/// Order two versions of one invite by [`TIE_RULE`].
fn rank(a: &Version, b: &Version) -> Ordering {
    a.event
        .sequence
        .cmp(&b.event.sequence)
        .then_with(|| a.event.dtstamp.cmp(&b.event.dtstamp))
        .then_with(|| a.received_ms.cmp(&b.received_ms))
        .then_with(|| a.message_id.cmp(&b.message_id))
}

/// The organizer's first version: the earliest received organizer version,
/// then the lower SEQUENCE, then the smaller message id.
pub fn first(versions: &[Version]) -> Option<&Version> {
    versions
        .iter()
        .filter(|v| v.event.from_organizer())
        .min_by(|a, b| {
            a.received_ms
                .cmp(&b.received_ms)
                .then_with(|| a.event.sequence.cmp(&b.event.sequence))
                .then_with(|| a.message_id.cmp(&b.message_id))
        })
}

/// The organizer's latest version among `versions` by [`TIE_RULE`].
///
/// What: replies and counter-proposals are skipped; so is any version whose
/// ORGANIZER or sender differs from the [`first`] version's (#12974).
/// Test: `two_versions_of_one_uid_yield_the_higher_sequence`,
/// `equal_sequences_fall_back_to_dtstamp_then_receipt`,
/// `a_higher_sequence_wins_over_a_later_dtstamp`,
/// `a_version_from_another_organizer_or_sender_is_never_the_latest`.
pub fn latest(versions: &[Version]) -> Option<&Version> {
    let pinned = source(first(versions)?);
    versions
        .iter()
        .filter(|v| v.event.from_organizer() && source(v) == pinned)
        .max_by(|a, b| rank(a, b))
}

/// The organizer versions whose ORGANIZER or sender differs from the
/// [`first`] version's; [`latest`] never chooses one.
/// Test: `a_version_from_another_organizer_or_sender_is_never_the_latest`.
pub fn foreign(versions: &[Version]) -> Vec<&Version> {
    let Some(pinned) = first(versions).map(source) else {
        return Vec::new();
    };
    versions
        .iter()
        .filter(|v| v.event.from_organizer() && source(v) != pinned)
        .collect()
}
