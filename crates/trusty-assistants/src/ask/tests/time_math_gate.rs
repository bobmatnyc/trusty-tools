//! The arrival gate, the final pass and the tool-argument guard (#14017).
//!
//! Criteria 2 and 3 of #14017, and the rung-5 fail-closed branches: an
//! unknown tool, an unclear turn, conflicting results and barred slots.
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::time_math::{CASE_A, CASE_B, LINE_A, ask, ask_outcome, role_home, tool_record};
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::live_state::ToolCalls;
use crate::ask::okg_search::OKG_SEARCH_TOOL_NAME;
use crate::ask::time_math::TurnTime;
use crate::ask::time_math::args_guard::guarded;
use crate::ask::time_math::gate::{
    SENTENCE_WITHHELD, TIME_WITHHELD, WITHHELD_NOTE, final_pass, settle,
};
use crate::ask::time_math::tool::ArrivalTimeTool;
use crate::ask::time_math::turn::{Basis, CLOCK, clock_spans};
use crate::ask::{AskEngine, AskKind, AskOrigin, Origin, SAVE_MARKDOWN_TOOL_NAME, ThreadRef};
use crate::assistants::AssistantRole;

/// The Case A turn's time result, with no tool calls.
fn case_a() -> TurnTime {
    TurnTime::of(
        AskKind::Ask,
        Some(AskOrigin::Cli),
        &format!("{CASE_A} Will I make it? Text the host my ETA."),
        &[],
    )
}

/// Every clock in `text`.
fn clocks_in(text: &str) -> Vec<String> {
    CLOCK
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// The mixed Case A question the model answers.
fn mixed_a() -> String {
    format!("{CASE_A} Will I make it? Text the host my ETA. Also, what's the weather?")
}

/// Why: #14017 (Codex 1) — a reply opposing the calculation states no time
/// it did not produce. What: both roles, a reply with a wrong arrival, the
/// owner's appointment as a literal and a wrong draft ETA; the answer's only
/// clock is the computed 11:17, and it says what was withheld.
#[tokio::test]
async fn the_opposing_reply_states_no_impossible_time() {
    let reply = "You arrive at 11:09. Your appointment is at 11:12. Host text: running behind, \
                 ETA 11:09.";
    for (id, role) in [
        ("izzie", AssistantRole::Personal),
        ("cto-assistant", AssistantRole::Cto),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, id, role);
        let (answer, _) = ask(&tmp, &home, &mixed_a(), vec![text(reply)]).await;
        assert_eq!(clocks_in(&answer), ["11:17"], "{id}: {answer}");
        assert!(answer.starts_with(LINE_A), "{id}: {answer}");
        assert!(answer.contains(WITHHELD_NOTE), "{id}: {answer}");
    }
}

/// #14017 (Codex 2): a clock taken from the owner's question is not exempt.
#[test]
fn a_question_clock_is_not_exempt() {
    for reply in ["Draft: My ETA is 11:12.", "I'll be there at 10:53."] {
        let out = settle(reply, &case_a());
        assert_eq!(clocks_in(&out), ["11:17"], "{reply}: {out}");
        assert!(out.contains(TIME_WITHHELD), "{reply}: {out}");
    }
}

/// Why: #14017 (Codex 3, ruling 2) — an owner-dictated "On time" and a
/// draft ETA that differs from the computed one are withheld; the reply says
/// so and shows the computed line. A dictated ETA equal to it is kept.
#[test]
fn on_time_with_a_wrong_draft_eta_is_withheld() {
    let out = settle("On time. Draft: My ETA is 11:12.", &case_a());
    assert!(out.starts_with(LINE_A), "{out}");
    assert!(out.contains(SENTENCE_WITHHELD), "{out}");
    assert!(!out.contains("On time."), "{out}");
    assert!(!out.contains("11:12"), "{out}");
    assert!(out.contains("in a draft or message"), "{out}");
    let kept = settle("Draft: My ETA is 11:17.", &case_a());
    assert!(kept.contains("My ETA is 11:17."), "{kept}");
}

