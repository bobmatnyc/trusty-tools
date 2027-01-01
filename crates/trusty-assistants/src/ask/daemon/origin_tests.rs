//! Which entry point a yes came through, over a real daemon socket (#12453).
//!
//! Why: a question sent through the MCP chat tool reached the daemon exactly
//! as `ta ask` did, so its "yes" counted as the owner's and granted a pending
//! write action. Only an owner channel may grant; a request with no origin
//! (an older client, the console route) or an origin this build does not
//! know grants nothing.
//! What: each test proposes a send-mail action in an owner turn of the
//! instance's plain thread, serves a daemon whose scripted model tries the
//! action the way a write tool does ([`permission`] on the turn the engine
//! set), sends one raw request line and reads what the gate decided.
//! #12951 AC4: every gate case runs on both paths, the per-instance daemon
//! and the Assistant Runner ([`Via`]), and must decide the same.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{factory, own_uid, raw_ask, serve, short_dir};
use crate::ask::approval::{ApprovalCtx, AskTurn, permission, propose};
use crate::ask::daemon::instance_socket_in;
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::tests::chat_owner_presence_tests::{FakeTouchId, install};
use crate::ask::tests::{Scripted, empty_servers, instance, text};
use crate::assistants::AssistantHome;
use crate::handoff::architect::ask_thread_id;
use crate::runner::log::InstanceLog;
use crate::runner::tests::{Hosted, instance_at};

/// Which host serves the socket (#12951 AC4).
#[derive(Debug, Clone, Copy)]
enum Via {
    /// `ta ask-daemon`'s serve, one instance per process.
    Daemon,
    /// The Assistant Runner hosting the instance.
    Runner,
}

/// Both hosts, in the order each gate case runs on them.
const VIAS: [Via; 2] = [Via::Daemon, Via::Runner];

/// The account the action is proposed on.
const ACCOUNT: &str = "ada@example.com";
/// The owner's message that asked for the draft.
const DRAFT_ASK: &str = "Email bob about lunch";

/// Propose one send-mail action in an owner turn of `home`'s plain thread
/// and log that finished turn, as the engine does; the id and payload.
fn pending_mail(home: &AssistantHome) -> (String, Value) {
    let ctx = ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        turn: engine_turn(&ask_thread_id(home.id()), Some(DRAFT_ASK)),
        account: ACCOUNT.to_string(),
    };
    let payload = json!({"to": ["bob@example.com"], "subject": "Lunch", "body": "Noon?"});
    let id = propose(&ctx, SEND_MAIL_KIND, &payload)
        .expect("proposed")
        .id;
    log_owner_turn(home.path(), None, DRAFT_ASK, "Reply yes to send it.");
    (id, payload)
}

/// Send each of `lines` to a fresh daemon over a home holding one pending
/// action. The model tries that action once per ask, as a write tool does
/// with the id; returns each reply and each gate result (`Ok` means the
/// action would have run).
async fn gate_for(lines: &[Value], via: Via) -> (Vec<Value>, Vec<Result<(), String>>) {
    let (replies, decided, _, _) = gate_and_prompts(lines, via).await;
    (replies, decided)
}

/// [`gate_for`], with a fake presence installed for the home (#12975): also
/// returns every prompt it was asked to show, and #14811 the turn log after
/// the run.
async fn gate_and_prompts(lines: &[Value], via: Via) -> GateRun {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let (id, payload) = pending_mail(&home);
    let decided = Arc::new(Mutex::new(Vec::new()));
    let (hook_home, hook_decided) = (home.clone(), Arc::clone(&decided));
    let replies = lines.iter().map(|_| text("hi")).collect();
    let llm = Arc::new(Scripted::new(replies).on_call(move || {
        let ctx = ApprovalCtx {
            home: hook_home.path().to_path_buf(),
            instance: hook_home.id().as_str().to_string(),
            turn: AskTurn::current_or(ask_thread_id(hook_home.id())),
            account: ACCOUNT.to_string(),
        };
        let result = permission(&ctx, SEND_MAIL_KIND, &id, &payload)
            .map(drop)
            .map_err(|e| e.to_string());
        hook_decided.lock().expect("lock").push(result);
    }));
    let replies = ask_over_socket(&tmp, &home, &llm, lines, via).await;
    let decided = decided.lock().expect("lock").clone();
    let logged = crate::ask::TurnLog::for_home(&home)
        .read()
        .expect("the turn log");
    (replies, decided, fake.asked(), logged)
}

