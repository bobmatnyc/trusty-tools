//! The REPL's turn state, read from the shared turn view-model (#12453 I2).
//!
//! Why: the terminal UI must show what the web view and `ta tui` show — tool
//! calls folded to one row, the live step with its elapsed time, and the
//! messages typed mid-turn — and it must take that from
//! [`crate::turn_view::TurnView`], not from a second copy of the rules.
//! What: [`TurnPane`] owns the view, where each folded tool group sits in
//! the scrollback, the local start of a turn the daemon has not stamped, and
//! the last context-use figure. The `impl ReplApp` block holds the reducer
//! steps that touch it: submitting or queuing a line, ending a turn,
//! releasing the queue, folding a daemon input in, and the fold toggle.
//! Test: `app::turns::tests::*` (sibling `turns/tests.rs`).

use crate::turn_view::{Submission, ToolGroup, TurnInput, TurnItem, TurnOutcome, TurnView};

use super::{ChatLine, ChatRole, ReplApp};

/// Milliseconds since the Unix epoch, from the system clock.
fn system_now_ms() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
}

/// One folded tool group's place in the scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupRow {
    /// Index of the placeholder entry in `ReplApp::chat`.
    chat_idx: usize,
    /// Index of the turn in `TurnView::turns`.
    turn: usize,
    /// Index of the `TurnItem::Tools` item in that turn.
    item: usize,
    /// Whether the per-call rows are shown.
    expanded: bool,
}

/// One folded tool group as the scrollback draws it.
#[derive(Debug, Clone, Copy)]
pub struct GroupView<'a> {
    /// The group, from the turn view.
    pub group: &'a ToolGroup,
    /// Whether the per-call rows are shown.
    pub expanded: bool,
    /// Whether this is the newest group, the one Ctrl-O toggles.
    pub newest: bool,
}

/// The turn view-model plus the terminal-only state around it (#12453 I2).
///
/// Why: `ReplApp` renders turns, the queue and the live row from
/// [`TurnView`]; the scrollback position of each folded group, its
/// expanded flag and the clock are terminal concerns the shared view-model
/// does not carry.
/// What: `view` is the shared state. A folded group's placeholder entry is
/// pushed into `ReplApp::chat` when the group first appears; the scrollback
/// draws it from `view` through [`Self::group_at`]. `clock` returns Unix
/// milliseconds; tests replace it. `context_used_pct` is the last
/// context-use figure the engine reported.
/// Test: `app::turns::tests::tool_group_folds_to_one_row_and_ctrl_o_expands_it`,
/// `app::turns::tests::live_row_elapsed_runs_from_the_daemon_turn_start`.
#[derive(Debug, Clone)]
pub struct TurnPane {
    /// Every turn seen and the queued messages.
    pub view: TurnView,
    groups: Vec<GroupRow>,
    seen_turns: usize,
    local_start_ms: Option<i64>,
    /// Percent of the context window in use, when the engine reported one.
    pub context_used_pct: Option<u8>,
    /// Unix milliseconds now; [`system_now_ms`] outside tests.
    pub clock: fn() -> i64,
}

impl Default for TurnPane {
    fn default() -> Self {
        Self {
            view: TurnView::new(),
            groups: Vec::new(),
            seen_turns: 0,
            local_start_ms: None,
            context_used_pct: None,
            clock: system_now_ms,
        }
    }
}

