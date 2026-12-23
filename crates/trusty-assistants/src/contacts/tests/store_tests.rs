//! The contact store, its fold and the tiers (#13436).
//! Test: this file IS the test.

use serde_json::json;

use super::{
    HOME, WORK, add_unread_lines, bytes, first_send_and_reply, fixture, got, ingest, now, reply,
    sent, store, tiers, view,
};
use crate::contacts::fold::{Basis, Settings};
use crate::contacts::record::Table;
use crate::contacts::store::ContactStore;
use crate::contacts::transfer;
use crate::contacts::{ContactError, TierOverride};

/// Why: criterion 1 — repeated ingestion creates no duplicate contact or
/// interaction count, and writes nothing.
#[tokio::test]
async fn ingest_twice_adds_no_duplicate() {
    let (_dir, store) = store();
    let mail = fixture(
        WORK,
        vec![
            sent(WORK, "msga", 3, "ada@example.com, bo@example.com"),
            got("msgb", 2, "ada@example.com"),
        ],
    );
    let first = store
        .ingest(Table::Work, &mail, now())
        .await
        .expect("first");
    assert_eq!((first.added, first.already), (3, 0));
    let before = bytes(&store);
    let again = store
        .ingest(Table::Work, &mail, now())
        .await
        .expect("again");
    assert_eq!((again.added, again.already), (0, 3));
    assert_eq!(bytes(&store), before, "a repeat ingest wrote a line");
    let views = store.fold().expect("fold").views(None, now());
    assert_eq!(views.len(), 2);
    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!((ada.messages, ada.sent), (2, 1));
}

/// Why: criterion 1 — work and personal are separate tables; one address in
/// both is two rows, each counting only its own account's mail.
#[tokio::test]
async fn work_and_personal_tables_are_separate() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    ingest(
        &store,
        Table::Personal,
        HOME,
        vec![
            got("msgb", 1, "ada@example.com"),
            got("msgc", 2, "ada@example.com"),
        ],
    )
    .await;
    let work = view(&store, Table::Work, "ada@example.com");
    let home = view(&store, Table::Personal, "ada@example.com");
    assert_eq!((work.messages, tiers(&work)), (1, vec![1]));
    assert_eq!((home.messages, tiers(&home)), (2, vec![]));
    assert!(
        !work.tiers[0].reason.contains(HOME),
        "{}",
        work.tiers[0].reason
    );
    let fold = store.fold().expect("fold");
    let only_work: Vec<Table> = fold
        .views(Some(Table::Work), now())
        .iter()
        .map(|v| v.table)
        .collect();
    assert_eq!(only_work, vec![Table::Work]);
}

/// Why: one account's evidence must never show in the other table.
#[tokio::test]
async fn an_account_stays_in_its_first_table() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    let before = bytes(&store);
    let mail = fixture(WORK, vec![sent(WORK, "msgb", 1, "bo@example.com")]);
    let err = store
        .ingest(Table::Personal, &mail, now())
        .await
        .expect_err("refused");
    assert!(matches!(err, ContactError::Invalid(_)), "{err}");
    assert!(err.to_string().contains("--table work"), "{err}");
    assert_eq!(bytes(&store), before);
}

/// Why: criterion 2 and #13436 — mail the owner sent with no reply on
/// record is Tier 1 provisional, not confirmed, with a readable reason; mail
/// only received sets no tier.
#[tokio::test]
async fn sent_mail_without_a_reply_is_provisional_with_a_reason() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![
            sent(WORK, "msga", 10, "ada@example.com"),
            sent(WORK, "msgb", 4, "ada@example.com"),
            got("msgc", 1, "cy@example.net"),
        ],
    )
    .await;
    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!((ada.sent_to, ada.replied_to), (true, false));
    assert_eq!(ada.tiers.len(), 1);
    assert_eq!(
        (ada.tiers[0].tier, ada.tiers[0].basis),
        (1, Basis::Provisional)
    );
    assert_eq!(
        ada.tiers[0].reason,
        "you sent mail to this address but no reply to its mail is on record (2 messages, last on 2026-12-08, from owner@example.com); provisional, not confirmed Tier 1"
    );
    let cy = view(&store, Table::Work, "cy@example.net");
    assert_eq!((cy.sent_to, cy.replied_to), (false, false));
    assert!(tiers(&cy).is_empty());
}

