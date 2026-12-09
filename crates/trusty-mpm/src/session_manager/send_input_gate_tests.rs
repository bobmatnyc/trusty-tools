//! Tests for `SessionManager::send_input`'s readiness/modal gate (#3591).
//!
//! Why: `session_manager/tests.rs` is at the 1500-SLOC test cap; this
//! `send_input`-gate-specific coverage lives here so neither file grows past
//! its limit. Mirrors the pattern established by `restart_tests.rs` /
//! `decommission_worktree_tests.rs` (`FakeTmuxDriver` + `make_manager` from
//! the sibling `tests` module).
//! What: proves the state guard refuses `Provisioning`/`Errored` sessions
//! (the shell-execution defect this issue exists to close), proves the
//! ClaudeCode-only modal probe refuses a session whose pane shows a known
//! blocking onboarding/trust dialog, and proves a `Tcode`-runtime session is
//! exempt from that modal probe (the healthy-path regression guard on the
//! other runtime).
//! #9101: every test past the state guard binds the record to pane `%1`,
//! which the ownership gate requires, so the fake keys its capture by pane.
//! Test: this file IS the test module; run with `cargo test -p trusty-mpm`.

use std::path::PathBuf;

use super::record::ManagedSessionState;
use super::relay_gate::SendOrigin;
use super::tests::{make_manager, make_manager_with_pane};

/// send_input must be rejected for Provisioning and Errored sessions (#3591).
///
/// Why: this is the shell-execution defect the issue is about — before the
/// fix, `Provisioning` (pane exists, Claude Code hasn't finished booting) and
/// `Errored` (runtime crashed back to a bare shell) sessions were NOT refused
/// by `send_input`'s state guard, so `Submit::Enter`'s literal-then-Enter
/// dispatch would type the message into a live pane and press Enter — which,
/// against a bare shell, executes it as a shell command. Against PRE-FIX code
/// (guard only checked Stopped/Decommissioned) this test FAILS: a freshly
/// created record is `Provisioning` and the send proceeds, recording a call
/// in `fake.send_calls`. Asserting BOTH the `Err` result AND the empty
/// `send_calls` makes the causality explicit — a caller could otherwise
/// misread a false-negative error as protection even if the text still got
/// typed into the pane.
/// Test: this function IS the test.
#[tokio::test]
async fn manager_send_input_rejected_for_provisioning_and_errored() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;

    // A freshly created record is Provisioning (create.rs) — no state
    // manipulation needed to exercise this branch.
    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    assert_eq!(record.state, ManagedSessionState::Provisioning);

    let result = mgr.send_input(&record.id, "rm -rf /").await;
    assert!(
        result.is_err(),
        "send_input must fail for Provisioning sessions (pre-fix: this proceeds)"
    );
    assert!(
        fake.send_calls.lock().unwrap().is_empty(),
        "no send-line may fire for a Provisioning session — this is the shell-execution risk"
    );

    // Test Errored rejection.
    mgr.mark_errored(&record.id, "spawn failed")
        .await
        .expect("mark_errored");
    let result = mgr.send_input(&record.id, "rm -rf /").await;
    assert!(
        result.is_err(),
        "send_input must fail for Errored sessions (pre-fix: this proceeds)"
    );
    assert!(
        fake.send_calls.lock().unwrap().is_empty(),
        "no send-line may fire for an Errored session — this is the shell-execution risk"
    );
}

/// send_input must refuse a ClaudeCode-runtime session whose pane is showing
/// a blocking onboarding/trust modal, rather than silently letting the text
/// be swallowed by the dialog (#3591).
///
/// Why: an `Active` session is NOT necessarily accepting typed input — a
/// first-run onboarding wizard or trust dialog can be occupying the pane's
/// input focus. Against PRE-FIX code (no readiness/modal probe on
/// `send_input` at all) this test FAILS: the send proceeds and is recorded in
/// `fake.send_calls` even though the text would have been eaten by the modal
/// on a real pane. Asserting the empty `send_calls` alongside the `Err`
/// confirms the gate actually stops the dispatch rather than merely
/// misreporting a send that still happened.
/// Test: this function IS the test.
#[tokio::test]
async fn manager_send_input_rejected_when_pane_shows_blocking_modal() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager_with_pane(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.unwrap();
        r.state = ManagedSessionState::Active;
        store.upsert(r).await.unwrap();
    }
    fake.capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        "Do you trust the files in this folder?".into(),
    );

    let result = mgr.send_input(&record.id, "hello").await;
    assert!(
        result.is_err(),
        "send_input must fail when the pane shows a blocking modal (pre-fix: this proceeds)"
    );
    assert!(
        fake.pane_send_calls.lock().unwrap().is_empty(),
        "no send-line may fire while a blocking modal is showing"
    );
}

