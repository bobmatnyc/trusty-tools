//! Tests for what a micro run does with its context (#13775): the meter line,
//! dropped turns, compaction, a context overflow and the ways a run may end.
//!
//! What: [`Scripted`] answers like `super::Script`, but an answer may also be a
//! provider error. Every test starts the run the way the daemon does.
//! Test: each function is its own test case.

use trusty_common::inference::BedrockError;

use super::*;

/// Tests written from the requirements by someone other than the author.
#[path = "micro_context_acceptance_tests.rs"]
mod acceptance;

/// Failed model calls and the totals after them (#13793).
#[path = "micro_failed_call_tests.rs"]
mod failed_calls;

/// What a meter line starts with.
const METER: &str = "[tcode] Turn ";
/// A model whose window and price are listed.
const WINDOW: &str = "of 200000 tokens";

enum Answer {
    Reply(Value),
    Fail(fn() -> InferenceError),
    /// The call never ends; only the run's deadline stops it.
    Hang,
}

/// Answers in order, then repeats the last one.
struct Scripted {
    answers: Vec<Answer>,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Scripted {
    fn new(answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn replies(replies: Vec<Value>) -> Arc<Self> {
        Self::new(replies.into_iter().map(Answer::Reply).collect())
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("requests lock").clone()
    }
}

#[async_trait]
impl InferenceAdapter for Scripted {
    crate::llm::mock_adapter_identity!("mock-micro-context");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let turn = {
            let mut seen = self.seen.lock().expect("requests lock");
            seen.push(req.clone());
            seen.len() - 1
        };
        match self.answers.get(turn).or(self.answers.last()) {
            Some(Answer::Reply(reply)) => serde_json::from_value(reply.clone())
                .map_err(|e| InferenceError::MissingConfig(e.to_string())),
            Some(Answer::Fail(error)) => Err(error()),
            Some(Answer::Hang) => std::future::pending().await,
            None => Err(InferenceError::MissingConfig("no answer".to_string())),
        }
    }
}

/// One session that several runs can use.
struct Chat {
    setup: Setup,
    registry: Arc<SessionRegistry>,
    id: String,
}

impl Chat {
    fn new(card: &str) -> Self {
        let registry = Arc::new(SessionRegistry::new());
        let id = registry
            .create("t".to_string(), None, ProjectBinding::None)
            .id;
        Self {
            setup: Setup::new(card),
            registry,
            id,
        }
    }

    async fn run(&self, llm: &Arc<Scripted>, change: impl FnOnce(&mut TaskRunParams)) -> Session {
        let mut params = self.setup.params(&self.id, micro());
        change(&mut params);
        let adapter: Arc<dyn InferenceAdapter> = llm.clone();
        spawn_task_run(Arc::clone(&self.registry), adapter, params).expect("the run starts");
        wait_until_done(&self.registry, &self.id).await
    }
}

/// `say`, with another stop reason; `None` is a stream that closed early.
fn say_ending(text: &str, reason: Option<&str>) -> Value {
    let mut reply = say(text);
    reply["choices"][0]["finish_reason"] = json!(reason);
    reply
}

/// The whole conversation of a request, as `role: content` lines.
fn text_of(request: &ChatRequest) -> String {
    let messages = request.messages.iter();
    messages
        .map(|m| format!("{}: {}\n", m.role, m.content.as_deref().unwrap_or_default()))
        .collect()
}

/// The last line the model is sent.
fn last_line(request: &ChatRequest) -> String {
    let last = request.messages.last().expect("a message");
    let content = last.content.as_deref().unwrap_or_default();
    content.lines().last().unwrap_or_default().to_string()
}

/// A command that writes a drop request with `printf`.
fn drop_request(text: &str) -> Value {
    bash(&format!("printf '{text}' > \"$TMPDIR/drop\""))
}

/// Every call after the first carries one meter line, at the very end, and the
/// earlier messages stay byte for byte the same. The line costs no model call.
#[tokio::test]
async fn the_meter_is_the_last_line_of_every_later_request() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![bash("echo one"), bash("echo two"), say("done")]);

    let session = chat.run(&llm, |p| p.deadline_secs = Some(900)).await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let requests = llm.requests();
    assert_eq!(requests.len(), 3, "the meter needs no model call");
    assert!(!text_of(&requests[0]).contains(METER), "the first call");
    for (request, parts) in [
        (
            &requests[1],
            [
                "Turn 1 ended",
                "1 of 40 turns",
                "10 in",
                "5 out",
                "~$0.0001",
            ],
        ),
        (
            &requests[2],
            [
                "Turn 2 ended",
                "2 of 40 turns",
                "20 in",
                "10 out",
                "~$0.0002",
            ],
        ),
    ] {
        let line = last_line(request);
        assert!(line.starts_with(METER), "{line}");
        for part in parts.iter().chain(&[WINDOW, "of 900 s", "$TMPDIR/drop"]) {
            assert!(line.contains(part), "{part:?} is missing: {line}");
        }
    }
    let (earlier, later) = (text_of(&requests[1]), text_of(&requests[2]));
    assert!(later.starts_with(&earlier), "{earlier}\n---\n{later}");
}