impl TurnPane {
    /// The folded tool group drawn at scrollback entry `chat_idx`, if any.
    pub fn group_at(&self, chat_idx: usize) -> Option<GroupView<'_>> {
        let position = self.groups.iter().position(|g| g.chat_idx == chat_idx)?;
        let row = &self.groups[position];
        let TurnItem::Tools(group) = self.view.turns().get(row.turn)?.items().get(row.item)? else {
            return None;
        };
        Some(GroupView {
            group,
            expanded: row.expanded,
            newest: position + 1 == self.groups.len(),
        })
    }

    /// Milliseconds the running turn has run, or `None` when no turn runs.
    ///
    /// Why: the live row shows mm:ss since the turn began (#12453 I2, AC-b).
    /// What: measured from the daemon's `started_at_ms` when the turn carries
    /// it, else from the local time the turn opened; never negative, so a
    /// daemon clock ahead of this one reads 00:00.
    /// Test: `app::turns::tests::live_row_elapsed_runs_from_the_daemon_turn_start`,
    /// `app::turns::tests::live_row_elapsed_falls_back_to_the_local_start`.
    pub fn elapsed_ms(&self) -> Option<i64> {
        let turn = self.view.active_turn()?;
        let start = turn.started_at_ms().or(self.local_start_ms)?;
        Some(((self.clock)() - start).max(0))
    }

    /// Record the local start of a turn the view just opened.
    fn note_turn_opened(&mut self) {
        let count = self.view.turns().len();
        if count != self.seen_turns {
            self.seen_turns = count;
            self.local_start_ms = Some((self.clock)());
        }
    }

    /// Forget every scrollback position; the scrollback was cleared.
    pub(crate) fn clear_rows(&mut self) {
        self.groups.clear();
    }
}

impl ReplApp {
    /// Submit a line: send it, queue it behind the running turn, or apply a
    /// built-in command.
    ///
    /// Why: a message typed while the assistant works must wait for the turn
    /// to end, not be refused or start a second turn (#12453 I2, AC-c). A
    /// second concurrent turn is the corruption the old busy guard closed:
    /// two streams would splice into one chat entry.
    /// What: refused while a permission prompt is open. While the backend
    /// cannot take a turn (`busy` or `cancelling`) and a turn is active, a
    /// forwarded line joins the queue and a built-in (`/help`, `/clear`,
    /// `/quit`) runs at once; with no active turn the line is dropped, as
    /// before. Otherwise the line is echoed and routed: a built-in runs, and
    /// a forwarded line opens a turn, sets `busy` and is staged in
    /// `pending_submit`. Every submitted line is recorded in history.
    /// Test: `app::turns::tests::a_line_sent_mid_turn_is_queued_and_sent_after_it`,
    /// `commands::tests::submit_line_forwards_non_builtin_and_marks_busy`,
    /// `commands::tests::submit_line_builtin_clear_clears_scrollback`,
    /// `reduce::tests::apply_submit_event_is_noop_while_busy`,
    /// `reduce::tests::submit_line_is_noop_while_a_permission_prompt_is_pending`.
    pub(crate) fn submit_line(&mut self, line: String) {
        if self.pending_permission.is_some() {
            return;
        }
        let route = crate::commands::route(&line);
        if !self.accepts_submit() {
            // #12453 (I2): mid-turn, a message waits in the queue.
            if !self.turns.view.is_active() {
                return;
            }
            self.remember_input(&line);
            match route {
                crate::commands::Route::BuiltIn(built_in) => {
                    self.push_user(line);
                    self.apply_built_in(built_in);
                }
                crate::commands::Route::Forward(forwarded) => {
                    let _ = self.turns.view.submit(forwarded);
                }
            }
            return;
        }
        self.remember_input(&line);
        self.last_prompt = line.clone();
        match route {
            crate::commands::Route::BuiltIn(built_in) => {
                self.push_user(line);
                self.apply_built_in(built_in);
            }
            crate::commands::Route::Forward(forwarded) => {
                // #12453 (I2): a turn another client started is still running.
                if let Ok(Submission::SendNow(text)) = self.turns.view.submit(forwarded) {
                    self.turns.note_turn_opened();
                    self.push_user(line);
                    self.busy = true;
                    self.pending_submit = Some(text);
                }
            }
        }
    }

    fn apply_built_in(&mut self, built_in: crate::commands::BuiltIn) {
        match built_in {
            crate::commands::BuiltIn::Clear => self.clear_scrollback(),
            crate::commands::BuiltIn::Quit => self.quit = true,
            crate::commands::BuiltIn::Help => {
                self.push_status(crate::commands::render_help(&self.commands));
            }
        }
    }

