//! How one ask turn's answer is settled, and where its files go (#12832).
//!
//! Why: split out of `ask/mod.rs` to keep it under the SLOC cap when the
//! #12832 md-write stack merged with main; the moved items are unchanged.
//! What: the thread ask ([`AskEngine::ask_thread`]), the files session
//! ([`AskEngine::with_files_session`], [`AskEngine::file_session`]), the
//! pending-action block ([`AskEngine::with_pending_action`]), the timeout log
//! line ([`timeout_log_line`]) and round count, and [`settle_turn_saves`], the one
//! save settlement of an answer: a turn that called `save_markdown` gets
//! [`save_markdown::settle_files`] and then [`artifact_claims::checked_with`]
//! under [`save_markdown::NO_FILE_SAVED`], so a failed save shows one notice
//! that never denies the tool; any other turn gets [`artifact_claims::checked`]
//! alone, as on main. #12832 crit 10: a thread turn then gets
//! [`writing_flow::settled`] over its own saves in [`AskEngine::file_session`].
//! #13419: the post-model checks ([`AskEngine::checked_answer`]) and the plain
//! ask's settle chain ([`AskEngine::settle_plain`]) live here too.
//! Test: `super::tests::save_markdown_tests::a_failed_save_shows_one_notice_that_never_denies_the_tool`,
//! `super::tests::thread_tests::a_provider_error_ends_the_turn_failed_never_done`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trusty_code::agent_loop::Transcript;

use super::ask_timing::{self, AskClock};
use super::attachments_input::{Attached, AttachmentNote};
use super::live_state::ToolCallRecord;
use super::prompt::profile_time_line;
use super::{
    AskEngine, AskError, AskLimits, AskOutcome, FilesSession, SAVE_MARKDOWN_TOOL_NAME, ThreadRef,
    ThreadStore, TurnLog, TurnRecord, approval, artifact_claims, attachments_notes, cited_sources,
    coverage_totals, live_state, memory_forget, owner_turns, relayed_status, replay_window,
    reply_drafts, save_markdown, source_labels, source_lookup, step_timing, store_claims, threads,
    writing, writing_flow,
};
use crate::assistants::AssistantHome;

/// [`settle_turn_saves`] with no owner request, for the tests that settle a
/// bare answer.
#[cfg(test)] // #13178: the asks call `settle_turn_saves` with the request.
pub(crate) fn settle_saves(answer: &str, home: &AssistantHome, calls: &[ToolCallRecord]) -> String {
    // #13526: as in a turn that offered a Slack tool.
    settle_turn_saves(answer, "", home, calls, true)
}

/// `answer` with this turn's saves settled (#12832 D1).
///
/// What: a turn with a `save_markdown` call gets
/// [`save_markdown::settle_files`], then [`artifact_claims::checked_with`]
/// under [`save_markdown::NO_FILE_SAVED`]; a turn without one gets
/// [`artifact_claims::checked`], as on main. #13178: then
/// [`store_claims::qualified`] over the answer and the owner's `question`,
/// so no save claim or save request stands without a write; #13526:
/// `slack_offered` is [`live_state::Turn::slack_offered`].
/// Test: `super::tests::save_markdown_tests::a_failed_save_shows_one_notice_that_never_denies_the_tool`,
/// `super::tests::store_claims_tests::a_save_claim_with_no_write_call_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_thread_turn_reads_the_request_too`.
pub(crate) fn settle_turn_saves(
    answer: &str,
    question: &str,
    home: &AssistantHome,
    calls: &[ToolCallRecord],
    slack_offered: bool,
) -> String {
    // #13309: a thread turn's prompt carries no state block.
    // #14330: nor files.
    settled_saves(answer, question, "", home, calls, slack_offered, None).0
}