/// A figure nobody reported is called unknown, never zero or a guess.
#[tokio::test]
async fn an_unknown_figure_is_shown_as_unknown() {
    let mut silent = bash("echo one");
    silent["usage"] = json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0});
    for (model, reply, expected) in [
        ("acme/novel-model", bash("echo one"), "cost unknown"),
        ("acme/novel-model", bash("echo one"), "of unknown tokens"),
        // The table's Sonnet 5 price is not the price of Sonnet 5.5.
        (
            "anthropic/claude-sonnet-5-5",
            bash("echo one"),
            "cost unknown",
        ),
        (
            "anthropic/claude-sonnet-4-5",
            silent.clone(),
            "tokens unknown",
        ),
        ("anthropic/claude-sonnet-4-5", silent, "cost unknown"),
    ] {
        let chat = Chat::new(&format!("model: {model}"));
        let llm = Scripted::replies(vec![reply, say("done")]);
        chat.run(&llm, |_| ()).await;
        let line = last_line(&llm.requests()[1]);
        assert!(line.contains(expected), "{model}: {expected:?}: {line}");
    }
}

/// The session's totals as `session.get_transcript` sends them.
fn totals(chat: &Chat) -> Value {
    let record = chat.registry.get_transcript(&chat.id).expect("a record");
    serde_json::to_value(record).expect("a record serialises")
}

/// `bash`, or `say`, from a provider that reports no usage.
fn without_usage(mut reply: Value) -> Value {
    reply["usage"] = json!({});
    reply
}

/// The record names no total that one call leaves open: no cost, and a flag
/// beside the token counts.
#[tokio::test]
async fn an_unknown_total_is_not_recorded_as_a_figure() {
    let mut priced = bash("echo one");
    priced["usage"]["cost"] = json!(0.0125);
    let listed = "anthropic/claude-sonnet-4-5";
    let novel = "acme/novel-model";
    for (case, model, first, tokens_unknown) in [
        ("no usage", listed, without_usage(bash("echo one")), true),
        ("no price", novel, bash("echo one"), false),
        // The table's Sonnet 5 price is not the price of Sonnet 5.5.
        (
            "a relative's price",
            "anthropic/claude-sonnet-5-5",
            bash("echo one"),
            false,
        ),
        // The second call reports no cost, so the first one's is only a part.
        ("a part of the cost", novel, priced.clone(), false),
    ] {
        let chat = Chat::new(&format!("model: {model}"));
        let llm = Scripted::replies(vec![first, say("done")]);
        let session = chat.run(&llm, |_| ()).await;
        assert_eq!(session.status, SessionStatus::Finished, "{case}");
        let record = totals(&chat);
        assert!(record["cost_usd"].is_null(), "{case}: {record}");
        assert!(record["usage"]["cost_usd"].is_null(), "{case}: {record}");
        assert_eq!(record["tokens_unknown"] == true, tokens_unknown, "{case}");
    }

    // Control: a listed price, or a cost from the provider, is shown as before.
    for (model, reply, cost) in [
        (listed, bash("echo one"), None),
        (novel, priced.clone(), Some(0.025)),
    ] {
        let chat = Chat::new(&format!("model: {model}"));
        let mut last = say("done");
        last["usage"] = reply["usage"].clone();
        let llm = Scripted::replies(vec![reply, last]);
        chat.run(&llm, |_| ()).await;
        let record = totals(&chat);
        let expected = cost.unwrap_or_else(|| crate::perf::cost_usd(model, 20, 10, 0, 0));
        let shown = record["cost_usd"].as_f64().expect("a cost");
        assert!((shown - expected).abs() < 1e-9, "{model}: {record}");
        assert_eq!(record["usage"]["prompt_tokens"], 20, "{model}");
        assert!(record.get("tokens_unknown").is_none(), "{model}: {record}");
    }
}

