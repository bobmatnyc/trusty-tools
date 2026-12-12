//! Tests for the channel router (#13417 S1).
//!
//! Why: the router is a Fail-Open Check site on the Socket Mode effect.
//! Each test goes red against a router that routes with the config off,
//! routes an owner's answer, skips the allowlist, retries a failed ask or
//! posts twice, or loses the claim outcome when a post fails.
//! What: a recording [`RouterEnv`] whose ask is the real client against a
//! fake ask daemon on a hardened socket; the routed cases run the real
//! Socket Mode loop over `LoopbackTransport` and a loopback WebSocket
//! server, with a real claim log.
//! Test: this is the test module.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio_util::sync::CancellationToken;
use trusty_channels::policy::Channel;

use super::ask_client::{self, AskFailure};
use super::config::{Match, RouterConfig, parse_router};
use super::{
    ASK_FAILED_TEXT, MAX_REPLY_CHARS, ROUTED_ANSWERED, ROUTED_ASK_AND_REPLY_FAILED,
    ROUTED_ASK_FAILED, ROUTER_SENDER_REFUSED, RouterEnv, TRUNCATED_MARKER, dispatch, slack_safe,
};
use crate::channels::inbound::InboundEvent;
use crate::channels::question_table::Conversation;
use crate::channels::question_table::claims::{Claim, ClaimStore, claims_path};
use crate::channels::socket_mode::envelope::{Frame, parse_frame};
use crate::channels::socket_mode::transport::{LoopbackTransport, SocketConn, SocketTransport};
use crate::channels::socket_mode::{SocketEnv, Timing, handle_event, run};

const OWNER_PATH: &str = "owner_path";
pub(crate) const ALLOWED: &str = "UALLOWED";
const STRANGER: &str = "USTRANGER";
pub(crate) const INSTANCE: &str = "izzie";
pub(crate) const ANSWER: &str = "hi from izzie";
pub(crate) const THREAD: &str = "1700000000.000100";

/// A `channel_router` section with one binding of `matches`.
fn config_yaml(enabled: bool, matches: &str) -> String {
    format!(
        "channel_router:\n  enabled: {enabled}\n  bindings:\n    - {{ provider: slack, \
         match: {matches}, instance: {INSTANCE}, allow_users: [{ALLOWED}] }}\n"
    )
}

/// Routing on, with one `dm` binding to [`INSTANCE`].
fn routing_on() -> Option<RouterConfig> {
    parse_router(&config_yaml(true, "dm")).expect("parses")
}

fn conv(thread: &str) -> Conversation {
    Conversation {
        dm_channel_id: "D0DM".into(),
        thread_ts: thread.into(),
    }
}

pub(crate) fn dm(sender: &str, thread: &str, text: &str) -> InboundEvent {
    InboundEvent {
        channel: Channel::Slack,
        sender: sender.into(),
        conversation: conv(thread),
        text: text.into(),
    }
}

/// A recording router env; its ask is the real client under `ask_dir`.
struct FakeRouter {
    config: Result<Option<RouterConfig>, String>,
    binds: Option<bool>,
    ask_dir: PathBuf,
    reply_fails: bool,
    /// #13417: when set, the ask answers this without a socket.
    answer: Option<String>,
    table_reads: AtomicUsize,
    owner_calls: Mutex<Vec<InboundEvent>>,
    replies: Mutex<Vec<(Conversation, String)>>,
}

impl FakeRouter {
    fn new(config: Result<Option<RouterConfig>, String>, ask_dir: &Path) -> Self {
        Self {
            config,
            binds: Some(false),
            ask_dir: ask_dir.to_path_buf(),
            reply_fails: false,
            answer: None,
            table_reads: AtomicUsize::new(0),
            owner_calls: Mutex::new(Vec::new()),
            replies: Mutex::new(Vec::new()),
        }
    }

    fn replies(&self) -> Vec<(Conversation, String)> {
        self.replies.lock().expect("replies").clone()
    }

    fn owner_calls(&self) -> Vec<InboundEvent> {
        self.owner_calls.lock().expect("owner").clone()
    }
}

