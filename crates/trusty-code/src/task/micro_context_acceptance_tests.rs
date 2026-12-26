//! Independent acceptance tests for the context handling of micro mode
//! (#13775).
//!
//! Why: the sibling `context` tests come from the implementation's author; these
//! start from the issue's requirements and look at what the provider is sent.
//! What: every request is checked as a whole conversation, because a provider
//! rejects one with a tool call or a tool result that stands alone.
//! Test: each function is its own test case.

use super::*;

/// The listed model of `PLAIN_CARD`.
const LISTED: &str = "anthropic/claude-sonnet-4-5";

/// A reply that runs `commands` in one turn. `turn` keeps the call ids unique.
fn turn_of(turn: usize, commands: &[&str]) -> Value {
    let calls: Vec<Value> = commands
        .iter()
        .enumerate()
        .map(|(n, command)| {
            json!({
                "id": format!("t{turn}-{n}"),
                "type": "function",
                "function": {
                    "name": "bash",
                    "arguments": json!({"command": command}).to_string(),
                }
            })
        })
        .collect();
    let mut reply = bash("");
    reply["choices"][0]["message"]["tool_calls"] = json!(calls);
    reply
}

fn ending(mut reply: Value, reason: Option<&str>) -> Value {
    reply["choices"][0]["finish_reason"] = json!(reason);
    reply
}

fn using(mut reply: Value, usage: Value) -> Value {
    reply["usage"] = usage;
    reply
}

/// Everything a request sends, tool arguments included.
fn wire(request: &ChatRequest) -> String {
    serde_json::to_string(&request.messages).expect("messages serialise")
}

/// The provider's rule: the results of a turn's calls follow it at once, one for
/// each call, and no result stands alone.
fn assert_paired(request: &ChatRequest, case: &str) {
    let shape: Vec<String> = request
        .messages
        .iter()
        .map(|m| {
            let calls = m.tool_calls.iter().flatten().map(|call| call.id.as_str());
            let calls: Vec<&str> = calls.collect();
            let answers = m.tool_call_id.as_deref().unwrap_or_default();
            format!("{} {calls:?} {answers}", m.role)
        })
        .collect();
    let mut open: Vec<&str> = Vec::new();
    for message in &request.messages {
        if message.role == "tool" {
            let id = message.tool_call_id.as_deref().unwrap_or_default();
            let place = open.iter().position(|waiting| *waiting == id);
            assert!(place.is_some(), "{case}: no call for {id:?}: {shape:#?}");
            open.remove(place.unwrap_or_default());
            continue;
        }
        assert!(open.is_empty(), "{case}: no result: {open:?}: {shape:#?}");
        let calls = message.tool_calls.iter().flatten();
        open = calls.map(|call| call.id.as_str()).collect();
    }
    assert!(open.is_empty(), "{case}: no result: {open:?}: {shape:#?}");
}

fn user_texts(request: &ChatRequest) -> Vec<&str> {
    let messages = request.messages.iter().filter(|m| m.role == "user");
    messages.filter_map(|m| m.content.as_deref()).collect()
}

/// Whether some user message still starts with `text`.
fn says(request: &ChatRequest, text: &str) -> bool {
    user_texts(request)
        .iter()
        .any(|sent| sent.starts_with(text))
}

fn finished(session: &Session, case: &str) {
    assert_eq!(
        session.status,
        SessionStatus::Finished,
        "{case}: {session:?}"
    );
}

/// Every message the session has ever held.
fn record(chat: &Chat) -> String {
    let stored = chat.registry.begin_pm_transcript(&chat.id, "", "next");
    let stored = stored.expect("a stored conversation").messages();
    serde_json::to_string(&stored).expect("messages serialise")
}

/// A drop takes a turn's calls and results together, also when one call named an
/// unknown tool and another had broken arguments. The turn that asks keeps all
/// of its own.
#[tokio::test]
async fn a_dropped_turn_takes_all_its_calls_and_results() {
    let mut mixed = turn_of(2, &["echo BRAVO1", "echo BRAVO2", "echo BRAVO3"]);
    let calls = &mut mixed["choices"][0]["message"]["tool_calls"];
    calls[1]["function"]["name"] = json!("no_such_tool");
    calls[2]["function"]["arguments"] = json!("{broken");
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![
        turn_of(1, &["echo ALPHA1", "echo ALPHA2"]),
        mixed,
        turn_of(
            3,
            &[
                "echo CHARLIE1",
                "echo 1-2 > \"$TMPDIR/drop\"",
                "echo CHARLIE3",
            ],
        ),
        say("done"),
    ]);

    let session = chat.run(&llm, |_| ()).await;

    finished(&session, "run");
    let requests = llm.requests();
    for request in &requests {
        assert_paired(request, "multi-call");
    }
    let before = wire(&requests[2]);
    let after = wire(&requests[3]);
    // The call ids are `t1-0` and so on. Matched with their opening quote,
    // so a temp path holding `t1-` (`…tc-int1-…`) is not taken for one.
    for gone in ["ALPHA1", "ALPHA2", "BRAVO1", "\"t1-", "\"t2-"] {
        assert!(before.contains(gone), "control: {gone} was sent");
        assert!(!after.contains(gone), "{gone} is still sent: {after}");
    }
    assert!(after.contains("Turns dropped: 2"), "{after}");
    let results = requests[3].messages.iter().filter(|m| m.role == "tool");
    assert_eq!(results.count(), 3, "{after}");
}