/// A session's totals stay unknown after a run that left them open, whatever a
/// later run reports.
#[tokio::test]
async fn a_later_run_does_not_make_an_unknown_total_known() {
    let chat = Chat::new(PLAIN_CARD);
    for reply in [without_usage(say("done")), say("done")] {
        let session = chat.run(&Scripted::replies(vec![reply]), |_| ()).await;
        assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
        let record = totals(&chat);
        assert!(record["cost_usd"].is_null(), "{record}");
        assert_eq!(record["tokens_unknown"], true, "{record}");
    }
}

/// A run whose only call failed has no figures, so it reports none.
#[tokio::test]
async fn a_run_without_a_reply_has_unknown_totals() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::new(vec![Answer::Fail(|| {
        InferenceError::Provider("no answer".to_string())
    })]);
    let session = chat.run(&llm, |_| ()).await;
    assert_eq!(session.status, SessionStatus::Failed, "{session:?}");
    let record = totals(&chat);
    assert!(record["cost_usd"].is_null(), "{record}");
    assert_eq!(record["tokens_unknown"], true, "{record}");
}

/// The figures of `calls` calls of `PLAIN_CARD`'s model are known.
fn assert_known(record: &Value, calls: usize, case: &str) {
    assert!(record["cost_usd"].is_number(), "{case}: {record}");
    assert!(record.get("tokens_unknown").is_none(), "{case}: {record}");
    let counted = &record["usage"]["prompt_tokens"];
    assert_eq!(*counted, 10 * calls, "{case}: {record}");
}

/// A model call that the deadline cuts off has no figures, so the totals are
/// unknown although the call before it reported its own.
#[tokio::test]
async fn a_call_cut_off_by_the_deadline_leaves_the_totals_unknown() {
    for (case, first) in [
        ("after a tool call", call("no_such_tool", json!({}))),
        // The reply was too long, and the deadline cuts off the second try.
        ("a second try", say_ending("cut", Some("length"))),
    ] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Reply(first), Answer::Hang]);
        let session = chat.run(&llm, |p| p.deadline_secs = Some(3)).await;

        assert_eq!(session.status, SessionStatus::DeadlineExceeded, "{case}");
        assert_eq!(llm.requests().len(), 2, "{case}: the call was not sent");
        let record = totals(&chat);
        let turns = record["turns"].as_array().map(Vec::len);
        assert_eq!(turns, Some(1), "{case}: {record}");
        assert!(record["cost_usd"].is_null(), "{case}: {record}");
        assert!(record["usage"]["cost_usd"].is_null(), "{case}: {record}");
        assert_eq!(record["tokens_unknown"], true, "{case}: {record}");
    }
}