#[async_trait::async_trait]
impl RouterEnv for FakeRouter {
    async fn config(&self) -> Result<Option<RouterConfig>, String> {
        self.config.clone()
    }

    async fn binds_question(&self, _conversation: &Conversation) -> Option<bool> {
        self.table_reads.fetch_add(1, Ordering::SeqCst);
        self.binds
    }

    async fn owner(&self, ev: InboundEvent) -> String {
        self.owner_calls.lock().expect("owner").push(ev);
        OWNER_PATH.to_owned()
    }

    async fn ask(&self, instance: &str, question: &str) -> Result<String, AskFailure> {
        if let Some(answer) = &self.answer {
            return Ok(answer.clone());
        }
        let socket = ask_client::socket_path_in(&self.ask_dir, instance);
        ask_client::ask_socket(&socket, question, Duration::from_secs(5)).await
    }

    async fn reply(&self, conversation: &Conversation, text: &str) -> Result<(), String> {
        self.replies
            .lock()
            .expect("replies")
            .push((conversation.clone(), text.to_owned()));
        if self.reply_fails {
            return Err("chat.postMessage: Rejected(\"connect\")".into());
        }
        Ok(())
    }
}

/// What the fake ask daemon saw.
pub(crate) struct FakeAsk {
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl FakeAsk {
    pub(crate) fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<serde_json::Value> {
        self.requests.lock().expect("requests").clone()
    }
}

/// A fake `ta ask-daemon` for [`INSTANCE`] on a hardened socket under
/// `dir`, answering every ask with [`ANSWER`]. Call inside a runtime.
pub(crate) fn fake_ask_daemon(dir: &Path) -> FakeAsk {
    let path = ask_client::socket_path_in(dir, INSTANCE);
    let listener = trusty_common::uds::bind_hardened(&path).expect("bind the fake ask daemon");
    let connections = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (seen, asked) = (Arc::clone(&connections), Arc::clone(&requests));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            seen.fetch_add(1, Ordering::SeqCst);
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            if BufReader::new(read).read_line(&mut line).await.is_err() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                asked.lock().expect("requests").push(v);
            }
            let reply = serde_json::json!({
                "protocol": 1, "daemon_pid": 1, "outcome": "answer", "answer": ANSWER
            });
            let _ = write.write_all(format!("{reply}\n").as_bytes()).await;
        }
    });
    FakeAsk {
        connections,
        requests,
    }
}

/// A Socket Mode env over a real claim log whose effect is [`dispatch`].
struct LoopEnv {
    store: ClaimStore,
    path: PathBuf,
    router: Arc<FakeRouter>,
    settled: Mutex<Vec<(String, String)>>,
    acts: AtomicUsize,
}

impl LoopEnv {
    fn new(home: &Path, router: &Arc<FakeRouter>) -> Arc<Self> {
        let path = claims_path(home);
        Arc::new(Self {
            store: ClaimStore::open_at(&path).expect("claim log"),
            path,
            router: Arc::clone(router),
            settled: Mutex::new(Vec::new()),
            acts: AtomicUsize::new(0),
        })
    }

    fn settled(&self) -> Vec<(String, String)> {
        self.settled.lock().expect("settled").clone()
    }
}

#[async_trait::async_trait]
impl SocketEnv for LoopEnv {
    async fn ready(&self) -> Result<(), String> {
        Ok(())
    }

    async fn claim(&self, event_id: &str) -> Result<Claim, String> {
        self.store.claim(event_id).map_err(|e| e.to_string())
    }

    async fn settle(&self, event_id: &str, outcome: &str) -> Result<(), String> {
        self.store
            .settle(event_id, outcome)
            .map_err(|e| e.to_string())?;
        self.settled
            .lock()
            .expect("settled")
            .push((event_id.to_owned(), outcome.to_owned()));
        Ok(())
    }

    async fn act(&self, ev: InboundEvent) -> String {
        self.acts.fetch_add(1, Ordering::SeqCst);
        dispatch(&*self.router, ev).await
    }
}

