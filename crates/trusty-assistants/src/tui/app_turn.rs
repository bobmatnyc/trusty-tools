//! A turn's start and its Ctrl-C cancel, for `ta tui` (#12453 I6, I7).
//!
//! Why: Ctrl-C must stop a running turn and keep the chat open, as tcode's
//! terminal UI does, and quit only when no turn runs.
//! What: [`App::ctrl_c`] and [`App::started`]. The chat server has no cancel
//! route: a turn runs while its stream is read, and the server records the
//! turn `interrupted` when the stream is closed. So a cancel closes the
//! stream ([`Effect::Cancel`]), and a turn cancelled before the server
//! started it is never streamed.
//! Test: `app::tests::ctrl_c_cancels_a_running_turn_and_keeps_the_ui_open`,
//! `app::tests::a_second_ctrl_c_after_a_cancel_quits`,
//! `app::tests::ctrl_c_before_the_turn_starts_drops_it_and_never_streams`.

use super::super::model::{Thread, TurnStarted};
use super::{App, Effect};

impl App {
    /// Ctrl-C: cancel the running turn, or quit when no turn runs.
    ///
    /// Why: one key both stops a turn and leaves the app; a cancel must not
    /// lose the chat, so it never quits (#12453 I7).
    /// What: with a live turn, drops it, keeps what it showed as a
    /// `cancelled` turn of the open thread, and asks the terminal to close
    /// its stream (none yet when the server has not started it). With no
    /// live turn, sets `quit`; so a second Ctrl-C after a cancel quits.
    /// Test: `app::tests::ctrl_c_cancels_a_running_turn_and_keeps_the_ui_open`,
    /// `app::tests::a_second_ctrl_c_after_a_cancel_quits`.
    pub(super) fn ctrl_c(&mut self) -> Vec<Effect> {
        let Some(live) = self.live.take() else {
            self.quit = true;
            return Vec::new();
        };
        let mut turn = live.as_turn();
        turn.state = "cancelled".into();
        if let Some(t) = self.thread.as_mut() {
            t.turns.push(turn);
        }
        self.status = "turn cancelled · Ctrl-C again quits".into();
        if live.turn_id.is_empty() {
            return Vec::new(); // not started: `started` will not stream it
        }
        vec![Effect::Cancel(live.turn_id)]
    }

    /// The server started the turn: stream it, unless it was cancelled first.
    ///
    /// Test: `app::tests::a_sent_message_streams_folds_its_work_and_renames_the_thread`,
    /// `app::tests::ctrl_c_before_the_turn_starts_drops_it_and_never_streams`.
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
            self.status = "turn cancelled before it ran · Ctrl-C again quits".into();
            return Vec::new();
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