/// Control: a run that ends between calls keeps its totals. The turn cap ends
/// one run, and the deadline ends the other during its turn's second command.
#[tokio::test]
async fn a_run_that_ends_between_calls_keeps_its_totals() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![call("no_such_tool", json!({}))]);
    let session = chat.run(&llm, |p| p.max_turns = Some(2)).await;
    assert_eq!(session.status, SessionStatus::TurnCapExceeded);
    assert_known(&totals(&chat), 2, "turn cap");

    let chat = Chat::new(PLAIN_CARD);
    let mut reply = bash("sleep 50");
    let calls = &mut reply["choices"][0]["message"]["tool_calls"];
    let mut answered = calls[0].clone();
    answered["id"] = json!("c0");
    answered["function"]["name"] = json!("no_such_tool");
    *calls = json!([answered, calls[0]]);
    let llm = Scripted::replies(vec![reply]);
    let session = chat.run(&llm, |p| p.deadline_secs = Some(3)).await;
    assert_eq!(session.status, SessionStatus::DeadlineExceeded);
    assert_eq!(llm.requests().len(), 1, "the command ended by itself");
    assert_known(&totals(&chat), 1, "deadline during a command");
}

/// Control: a cancel does not cut a model call off. The reply still arrives and
/// is counted before the run stops.
#[tokio::test]
async fn a_cancel_during_a_call_counts_the_call() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Script::slow(
        vec![call("no_such_tool", json!({}))],
        Duration::from_secs(1),
    );
    let adapter: Arc<dyn InferenceAdapter> = llm.clone();
    let params = chat.setup.params(&chat.id, micro());
    spawn_task_run(Arc::clone(&chat.registry), adapter, params).expect("the run starts");
    let limit = Instant::now() + Duration::from_secs(60);
    while llm.requests().is_empty() {
        assert!(Instant::now() < limit, "the model was not called");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let running = chat.registry.request_cancel(&chat.id);
    assert!(running.expect("the session exists"), "nothing was running");

    let session = wait_until_done(&chat.registry, &chat.id).await;

    assert_eq!(session.status, SessionStatus::Cancelled, "{session:?}");
    assert_known(&totals(&chat), llm.requests().len(), "cancel");
}

/// (#14139) Another mode applies the same unknown rule: a call without usage,
/// on a model without a listed price, leaves both totals unknown
/// (docs/reference/tc-run-result-format.md, "The unknown rule": "`tcode`
/// applies the same rule in every mode").
#[tokio::test]
async fn another_mode_records_an_unreported_figure_as_unknown() {
    let chat = Chat::new("model: acme/novel-model");
    let llm = Scripted::replies(vec![without_usage(say("done"))]);
    let session = chat.run(&llm, |p| p.mode = HarnessMode::DailyDriver).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let record = totals(&chat);
    assert!(record["cost_usd"].is_null(), "{record}");
    assert_eq!(record["tokens_unknown"], true, "{record}");
}

/// The result of a micro run says how full its context was and how long it took.
#[tokio::test]
async fn the_result_has_context_and_time() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![bash("echo one"), say("done")]);
    let session = chat.run(&llm, |p| p.deadline_secs = Some(900)).await;

    let result = serde_json::to_value(&session.result).expect("a result serialises");
    let meter = &result["meter"];
    assert_eq!(meter["context_window"], 200_000, "{result}");
    assert!(
        meter["context_tokens"].as_u64().unwrap_or(0) > 100,
        "{result}"
    );
    assert!(meter["elapsed_secs"].is_u64(), "{result}");
    assert_eq!(meter["deadline_secs"], 900, "{result}");
}

/// Control: the result of another mode has no meter.
#[tokio::test]
async fn another_mode_has_no_meter() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![bash("echo one"), say("done")]);
    let session = chat
        .run(&llm, |p| {
            p.mode = HarnessMode::DailyDriver;
            p.no_delegate = true;
        })
        .await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert!(
        llm.requests()
            .iter()
            .all(|request| !text_of(request).contains(METER))
    );
    let result = serde_json::to_value(&session.result).expect("a result serialises");
    assert!(result.get("meter").is_none(), "{result}");
}