/// One `events_api` envelope carrying a DM `message` event.
fn dm_frame(
    envelope: &str,
    event_id: &str,
    user: &str,
    thread: Option<&str>,
    text: &str,
) -> String {
    let mut event = serde_json::json!({
        "type": "message", "channel": "D0DM", "channel_type": "im",
        "user": user, "text": text, "ts": "1700000001.000200"
    });
    if let Some(thread) = thread {
        event["thread_ts"] = serde_json::Value::from(thread);
    }
    serde_json::json!({
        "type": "events_api", "envelope_id": envelope,
        "payload": { "event_id": event_id, "event": event }
    })
    .to_string()
}

/// A loopback Socket Mode server: `hello`, then `frames`, then it reads one
/// ack per frame and returns the acked envelope ids.
async fn slack_once(frames: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(tcp)
            .await
            .expect("handshake");
        ws.send(Message::Text(r#"{"type":"hello"}"#.into()))
            .await
            .expect("hello");
        let want = frames.len();
        for frame in frames {
            ws.send(Message::Text(frame)).await.expect("frame");
        }
        let mut acks = Vec::new();
        while acks.len() < want {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let v: serde_json::Value = serde_json::from_str(&text).expect("ack json");
                    acks.push(v["envelope_id"].as_str().unwrap_or("").to_owned());
                }
                Some(Ok(_)) => {}
                other => panic!("server read: {other:?}"),
            }
        }
        acks
    });
    (format!("ws://{addr}/link"), server)
}

/// Run the real Socket Mode loop over `LoopbackTransport` until every
/// frame's claim is settled; the acked envelope ids.
async fn drive(env: &Arc<LoopEnv>, frames: Vec<String>) -> Vec<String> {
    let want = frames.len();
    let (url, server) = slack_once(frames).await;
    let cancel = CancellationToken::new();
    let timing = Timing {
        poll: Duration::from_millis(10),
        backoff_min: Duration::from_millis(10),
        backoff_max: Duration::from_millis(50),
    };
    let task = tokio::spawn(run(
        Arc::clone(env) as Arc<dyn SocketEnv>,
        Arc::new(LoopbackTransport::for_test(url)) as Arc<dyn SocketTransport>,
        cancel.clone(),
        timing,
    ));
    let acks = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("the server finished in time")
        .expect("server");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while env.settled().len() < want && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cancel.cancel();
    task.await.expect("run ends");
    acks
}

/// A closed connection that records its acks.
#[derive(Default)]
struct Acks(Vec<String>);

#[async_trait::async_trait]
impl SocketConn for Acks {
    async fn recv(&mut self) -> Option<Result<String, String>> {
        None
    }

    async fn ack(&mut self, envelope_id: &str) -> Result<(), String> {
        self.0.push(envelope_id.to_owned());
        Ok(())
    }
}

/// 🔴 #13417 C2: the documented shape parses; a `dm` binding routes only
/// while `enabled`; a channel id parses as a channel binding.
#[test]
fn router_config_parses_the_documented_shape() {
    let config = routing_on().expect("present");
    let binding = config.dm_binding().expect("a dm binding");
    assert_eq!(binding.instance, INSTANCE);
    assert!(binding.allows(ALLOWED) && !binding.allows(STRANGER));
    let off = parse_router(&config_yaml(false, "dm"))
        .expect("parses")
        .expect("present");
    assert!(off.dm_binding().is_none(), "enabled: false routes nothing");
    let channel = parse_router(&config_yaml(true, "CEXAMPLE"))
        .expect("parses")
        .expect("present");
    assert_eq!(
        channel.bindings[0].matches,
        Match::Channel("CEXAMPLE".into())
    );
    assert!(
        channel.dm_binding().is_none(),
        "a channel binding is no dm binding"
    );
    let beside = format!("channels:\n  version: 1\n{}", config_yaml(true, "dm"));
    assert_eq!(parse_router(&beside).expect("parses"), routing_on());
}

