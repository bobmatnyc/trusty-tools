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

use super::transactions::{html_text, transaction_of};
use super::{Basis, MessageFacts, Preview, Shown, Signal, Transaction};

/// The largest decoded body read as a complete preview, in bytes.
pub const PREVIEW_CAP: usize = 16 * 1024;
/// The most message text the transaction scan reads, over all parts together,
/// in bytes; more is unclear. Twice the size at which Gmail clips a message
/// (about 102 KB of HTML), with room for its plain-text copy.
// #13772: checked before tags are removed and again before the phrase scan.
pub const TEXT_CAP: usize = 256 * 1024;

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

/// The provider data one message's facts are built from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderMessage {
    /// Provider label or category ids (`INBOX`, `CATEGORY_PROMOTIONS`).
    pub label_ids: Vec<String>,
    /// Header name and value pairs, as the provider sent them.
    pub headers: Vec<(String, String)>,
    /// The message text code read; empty when none was read.
    pub preview: String,
    /// Whether `preview` holds the whole body and every text part was read.
    pub preview_complete: bool,
    /// #13772: the text of the other text parts, HTML with its tags removed,
    /// so an HTML body unlike the plain one cannot hide a transaction. `None`
    /// when the parts are over [`TEXT_CAP`], which leaves the state unclear.
    pub other_text: Option<String>,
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
    /// #13772: the state of a transaction the message is about.
    Transaction,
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

/// SHA-256 hex of everything [`build_facts`] reads: labels, headers, the
/// preview with its completeness and the other text parts. Any change forces
/// a recheck.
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
    match &msg.other_text {
        Some(text) => field(b'o', text.as_bytes()),
        None => field(b'x', &[]),
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The sender (`From`) and `Subject` headers of `msg`, empty when absent.
/// Test: `crate::ask::tests::gmail_archive_tests::the_proposal_and_touch_id_text_show_each_sender_and_subject`.
// #13772: the owner sees these, so code reads them; the model never does.
pub fn shown_of(msg: &ProviderMessage) -> Shown {
    let header = |name| msg.header(name).unwrap_or_default().to_string();
    Shown {
        sender: header("From"),
        subject: header("Subject"),
    }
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
/// important phrase in the subject or body. Code never sets either to `No`:
/// the absence of a phrase does not prove a message is unimportant, so both
/// stay `Unknown` otherwise and the rule answers Review (#13772). The
/// promotions label and bulk headers are recorded as evidence only.
/// #13772: the transaction state is `transaction_of` the senders, subjects
/// and every text part; with an incomplete preview it is `Unclear`, unless
/// what was read is already `Unresolved`. Text over [`TEXT_CAP`] is `Unclear`
/// too. Each fact pushes the provider field it rests on into the provenance.
/// Test: `crate::ask::tests::provider_facts_tests::the_four_cases_hold_through_the_real_source`,
/// `crate::ask::tests::provider_facts_tests::each_fact_records_its_provider_field`.
pub fn build_facts(msg: &ProviderMessage) -> BuiltFacts {
    let mut prov = Vec::new();
    let mut push = |fact: Fact, field: String| prov.push(Provenance { fact, field });
    // #13772: a repeated header is read in full, not only its first value.
    let every = |name: &str| -> Vec<&str> {
        msg.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    };
    let senders = every("From");
    let mut texts = every("Subject");
    texts.push(&msg.preview);
    texts.extend(msg.other_text.as_deref());
    let size: usize = senders.iter().chain(&texts).map(|t| t.len()).sum();
    let over_cap = msg.other_text.is_none() || size > TEXT_CAP;
    let preview = if over_cap {
        // #13772: the unclear transaction below refuses the message, so the
        // owner reads that reason and not "cut-off".
        Preview::Complete
    } else if msg.preview.trim().is_empty() {
        Preview::Missing
    } else if msg.preview_complete {
        Preview::Complete
    } else {
        Preview::Truncated
    };
    let state = match preview {
        _ if over_cap => "over-cap",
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

    let action = if let Some(p) = action_phrase {
        push(Fact::Action, p);
        basis.push(Basis::KeywordMatch);
        Signal::Yes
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
    } else {
        Signal::Unknown
    };
    // #13772: text over the cap is unclear, and is not scanned.
    let (mut transaction, phrase) = if over_cap {
        (Transaction::Unclear, None)
    } else {
        transaction_of(&senders, &texts)
    };
    if let Some(p) = phrase {
        push(Fact::Transaction, format!("text:phrase:{p}"));
    }
    if preview != Preview::Complete && transaction != Transaction::Unresolved {
        transaction = Transaction::Unclear;
    }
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
            transaction,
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

/// Every text part under `part`: whether it is HTML, and its body, or `None`
/// for one that came without its body or does not decode. `left` is the bytes
/// still allowed of [`TEXT_CAP`]; false, reading no more, when a part is over.
// #13772: an unread text part makes the preview incomplete.
fn text_parts(part: &Value, left: &mut usize, out: &mut Vec<(bool, Option<String>)>) -> bool {
    let mime = part.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let mime = mime.to_ascii_lowercase();
    if mime.starts_with("text/") {
        let filename = part.get("filename").and_then(Value::as_str).unwrap_or("");
        let empty = part.pointer("/body/size").and_then(Value::as_u64) == Some(0);
        match part.pointer("/body/data").and_then(Value::as_str) {
            Some(data) => {
                // The decoded size, known before the decode.
                let size = data.trim_end_matches('=').len() * 3 / 4;
                let Some(after) = left.checked_sub(size) else {
                    return false;
                };
                *left = after;
                out.push((mime == "text/html", decode_part(data)));
            }
            // A named file is an attachment, not a body the owner reads inline.
            None if !filename.is_empty() || empty => {}
            None => out.push((false, None)),
        }
    }
    let children = part.get("parts").and_then(Value::as_array);
    children
        .into_iter()
        .flatten()
        .all(|child| text_parts(child, left, out))
}

/// The [`ProviderMessage`] of a Gmail `format=full` message, or `None`
/// when `v` is not one (no `id`).
///
/// What: `labelIds`, `payload.headers`, and as preview the first inline
/// `text/plain` body (else `text/html`) up to [`PREVIEW_CAP`]; a longer body
/// or a message with only a `snippet` is an incomplete preview. #13772: the
/// other text parts go to `other_text`, or `None` there when all the parts are
/// over [`TEXT_CAP`]; a part sent without its body is incomplete too.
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
    let mut parts = Vec::new();
    let mut left = TEXT_CAP;
    let within_cap = text_parts(&payload, &mut left, &mut parts);
    let all_read = parts.iter().all(|(_, text)| text.is_some());
    let mut other_text = String::new();
    for (html, text) in parts.iter().filter(|_| within_cap) {
        let Some(text) = text else { continue };
        if *html {
            // A tag may stand between two words or inside one: read both ways.
            for gap in [" ", ""] {
                other_text.push_str(&html_text(text, gap));
                other_text.push_str(" . ");
            }
        } else if body.as_ref() != Some(text) {
            other_text.push_str(text);
            other_text.push_str(" . ");
        }
    }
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
        preview_complete: preview_complete && all_read,
        other_text: within_cap.then_some(other_text),
    })
}