/// A `RuntimeKind::Tcode` session must NOT be gated by the ClaudeCode-only
/// modal probe (#3591).
///
/// Why: the blocking-modal markers (`BLOCKING_MODAL_MARKERS` in
/// `task_inject.rs`) are Claude-Code-specific onboarding/trust-dialog copy
/// (mirrors `should_inject_task`'s existing ClaudeCode-only scoping) — there
/// is nothing meaningful to probe for on a tcode pane. To PROVE the
/// exemption (not just that a send with no marker present happens to
/// succeed), this test seeds the fake pane's captured text with the SAME
/// ClaudeCode marker used elsewhere in this suite to trigger a rejection,
/// on a Tcode-runtime record — and asserts the send still succeeds. If the
/// modal probe were mistakenly applied regardless of runtime, this send
/// would be rejected exactly like
/// `manager_send_input_rejected_when_pane_shows_blocking_modal`.
/// Test: this function IS the test.
#[tokio::test]
async fn manager_send_input_skips_modal_probe_for_tcode() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager_with_pane(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.unwrap();
        r.state = ManagedSessionState::Active;
        r.runtime = crate::runtime::RuntimeKind::Tcode;
        store.upsert(r).await.unwrap();
    }
    // Same marker that DOES block a ClaudeCode session in
    // `manager_send_input_rejected_when_pane_shows_blocking_modal`.
    fake.capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        "Do you trust the files in this folder?".into(),
    );

    mgr.send_input(&record.id, "hello tcode")
        .await
        .expect("send_input must succeed for an Active tcode session even with a ClaudeCode-shaped marker in its pane");
    let calls = fake.pane_send_calls.lock().unwrap();
    assert!(calls.iter().any(|(_, _, text)| text == "hello tcode"));
}

/// `send_input_observed` must report the UNSUBMITTED state when the pane still
/// shows a collapsed bracketed paste after the send (#5699).
///
/// Why: this is the defect. `send_input` succeeds the moment the two tmux
/// subprocesses exit 0, and the `session_send` MCP tool turned that into
/// `{"sent": true}` — while the message sat in Claude Code's input buffer as a
/// `[Pasted text #1]` placeholder that the trailing Enter never committed.
/// Against PRE-FIX code there is no `send_input_observed` at all and `sent` is
/// a hardcoded literal, so no post-send pane read happens and this assertion
/// cannot hold. Asserting the send ALSO fired proves the verdict describes a
/// real dispatch rather than a refusal.
/// #11798: an idle prompt keeps the paste past the re-read window, so the
/// verdict stays `UnsubmittedPaste`; paused time skips the window.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_unsubmitted_paste() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager_with_pane(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.unwrap();
        r.state = ManagedSessionState::Active;
        store.upsert(r).await.unwrap();
    }
    // The exact prompt line issue #5699 recorded on the live session.
    fake.capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        "❯ [Pasted text #1][Pasted text #2]".into(),
    );
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), EMPTY_BOX.into());

    let state = mgr
        .send_input_observed(
            &record.id,
            "a very long coordination message",
            SendOrigin::Owner,
        )
        .await
        .expect("the send itself succeeds — only the SUBMIT is in question");
    assert_eq!(
        state,
        crate::session_manager::SubmitState::UnsubmittedPaste,
        "a pane still showing a collapsed paste proves the Enter did not commit"
    );
    assert!(
        !state.delivered(),
        "`sent` must be false for an observed unsubmitted paste (pre-fix: hardcoded true)"
    );
    assert!(
        fake.pane_literal_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, text)| text == "a very long coordination message"),
        "the text was typed — the verdict is about submission, not dispatch"
    );
}