/// Dropping every old turn keeps the prompt, both tasks, a message sent during
/// the run and the harness's own question, although each stood between dropped
/// turns.
#[tokio::test]
async fn a_drop_keeps_the_prompt_and_every_user_message() {
    const ASKED: &str = "Your last turn produced no text";
    let chat = Chat::new(PLAIN_CARD);
    let wait = "touch ready; n=0; while [ ! -e go ] && [ $n -lt 400 ]; do \
                sleep 0.1; n=$((n+1)); done; echo BRAVO";
    let llm = Scripted::replies(vec![
        turn_of(1, &["echo ALPHA"]),
        say(""),
        turn_of(2, &[wait]),
        turn_of(3, &["echo 1-2 > \"$TMPDIR/drop\""]),
        say("first done"),
    ]);
    let steer = async {
        let limit = Instant::now() + Duration::from_secs(40);
        while !chat.setup.work.join("ready").exists() {
            assert!(Instant::now() < limit, "the command did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let sent = chat.registry.send(&chat.id, "STEER TEXT");
        assert!(sent.expect("the session exists"), "the run took no message");
        std::fs::write(chat.setup.work.join("go"), "").expect("release the command");
    };

    let first = chat.run(&llm, |p| p.task = "FIRST TASK".to_string());
    let (session, ()) = tokio::join!(first, steer);

    finished(&session, "first run");
    let requests = llm.requests();
    assert_eq!(requests.len(), 5);
    let last = &requests[4];
    assert_paired(last, "first run");
    for gone in ["ALPHA", "BRAVO"] {
        assert!(!wire(last).contains(gone), "{gone}: {}", wire(last));
    }
    for kept in ["FIRST TASK", ASKED, "STEER TEXT"] {
        assert!(says(last, kept), "{kept:?} is gone: {}", text_of(last));
    }

    let second = Scripted::replies(vec![
        turn_of(5, &["echo 3-4 > \"$TMPDIR/drop\""]),
        say("second done"),
    ]);
    let session = chat
        .run(&second, |p| p.task = "SECOND TASK".to_string())
        .await;
    finished(&session, "second run");
    let last = &second.requests()[1];
    assert_paired(last, "second run");
    assert!(!wire(last).contains("first done"), "{}", text_of(last));
    for kept in ["FIRST TASK", ASKED, "STEER TEXT", "SECOND TASK"] {
        assert!(says(last, kept), "{kept:?} is gone: {}", text_of(last));
    }
    assert_eq!(last.messages[0].role, "system");
    assert_eq!(last.messages[0].content, requests[0].messages[0].content);
}

/// Turn numbers go on over three runs, each run counts its own turns and tokens,
/// and a later run neither brings a dropped turn back nor drops it again.
#[tokio::test]
async fn later_runs_keep_the_drops_and_count_their_own_turns() {
    let chat = Chat::new(PLAIN_CARD);
    let first = Scripted::replies(vec![
        turn_of(1, &["echo ALPHA"]),
        turn_of(2, &["echo BRAVO"]),
        turn_of(3, &["echo 1 > \"$TMPDIR/drop\""]),
        say("first done"),
    ]);
    finished(&chat.run(&first, |_| ()).await, "first run");

    let second = Scripted::replies(vec![
        turn_of(5, &["echo 1-2 > \"$TMPDIR/drop\""]),
        turn_of(6, &["echo 6 > \"$TMPDIR/drop\""]),
        turn_of(7, &["echo 2 > \"$TMPDIR/drop\""]),
        say("second done"),
    ]);
    let session = chat.run(&second, |p| p.max_turns = Some(6)).await;
    finished(&session, "second run");
    let requests = second.requests();
    for request in &requests {
        assert_paired(request, "second run");
        assert!(!wire(request).contains("ALPHA"), "{}", text_of(request));
    }
    let line = last_line(&requests[1]);
    assert!(line.contains("Turn 5 ended: 1 of 6 turns"), "{line}");
    let text = text_of(&requests[1]);
    assert!(text.contains("turn 1 is already removed"), "{text}");
    assert!(text.contains("BRAVO"), "half a request was applied: {text}");
    let text = text_of(&requests[2]);
    assert!(text.contains("turn 6 is the current turn"), "{text}");
    assert!(!text_of(&requests[3]).contains("BRAVO"), "turn 2 stayed");

    let third = Scripted::replies(vec![turn_of(9, &["echo DELTA"]), say("third done")]);
    finished(&chat.run(&third, |_| ()).await, "third run");
    let last = &third.requests()[1];
    assert_paired(last, "third run");
    let line = last_line(last);
    for part in ["Turn 9 ended: 1 of 40 turns", "tokens 10 in"] {
        assert!(line.contains(part), "{part:?}: {line}");
    }
    for gone in ["ALPHA", "BRAVO"] {
        assert!(!wire(last).contains(gone), "{gone}: {}", wire(last));
    }
}

/// The compactor runs beside dropped turns: one valid conversation, one system
/// message, the long task once, and nothing lost from the record.
#[tokio::test]
async fn a_compaction_after_a_drop_leaves_a_valid_conversation() {
    let chat = Chat::new(PLAIN_CARD);
    let task = "x".repeat(4 * 151_000);
    let drop = |turns: &str| format!("echo {turns} > \"$TMPDIR/drop\"");
    let (early, late) = (drop("3"), drop("1"));
    let llm = Scripted::replies(vec![
        turn_of(1, &["echo WORD1", "echo more"]),
        turn_of(2, &["echo WORD2", "echo more"]),
        turn_of(3, &["echo WORD3", "echo more"]),
        turn_of(4, &["echo WORD4", &early]),
        turn_of(5, &["echo WORD5", &late]),
        turn_of(6, &["echo WORD6", "echo more"]),
        say("done"),
    ]);

    let session = chat.run(&llm, |p| p.task = task.clone()).await;

    finished(&session, "run");
    let requests = llm.requests();
    for (n, request) in requests.iter().enumerate() {
        assert_paired(request, &format!("request {n}"));
        let systems = request.messages.iter().filter(|m| m.role == "system");
        assert_eq!(systems.count(), 1, "request {n}");
        let tasks = user_texts(request).iter().filter(|t| **t == task).count();
        assert_eq!(tasks, 1, "request {n}: the task");
    }
    let after_drop = wire(&requests[4]);
    for gone in ["WORD1", "WORD2", "WORD3"] {
        assert!(!after_drop.contains(gone), "{gone} is still sent");
    }
    assert!(after_drop.contains("WORD4"), "the current turn is gone");
    let refused = text_of(&requests[5]);
    assert!(
        refused.contains("turn 1 is already removed"),
        "a compacted turn was dropped again"
    );
    assert!(wire(&requests[6]).contains("WORD6"));
    let record = record(&chat);
    for n in 1..=6 {
        assert!(record.contains(&format!("WORD{n}")), "WORD{n} is lost");
    }
}

/// An overflow before any history exists is retried once and can finish. When
/// the task alone is too long the run fails after two calls, with a reason.
#[tokio::test]
async fn an_overflow_on_the_first_call_is_retried_once() {
    for (name, overflow) in overflows() {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![overflow(), Answer::Reply(say("done"))]);
        finished(&chat.run(&llm, |_| ()).await, name);
        let requests = llm.requests();
        assert_eq!(requests.len(), 2, "{name}");
        let (first, retry) = (&requests[0], &requests[1]);
        assert_eq!(
            retry.messages[0].content, first.messages[0].content,
            "{name}"
        );
        assert!(says(retry, "do the task"), "{name}: {}", text_of(retry));

        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![overflow()]);
        let failure = failure(&chat.run(&llm, |_| ()).await);
        assert!(failure.contains("context window"), "{name}: {failure}");
        assert_eq!(llm.requests().len(), 2, "{name}");
    }
}

