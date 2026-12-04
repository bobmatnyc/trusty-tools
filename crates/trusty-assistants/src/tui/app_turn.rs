//! A turn's start and its Ctrl-C cancel, for `ta tui` (#12453 I6, I7).
//!
//! Why: Ctrl-C must stop a running turn and keep the chat open, as tcode's
//! terminal UI does, and quit only when no turn runs.
//! What: [`App::ctrl_c`], [`App::started`] and [`App::cancelled`]. A cancel
//! ([`Effect::Cancel`]) closes the turn's stream and calls the chat server's
//! cancel route, which closes a live ask's console connection or saves a
//! turn never streamed as `interrupted`. The daemon stops at its next turn
//! boundary, so the model step running at Ctrl-C still finishes; the note
//! ([`CANCEL_NOTE`]) says so. When the server answers, the thread is read
//! again, so the screen shows what the server saved. A failed cancel puts the
//! turn back to `open`; a failed or `cancelling` cancel keeps its status over
//! the re-read, and the next Ctrl-C says the ask still runs before one quits.
//! Test: `app::tests::ctrl_c_cancels_a_running_turn_and_keeps_the_ui_open`,
//! `app::tests::a_failed_cancel_keeps_the_turn_open_and_its_status_after_the_reread`,
//! `app::tests::a_cancel_still_stopping_says_so_after_the_reread`,
//! `app::tests::a_second_ctrl_c_after_a_cancel_quits`,
//! `app::tests::after_a_cancel_the_thread_is_read_again`,
//! `app::tests::ctrl_c_before_the_turn_starts_cancels_it_on_the_server_and_never_streams`.

use super::super::model::{Thread, TurnStarted};
use super::super::view::CANCEL_NOTE;
use super::{App, Effect};

impl App {
    /// Ctrl-C: cancel the running turn, or quit when no turn runs.
    ///
    /// Why: one key both stops a turn and leaves the app; a cancel must not
    /// lose the chat, so it never quits (#12453 I7).
    /// What: with a live turn, drops it, keeps what it showed as a
    /// `cancelled` turn of the open thread, and asks the terminal to cancel
    /// it (not yet when the server has not started it: `started` does). With
    /// no live turn, sets `quit`; so a second Ctrl-C after a cancel quits,
    /// except that a cancel the server did not confirm is warned of first.
    /// Test: `app::tests::ctrl_c_cancels_a_running_turn_and_keeps_the_ui_open`,
    /// `app::tests::a_second_ctrl_c_after_a_cancel_quits`,
    /// `app::tests::a_failed_cancel_keeps_the_turn_open_and_its_status_after_the_reread`.
    pub(super) fn ctrl_c(&mut self) -> Vec<Effect> {
        let Some(live) = self.live.take() else {
            // #12453: never quit silently while a cancelled ask may still run.
            if self.unstopped.take().is_some() {
                self.status =
                    "the cancelled ask still runs on the server · Ctrl-C again quits".into();
            } else {
                self.quit = true;
            }
            return Vec::new();
        };
        let mut turn = live.as_turn();
        turn.state = "cancelled".into();
        if let Some(t) = self.thread.as_mut() {
            t.turns.push(turn);
        }
        self.status = format!("{CANCEL_NOTE} · Ctrl-C again quits");
        if live.turn_id.is_empty() {
            return Vec::new(); // not started: `started` cancels it
        }
        let Some(t) = self.thread.as_ref() else {
            return Vec::new(); // `started` always opens the turn's thread
        };
        vec![Effect::Cancel {
            assistant: t.assistant.clone(),
            turn_id: live.turn_id,
        }]
    }

    /// The server answered a cancel: read the thread again (#12453 I7).
    ///
    /// Why: the local `cancelled` turn is a guess; the server may have saved
    /// the full reply first, or `interrupted`.
    /// What: on failure the ask still runs, so the local turn goes back to
    /// `open` and the failure is kept in `unstopped` over the re-read.
    /// Test: `app::tests::after_a_cancel_the_thread_is_read_again`,
    /// `app::tests::a_failed_cancel_keeps_the_turn_open_and_its_status_after_the_reread`.
    pub(super) fn cancelled(&mut self, failed: Option<String>) -> Vec<Effect> {
        if let Some(why) = failed {
            // #12453: a failed cancel stopped nothing: the turn is not cancelled.
            let last = self.thread.as_mut().and_then(|t| t.turns.last_mut());
            if let Some(turn) = last.filter(|t| t.state == "cancelled") {
                turn.state = "open".into();
            }
            self.unstopped = Some(format!("cancel failed: {why} · the ask still runs"));
        }
        self.reread()
    }

    /// The server answered `cancelling`: the turn was still open when it
    /// stopped waiting; say so over the re-read (#12453).
    ///
    /// Test: `app::tests::a_cancel_still_stopping_says_so_after_the_reread`.
    pub(super) fn cancelling(&mut self) -> Vec<Effect> {
        self.unstopped = Some("still stopping — the ask ends after its current model step".into());
        self.reread()
    }

    /// Show any unconfirmed cancel, and read the open thread again.
    fn reread(&mut self) -> Vec<Effect> {
        if let Some(note) = &self.unstopped {
            self.status = note.clone();
        }
        self.thread
            .as_ref()
            .map(|t| Effect::Open {
                assistant: t.assistant.clone(),
                id: t.id.clone(),
            })
            .into_iter()
            .collect()
    }

    /// The server started the turn: stream it, or cancel it on the server when
    /// Ctrl-C came first, so its thread keeps no `open` turn.
    ///
    /// Test: `app::tests::a_sent_message_streams_folds_its_work_and_renames_the_thread`,
    /// `app::tests::ctrl_c_before_the_turn_starts_cancels_it_on_the_server_and_never_streams`.
    pub(super) fn started(&mut self, started: TurnStarted, text: String) -> Vec<Effect> {
        let s = &started.thread;
        let same = self.thread.as_ref().is_some_and(|t| t.id == s.id);
        if !same {
            self.thread = Some(Thread {
                id: s.id.clone(),
                assistant: s.assistant.clone(),
                ..Thread::default()
            });
            self.open_folds.clear();
        }
        self.rename(&s.id, &s.name, &s.project, &s.project_source);
        // #12453 I7: `send` always leaves a live turn, so none means Ctrl-C.
        let Some(live) = self.live.as_mut() else {
            self.status = format!("{CANCEL_NOTE} · Ctrl-C again quits");
            return vec![Effect::Cancel {
                assistant: s.assistant.clone(),
                turn_id: started.turn_id,
            }];
        };
        live.turn_id = started.turn_id.clone();
        live.text = text;
        self.status = "waiting for the reply…".into();
        vec![Effect::Stream {
            assistant: s.assistant.clone(),
            turn_id: started.turn_id,
        }]
    }
}