/// [`settle_turn_saves`], and whether the claim guard found an unbacked
/// Slack claim and gave the answer a no-Slack line ([`store_claims::qualified`], #13309).
/// #13309: `state` is the saved-state block the turn's prompt carried ("" for
/// none); a count it states needs no tool ([`store_claims::qualified_with_state`]).
/// #14330: `file` is [`live_state::Turn::file`]; only the two read claims
/// take it as a source.
/// Test: `super::tests::turn_left_out_tests::a_failed_call_or_a_slack_qualified_answer_is_not_logged`,
/// `super::tests::turn_left_out_tests::a_replaced_slack_claim_is_not_logged_and_says_why`,
/// `super::tests::unbacked_claim_cases_tests::a_count_the_state_block_states_passes_with_no_call`.
pub(crate) fn settled_saves(
    answer: &str,
    question: &str,
    state: &str,
    home: &AssistantHome,
    calls: &[ToolCallRecord],
    slack_offered: bool,
    file: Option<&live_state::FileRead>,
) -> (String, bool) {
    let answer = if calls.iter().any(|c| c.name == SAVE_MARKDOWN_TOOL_NAME) {
        let answer = save_markdown::settle_files(answer, calls);
        artifact_claims::checked_with(&answer, home, calls, save_markdown::NO_FILE_SAVED)
            .into_owned()
    } else {
        artifact_claims::checked(answer, home, calls).into_owned()
    };
    // #13178: last, so a claim the checks above kept still needs a write.
    let (answer, slack) =
        store_claims::qualified_with_state(&answer, question, state, calls, slack_offered, file);
    (answer.into_owned(), slack)
}

/// A settled plain answer with its saved files and its reply drafts over the
/// turn's own calls (#13525); moved here for the `ask/mod.rs` SLOC cap.
/// Test: `super::daemon::tests::a_reply_with_a_draft_carries_its_flagged_drafts_on_the_wire`.
pub(super) fn answered(answer: String, calls: &[ToolCallRecord]) -> AskOutcome {
    let drafts = step_timing::sync("reply_drafts", || reply_drafts::for_answer(&answer, calls));
    (answer, save_markdown::saved_names(calls), drafts)
}

/// Whether a plain-ask turn stays out of the turn log (#13309).
///
/// Why: replay and recall must never feed a later ask an answer built on a
/// failed model call or on a Slack result no Slack call backs.
/// What: true when the claim guard gave the answer a no-Slack line, or
/// replaced an unbacked match or count (`slack`, #13309), or a call in `turn` failed that is not the engine's own read
/// ([`engine_read_at`]) and that no later call of the same tool name
/// succeeded. Read from the call records and the guard's decision, never
/// the text.
/// Test: `super::tests::turn_left_out_tests::a_failed_call_or_a_slack_qualified_answer_is_not_logged`,
/// `super::tests::turn_left_out_tests::a_successful_call_and_an_unqualified_answer_is_logged`,
/// `super::tests::turn_left_out_tests::a_failure_recovered_by_the_same_tool_is_logged`,
/// `super::tests::turn_left_out_tests::a_failed_engine_read_alone_is_logged_but_a_failed_model_call_is_not`.
pub(crate) fn left_out(turn: &live_state::Turn, slack: bool) -> bool {
    let calls = &turn.calls;
    // #13309: the engine's own read is not a model call, and a later
    // success of the same tool recovers a failure.
    let stays_failed = |(i, call): (usize, &ToolCallRecord)| {
        !call.ok
            && !engine_read_at(turn, i)
            && !calls[i + 1..].iter().any(|c| c.ok && c.name == call.name)
    };
    slack || calls.iter().enumerate().any(stays_failed)
}

/// Whether `turn.calls[i]` is the engine's own connector read: the first
/// record of the tool [`live_state::Turn::engine_read`] names, since that
/// read runs before the model's first call (#13309).
/// Test: `super::tests::turn_left_out_tests::a_failed_engine_read_alone_is_logged_but_a_failed_model_call_is_not`.
fn engine_read_at(turn: &live_state::Turn, i: usize) -> bool {
    turn.engine_read
        .as_deref()
        .is_some_and(|tool| turn.calls.iter().position(|c| c.name == tool) == Some(i))
}