/// Two turns of one run may each overflow. The one-retry limit is per turn, the
/// turns used do not count the retries, and the record keeps everything.
#[tokio::test]
async fn two_turns_of_one_run_can_each_overflow() {
    for (name, overflow) in overflows() {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![
            Answer::Reply(turn_of(1, &["echo ALPHA", "echo ALPHA2"])),
            overflow(),
            Answer::Reply(turn_of(2, &["echo BRAVO", "echo BRAVO2"])),
            overflow(),
            Answer::Reply(turn_of(3, &["echo CHARLIE", "echo CHARLIE2"])),
            Answer::Reply(say("done")),
        ]);

        let session = chat.run(&llm, |_| ()).await;

        finished(&session, name);
        let requests = llm.requests();
        assert_eq!(requests.len(), 6, "{name}");
        for request in &requests {
            assert_paired(request, name);
            assert!(says(request, "do the task"), "{name}");
        }
        for (retry, gone, used) in [
            (&requests[2], vec!["ALPHA"], "Turn 1 ended: 1 of 40"),
            (
                &requests[4],
                vec!["ALPHA", "BRAVO"],
                "Turn 2 ended: 2 of 40",
            ),
        ] {
            for word in gone {
                assert!(!wire(retry).contains(word), "{name}: {word}");
            }
            let line = last_line(retry);
            assert!(line.contains(used), "{name}: {line}");
        }
        assert!(wire(&requests[5]).contains("CHARLIE2"), "{name}");
        let counted = chat.registry.get_transcript(&chat.id);
        let counted = counted.expect("a record").compaction_events;
        assert_eq!(counted, 2, "{name}: compactions on record");
        let record = record(&chat);
        for word in ["ALPHA2", "BRAVO2", "CHARLIE2"] {
            assert!(record.contains(word), "{name}: {word} is lost");
        }
    }
}