/// A pane back at its ready prompt after the send reports `Submitted` (#5699).
///
/// Why: the healthy-path guard on the same probe — the fix must not start
/// reporting a delivery problem for every ordinary send. Paired with
/// `send_input_observed_reports_unsubmitted_paste`, this proves the verdict
/// tracks the pane content rather than being constant in either direction.
/// Test: this function IS the test.
#[tokio::test]
async fn send_input_observed_reports_submitted_on_a_clean_prompt() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager_with_pane(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.unwrap();
        r.state = ManagedSessionState::Active;
        store.upsert(r).await.unwrap();
    }
    fake.capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), "● Working…\n❯ short message".into());
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), EMPTY_BOX.into());

    let state = mgr
        .send_input_observed(&record.id, "short message", SendOrigin::Owner)
        .await
        .expect("send");
    assert_eq!(state, crate::session_manager::SubmitState::Submitted);
    assert!(state.delivered());
}

/// An Active ClaudeCode session on pane `%1` whose captures answer `pane`.
async fn active_session_showing(
    dir: &tempfile::TempDir,
    pane: &str,
) -> (
    super::manager::SessionManager,
    std::sync::Arc<super::tests::FakeTmuxDriver>,
    crate::session_manager::ManagedSessionId,
) {
    let (mgr, fake) = make_manager_with_pane(dir).await;
    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.unwrap();
        r.state = ManagedSessionState::Active;
        store.upsert(r).await.unwrap();
    }
    fake.capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), pane.into());
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), EMPTY_BOX.into());
    (mgr, fake, record.id)
}

/// #10747: a Claude Code input box with nothing typed, as an escaped capture.
const EMPTY_BOX: &str = "out\n────────────\n❯ \n────────────\n";

/// #10747: the box already holds `held`; nothing may be typed or cleared.
async fn assert_refused_on_a_full_box(held: &str) {
    let dir = crate::test_support::hermetic_temp_dir();
    let box_text = format!("out\n────────────\n❯ {held}\n────────────\n");
    let (mgr, fake, id) = active_session_showing(&dir, &box_text).await;
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), box_text);

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "input_not_empty", "{held}");
    assert!(!state.delivered());
    assert!(
        fake.pane_literal_calls.lock().unwrap().is_empty(),
        "typed into {held}"
    );
    assert!(
        fake.pane_key_calls.lock().unwrap().is_empty(),
        "keys sent on {held}"
    );
    assert!(fake.pane_send_calls.lock().unwrap().is_empty());
}

/// #10747: a stale paste placeholder must not pass the echo check for a new
/// message. Pre-fix the placeholder satisfied the check and Enter submitted
/// the stale paste.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_refuses_a_stale_paste_placeholder() {
    assert_refused_on_a_full_box("[Pasted text #1 +4 lines]").await;
}

/// #10747: text the user typed is never typed over and never cleared by C-u.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_refuses_a_user_draft() {
    assert_refused_on_a_full_box("half-written owner reply").await;
}

/// #10747: a non-Claude Code runtime (tcode) has no `❯` box, so the echo
/// check does not apply: text and Enter go in one send, as before.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_skips_the_echo_check_for_tcode() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(&dir, "$ tcode ready\n").await;
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&id).await.unwrap();
        r.runtime = crate::runtime::RuntimeKind::Tcode;
        store.upsert(r).await.unwrap();
    }

    let state = mgr
        .send_input_observed(&id, "hello tcode", SendOrigin::Owner)
        .await
        .expect("send");

    assert!(state.delivered(), "{}", state.as_str());
    assert!(
        fake.pane_key_calls.lock().unwrap().is_empty(),
        "no C-u for tcode"
    );
    assert!(
        fake.pane_send_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, t)| t == "hello tcode"),
        "text and Enter sent together"
    );
}

/// The sent text of the #10747 incident, long enough to cross the paste threshold.
const LONG: &str = "Check the guard source before editing anything, then report the rule \
    it enforces, so we know which input trips it, to avoid chasing the guard by trial edits.";