impl AskEngine {
    /// The composed names of the MCP tools this engine's set loaded.
    ///
    /// Why: #12453 M24 — the prompt names an MCP tool, such as
    /// `memory_recall`, only when the turn holds it.
    /// What: [`AskEngine::mcp_tools`]'s set (loaded once, then shared), as
    /// its diagnostics list the loaded tools. #14751: `local_only` is the
    /// ask's own resolved value ([`AskEngine::mcp_tools_for`]).
    /// Test: `super::tests::event_turn_tools_tests::a_home_without_trusty_memory_shows_no_palace_passage`.
    pub(super) async fn loaded_mcp(
        &self,
        project_root: &Path,
        local_only: bool,
    ) -> Result<Vec<String>, AskError> {
        Ok(self
            .mcp_tools_for(project_root, local_only)
            .await?
            .diagnostics()
            .tools
            .clone())
    }

    /// Save this engine's files into UI thread `session`'s store; `None` (the
    /// default) saves into the thread's or the plain ask's own store.
    ///
    /// Why: #12832 Dc4 — files a chat turn saves belong to the chat UI's
    /// thread, which neither a [`ThreadRef`] (another id) nor the plain ask
    /// (`ta-ask:<id>`) names. Only a validated [`FilesSession`] is accepted.
    /// Test: `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    #[must_use]
    pub fn with_files_session(mut self, session: Option<FilesSession>) -> Self {
        self.files_session = session;
        self
    }