/// Why: #13436 — the owner's Tier 1 is "anyone I've ever replied to". One
/// fixture holds a reply (Ada wrote, the owner answered in her thread) and a
/// first send (the owner wrote to bo first): the reply is Tier 1 on
/// evidence with `replied_to`; the first send is `sent_to` only and
/// provisional.
#[tokio::test]
async fn a_first_send_is_provisional_and_a_reply_is_tier1() {
    let (_dir, store) = store();
    ingest(&store, Table::Work, WORK, first_send_and_reply()).await;

    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!((ada.sent_to, ada.replied_to), (true, true));
    assert_eq!(ada.tiers.len(), 1);
    assert_eq!(
        (ada.tiers[0].tier, ada.tiers[0].basis),
        (1, Basis::Evidence)
    );
    assert_eq!(
        ada.tiers[0].reason,
        "you replied to this address (1 message, last on 2026-12-03, from owner@example.com)"
    );

    let bo = view(&store, Table::Work, "bo@example.com");
    assert_eq!((bo.sent_to, bo.replied_to), (true, false));
    assert_eq!(bo.tiers.len(), 1);
    assert_eq!(
        (bo.tiers[0].tier, bo.tiers[0].basis),
        (1, Basis::Provisional)
    );
    assert!(
        bo.tiers[0]
            .reason
            .contains("provisional, not confirmed Tier 1"),
        "{}",
        bo.tiers[0].reason
    );

    let fold = store.fold().expect("fold");
    let ada = fold.contact(Table::Work, "ada@example.com").expect("ada");
    let bo = fold.contact(Table::Work, "bo@example.com").expect("bo");
    assert_eq!((ada.sent_to(), ada.replied_to()), (true, true));
    assert_eq!((bo.sent_to(), bo.replied_to()), (true, false));
}

/// Why: #13436 — a send is a reply only when it answers the contact's mail in
/// that thread. Mail to ada in a new thread after she wrote in another, mail
/// in her thread dated before her message, and a reply-all reaching bo, who
/// was not the sender, are each `sent_to` only and provisional.
#[tokio::test]
async fn a_send_answering_nothing_in_its_thread_stays_provisional() {
    let (_dir, store) = store();
    let all = "cy@example.net, ada@example.com, bo@example.com";
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![
            got("msga", 10, "ada@example.com"),
            sent(WORK, "msgb", 8, "ada@example.com"),
            got("msgc", 3, "cy@example.net"),
            reply(WORK, "msgd", 2, all, "msgc"),
            reply(WORK, "msge", 20, "dee@example.net", "msgf"),
            got("msgf", 1, "dee@example.net"),
        ],
    )
    .await;
    for email in ["ada@example.com", "bo@example.com", "dee@example.net"] {
        let contact = view(&store, Table::Work, email);
        assert_eq!(
            (contact.sent_to, contact.replied_to),
            (true, false),
            "{email}"
        );
        assert_eq!(contact.tiers[0].basis, Basis::Provisional, "{email}");
    }
    let cy = view(&store, Table::Work, "cy@example.net");
    assert_eq!((cy.sent_to, cy.replied_to), (true, true));
    assert_eq!(cy.tiers[0].basis, Basis::Evidence);
}

/// Why: #13436 — a store line written before `thread` existed still loads,
/// with no warning and no unread line; its sent mail cannot be shown to be a
/// reply, so it is provisional.
#[tokio::test]
async fn a_line_without_a_thread_loads_and_stays_provisional() {
    let (_dir, store) = store();
    let lines = [
        r#"{"v":1,"kind":"interaction","at":"2026-12-12T15:00:00Z","table":"work","account":"owner@example.com","message":"msga","email":"ada@example.com","direction":"received","date":"2026-12-01T15:00:00Z"}"#,
        r#"{"v":1,"kind":"interaction","at":"2026-12-12T15:00:00Z","table":"work","account":"owner@example.com","message":"msgb","email":"ada@example.com","direction":"sent","date":"2026-12-02T15:00:00Z"}"#,
    ];
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("dir");
    std::fs::write(store.path(), format!("{}\n{}\n", lines[0], lines[1])).expect("write");
    let fold = store.fold().expect("fold");
    assert!(fold.warnings().is_empty(), "{:?}", fold.warnings());
    assert_eq!(fold.unread_lines(), 0);
    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!(
        (ada.messages, ada.sent_to, ada.replied_to),
        (2, true, false)
    );
    assert_eq!(ada.tiers[0].basis, Basis::Provisional);
}