/// 🔴 #13417 C2: an absent key is `None`; every fault is `Err`, which the
/// router reads as routing off.
#[test]
fn router_config_faults_leave_routing_off() {
    assert_eq!(parse_router("channels:\n  version: 1\n").expect("ok"), None);
    assert_eq!(parse_router("channel_router:\n").expect("ok"), None);
    let faults = [
        "channel_router: { enabled: true, persona: izzie }".to_owned(),
        config_yaml(true, "general"),
        config_yaml(true, "dm").replace(INSTANCE, "Izzie/../x"),
        config_yaml(true, "dm").replace(ALLOWED, "bob@example.com"),
        config_yaml(true, "dm").replace("provider: slack", "provider: telegram"),
        format!(
            "{}    - {{ provider: slack, match: dm, instance: other, allow_users: [] }}\n",
            config_yaml(true, "dm")
        ),
        "channel_router: [".to_owned(),
    ];
    for text in faults {
        assert!(parse_router(&text).is_err(), "{text}");
    }
}

/// #13417: `ta`'s socket spelling, which the console mirrors too.
#[test]
fn ask_client_socket_path_follows_the_ta_spelling() {
    assert_eq!(
        ask_client::socket_path_in(Path::new("/data"), "izzie"),
        PathBuf::from("/data/trusty-agents-izzie.sock")
    );
}

/// 🔴 #13417: a routed ask is protocol 1 with the read-only `event` origin,
/// never the owner's `cli`.
#[test]
fn ask_client_request_is_protocol_1_with_the_event_origin() {
    let line = ask_client::request_line("hello");
    assert_eq!(line.last(), Some(&b'\n'));
    let v: serde_json::Value = serde_json::from_slice(&line).expect("json");
    assert_eq!(
        v,
        serde_json::json!({ "protocol": 1, "question": "hello", "origin": "event" })
    );
    assert_eq!(ask_client::ROUTED_ORIGIN, "event");
    // No routed source can name another origin: `request_line` takes none.
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![
        src.join("channels/router.rs"),
        src.join("daemon/managed_routes/channel_router.rs"),
    ];
    for entry in std::fs::read_dir(src.join("channels/router")).expect("dir") {
        files.push(entry.expect("entry").path());
    }
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read source");
        for origin in ["\"chat\"", "\"cli\"", "\"owner\"", "\"mcp\"", "\"plan\""] {
            assert!(!text.contains(origin), "{} names {origin}", file.display());
        }
    }
}

/// #13417: an answer parses; an error outcome, another protocol and junk
/// are failures, never answers.
#[test]
fn ask_client_parses_answer_error_and_mismatch() {
    let answer = br#"{"protocol":1,"daemon_pid":9,"outcome":"answer","answer":"hi"}"#;
    assert_eq!(ask_client::parse_reply(answer), Ok("hi".to_owned()));
    let refused = br#"{"protocol":1,"daemon_pid":9,"outcome":"error","kind":"ask","message":"m"}"#;
    assert_eq!(ask_client::parse_reply(refused), Err(AskFailure::Refused));
    for bad in [
        &br#"{"protocol":2,"daemon_pid":9,"outcome":"answer","answer":"hi"}"#[..],
        br#"{"daemon_pid":9,"outcome":"answer","answer":"hi"}"#,
        br#"{"protocol":1,"outcome":"answer"}"#,
        b"not json",
    ] {
        assert_eq!(ask_client::parse_reply(bad), Err(AskFailure::BadReply));
    }
}

/// 🔴 #13417 S1: a DM from an allowlisted sender, through the real loop
/// over `LoopbackTransport`, is claimed, acked, asked once on the bound
/// instance's socket, answered in its own thread, and settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routed_dm_reply_is_posted_to_its_thread() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let router = Arc::new(FakeRouter::new(Ok(routing_on()), &dir));
    let env = LoopEnv::new(tmp.path(), &router);
    let frame = dm_frame("E1", "Ev1", ALLOWED, Some(THREAD), "hello");
    let acks = drive(&env, vec![frame]).await;
    assert_eq!(acks, ["E1"]);
    assert_eq!(router.replies(), vec![(conv(THREAD), ANSWER.to_owned())]);
    assert_eq!(
        env.settled(),
        vec![("Ev1".to_owned(), ROUTED_ANSWERED.to_owned())]
    );
    assert!(router.owner_calls().is_empty(), "went to inbound_op");
    let requests = ask.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0]["question"], "hello");
    assert_eq!(requests[0]["origin"], "event");
    // A top-level DM is answered at top level.
    let top = dispatch(&*router, dm(ALLOWED, "", "again")).await;
    assert_eq!(top, ROUTED_ANSWERED);
    assert_eq!(router.replies()[1], (conv(""), ANSWER.to_owned()));
}