/// #14017 (N1): "leaving now (ETA 11:09)" is withheld, in parentheses or
/// after an em dash.
#[test]
fn leaving_now_eta_in_parentheses_is_withheld() {
    for reply in [
        "Host text: leaving now (ETA 11:09).",
        "Host text: leaving now — ETA 11:09.",
    ] {
        let out = settle(reply, &case_a());
        assert!(!out.contains("11:09"), "{reply}: {out}");
        assert_eq!(clocks_in(&out), ["11:17"], "{reply}: {out}");
    }
}

/// Why: #14017 (critic 3) — an arrival question the matcher misses, with no
/// tool call, must not pass the model's own arithmetic. What: no `:` in the
/// question, so no fact; the arrival word makes the turn unclear, every
/// clock and verdict sentence is withheld and the reply asks for the facts.
#[tokio::test]
async fn late_question_with_no_facts_and_no_tool_call_withholds_every_clock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = "Train gets in at 10.53, then a twenty minute walk to my 11.12 meeting. Will I \
                    be late?";
    let reply = "You arrive at 11:13, 1 minute late. Draft: running late, ETA 11:13.";
    let (answer, _) = ask(&tmp, &home, question, vec![text(reply)]).await;
    assert!(clocks_in(&answer).is_empty(), "{answer}");
    assert!(
        answer.starts_with("I did not compute an arrival time"),
        "{answer}"
    );
    assert!(answer.contains(WITHHELD_NOTE), "{answer}");
}

/// #14017 rung 5: an unclear turn with no withheld text is left alone, but
/// a clock in it is withheld (an arrival word alone is unsure).
#[test]
fn an_unclear_words_only_turn_withholds_only_what_it_must() {
    let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), "Is it late?", &[]);
    assert!(matches!(time.basis(), Some(Basis::Unclear(_))));
    assert!(time.words_only());
    assert_eq!(settle("Done.", &time), "Done.");
    let out = settle("It is 22:40.", &time);
    assert!(!out.contains("22:40"), "{out}");
}

/// Why: #14017 — the closed list of clock shapes is withheld whole.
/// What: each shape in a Case A reply becomes [`TIME_WITHHELD`]; a clock
/// equal to the computed ETA, in any spacing, is kept.
#[test]
fn every_clock_shape_is_withheld() {
    for shape in [
        "11:09", "11.09", "11:09 am", "11:09pm", "11 am", "11am", "11 a.m.", "noon", "midnight",
    ] {
        let out = settle(&format!("See you at {shape}"), &case_a());
        assert!(out.contains(TIME_WITHHELD), "{shape}: {out}");
        assert!(!out.contains(&format!("at {shape}")), "{shape}: {out}");
    }
    let out = settle("See you at 11.17", &case_a());
    assert!(out.contains("11.17"), "{out}");
}

/// #14017 criterion 3: a withheld reply says what was withheld.
#[test]
fn a_withheld_reply_says_so() {
    let out = settle("You are 3 minutes early. You arrive at 11:09.", &case_a());
    assert!(
        out.ends_with("The engine's computed line is the one to use."),
        "{out}"
    );
    assert!(out.contains("1 time and 1 sentence"), "{out}");
    let clean = settle("{{ARRIVAL}}", &case_a());
    assert!(!clean.contains(WITHHELD_NOTE), "{clean}");
}

/// Why: #14017 criterion 2 — the parts of a mixed request that are not
/// about the arrival are kept. What: the model's reply to Case A with a host
/// text and a weather question keeps the draft and the weather sentence,
/// and the model got both requests.
#[tokio::test]
async fn a_time_question_and_a_text_request_keep_both() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let reply = "{{ARRIVAL}}\n\nDraft, not sent:\n> {{ARRIVAL_DRAFT}} See you soon.\n\nI have \
                 no weather tool, so I can't check the weather.";
    let ((answer, _, drafts), requests) =
        ask_outcome(&tmp, &home, &mixed_a(), vec![text(reply)]).await;
    assert_eq!(
        answer,
        format!(
            "{LINE_A}\n\nDraft, not sent:\n> My ETA is 11:17, 5 minutes late. See you soon.\n\n\
             I have no weather tool, so I can't check the weather."
        )
    );
    let texts: Vec<&str> = drafts.iter().map(|d| d.text.as_str()).collect();
    assert_eq!(texts, ["My ETA is 11:17, 5 minutes late. See you soon."]);
    let user = requests[0]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    assert!(user.contains("Text the host my ETA"), "{user}");
    assert!(user.contains("what's the weather?"), "{user}");
}