/// #10747: the box shows only the tail of the typed text (the head was
/// dropped). Enter must NOT be pressed, the box is cleared, and the verdict
/// is `not_echoed` with `delivered() == false`. Pre-fix, `send_line` pressed
/// Enter unconditionally and the clean post-Enter pane read `Submitted`.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_withholds_enter_when_the_head_is_dropped() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(
        &dir,
        "● Bash(cargo test)\n❯ to avoid chasing the guard by trial edits.\n",
    )
    .await;

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "not_echoed");
    assert!(
        !state.delivered(),
        "an unverified send must not report sent:true"
    );
    assert!(state.reason().is_some());
    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert!(
        !keys.iter().any(|(_, k)| k == "Enter"),
        "no Enter: {keys:?}"
    );
    assert!(
        keys.iter().any(|(_, k)| k == "C-u"),
        "box cleared: {keys:?}"
    );
    assert!(
        fake.pane_send_calls.lock().unwrap().is_empty(),
        "no text+Enter send"
    );
}

/// #10747: the box echoes the full text, so Enter is pressed and the send
/// reports `submitted`.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_presses_enter_after_a_full_echo() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(&dir, &format!("● Working…\n❯ {LONG}\n")).await;

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state, crate::session_manager::SubmitState::Submitted);
    assert!(state.delivered());
    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert_eq!(keys, vec![("%1".to_string(), "Enter".to_string())]);
    assert_eq!(
        fake.pane_literal_calls.lock().unwrap().len(),
        1,
        "typed once"
    );
}

/// #12646: the 13:38Z incident send to a live, idle `tm-ta` pane, 80 columns
/// wide. Claude Code word-wrapped the 40-character SHA onto an indented
/// second row, so the `❯` row held 38 of the 60 compared characters. The full
/// text echoed, so Enter is pressed and the send reports `submitted`.
/// Pre-fix the echo check read only the `❯` row and answered `not_echoed`.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_presses_enter_after_a_word_wrapped_echo() {
    let sent = "[tm-trusty-tui] #12453 I1 merged: main 8b18c9ba49b79eb0b8f45fc894d5f66824eee9a1 \
                (PR #12628). turn_view is in trusty-code-tui 0.3.0; I2 notes are in the PR comment.";
    let rule = "─".repeat(80);
    let wrapped = format!(
        "✻ Waiting for 2 background agents to finish\n\n{rule}\n\
         ❯ [tm-trusty-tui] #12453 I1 merged: main\n  \
         8b18c9ba49b79eb0b8f45fc894d5f66824eee9a1 (PR #12628). turn_view is in\n  \
         trusty-code-tui 0.3.0; I2 notes are in the PR comment.\n{rule}\n  \
         ⏵⏵ bypass permissions on · 4 background tasks\n"
    );
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(&dir, &wrapped).await;

    let state = mgr
        .send_input_observed(&id, sent, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "submitted");
    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert_eq!(keys, vec![("%1".to_string(), "Enter".to_string())]);
}

/// #10747: Claude Code collapsed the text into its paste placeholder; that
/// counts as the full text, so Enter is pressed.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_presses_enter_on_a_paste_placeholder() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) =
        active_session_showing(&dir, "● Working…\n❯ [Pasted text #1 +2 lines]\n").await;

    let _ = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert_eq!(keys, vec![("%1".to_string(), "Enter".to_string())]);
}

/// #11798: a receiver mid-turn, showing its queued paste.
const BUSY_PASTE: &str =
    "✻ Waiting for 1 background agent (esc to interrupt)\n❯ [Pasted text #1 +2 lines]\n";

/// #11798: a busy receiver commits the paste after the first post-Enter
/// read. The send reports `Submitted`. Pre-fix the one read saw the paste and
/// answered `UnsubmittedPaste`, so the sender resent and delivered twice.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_waits_for_a_busy_receiver_to_commit_the_paste() {
    let dir = crate::test_support::hermetic_temp_dir();
    // Every read after the scripted ones shows the committed turn.
    let (mgr, fake, id) = active_session_showing(&dir, "✻ Working (esc to interrupt)\n❯ \n").await;
    // Read 1: the modal probe. Read 2: the echo check sees the paste. Read 3:
    // the first post-Enter read still sees it; the receiver commits it
    // before read 4.
    fake.capture_script
        .lock()
        .unwrap()
        .extend([BUSY_PASTE, BUSY_PASTE, BUSY_PASTE].map(String::from));

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state, crate::session_manager::SubmitState::Submitted);
    assert!(state.delivered());
    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert_eq!(keys, vec![("%1".to_string(), "Enter".to_string())]);
}