    /// End the running turn with `outcome`.
    ///
    /// Why: every path that ends a turn — the daemon's done event, a failed
    /// send, the stuck-turn safety net, a confirmed cancel — must close it in
    /// the view as well as clear `busy`, or the queue never releases
    /// (#12453 I2, review notes 1 and 3).
    /// What: clears `busy` and the streaming entry and folds a
    /// `TurnFinished` into the view, which marks a still-running call
    /// failed. A turn the daemon already closed stays as it was. The queue
    /// is released by [`Self::release_queue`], which `apply` runs last.
    /// Test: `app::turns::tests::a_failed_send_fails_the_turn_and_releases_the_queue`,
    /// `app::turns::tests::a_cancelled_turn_releases_the_queue`.
    pub(crate) fn end_turn(&mut self, outcome: TurnOutcome) {
        self.busy = false;
        self.streaming_idx = None;
        self.turns.view.apply(TurnInput::TurnFinished { outcome });
    }

    /// Send the oldest queued message once the backend can take a turn.
    ///
    /// Why: queued messages go out one per turn, in the order typed, after
    /// a completed, failed or cancelled turn alike (#12453 I2, review
    /// note 1).
    /// What: no-op while a turn runs, a cancel or permission prompt is
    /// outstanding, or a line is already staged. Otherwise pops the oldest
    /// queued message, echoes it, sets `busy` and stages it in
    /// `pending_submit`.
    /// Test: `app::turns::tests::a_line_sent_mid_turn_is_queued_and_sent_after_it`,
    /// `app::turns::tests::queued_lines_drain_in_order_one_turn_at_a_time`.
    pub(crate) fn release_queue(&mut self) {
        if !self.accepts_submit() || self.pending_submit.is_some() {
            return;
        }
        let Some(text) = self.turns.view.take_next_submission() else {
            return;
        };
        self.turns.note_turn_opened();
        self.last_prompt = text.clone();
        self.push_user(text.clone());
        self.busy = true;
        self.pending_submit = Some(text);
    }

    /// Fold one daemon input into the turn view.
    ///
    /// Why: the terminal UI reads turns from the shared view-model, fed by
    /// the product's adapter (#12453 I2).
    /// What: applies `input`; a tool input whose group is new to the
    /// scrollback pushes one placeholder entry for that group, collapsed.
    /// Test: `app::turns::tests::tool_group_folds_to_one_row_and_ctrl_o_expands_it`,
    /// `app::turns::tests::a_finish_for_an_earlier_call_adds_no_second_row`.
    pub(crate) fn apply_turn_input(&mut self, input: TurnInput) {
        let tool = matches!(
            input,
            TurnInput::ToolStarted { .. } | TurnInput::ToolFinished { .. }
        );
        self.turns.view.apply(input);
        self.turns.note_turn_opened();
        if tool {
            self.place_tool_group();
        }
    }

    fn place_tool_group(&mut self) {
        let Some(turn) = self.turns.view.turns().len().checked_sub(1) else {
            return;
        };
        let items = self.turns.view.turns()[turn].items();
        let Some(item) = items.len().checked_sub(1) else {
            return;
        };
        if !matches!(items[item], TurnItem::Tools(_))
            || self
                .turns
                .groups
                .iter()
                .any(|g| g.turn == turn && g.item == item)
        {
            return;
        }
        self.turns.groups.push(GroupRow {
            chat_idx: self.chat.len(),
            turn,
            item,
            expanded: false,
        });
        self.chat.push(ChatLine {
            role: ChatRole::Status,
            text: String::new(),
            tool: None,
        });
        self.scroll_offset = 0;
    }

    /// Expand or collapse the newest folded tool group or tool card.
    ///
    /// Why: one key (Ctrl-O) opens the newest run of calls, the one the user
    /// just watched fold (#12453 I2, AC-a).
    /// What: walks the scrollback newest-first and flips the first folded
    /// group or tool card it meets. Returns `false` when there is none.
    /// Test: `app::turns::tests::tool_group_folds_to_one_row_and_ctrl_o_expands_it`,
    /// `reduce::tests::ctrl_o_toggles_the_newest_tool_card_round_trip`.
    pub fn toggle_newest_fold(&mut self) -> bool {
        for idx in (0..self.chat.len()).rev() {
            if let Some(row) = self.turns.groups.iter_mut().find(|g| g.chat_idx == idx) {
                row.expanded = !row.expanded;
                return true;
            }
            if let Some(card) = self.chat[idx].tool.as_mut() {
                card.collapsed = !card.collapsed;
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests;
