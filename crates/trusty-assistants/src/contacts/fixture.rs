//! Gmail message fixtures to contact interactions (#13436).
//!
//! Why: slice 1 builds the tables from fixtures, never live Gmail, and the
//! later live slice must feed the same reader; so a fixture is one account's
//! messages in the Gmail API `users.messages.get?format=metadata` shape.
//! What: [`read_fixture`] parses `{"account", "messages": [...]}`;
//! [`interactions`] turns each message into one [`Seen`] per address. A
//! message carrying the `SENT` label is the owner's: every To, Cc and Bcc
//! address is a [`Direction::Sent`] contact. Any other message gives its
//! From address as [`Direction::Received`]. Each [`Seen`] keeps the
//! message's Gmail `threadId`, which is how the fold tells a reply from a
//! first send. The account's
//! own address is never a contact. A draft, a message with no id or date, a
//! message from the account without `SENT`, and an address that does not
//! parse are skipped with a warning each, never silently.
//! Test: `super::tests::fixture_tests` — the whole module.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::ContactError;
use super::record::Direction;

/// One account's Gmail messages, as a fixture file holds them.
#[derive(Debug, Clone, Deserialize)]
pub struct GmailFixture {
    /// The Gmail account the messages belong to.
    pub account: String,
    /// Message metadata objects (`id`, `labelIds`, `internalDate`, `payload.headers`).
    pub messages: Vec<Value>,
}

/// One address seen on one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub message: String,
    pub email: String,
    pub name: Option<String>,
    pub direction: Direction,
    pub date: DateTime<Utc>,
    /// #13436: Gmail `threadId`; `None` when the message carries none.
    pub thread: Option<String>,
}

/// One parsed mailbox: a lower-cased address and its display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailbox {
    pub email: String,
    pub name: Option<String>,
}

/// Parse fixture text; the account must be an address.
/// Test: `super::tests::fixture_tests::a_fixture_without_an_account_address_is_refused`.
pub fn read_fixture(text: &str) -> Result<GmailFixture, ContactError> {
    let mut fixture: GmailFixture = serde_json::from_str(text)
        .map_err(|e| ContactError::Invalid(format!("the fixture does not parse: {e}")))?;
    fixture.account = checked_email(&fixture.account).ok_or_else(|| {
        ContactError::Invalid(format!(
            "the fixture account `{}` is not an address",
            fixture.account
        ))
    })?;
    Ok(fixture)
}

/// Every address on every message of `fixture`, and a warning per skip.
///
/// What: an address repeated on one message (To and Cc) is one [`Seen`].
/// Output order is message order, then header order (To, Cc, Bcc).
/// Test: `super::tests::fixture_tests::sent_mail_gives_recipients_and_received_gives_the_sender`,
/// `super::tests::fixture_tests::every_skip_is_a_warning`.
pub fn interactions(fixture: &GmailFixture) -> (Vec<Seen>, Vec<String>) {
    let mut seen = Vec::new();
    let mut warnings = Vec::new();
    for (index, message) in fixture.messages.iter().enumerate() {
        let at = format!("message {}", index + 1);
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            warnings.push(format!("{at}: no `id`; skipped"));
            continue;
        };
        let labels = labels(message);
        if labels.contains("DRAFT") {
            warnings.push(format!("{at} ({id}): a draft, never sent; skipped"));
            continue;
        }
        let Some(date) = internal_date(message) else {
            warnings.push(format!("{at} ({id}): no readable `internalDate`; skipped"));
            continue;
        };
        let thread = message
            .get("threadId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let sent = labels.contains("SENT");
        let (headers, direction) = match sent {
            true => (&["to", "cc", "bcc"][..], Direction::Sent),
            false => (&["from"][..], Direction::Received),
        };
        let mut emails = BTreeSet::new();
        let mut own = false;
        for header in headers {
            for raw in header_values(message, header) {
                let (boxes, bad) = parse_address_list(&raw);
                for token in bad {
                    warnings.push(format!("{at} ({id}): `{token}` is not an address; skipped"));
                }
                for mailbox in boxes {
                    if mailbox.email == fixture.account {
                        own = true;
                    } else if emails.insert(mailbox.email.clone()) {
                        seen.push(Seen {
                            message: id.to_string(),
                            email: mailbox.email,
                            name: mailbox.name,
                            direction,
                            date,
                            thread: thread.clone(),
                        });
                    }
                }
            }
        }
        if !sent && own {
            warnings.push(format!(
                "{at} ({id}): from the account itself without the SENT label; skipped"
            ));
        } else if emails.is_empty() {
            warnings.push(format!(
                "{at} ({id}): no address other than the account; skipped"
            ));
        }
    }
    (seen, warnings)
}

fn labels(message: &Value) -> BTreeSet<&str> {
    message
        .get("labelIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `internalDate`: epoch milliseconds, as a string (Gmail's form) or a number.
fn internal_date(message: &Value) -> Option<DateTime<Utc>> {
    let raw = message.get("internalDate")?;
    let millis = match raw {
        Value::String(text) => text.parse::<i64>().ok()?,
        other => other.as_i64()?,
    };
    DateTime::from_timestamp_millis(millis)
}

/// Every value of header `name` (any case) in `payload.headers`.
fn header_values(message: &Value, name: &str) -> Vec<String> {
    message
        .pointer("/payload/headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|h| {
            h.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .filter_map(|h| h.get("value").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// Split an address header into mailboxes, and the tokens that are not one.
///
/// What: commas inside a quoted name or angle brackets do not split. A token
/// `Name <addr>` gives the name unquoted; a bare `addr` gives no name. The
/// address is lower-cased.
/// Test: `super::tests::fixture_tests::quoted_names_with_commas_split_once`.
pub fn parse_address_list(raw: &str) -> (Vec<Mailbox>, Vec<String>) {
    let mut boxes = Vec::new();
    let mut bad = Vec::new();
    for token in split_top_level(raw) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        match mailbox(token) {
            Some(mailbox) => boxes.push(mailbox),
            None => bad.push(token.to_string()),
        }
    }
    (boxes, bad)
}

fn split_top_level(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut angle, mut escaped) = (false, false, false);
    for c in raw.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    parts.push(current);
    parts
}

fn mailbox(token: &str) -> Option<Mailbox> {
    let (name, address) = match (token.rfind('<'), token.ends_with('>')) {
        (Some(open), true) => (
            Some(token[..open].trim()),
            &token[open + 1..token.len() - 1],
        ),
        _ => (None, token),
    };
    let email = checked_email(address)?;
    let name = name
        .map(|n| n.trim_matches('"').replace("\\\"", "\"").trim().to_string())
        .filter(|n| !n.is_empty() && n.to_lowercase() != email);
    Some(Mailbox { email, name })
}

/// `raw` trimmed and lower-cased when it is one `local@domain` address.
pub fn checked_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;
    let plain = |s: &str| {
        !s.is_empty()
            && !s
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "<>\",;:@()[]\\".contains(c))
    };
    (plain(local) && plain(domain) && domain.contains('.')).then_some(email)
}
