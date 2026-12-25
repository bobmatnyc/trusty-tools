//! The mail look: what counts as new, and what a look does to the position
//! (#12800). The mailbox is a fake; all addresses and ids are synthetic.
//! Test: this file IS the test.

use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;

use super::utc;
use crate::ask::gw_backend::BackendError;
use crate::plan::check::{CheckSpec, Position};
use crate::plan::check_mail::{
    Look, MAX_ITEMS, MailItem, MailPage, MailSource, TOO_MANY, item_of, look, page_of, query,
    start_of,
};

/// A mailbox that answers a search as the service does: received after the
/// query's `after:`, newest first, in pages of `page`.
#[derive(Default)]
struct Inbox {
    mail: Mutex<Vec<MailItem>>,
    page: usize,
    /// Ids whose read answers this error.
    broken: Vec<(String, BackendError)>,
}

fn item(n: usize, received_at: DateTime<Utc>) -> MailItem {
    MailItem {
        id: format!("m{n:03}"),
        received_at,
        from: "sender@example.com".to_string(),
        subject: format!("subject {n}"),
        snippet: String::new(),
    }
}

#[async_trait]
impl MailSource for Inbox {
    async fn search(
        &self,
        account: &str,
        query: &str,
        page: Option<&str>,
    ) -> Result<MailPage, BackendError> {
        assert_eq!(account, "work");
        let after: i64 = query
            .rsplit_once("after:")
            .and_then(|(_, t)| t.parse().ok())
            .expect("after");
        let mut hits: Vec<MailItem> = self.mail.lock().expect("mail").clone();
        hits.retain(|m| m.received_at.timestamp() > after);
        hits.sort_by_key(|m| std::cmp::Reverse(m.received_at));
        let start: usize = page.map_or(0, |p| p.parse().expect("page"));
        let end = (start + self.page).min(hits.len());
        Ok(MailPage {
            ids: hits[start..end].iter().map(|m| m.id.clone()).collect(),
            next: (end < hits.len()).then(|| end.to_string()),
        })
    }

    async fn get(&self, _account: &str, id: &str) -> Result<MailItem, BackendError> {
        if let Some((_, error)) = self.broken.iter().find(|(broken, _)| broken == id) {
            return Err(error.clone());
        }
        let mail = self.mail.lock().expect("mail");
        let found = mail.iter().find(|m| m.id == id).cloned();
        found.ok_or(BackendError::Rejected(404))
    }
}

fn inbox(mail: Vec<MailItem>) -> Inbox {
    Inbox {
        mail: Mutex::new(mail),
        page: 100,
        broken: Vec::new(),
    }
}

fn spec() -> CheckSpec {
    CheckSpec::email("work", Vec::new()).expect("spec")
}

fn from(after: &str) -> Position {
    Position {
        after: utc(after),
        seen: Vec::new(),
    }
}

fn ids(look: &Look) -> Vec<&str> {
    look.items.iter().map(|m| m.id.as_str()).collect()
}

/// Criterion 8, "new": a first look from the plan's creation reports only what
/// came after it, however full the mailbox is; the next look reports nothing
/// twice and still finds a message the index shows late.
#[tokio::test]
async fn only_mail_after_the_position_is_new_and_none_comes_twice() {
    let created = utc("2027-01-01T09:00:00Z");
    let mut old: Vec<MailItem> = (0..300)
        .map(|n| item(n, created - TimeDelta::minutes(5 + n as i64)))
        .collect();
    old.push(item(900, created + TimeDelta::minutes(3)));
    old.push(item(901, created));
    let mail = inbox(old);
    let first = look(
        &mail,
        &spec(),
        &from("2027-01-01T09:00:00Z"),
        utc("2027-01-01T09:15:00Z"),
    )
    .await
    .expect("look");
    assert_eq!(ids(&first), ["m901", "m900"], "oldest first");
    assert_eq!(first.note.items, 2);
    assert_eq!(first.note.position.after, created, "never before creation");

    // Received at 09:10, listed by the search only now.
    let late = item(902, created + TimeDelta::minutes(10));
    mail.mail.lock().expect("mail").push(late);
    let now = utc("2027-01-01T11:00:00Z");
    let second = look(&mail, &spec(), &first.note.position, now)
        .await
        .expect("look");
    assert_eq!(ids(&second), ["m902"]);
    assert_eq!(second.note.position.after, utc("2027-01-01T10:00:00Z"));
    let third = look(&mail, &spec(), &second.note.position, now)
        .await
        .expect("look");
    assert!(third.items.is_empty());
}