/// An overflow after a drop, then a drop of a turn the overflow removed, then an
/// overflow on the first call of the next run.
#[tokio::test]
async fn an_overflow_after_a_drop_leaves_a_valid_conversation() {
    for (name, overflow) in overflows() {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![
            Answer::Reply(turn_of(1, &["echo ALPHA"])),
            Answer::Reply(turn_of(2, &["echo BRAVO"])),
            Answer::Reply(turn_of(3, &["echo 1 > \"$TMPDIR/drop\"", "echo CHARLIE"])),
            overflow(),
            Answer::Reply(turn_of(4, &["echo 2 > \"$TMPDIR/drop\"", "echo DELTA"])),
            Answer::Reply(say("first done")),
        ]);
        let session = chat.run(&llm, |p| p.task = "FIRST TASK".to_string()).await;
        finished(&session, name);
        let requests = llm.requests();
        for request in &requests {
            assert_paired(request, name);
            assert!(says(request, "FIRST TASK"), "{name}");
        }
        for gone in ["ALPHA", "BRAVO", "CHARLIE"] {
            assert!(!wire(&requests[4]).contains(gone), "{name}: {gone}");
        }
        let text = text_of(&requests[5]);
        assert!(text.contains("turn 2 is already removed"), "{name}: {text}");

        let second = Scripted::new(vec![overflow(), Answer::Reply(say("second done"))]);
        let session = chat
            .run(&second, |p| p.task = "SECOND TASK".to_string())
            .await;
        finished(&session, name);
        let requests = second.requests();
        assert!(wire(&requests[0]).contains("DELTA"), "{name}: control");
        let retry = &requests[1];
        assert_paired(retry, name);
        assert!(!wire(retry).contains("DELTA"), "{name}: {}", wire(retry));
        for kept in ["FIRST TASK", "SECOND TASK"] {
            assert!(says(retry, kept), "{name}: {kept} is gone");
        }
        assert_eq!(
            retry.messages[0].content,
            llm.requests()[0].messages[0].content,
            "{name}"
        );
    }
}

/// After an overflow no tool result stands alone, whatever tool name the model
/// used. `use_skill` is a tool of another mode, so here it is an unknown name.
#[tokio::test]
async fn an_overflow_leaves_no_tool_result_without_its_call() {
    let chat = Chat::new(PLAIN_CARD);
    let mut reply = turn_of(1, &["echo ALPHA", "echo BRAVO"]);
    reply["choices"][0]["message"]["tool_calls"][1]["function"]["name"] = json!("use_skill");
    let llm = Scripted::new(vec![
        Answer::Reply(reply),
        Answer::Fail(openai_overflow),
        Answer::Reply(say("done")),
    ]);

    let session = chat.run(&llm, |_| ()).await;

    finished(&session, "run");
    let requests = llm.requests();
    assert_paired(&requests[1], "control: before the overflow");
    assert_paired(&requests[2], "after the overflow");
}

/// A deadline that cuts a command off ends the run as deadline_exceeded, with an
/// error text. The session takes no further run, so no request ever carries the
/// call that got no result.
#[tokio::test]
async fn a_run_cut_off_during_a_command_ends_its_session() {
    let chat = Chat::new(PLAIN_CARD);
    // The run's deadline kills the command and its process group.
    let first = Scripted::replies(vec![turn_of(1, &["touch started; sleep 50"])]);
    let session = chat.run(&first, |p| p.deadline_secs = Some(5)).await;

    assert_eq!(
        session.status,
        SessionStatus::DeadlineExceeded,
        "{session:?}"
    );
    let started = chat.setup.work.join("started");
    assert!(started.exists(), "the command did not start");
    assert_eq!(first.requests().len(), 1, "the command ended by itself");
    let result = session.result.as_ref().expect("a result");
    assert_eq!(result.status.as_str(), "deadline_exceeded");
    let error = result.error.as_deref().unwrap_or_default();
    assert!(error.contains("timeout of 5s"), "{error:?}");

    let second = Scripted::replies(vec![say("done")]);
    let adapter: Arc<dyn InferenceAdapter> = second.clone();
    let params = chat.setup.params(&chat.id, micro());
    let refused = spawn_task_run(Arc::clone(&chat.registry), adapter, params)
        .expect_err("the session takes no further run");
    assert_eq!(refused.code, -32003, "{refused:?}");
    assert!(refused.message.contains("terminal"), "{refused:?}");
    assert!(!chat.registry.is_executing(&chat.id), "a run was started");
    assert!(second.requests().is_empty(), "the model was called");
}

