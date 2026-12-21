//! Message facts built by code from what the mail provider returns (#13772).
//!
//! Why: #13772 facts-builder slice — archive eligibility may rest only on
//! facts code establishes from the provider's own data for the authorized
//! account, never on a model's claim. Anything code cannot establish stays
//! [`Signal::Unknown`], which the rule turns into Review.
//! What: [`ProviderMessage`] is the provider data the facts read: labels or
//! categories, headers and the message preview. [`parse_gmail_message`]
//! reads it from a Gmail `format=full` message. [`build_facts`] maps it to
//! [`MessageFacts`] and records one [`Provenance`] row per provider field
//! each fact rests on. [`preview_digest`] is the SHA-256 the records key on.
//! Test: `crate::ask::tests::provider_facts_tests::the_four_cases_hold_through_the_real_source`,
//! `crate::ask::tests::provider_facts_tests::each_fact_records_its_provider_field`,
//! `crate::ask::tests::provider_facts_tests::a_gmail_message_parses_labels_headers_and_preview`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Basis, MessageFacts, Preview, Signal};

/// The largest decoded body read as a complete preview, in bytes.
pub const PREVIEW_CAP: usize = 16 * 1024;

/// Provider labels that mark a message as one the owner needs.
const IMPORTANT_LABELS: &[&str] = &["IMPORTANT", "STARRED"];
/// The provider category of bulk promotional mail.
const PROMO_LABEL: &str = "CATEGORY_PROMOTIONS";
/// `Precedence` header values that mark bulk mail.
const BULK_PRECEDENCE: &[&str] = &["bulk", "list", "junk"];
/// Preview phrases that ask the owner to act. A match only ever gives Keep.
const ACTION_PHRASES: &[&str] = &[
    "please sign",
    "signature due",
    "signature required",
    "action required",
    "please reply",
    "respond by",
    "payment due",
    "rsvp",
    "refund",
];
/// Preview phrases that carry information the owner needs. Keep only.
const IMPORTANT_PHRASES: &[&str] = &[
    "service interruption",
    "outage",
    "security alert",
    "account suspended",
    "incident",
    "cancelled",
    "canceled",
    "shut off",
];
/// Phrases of routine marketing. #13772 control round: "no action" and "no
/// important information" need one in the subject AND one in the body;
/// headers and category alone never suffice.
const ROUTINE_PHRASES: &[&str] = &[
    "% off",
    "sale",
    "discount",
    "coupon",
    "promo code",
    "new arrivals",
    "newsletter",
];

/// The provider data one message's facts are built from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderMessage {
    /// Provider label or category ids (`INBOX`, `CATEGORY_PROMOTIONS`).
    pub label_ids: Vec<String>,
    /// Header name and value pairs, as the provider sent them.
    pub headers: Vec<(String, String)>,
    /// The message text code read; empty when none was read.
    pub preview: String,
    /// Whether `preview` holds the whole body.
    pub preview_complete: bool,
}

impl ProviderMessage {
    fn has_label(&self, label: &str) -> bool {
        self.label_ids.iter().any(|l| l == label)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Which fact a [`Provenance`] row supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    Action,
    Important,
    Preview,
    Evidence,
}

/// One provider field a fact rests on, such as `label:IMPORTANT`,
/// `header:List-Unsubscribe` or `preview:phrase:please sign`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub fact: Fact,
    pub field: String,
}

/// Facts with the provider fields each one rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltFacts {
    pub facts: MessageFacts,
    pub provenance: Vec<Provenance>,
}

