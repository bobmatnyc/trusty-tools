//! An owner chat turn and the write-approval gate (#12975 PR 2b, slice A).
//!
//! Why: the console's verified owner will ask as `chat` plus `owner_channel`,
//! which the daemon runs as the internal `chat_owner` origin. Its yes must
//! not grant where the gate cannot tell the owner's turns apart, and every
//! grant must name how it was made.
//! What: gate tests over the real `propose` and `permission`. A `chat_owner`
//! value is read through the enum's own serde name, the one way the turn log
//! carries it; no wire request can produce it.
//! Test: this module IS the test surface.

use std::path::Path;

use serde_json::{Value, json};

use crate::ask::approval::{ApprovalCtx, AskTurn, Refused, permission, propose};
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::threads::thread_id;
use crate::ask::{AskOrigin, Origin, ThreadRef};
use crate::assistants::AssistantInstanceId;
use crate::assistants::home::STORES_DIR;
use crate::handoff::architect::ask_thread_id;

const MAIL: &str = "send_mail";
const DRAFT_ASK: &str = "Email bob about lunch";
/// The key of the owner thread file the tests write.
const KEY: &str = "k1";

fn mail() -> Value {
    json!({"to": "bob@example.com", "subject": "Lunch", "body": "Noon?"})
}

/// The `chat_owner` origin, read by its serde name as the turn log reads it.
fn chat_owner() -> AskOrigin {
    serde_json::from_str("\"chat_owner\"").expect("chat_owner")
}

/// The approval context of instance `ada` at `home` for `turn`.
fn ctx(home: &Path, turn: AskTurn) -> ApprovalCtx {
    ApprovalCtx {
        home: home.to_path_buf(),
        instance: "ada".into(),
        turn,
        account: "ada@example.com".into(),
    }
}

/// Write the owner thread file [`KEY`] of `home` holding one turn per text;
/// its id.
fn write_owner_thread(home: &Path, texts: &[&str]) -> String {
    let id = thread_id(Origin::Owner, KEY);
    let turns: Vec<Value> = texts
        .iter()
        .enumerate()
        .map(|(n, text)| {
            json!({"turn_id": format!("turn_{}", n + 1), "text": text,
                   "at": "2026-01-01T00:00:00Z", "reply": "ok", "state": "done"})
        })
        .collect();
    let file = json!({"id": id, "assistant": "ada", "origin": Origin::Owner.as_str(),
                      "key": KEY, "created": "2026-01-01T00:00:00Z", "turns": turns});
    let dir = home.join(STORES_DIR).join("threads");
    std::fs::create_dir_all(&dir).expect("threads dir");
    std::fs::write(dir.join(format!("{id}.json")), file.to_string()).expect("thread file");
    id
}

// #12975: 2b criterion 13, thread files carry no per-turn origin yet.
/// A `chat_owner` turn is on the owner channel, but in a `thr_` thread file
/// the gate cannot tell its turns from anyone else's, so its yes is refused
/// at the thread read and consumes nothing: the owner's typed `cli` yes in
/// the same thread still grants once.
#[test]
fn a_chat_owner_yes_in_a_thread_file_is_refused() {
    let ada = AssistantInstanceId::new("ada").expect("id");
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("ada");
    let thread = ThreadRef {
        origin: Origin::Owner,
        key: KEY.into(),
    };
    let file_id = write_owner_thread(&home, &[DRAFT_ASK]);
    let cli = Some(AskOrigin::Cli);
    let drafting = ctx(&home, crate::ask::turn_for(&ada, Some(&thread), None, DRAFT_ASK, cli));
    assert_eq!(drafting.turn.thread_id(), file_id);
    let pending = propose(&drafting, MAIL, &mail()).expect("propose");
    write_owner_thread(&home, &[DRAFT_ASK, "yes"]);

    let turn = crate::ask::turn_for(&ada, Some(&thread), None, "yes", Some(chat_owner()));
    assert!(
        turn.from_engine() && turn.owner_channel(),
        "a chat_owner turn is on the owner channel: {turn:?}"
    );
    let refused = permission(&ctx(&home, turn), MAIL, &pending.id, &mail());
    assert!(matches!(refused, Err(Refused::ThreadStore { .. })), "{refused:?}");

    let typed = ctx(&home, crate::ask::turn_for(&ada, Some(&thread), None, "yes", cli));
    assert!(permission(&typed, MAIL, &pending.id, &mail()).is_ok());
}

// #12975: 2b criterion 17, the grant audit line says how it was granted.
/// A `cli` grant's audit line carries `via` `typed`. The `touch_id` half
/// needs the presence test seam and is added with it. A thread-local
/// subscriber plus a second dispatcher keeps the callsite interest per
/// thread (see `crate::test_env::CaptureWriter`, #12830).
#[test]
fn the_granted_line_names_how_it_was_granted() {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();

    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("ada");
    let thread = ask_thread_id(&AssistantInstanceId::new("ada").expect("id"));
    let cli = Some(AskOrigin::Cli);
    let drafting = ctx(&home, engine_turn(&thread, Some(DRAFT_ASK)).with_origin(cli));
    let pending = propose(&drafting, MAIL, &mail()).expect("propose");
    log_owner_turn(&home, None, DRAFT_ASK, &pending.display);
    let yes = ctx(&home, engine_turn(&thread, Some("yes")).with_origin(cli));
    permission(&yes, MAIL, &pending.id, &mail()).expect("granted");

    let out = capture.contents();
    let grants: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("owner action audit") && l.contains("event=\"grant\""))
        .collect();
    assert_eq!(grants.len(), 1, "{out}");
    assert!(
        grants[0].contains("via=\"typed\"") || grants[0].contains("via=typed"),
        "{}",
        grants[0]
    );
}