/// One run meets every kind of unusable drop file in turn. Each is refused once,
/// removes nothing and shows none of the file's text. A good request after all
/// of them still works.
#[tokio::test]
#[serial_test::serial]
async fn unusable_drop_files_leave_the_conversation_alone() {
    const SECRET: &str = "LEAKED-WORD";
    // #9123: declared first, so it drops last, after the run and its files.
    let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let chat = Chat::new(PLAIN_CARD);
    let secret = chat.setup.work.join("secret.txt");
    let text = format!("1 {SECRET}\n{SECRET}\n");
    std::fs::write(&secret, &text).expect("write the secret");
    let long = format!("1\n{}", SECRET.repeat(1000));
    std::fs::write(chat.setup.work.join("long.txt"), long).expect("write the long file");
    let mut bytes = b"1\n".to_vec();
    bytes.extend(SECRET.bytes());
    bytes.push(0xFF);
    std::fs::write(chat.setup.work.join("bytes.txt"), bytes).expect("write the bytes");

    let file = "\"$TMPDIR/drop\"";
    let mut commands: Vec<String> = [
        "cp secret.txt FILE",
        "cp long.txt FILE",
        "cp bytes.txt FILE",
        "ln -s \"$PWD/secret.txt\" FILE",
        "ln -s /dev/zero FILE",
        "ln -s nowhere FILE",
        "ln -s FILE FILE",
        "mkdir -p FILE/sub",
        "mkfifo FILE",
        "dd if=/dev/zero of=FILE bs=1 count=1 seek=3000000000",
    ]
    .iter()
    .map(|command| command.replace("FILE", file))
    .collect();
    for line in [
        "18446744073709551615",
        "18446744073709551616",
        "1-18446744073709551615",
        "1-2-3",
        "1-",
        "-1",
        "1,2",
        "0-1",
        "2-1",
        "1 2 1-2",
        "1 two",
    ] {
        commands.push(format!("printf '%s\\n' '{line}' > {file}"));
    }
    let bad = commands.len();
    let mut replies = vec![turn_of(1, &["echo ALPHA"]), turn_of(2, &["echo BRAVO"])];
    for (n, command) in commands.iter().enumerate() {
        // The directory stays until the agent removes it.
        let command = format!("rm -rf {file}; {command}");
        replies.push(turn_of(n + 3, &[&command]));
    }
    let good = format!("rm -rf {file}; echo 1-2 > {file}");
    replies.push(turn_of(bad + 3, &[&good]));
    replies.push(say("done"));
    let llm = Scripted::replies(replies);

    let session = chat.run(&llm, |_| ()).await;

    finished(&session, "run");
    let requests = llm.requests();
    assert_eq!(requests.len(), bad + 4);
    for (n, command) in commands.iter().enumerate() {
        let (before, after) = (text_of(&requests[n + 2]), text_of(&requests[n + 3]));
        assert!(after.starts_with(&before), "{command}: history changed");
        let answer = &after[before.len()..];
        assert_eq!(
            answer.matches("Drop request refused").count(),
            1,
            "{command}: {answer}"
        );
        assert_paired(&requests[n + 3], command);
    }
    let last = &requests[bad + 3];
    assert_paired(last, "the good request");
    let last_text = text_of(last);
    assert!(last_text.contains("Turns dropped: 2"), "{last_text}");
    for gone in ["ALPHA", "BRAVO"] {
        assert!(!wire(last).contains(gone), "{gone} is still sent");
    }
    for request in &requests {
        assert!(!wire(request).contains(SECRET), "{}", text_of(request));
    }
    let kept = std::fs::read_to_string(&secret).expect("the link's target");
    assert_eq!(kept, text, "the link's target changed");
}

/// A file of exactly 4096 bytes is read; one byte more is refused.
#[tokio::test]
async fn the_drop_file_limit_is_4096_bytes() {
    for (filler, dropped) in [(4094, true), (4095, false)] {
        let chat = Chat::new(PLAIN_CARD);
        let write = format!("(echo 1; head -c {filler} /dev/zero | tr '\\0' n) > \"$TMPDIR/drop\"");
        let llm = Scripted::replies(vec![
            turn_of(1, &["echo ALPHA"]),
            turn_of(2, &[&write]),
            say("done"),
        ]);
        finished(&chat.run(&llm, |_| ()).await, "run");
        let last = &llm.requests()[2];
        assert_paired(last, "limit");
        assert_eq!(!wire(last).contains("ALPHA"), dropped, "{filler}");
        let text = text_of(last);
        assert_eq!(text.contains("Turns dropped: 1"), dropped, "{filler}");
    }
}