/// SHA-256 hex of everything [`build_facts`] reads: labels, headers and the
/// preview with its completeness. Any change forces a recheck.
/// Test: `crate::ask::tests::provider_facts_tests::a_changed_preview_forces_a_recheck`.
pub fn preview_digest(msg: &ProviderMessage) -> String {
    let mut h = Sha256::new();
    // #13772 fix round: every field is length-prefixed, so no two field
    // lists hash alike by moving bytes across a boundary.
    let mut field = |tag: u8, bytes: &[u8]| {
        h.update([tag]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    for label in &msg.label_ids {
        field(b'l', label.as_bytes());
    }
    for (name, value) in &msg.headers {
        field(b'n', name.as_bytes());
        field(b'v', value.as_bytes());
    }
    field(b'c', &[u8::from(msg.preview_complete)]);
    field(b'p', msg.preview.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The bulk-mail header fields present on `msg`.
fn bulk_headers(msg: &ProviderMessage) -> Vec<String> {
    let mut found = Vec::new();
    if msg.header("List-Unsubscribe").is_some() {
        found.push("header:List-Unsubscribe".to_string());
    }
    if let Some(p) = msg.header("Precedence")
        && BULK_PRECEDENCE.contains(&p.trim().to_ascii_lowercase().as_str())
    {
        found.push(format!("header:Precedence={}", p.trim()));
    }
    found
}

/// The first phrase of `phrases` in the lowercased `preview`.
fn phrase_in(preview: &str, phrases: &[&'static str]) -> Option<&'static str> {
    phrases.iter().copied().find(|p| preview.contains(p))
}

/// Facts of `msg`, from its provider data alone.
///
/// Why: #13772 — the one place facts are made; a model has no input here.
/// What: preview is `Missing` when empty, `Truncated` when not the whole
/// body, else `Complete`. Action is `Yes` on an action phrase in the subject
/// or body; importance is `Yes` on an `IMPORTANT` or `STARRED` label or an
/// important phrase in the subject or body. Both are `No` only with positive
/// routine evidence: a complete preview, the `CATEGORY_PROMOTIONS` label, a
/// bulk header (`List-Unsubscribe`, `Precedence: bulk`), no important label,
/// no action or important phrase, and a routine-marketing phrase in the
/// subject AND in the body. Every other case stays `Unknown`. Each fact
/// pushes the provider field it rests on into the provenance.
/// Test: `crate::ask::tests::provider_facts_tests::the_four_cases_hold_through_the_real_source`,
/// `crate::ask::tests::provider_facts_tests::each_fact_records_its_provider_field`.
pub fn build_facts(msg: &ProviderMessage) -> BuiltFacts {
    let mut prov = Vec::new();
    let mut push = |fact: Fact, field: String| prov.push(Provenance { fact, field });
    let preview = if msg.preview.trim().is_empty() {
        Preview::Missing
    } else if msg.preview_complete {
        Preview::Complete
    } else {
        Preview::Truncated
    };
    let state = match preview {
        Preview::Complete => "complete",
        Preview::Truncated => "truncated",
        Preview::Missing => "missing",
    };
    push(Fact::Preview, format!("preview:{state}"));
    let text = msg.preview.to_lowercase();
    // #13772 control round: the subject is read as well as the body.
    let subject = msg.header("Subject").unwrap_or_default().to_lowercase();
    let in_either = |phrases: &[&'static str]| {
        phrase_in(&subject, phrases)
            .map(|p| format!("subject:phrase:{p}"))
            .or_else(|| phrase_in(&text, phrases).map(|p| format!("preview:phrase:{p}")))
    };
    let mut basis = Vec::new();
    let action_phrase = in_either(ACTION_PHRASES);
    let important_phrase = in_either(IMPORTANT_PHRASES);
    let important_label = IMPORTANT_LABELS.iter().find(|l| msg.has_label(l));
    let bulk = bulk_headers(msg);
    let promo = msg.has_label(PROMO_LABEL) && !bulk.is_empty() && important_label.is_none();
    let routine = match (
        phrase_in(&subject, ROUTINE_PHRASES),
        phrase_in(&text, ROUTINE_PHRASES),
    ) {
        (Some(s), Some(b)) => Some([
            format!("subject:routine:{s}"),
            format!("preview:routine:{b}"),
        ]),
        _ => None,
    };
    let routine = routine.filter(|_| promo && preview == Preview::Complete);
    let bulk_no = routine.is_some() && action_phrase.is_none() && important_phrase.is_none();

    let action = if let Some(p) = action_phrase {
        push(Fact::Action, p);
        basis.push(Basis::KeywordMatch);
        Signal::Yes
    } else if let Some(fields) = routine.as_ref().filter(|_| bulk_no) {
        for field in fields {
            push(Fact::Action, field.clone());
        }
        basis.push(Basis::KeywordMatch);
        Signal::No
    } else {
        Signal::Unknown
    };
    let important = if let Some(l) = important_label {
        push(Fact::Important, format!("label:{l}"));
        basis.push(Basis::ProviderLabels);
        Signal::Yes
    } else if let Some(p) = important_phrase {
        push(Fact::Important, p);
        basis.push(Basis::KeywordMatch);
        Signal::Yes
    } else if let Some(fields) = routine.as_ref().filter(|_| bulk_no) {
        for field in fields {
            push(Fact::Important, field.clone());
        }
        Signal::No
    } else {
        Signal::Unknown
    };
    if promo {
        push(Fact::Evidence, format!("label:{PROMO_LABEL}"));
        basis.push(Basis::ProviderLabels);
        for field in bulk {
            push(Fact::Evidence, field);
        }
        basis.push(Basis::MailHeaders);
    }
    basis.dedup();
    BuiltFacts {
        facts: MessageFacts {
            action,
            important,
            preview,
            basis,
        },
        provenance: prov,
    }
}

/// Decodes one Gmail base64url body part.
fn decode_part(data: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')).ok()?;
    String::from_utf8(bytes).ok()
}

/// The first inline body of `mime` in the part tree of `part`.
fn find_body(part: &Value, mime: &str) -> Option<String> {
    if part.get("mimeType").and_then(Value::as_str) == Some(mime)
        && let Some(data) = part.pointer("/body/data").and_then(Value::as_str)
    {
        return decode_part(data);
    }
    part.get("parts")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|p| find_body(p, mime))
}

/// The [`ProviderMessage`] of a Gmail `format=full` message, or `None`
/// when `v` is not one (no `id`).
///
/// What: `labelIds`, `payload.headers`, and as preview the first inline
/// `text/plain` body (else `text/html`) up to [`PREVIEW_CAP`]; a longer body
/// or a message with only a `snippet` is an incomplete preview.
/// Test: `crate::ask::tests::provider_facts_tests::a_gmail_message_parses_labels_headers_and_preview`.
pub fn parse_gmail_message(v: &Value) -> Option<ProviderMessage> {
    v.get("id").and_then(Value::as_str)?;
    let label_ids = v
        .get("labelIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let headers = v
        .pointer("/payload/headers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    let name = h.get("name").and_then(Value::as_str)?;
                    let value = h.get("value").and_then(Value::as_str)?;
                    Some((name.to_string(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let payload = v.get("payload").cloned().unwrap_or(Value::Null);
    let body = find_body(&payload, "text/plain").or_else(|| find_body(&payload, "text/html"));
    let (preview, preview_complete) = match body {
        Some(b) if b.len() <= PREVIEW_CAP => (b, true),
        Some(b) => {
            let mut end = PREVIEW_CAP;
            while !b.is_char_boundary(end) {
                end -= 1;
            }
            (b[..end].to_string(), false)
        }
        None => {
            let snippet = v.get("snippet").and_then(Value::as_str).unwrap_or("");
            (snippet.to_string(), false)
        }
    };
    Some(ProviderMessage {
        label_ids,
        headers,
        preview,
        preview_complete,
    })
}