/// Why: criteria 2 and 3 — Tier 2 is a configurable count of messages in a
/// window, labelled proposed; changing the setting changes the result and
/// the setting survives a reopen.
#[tokio::test]
async fn the_tier2_threshold_is_a_setting() {
    let (_dir, store) = store();
    let mut mail: Vec<_> = ["msga", "msgb", "msgc", "msgd"]
        .iter()
        .map(|id| got(id, 20, "cy@example.net"))
        .collect();
    mail.push(got("msge", 400, "cy@example.net"));
    ingest(&store, Table::Work, WORK, mail).await;
    assert!(tiers(&view(&store, Table::Work, "cy@example.net")).is_empty());
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![got("msgf", 5, "cy@example.net")],
    )
    .await;
    let cy = view(&store, Table::Work, "cy@example.net");
    assert_eq!((cy.tiers[0].tier, cy.tiers[0].basis), (2, Basis::Proposed));
    assert!(
        cy.tiers[0]
            .reason
            .contains("5 messages in the last 365 days (threshold 5)")
    );

    let tight = Settings {
        tier2_min_messages: 2,
        tier2_window_days: 10,
    };
    assert_eq!(store.set_threshold(tight, now()).await.expect("set"), tight);
    let reopened = ContactStore::at(store.path());
    assert_eq!(reopened.fold().expect("fold").settings(), tight);
    assert!(tiers(&view(&reopened, Table::Work, "cy@example.net")).is_empty());
    let wide = Settings {
        tier2_min_messages: 6,
        tier2_window_days: 500,
    };
    store.set_threshold(wide, now()).await.expect("set");
    assert_eq!(tiers(&view(&store, Table::Work, "cy@example.net")), vec![2]);

    let before = bytes(&store);
    let zero = Settings {
        tier2_min_messages: 0,
        tier2_window_days: 10,
    };
    assert!(store.set_threshold(zero, now()).await.is_err());
    store.set_threshold(wide, now()).await.expect("same");
    assert_eq!(
        bytes(&store),
        before,
        "a refused or unchanged threshold wrote"
    );
}

/// Why: criteria 2 and 3 — an owner override wins over the evidence in both
/// directions, and a later ingest (a refresh) keeps it.
#[tokio::test]
async fn an_override_beats_the_evidence_both_ways() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![got("msgb", 1, "cy@example.net")],
    )
    .await;
    let doc = json!({
        "schema": transfer::EXPORT_SCHEMA,
        "version": 1,
        "contacts": [
            { "table": "work", "email": "ada@example.com", "tier1": "off" },
            { "table": "work", "email": "cy@example.net", "tier1": "on", "tier2": "on" },
        ],
    });
    transfer::apply(&store, &doc.to_string(), now())
        .await
        .expect("apply");
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msgc", 1, "ada@example.com")],
    )
    .await;
    let ada = view(&store, Table::Work, "ada@example.com");
    assert_eq!((ada.tier1, tiers(&ada)), (TierOverride::Off, vec![]));
    let cy = view(&store, Table::Work, "cy@example.net");
    assert_eq!(tiers(&cy), vec![1, 2]);
    assert!(cy.tiers.iter().all(|m| m.basis == Basis::Owner));
    assert_eq!(cy.tiers[0].reason, "the owner set Tier 1 on");
}

/// Why: the tables survive a restart: a second store over the same file
/// reads the same contacts in the same order.
#[tokio::test]
async fn a_new_store_instance_reads_the_same_tables() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "bo@example.com, ada@example.com")],
    )
    .await;
    ingest(
        &store,
        Table::Personal,
        HOME,
        vec![got("msgb", 1, "cy@example.net")],
    )
    .await;
    let first = store.fold().expect("fold").views(None, now());
    let order: Vec<(Table, &str)> = first.iter().map(|v| (v.table, v.email.as_str())).collect();
    assert_eq!(
        order,
        vec![
            (Table::Work, "ada@example.com"),
            (Table::Work, "bo@example.com"),
            (Table::Personal, "cy@example.net"),
        ]
    );
    let again = ContactStore::at(store.path())
        .fold()
        .expect("fold")
        .views(None, now());
    assert_eq!(again, first);
}