    /// Answer `question` in `thread`, settling its turn `done` or `failed`.
    ///
    /// Why: #12453 M23 — an Architect decision lands in its own thread, and a
    /// repeated key never makes a second thread or a second answer (ruling B).
    /// What: [`ThreadStore::begin`] returns a stored reply for a done key,
    /// refuses other text for the key, refuses an open turn (or, under the
    /// daemon lock, records it orphaned and re-runs it once), or opens the
    /// turn. The thread's earlier done turns
    /// are replayed under the system prompt plus
    /// [`threads::instruction_block`]; no recall, no ask-turns.jsonl. An
    /// answer settles the turn `done`; any error settles it `failed` and is
    /// returned, so a failed turn never reads as answered.
    /// Test: `tests::thread_tests::a_provider_error_ends_the_turn_failed_never_done`,
    /// `tests::thread_tests::an_architect_turn_carries_the_instruction_block`,
    /// `tests::thread_tests::a_failed_turn_is_rerun_on_the_same_file`,
    /// `tests::thread_tests::a_lost_failed_write_is_recovered_as_an_orphan`.
    #[allow(clippy::too_many_arguments)] // #12453 M48: the ask clock.
    pub(super) async fn ask_thread(
        &self,
        thread: &ThreadRef,
        question: &str,
        instructions: &str,
        project_root: &Path,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
        clock: &Arc<AskClock>,
    ) -> Result<AskOutcome, AskError> {
        // #12800: a check turn's text is a stranger's; it gets no tool at all.
        if self.origin == Some(super::AskOrigin::Check) {
            return self
                .ask_check(thread, question, instructions, limits, cancel, clock)
                .await;
        }
        // #12453 M48: the thread history read is this path's pre-model memory read.
        clock.mark(ask_timing::PHASE_MEMORY_RECALL_START, "source=thread");
        let recall_started = clock.elapsed_ms();
        let store = ThreadStore::for_home(&self.home);
        let open = match store.begin(thread, question, self.open_turns)? {
            // #13525: a stored reply's drafts, with no source text to read.
            threads::Begin::Answered(reply) => {
                let drafts = reply_drafts::for_answer(&reply, &[]);
                return Ok((reply, Vec::new(), drafts));
            }
            threads::Begin::Run(open) => open,
        };
        let history = open.history();
        let window = replay_window(&history, limits.max_replay_turns, limits.max_replay_chars);
        let took = clock.elapsed_ms().saturating_sub(recall_started);
        clock.mark(
            ask_timing::PHASE_MEMORY_RECALL_DONE,
            &format!("source=thread took_ms={took}"),
        );
        // #12453 M24: the prompt offers only what this origin's registry holds.
        // #12453 F3: the thread's origin scopes it too, as it does the registry.
        // #12453: the turn is open, so a load error is not returned here:
        // `run_turns` below meets it again and settles the turn failed; this
        // prompt then names no MCP tool.
        // #14751: the mode from this ask's one `config.toml` read.
        let loaded = self.loaded_mcp(project_root, limits.local_only);
        let loaded = step_timing::timed("mcp_load", loaded).await;
        let loaded = loaded.unwrap_or_default();
        // #13525: the turn's kind cuts the prompt as it cuts the registry.
        let mut system = super::prompt::turn_prompt_for(
            &self.home,
            instructions,
            self.origin,
            Some(thread.origin),
            self.kind,
            &loaded,
        );
        system.push_str(&threads::instruction_block(thread.origin));
        // #12453: a thread turn also gets the date and time; #13138: profile zone.
        system.push('\n');
        system.push_str(&profile_time_line());
        let text = open.text().to_string();
        // #12453: the open turn is already in the thread file.
        // #14811: the turn carries the client's typed or spoken mark.
        let ask_turn = self.turn_of(Some(thread), None, &text);
        let pending_turn = ask_turn.clone();
        let run = self.run_turns(
            &system,
            window,
            &text,
            project_root,
            limits,
            cancel,
            clock,
            None,
        );
        let settled = match owner_turns::in_turn(ask_turn, run).await {
            Ok((answer, turn)) => {
                // #12830: as in a plain ask. #13419: each settle step is timed.
                let answer = step_timing::sync("guard_answer", || {
                    live_state::guard_answer(&answer, &turn, &text, instructions)
                });
                // #12832: as in a plain ask.
                let owner = self.reader().owner; // #14319
                let settle = writing::settle(&answer, &text, &turn.calls, &self.home, owner);
                let answer = step_timing::timed("writing_settle", settle).await;
                // #12832, #12841: as in a plain ask.
                // #13178: the owner's request is read too.
                let answer = step_timing::sync("settle_turn_saves", || {
                    settle_turn_saves(&answer, &text, &self.home, &turn.calls, turn.slack_offered)
                });
                // #12832 crit 10: as in a plain ask.
                let session = self.file_session();
                let answer = step_timing::sync("writing_flow", || {
                    writing_flow::settled(&answer, &text, &turn.calls, &self.home, &session)
                });
                // #13309: after every guard, so no answer gets two corrections.
                let answer = self.source_noted(answer, &text, &turn);
                // See #12453: an unread pending action fails the turn.
                let saved = save_markdown::saved_names(&turn.calls);
                let pending = self.with_pending_action(answer, pending_turn, &turn.calls);
                step_timing::timed("pending_action", pending)
                    .await
                    .map(|answer| {
                        // #14492: as in a plain ask.
                        let answer = self.architect_receipt(answer, &text, &turn.calls);
                        // #13525: the settled answer's drafts, over this turn's sources.
                        let drafts = step_timing::sync("reply_drafts", || {
                            reply_drafts::for_answer(&answer, &turn.calls)
                        });
                        (answer, saved, drafts)
                    })
            }
            Err(e) => Err(e),
        };
        match settled {
            Ok((answer, saved, drafts)) => {
                step_timing::sync("open_done", || open.done(&answer))?;
                Ok((answer, saved, drafts))
            }
            Err(e) => {
                if let Err(write) = open.failed(&e.to_string()) {
                    tracing::error!(error = %write, "ask: failed thread turn not recorded");
                }
                Err(e)
            }
        }
    }