/// #11798: a busy receiver still shows the paste when the window closes. The
/// state is undetermined: `Unverified`, never `sent: false`, with a reason
/// telling the sender not to resend. Pre-fix this read `UnsubmittedPaste`.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_is_unverified_when_a_busy_receiver_keeps_the_paste() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(&dir, BUSY_PASTE).await;

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state, crate::session_manager::SubmitState::Unverified);
    assert!(state.delivered(), "undetermined must never be sent:false");
    assert!(
        state.reason().is_some_and(|r| r.contains("do not resend")),
        "{:?}",
        state.reason()
    );
    assert!(
        fake.pane_capture_calls.lock().unwrap().len() > 2,
        "the pane was re-read after Enter"
    );
}

/// #12236: the box after a clear that did not take, as an escaped capture.
const HELD_TAIL: &str =
    "out\n────────────\n❯ to avoid chasing the guard by trial edits.\n────────────\n";

/// #12236: an Active session whose box never echoes the head of [`LONG`], so
/// every send reaches the clear; `after_clear` scripts the escaped reads
/// that follow the empty pre-type read.
async fn unechoed_session(
    dir: &tempfile::TempDir,
    after_clear: &[&str],
) -> (
    super::manager::SessionManager,
    std::sync::Arc<super::tests::FakeTmuxDriver>,
    crate::session_manager::ManagedSessionId,
) {
    let (mgr, fake, id) = active_session_showing(
        dir,
        "● Bash(cargo test)\n❯ to avoid chasing the guard by trial edits.\n",
    )
    .await;
    {
        let mut script = fake.escaped_capture_script.lock().unwrap();
        script.push_back(EMPTY_BOX.into());
        script.extend(after_clear.iter().map(|s| s.to_string()));
    }
    (mgr, fake, id)
}

/// The `C-u` keys a send pressed; a send that was not echoed never presses Enter.
fn clear_keys(fake: &super::tests::FakeTmuxDriver) -> usize {
    let keys = fake.pane_key_calls.lock().unwrap();
    assert!(!keys.iter().any(|(_, k)| k == "Enter"), "Enter: {keys:?}");
    keys.iter().filter(|(_, k)| k == "C-u").count()
}

/// #12236: the clear never empties the box. The verdict must not claim the
/// box was cleared. Pre-fix `send_input_observed` pressed `C-u` once, never
/// re-read the box, and answered `not_echoed` ("the box was cleared") while
/// the text stayed in the box.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_a_box_the_clear_did_not_empty() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &[]).await;
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".to_string(), HELD_TAIL.into());

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "not_echoed_uncleared");
    assert!(!state.delivered());
    let reason = state.reason().unwrap_or_default();
    assert!(!reason.contains("box was cleared"), "{reason}");
    assert!(reason.contains("may still hold"), "{reason}");
    assert!(clear_keys(&fake) > 1, "the clear was retried");
}

/// #12236 error arm: the box cannot be read after the clear, so the clear
/// is unverified and the verdict must say so, never `not_echoed`.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_an_unreadable_box_after_the_clear() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &[]).await;
    // Every escaped read after the scripted pre-type read fails.
    fake.escaped_capture_responses.lock().unwrap().clear();

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "not_echoed_uncleared");
    assert!(!state.delivered());
}

/// #12236: the first `C-u` leaves the text (a late paste lands after it);
/// the send clears again and reports `not_echoed` only once a read shows
/// the box empty. Pre-fix one `C-u` was pressed and never checked.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_clears_again_when_the_first_clear_misses() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &[HELD_TAIL]).await;

    let state = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(state.as_str(), "not_echoed");
    assert!(!state.delivered());
    assert_eq!(clear_keys(&fake), 2, "cleared, re-read, cleared again");
}

/// #12236: the residual a `not_echoed_uncleared` send reported.
fn residual_of(outcome: &super::SubmitOutcome) -> super::BoxResidual {
    assert_eq!(outcome.state.as_str(), "not_echoed_uncleared");
    assert!(!outcome.state.delivered());
    outcome
        .residual
        .clone()
        .expect("an uncleared box carries a residual")
}