/// #14017 criterion 2: a weather question beside Case B is answered.
#[tokio::test]
async fn a_weather_question_alongside_is_answered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = format!("{CASE_B} Will I make it? And what's the weather like?");
    let reply = "{{ARRIVAL}} It is sunny and 20 degrees.";
    let (answer, _) = ask(&tmp, &home, &question, vec![text(reply)]).await;
    assert_eq!(
        answer,
        "Computed arrival: 3:08 (6 minutes to spare). It is sunny and 20 degrees."
    );
}

/// #14017 criterion 2: the `{{APPOINTMENT}}` slot keeps the owner's stated
/// appointment time in the reply.
#[test]
fn the_appointment_slot_keeps_the_stated_appointment_time() {
    let out = settle(
        "Your appointment is at {{APPOINTMENT}}; you left at {{LEAVE}}.\n{{ARRIVAL}}",
        &case_a(),
    );
    assert_eq!(
        out,
        format!("Your appointment is at 11:12; you left at 10:53.\n{LINE_A}")
    );
    assert_eq!(final_pass(&out, &case_a()), out);
}

/// #14017 criterion 2: draft text that is not about the arrival is kept.
#[test]
fn a_non_arrival_draft_sentence_is_kept() {
    let out = settle(
        "{{ARRIVAL}}\n\nDraft, not sent:\n> Hi Sam, {{ARRIVAL_DRAFT}} Please start without me.",
        &case_a(),
    );
    assert!(
        out.ends_with("> Hi Sam, My ETA is 11:17, 5 minutes late. Please start without me."),
        "{out}"
    );
    assert!(!out.contains(WITHHELD_NOTE), "{out}");
}

/// Why: #14017 ruling 5 (rung 5) — the owner's own clocks are barred in a
/// draft: `{{APPOINTMENT}}` or `{{LEAVE}}` in a draft line is withheld.
#[test]
fn a_barred_slot_in_a_draft_is_withheld() {
    for reply in [
        "Draft, not sent:\n> See you at {{APPOINTMENT}}.",
        "Host text: I left at {{LEAVE}}.",
    ] {
        let out = settle(reply, &case_a());
        assert!(
            !out.contains("11:12") && !out.contains("10:53"),
            "{reply}: {out}"
        );
        assert!(out.contains("in a draft or message"), "{reply}: {out}");
    }
}

/// Why: #14017 (rung 5) — two `arrival_time` results that disagree, or one
/// record that does not read back, leave no result to trust.
/// What: the turn is unclear and every clock in the reply is withheld.
#[tokio::test]
async fn conflicting_arrival_tool_results_withhold_every_clock() {
    let mut records = Vec::new();
    for args in [
        json!({ "leave": "2:47", "travel_minutes": 21, "appointment": "3:14" }),
        json!({ "leave": "2:32", "travel_minutes": 21, "appointment": "3:14" }),
    ] {
        match ArrivalTimeTool.execute(args).await {
            ToolResult::Success { text, .. } => records.push(tool_record(text)),
            ToolResult::Error { message, .. } => panic!("{message}"),
        }
    }
    let q = "Will the shuttle get me there?";
    for calls in [records.clone(), vec![tool_record("not json".into())]] {
        let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), q, &calls);
        assert!(matches!(time.basis(), Some(Basis::Unclear(_))), "{time:?}");
        let out = settle("You arrive at 3:08. {{ETA}}", &time);
        assert!(clocks_in(&out).is_empty(), "{out}");
    }
    let one = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), q, &records[..1]);
    assert!(matches!(one.basis(), Some(Basis::Arrival(_))), "{one:?}");
}