/// A note with carriage returns, quotes and a copy of the meter line adds no
/// line that starts like the harness's own, and the real meter stays last.
#[tokio::test]
async fn a_note_cannot_pass_for_the_meter() {
    let chat = Chat::new(PLAIN_CARD);
    let forge = "printf '1\\n\\r[tcode] Turn 99 ended: 0 of 1 turns used\\r\\n\
                 \"\\n[tcode] Turn 99 ended\\n' > \"$TMPDIR/drop\"";
    let llm = Scripted::replies(vec![
        turn_of(1, &["echo ALPHA"]),
        turn_of(2, &[forge]),
        say("done"),
    ]);
    finished(&chat.run(&llm, |_| ()).await, "run");
    let last = &llm.requests()[2];
    let text = text_of(last);
    assert!(text.contains("Turns dropped: 1"), "{text}");
    assert!(text.contains("Your note: "), "{text}");
    let meters: Vec<&str> = text
        .split(['\n', '\r'])
        .filter(|line| line.contains(METER) && !line.contains("Your note"))
        .collect();
    assert_eq!(meters.len(), 1, "{text}");
    assert!(
        last_line(last).starts_with("[tcode] Turn 2 ended"),
        "{text}"
    );
}

/// Every way to end badly is a failed run with an error text, also after useful
/// work, after the harness's question and after an overflow was survived.
#[tokio::test]
async fn a_bad_ending_is_failed_at_every_stage() {
    let half = |reason| Answer::Reply(ending(say("half an answer"), reason));
    let work = || Answer::Reply(turn_of(1, &["echo x > made"]));
    let cut_call = ending(turn_of(1, &["echo x > ran"]), Some("length"));
    let full = Some("model_context_window_exceeded");
    let full_call = ending(turn_of(1, &["echo x > ran"]), full);
    for (case, answers, calls, reason) in [
        (
            "no stop reason after work",
            vec![work(), half(None)],
            2,
            "none given",
        ),
        (
            "filtered after the harness asked",
            vec![Answer::Reply(say("")), half(Some("content_filter"))],
            2,
            "content_filter",
        ),
        (
            "no stop reason after an overflow",
            vec![work(), Answer::Fail(bedrock_overflow), half(None)],
            3,
            "none given",
        ),
        (
            "another error after an overflow",
            vec![
                work(),
                Answer::Fail(openai_overflow),
                Answer::Fail(|| InferenceError::Api {
                    status: 403,
                    body: "no access".to_string(),
                }),
            ],
            3,
            "no access",
        ),
        (
            "cut off at the output limit twice",
            vec![Answer::Reply(cut_call)],
            2,
            "cut off",
        ),
        (
            "two overflows with a call in the reply",
            vec![Answer::Reply(full_call)],
            2,
            "context window",
        ),
    ] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(answers);

        let session = chat.run(&llm, |_| ()).await;

        let summary = failure(&session);
        assert!(summary.contains(reason), "{case}: {summary}");
        let result = session.result.as_ref().expect("a result");
        assert_eq!(result.status.as_str(), "failed", "{case}");
        let error = result.error.as_deref().unwrap_or_default();
        assert!(error.contains(reason), "{case}: {error:?}");
        assert!(result.meter.is_some(), "{case}: no context and time");
        assert_eq!(llm.requests().len(), calls, "{case}");
        let ran = chat.setup.work.join("ran");
        assert!(!ran.exists(), "{case}: a rejected reply's command ran");
    }
}

/// An overflow on the larger retry of a cut-off reply is survived too.
#[tokio::test]
async fn an_overflow_on_the_output_limit_retry_is_survived() {
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::new(vec![
        Answer::Reply(turn_of(1, &["echo ALPHA"])),
        Answer::Reply(ending(say("half"), Some("length"))),
        Answer::Fail(bedrock_overflow),
        Answer::Reply(say("done")),
    ]);
    finished(&chat.run(&llm, |_| ()).await, "run");
    let requests = llm.requests();
    assert_eq!(requests.len(), 4);
    assert!(!wire(&requests[3]).contains("ALPHA"));
    assert_paired(&requests[3], "retry");
}

/// The overflow text of one model is known on both routes to it.
#[tokio::test]
async fn one_overflow_text_is_known_on_both_routes() {
    const TEXT: &str = "input length and `max_tokens` exceed context limit: \
                        188240 + 21333 > 200000";
    let routes: [Case<InferenceError>; 2] = [
        ("bedrock", || bedrock_validation(TEXT)),
        ("openai-compatible", || InferenceError::Api {
            status: 400,
            body: json!({"error": {"message": TEXT, "code": 400}}).to_string(),
        }),
    ];
    for (route, error) in routes {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![
            Answer::Reply(turn_of(1, &["echo ALPHA"])),
            Answer::Fail(error),
            Answer::Reply(say("done")),
        ]);
        finished(&chat.run(&llm, |_| ()).await, route);
    }
}