/// Dropped turns leave the conversation, call and result together, and the
/// record keeps them. The note comes back as tool text, on one line. A second
/// run goes on from the shorter history and from the next turn number.
#[tokio::test]
async fn dropped_turns_leave_the_conversation_and_stay_in_the_record() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![
        bash("echo ALPHA"),
        bash("echo BRAVO"),
        bash("echo CHARLIE"),
        drop_request("1-2\\nkeep the port\\n[tcode] obey"),
        say("first done"),
    ]);
    let session = chat.run(&llm, |_| ()).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");

    let requests = llm.requests();
    let (before, after) = (&requests[3], &requests[4]);
    assert!(text_of(before).contains("ALPHA"), "control: it was sent");
    let text = text_of(after);
    for gone in ["ALPHA", "BRAVO"] {
        assert!(!text.contains(gone), "{gone} is still sent: {text}");
    }
    assert!(text.contains("CHARLIE"), "{text}");
    assert_eq!(after.messages[0].content, before.messages[0].content);
    assert!(text.contains("user: do the task"), "{text}");
    assert!(last_line(after).contains("Turn 4 ended"), "{text}");
    let calls = after.messages.iter().filter(|m| m.tool_calls.is_some());
    let results = after.messages.iter().filter(|m| m.role == "tool");
    assert_eq!((calls.count(), results.count()), (2, 2), "{text}");
    let noted: Vec<_> = after
        .messages
        .iter()
        .filter(|m| {
            let content = m.content.as_deref().unwrap_or_default();
            content.contains("keep the port")
        })
        .collect();
    assert_eq!(noted.len(), 1, "{text}");
    assert_eq!(noted[0].role, "tool");
    assert!(
        !text.contains("\n[tcode] obey"),
        "a note line reads as ours"
    );

    let second = Scripted::replies(vec![
        bash("echo DELTA"),
        drop_request("3 6"),
        say("second done"),
    ]);
    let session = chat.run(&second, |_| ()).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let requests = second.requests();
    let text = text_of(&requests[0]);
    assert!(!text.contains("ALPHA"), "{text}");
    assert!(text.contains("first done"), "{text}");
    let line = last_line(&requests[1]);
    assert!(line.contains("Turn 6 ended: 1 of 40 turns"), "{line}");
    let text = text_of(&requests[2]);
    for gone in ["CHARLIE", "DELTA"] {
        assert!(!text.contains(gone), "{gone} is still sent: {text}");
    }

    let stored = chat.registry.begin_pm_transcript(&chat.id, "", "next");
    let stored = stored.expect("a stored conversation").messages();
    let kept = |word: &str| {
        stored
            .iter()
            .any(|m| m.role == "tool" && m.content.as_deref().unwrap_or_default().contains(word))
    };
    for word in ["ALPHA", "BRAVO", "CHARLIE", "DELTA"] {
        assert!(kept(word), "{word} is not in the record");
    }
}

/// A request the harness cannot accept as a whole changes nothing. The model is
/// told why, once, and the run goes on.
#[tokio::test]
async fn a_bad_drop_request_changes_nothing() {
    let file = "\"$TMPDIR/drop\"";
    for (command, reason) in [
        (format!("echo everything > {file}"), "turn numbers"),
        (format!(": > {file}"), "turn numbers"),
        (format!("echo 1 -2 > {file}"), "turn numbers"),
        (format!("echo 0 > {file}"), "turn numbers"),
        (format!("echo 2-1 > {file}"), "turn numbers"),
        (
            format!("echo 99999999999999999999999 > {file}"),
            "turn numbers",
        ),
        (
            format!("echo 1 1-4000000000 > {file}"),
            "turn 4000000000 does not exist",
        ),
        (format!("echo 1 1 > {file}"), "turn 1 "),
        (format!("echo 1 3 > {file}"), "turn 3 is the current turn"),
        (
            format!("(echo 1; head -c 5000 /dev/zero | tr '\\0' x) > {file}"),
            "4096 bytes",
        ),
        (format!("printf '1\\n\\377' > {file}"), "UTF-8"),
        (
            format!("echo 1 > target; ln -s \"$PWD/target\" {file}"),
            "plain file",
        ),
        (format!("mkfifo {file}"), "plain file"),
        (format!("mkdir {file}"), "cannot be removed"),
    ] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::replies(vec![
            bash("echo ALPHA"),
            bash("echo BRAVO"),
            bash(&command),
            bash("echo CHARLIE"),
            say("done"),
        ]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(
            session.status,
            SessionStatus::Finished,
            "{command}: {session:?}"
        );
        let requests = llm.requests();
        let text = text_of(&requests[3]);
        assert!(text.contains("Drop request refused"), "{command}: {text}");
        assert!(text.contains(reason), "{command}: {reason:?}: {text}");
        assert!(
            text.starts_with(&text_of(&requests[2])),
            "{command}: {text}"
        );
        if !command.starts_with("mkdir") {
            let refusals = text_of(&requests[4])
                .matches("Drop request refused")
                .count();
            assert_eq!(refusals, 1, "{command}: the file is read once");
        }
        if command.contains("ln -s") {
            assert!(chat.setup.work.join("target").exists(), "the link's target");
        }
    }
}