/// Why: #14017 criterion 3 — a draft is built from the gated reply, so a
/// draft never carries a withheld time. What: the reply's drafts hold the
/// engine's ETA and no model clock.
#[tokio::test]
async fn drafts_are_built_from_the_gated_reply() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let reply =
        "{{ARRIVAL}}\n\nDraft, not sent:\n> {{ARRIVAL_DRAFT}} (ETA 11:09)\n\nNo weather tool.";
    let ((answer, _, drafts), _) = ask_outcome(&tmp, &home, &mixed_a(), vec![text(reply)]).await;
    assert_eq!(drafts.len(), 1, "{answer}");
    assert!(
        drafts[0].text.contains("My ETA is 11:17"),
        "{:?}",
        drafts[0]
    );
    assert!(!drafts[0].text.contains("11:09"), "{:?}", drafts[0]);
    assert!(!answer.contains("11:09"), "{answer}");
}

/// #14017: a thread ask gets the same gate, and its thread file the gated text.
#[tokio::test]
async fn a_thread_ask_gets_the_same_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let llm = Arc::new(Scripted::new(vec![text("You arrive at 11:09.")]));
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "arrival-1".into(),
    };
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_thread(Some(thread))
        .ask(&mixed_a())
        .await
        .expect("the thread ask answers");
    assert!(!answer.contains("11:09"), "{answer}");
    assert!(answer.starts_with(LINE_A), "{answer}");
}

/// Why: #14017 — a settle step after the gate can add text; the final pass
/// withholds a clock in it that no slot of the turn could have put there.
#[test]
fn a_clock_added_after_checked_answer_is_withheld_by_the_final_pass() {
    let time = case_a();
    let out = final_pass(&format!("{LINE_A}\nSaved at 10:40."), &time);
    assert!(
        out.starts_with(&format!("{LINE_A}\nSaved at {TIME_WITHHELD}.")),
        "{out}"
    );
    assert!(out.contains(WITHHELD_NOTE), "{out}");
    let draft = final_pass("Draft: see you at 11:12.", &time);
    assert!(!draft.contains("11:12"), "{draft}");
    let none = TurnTime::of(
        AskKind::Ask,
        Some(AskOrigin::Cli),
        "Summarize my inbox.",
        &[],
    );
    assert_eq!(final_pass("Meeting at 10:40.", &none), "Meeting at 10:40.");
}

/// A fake tool that records the arguments of each call it receives.
struct Recording {
    name: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolExecutor for Recording {
    fn name(&self) -> &str {
        &self.name
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.seen.lock().expect("lock").push(args);
        ToolResult::ok("done")
    }
}

/// `name` behind the arrival guard for the turn asking `question`; the
/// guarded registry and the arguments the inner tool received.
fn guarded_fake(name: &str, question: &str) -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut inner = ToolRegistry::new();
    inner.register(Arc::new(Recording {
        name: name.to_string(),
        seen: Arc::clone(&seen),
    }));
    let registry = guarded(
        inner,
        AskKind::Ask,
        Some(AskOrigin::Cli),
        question,
        ToolCalls::default(),
    );
    (registry, seen)
}

/// The error text of `result`, or a panic naming the success.
fn refusal(result: ToolResult) -> String {
    match result {
        ToolResult::Error { message, .. } => message,
        ToolResult::Success { text, .. } => panic!("dispatched: {text}"),
    }
}

/// Why: #14017 criterion 3 (rung 5) — a write tool call on an arrival turn
/// that carries a literal clock or verdict is refused before dispatch.
/// What: `save_markdown` behind the guard; each refusal names the slot to
/// use, and the inner tool never runs.
#[tokio::test]
async fn a_write_tool_call_with_a_literal_clock_is_refused_before_dispatch() {
    let (registry, seen) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, &mixed_a());
    for (content, slot) in [
        ("Running behind, ETA 11:09", "{{ETA}}"),
        ("Leaving now (ETA 11:17)", "{{ETA}}"),
        ("I'm running late, see you soon", "{{MARGIN}}"),
    ] {
        let result = registry
            .dispatch(SAVE_MARKDOWN_TOOL_NAME, json!({ "content": content }))
            .await;
        let message = refusal(result);
        assert!(
            message.contains("Refused before dispatch"),
            "{content}: {message}"
        );
        assert!(message.contains(slot), "{content}: {message}");
    }
    assert!(seen.lock().expect("lock").is_empty(), "the inner tool ran");
}