    /// The settle chain of a plain ask's `answer`, after its model loop: the
    /// settled answer and whether the claim guard gave it a no-Slack line.
    ///
    /// Why: #13419 — a plain chat ask spent 50 s after its model reply with
    /// no step named; the thread ask's chain was already timed.
    /// What: moved out of `mod.rs` for the SLOC cap, unchanged but for each
    /// call being a [`step_timing`] step named as in [`Self::ask_thread`]:
    /// #12830 the guard, #12832 the writing settle, #12832/#12841/#13178/#13309
    /// the save settle, #12832 crit 10 the handoff flow, then the pending action.
    /// #13309: `state` is the saved-state block the turn's prompt carried
    /// ("" for none), passed to the save settle ([`settled_saves`]).
    /// Test: `super::daemon::tests::turn_steps_tests::a_plain_turn_names_its_settle_steps`,
    /// `super::tests::unbacked_claim_cases_tests::a_count_the_state_block_states_passes_with_no_call`.
    pub(super) async fn settle_plain(
        &self,
        answer: &str,
        turn: &live_state::Turn,
        question: &str,
        state: &str,
        instructions: &str,
        pending_turn: owner_turns::AskTurn,
    ) -> Result<(String, bool), AskError> {
        let answer = step_timing::sync("guard_answer", || {
            live_state::guard_answer(answer, turn, question, instructions)
        });
        let owner = self.reader().owner; // #14319
        let settle = writing::settle(&answer, question, &turn.calls, &self.home, owner);
        let answer = step_timing::timed("writing_settle", settle).await;
        let (answer, slack) = step_timing::sync("settle_turn_saves", || {
            settled_saves(
                &answer,
                question,
                state,
                &self.home,
                &turn.calls,
                turn.slack_offered,
                turn.file.as_ref(),
            )
        });
        let session = self.file_session();
        let answer = step_timing::sync("writing_flow", || {
            writing_flow::settled(&answer, question, &turn.calls, &self.home, &session)
        });
        // #13309: after every guard, so no answer gets two corrections.
        let answer = self.source_noted(answer, question, turn);
        let pending = self.with_pending_action(answer, pending_turn, &turn.calls);
        let answer = step_timing::timed("pending_action", pending).await?;
        // #14492: after every other settle step, so none of them edits it.
        let answer = self.architect_receipt(answer, question, &turn.calls);
        Ok((answer, slack))
    }

    /// The post-model checks of [`Self::run_turns`] over the model's `content`,
    /// in order; [`AskError::EmptyAnswer`] when nothing is left before the
    /// source-lookup settle. #13419: moved out of `mod.rs` for the SLOC cap,
    /// unchanged but for each check being a [`step_timing`] step.
    /// #14330: the source checks read a delivered text file as they read a
    /// tool result; a total read from an image cannot be checked and is kept.
    /// Test: `super::tests::step_timing_tests::a_slow_thread_ask_with_a_save_logs_its_slowest_step_once`.
    pub(super) async fn checked_answer(
        &self,
        content: &str,
        question: &str,
        window: &[TurnRecord],
        lookup: &source_lookup::Lookup,
        calls: &[ToolCallRecord],
        attached: Option<&Arc<Attached>>,
    ) -> Result<String, AskError> {
        // #14330: evidence for these checks only; never a call of the turn.
        let mut read = calls.to_vec();
        read.extend(attached.and_then(|a| a.evidence()));
        let image_read = attached.is_some_and(|a| a.was_read() && !a.images.is_empty());
        // #12831: a cited file this ask could not read is not a source.
        let answer = step_timing::sync("cited_sources", || {
            cited_sources::checked(content, &self.home, question, &read)
        });
        // #12860: a source label naming no document is credited to the conversation.
        let labels = source_labels::checked(&answer, &self.home, question, window, &read);
        let answer = step_timing::timed("source_labels", labels).await;
        // #12881: a coverage total no source read states is dropped.
        let answer = step_timing::sync("coverage_totals", || match image_read {
            true => answer,
            false => coverage_totals::checked(&answer, &read),
        });
        // #12881: a relayed task's status is the source's, never the model's words.
        let answer =
            step_timing::sync("relayed_status", || relayed_status::checked(&answer, calls));
        if answer.is_empty() {
            return Err(AskError::EmptyAnswer);
        }
        // #12841: an answer ignoring the looked-up source never stands as built on it.
        Ok(step_timing::sync("source_lookup_settle", || {
            source_lookup::settle(&answer, lookup, question, calls).to_string()
        }))
    }