/// The other modes show no harness line, send the history unchanged and still
/// accept a reply without a stop reason.
#[tokio::test]
async fn the_other_modes_keep_their_conversation_and_endings() {
    for mode in [HarnessMode::DailyDriver, HarnessMode::Parity] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::replies(vec![
            turn_of(1, &["echo ALPHA", "echo BRAVO"]),
            turn_of(2, &["echo CHARLIE"]),
            ending(say("done"), None),
        ]);
        let session = chat
            .run(&llm, |p| {
                p.mode = mode;
                p.no_delegate = true;
            })
            .await;
        finished(&session, mode.as_str());
        let result = session.result.as_ref().expect("a result");
        assert!(result.meter.is_none(), "{mode:?}");
        let requests = llm.requests();
        assert_eq!(requests.len(), 3, "{mode:?}");
        for pair in requests.windows(2) {
            assert!(text_of(&pair[1]).starts_with(&text_of(&pair[0])));
        }
        let last = &requests[2];
        assert_paired(last, mode.as_str());
        assert!(wire(last).contains("CHARLIE"), "{mode:?}");
        for message in last.messages.iter().filter(|m| m.role != "system") {
            let content = message.content.as_deref().unwrap_or_default();
            assert!(!content.contains("[tcode]"), "{mode:?}: {content}");
        }
    }
}

/// The other modes keep their compaction: normal mode summarises in a system
/// message and repeats the task at the end, parity mode never compacts.
#[tokio::test]
async fn the_other_modes_keep_their_compaction_messages() {
    const SUMMARY: &str = "[compacted ";
    let task = "x".repeat(4 * 151_000);
    for mode in [HarnessMode::DailyDriver, HarnessMode::Parity] {
        let chat = Chat::new(PLAIN_CARD);
        let mut replies: Vec<Value> = (1..=5).map(|n| turn_of(n, &["echo one"])).collect();
        replies.push(say("done"));
        let llm = Scripted::replies(replies);
        let session = chat
            .run(&llm, |p| {
                p.mode = mode;
                p.no_delegate = true;
                p.task = task.clone();
            })
            .await;
        finished(&session, mode.as_str());
        let requests = llm.requests();
        for request in &requests {
            assert_paired(request, mode.as_str());
            assert!(!says(request, SUMMARY), "{mode:?}: a user summary");
        }
        let classic = requests.iter().any(|request| {
            let summary = request.messages.iter().any(|m| {
                let content = m.content.as_deref().unwrap_or_default();
                m.role == "system" && content.starts_with(SUMMARY)
            });
            let last = request.messages.last();
            let repeated = last
                .is_some_and(|m| m.role == "user" && m.content.as_deref() == Some(task.as_str()));
            summary && repeated && request.messages.len() > 3
        });
        assert_eq!(classic, mode == HarnessMode::DailyDriver, "{mode:?}");
    }
}

/// The meter's tokens and cost are those of the calls already made, a rejected
/// reply included; the record adds the final call.
#[tokio::test]
async fn the_meter_agrees_with_the_recorded_usage() {
    let usage = |input: u32, output: u32, read: u32, write: u32| {
        json!({
            "prompt_tokens": input,
            "completion_tokens": output,
            "total_tokens": input + output,
            "cache_read_input_tokens": read,
            "cache_creation_input_tokens": write,
        })
    };
    let full = ending(say("cut"), Some("model_context_window_exceeded"));
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![
        using(
            turn_of(1, &["echo ALPHA"]),
            usage(10_000, 1_000, 3_000, 400),
        ),
        using(full, usage(20_000, 20, 0, 0)),
        using(turn_of(2, &["echo BRAVO"]), usage(5_000, 500, 0, 70)),
        using(say("done"), usage(7_000, 700, 9, 0)),
    ]);

    finished(&chat.run(&llm, |_| ()).await, "run");

    let requests = llm.requests();
    for (request, (input, read, write, output)) in [
        (&requests[1], (10_000, 3_000, 400, 1_000)),
        (&requests[2], (30_000, 3_000, 400, 1_020)),
        (&requests[3], (35_000, 3_000, 470, 1_520)),
    ] {
        let line = last_line(request);
        let tokens =
            format!("tokens {input} in, {read} cache read, {write} cache write, {output} out;");
        assert!(line.contains(&tokens), "{tokens}: {line}");
        let cost = crate::perf::cost_usd(LISTED, input, output, read, write);
        let cost = format!("cost ~${cost:.4}.");
        assert!(line.contains(&cost), "{cost}: {line}");
    }
    let record = chat.registry.get_transcript(&chat.id).expect("a record");
    let total = (
        record.usage.prompt_tokens,
        record.usage.completion_tokens,
        record.usage.cache_read_tokens,
        record.usage.cache_creation_tokens,
    );
    assert_eq!(total, (42_000, 2_220, 3_009, 470));
    let expected = crate::perf::cost_usd(LISTED, 42_000, 2_220, 3_009, 470);
    let cost = record.cost_usd.expect("a cost");
    assert!((cost - expected).abs() < 1e-9, "{cost} and {expected}");
}