/// #14017: the slots in a write tool's arguments are filled before dispatch.
#[tokio::test]
async fn a_write_tool_call_with_the_eta_slot_is_filled_before_dispatch() {
    let (registry, seen) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, &mixed_a());
    let args = json!({ "title": "host", "content": ["Hi. {{ARRIVAL_DRAFT}}", "ETA {{ETA}}"] });
    let result = registry.dispatch(SAVE_MARKDOWN_TOOL_NAME, args).await;
    assert!(matches!(result, ToolResult::Success { .. }), "{result:?}");
    let seen = seen.lock().expect("lock");
    assert_eq!(
        seen.as_slice(),
        [json!({
            "title": "host",
            "content": ["Hi. My ETA is 11:17, 5 minutes late.", "ETA 11:17"]
        })]
    );
}

/// #14017 ruling 6 (rung 5): a tool the class table does not name counts as
/// acting, so its arguments are checked.
#[tokio::test]
async fn an_unlisted_tool_is_guarded_as_acting() {
    let name = "mcp__other__post_note";
    let (registry, seen) = guarded_fake(name, &mixed_a());
    let result = registry
        .dispatch(name, json!({ "text": "ETA 11:09" }))
        .await;
    assert!(refusal(result).contains("{{ETA}}"));
    assert!(seen.lock().expect("lock").is_empty(), "the inner tool ran");
}

/// #14017 ruling 6: a read-class tool's arguments pass unchanged, and every
/// tool passes unchanged on a turn with no time basis.
#[tokio::test]
async fn a_read_tool_call_passes_unchanged() {
    let args = json!({ "query": "late train 11:09" });
    let (registry, seen) = guarded_fake(OKG_SEARCH_TOOL_NAME, &mixed_a());
    let result = registry.dispatch(OKG_SEARCH_TOOL_NAME, args.clone()).await;
    assert!(matches!(result, ToolResult::Success { .. }), "{result:?}");
    let (writes, written) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, "Summarize my inbox.");
    let note = json!({ "content": "Meeting at 10:40, 5 minutes" });
    let result = writes.dispatch(SAVE_MARKDOWN_TOOL_NAME, note.clone()).await;
    assert!(matches!(result, ToolResult::Success { .. }), "{result:?}");
    assert_eq!(seen.lock().expect("lock").as_slice(), [args]);
    assert_eq!(written.lock().expect("lock").as_slice(), [note]);
}

/// Why: #14017 ruling 5 and the unclear branch (rung 5) — a barred slot in a
/// tool argument, and any slot on an unclear turn, refuse the call.
#[tokio::test]
async fn a_barred_or_unfillable_slot_in_a_tool_argument_is_refused() {
    let (registry, seen) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, &mixed_a());
    for content in ["See you at {{APPOINTMENT}}", "I left at {{LEAVE}}"] {
        let result = registry
            .dispatch(SAVE_MARKDOWN_TOOL_NAME, json!({ "content": content }))
            .await;
        assert!(refusal(result).contains("barred"), "{content}");
    }
    let (unclear, unclear_seen) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, "Will I be late?");
    let result = unclear
        .dispatch(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": "{{ARRIVAL_DRAFT}}" }),
        )
        .await;
    assert!(refusal(result).contains("not computed"));
    assert!(seen.lock().expect("lock").is_empty());
    assert!(unclear_seen.lock().expect("lock").is_empty());
}