/// #12236 (c): every read inside the clear window shows the dropped-head
/// tail, and the full paste lands after the last `C-u`, past the 1 s clear
/// deadline. The answer reports the text the post-deadline read saw.
/// Pre-fix `clear_unechoed_box` returned a bare bool and dropped every read.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_a_paste_that_lands_after_the_clear_deadline() {
    let in_window = (super::submit_probe::CLEAR_DEADLINE.as_millis()
        / super::submit_probe::CLEAR_POLL.as_millis()) as usize;
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &vec![HELD_TAIL; in_window]).await;
    fake.escaped_capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        format!("out\n────────────\n❯ {LONG}\n────────────\n"),
    );

    let outcome = mgr
        .send_input_observed_outcome(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(
        clear_keys(&fake),
        in_window,
        "the paste landed after the last C-u"
    );
    assert_eq!(
        residual_of(&outcome),
        super::BoxResidual::Text {
            text: LONG.to_string(),
            truncated: false
        }
    );
}

/// #12236 (c): the box keeps a truncated prefix of the text, wrapped over
/// two rows and styled; the answer reports that prefix, escapes stripped,
/// and nothing from above the box. Pre-fix the prefix was never reported.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_a_truncated_prefix_left_in_the_box() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &[]).await;
    fake.escaped_capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        "private output\n────────────\n❯ \u{1b}[1mCheck the guard source before editing \
         anything, then\u{1b}[0m\n  report the rule it enforces, so we know which\n────────────\n"
            .into(),
    );

    let outcome = mgr
        .send_input_observed_outcome(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(
        residual_of(&outcome),
        super::BoxResidual::Text {
            text: "Check the guard source before editing anything, then\n\
                   report the rule it enforces, so we know which"
                .into(),
            truncated: false
        }
    );
    assert!(clear_keys(&fake) > 1, "the clear was retried");
}

/// #12236 (c): no read after the clear succeeds, so the box text is
/// unknown, never reported as empty. Pre-fix no residual existed.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_reports_unknown_text_when_the_box_read_fails() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = unechoed_session(&dir, &[]).await;
    fake.escaped_capture_responses.lock().unwrap().clear();

    let outcome = mgr
        .send_input_observed_outcome(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    let residual = residual_of(&outcome);
    assert_eq!(residual, super::BoxResidual::Unknown);
    assert_eq!(residual.to_json()["known"], false);
    assert!(residual.to_json()["text"].is_null(), "unknown, not empty");
}

/// #12236 (d): the 12-01 incident's receiver was mid-turn (a busy marker on
/// the pane). The text never echoes and the box keeps a prefix: the send
/// answers `not_echoed_uncleared` with that prefix and never presses Enter.
/// Pre-fix no not_echoed test used a busy pane and no residual existed.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn send_input_observed_never_presses_enter_on_a_busy_unechoed_pane() {
    let dir = crate::test_support::hermetic_temp_dir();
    let busy = "✻ Waiting for 1 background agent (esc to interrupt)\n";
    assert!(
        super::submit_probe::BUSY_MARKERS
            .iter()
            .all(|m| busy.contains(m))
    );
    let (mgr, fake, id) = active_session_showing(&dir, &format!("{busy}❯ owner at\n")).await;
    fake.escaped_capture_script
        .lock()
        .unwrap()
        .push_back(format!("{busy}────────────\n❯ \n────────────\n"));
    fake.escaped_capture_responses.lock().unwrap().insert(
        "%1".to_string(),
        format!("{busy}────────────\n❯ Check the guard source before editing\n────────────\n"),
    );

    let outcome = mgr
        .send_input_observed_outcome(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");

    assert_eq!(
        residual_of(&outcome),
        super::BoxResidual::Text {
            text: "Check the guard source before editing".into(),
            truncated: false
        }
    );
    assert!(clear_keys(&fake) > 1, "cleared, never Enter");
    assert!(
        fake.pane_send_calls.lock().unwrap().is_empty(),
        "no text+Enter send"
    );
}