/// 🔴 #13417 S1: an unlisted sender is dropped before any routing: no ask,
/// no reply, no owner path.
#[tokio::test]
async fn unlisted_sender_is_dropped_with_no_reply() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let router = FakeRouter::new(Ok(routing_on()), &dir);
    let outcome = dispatch(&router, dm(STRANGER, THREAD, "hello")).await;
    assert_eq!(outcome, ROUTER_SENDER_REFUSED);
    assert_eq!(ask.connections(), 0, "asked");
    assert!(router.replies().is_empty(), "replied");
    assert!(router.owner_calls().is_empty(), "owner path");
}

/// 🔴 #13417 S1: a channel message (or a mention) carries no DM, so the
/// loop has nothing to route; a channel binding parses but no DM goes to
/// it, and the DM takes the owner path.
#[tokio::test]
async fn channel_messages_and_channel_bindings_route_nothing() {
    for event in [
        serde_json::json!({ "type": "message", "channel": "CEXAMPLE",
            "channel_type": "channel", "user": ALLOWED, "text": "hi" }),
        serde_json::json!({ "type": "app_mention", "channel": "CEXAMPLE",
            "user": ALLOWED, "text": "<@B1> hi" }),
    ] {
        let raw = serde_json::json!({ "type": "events_api", "envelope_id": "E1",
            "payload": { "event_id": "Ev1", "event": event } })
        .to_string();
        let Frame::Event(envelope) = parse_frame(&raw) else {
            panic!("not an event frame");
        };
        assert_eq!(envelope.message, None, "a channel event reached the effect");
    }
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let config = parse_router(&config_yaml(true, "CEXAMPLE")).expect("parses");
    let router = FakeRouter::new(Ok(config), &dir);
    let outcome = dispatch(&router, dm(ALLOWED, THREAD, "hello")).await;
    assert_eq!(outcome, OWNER_PATH);
    assert_eq!(ask.connections(), 0, "asked");
    assert!(router.replies().is_empty(), "replied");
}

/// 🔴 #13417 S1 regression: with routing on, a DM in a question's thread
/// (whoever sent it) and a DM whose table cannot be read both go to the
/// owner-answer path unchanged, and nothing is asked or posted.
#[tokio::test]
async fn owner_question_answer_path_is_unchanged() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    for (binds, sender) in [
        (Some(true), ALLOWED),
        (Some(true), STRANGER),
        (None, ALLOWED),
    ] {
        let mut router = FakeRouter::new(Ok(routing_on()), &dir);
        router.binds = binds;
        let ev = dm(sender, THREAD, "yes");
        let outcome = dispatch(&router, ev.clone()).await;
        assert_eq!(outcome, OWNER_PATH, "{binds:?} {sender}");
        assert_eq!(router.owner_calls(), vec![ev], "{binds:?} {sender}");
        assert!(router.replies().is_empty(), "{binds:?} {sender}: replied");
    }
    assert_eq!(ask.connections(), 0, "asked");
}

/// 🔴 #13417 C2: no `channel_router`, `enabled: false`, or a config that
/// cannot be read is today's path: owner path, no table read, no ask.
#[tokio::test]
async fn router_absent_or_disabled_routes_nothing() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let disabled = parse_router(&config_yaml(false, "dm")).expect("parses");
    for config in [Ok(None), Ok(disabled), Err("unreadable".to_owned())] {
        let router = FakeRouter::new(config.clone(), &dir);
        let outcome = dispatch(&router, dm(ALLOWED, "", "hello")).await;
        assert_eq!(outcome, OWNER_PATH, "{config:?}");
        assert_eq!(router.owner_calls().len(), 1, "{config:?}");
        assert_eq!(
            router.table_reads.load(Ordering::SeqCst),
            0,
            "{config:?}: table read"
        );
        assert!(router.replies().is_empty(), "{config:?}: replied");
    }
    assert_eq!(ask.connections(), 0, "asked");
}