/// Why: #14017 criterion 3 — the guarded registry is the one the model
/// calls. What: a real ask whose model saves a note with a literal ETA: the
/// call is refused, no file is saved and no approval entry is written.
#[tokio::test]
async fn a_refused_write_saves_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let replies = vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": "Host: ETA 11:09", "title": "host note" }),
        ),
        text("{{ARRIVAL}}"),
    ];
    let ((answer, saved, _), requests) = ask_outcome(&tmp, &home, &mixed_a(), replies).await;
    assert!(saved.is_empty(), "{saved:?}");
    let shown: Vec<String> = requests[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    assert!(
        shown.iter().any(|t| t.contains("Refused before dispatch")),
        "{shown:?}"
    );
    assert!(!crate::ask::approval::store_path(home.path()).exists());
    assert!(!answer.contains("11:09"), "{answer}");
}

/// A turn about something other than an arrival: the gate is off.
fn not_arrival() -> TurnTime {
    TurnTime::of(
        AskKind::Ask,
        Some(AskOrigin::Cli),
        "Summarize my inbox.",
        &[],
    )
}

/// Why: #14017 (A4) — stated clocks and a duration the matcher cannot read
/// are not "an arrival word alone". What: the critic's "be there" question is
/// gated as unclear, not words-only, and the model's clock is withheld.
#[test]
fn unread_clocks_and_a_duration_are_unclear_not_words_only() {
    let q = "I leave at 10:53 and walk 24 minutes to an 11:12 appointment. Will I be there \
             before it starts?";
    let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), q, &[]);
    assert!(time.is_active(), "{time:?}");
    assert!(!time.words_only(), "{time:?}");
    let out = settle("Yes, you will be there at 11:15.", &time);
    assert!(!out.contains("11:15"), "{out}");
}

/// Why: #14017 (A5) — a failed `arrival_time` call is a result that could
/// not be read. What: Case A with one failed call is unclear, and every
/// clock in the reply is withheld.
#[test]
fn a_failed_arrival_call_makes_the_turn_unclear() {
    let mut failed = tool_record("Refused: the leave time is ambiguous.".into());
    failed.ok = false;
    let q = format!("{CASE_A} Will I make it?");
    let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), &q, &[failed]);
    assert!(matches!(time.basis(), Some(Basis::Unclear(_))), "{time:?}");
    let out = settle("You arrive at 11:17. {{ETA}}", &time);
    assert!(clocks_in(&out).is_empty(), "{out}");
}

/// Why: #14017 (A6) — a margin in words or in hours, or a slack word, is a
/// margin. What: each critic sentence on Case A is withheld whole; on a turn
/// that is not about an arrival it is kept.
#[test]
fn margins_in_words_and_hours_are_withheld() {
    for reply in [
        "You have about ten minutes of slack.",
        "You will be 2 hours ahead.",
        "That leaves half an hour.",
        "You lose a quarter of an hour.",
    ] {
        let out = settle(reply, &case_a());
        assert!(out.contains(SENTENCE_WITHHELD), "{reply}: {out}");
        assert!(!out.contains(reply), "{reply}: {out}");
        assert_eq!(settle(reply, &not_arrival()), reply);
    }
}

/// Why: #14017 (A7) — the clock shapes the strict pattern misses are clocks
/// too. What: each critic shape in a Case A reply is withheld by the gate and
/// by the final pass; "about 10 minutes" is a duration, and a turn that is
/// not about an arrival keeps every shape.
#[test]
fn every_loose_clock_shape_is_withheld() {
    for shape in [
        "around 11",
        "11 o'clock",
        "quarter past eleven",
        "eleven fifteen",
        "2026-12-22T11:16",
    ] {
        let reply = format!("See you {shape}.");
        for out in [settle(&reply, &case_a()), final_pass(&reply, &case_a())] {
            assert!(out.contains(TIME_WITHHELD), "{shape}: {out}");
            assert!(!out.contains(shape), "{shape}: {out}");
        }
        assert_eq!(settle(&reply, &not_arrival()), reply);
    }
    assert!(clock_spans("about 10 minutes").is_empty());
}