/// Each reply, each gate result, every presence prompt and the turn log of
/// one run.
type GateRun = (
    Vec<Value>,
    Vec<Result<(), String>>,
    Vec<String>,
    Vec<crate::ask::TurnRecord>,
);

/// Serve `home` with `llm` on `via`, send each of `lines` on its own
/// connection, stop the host and return each reply.
async fn ask_over_socket(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    llm: &Arc<Scripted>,
    lines: &[Value],
    via: Via,
) -> Vec<Value> {
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let factory = factory(home, llm, empty_servers(tmp));
    let (mut daemon, mut runner) = (None, None);
    match via {
        Via::Daemon => daemon = Some(serve(&socket, factory, own_uid(), None).await),
        Via::Runner => {
            let hosted = instance_at("izzie", socket.clone(), factory, InstanceLog::stderr());
            runner = Some(Hosted::start(vec![hosted], crate::runner::Backoff::DEFAULT).await);
        }
    }
    let mut replies = Vec::new();
    for line in lines {
        replies.push(raw_ask(&socket, &format!("{line}\n")).await);
    }
    if let Some(running) = daemon {
        running.finish().await;
    }
    if let Some(hosted) = runner {
        hosted.finish().await;
    }
    replies
}

/// Every reply is an answer and every gate call refused the action.
fn assert_all_refused(replies: &[Value], decided: &[Result<(), String>], case: &str) {
    for reply in replies {
        assert_eq!(reply["answer"], "hi", "{case}: {reply}");
    }
    assert_eq!(decided.len(), replies.len(), "{case}: {decided:?}");
    for result in decided {
        assert!(result.is_err(), "{case}: the action ran: {decided:?}");
        // The fix's refusal, not some other one.
        let refused = result.as_ref().err().map_or("", String::as_str);
        assert!(refused.contains("owner's channel"), "{case}: {refused}");
    }
}

/// The hole (#12453): an MCP-origin "yes" for a pending action is refused,
/// and so is a later MCP turn, after that "yes" is in the turn log.
#[tokio::test]
async fn an_mcp_origin_yes_never_grants_a_pending_action() {
    for via in VIAS {
        let (replies, decided) = gate_for(
            &[
                json!({"protocol": 1, "question": "yes", "origin": "mcp"}),
                json!({"protocol": 1, "question": "Send it now.", "origin": "mcp"}),
            ],
            via,
        )
        .await;
        assert_all_refused(&replies, &decided, &format!("mcp {via:?}"));
    }
}

/// The owner's channel still grants: a CLI-origin "yes" runs the action.
/// #12975 criterion 16: a typed `cli` yes shows no presence prompt.
#[tokio::test]
async fn a_cli_origin_yes_grants_the_pending_action() {
    for via in VIAS {
        let line = json!({"protocol": 1, "question": "yes", "origin": "cli"});
        let (replies, decided, prompts, _) = gate_and_prompts(&[line], via).await;
        assert_eq!(replies[0]["answer"], "hi", "{via:?}: {}", replies[0]);
        assert_eq!(decided, [Ok(())], "{via:?}");
        assert!(prompts.is_empty(), "{via:?}: {prompts:?}");
    }
}

/// Fail closed: no origin (an older client) and an origin this build does
/// not know are both answered, and neither grants.
#[tokio::test]
async fn a_yes_with_no_origin_or_an_unknown_origin_never_grants() {
    for (case, line) in [
        ("absent", json!({"protocol": 1, "question": "yes"})),
        (
            "unknown",
            json!({"protocol": 1, "question": "yes", "origin": "satellite"}),
        ),
        // #13140: the console's non-owner origin grants nothing either.
        (
            "chat",
            json!({"protocol": 1, "question": "yes", "origin": "chat"}),
        ),
    ] {
        for via in VIAS {
            let (replies, decided) = gate_for(std::slice::from_ref(&line), via).await;
            assert_all_refused(&replies, &decided, &format!("{case} {via:?}"));
        }
    }
}

/// The console's `POST /api/console/assistants/{id}/ask` without a
/// `thread_key` sends exactly `{"protocol":1,"question":…,"origin":"chat"}`
/// for a non-owner ask (#13140; pinned in trusty-console
/// `tests/assistants_ask.rs`) into the instance's plain thread, the thread
/// `ta ask` uses. Any loopback or tailnet caller can send it, so its "yes"
/// grants nothing.
#[tokio::test]
async fn a_console_yes_without_a_thread_key_never_grants() {
    for via in VIAS {
        let line = json!({"protocol": 1, "question": "yes", "origin": "chat"});
        let (replies, decided) = gate_for(&[line], via).await;
        assert_all_refused(&replies, &decided, &format!("console {via:?}"));
    }
}