    /// The attachments session this ask's files go to: the UI thread named by
    /// [`Self::with_files_session`] (#12832 Dc4), else the thread's id, else
    /// the plain ask's one conversation id ([`crate::handoff::architect::ask_thread_id`]).
    /// Test: `tests::save_markdown_tests::a_thread_ask_saves_into_that_threads_store`,
    /// `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    pub(super) fn file_session(&self) -> String {
        if let Some(session) = &self.files_session {
            return session.as_str().to_string();
        }
        match &self.thread {
            Some(thread) => threads::thread_id(thread.origin, &thread.key),
            None => crate::handoff::architect::ask_thread_id(self.home.id()),
        }
    }

    /// Append this plain-ask turn to `log`, unless it must not be replayed.
    ///
    /// Why: #13309 — a turn whose Slack call failed was logged, and replay
    /// and recall fed its answer to the next Slack asks, which made no call
    /// and copied it.
    /// What: the record of `question` (without the window's naming request,
    /// #13225), `answer`, `asked_at`, the window key and the origin, unless
    /// [`left_out`] holds for `turn` and `slack`. Such a turn is still
    /// logged while a write action of its thread is open at it
    /// ([`approval::open_at_turn`]), or that cannot be read, so no proposal's
    /// owner-turn position moves.
    /// Test: `super::tests::turn_left_out_tests::a_failed_call_or_a_slack_qualified_answer_is_not_logged`,
    /// `super::tests::turn_left_out_tests::a_successful_call_and_an_unqualified_answer_is_logged`,
    /// `super::tests::turn_left_out_tests::a_failed_turn_at_an_open_proposal_is_still_logged`,
    /// `super::tests::turn_left_out_tests::a_failure_recovered_by_the_same_tool_is_logged`.
    /// #14330: `notes` name the turn's attached files, never their content.
    #[allow(clippy::too_many_arguments)] // #14330: the notes.
    pub(super) async fn log_plain_turn(
        &self,
        log: &TurnLog,
        question: &str,
        answer: &str,
        asked_at: String,
        turn: &live_state::Turn,
        slack: bool,
        notes: Vec<AttachmentNote>,
    ) -> Result<(), AskError> {
        // #13309: a failed or Slack-qualified turn is never replayed or recalled.
        if left_out(turn, slack) && !self.action_open_at(question).await {
            tracing::info!(
                instance = %self.home.id(),
                calls = turn.calls.len(),
                slack,
                "ask: turn not logged: a tool call failed or the reply was qualified",
            );
            return Ok(());
        }
        let record = TurnRecord::now(owner_turns::owner_part(question), answer)
            .with_asked_at(asked_at)
            .with_thread_key(self.thread_key.clone())
            .with_attachments(notes)
            // #13138: the origin the daemon parsed from the request, never client text.
            .with_origin(self.origin);
        log.append(&record)?;
        // #14330: after the line, so notes never exist for an unlogged turn.
        attachments_notes::append(log, record.turn_id.as_deref(), &record.attachments);
        Ok(())
    }

    /// Whether a write action of this plain-ask thread is open at the turn
    /// asking `question` ([`approval::open_at_turn`]); `true` when that
    /// cannot be read, so the turn is logged as before (#13309).
    async fn action_open_at(&self, question: &str) -> bool {
        let key = self.thread_key.as_deref();
        let turn = self.turn_of(None, key, question);
        let home = self.home.path().to_path_buf();
        let instance = self.home.id().as_str().to_string();
        tokio::task::spawn_blocking(move || approval::open_at_turn(&home, &instance, &turn))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "ask: open write actions unreadable; turn logged");
                true
            })
    }

    /// `answer`, then the engine's block for the action proposed in `turn`.
    ///
    /// Why: the owner approves what the store holds, so the engine shows it;
    /// the model's retelling may differ (an injected email can steer it).
    /// What: [`approval::pending_in_turn`] on a blocking task; an action found
    /// is appended as [`approval::pending_block`] after every answer check,
    /// so no check or model text edits it. Only the newest proposal is open,
    /// so only it is shown. A failed read is [`AskError::PendingAction`]: the
    /// caller logs no question, so no later yes can match the anchor. Before
    /// that, [`memory_forget::settle`] settles the turn's queued forgets in
    /// `calls` (#13152).
    /// Test: `tests::mail_tests::the_answer_shows_the_stored_pending_action_whatever_the_model_says`,
    /// `tests::mail_tests::an_unreadable_pending_action_fails_the_ask_and_logs_nothing`,
    /// `tests::memory_forget_tests::two_forgets_in_one_turn_delete_nothing_and_list_both`.
    pub(super) async fn with_pending_action(
        &self,
        answer: String,
        turn: owner_turns::AskTurn,
        calls: &[ToolCallRecord],
    ) -> Result<String, AskError> {
        // #13152: settled first, so the question about a forget shows below.
        let answer = memory_forget::settle(answer, &self.home, &turn, calls).await;
        // See #12453: fail closed; the owner never approves an unseen action.
        let home = self.home.path().to_path_buf();
        let instance = self.home.id().as_str().to_string();
        let found =
            tokio::task::spawn_blocking(move || approval::pending_in_turn(&home, &instance, &turn))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
        match found {
            Ok(None) => Ok(answer),
            // #13237: before a closing thread-name line.
            Ok(Some(action)) => Ok(writing::with_note(
                &answer,
                &approval::pending_block(&action),
            )),
            Err(e) => {
                tracing::warn!(error = %e, "ask: the pending action could not be read");
                Err(AskError::PendingAction(e))
            }
        }
    }
}