/// Why: the forward-compatibility rule — a newer build's line, or a kind
/// this build does not know, is skipped with a warning; the rest is read and
/// the store stays writable with the explicit override (#13436).
#[tokio::test]
async fn a_newer_or_unknown_line_is_skipped_with_a_warning() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    let mut text = String::from_utf8(bytes(&store)).expect("utf8");
    text.push_str(r#"{"v":2,"kind":"interaction","shape":"new"}"#);
    text.push('\n');
    text.push_str(r#"{"v":1,"kind":"tier3_label","email":"ada@example.com"}"#);
    text.push('\n');
    std::fs::write(store.path(), text).expect("write");
    let fold = store.fold().expect("fold");
    assert_eq!(fold.warnings().len(), 2, "{:?}", fold.warnings());
    assert!(fold.warnings()[0].starts_with("line 2: skipped a `interaction` record of version 2"));
    assert!(fold.warnings()[1].starts_with("line 3: skipped a `tier3_label` record of version 1"));
    assert_eq!(
        tiers(&view(&store, Table::Work, "ada@example.com")),
        vec![1]
    );
    ingest(
        &ContactStore::at(store.path()).allowing_unread(true),
        Table::Work,
        WORK,
        vec![sent(WORK, "msgb", 1, "bo@example.com")],
    )
    .await;
    assert_eq!(tiers(&view(&store, Table::Work, "bo@example.com")), vec![1]);
}

/// Why: #13436 — a write planned against a read that omits a newer build's
/// line could override it (bob's tier2 off) or bind an account twice, so
/// `ingest` and `threshold` refuse, naming every unread line, and write
/// nothing; with `allowing_unread` the ingest writes and its report carries
/// the store's warnings.
#[tokio::test]
async fn a_write_over_unread_lines_is_refused_unless_allowed() {
    let (_dir, store) = store();
    ingest(
        &store,
        Table::Work,
        WORK,
        vec![sent(WORK, "msga", 1, "ada@example.com")],
    )
    .await;
    add_unread_lines(&store);
    assert_eq!(store.fold().expect("fold").unread_lines(), 2);
    let before = bytes(&store);
    let msgs = fixture(WORK, vec![sent(WORK, "msgb", 1, "bob@example.com")]);
    let err = store
        .ingest(Table::Personal, &msgs, now())
        .await
        .expect_err("ingest over unread lines");
    let text = err.to_string();
    assert!(err.is_refusal(), "{text}");
    assert!(text.contains("2 line(s) this build cannot read"), "{text}");
    assert!(
        text.contains("store line 2: skipped a `contact_set` record of version 2"),
        "{text}"
    );
    assert!(
        text.contains("store line 3: skipped a `tier3_label` record of version 1"),
        "{text}"
    );
    assert!(text.contains("--allow-unread-lines"), "{text}");
    let wide = Settings {
        tier2_min_messages: 9,
        tier2_window_days: 30,
    };
    let err = store
        .set_threshold(wide, now())
        .await
        .expect_err("threshold");
    assert!(err.to_string().contains("cannot read"), "{err}");
    assert_eq!(bytes(&store), before, "a refused write wrote");

    let allowed = ContactStore::at(store.path()).allowing_unread(true);
    let report = allowed
        .ingest(Table::Work, &msgs, now())
        .await
        .expect("allowed ingest");
    assert_eq!(report.added, 1);
    assert_eq!(
        &report.warnings[..2],
        [
            "store line 2: skipped a `contact_set` record of version 2, written by a newer build or of an unknown kind",
            "store line 3: skipped a `tier3_label` record of version 1, written by a newer build or of an unknown kind",
        ]
    );
}

/// Why: a known kind whose fields do not parse, or a line with no version,
/// is damage, not a newer build; the read fails instead of guessing.
#[tokio::test]
async fn a_malformed_known_line_is_an_error() {
    for line in [
        r#"{"v":1,"kind":"interaction","table":"work"}"#,
        r#"{"kind":"settings"}"#,
        r#"{"v":0,"kind":"settings"}"#,
    ] {
        let (_dir, store) = store();
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("dir");
        std::fs::write(store.path(), format!("{line}\n")).expect("write");
        let err = store.fold().expect_err(line);
        assert!(!err.is_refusal(), "{err}");
        let mail = fixture(WORK, vec![sent(WORK, "msga", 1, "ada@example.com")]);
        assert!(store.ingest(Table::Work, &mail, now()).await.is_err());
    }
}

/// Why: a failed write never reports success — a store that cannot be
/// opened is an error, and a store failure (exit 1), not a refusal.
#[tokio::test]
async fn a_store_that_cannot_be_written_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let blocker = dir.path().join("stores");
    std::fs::write(&blocker, "a file where the directory should be").expect("write");
    let store = ContactStore::at(blocker.join("contacts.jsonl"));
    let mail = fixture(WORK, vec![sent(WORK, "msga", 1, "ada@example.com")]);
    let err = store
        .ingest(Table::Work, &mail, now())
        .await
        .expect_err("no store");
    assert!(matches!(err, ContactError::Store(_)), "{err}");
    assert!(!err.is_refusal());
}