/// More than one turn can carry comes over the next looks, none lost or
/// repeated, over as many search pages as needed.
#[tokio::test]
async fn a_backlog_is_reported_oldest_first_over_several_looks() {
    let start = utc("2027-01-01T09:00:00Z");
    let mut mail = inbox(
        (0..45)
            .map(|n| item(n, start + TimeDelta::seconds(n as i64)))
            .collect(),
    );
    mail.page = 7;
    let mut position = from("2027-01-01T09:00:00Z");
    let mut got = Vec::new();
    for want in [MAX_ITEMS, MAX_ITEMS, 5, 0] {
        let found = look(&mail, &spec(), &position, utc("2027-01-01T09:15:00Z"))
            .await
            .expect("look");
        assert_eq!(found.items.len(), want);
        got.extend(found.items.iter().map(|m| m.id.clone()));
        position = found.note.position;
    }
    let all: Vec<String> = (0..45).map(|n| format!("m{n:03}")).collect();
    assert_eq!(got, all);
}

/// Fail-open: one message that cannot be read fails the whole look; only one
/// that is gone is passed over. A listing past the page cap fails too.
#[tokio::test]
async fn an_unreadable_message_fails_the_look_and_a_deleted_one_does_not() {
    let start = utc("2027-01-01T09:00:00Z");
    let now = utc("2027-01-01T09:15:00Z");
    for (error, fails) in [
        (BackendError::Request, true),
        (BackendError::Rejected(403), true),
        (BackendError::Rejected(404), false),
    ] {
        let mut mail = inbox(vec![item(1, start), item(2, start)]);
        mail.broken = vec![("m001".to_string(), error.clone())];
        let found = look(&mail, &spec(), &from("2027-01-01T09:00:00Z"), now).await;
        match fails {
            true => assert_eq!(found, Err(error.to_string())),
            false => assert_eq!(ids(&found.expect("look")), ["m002"]),
        }
    }
    let mut endless = inbox((0..12).map(|n| item(n, start)).collect());
    endless.page = 1;
    let found = look(&endless, &spec(), &from("2027-01-01T09:00:00Z"), now).await;
    assert_eq!(found, Err(TOO_MANY.to_string()));
}

#[test]
fn a_resume_looks_back_one_day_at_most() {
    let held = Position {
        after: utc("2027-01-01T09:00:00Z"),
        seen: vec!["m1".to_string()],
    };
    assert_eq!(start_of(&held, None), held);
    let soon = start_of(&held, Some(utc("2027-01-01T20:00:00Z")));
    assert_eq!(soon, held, "mail from a short pause is reported");
    let late = start_of(&held, Some(utc("2027-01-10T09:00:00Z")));
    assert_eq!(late.after, utc("2027-01-09T09:00:00Z"));
    assert_eq!(late.seen, held.seen);
}

#[test]
fn the_search_names_every_label_and_a_time() {
    let labels = vec!["INBOX".to_string(), "Team/News".to_string()];
    let spec = CheckSpec::email("work", labels).expect("spec");
    let after = DateTime::from_timestamp(1_800_000_000, 0).expect("time");
    assert_eq!(
        query(&spec, after),
        "{label:INBOX label:Team/News} after:1799999999"
    );
}

#[test]
fn a_message_is_read_without_its_body() {
    let answer = json!({
        "id": "m1",
        "internalDate": "1800000000000",
        "snippet": "Are you free",
        "payload": {
            "headers": [
                {"name": "from", "value": "Ann <ann@example.com>"},
                {"name": "Subject", "value": "Lunch"}
            ],
            "body": {"data": "never read"}
        }
    });
    let read = item_of(&answer).expect("item");
    assert_eq!(
        read,
        MailItem {
            id: "m1".to_string(),
            received_at: DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
            from: "Ann <ann@example.com>".to_string(),
            subject: "Lunch".to_string(),
            snippet: "Are you free".to_string(),
        }
    );
    assert_eq!(
        item_of(&json!({"id": "m1"})),
        Err(BackendError::Unexpected),
        "no time, no item"
    );
}

/// Fail-open: an answer of another shape must not read as an empty mailbox.
#[test]
fn an_unexpected_answer_is_an_error_never_no_mail() {
    let empty = page_of(&json!({"resultSizeEstimate": 0})).expect("empty");
    assert_eq!(empty, MailPage::default());
    let page = page_of(&json!({"messages": [{"id": "a"}], "nextPageToken": "t"})).expect("page");
    assert_eq!(page.ids, ["a"]);
    assert_eq!(page.next.as_deref(), Some("t"));
    for odd in [
        json!(null),
        json!({}),
        json!([]),
        json!({"messages": "none"}),
        json!({"messages": [{"threadId": "a"}]}),
    ] {
        assert_eq!(page_of(&odd), Err(BackendError::Unexpected), "{odd}");
    }
}
