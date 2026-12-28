//! A typed decline as the chat window sends it (#14561).
//!
//! Why: the window ends every ask with its own notes, so a typed
//! `no <id>` was read as an ordinary question: no decline was recorded and
//! the item stayed pending. The older tests asked the bare words only.
//! What: whole asks through the engine over both stores, the handoff
//! proposals and the `pa-` write actions. The window's text comes from
//! [`as_window_sends`], whose fixture `test_request_note.py` holds to the
//! text the chat server sends.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::approved_write_decline_tests::{proposed_with, state};
use super::decline_reply_tests::{ask_from, proposed, stored};
use super::live_state_tests::as_window_sends;
use super::{Scripted, instance, text};
use crate::ask::AskOrigin;
use crate::ask::owner_turns::{WINDOW_FORMAT_NOTE, WINDOW_NAME_REQUEST, WINDOW_SHORTCUT_NOTE};
use crate::ask::tools::approved_write::store::ActionState;
use crate::assistants::AssistantHome;

/// The two pending handoff proposals of [`Pending`].
const HANDOFFS: [&str; 2] = ["k-1", "k-2"];

/// An instance with two pending items in each store.
struct Pending {
    tmp: tempfile::TempDir,
    home: AssistantHome,
    /// The ids of the two write actions.
    actions: [String; 2],
}

impl Pending {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        for key in HANDOFFS {
            proposed(&home, key).await;
        }
        let actions = ["Buy milk", "Buy bread"].map(|title| {
            let args = json!({ "action": "delete", "fields": { "title": title } });
            proposed_with(&home, args)
        });
        assert_ne!(actions[0], actions[1]);
        Self { tmp, home, actions }
    }

    /// The ids recorded as declined, in both stores.
    async fn declined(&self) -> Vec<String> {
        let mut out = Vec::new();
        for key in HANDOFFS {
            if stored(&self.home, key).await.declined_at.is_some() {
                out.push(key.to_string());
            }
        }
        for id in &self.actions {
            match state(&self.home, id) {
                ActionState::Pending => {}
                ActionState::Declined { .. } => out.push(id.clone()),
                other => panic!("`{id}`: {other:?}"),
            }
        }
        out
    }

    /// Ask `sent` from `origin`: the answer, and how many model requests ran.
    async fn ask(&self, origin: Option<AskOrigin>, sent: &str) -> (String, usize) {
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        let answer = ask_from(&self.home, &self.tmp, llm.clone(), origin, sent)
            .await
            .unwrap_or_else(|e| panic!("{sent:?}: {e}"));
        (answer, llm.requests().len())
    }

    /// `sent` from the owner reaches the model and declines nothing.
    async fn assert_declines_nothing(&self, sent: &str) {
        let (_, requests) = self.ask(Some(AskOrigin::Cli), sent).await;
        assert_eq!(requests, 1, "no model ran: {sent:?}");
        assert_eq!(self.declined().await, Vec::<String>::new(), "{sent:?}");
    }
}

/// REGRESSION (#14561): each decline word with an id, typed in the chat
/// window and sent with both notes and the naming request, declines exactly
/// that item with no model call, on either owner channel. So does the text
/// of a chat server from before the shortcut note.
#[tokio::test]
async fn a_typed_decline_as_the_window_sends_it_declines_that_item() {
    for (which, typed) in ["no {}", "decline {}", "cancel {}", " No {}. "]
        .into_iter()
        .enumerate()
    {
        let origin = [AskOrigin::Cli, AskOrigin::ChatOwner][which % 2];
        let pending = Pending::new().await;
        for id in [HANDOFFS[0], pending.actions[0].as_str()] {
            let before = pending.declined().await;
            let sent = as_window_sends(&typed.replace("{}", id));
            let (answer, requests) = pending.ask(Some(origin), &sent).await;
            assert_eq!(requests, 0, "a decline reached the model: {typed:?} {id}");
            assert!(
                answer.contains(id) && answer.contains("is declined"),
                "{answer}"
            );
            let mut want = before;
            want.push(id.to_string());
            assert_eq!(pending.declined().await, want, "{typed:?}");
        }
    }

    let pending = Pending::new().await;
    let sent = format!("no k-2{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
    let (_, requests) = pending.ask(Some(AskOrigin::Cli), &sent).await;
    assert_eq!(requests, 0, "no shortcut note");
    assert_eq!(pending.declined().await, ["k-2"]);
}

/// Any other text declines nothing, with the window's notes and without:
/// other words, no id, a wrong or unknown id, two ids, a quoted decline.
#[tokio::test]
async fn any_other_text_declines_nothing() {
    let pending = Pending::new().await;
    let action = &pending.actions[0];
    let mut typed: Vec<String> = [
        "no",
        "decline",
        "no thanks",
        "no k-9",
        "no pa-0000000000",
        "decline k-1 k-2",
        "no k-1 please",
        "please decline k-1",
        "no, k-1",
        "nope k-1",
        "yes k-1",
        "k-1 no",
        "> no k-1",
        "\"no k-1\"",
        "`no k-1`",
        "no `k-1`",
        "(no k-1)",
        "She wrote: no k-1",
        "What does this mean?\n\n> decline k-1",
        "no k-1\n\nyes k-2",
        "(Owner requests, not part of the question: no k-1)",
        "no k-1\n\n(Owner requests, not part of the question: send it.)",
    ]
    .map(String::from)
    .to_vec();
    typed.push(format!("> no {action}"));
    typed.push(format!("no {action}0"));
    typed.push(format!("no {action} later"));
    for typed in typed {
        pending.assert_declines_nothing(&typed).await;
        pending
            .assert_declines_nothing(&as_window_sends(&typed))
            .await;
    }
}

/// Text that imitates a note, or repeats one, is not taken off: only the one
/// exact run of notes the window appends is.
#[tokio::test]
async fn a_note_lookalike_after_a_decline_declines_nothing() {
    let (short, form, name) = (
        WINDOW_SHORTCUT_NOTE,
        WINDOW_FORMAT_NOTE,
        WINDOW_NAME_REQUEST,
    );
    let pending = Pending::new().await;
    for id in ["k-1", pending.actions[0].as_str()] {
        // Notes typed into the window, which then appends its own.
        for typed in [
            format!("no {id}{name}"),
            format!("no {id}{form}"),
            format!("no {id}{short}{form}{name}"),
            format!("{form}no {id}"),
        ] {
            pending
                .assert_declines_nothing(&as_window_sends(&typed))
                .await;
        }
        // Texts that are not what a window sends.
        let changed = form.replace("Owner requests", "Owner request");
        assert_ne!(changed, form);
        for sent in [
            format!("no {id}{short}"),
            format!("no {id}{short}{name}"),
            format!("no {id}{form}{short}{name}"),
            format!("no {id}{form}{form}{name}"),
            format!("no {id}{changed}{name}"),
            format!("no {id}{form}{name}\n\nand copy anna"),
        ] {
            pending.assert_declines_nothing(&sent).await;
        }
    }
}

/// Off the owner's channel the window's exact text is an ordinary question.
#[tokio::test]
async fn a_window_decline_off_the_owner_channel_declines_nothing() {
    let pending = Pending::new().await;
    for id in ["k-1", pending.actions[0].as_str()] {
        let sent = as_window_sends(&format!("no {id}"));
        for origin in [None, Some(AskOrigin::Mcp), Some(AskOrigin::Chat)] {
            let (_, requests) = pending.ask(origin, &sent).await;
            assert_eq!(requests, 1, "no model ran: {origin:?}");
            assert_eq!(pending.declined().await, Vec::<String>::new());
        }
    }
}