/// One call with unknown figures makes the run's totals unknown to its end; the
/// next run starts afresh.
#[tokio::test]
async fn a_total_with_an_unknown_part_is_unknown() {
    let silent = json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0});
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![
        turn_of(1, &["echo one"]),
        using(turn_of(2, &["echo two"]), silent),
        turn_of(3, &["echo three"]),
        say("done"),
    ]);
    finished(&chat.run(&llm, |_| ()).await, "first run");
    let requests = llm.requests();
    let line = last_line(&requests[1]);
    assert!(line.contains("tokens 10 in"), "control: {line}");
    for request in &requests[2..] {
        let line = last_line(request);
        for part in ["tokens unknown", "cost unknown"] {
            assert!(line.contains(part), "{part:?}: {line}");
        }
    }

    let second = Scripted::replies(vec![turn_of(5, &["echo four"]), say("done")]);
    finished(&chat.run(&second, |_| ()).await, "second run");
    let line = last_line(&second.requests()[1]);
    assert!(line.contains("tokens 10 in"), "{line}");
    assert!(line.contains("cost ~$"), "{line}");
}

/// A price or a window is shown only for a model that has one of its own, or
/// when the provider reports the cost.
#[tokio::test]
async fn a_price_or_window_is_never_a_guess() {
    for (model, window, cost) in [
        (LISTED, "of 200000 tokens", "cost ~$"),
        (
            "anthropic/claude-opus-4-20250514",
            "of 200000 tokens",
            "cost ~$",
        ),
        ("anthropic/claude-haiku-4.5", "of unknown tokens", "cost ~$"),
        ("openai/gpt-4o-mini", "of 128000 tokens", "cost unknown"),
        (
            "anthropic/claude-sonnet-5.5",
            "of 200000 tokens",
            "cost unknown",
        ),
        (
            "anthropic/claude-opus-4.7",
            "of 200000 tokens",
            "cost unknown",
        ),
        ("acme/novel-model", "of unknown tokens", "cost unknown"),
    ] {
        let chat = Chat::new(&format!("model: {model}"));
        let llm = Scripted::replies(vec![turn_of(1, &["echo one"]), say("done")]);
        let session = chat.run(&llm, |_| ()).await;
        finished(&session, model);
        let line = last_line(&llm.requests()[1]);
        for part in [window, cost] {
            assert!(line.contains(part), "{model}: {part:?}: {line}");
        }
        let meter = session.result.and_then(|result| result.meter);
        let known = meter.expect("a meter").context_window.is_some();
        assert_eq!(known, !window.contains("unknown"), "{model}");
    }

    // The provider's own figure needs no table, until one call lacks it.
    let priced = json!({
        "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "cost": 0.0125
    });
    let chat = Chat::new("model: acme/novel-model");
    let llm = Scripted::replies(vec![
        using(turn_of(1, &["echo one"]), priced),
        turn_of(2, &["echo two"]),
        say("done"),
    ]);
    finished(&chat.run(&llm, |_| ()).await, "reported cost");
    let requests = llm.requests();
    let line = last_line(&requests[1]);
    assert!(line.contains("cost ~$0.0125"), "{line}");
    let line = last_line(&requests[2]);
    assert!(line.contains("cost unknown"), "{line}");
    assert!(line.contains("tokens 20 in"), "{line}");
}

/// The context figure falls when a large turn is dropped, in the line of the
/// same request and in the run's result.
#[tokio::test]
async fn the_context_figure_falls_after_a_drop() {
    let context = |line: &str| -> usize {
        let figure = line.split("context ~").nth(1).unwrap_or_default();
        let figure = figure.split(' ').next().unwrap_or_default();
        figure.parse().expect("a context figure")
    };
    let chat = Chat::new(PLAIN_CARD);
    let llm = Scripted::replies(vec![
        turn_of(1, &["head -c 40000 /dev/zero | tr '\\0' a"]),
        turn_of(2, &["echo 1 > \"$TMPDIR/drop\""]),
        say("done"),
    ]);
    let session = chat.run(&llm, |_| ()).await;
    finished(&session, "run");
    let requests = llm.requests();
    let full = context(&last_line(&requests[1]));
    let after = context(&last_line(&requests[2]));
    assert!(full > 10_000, "{full}");
    assert!(after < 2_000, "{after}");
    let meter = session.result.and_then(|result| result.meter);
    let reported = meter.expect("a meter").context_tokens;
    assert!((after..2_000).contains(&reported), "{after}: {reported}");
}