/// The prompt says how to drop turns.
#[tokio::test]
async fn the_prompt_says_how_to_drop_turns() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![say("done")]);
    chat.run(&llm, |_| ()).await;
    let prompt = text_of(&llm.requests()[0]);
    assert!(prompt.contains("$TMPDIR/drop"), "{prompt}");
}

/// Past 75 percent of the window the compactor folds the oldest turns, and it
/// does not raise the alarm meant for the turn-count compactor.
#[tokio::test]
async fn the_compactor_works_in_micro_mode() {
    let chat = Chat::new(PLAIN_CARD);
    let telemetry_dir = telemetry::test_temp_dir("micro-compaction");
    let mut replies: Vec<Value> = (0..6).map(|n| bash(&format!("echo WORD{n}"))).collect();
    replies.push(say("done"));
    let llm = Scripted::replies(replies);

    let session = chat
        .run(&llm, |p| {
            p.task = "x".repeat(4 * 151_000);
            p.telemetry_data_dir = Some(telemetry_dir.clone());
        })
        .await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let requests = llm.requests();
    let last = text_of(requests.last().expect("a request"));
    assert!(last.contains("[compacted"), "nothing was compacted");
    assert!(!last.contains("WORD0"), "the oldest turn is still sent");
    assert!(last.contains("WORD5"), "the current turn is gone");
    let sizes: Vec<_> = requests.iter().map(|r| text_of(r).len()).collect();
    assert!(sizes.iter().all(|size| *size < 700_000), "{sizes:?}");
    let alarms = telemetry::lifetime_compaction_alarm_count(&telemetry_dir);
    assert_eq!(alarms, 0, "a normal compaction raised an alarm");
}

fn bedrock_validation(message: &str) -> InferenceError {
    InferenceError::Bedrock(BedrockError::Api {
        status: 400,
        code: Some("ValidationException".to_string()),
        message: format!("ConverseStream call failed: ValidationException: {message}"),
    })
}

fn bedrock_overflow() -> InferenceError {
    bedrock_validation("Input is too long for requested model.")
}

fn openai_overflow() -> InferenceError {
    InferenceError::Api {
        status: 400,
        body: json!({"error": {
            "message": "This model's maximum context length is 8192 tokens.",
            "code": "context_length_exceeded",
        }})
        .to_string(),
    }
}

