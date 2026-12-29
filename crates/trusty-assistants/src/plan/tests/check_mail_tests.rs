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
    Look, MAX_ITEMS, MAX_READS, MailItem, MailPage, MailSource, TOO_MANY, item_of, item_path, look,
    page_of, query, start_of,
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
        left_out: false,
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
    assert_eq!(second.note.position.after, created);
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

/// B2: a host clock three hours ahead during one look hides no mail that
/// arrives until the clock is corrected; the position follows the mailbox.
#[tokio::test]
async fn a_clock_that_ran_ahead_for_one_look_loses_no_mail() {
    let start = from("2027-01-01T09:00:00Z");
    let ahead = utc("2027-01-01T13:00:00Z");
    // With mail to read, list mail alone, and nothing at all.
    let at = utc("2027-01-01T09:59:00Z");
    for first_mail in [vec![item(1, at)], vec![newsletter(1, at)], vec![]] {
        let mail = inbox(first_mail);
        let first = look(&mail, &spec(), &start, ahead).await.expect("look");
        let later = item(2, utc("2027-01-01T10:05:00Z"));
        mail.mail.lock().expect("mail").push(later);
        let corrected = utc("2027-01-01T10:15:00Z");
        let second = look(&mail, &spec(), &first.note.position, corrected)
            .await
            .expect("look");
        assert_eq!(ids(&second), ["m002"]);
    }
    // The newest message sets the position, one hour back.
    let mail = inbox(vec![item(3, utc("2027-01-01T12:00:00Z"))]);
    let found = look(&mail, &spec(), &start, ahead).await.expect("look");
    assert_eq!(found.note.position.after, utc("2027-01-01T11:00:00Z"));
}

/// Newsletter `n`, received at `received_at`.
fn newsletter(n: usize, received_at: DateTime<Utc>) -> MailItem {
    MailItem {
        left_out: true,
        ..item(n, received_at)
    }
}

/// A full page of newsletters holds up no direct mail: the limit of a turn
/// counts direct messages only. Past the read limit the next look goes on
/// behind what this one passed, and nothing is lost or repeated.
#[tokio::test]
async fn newsletters_before_a_direct_mail_do_not_hold_it_up() {
    let start = utc("2027-01-01T09:00:00Z");
    let now = utc("2027-01-01T09:15:00Z");
    let from = from("2027-01-01T09:00:00Z");
    let after = |n: usize| start + TimeDelta::seconds(n as i64);
    let mut one_page: Vec<MailItem> = (0..100).map(|n| newsletter(n, after(n))).collect();
    one_page.push(item(100, after(100)));
    let found = look(&inbox(one_page), &spec(), &from, now)
        .await
        .expect("look");
    assert_eq!(ids(&found), ["m100"]);
    assert_eq!((found.note.items, found.note.left_out), (1, 100));

    let more = MAX_READS + 50;
    let mut many: Vec<MailItem> = (0..more).map(|n| newsletter(n, after(n))).collect();
    many.push(item(more, after(more)));
    let mail = inbox(many);
    let first = look(&mail, &spec(), &from, now).await.expect("look");
    assert!(first.items.is_empty());
    assert_eq!(first.note.left_out as usize, MAX_READS);
    let second = look(&mail, &spec(), &first.note.position, now)
        .await
        .expect("look");
    assert_eq!(ids(&second), [format!("m{more}")]);
    assert_eq!(second.note.left_out, 50);
    let third = look(&mail, &spec(), &second.note.position, now)
        .await
        .expect("look");
    assert_eq!((third.note.items, third.note.left_out), (0, 0));
}

/// Newsletters between direct mail take no place in the turn, and a direct
/// message read past the limit is not passed over.
#[tokio::test]
async fn the_limit_of_a_turn_counts_direct_mail_only() {
    let start = utc("2027-01-01T09:00:00Z");
    let now = utc("2027-01-01T09:15:00Z");
    // Even numbers are newsletters, odd ones direct: 25 of each.
    let mail = inbox(
        (0..50)
            .map(|n| match n % 2 {
                0 => newsletter(n, start + TimeDelta::seconds(n as i64)),
                _ => item(n, start + TimeDelta::seconds(n as i64)),
            })
            .collect(),
    );
    let first = look(&mail, &spec(), &from("2027-01-01T09:00:00Z"), now)
        .await
        .expect("look");
    assert_eq!((first.items.len(), first.note.left_out), (MAX_ITEMS, 20));
    let second = look(&mail, &spec(), &first.note.position, now)
        .await
        .expect("look");
    assert_eq!(ids(&second), ["m041", "m043", "m045", "m047", "m049"]);
    assert_eq!(second.note.left_out, 5);
}

/// The owner's ruling of 2026-12-06, through the one classifier. A message it
/// cannot judge is reported, and a chosen label stands in for the inbox.
#[test]
fn the_classifier_decides_which_mail_is_left_out() {
    let of = |labels: serde_json::Value, header: Option<(&str, &str)>| {
        let headers: Vec<_> = header
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        json!({"id": "m1", "internalDate": "1800000000000", "labelIds": labels,
            "payload": {"headers": headers}})
    };
    let list = Some(("List-Id", "<news.example.com>"));
    let unsubscribe = Some(("list-unsubscribe", "<https://example.com/u>"));
    let bare = json!({"id": "m1", "internalDate": "1800000000000"});
    let odd = Some(("Subject", "Lunch"));
    let mut unreadable = of(json!(["INBOX"]), list);
    unreadable["payload"]["headers"] = json!([{"value": "no name"}]);
    for (name, message, left_out) in [
        ("mailing list", of(json!(["INBOX"]), list), true),
        ("newsletter", of(json!(["INBOX"]), unsubscribe), true),
        (
            "bulk",
            of(json!(["INBOX"]), Some(("Precedence", "bulk"))),
            true,
        ),
        (
            "promotion",
            of(json!(["INBOX", "CATEGORY_PROMOTIONS"]), None),
            true,
        ),
        ("own sent mail", of(json!(["SENT"]), None), true),
        ("direct", of(json!(["INBOX", "UNREAD"]), odd), false),
        ("no header", of(json!(["INBOX"]), None), false),
        ("no labels and no headers", bare, false),
        ("unreadable header", unreadable, false),
        ("filed under a label", of(json!(["Label_7"]), odd), false),
        ("a list under a label", of(json!(["Label_7"]), list), true),
    ] {
        assert_eq!(item_of(&message).expect(name).left_out, left_out, "{name}");
    }
}

#[test]
fn a_message_is_asked_with_the_headers_the_ruling_reads() {
    let path = item_path("a/b");
    assert!(
        path.starts_with("messages/a%2Fb?format=metadata&"),
        "{path}"
    );
    for header in [
        "From",
        "Subject",
        "List-Unsubscribe",
        "List-Id",
        "Precedence",
    ] {
        let asked = format!("&metadataHeaders={header}");
        assert_eq!(path.matches(&asked).count(), 1, "{path}");
    }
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
        "{label:INBOX label:Team/News} -in:spam -in:trash after:1799999999"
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
            left_out: false,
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