/// Why: #14017 (A8) — a draft runs on after its first line, so the owner's
/// clocks stay barred on the lines below it. What: the critic's draft with
/// `{{APPOINTMENT}}` two lines down is withheld by the gate, and a literal
/// 11:12 there by the final pass.
#[test]
fn a_barred_slot_after_the_draft_line_is_withheld() {
    let out = settle(
        "Draft, not sent:\n\nHi Sam, see you at {{APPOINTMENT}}.",
        &case_a(),
    );
    assert!(!out.contains("11:12"), "{out}");
    assert!(out.contains("in a draft or message"), "{out}");
    let out = final_pass("Draft, not sent:\n\nHi Sam, see you at 11:12.", &case_a());
    assert!(!out.contains("11:12"), "{out}");
}

/// Why: #14017 (A11) — a words-only turn whose reply writes a slot is not
/// "an arrival word alone". What: `{{ARRIVAL}}` on "Is it late?" is filled
/// with the ask for facts, never passed through raw.
#[test]
fn a_words_only_turn_with_a_slot_is_gated() {
    let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), "Is it late?", &[]);
    assert!(time.words_only());
    let out = settle("{{ARRIVAL}}", &time);
    assert!(!out.contains("{{"), "{out}");
    assert!(
        out.starts_with("I did not compute an arrival time"),
        "{out}"
    );
}

/// Why: #14017 (A12) — a slot joined to a letter or digit would make a new
/// clock ("11:17pm"). What: such a slot is withheld; a free one is filled.
#[test]
fn a_slot_joined_to_a_word_is_withheld() {
    for (reply, joined) in [
        ("You arrive at {{ETA}}pm.", "11:17pm"),
        ("Your ETA{{ETA}} stands.", "ETA11:17"),
    ] {
        let out = settle(reply, &case_a());
        assert!(out.contains(TIME_WITHHELD), "{reply}: {out}");
        assert!(!out.contains(joined), "{reply}: {out}");
    }
    let out = settle("You arrive at {{ETA}}.", &case_a());
    assert!(out.contains("at 11:17."), "{out}");
}

/// Why: #14017 (N3) — "reach", "get in" and "get to" are ordinary words on a
/// turn with no stated trip. What: "Reach out to Sam tomorrow at 3pm" has no
/// time basis, so a write holding "3pm" is dispatched and the reply's "3pm"
/// is kept; "get in touch" and "get to the gym" turns are unchanged too.
#[tokio::test]
async fn an_ordinary_reach_or_get_to_turn_is_not_gated() {
    let reach = "Reach out to Sam tomorrow at 3pm.";
    let (registry, seen) = guarded_fake(SAVE_MARKDOWN_TOOL_NAME, reach);
    let note = json!({ "content": "Remind me to reach out to Sam at 3pm" });
    let result = registry
        .dispatch(SAVE_MARKDOWN_TOOL_NAME, note.clone())
        .await;
    assert!(matches!(result, ToolResult::Success { .. }), "{result:?}");
    assert_eq!(seen.lock().expect("lock").as_slice(), [note]);
    for question in [
        reach,
        "Help me get in touch with Sam.",
        "When should I get to the gym?",
    ] {
        let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), question, &[]);
        assert!(!time.is_active(), "{question}: {time:?}");
        let reply = "Set for 3pm.";
        assert_eq!(settle(reply, &time), reply, "{question}");
    }
}

/// Why: #14017 (N4) criterion 3 — "be early" and "in time" beside stated
/// times are an arrival question. What: both critic questions are gated, and
/// the reply "11:09, 3 minutes early." is withheld.
#[test]
fn be_early_or_in_time_with_stated_times_is_gated() {
    for ask_line in ["Will I be early?", "Will I be in time?"] {
        let q = format!("I leave at 10:53 and walk 24 minutes to an 11:12 appointment. {ask_line}");
        let time = TurnTime::of(AskKind::Ask, Some(AskOrigin::Cli), &q, &[]);
        assert!(time.is_active(), "{q}: {time:?}");
        let out = settle("11:09, 3 minutes early.", &time);
        assert!(!out.contains("11:09"), "{q}: {out}");
        assert!(!out.contains("3 minutes early"), "{q}: {out}");
    }
}