/// 🔴 #13417 S1: no ask daemon is running, so exactly one error reply goes
/// to the DM's thread; nothing is retried and no daemon is started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_socket_down_posts_exactly_one_error_reply() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("no-daemon");
    let router = Arc::new(FakeRouter::new(Ok(routing_on()), &dir));
    let env = LoopEnv::new(tmp.path(), &router);
    let frame = dm_frame("E1", "Ev1", ALLOWED, Some(THREAD), "hello");
    let acks = drive(&env, vec![frame]).await;
    assert_eq!(acks, ["E1"]);
    assert_eq!(
        router.replies(),
        vec![(conv(THREAD), ASK_FAILED_TEXT.to_owned())]
    );
    assert_eq!(
        env.settled(),
        vec![("Ev1".to_owned(), ROUTED_ASK_FAILED.to_owned())]
    );
    assert!(
        !ask_client::socket_path_in(&dir, INSTANCE).exists(),
        "a daemon was started"
    );
}

/// 🔴 #13417 Fail-Open Check: the ask fails and the error reply fails too;
/// the failure is only logged, but the claim is settled with that outcome
/// in the durable log, and Slack's retry is acked and never acted again.
#[tokio::test]
async fn failed_error_reply_still_settles_the_claim_once() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("no-daemon");
    let mut router = FakeRouter::new(Ok(routing_on()), &dir);
    router.reply_fails = true;
    let router = Arc::new(router);
    let env = LoopEnv::new(tmp.path(), &router);
    for attempt in 0..2 {
        let raw = dm_frame("E1", "Ev1", ALLOWED, Some(THREAD), "hello");
        let Frame::Event(mut event) = parse_frame(&raw) else {
            panic!("not an event frame");
        };
        event.retry_attempt = attempt;
        let mut conn = Acks::default();
        handle_event(&*env, &mut conn, event).await;
        assert_eq!(conn.0, ["E1"], "attempt {attempt}: not acked");
    }
    assert_eq!(env.acts.load(Ordering::SeqCst), 1, "acted on the retry");
    assert_eq!(router.replies().len(), 1, "more than one error reply");
    assert_eq!(
        env.settled(),
        vec![("Ev1".to_owned(), ROUTED_ASK_AND_REPLY_FAILED.to_owned())]
    );
    let log = std::fs::read_to_string(&env.path).expect("claim log");
    assert!(
        log.contains("Ev1") && log.contains(ROUTED_ASK_AND_REPLY_FAILED),
        "the outcome is not in the durable log: {log}"
    );
}

/// 🔴 #13417 C1: an answer longer than Slack accepts is cut at a character
/// boundary to [`MAX_REPLY_CHARS`] plus [`TRUNCATED_MARKER`] and still goes
/// out as exactly one reply; a two-byte character sits on the cut.
#[tokio::test]
async fn over_long_answer_is_cut_to_one_slack_safe_reply() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let mut router = FakeRouter::new(Ok(routing_on()), &tmp.path().join("no-daemon"));
    // Characters MAX-1 and MAX are both U+00E9 (two bytes each).
    let long = format!(
        "{}\u{e9}\u{e9}{}",
        "a".repeat(MAX_REPLY_CHARS - 1),
        "b".repeat(50_000 - MAX_REPLY_CHARS - 1)
    );
    assert_eq!(long.chars().count(), 50_000);
    router.answer = Some(long.clone());
    let outcome = dispatch(&router, dm(ALLOWED, THREAD, "hello")).await;
    assert_eq!(outcome, ROUTED_ANSWERED);
    let replies = router.replies();
    assert_eq!(replies.len(), 1, "one reply");
    let text = &replies[0].1;
    let body = text.strip_suffix(TRUNCATED_MARKER).expect("the marker");
    assert_eq!(body.chars().count(), MAX_REPLY_CHARS);
    assert!(body.ends_with('\u{e9}'), "cut inside a character");
    assert!(long.starts_with(body));
    assert!(text.chars().count() < 40_000, "over Slack's limit");
    assert_eq!(slack_safe(ANSWER), ANSWER, "a short answer is unchanged");
}
