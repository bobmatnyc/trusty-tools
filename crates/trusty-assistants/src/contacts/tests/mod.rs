//! Tests for the native contact tables (#13436).
//!
//! Why: the fixture reader, the store and the transfer are file-local, so
//! they are tested in process against a temporary store; the CLI's exit
//! codes are tested against the built binary in `tests/contacts_cli.rs`.
//! Every address is under example.com, example.org or example.net, and every
//! id is letters only.
//! Test: this module IS the test surface.

mod fixture_tests;
mod store_tests;
mod transfer_tests;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::fixture::{GmailFixture, read_fixture};
use super::fold::ContactView;
use super::record::Table;
use super::store::ContactStore;

/// The owner's work and personal Gmail accounts.
const WORK: &str = "owner@example.com";
const HOME: &str = "owner@example.org";

/// A store under a fresh temporary directory.
fn store() -> (tempfile::TempDir, ContactStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = ContactStore::at(dir.path().join("stores").join("contacts.jsonl"));
    (dir, store)
}

/// A fixed instant, so classifications compare equal.
fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-12T15:00:00Z")
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// A Gmail metadata message `days` days before [`now`].
fn msg(id: &str, labels: &[&str], days: i64, headers: &[(&str, &str)]) -> Value {
    let millis = (now() - Duration::days(days)).timestamp_millis();
    let headers: Vec<Value> = headers
        .iter()
        .map(|(n, v)| json!({ "name": n, "value": v }))
        .collect();
    json!({
        "id": id,
        "threadId": format!("thr{id}"),
        "labelIds": labels,
        "internalDate": millis.to_string(),
        "payload": { "headers": headers },
    })
}

/// A sent message from `account` to `to`.
fn sent(account: &str, id: &str, days: i64, to: &str) -> Value {
    msg(id, &["SENT"], days, &[("From", account), ("To", to)])
}

/// A received message from `from`.
fn got(id: &str, days: i64, from: &str) -> Value {
    msg(id, &["INBOX"], days, &[("From", from), ("To", WORK)])
}

/// #13436: a sent message from `account` to `to` in the thread of message
/// `answers` (as [`msg`] names threads).
fn reply(account: &str, id: &str, days: i64, to: &str, answers: &str) -> Value {
    let mut message = sent(account, id, days, to);
    message["threadId"] = json!(format!("thr{answers}"));
    message
}

/// #13436: one work fixture holding a reply and a first send. Ada wrote
/// (`msga`) and the owner answered in her thread (`msgb`): a reply. The owner
/// wrote to bo with nothing from bo before (`msgc`): a first send.
fn first_send_and_reply() -> Vec<Value> {
    vec![
        got("msga", 10, "Ada <ada@example.com>"),
        reply(WORK, "msgb", 9, "ada@example.com", "msga"),
        sent(WORK, "msgc", 5, "bo@example.com"),
    ]
}

/// A fixture for `account` holding `messages`, through the real reader.
fn fixture(account: &str, messages: Vec<Value>) -> GmailFixture {
    read_fixture(&json!({ "account": account, "messages": messages }).to_string()).expect("fixture")
}

/// Ingest `messages` of `account` into `table`.
async fn ingest(store: &ContactStore, table: Table, account: &str, messages: Vec<Value>) {
    store
        .ingest(table, &fixture(account, messages), now())
        .await
        .expect("ingest");
}

/// The contact `email` in `table`, classified at [`now`].
fn view(store: &ContactStore, table: Table, email: &str) -> ContactView {
    store
        .fold()
        .expect("fold")
        .views(Some(table), now())
        .into_iter()
        .find(|v| v.email == email)
        .expect("contact")
}

/// The tier numbers `view` is in.
fn tiers(view: &ContactView) -> Vec<u8> {
    view.tiers.iter().map(|m| m.tier).collect()
}

/// The store file's bytes, empty when it does not exist.
fn bytes(store: &ContactStore) -> Vec<u8> {
    std::fs::read(store.path()).unwrap_or_default()
}

/// #13436: append a newer build's line (`v:2`, work bob tier2 off) and a line
/// of an unknown kind to the store, as lines 2 and 3 when one line is held.
fn add_unread_lines(store: &ContactStore) {
    let mut text = String::from_utf8(bytes(store)).expect("utf8");
    text.push_str(
        r#"{"v":2,"kind":"contact_set","table":"work","email":"bob@example.com","tier2":"off"}"#,
    );
    text.push('\n');
    text.push_str(r#"{"v":1,"kind":"tier3_label","email":"ada@example.com"}"#);
    text.push('\n');
    std::fs::write(store.path(), text).expect("write");
}
