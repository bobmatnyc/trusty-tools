//! Versioned JSON export and import with a preview (#13436).
//! Test: this file IS the test.

use serde_json::{Value, json};

use super::{WORK, add_unread_lines, bytes, got, ingest, now, sent, store, view};
use crate::contacts::ContactError;
use crate::contacts::fold::Settings;
use crate::contacts::record::{Table, TierOverride};
use crate::contacts::store::ContactStore;
use crate::contacts::transfer::{self, EXPORT_SCHEMA};

/// A store holding ada (sent to) and cy (received from) in the work table.
async fn seeded() -> (tempfile::TempDir, ContactStore) {
    let (dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![
            sent(WORK, "msga", 2, "Ada Example <ada@example.com>"),
            got("msgb", 1, "cy@example.net"),
        ],
    )
    .await;
    (dir, store)
}

/// An import document with `contacts`.
fn doc(contacts: Value) -> String {
    json!({ "schema": EXPORT_SCHEMA, "version": 1, "contacts": contacts }).to_string()
}

/// Why: criterion 4 and the brief — a preview reports the settings change,
/// every added and changed contact and every ignored field, and never
/// writes, not even to create a missing store.
#[tokio::test]
async fn preview_reports_and_never_writes() {
    let (_dir, empty) = store();
    transfer::plan(&empty.fold().expect("fold"), &doc(json!([]))).expect("plan");
    assert!(!empty.path().exists(), "a preview created the store");

    let (_dir, store) = seeded().await;
    let before = bytes(&store);
    let text = json!({
        "schema": EXPORT_SCHEMA,
        "version": 1,
        "colour": "blue",
        "settings": { "tier2_min_messages": 3 },
        "contacts": [
            { "table": "work", "email": "Ada@Example.com", "name": "Ada E", "tier2": "on", "mood": 1 },
            { "table": "personal", "email": "dee@example.org" },
            { "table": "work", "email": "cy@example.net", "tier1": "auto", "messages": 9 },
        ],
    })
    .to_string();
    let plan = transfer::plan(&store.fold().expect("fold"), &text).expect("plan");
    assert_eq!(bytes(&store), before, "a preview wrote");
    let settings = plan.settings.as_ref().expect("settings change");
    assert_eq!(
        (settings.from.as_str(), settings.to.as_str()),
        ("5 messages in 365 days", "3 messages in 365 days")
    );
    let changes: Vec<(Table, &str, bool, Vec<&str>)> = plan
        .changes
        .iter()
        .map(|c| {
            (
                c.table,
                c.email.as_str(),
                c.new,
                c.fields.iter().map(|f| f.field).collect(),
            )
        })
        .collect();
    assert_eq!(
        changes,
        vec![
            (Table::Work, "ada@example.com", false, vec!["name", "tier2"]),
            (Table::Personal, "dee@example.org", true, vec![]),
        ]
    );
    assert_eq!(plan.unchanged, 1);
    assert!(plan.problems.is_empty(), "{:?}", plan.problems);
    assert_eq!(
        plan.warnings,
        vec![
            "the document: unknown field `colour` ignored",
            "contact 1: unknown field `mood` ignored",
        ]
    );
}

/// Why: criterion 4 — an import applied twice changes nothing the second
/// time.
#[tokio::test]
async fn apply_is_idempotent() {
    let (_dir, store) = seeded().await;
    let text = doc(json!([
        { "table": "work", "email": "ada@example.com", "name": "Ada E", "tier1": "off" },
        { "table": "personal", "email": "dee@example.org", "tier1": "on" },
    ]));
    let first = transfer::apply(&store, &text, now()).await.expect("apply");
    assert_eq!(first.changes.len(), 2);
    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!(
        (ada.name.as_deref(), ada.tier1),
        (Some("Ada E"), TierOverride::Off)
    );
    assert_eq!(
        view(&store, Table::Personal, "dee@example.org").tiers.len(),
        1
    );
    let before = bytes(&store);
    let second = transfer::apply(&store, &text, now()).await.expect("again");
    assert!(second.is_noop(), "{second:?}");
    assert_eq!(second.unchanged, 2);
    assert_eq!(bytes(&store), before, "a second apply wrote");
}