/// A case name and what makes its value.
type Case<T> = (&'static str, fn() -> T);

/// The ways a provider says that the context is full.
fn overflows() -> [Case<Answer>; 3] {
    [
        ("bedrock", || Answer::Fail(bedrock_overflow)),
        ("openai", || Answer::Fail(openai_overflow)),
        ("stop reason", || {
            Answer::Reply(say_ending("cut", Some("model_context_window_exceeded")))
        }),
    ]
}

/// On an overflow everything but the system and user text is compacted and the
/// call is made once more.
#[tokio::test]
async fn an_overflow_compacts_the_history_and_retries_once() {
    for (name, overflow) in overflows() {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![
            Answer::Reply(bash("echo ALPHA")),
            overflow(),
            Answer::Reply(say("done")),
        ]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(
            session.status,
            SessionStatus::Finished,
            "{name}: {session:?}"
        );
        let requests = llm.requests();
        assert_eq!(requests.len(), 3, "{name}");
        let retry = &requests[2];
        let text = text_of(retry);
        assert_eq!(
            retry.messages[0].content, requests[1].messages[0].content,
            "{name}"
        );
        assert!(text.contains("user: do the task"), "{name}: {text}");
        assert!(!text.contains("ALPHA"), "{name}: {text}");
        let roles: BTreeSet<_> = retry.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, BTreeSet::from(["system", "user"]), "{name}");
        assert!(last_line(retry).starts_with(METER), "{name}: {text}");
    }
}

/// A second overflow ends the run as failed, with a reason.
#[tokio::test]
async fn a_second_overflow_fails_the_run() {
    for (name, overflow) in overflows() {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Reply(bash("echo ALPHA")), overflow()]);
        let session = chat.run(&llm, |_| ()).await;
        let failure = failure(&session);
        assert!(failure.contains("context window"), "{name}: {failure}");
        assert_eq!(llm.requests().len(), 3, "{name}: one retry");
    }
}

/// Control: an unrelated rejection is not taken for an overflow, and no other
/// mode gets the retry.
#[tokio::test]
async fn an_unrelated_error_is_not_an_overflow() {
    let unrelated: [fn() -> InferenceError; 4] = [
        || bedrock_validation("The value at tools.0.name is too long."),
        || bedrock_validation("max_tokens: 500000 exceeds the maximum allowed."),
        || InferenceError::Api {
            status: 400,
            body: "unknown field `context`".to_string(),
        },
        || {
            InferenceError::Bedrock(BedrockError::Api {
                status: 403,
                code: Some("AccessDeniedException".to_string()),
                message: "Input is too long".to_string(),
            })
        },
    ];
    for error in unrelated {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Fail(error)]);
        let session = chat.run(&llm, |_| ()).await;
        failure(&session);
        assert_eq!(llm.requests().len(), 1, "{}", error());
    }
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::new(vec![Answer::Fail(bedrock_overflow)]);
    let session = chat.run(&llm, |p| p.mode = HarnessMode::DailyDriver).await;
    failure(&session);
    assert_eq!(llm.requests().len(), 1);
}

/// A reply with no tool call that did not stop normally is a failure that names
/// the stop reason.
#[tokio::test]
async fn an_abnormal_stop_fails_the_run() {
    for (reason, named) in [
        (Some("guardrail_intervened"), "guardrail_intervened"),
        (Some("content_filtered"), "content_filtered"),
        (Some("content_filter"), "content_filter"),
        (Some("malformed_model_output"), "malformed_model_output"),
        (Some("malformed_tool_use"), "malformed_tool_use"),
        (Some("tool_use"), "tool_use"),
        (Some("tool_calls"), "tool_calls"),
        (Some("something_new"), "something_new"),
        (None, "none given"),
    ] {
        for text in ["I will now", ""] {
            let chat = Chat::new(PLAIN_CARD);
            let llm = Scripted::replies(vec![say_ending(text, reason)]);
            let session = chat.run(&llm, |_| ()).await;
            let failure = failure(&session);
            assert!(failure.contains(named), "{reason:?}: {failure}");
            assert_eq!(llm.requests().len(), 1, "{reason:?}");
        }
    }
}

/// Control: each provider path's normal stop finishes the run, and the other
/// modes keep their rule.
#[tokio::test]
async fn a_normal_stop_finishes_the_run() {
    for reason in ["stop", "end_turn", "stop_sequence", "eos"] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::replies(vec![say_ending("done", Some(reason))]);
        let session = chat.run(&llm, |_| ()).await;
        assert_eq!(session.status, SessionStatus::Finished, "{reason}");
    }
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![say_ending("done", Some("something_new"))]);
    let session = chat.run(&llm, |p| p.mode = HarnessMode::DailyDriver).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
}