/// The warn line a timed-out ask logs: instance, elapsed time, model rounds
/// completed and tool calls made (#12832, Dc4 UAT at 553b75d7e3). No content.
/// Test: `tests::engine_tests::a_timed_out_ask_logs_one_line_with_rounds_and_calls`.
pub fn timeout_log_line(
    instance: &crate::assistants::AssistantInstanceId,
    elapsed: std::time::Duration,
    rounds: usize,
    tool_calls: usize,
) -> String {
    format!(
        "ask: timed out instance={instance} elapsed_ms={} rounds={rounds} tool_calls={tool_calls}",
        elapsed.as_millis()
    )
}

/// The info line one ask logs: instance, kind and resolved model (#12453).
/// It carries no question text and no credential.
/// Test: `tests::engine_tests::the_ask_log_line_names_instance_kind_and_model`.
pub fn ask_log_line(
    instance: &crate::assistants::AssistantInstanceId,
    kind: super::AskKind,
    model: &str,
) -> String {
    format!("ask: instance={instance} kind={kind} model={model}")
}

/// The answer of one model-loop run: its final assistant message (#13526).
///
/// Why: trusty-code's `AgentOutput::content` joins every assistant text of
/// the run, so text the model wrote beside a tool call ("Let me read a
/// sample...") led the printed answer.
/// What: the last assistant text recorded since `mark`
/// ([`Transcript::assistant_text_mark`] before the run). The earlier texts
/// are logged at debug level, never dropped unseen. A `finish_task` run
/// (`summary`) or a run with no text since `mark` keeps `content`.
/// Test: `super::tests::final_message_tests::a_tool_turn_then_an_answer_prints_only_the_final_message`,
/// `super::tests::final_message_tests::the_interim_text_is_in_the_debug_log`.
pub(super) fn final_message(
    transcript: &Transcript,
    mark: usize,
    content: &str,
    summary: bool,
) -> String {
    let end = transcript.assistant_text_mark();
    if summary || end <= mark {
        return content.to_string();
    }
    let last = transcript.assistant_text_since(end - 1);
    if end - 1 > mark {
        let all = transcript.assistant_text_since(mark);
        let interim = all.strip_suffix(last.as_str()).unwrap_or(&all).trim_end();
        tracing::debug!(
            texts = end - 1 - mark,
            interim = %interim,
            "ask: interim model text left out of the answer",
        );
    }
    last
}

/// The assistant messages in `transcript`: one per model round.
pub(super) fn assistant_rounds(transcript: &Transcript) -> usize {
    transcript
        .messages()
        .iter()
        .filter(|m| m.role == "assistant")
        .count()
}
