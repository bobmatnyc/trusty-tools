//! Gmail fixtures to interactions (#13436).
//! Test: this file IS the test.

use serde_json::json;

use super::{WORK, fixture, got, msg, sent};
use crate::contacts::fixture::{Mailbox, interactions, parse_address_list, read_fixture};
use crate::contacts::record::Direction;

/// Why: Tier 1 rests on direction — a SENT message gives its recipients,
/// any other message its sender, and the account itself is never a contact.
#[test]
fn sent_mail_gives_recipients_and_received_gives_the_sender() {
    let mail = fixture(
        WORK,
        vec![
            msg(
                "msga",
                &["SENT"],
                3,
                &[
                    ("From", WORK),
                    ("To", "Ada Example <ada@example.com>, owner@example.com"),
                    ("Cc", "bo@example.com, ADA@example.com"),
                ],
            ),
            got("msgb", 2, "Cy <cy@example.net>"),
        ],
    );
    let (seen, warnings) = interactions(&mail);
    assert!(warnings.is_empty(), "{warnings:?}");
    let rows: Vec<(&str, &str, Direction, Option<&str>)> = seen
        .iter()
        .map(|s| {
            (
                s.message.as_str(),
                s.email.as_str(),
                s.direction,
                s.name.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "msga",
                "ada@example.com",
                Direction::Sent,
                Some("Ada Example")
            ),
            ("msga", "bo@example.com", Direction::Sent, None),
            ("msgb", "cy@example.net", Direction::Received, Some("Cy")),
        ]
    );
}

/// Why: the brief's rule — a skipped message or address is a warning, never
/// silent.
#[test]
fn every_skip_is_a_warning() {
    let mut no_id = got("msgx", 1, "dee@example.com");
    no_id.as_object_mut().expect("object").remove("id");
    let mut no_date = got("msgc", 1, "dee@example.com");
    no_date
        .as_object_mut()
        .expect("object")
        .remove("internalDate");
    let mail = fixture(
        WORK,
        vec![
            no_id,
            msg("msgb", &["DRAFT"], 1, &[("To", "dee@example.com")]),
            no_date,
            got("msgd", 1, WORK),
            sent(WORK, "msge", 1, "not-an-address, eve@example.com"),
            sent(WORK, "msgf", 1, WORK),
        ],
    );
    let (seen, warnings) = interactions(&mail);
    let emails: Vec<&str> = seen.iter().map(|s| s.email.as_str()).collect();
    assert_eq!(emails, vec!["eve@example.com"]);
    let expected = [
        "message 1: no `id`",
        "message 2 (msgb): a draft",
        "message 3 (msgc): no readable `internalDate`",
        "message 4 (msgd): from the account itself without the SENT label",
        "message 5 (msge): `not-an-address` is not an address",
        "message 6 (msgf): no address other than the account",
    ];
    assert_eq!(warnings.len(), expected.len(), "{warnings:?}");
    for (warning, want) in warnings.iter().zip(expected) {
        assert!(warning.starts_with(want), "{warning} vs {want}");
    }
}

/// Why: a quoted display name may hold a comma; splitting on it would invent
/// a bad address and lose the name.
#[test]
fn quoted_names_with_commas_split_once() {
    let (boxes, bad) = parse_address_list(r#""Example, Ada" <Ada@Example.com>, bo@example.com"#);
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(
        boxes,
        vec![
            Mailbox {
                email: "ada@example.com".to_string(),
                name: Some("Example, Ada".to_string()),
            },
            Mailbox {
                email: "bo@example.com".to_string(),
                name: None,
            },
        ]
    );
}

/// Why: the account decides which address is the owner's own; a fixture
/// whose account is not an address cannot be read safely.
#[test]
fn a_fixture_without_an_account_address_is_refused() {
    let text = json!({ "account": "owner", "messages": [] }).to_string();
    let err = read_fixture(&text).expect_err("refused");
    assert!(err.is_refusal());
    assert!(err.to_string().contains("not an address"), "{err}");
}
