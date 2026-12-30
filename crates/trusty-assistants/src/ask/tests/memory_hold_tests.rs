//! An ask's memory changes go to the palace that was checked (#13892).
//!
//! Why: the daemon resolves a palace name at each call, so a name can reach
//! another palace between the check and the write.
//! What: real asks through [`Rig`] against a daemon that keeps the alias rule
//! ([`aliasing_daemon`]) and records the palace each call reached.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::{Value, json};
use trusty_common::palace_alias::{PalaceAliasStore, default_palace_registry_dir};

use super::memory_change_tests::Rig;
use super::memory_write_tests::{home, remember_words};
use crate::ask::AskOrigin;
use crate::ask::memory_change::NOT_STORED;
use crate::ask::memory_forget::FORGOTTEN;
use crate::assistants::memory_policy::alias_tests::in_isolated_child;
use crate::tools::assistant_memory::m47_tests::{Reached, aliasing_daemon, mock_id, reached_by};

const LOCKER: &str = "The locker is 42";

/// A rig on [`aliasing_daemon`] with `stored` palaces, whose other names reach
/// `b-notes`; `config` is the home's `config.toml`.
async fn rig(stored: &[&str], created: Value, config: &str) -> (Rig, Reached) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp, "home-a");
    std::fs::write(home.config_path(), config).expect("write config");
    let (daemon, calls) = aliasing_daemon(stored, "b-notes", created).await;
    let rig = Rig {
        tmp,
        home,
        drawers: Arc::default(),
        daemon,
    };
    (rig, calls)
}

/// [`rig`] whose palace name `a-notes` reaches `a-real` when it is checked,
/// and `b-notes` at the daemon.
async fn moved() -> (Rig, Reached) {
    let registry = default_palace_registry_dir().expect("registry dir");
    PalaceAliasStore::register_alias(&registry, "a-notes", "a-real").expect("alias");
    let config = "[memory]\npalace = \"a-notes\"\n";
    let created = json!({ "status": "created" });
    rig(&["a-real", "b-notes"], created, config).await
}

/// Why: #13892 — a save and a list of a turn went to the palace the name
/// reached at the daemon.
/// Test: itself.
#[tokio::test]
async fn a_save_and_a_list_reach_the_checked_palace() {
    if !in_isolated_child(
        "ask::tests::memory_hold_tests::a_save_and_a_list_reach_the_checked_palace",
        &["a-real"],
    ) {
        return;
    }
    let (rig, calls) = moved().await;
    let asked = [
        ("memory_remember", json!({ "text": LOCKER })),
        ("memory_list", json!({})),
    ];
    let words = remember_words(&asked);
    rig.ask(AskOrigin::Cli, None, &words, &asked).await;
    assert_eq!(reached_by(&calls, "memory_remember"), ["a-real"]);
    let lists = reached_by(&calls, "memory_list");
    assert!(
        !lists.is_empty() && lists.iter().all(|p| p == "a-real"),
        "{lists:?}"
    );
}

/// Why: #13892 — the change that waits for the owner's yes read the checked
/// palace and then saved into, and deleted from, the one the name reached.
/// Test: itself.
#[tokio::test]
async fn an_approved_change_reaches_the_checked_palace() {
    if !in_isolated_child(
        "ask::tests::memory_hold_tests::an_approved_change_reaches_the_checked_palace",
        &["a-real"],
    ) {
        return;
    }
    let (rig, calls) = moved().await;
    let asked = [
        ("memory_remember", json!({ "text": LOCKER })),
        ("memory_forget", json!({ "drawer_id": mock_id(1) })),
    ];
    let question = "What did the last mail say?";
    let (answer, _) = rig.ask(AskOrigin::Cli, None, question, &asked).await;
    assert!(answer.contains("Pending action "), "{answer}");
    let done = rig.yes().await;
    assert!(done.contains(FORGOTTEN), "{done}");
    for method in ["memory_remember", "memory_forget"] {
        assert_eq!(reached_by(&calls, method), ["a-real"], "{method}");
    }
}

/// Why: #13892 — an assistant without a palace whose name is an alias at the
/// daemon: neither a save nor an approved one is sent, and the reply to the
/// yes says that nothing was saved.
/// Test: itself.
#[tokio::test]
async fn a_first_save_into_an_alias_is_refused_plainly() {
    let alias = json!({ "status": "exists", "alias_of": "b-notes" });
    let (rig, calls) = rig(&["b-notes"], alias, "").await;
    let asked = [("memory_remember", json!({ "text": LOCKER }))];
    let words = remember_words(&asked);
    rig.ask(AskOrigin::Cli, None, &words, &asked).await;

    let question = "What did the last mail say?";
    let (answer, _) = rig.ask(AskOrigin::Cli, None, question, &asked).await;
    assert!(answer.contains("Pending action "), "{answer}");
    let done = rig.yes().await;
    assert!(done.starts_with(NOT_STORED), "{done}");
    let saves = reached_by(&calls, "memory_remember");
    assert!(saves.is_empty(), "sent to {saves:?}");
}