/// The origin rides in the request at any protocol and is omitted when
/// `None`; a request with no origin, or one this build does not know, still
/// parses, so the ask is answered and only the gate refuses it.
#[test]
fn the_origin_travels_on_the_wire_and_an_unknown_one_still_parses() {
    use crate::ask::AskKind;
    use crate::ask::AskOrigin::{Chat, Cli, Mcp, Plan, Unknown};
    use crate::ask::daemon::AskRequest;
    use crate::ask::daemon::client::thread_request_line;

    // #13140: `chat` is the console's non-owner origin.
    for (origin, wire) in [(Cli, "cli"), (Mcp, "mcp"), (Plan, "plan"), (Chat, "chat")] {
        let (line, sent) =
            thread_request_line("q", None, AskKind::Ask, None, Some(origin)).expect("request line");
        let value: Value = serde_json::from_str(&line).expect("json");
        assert_eq!((value["origin"].clone(), sent), (json!(wire), 1), "{line}");
    }
    let (line, _) = thread_request_line("q", None, AskKind::Ask, None, None).expect("request line");
    assert_eq!(line, "{\"protocol\":1,\"question\":\"q\"}\n");
    let old: AskRequest =
        serde_json::from_str(r#"{"protocol":1,"question":"q"}"#).expect("old shape");
    assert_eq!(old.origin, None);
    let unknown: AskRequest =
        serde_json::from_str(r#"{"protocol":1,"question":"q","origin":"satellite"}"#)
            .expect("unknown origin");
    assert_eq!(unknown.origin, Some(Unknown));
}

/// #12800: a check turn goes at version 8, which a daemon that would run it
/// with its read-only tools refuses; this daemon runs it, with no tool.
#[tokio::test]
async fn a_check_turn_is_refused_by_an_older_daemon() {
    use crate::ask::AskKind;
    use crate::ask::AskOrigin::Check;
    use crate::ask::daemon::client::thread_request_line;
    use crate::ask::daemon::{CHECK_PROTOCOL_VERSION, OWNER_PROTOCOL_VERSION};
    use crate::ask::{Origin, ThreadRef};

    let thread = ThreadRef {
        origin: Origin::Event,
        key: "plan_abc@1".to_string(),
    };
    let (line, sent) = thread_request_line("q", None, AskKind::Ask, Some(&thread), Some(Check))
        .expect("request line");
    let value: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(sent, CHECK_PROTOCOL_VERSION);
    assert_eq!(
        (value["protocol"].clone(), value["origin"].clone()),
        (json!(8), json!("check"))
    );
    // The daemon before #12800 answers 1 to 5 and refuses the rest.
    assert!(!(1..=OWNER_PROTOCOL_VERSION).contains(&sent));

    for via in VIAS {
        let seen = seen_for(&value, via).await;
        assert_eq!(seen.reply["answer"], "hi", "{:?}", seen.reply);
        assert!(seen.tools.is_empty(), "{:?}", seen.tools);
    }
    // #14811: 9 is the spoken protocol now; the first one this daemon lacks is 10.
    let mut unknown = value.clone();
    unknown["protocol"] = json!(10);
    let seen = seen_for(&unknown, Via::Daemon).await;
    assert_eq!(seen.reply["kind"], "protocol_mismatch", "{:?}", seen.reply);
}

/// #13140 AC4: a daemon built before `chat` existed still answers a console
/// ask that names it. Its enum, without the variant, reads `"chat"` as its
/// catch-all `unknown`, which is not an owner channel.
#[test]
fn an_older_build_reads_a_chat_origin_as_unknown() {
    /// `AskOrigin` as it was before #13140.
    #[derive(Debug, PartialEq, Eq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OlderOrigin {
        Cli,
        Mcp,
        Plan,
        Event,
        #[serde(other)]
        Unknown,
    }
    let read: OlderOrigin = serde_json::from_str("\"chat\"").expect("chat parses");
    assert_eq!(read, OlderOrigin::Unknown);
    for (wire, known) in [
        ("\"cli\"", OlderOrigin::Cli),
        ("\"mcp\"", OlderOrigin::Mcp),
        ("\"plan\"", OlderOrigin::Plan),
        ("\"event\"", OlderOrigin::Event),
    ] {
        assert_eq!(
            serde_json::from_str::<OlderOrigin>(wire).expect(wire),
            known
        );
    }
    let parsed: crate::ask::daemon::AskRequest =
        serde_json::from_str(r#"{"protocol":1,"question":"q","origin":"chat"}"#)
            .expect("chat origin");
    assert_eq!(parsed.origin, Some(crate::ask::AskOrigin::Chat));
}

/// What one raw request line reached: the host's reply, the turn the engine
/// set around the model call (`None` when the model never ran) and the
/// sorted names of the tools the model was offered.
struct Seen {
    reply: Value,
    turn: Option<AskTurn>,
    tools: Vec<String>,
}

/// Send `line` to a fresh host on `via` over a fresh instance home, and
/// record what the engine's turn and the model saw.
async fn seen_for(line: &Value, via: Via) -> Seen {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let seen_turn = Arc::new(Mutex::new(None::<AskTurn>));
    let (hook_home, hook_turn) = (home.clone(), Arc::clone(&seen_turn));
    let llm = Arc::new(Scripted::new(vec![text("hi")]).on_call(move || {
        let turn = AskTurn::current_or(ask_thread_id(hook_home.id()));
        *hook_turn.lock().expect("lock") = Some(turn);
    }));
    let mut replies = ask_over_socket(&tmp, &home, &llm, std::slice::from_ref(line), via).await;
    let mut tools: Vec<String> = llm
        .requests()
        .first()
        .map(|request| {
            request
                .tools
                .iter()
                .flatten()
                .map(|tool| tool.function.name.clone())
                .collect()
        })
        .unwrap_or_default();
    tools.sort();
    let turn = seen_turn.lock().expect("lock").clone();
    Seen {
        reply: replies.remove(0),
        turn,
        tools,
    }
}

/// The wire name of `turn`'s origin (`null` for none).
fn origin_of(turn: &AskTurn) -> Value {
    serde_json::to_value(turn.origin()).expect("origin")
}

/// The owner request the console sends for its verified owner, at `protocol`.
fn owner_line(protocol: u32) -> Value {
    json!({"protocol": protocol, "question": "hi", "origin": "chat", "owner_channel": true})
}

// #12975: guard for plan section 3, a flag below protocol 5 fails closed.
/// `origin: chat` plus `owner_channel: true` sent at protocol 4 is still a
/// plain `chat` ask: off the owner channel and offered no write tool.
#[tokio::test]
async fn the_owner_flag_below_protocol_5_stays_chat_and_read_only() {
    use crate::ask::SAVE_MARKDOWN_TOOL_NAME;

    for via in VIAS {
        let owner = seen_for(&owner_line(4), via).await;
        assert_eq!(owner.reply["answer"], "hi", "{via:?}: {}", owner.reply);
        let turn = owner.turn.expect("the model ran inside the engine's turn");
        assert!(!turn.owner_channel(), "{via:?}: {turn:?}");
        assert_eq!(origin_of(&turn), json!("chat"), "{via:?}: {turn:?}");
        assert!(
            !owner.tools.iter().any(|t| t == SAVE_MARKDOWN_TOOL_NAME),
            "{via:?}: a protocol 4 owner request is offered a write tool: {:?}",
            owner.tools
        );
    }
}

// #12975: 2b criterion 1, the console's verified-owner request shape.
/// The same owner request sent at protocol 5 is accepted, runs as the
/// internal `chat_owner` origin on the owner channel, and is offered
/// exactly the tools a `cli` turn is offered (the full scope).
#[tokio::test]
async fn chat_owner_request_at_protocol_5_is_accepted() {
    for via in VIAS {
        let owner = seen_for(&owner_line(5), via).await;
        assert_eq!(owner.reply["answer"], "hi", "{via:?}: {}", owner.reply);
        let turn = owner.turn.expect("the model ran inside the engine's turn");
        assert!(
            turn.from_engine() && turn.owner_channel(),
            "{via:?}: the turn is on the owner channel: {turn:?}"
        );
        assert_eq!(origin_of(&turn), json!("chat_owner"), "{via:?}: {turn:?}");
        let cli_line = json!({"protocol": 1, "question": "hi", "origin": "cli"});
        let cli = seen_for(&cli_line, via).await;
        assert!(
            !cli.tools.is_empty(),
            "{via:?}: a cli turn is offered tools"
        );
        assert_eq!(owner.tools, cli.tools, "{via:?}: the full scope");
    }
}

// #12975: 2b criterion 2, only `chat` with the flag at protocol 5 maps.
/// The flag with any other origin, with no origin, below protocol 5 or set
/// to `false` changes nothing: the turn's origin is the one the request
/// names.
#[test]
fn the_owner_flag_on_any_other_origin_is_ignored() {
    use crate::ask::AskOrigin::{Chat, Cli, Event, Mcp, Plan, Unknown};
    use crate::ask::daemon::AskRequest;

    for (wire, origin) in [
        ("cli", Some(Cli)),
        ("mcp", Some(Mcp)),
        ("plan", Some(Plan)),
        ("event", Some(Event)),
        ("moon", Some(Unknown)),
    ] {
        let line = json!({"protocol": 5, "question": "q", "origin": wire, "owner_channel": true});
        let request: AskRequest = serde_json::from_value(line).expect(wire);
        assert_eq!(request.channel_origin(), origin, "{wire}");
    }
    let none = json!({"protocol": 5, "question": "q", "owner_channel": true});
    let request: AskRequest = serde_json::from_value(none).expect("no origin");
    assert_eq!(request.channel_origin(), None);
    for line in [
        json!({"protocol": 4, "question": "q", "origin": "chat", "owner_channel": true}),
        json!({"protocol": 5, "question": "q", "origin": "chat", "owner_channel": false}),
        json!({"protocol": 5, "question": "q", "origin": "chat"}),
    ] {
        let request: AskRequest = serde_json::from_value(line.clone()).expect("chat");
        assert_eq!(request.channel_origin(), Some(Chat), "{line}");
    }
}

// #12975: 2b criterion 3, a `chat` yes without the flag stays read-only.
/// A `chat` yes at protocol 5 without the flag, or with it `false`, is
/// answered and grants nothing.
#[tokio::test]
async fn a_chat_yes_without_the_flag_grants_nothing() {
    let bare = json!({"protocol": 5, "question": "yes", "origin": "chat"});
    let mut unset = bare.clone();
    unset["owner_channel"] = json!(false);
    for via in VIAS {
        let (replies, decided) = gate_for(&[bare.clone(), unset.clone()], via).await;
        assert_all_refused(&replies, &decided, &format!("chat {via:?}"));
    }
}

// #12975: 2b criterion 4, `chat_owner` is internal: never from the wire.
/// `chat_owner` in a request reads as `unknown`, with the flag or without,
/// and grants nothing; the same string in a turn-log line reads back as the
/// owner-chat origin and is written back unchanged.
#[tokio::test]
async fn chat_owner_never_parses_from_the_wire_but_round_trips_in_the_log() {
    use crate::ask::daemon::AskRequest;
    use crate::ask::{AskOrigin, TurnLog, TurnRecord};

    for line in [
        r#"{"protocol":1,"question":"q","origin":"chat_owner"}"#,
        r#"{"protocol":5,"question":"q","origin":"chat_owner","owner_channel":true}"#,
    ] {
        let parsed: AskRequest = serde_json::from_str(line).expect(line);
        assert_eq!(parsed.origin, Some(AskOrigin::Unknown), "{line}");
        assert_eq!(parsed.channel_origin(), Some(AskOrigin::Unknown), "{line}");
    }
    let bare = json!({"protocol": 1, "question": "yes", "origin": "chat_owner"});
    let mut flagged = bare.clone();
    flagged["protocol"] = json!(5);
    flagged["owner_channel"] = json!(true);
    for via in VIAS {
        let (replies, decided) = gate_for(&[bare.clone(), flagged.clone()], via).await;
        assert_all_refused(&replies, &decided, &format!("chat_owner {via:?}"));
    }

    // The enum itself keeps its serde name, so the turn log can carry it.
    let read: AskOrigin = serde_json::from_str("\"chat_owner\"").expect("chat_owner");
    assert_eq!(read, AskOrigin::ChatOwner);
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::in_stores(tmp.path());
    let mut line = serde_json::to_value(TurnRecord::now("q", "a")).expect("record");
    line["origin"] = json!("chat_owner");
    std::fs::write(log.path(), format!("{line}\n")).expect("write the log line");
    let records = log.read().expect("a chat_owner line reads");
    assert_eq!(records[0].origin, Some(AskOrigin::ChatOwner));
    log.append(&records[0]).expect("append the read record");
    let written = std::fs::read_to_string(log.path()).expect("read the log");
    assert_eq!(
        written.matches("\"origin\":\"chat_owner\"").count(),
        2,
        "{written}"
    );
}

/// #14459: a shortcut's result carries the shortcut's output, so no origin or
/// flag puts its turn on the owner's channel.
#[test]
fn a_shortcut_result_is_never_an_owner_turn() {
    use crate::ask::daemon::AskRequest;

    for origin in ["cli", "mcp", "plan", "chat"] {
        let line = json!({"protocol": 5, "question": "q", "kind": "shortcut_result",
            "origin": origin, "owner_channel": true});
        let request: AskRequest = serde_json::from_value(line).expect(origin);
        assert_eq!(
            request.channel_origin(),
            Some(crate::ask::AskOrigin::Chat),
            "{origin}"
        );
    }
}

/// #14459: a kind a daemon does not know is refused, never run as a plain ask.
/// An older daemon refuses `shortcut_result` this way.
#[test]
fn an_unknown_kind_is_refused() {
    let line = json!({"protocol": 2, "question": "q", "kind": "not_a_kind"});
    assert!(serde_json::from_value::<crate::ask::daemon::AskRequest>(line).is_err());
}

/// The window's spoken request (#14811): `chat`, the owner flag and the
/// marker, at `protocol`.
fn spoken_line(protocol: u32, question: &str) -> Value {
    json!({"protocol": protocol, "question": question, "origin": "chat",
        "owner_channel": true, "spoken": true})
}

/// #14811: `spoken: true` makes the turn `chat` for every origin, flag and
/// protocol, even one below 9, since it only removes rights. `spoken: false`
/// or absent changes nothing, so the owner flag still maps at 5 and above.
#[test]
fn a_spoken_turn_runs_as_chat_at_every_protocol_and_origin() {
    use crate::ask::AskOrigin::{Chat, ChatOwner, Cli};
    use crate::ask::daemon::AskRequest;

    for protocol in [1, 2, 3, 4, 5, 7, 8, 9] {
        for origin in [
            json!("cli"),
            json!("mcp"),
            json!("plan"),
            json!("event"),
            json!("chat"),
            json!("moon"),
            Value::Null,
        ] {
            for flag in [json!(true), json!(false), Value::Null] {
                let mut line = json!({"protocol": protocol, "question": "q", "spoken": true});
                if !origin.is_null() {
                    line["origin"] = origin.clone();
                }
                if !flag.is_null() {
                    line["owner_channel"] = flag.clone();
                }
                let request: AskRequest = serde_json::from_value(line.clone()).expect("parses");
                assert_eq!(request.channel_origin(), Some(Chat), "{line}");
            }
        }
    }
    // The other direction: an unmarked or `false` request keeps its origin.
    for spoken in [json!(false), Value::Null] {
        let mut owner = json!({"protocol": 9, "question": "q", "origin": "chat",
            "owner_channel": true});
        let mut cli = json!({"protocol": 1, "question": "q", "origin": "cli"});
        if !spoken.is_null() {
            owner["spoken"] = spoken.clone();
            cli["spoken"] = spoken.clone();
        }
        let owner: AskRequest = serde_json::from_value(owner).expect("owner");
        assert_eq!(owner.channel_origin(), Some(ChatOwner), "{spoken}");
        let cli: AskRequest = serde_json::from_value(cli).expect("cli");
        assert_eq!(cli.channel_origin(), Some(Cli), "{spoken}");
    }
}

/// #14811: a spoken request at protocol 9 is answered, as `chat` and off the
/// owner channel, with no write tool; 10 is still refused.
#[tokio::test]
async fn a_spoken_request_at_protocol_9_is_accepted() {
    use crate::ask::SAVE_MARKDOWN_TOOL_NAME;
    use crate::ask::daemon::SPOKEN_PROTOCOL_VERSION;

    assert_eq!(SPOKEN_PROTOCOL_VERSION, 9);
    for via in VIAS {
        let seen = seen_for(&spoken_line(9, "hi"), via).await;
        assert_eq!(seen.reply["answer"], "hi", "{via:?}: {}", seen.reply);
        assert_eq!(seen.reply["protocol"], 9, "{via:?}: {}", seen.reply);
        let turn = seen.turn.expect("the model ran inside the engine's turn");
        assert!(!turn.owner_channel(), "{via:?}: {turn:?}");
        assert_eq!(origin_of(&turn), json!("chat"), "{via:?}: {turn:?}");
        assert!(
            !seen.tools.iter().any(|t| t == SAVE_MARKDOWN_TOOL_NAME),
            "{via:?}: a spoken turn is offered a write tool: {:?}",
            seen.tools
        );
    }
    let seen = seen_for(&spoken_line(10, "hi"), Via::Daemon).await;
    assert_eq!(seen.reply["kind"], "protocol_mismatch", "{}", seen.reply);
    assert!(seen.turn.is_none(), "no model ran");
}

/// #14811: `spoken` must be a JSON boolean; a string, a number or `null` is
/// a bad request, and no model runs.
#[tokio::test]
async fn a_non_boolean_spoken_is_a_bad_request() {
    use crate::ask::daemon::AskRequest;

    let cases: Vec<Value> = [json!("yes"), json!(1), Value::Null, json!("true")]
        .into_iter()
        .map(|value| {
            let mut line = spoken_line(9, "yes");
            line["spoken"] = value;
            line
        })
        .collect();
    for line in &cases {
        assert!(
            serde_json::from_value::<AskRequest>(line.clone()).is_err(),
            "{line}"
        );
    }
    for via in VIAS {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let llm = Arc::new(Scripted::new(vec![]));
        let replies = ask_over_socket(&tmp, &home, &llm, &cases, via).await;
        for (reply, line) in replies.iter().zip(&cases) {
            assert_eq!(reply["kind"], "bad_request", "{via:?} {line}: {reply}");
        }
        assert!(llm.requests().is_empty(), "{via:?}: a model ran");
    }
}

/// #14811: a spoken "yes" to a pending send-mail grants nothing, at 9 and
/// below it, from the window's owner request and from `cli`. No model runs,
/// no presence prompt shows, and the reply points at Trusty Assistants.
#[tokio::test]
async fn a_spoken_yes_to_a_pending_write_grants_nothing_and_points_at_trusty_assistants() {
    use crate::ask::spoken::SPOKEN_YES_REPLY;

    let lines = [
        spoken_line(9, "yes"),
        spoken_line(5, "Yes."),
        json!({"protocol": 1, "question": "yes", "origin": "cli", "spoken": true}),
    ];
    for via in VIAS {
        let (replies, decided, prompts, _) = gate_and_prompts(&lines, via).await;
        for reply in &replies {
            assert_eq!(reply["answer"], SPOKEN_YES_REPLY, "{via:?}: {reply}");
        }
        assert!(decided.is_empty(), "{via:?}: a gate was asked: {decided:?}");
        assert!(prompts.is_empty(), "{via:?}: {prompts:?}");
    }
    assert!(SPOKEN_YES_REPLY.contains("Trusty Assistants"));
}

/// #14811: after a refused spoken yes the owner's next yes still takes the
/// yes slot and grants: from the window marked typed with no prompt, from
/// the window with no mark only through one presence prompt (it fails
/// closed), and from the terminal.
#[tokio::test]
async fn a_typed_yes_after_a_refused_spoken_yes_still_grants() {
    let window = json!({"protocol": 5, "question": "yes", "origin": "chat",
        "owner_channel": true});
    let cli = json!({"protocol": 1, "question": "yes", "origin": "cli"});
    let cases = [
        ("typed window", window_line(Some("typed")), 0),
        ("unmarked window", window, 1),
        ("cli", cli, 0),
    ];
    for (case, typed, asked) in cases {
        for via in VIAS {
            let lines = [spoken_line(9, "yes"), typed.clone()];
            let (replies, decided, prompts, _) = gate_and_prompts(&lines, via).await;
            assert_eq!(replies[1]["answer"], "hi", "{case} {via:?}: {}", replies[1]);
            assert_eq!(decided, [Ok(())], "{case} {via:?}");
            assert_eq!(prompts.len(), asked, "{case} {via:?}: {prompts:?}");
        }
    }
}

/// #14811: the spoken yes is logged with origin `chat`, so the owner-turn
/// view never holds it; the typed yes after it is the owner turn.
#[tokio::test]
async fn a_spoken_turn_is_logged_as_chat_and_never_replayed_as_an_owner_turn() {
    use crate::ask::AskOrigin;
    use crate::ask::spoken::SPOKEN_YES_REPLY;

    let cli = json!({"protocol": 1, "question": "yes", "origin": "cli"});
    for via in VIAS {
        let lines = [spoken_line(9, "yes"), cli.clone()];
        let (_, _, _, logged) = gate_and_prompts(&lines, via).await;
        let spoken = logged
            .iter()
            .find(|t| t.answer == SPOKEN_YES_REPLY)
            .expect("the spoken turn is logged");
        assert_eq!(spoken.origin, Some(AskOrigin::Chat), "{via:?}: {spoken:?}");
        assert!(!AskOrigin::is_owner_channel(spoken.origin), "{via:?}");
        let last = logged.last().expect("the typed turn is logged");
        assert_eq!(last.origin, Some(AskOrigin::Cli), "{via:?}: {last:?}");
    }
}

/// The window's owner request saying "yes" at protocol 9, with `input` as
/// given (`None`: no key) (#14811).
fn window_line(input: Option<&str>) -> Value {
    let mut line = json!({"protocol": 9, "question": "yes", "origin": "chat",
        "owner_channel": true});
    if let Some(input) = input {
        line["input"] = json!(input);
    }
    line
}

/// #14811: the mark fails closed. `input: "typed"` reads as typed only at
/// protocol 9 and only when nothing says spoken; `"spoken"` or
/// `spoken: true` reads as spoken at every protocol; no mark, `spoken:
/// false`, or typed below 9 is no mark.
#[test]
fn the_input_mark_reads_typed_only_when_explicit() {
    use crate::ask::daemon::AskRequest;
    use crate::ask::spoken::TurnInput::{Spoken, Typed};

    let read = |line: Value| {
        let request: AskRequest = serde_json::from_value(line.clone()).expect("parses");
        (request.turn_input(), request.channel_origin())
    };
    let owner = Some(crate::ask::AskOrigin::ChatOwner);
    let chat = Some(crate::ask::AskOrigin::Chat);
    assert_eq!(read(window_line(Some("typed"))), (Some(Typed), owner));
    assert_eq!(read(window_line(None)), (None, owner));
    assert_eq!(read(window_line(Some("spoken"))), (Some(Spoken), chat));
    let mut both = window_line(Some("typed"));
    both["spoken"] = json!(true);
    assert_eq!(read(both), (Some(Spoken), chat));
    let mut unspoken = window_line(None);
    unspoken["spoken"] = json!(false);
    assert_eq!(read(unspoken), (None, owner));
    for protocol in [5, 7, 8] {
        let mut early = window_line(Some("typed"));
        early["protocol"] = json!(protocol);
        assert_eq!(read(early), (None, owner), "{protocol}");
        let mut spoken = window_line(Some("spoken"));
        spoken["protocol"] = json!(protocol);
        assert_eq!(read(spoken), (Some(Spoken), chat), "{protocol}");
    }
}

/// #14811: a mark that is not `"typed"` or `"spoken"`, `null` included, is a
/// bad request: no model runs and nothing is granted.
#[tokio::test]
async fn a_malformed_input_mark_is_a_bad_request() {
    use crate::ask::daemon::AskRequest;

    let cases: Vec<Value> = [
        json!("Typed"),
        json!("voice"),
        json!(""),
        json!(true),
        json!(1),
        Value::Null,
        json!(["typed"]),
    ]
    .into_iter()
    .map(|value| {
        let mut line = window_line(None);
        line["input"] = value;
        line
    })
    .collect();
    for line in &cases {
        assert!(
            serde_json::from_value::<AskRequest>(line.clone()).is_err(),
            "{line}"
        );
    }
    for via in VIAS {
        let (replies, decided, prompts, _) = gate_and_prompts(&cases, via).await;
        for (reply, line) in replies.iter().zip(&cases) {
            assert_eq!(reply["kind"], "bad_request", "{via:?} {line}: {reply}");
        }
        assert!(decided.is_empty(), "{via:?}: a gate was asked: {decided:?}");
        assert!(prompts.is_empty(), "{via:?}: {prompts:?}");
    }
}

/// #14811: over a real socket, a window yes to a pending action grants with
/// no prompt only when marked typed; with no mark it goes to the presence
/// prompt (granted here, so exactly one prompt shows); marked spoken it gets
/// the fixed reply and reaches no gate.
#[tokio::test]
async fn only_a_typed_window_yes_grants_with_no_prompt() {
    use crate::ask::spoken::SPOKEN_YES_REPLY;

    for via in VIAS {
        let typed = [window_line(Some("typed"))];
        let (replies, decided, prompts, _) = gate_and_prompts(&typed, via).await;
        assert_eq!(replies[0]["answer"], "hi", "{via:?}: {}", replies[0]);
        assert_eq!(decided, [Ok(())], "{via:?}: typed");
        assert!(prompts.is_empty(), "{via:?}: typed: {prompts:?}");

        let unmarked = [window_line(None)];
        let (_, decided, prompts, _) = gate_and_prompts(&unmarked, via).await;
        assert_eq!(decided, [Ok(())], "{via:?}: unmarked");
        assert_eq!(prompts.len(), 1, "{via:?}: unmarked: {prompts:?}");

        let spoken = [window_line(Some("spoken"))];
        let (replies, decided, prompts, _) = gate_and_prompts(&spoken, via).await;
        assert_eq!(replies[0]["answer"], SPOKEN_YES_REPLY, "{via:?}");
        assert!(decided.is_empty(), "{via:?}: spoken: {decided:?}");
        assert!(prompts.is_empty(), "{via:?}: spoken: {prompts:?}");
    }
}