/// Why: #13436 — the preview of a store holding a newer build's line shows
/// bob as new; it must say which store lines it could not read, and
/// `--apply` must refuse instead of appending a v1 line that would override
/// the newer one. The override writes and still reports them.
#[tokio::test]
async fn an_import_over_unread_lines_warns_and_apply_is_refused() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    add_unread_lines(&store);
    let before = bytes(&store);
    let text = doc(json!([{ "table": "work", "email": "bob@example.com", "tier2": "on" }]));
    let unread = [
        "store line 2: skipped a `contact_set` record of version 2, written by a newer build or of an unknown kind",
        "store line 3: skipped a `tier3_label` record of version 1, written by a newer build or of an unknown kind",
    ];
    let preview = transfer::plan(&store.fold().expect("fold"), &text).expect("plan");
    assert_eq!(preview.warnings, unread);
    assert_eq!(preview.unread_lines, 2);

    let err = transfer::apply(&store, &text, now())
        .await
        .expect_err("apply over unread lines");
    assert!(err.is_refusal(), "{err}");
    assert!(err.to_string().contains(unread[0]), "{err}");
    assert_eq!(bytes(&store), before, "a refused import wrote");

    let allowed = ContactStore::at(store.path()).allowing_unread(true);
    let applied = transfer::apply(&allowed, &text, now())
        .await
        .expect("allowed");
    assert_eq!(applied.warnings, unread);
    assert_eq!(applied.changes.len(), 1);
}

/// Why: criterion 4 — export then readback keeps the configuration: the
/// settings and every contact's owner-set fields, in the same order.
#[tokio::test]
async fn export_then_import_keeps_the_configuration() {
    let (_dir, store) = seeded().await;
    let tight = Settings {
        tier2_min_messages: 2,
        tier2_window_days: 30,
    };
    store.set_threshold(tight, now()).await.expect("threshold");
    let edits = doc(json!([
        { "table": "work", "email": "cy@example.net", "name": "Cy", "tier2": "off" },
    ]));
    transfer::apply(&store, &edits, now()).await.expect("edit");
    let exported = serde_json::to_string(&transfer::export(&store.fold().expect("fold"), now()))
        .expect("json");
    let same = transfer::plan(&store.fold().expect("fold"), &exported).expect("plan");
    assert!(
        same.is_noop(),
        "an export does not read back as itself: {same:?}"
    );

    let (_dir2, fresh) = super::store();
    transfer::apply(&fresh, &exported, now())
        .await
        .expect("readback");
    let again =
        serde_json::to_value(transfer::export(&fresh.fold().expect("fold"), now())).expect("json");
    let first: Value = serde_json::from_str(&exported).expect("json");
    assert_eq!(configuration(&again), configuration(&first));
    assert_eq!(
        again["settings"],
        json!({ "tier2_min_messages": 2, "tier2_window_days": 30 })
    );
}

/// The configuration part of an export: settings and owner-set fields.
fn configuration(doc: &Value) -> Value {
    let contacts: Vec<Value> = doc["contacts"]
        .as_array()
        .expect("contacts")
        .iter()
        .map(|c| json!([c["table"], c["email"], c["name"], c["tier1"], c["tier2"]]))
        .collect();
    json!({ "settings": doc["settings"], "contacts": contacts })
}

/// Why: the brief's forward-compatibility rule for the file format — a
/// newer version is refused whole; every version up to ours reads.
#[test]
fn a_newer_version_is_refused_and_older_reads() {
    let fold = crate::contacts::ContactFold::default();
    for version in [0, transfer::EXPORT_VERSION + 1] {
        let text = json!({ "schema": EXPORT_SCHEMA, "version": version }).to_string();
        let err = transfer::plan(&fold, &text).expect_err("refused");
        assert!(err.is_refusal());
        assert!(
            err.to_string().contains("this build reads versions 1 to"),
            "{err}"
        );
    }
    for version in 1..=transfer::EXPORT_VERSION {
        let text = json!({ "schema": EXPORT_SCHEMA, "version": version }).to_string();
        assert_eq!(
            transfer::plan(&fold, &text).expect("reads").version,
            version
        );
    }
    let wrong = json!({ "schema": "something.else", "version": 1 }).to_string();
    assert!(transfer::plan(&fold, &wrong).is_err());
}

/// Why: criterion 4 — conflicts are reported, and an import with any problem
/// writes nothing.
#[tokio::test]
async fn duplicates_and_bad_entries_are_problems() {
    let (_dir, store) = seeded().await;
    let text = doc(json!([
        { "table": "work", "email": "ada@example.com", "name": "One" },
        { "table": "work", "email": "ADA@example.com", "name": "Two" },
        { "table": "office", "email": "bo@example.com" },
        { "table": "work", "email": "not-an-address" },
        { "table": "work", "email": "cy@example.net", "tier1": "maybe" },
    ]));
    let plan = transfer::plan(&store.fold().expect("fold"), &text).expect("plan");
    assert_eq!(plan.problems.len(), 4, "{:?}", plan.problems);
    assert!(plan.problems[0].starts_with("contact 2: a second entry for ada@example.com"));
    let before = bytes(&store);
    let err = transfer::apply(&store, &text, now())
        .await
        .expect_err("refused");
    assert!(matches!(err, ContactError::Invalid(_)), "{err}");
    assert!(
        err.to_string()
            .contains("4 problem(s); nothing was written"),
        "{err}"
    );
    assert_eq!(bytes(&store), before);
}