/// A relay checked under `[pm] task_ref_mode = "refuse"` (#12897).
const REFUSE: SendOrigin = SendOrigin::Relay(crate::core::task_ref::TaskRefMode::Refuse);

/// The number of tmux calls the fake recorded against the pane or session.
fn tmux_calls(fake: &super::tests::FakeTmuxDriver) -> usize {
    fake.pane_literal_calls.lock().unwrap().len()
        + fake.pane_key_calls.lock().unwrap().len()
        + fake.pane_send_calls.lock().unwrap().len()
        + fake.pane_capture_calls.lock().unwrap().len()
        + fake.send_calls.lock().unwrap().len()
}

/// #12897: in refuse mode a relay with no ledger `Task: <id>` (none, a goal
/// id, an issue number) answers `task_id_missing` and touches no pane.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn relay_refuse_mode_types_nothing() {
    for text in [
        "rebase onto main",
        "Task: ti-G01 rebase",
        "Task: #12897 rebase",
    ] {
        let dir = crate::test_support::hermetic_temp_dir();
        let (mgr, fake, id) =
            active_session_showing(&dir, &format!("● Working…\n❯ {text}\n")).await;

        let outcome = mgr
            .send_input_observed_outcome(&id, text, REFUSE)
            .await
            .expect("a refusal is a verdict, not an error");

        assert_eq!(outcome.state.as_str(), "task_id_missing", "{text}");
        assert!(!outcome.state.delivered(), "{text}");
        assert!(
            outcome
                .state
                .reason()
                .is_some_and(|r| r.contains("Task: <id>")),
            "{text}"
        );
        assert_eq!(outcome.warning, None, "{text}");
        assert_eq!(tmux_calls(&fake), 0, "the tmux layer saw a call: {text}");
    }
}

/// #12897: in refuse mode a relay carrying a stamped or unstamped ledger id
/// is delivered as before.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn relay_refuse_mode_delivers_a_ledger_task() {
    for text in ["Task: zz-T0x@0101 rebase", "rebase. Task: zz-T0x"] {
        let dir = crate::test_support::hermetic_temp_dir();
        let (mgr, fake, id) =
            active_session_showing(&dir, &format!("● Working…\n❯ {text}\n")).await;

        let outcome = mgr
            .send_input_observed_outcome(&id, text, REFUSE)
            .await
            .expect("send");

        assert_eq!(outcome.state.as_str(), "submitted", "{text}");
        assert_eq!(outcome.warning, None, "{text}");
        assert_eq!(fake.pane_literal_calls.lock().unwrap().len(), 1, "{text}");
    }
}

/// #12897: in warn mode a relay with no task is delivered and carries the
/// warning.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn relay_warn_mode_delivers_with_a_warning() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake, id) = active_session_showing(&dir, &format!("● Working…\n❯ {LONG}\n")).await;
    let warn = SendOrigin::Relay(crate::core::task_ref::TaskRefMode::Warn);

    let outcome = mgr
        .send_input_observed_outcome(&id, LONG, warn)
        .await
        .expect("send");

    assert_eq!(outcome.state.as_str(), "submitted");
    assert_eq!(outcome.warning, Some(crate::core::task_ref::RELAY_WARNING));
    assert_eq!(
        fake.pane_literal_calls.lock().unwrap().len(),
        1,
        "typed once"
    );
}

/// #12897: in refuse mode the owner's own send and a relay into a runtime
/// other than Claude Code are not checked.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn relay_refuse_mode_exempts_owner_and_other_runtimes() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, _fake, id) = active_session_showing(&dir, &format!("● Working…\n❯ {LONG}\n")).await;
    let owner = mgr
        .send_input_observed(&id, LONG, SendOrigin::Owner)
        .await
        .expect("send");
    assert_eq!(owner.as_str(), "submitted");

    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, _fake, id) = active_session_showing(&dir, "$ tcode ready\n").await;
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&id).await.unwrap();
        r.runtime = crate::runtime::RuntimeKind::Tcode;
        store.upsert(r).await.unwrap();
    }
    let tcode = mgr
        .send_input_observed(&id, "hello tcode", REFUSE)
        .await
        .expect("send");
    assert!(tcode.delivered(), "{}", tcode.as_str());
}
