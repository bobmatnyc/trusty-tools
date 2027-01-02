//! The ask daemon in process, offline (#11650).
//!
//! Why: the socket, singleton, peer, cancel and idle-exit rules are proven
//! here against a real Unix socket and the scripted adapter. The built
//! binary's on-demand start, reuse and races are in `tests/ask_daemon.rs`.
//! Every test bounds its waits and leaves no socket behind.
//! Test: this module IS the test surface.

use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::client::{ask_home_in, parse_reply};
use super::*;
use crate::ask::AskOrigin::{Cli, Mcp};
use crate::ask::tests::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::{AskEngine, AskKind, OKG_SEARCH_TOOL_NAME, SharedMcp, TurnLog};
use crate::aws_signin::flights::Flights;
use trusty_code::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use trusty_code::task::mock_llm::{WAIT_ECHO_ANSWER, WAIT_SLICE, WAIT_SLICES, WaitEchoLlmClient};

// #12453: only an owner channel's yes grants a pending write action.
#[path = "origin_tests.rs"]
mod origin_tests;

// #13441: one timing line per ask turn.
#[path = "turn_timing_tests.rs"]
mod turn_timing_tests;

// #13419: the step clock spans the whole daemon turn.
#[path = "turn_steps_tests.rs"]
mod turn_steps_tests;

// #13064: the status request on the instance socket.
#[path = "status_tests.rs"]
mod status_tests;

// #14098: the opt-in model and tool step lines of a turn.
#[path = "activity_tests.rs"]
mod activity_tests;

// #14330: attached files on the instance socket.
#[path = "attachments_tests.rs"]
mod attachments_tests;

/// A short directory under `/tmp`, so socket paths fit `sun_path` on macOS.
fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ta-")
        .tempdir_in("/tmp")
        .expect("tempdir")
}

fn factory(home: &AssistantHome, llm: &Arc<Scripted>, servers: PathBuf) -> EngineFactory {
    let (home, llm) = (home.clone(), Arc::clone(llm));
    Arc::new(move || {
        let llm: Arc<dyn trusty_code::llm::InferenceAdapter> = llm.clone();
        Ok(AskEngine::new(home.clone(), llm).with_mcp_config(servers.clone()))
    })
}

/// A serving daemon. Dropping `lease` releases it; `stop` shuts it down.
struct Running {
    task: JoinHandle<ServeSummary>,
    lease: Option<oneshot::Sender<()>>,
    stop: Option<oneshot::Sender<()>>,
}

impl Running {
    fn release(&mut self) {
        self.lease.take();
    }

    async fn finish(mut self) -> ServeSummary {
        self.release();
        tokio::time::timeout(Duration::from_secs(20), self.task)
            .await
            .expect("daemon exits")
            .expect("join")
    }
}

async fn serve(
    socket: &Path,
    factory: EngineFactory,
    own_uid: u32,
    health: Option<PathBuf>,
) -> Running {
    serve_with(socket, factory, own_uid, health, SharedMcp::default()).await
}

async fn serve_with(
    socket: &Path,
    factory: EngineFactory,
    own_uid: u32,
    health: Option<PathBuf>,
    mcp: SharedMcp,
) -> Running {
    let options = ServeOptions {
        health_socket: health,
        own_uid,
        mcp,
        sign_in_flows: Flights::new(),
    };
    serve_options(socket, factory, options).await
}

async fn serve_options(socket: &Path, factory: EngineFactory, options: ServeOptions) -> Running {
    let Bound::Serving(daemon) = bind(socket).await.expect("bind") else {
        panic!("socket already served");
    };
    let (lease_tx, lease_rx) = oneshot::channel::<()>();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let lease = async move {
        let _ = lease_rx.await;
    };
    let shutdown = async move {
        if stop_rx.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let task = tokio::spawn(daemon.serve(options, factory, lease, shutdown));
    Running {
        task,
        lease: Some(lease_tx),
        stop: Some(stop_tx),
    }
}

fn own_uid() -> u32 {
    trusty_common::uds::self_uid()
}

#[test]
fn paths_follow_the_owners_spelling() {
    let id = AssistantInstanceId::new("izzie").unwrap();
    let dir = Path::new("/data/trusty-agents");
    assert_eq!(
        instance_socket_in(dir, &id),
        Path::new("/data/trusty-agents/trusty-agents-izzie.sock")
    );
    assert_eq!(
        instance_log_in(dir, &id),
        Path::new("/data/trusty-agents/trusty-agents-izzie.log")
    );
}

#[test]
fn an_unknown_instance_is_named_with_its_path() {
    let tmp = tempfile::tempdir().unwrap();
    let err = resolve_home(Some(tmp.path()), "nosuch").unwrap_err();
    let text = err.to_string();
    assert!(
        matches!(err, AskDaemonError::UnknownInstance { .. }),
        "{text}"
    );
    assert!(
        text.contains("unknown assistant instance `nosuch`"),
        "{text}"
    );
    assert!(
        text.contains(&tmp.path().join("nosuch").display().to_string()),
        "{text}"
    );
    // #11742: an empty root says no instance exists.
    assert!(text.contains("no instances exist yet"), "{text}");
    let err = resolve_home(Some(tmp.path()), "../x").unwrap_err();
    assert!(matches!(err, AskDaemonError::InvalidInstance(_)), "{err}");
}

#[tokio::test]
async fn an_ask_round_trips_and_the_daemon_exits_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("Hello, Ann.")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let answer = ask_at(&socket, "Say hello").await.expect("answer");
    assert_eq!(answer, "Hello, Ann.");

    let summary = running.finish().await;
    assert_eq!(summary.exit, ServeExit::Idle);
    assert_eq!((summary.accepted, summary.answered), (1, 1), "{summary:?}");
    assert!(!socket.exists(), "the daemon removes its socket on exit");
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].answer, "Hello, Ann.");
}

/// Two sibling homes on the same daemon directory must replay only their own
/// turns, including after both workers exit and their clients reconnect.
#[tokio::test]
async fn sibling_workers_recover_only_their_own_model_context() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = short_dir();
    let servers = empty_servers(&tmp);
    let mut instances = Vec::new();
    for (id, marker) in [("alpha", "ALPHA-7062"), ("beta", "BETA-8204")] {
        let home = AssistantHome::under(
            tmp.path().join("trusty-agents"),
            AssistantInstanceId::new(id).unwrap(),
        );
        home.ensure().unwrap();
        std::fs::write(home.instructions_path(), "You are a test assistant.").unwrap();
        let socket = instance_socket_in(dir.path(), home.id());
        let llm = Arc::new(Scripted::new(vec![text(marker)]));
        let engine = factory(&home, &llm, servers.clone());
        let worker = serve(&socket, engine, own_uid(), None).await;
        let seed = format!("Store code {marker}");
        assert_eq!(ask_at(&socket, &seed).await.unwrap(), marker);
        assert_eq!(worker.finish().await.exit, ServeExit::Idle);
        instances.push((home, socket, seed, marker));
    }

    let question = "Which code did I store?";
    for (home, socket, seed, marker) in &instances {
        let llm = Arc::new(Scripted::new(vec![text("Recorded.")]));
        let engine = factory(home, &llm, servers.clone());
        let worker = serve(socket, engine, own_uid(), None).await;
        ask_at(socket, question).await.unwrap();
        assert_eq!(worker.finish().await.exit, ServeExit::Idle);
        let requests = llm.requests();
        assert_eq!(requests.len(), 1);
        let messages = &requests[0].messages;
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1].content.as_deref(), Some(seed.as_str()));
        assert_eq!(messages[2].content.as_deref(), Some(*marker));
        assert_eq!(messages[3].content.as_deref(), Some(question));
        for (_, _, _, other) in &instances {
            if other != marker {
                for message in messages {
                    let content = message.content.as_deref().unwrap_or_default();
                    assert!(!content.contains(*other), "sibling marker in model request");
                }
            }
        }
    }
}

const SEED_Q: &str = "Remember: my locker code is LOCK-4417.";
const SEED_A: &str = "Noted: LOCK-4417.";

/// The seed answer an ask returns and logs: no `memory_remember` ran, so
/// #13178 appends the not-saved line.
fn seed_answered() -> String {
    format!("{SEED_A}\n\n{}", crate::ask::store_claims::NOT_SAVED)
}

/// Assert `request` is [system, user(seed), assistant(`answer`), user(q)].
fn assert_seed_replayed(request: &trusty_code::llm::ChatRequest, answer: &str, question: &str) {
    let roles: Vec<&str> = request.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        roles,
        ["system", "user", "assistant", "user"],
        "{request:?}"
    );
    let contents: Vec<&str> = request.messages[1..]
        .iter()
        .map(|m| m.content.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(contents, [SEED_Q, answer, question]);
}

/// #12453 (AC3): a turn one client wrote reaches the model request of the
/// next client's ask, over separate connections to one daemon.
#[tokio::test]
async fn a_fact_seeded_by_one_writer_is_in_the_next_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text(SEED_A), text("LOCK-4417")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    assert_eq!(
        ask_at(&socket, SEED_Q).await.expect("seed"),
        seed_answered()
    );
    let question = "What is my locker code?";
    assert_eq!(ask_at(&socket, question).await.expect("ask"), "LOCK-4417");

    let summary = running.finish().await;
    assert_eq!((summary.accepted, summary.answered), (2, 2), "{summary:?}");
    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    assert_seed_replayed(&requests[1], &seed_answered(), question);
}

/// #12453 (AC3): a turn already in the log (a CLI turn written before the
/// daemon started) reaches the daemon's first model request.
#[tokio::test]
async fn a_fact_appended_to_the_log_is_in_the_daemons_next_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    TurnLog::for_home(&home)
        .append(&crate::ask::TurnRecord::now(SEED_Q, SEED_A))
        .unwrap();
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("LOCK-4417")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let question = "What is my locker code?";
    assert_eq!(ask_at(&socket, question).await.expect("ask"), "LOCK-4417");
    running.finish().await;
    assert_seed_replayed(&llm.requests()[0], SEED_A, question);
}

/// #12453 (AC3): after the daemon exits idle, a fresh daemon's first model
/// request still carries the turn the first daemon answered.
#[tokio::test]
async fn a_fact_survives_an_idle_exit_into_the_next_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let first = Arc::new(Scripted::new(vec![text(SEED_A)]));
    let running = serve(
        &socket,
        factory(&home, &first, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    assert_eq!(
        ask_at(&socket, SEED_Q).await.expect("seed"),
        seed_answered()
    );
    assert_eq!(running.finish().await.exit, ServeExit::Idle);
    assert!(!socket.exists(), "the first daemon is gone");

    let second = Arc::new(Scripted::new(vec![text("LOCK-4417")]));
    let running = serve(
        &socket,
        factory(&home, &second, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let question = "What is my locker code?";
    assert_eq!(ask_at(&socket, question).await.expect("ask"), "LOCK-4417");
    assert_eq!(running.finish().await.exit, ServeExit::Idle);
    assert_seed_replayed(&second.requests()[0], &seed_answered(), question);
}

#[tokio::test]
async fn the_daemon_stays_while_a_connection_is_open() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let mut running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    // A connection that sends nothing holds the daemon, as an in-flight ask
    // would. It queues ahead of the first ask, so it is accepted first.
    let hold = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("hold");
    assert_eq!(ask_at(&socket, "first").await.expect("first"), "one");
    running.release();
    assert_eq!(ask_at(&socket, "second").await.expect("second"), "two");
    assert!(
        !running.task.is_finished(),
        "released but a connection is open"
    );

    drop(hold);
    let summary = running.finish().await;
    assert_eq!(summary.exit, ServeExit::Idle);
    assert_eq!((summary.accepted, summary.answered), (3, 2), "{summary:?}");
    assert!(!socket.exists());
}

/// #14805: a device-code flow running in the daemon holds the idle exit, so
/// an approved code is saved; the daemon exits idle once the flow ends.
#[tokio::test]
async fn the_daemon_stays_while_a_sign_in_flow_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one")]));
    let flights = Flights::new();
    let options = ServeOptions {
        health_socket: None,
        own_uid: own_uid(),
        mcp: SharedMcp::default(),
        sign_in_flows: Arc::clone(&flights),
    };
    let mut running =
        serve_options(&socket, factory(&home, &llm, empty_servers(&tmp)), options).await;

    let flight = flights.begin();
    running.release();
    assert_eq!(ask_at(&socket, "first").await.expect("first"), "one");
    // Released, no connection open: only the flight holds the daemon.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !running.task.is_finished(),
        "released with a sign-in flow running"
    );
    assert!(socket.exists(), "still serving its socket");

    drop(flight);
    let summary = running.finish().await;
    assert_eq!(summary.exit, ServeExit::Idle);
    assert_eq!((summary.accepted, summary.answered), (1, 1), "{summary:?}");
}

/// #11650: a connection queued before the release keeps the daemon serving.
///
/// The hold connects and the lease is released before the serve loop first
/// runs, with no await in between, so the loop sees the release before its
/// listener reports the queued connection. The ask after it must find the
/// same daemon still serving its socket.
#[tokio::test]
async fn a_connection_queued_before_the_release_keeps_the_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("still here")]));
    let mut running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let hold = std::os::unix::net::UnixStream::connect(&socket).expect("hold");
    running.release();
    assert_eq!(
        ask_at(&socket, "are you there?").await.expect("answer"),
        "still here"
    );
    assert!(
        socket.exists(),
        "the daemon kept its socket while a queued connection was open"
    );
    assert!(!running.task.is_finished(), "the hold keeps the daemon");

    drop(hold);
    let summary = running.finish().await;
    assert_eq!(summary.exit, ServeExit::Idle);
    assert_eq!((summary.accepted, summary.answered), (2, 1), "{summary:?}");
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_client_disconnect_cancels_its_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let in_chat = Arc::new(tokio::sync::Notify::new());
    let signal = Arc::clone(&in_chat);
    let llm = Arc::new(
        Scripted::new(vec![
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
            text("never reached"),
        ])
        .on_call(move || signal.notify_one())
        .delayed(Duration::from_millis(300)),
    );
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let mut stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let request = json!({ "protocol": PROTOCOL_VERSION, "question": "Find x" });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), in_chat.notified())
        .await
        .expect("the model call started");
    drop(stream);

    let summary = running.finish().await;
    assert_eq!((summary.abandoned, summary.answered), (1, 0), "{summary:?}");
    assert_eq!(llm.requests().len(), 1, "no model call after the hang-up");
    assert!(
        !TurnLog::for_home(&home).path().exists(),
        "the log is unchanged"
    );
}

/// #12453: wakes `started` on every `chat`, then forwards to `inner`.
struct Started {
    inner: WaitEchoLlmClient,
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl InferenceAdapter for Started {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &trusty_common::inference::ProviderCapabilities {
        self.inner.capabilities()
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.started.notify_one();
        self.inner.chat(req).await
    }
}

/// #12453: a hang-up during `echo-wait` drops the ask at once, inside one
/// slice and long before the full wait, and records no answer.
#[tokio::test]
async fn a_hang_up_during_echo_wait_ends_the_ask_within_a_slice() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let started = Arc::new(tokio::sync::Notify::new());
    let llm: Arc<dyn InferenceAdapter> = Arc::new(Started {
        inner: WaitEchoLlmClient::new(),
        started: Arc::clone(&started),
    });
    let servers = empty_servers(&tmp);
    let engine_home = home.clone();
    let factory: EngineFactory = Arc::new(move || {
        Ok(AskEngine::new(engine_home.clone(), Arc::clone(&llm)).with_mcp_config(servers.clone()))
    });
    let running = serve(&socket, factory, own_uid(), None).await;

    let mut stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let request = json!({ "protocol": PROTOCOL_VERSION, "question": "Wait for me" });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the first wait slice started");
    let hung_up = std::time::Instant::now();
    drop(stream);

    let summary = running.finish().await;
    let took = hung_up.elapsed();
    let full = WAIT_SLICE * u32::try_from(WAIT_SLICES).expect("small");
    assert!(
        took < WAIT_SLICE * 2,
        "the ask ran {took:?} after the hang-up; one slice is {WAIT_SLICE:?}, the full wait {full:?}"
    );
    assert_eq!((summary.abandoned, summary.answered), (1, 0), "{summary:?}");
    assert!(
        !TurnLog::for_home(&home).path().exists(),
        "no echo answer reached the turn log"
    );
}

/// #12453: with no cancel, `echo-wait` answers the echo text inside the
/// default `max_turns`, and the answer is logged.
#[tokio::test]
async fn echo_wait_answers_within_the_default_turn_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm: Arc<dyn InferenceAdapter> =
        Arc::new(WaitEchoLlmClient::with_slice(Duration::from_millis(5)));
    let engine = AskEngine::new(home.clone(), llm).with_mcp_config(empty_servers(&tmp));
    let answer = engine.ask("Wait for me").await.expect("answered");
    assert_eq!(answer, WAIT_ECHO_ANSWER);
    let turns = TurnLog::for_home(&home).load().expect("log").turns;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].answer, WAIT_ECHO_ANSWER);
}

const LATE_ANSWER: &str = "LATE: the answer nobody reads";
const NEXT_ANSWER: &str = "NEXT: answered after the hang-up";

/// #12453: a model whose first `chat` blocks until `release` fires, then
/// answers [`LATE_ANSWER`]; every later `chat` answers [`NEXT_ANSWER`] at
/// once. `dropped` fires when a blocked call's future is dropped unfinished.
struct Gated {
    calls: std::sync::atomic::AtomicUsize,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    dropped: Arc<tokio::sync::Notify>,
}

/// Fires `dropped` unless disarmed, i.e. when the blocked `chat` never returns.
struct DropAlarm(Option<Arc<tokio::sync::Notify>>);

impl Drop for DropAlarm {
    fn drop(&mut self) {
        if let Some(dropped) = self.0.take() {
            dropped.notify_one();
        }
    }
}

#[async_trait::async_trait]
impl InferenceAdapter for Gated {
    fn name(&self) -> &str {
        "gated"
    }

    fn capabilities(&self) -> &trusty_common::inference::ProviderCapabilities {
        trusty_common::inference::capabilities(trusty_common::inference::ProviderId::OpenRouter)
    }

    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            return Ok(text(NEXT_ANSWER));
        }
        let mut alarm = DropAlarm(Some(Arc::clone(&self.dropped)));
        self.started.notify_one();
        self.release.notified().await;
        alarm.0 = None;
        Ok(text(LATE_ANSWER))
    }
}

/// #12453: a hang-up while the model call is in flight drops that call at
/// once, writes no answer for the ask, and leaves the daemon serving: the
/// next ask on the same daemon is answered and is the log's only turn.
#[tokio::test]
async fn a_hang_up_mid_model_call_drops_the_call_and_logs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let gated = Arc::new(Gated {
        calls: std::sync::atomic::AtomicUsize::new(0),
        started: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        dropped: Arc::new(tokio::sync::Notify::new()),
    });
    let (started, release, dropped) = (
        Arc::clone(&gated.started),
        Arc::clone(&gated.release),
        Arc::clone(&gated.dropped),
    );
    let llm: Arc<dyn InferenceAdapter> = gated;
    let servers = empty_servers(&tmp);
    let engine_home = home.clone();
    let factory: EngineFactory = Arc::new(move || {
        Ok(AskEngine::new(engine_home.clone(), Arc::clone(&llm)).with_mcp_config(servers.clone()))
    });
    let running = serve(&socket, factory, own_uid(), None).await;

    let mut stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let request = json!({ "protocol": PROTOCOL_VERSION, "question": "Think slowly" });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the model call started");
    drop(stream);

    // The blocked call is never released: only a dropped ask ends it.
    let was_dropped = tokio::time::timeout(Duration::from_secs(2), dropped.notified())
        .await
        .is_ok();
    // Releasing now lets an ask that was not dropped finish and log LATE.
    release.notify_one();
    let next = ask_at(&socket, "Are you still there?").await;

    let summary = running.finish().await;
    let raw = std::fs::read_to_string(TurnLog::for_home(&home).path()).unwrap_or_default();
    assert!(
        was_dropped,
        "the in-flight model call ran on after the hang-up; log: {raw:?}"
    );
    assert_eq!(next.expect("the next ask is answered"), NEXT_ANSWER);
    assert_eq!(raw.lines().count(), 1, "one whole line: {raw:?}");
    assert!(raw.ends_with('\n'), "no partial line: {raw:?}");
    let turns = TurnLog::for_home(&home).load().expect("log").turns;
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].question, "Are you still there?");
    assert_eq!(turns[0].answer, NEXT_ANSWER);
    assert_eq!(summary.exit, ServeExit::Idle);
    assert_eq!(
        (
            summary.accepted,
            summary.abandoned,
            summary.answered,
            summary.failed
        ),
        (2, 1, 1, 0),
        "{summary:?}"
    );
    assert!(!socket.exists(), "the daemon exited idle and removed it");
}

#[tokio::test]
async fn a_connection_from_another_uid_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("unused")]));
    // The daemon expects a uid this test does not run as.
    let foreign = own_uid().wrapping_add(1);
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        foreign,
        None,
    )
    .await;

    // #11650: the daemon closes the refused connection while the client may
    // still be writing, so the client sees a clean EOF or a reset/broken pipe.
    let result = ask_at(&socket, "hi").await;
    let refused = match &result {
        Err(AskDaemonError::Disconnected) => true,
        Err(AskDaemonError::Io { source, .. }) => matches!(
            source.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
        ),
        _ => false,
    };
    assert!(refused, "{result:?}");
    let summary = running.finish().await;
    assert_eq!((summary.refused, summary.accepted), (1, 0), "{summary:?}");
    assert!(
        llm.requests().is_empty(),
        "a refused peer never reaches the model"
    );
}

#[tokio::test]
async fn a_second_daemon_cannot_bind_a_served_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("still me")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let inode = std::fs::symlink_metadata(&socket).unwrap().ino();

    assert!(matches!(bind(&socket).await.expect("bind"), Bound::Busy));
    assert_eq!(
        std::fs::symlink_metadata(&socket).unwrap().ino(),
        inode,
        "never unlinked"
    );
    assert_eq!(ask_at(&socket, "who?").await.expect("answer"), "still me");
    running.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_binds_end_with_exactly_one_daemon() {
    let dir = short_dir();
    for round in 0..10 {
        let socket = dir
            .path()
            .join(format!("d{round}"))
            .join("trusty-agents-race.sock");
        let binds: Vec<_> = (0..4)
            .map(|_| {
                let socket = socket.clone();
                tokio::spawn(async move { bind(&socket).await })
            })
            .collect();
        let mut serving = Vec::new();
        for b in binds {
            if let Bound::Serving(d) = b.await.expect("join").expect("bind") {
                serving.push(d);
            }
        }
        assert_eq!(serving.len(), 1, "round {round}: exactly one daemon binds");
        std::fs::remove_file(&socket).unwrap();
    }
}

#[tokio::test]
async fn a_stale_socket_file_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let parent = dir.path().join("d");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = parent.join("trusty-agents-stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(
        std::fs::symlink_metadata(&socket)
            .unwrap()
            .file_type()
            .is_socket(),
        "the stale socket file is present"
    );
    let dead = std::os::unix::net::UnixStream::connect(&socket);
    assert!(dead.is_err(), "nothing serves the stale socket: {dead:?}");

    // #11650: Linux can reuse the inode after unlink + rebind, so the proof of
    // replacement is the new daemon answering on the old path.
    let llm = Arc::new(Scripted::new(vec![text("new daemon")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    assert_eq!(ask_at(&socket, "who?").await.expect("answer"), "new daemon");
    let summary = running.finish().await;
    assert_eq!((summary.accepted, summary.answered), (1, 1), "{summary:?}");
    assert!(!socket.exists(), "the daemon removes its socket on exit");
}

#[tokio::test]
async fn the_socket_is_0600_in_a_0700_directory() {
    let dir = short_dir();
    let parent = dir.path().join("d");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let socket = parent.join("trusty-agents-mode.sock");

    let Bound::Serving(daemon) = bind(&socket).await.expect("bind") else {
        panic!("busy");
    };
    let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(&parent), 0o700, "a wide directory is narrowed");
    drop(daemon);
    std::fs::remove_file(&socket).unwrap();
}

#[tokio::test]
async fn a_protocol_mismatch_is_refused_both_ways() {
    let err = parse_reply(
        r#"{"protocol":999,"daemon_pid":1,"outcome":"answer","answer":"x"}"#,
        PROTOCOL_VERSION,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            AskDaemonError::ProtocolMismatch {
                ours: PROTOCOL_VERSION,
                theirs: 999
            }
        ),
        "{err}"
    );
    assert!(
        err.to_string().contains("protocol version mismatch"),
        "{err}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let (read, mut write) = stream.into_split();
    write
        .write_all(b"{\"protocol\":999,\"question\":\"hi\"}\n")
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["kind"], "protocol_mismatch", "{reply}");
    assert!(
        reply["message"].as_str().unwrap().contains("999"),
        "{reply}"
    );
    drop(write);
    running.finish().await;
    assert!(llm.requests().is_empty());
}

#[tokio::test]
async fn the_health_socket_is_served_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let health = dir.path().join("d").join("trusty-agents.sock");
    let llm = Arc::new(Scripted::new(vec![]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        Some(health.clone()),
    )
    .await;

    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "agents.health", "params": {}});
    let mut answer: Option<Value> = None;
    for _ in 0..100 {
        match trusty_common::uds::send_framed_request::<_, Value>(
            &health,
            &request,
            Duration::from_secs(2),
        )
        .await
        {
            Ok(v) => {
                answer = Some(v);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    let answer = answer.expect("agents.health answered");
    assert_eq!(answer["result"]["status"], "ok", "{answer}");

    running.finish().await;
    assert!(!socket.exists());
    assert!(
        !health.exists(),
        "the daemon removes the health socket it bound"
    );
}

#[tokio::test]
async fn shutdown_removes_the_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![]));
    let mut running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let _ = running.stop.take().expect("stop").send(());
    let summary = tokio::time::timeout(Duration::from_secs(20), running.task)
        .await
        .expect("exits")
        .expect("join");
    assert_eq!(summary.exit, ServeExit::Shutdown);
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_daemon_that_dies_at_start_names_its_log() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let launcher =
        DaemonLauncher::program("/bin/sh").with_args(["-c", "echo daemon-boom >&2; exit 3"]);
    let err = ask_home_in(&home, dir.path(), "hi", AskKind::Ask, None, Cli, &launcher)
        .await
        .unwrap_err();
    let log = instance_log_in(dir.path(), home.id());
    let text = err.to_string();
    assert!(matches!(err, AskDaemonError::StartFailed { .. }), "{text}");
    assert!(text.contains(&log.display().to_string()), "{text}");
    assert!(text.contains("daemon-boom"), "{text}");
    assert!(text.contains('3'), "{text}");
}

#[tokio::test]
async fn a_daemon_that_never_gets_ready_is_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let launcher = DaemonLauncher::program("/bin/sh")
        .with_args(["-c", "exec sleep 30"])
        .with_budget(Duration::from_millis(300));
    let err = ask_home_in(&home, dir.path(), "hi", AskKind::Ask, None, Cli, &launcher)
        .await
        .unwrap_err();
    assert!(matches!(err, AskDaemonError::StartTimeout { .. }), "{err}");
    assert!(err.to_string().contains("its log is"), "{err}");
}

#[test]
fn a_request_without_a_usage_log_is_unchanged_on_the_wire() {
    // #12518: option off, the client sends the pre-#12518 request bytes
    // plus, since #12453, the `ta ask` origin.
    assert_eq!(
        super::client::request_line("hi", None, AskKind::Ask).unwrap(),
        (
            "{\"protocol\":1,\"question\":\"hi\",\"origin\":\"cli\"}\n".to_string(),
            1
        )
    );
    let (with, _) =
        super::client::request_line("hi", Some(PathBuf::from("/tmp/u.jsonl")), AskKind::Ask)
            .unwrap();
    let value: Value = serde_json::from_str(&with).unwrap();
    assert_eq!(value["usage_log"], "/tmp/u.jsonl", "{with}");
}

/// Send `line` on a fresh connection to `socket` and return the reply.
async fn raw_ask(socket: &Path, line: &str) -> Value {
    let stream = trusty_common::uds::connect_hardened(socket)
        .await
        .expect("connect");
    let (read, mut write) = stream.into_split();
    write.write_all(line.as_bytes()).await.unwrap();
    let mut reply = String::new();
    BufReader::new(read).read_line(&mut reply).await.unwrap();
    drop(write);
    serde_json::from_str(&reply).unwrap()
}

#[tokio::test]
async fn a_usage_log_in_the_request_reaches_the_daemons_engine() {
    // #12518: a daemon already running (warm reuse) never sees the client's
    // environment, so the path must arrive in the request; each ask logs only
    // where its own request says.
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let log = tmp.path().join("usage.jsonl");

    let (line, _) = super::client::request_line("First", Some(log.clone()), AskKind::Ask).unwrap();
    assert_eq!(raw_ask(&socket, &line).await["answer"], "one");
    let (line, _) = super::client::request_line("Second", None, AskKind::Ask).unwrap();
    assert_eq!(raw_ask(&socket, &line).await["answer"], "two");

    running.finish().await;
    let written = std::fs::read_to_string(&log).expect("usage log");
    let lines: Vec<Value> = written
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "only the first ask asked for a log: {written}"
    );
    assert_eq!(lines[0]["request_index"], 0);
    assert_eq!(lines[0]["cache_read_tokens"], 0);
}

#[tokio::test]
async fn a_thread_key_in_the_request_reaches_the_engine() {
    // #12453: the window's key is logged with its turn; a bad key is refused
    // before the model runs and logs nothing.
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let keyed = json!({"protocol": 1, "question": "First", "thread_key": "win-1"});
    assert_eq!(
        raw_ask(&socket, &format!("{keyed}\n")).await["answer"],
        "one"
    );
    let bad = json!({"protocol": 1, "question": "Second", "thread_key": "../x"});
    let reply = raw_ask(&socket, &format!("{bad}\n")).await;
    assert_eq!(reply["outcome"], "error", "{reply}");
    running.finish().await;
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].thread_key.as_deref(), Some("win-1"));
}

#[test]
fn an_old_format_request_still_parses() {
    // #12453: a request from a client before `kind` is a plain ask.
    let old: AskRequest = serde_json::from_str(r#"{"protocol":1,"question":"hi"}"#).unwrap();
    assert_eq!(old.kind, None);
    let brief: AskRequest =
        serde_json::from_str(r#"{"protocol":2,"question":"hi","kind":"brief"}"#).unwrap();
    assert_eq!(brief.kind, Some(AskKind::Brief));
    let line = serde_json::to_string(&brief).unwrap();
    assert_eq!(serde_json::from_str::<AskRequest>(&line).unwrap(), brief);
}

#[test]
fn a_brief_is_refused_by_a_version_1_daemon() {
    // #12453: a brief goes at version 2, which a pre-#12453 daemon (exactly
    // version 1, unknown fields dropped) refuses instead of running it on
    // the everyday model.
    let (line, sent) = super::client::request_line("hi", None, AskKind::Brief).unwrap();
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!((value["protocol"].clone(), sent), (json!(2), 2), "{line}");
    assert_eq!(value["kind"], "brief", "{line}");
    // The refusal such a daemon writes, in its own version 1.
    let old = r#"{"protocol":1,"daemon_pid":1,"outcome":"error","kind":"protocol_mismatch","message":"the client speaks protocol 2, this daemon speaks 1"}"#;
    let err = parse_reply(old, sent).unwrap_err();
    assert!(
        matches!(err, AskDaemonError::ProtocolMismatch { ours: 2, theirs: 1 }),
        "{err}"
    );
    assert!(err.to_string().contains("stop the old daemon"), "{err}");
}

#[tokio::test]
async fn a_brief_in_the_request_runs_on_the_brief_model() {
    // #12453: the kind reaches the daemon's engine; a plain ask on the same
    // daemon keeps the everyday model, and each reply echoes its version.
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let mut config = std::fs::read_to_string(home.config_path()).unwrap();
    config.push_str("[ask]\nmodel = \"everyday/m\"\nbrief_model = \"brief/m\"\n");
    std::fs::write(home.config_path(), config).unwrap();
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let (line, _) = super::client::request_line("First", None, AskKind::Brief).unwrap();
    let reply = raw_ask(&socket, &line).await;
    assert_eq!(
        (reply["answer"].clone(), reply["protocol"].clone()),
        (json!("one"), json!(2))
    );
    let (line, _) = super::client::request_line("Second", None, AskKind::Ask).unwrap();
    let reply = raw_ask(&socket, &line).await;
    assert_eq!(
        (reply["answer"].clone(), reply["protocol"].clone()),
        (json!("two"), json!(1))
    );

    running.finish().await;
    let models: Vec<String> = llm.requests().iter().map(|r| r.model.clone()).collect();
    assert_eq!(models, ["brief/m", "everyday/m"]);
}

/// Ruling C contract (#12453 M23): a request WITHOUT `thread` keeps today's
/// bytes, replays ask-turns.jsonl, appends to it, writes no thread file, and
/// gets today's reply shape.
#[tokio::test]
async fn a_request_without_a_thread_behaves_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let (line, sent) = super::client::request_line("First", None, AskKind::Ask).unwrap();
    // #12453: today's bytes plus the `ta ask` origin, which every request
    // from this client now names.
    assert_eq!(
        (line.as_str(), sent),
        (
            "{\"protocol\":1,\"question\":\"First\",\"origin\":\"cli\"}\n",
            1
        )
    );
    let reply = raw_ask(&socket, &line).await;
    let mut keys: Vec<&str> = reply
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["answer", "daemon_pid", "outcome", "protocol"],
        "{reply}"
    );
    assert_eq!(
        (reply["protocol"].clone(), reply["outcome"].clone()),
        (json!(1), json!("answer"))
    );
    let (line, _) = super::client::request_line("Second", None, AskKind::Ask).unwrap();
    assert_eq!(raw_ask(&socket, &line).await["answer"], "two");
    running.finish().await;

    let turns = TurnLog::for_home(&home).read().unwrap();
    let asked: Vec<&str> = turns.iter().map(|t| t.question.as_str()).collect();
    assert_eq!(asked, ["First", "Second"]);
    let second = &llm.requests()[1];
    let roles: Vec<&str> = second.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        roles,
        ["system", "user", "assistant", "user"],
        "the log was replayed"
    );
    assert_eq!(second.messages[1].content.as_deref(), Some("First"));
    assert!(
        !home
            .stores_dir()
            .join(crate::ask::threads::THREADS_DIR)
            .exists()
    );
}

/// #12453 M23: a thread request goes at version 3, which a version-2 daemon
/// refuses; this daemon answers it in the thread file and leaves
/// ask-turns.jsonl alone.
#[tokio::test]
async fn a_thread_request_goes_at_version_3_and_writes_only_its_thread() {
    let thread = crate::ask::ThreadRef {
        origin: crate::ask::Origin::Architect,
        key: "d-9".into(),
    };
    let (line, sent) =
        super::client::thread_request_line("Decide.", None, AskKind::Ask, Some(&thread), Some(Mcp))
            .unwrap();
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(sent, THREAD_PROTOCOL_VERSION);
    assert_eq!(value["protocol"], 3, "{line}");
    assert_eq!(
        value["thread"],
        json!({"origin": "architect", "key": "d-9"}),
        "{line}"
    );
    let old = r#"{"protocol":2,"daemon_pid":1,"outcome":"error","kind":"protocol_mismatch","message":"m"}"#;
    assert!(matches!(
        parse_reply(old, sent).unwrap_err(),
        AskDaemonError::ProtocolMismatch { ours: 3, theirs: 2 }
    ));

    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("Named the blocker.")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let reply = raw_ask(&socket, &line).await;
    assert_eq!(
        (reply["answer"].clone(), reply["protocol"].clone()),
        (json!("Named the blocker."), json!(3))
    );
    // The same key again: the stored reply, no second model call.
    assert_eq!(
        raw_ask(&socket, &line).await["answer"],
        "Named the blocker."
    );
    running.finish().await;

    assert_eq!(llm.requests().len(), 1);
    assert!(
        !TurnLog::for_home(&home).path().exists(),
        "no ask-turns.jsonl line"
    );
    let stored = crate::ask::ThreadStore::for_home(&home)
        .load(&thread)
        .unwrap();
    assert_eq!(stored.expect("thread file").turns.len(), 1);
}

/// #12832 Dc4: a request naming a UI thread as `files_session` goes at
/// version 4; the turn's file lands in that thread's store, not in
/// `ta-ask:<id>`, and the reply names it in `files`.
#[tokio::test]
async fn a_files_session_request_saves_into_that_store_and_returns_its_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            crate::ask::SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": "# Teaser\n", "title": "teaser" }),
        ),
        text("Saved the teaser."),
    ]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let session = "thr_00000000000000ee";
    let request = json!({
        "protocol": FILES_PROTOCOL_VERSION,
        "question": "write a teaser",
        "files_session": session,
        // #12975: `save_markdown` is an owner-turn tool; no origin reads only.
        "origin": "cli",
    });
    let line = format!("{request}\n");
    let reply = raw_ask(&socket, &line).await;
    running.finish().await;

    assert_eq!(reply["protocol"], json!(4), "{reply}");
    assert_eq!(reply["files"], json!(["teaser.md"]), "{reply}");
    let store = crate::attachments::AttachmentStore::for_home(&home);
    let listed = store.list(session).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0]
            .stored_path
            .ends_with(format!("{session}/teaser.md"))
    );
    let default = crate::handoff::architect::ask_thread_id(home.id());
    assert!(
        store.list(&default).unwrap().is_empty(),
        "nothing in {default}"
    );
    // A reply with no saved file keeps its old bytes: no `files` key.
    let plain = AskReply {
        protocol: 1,
        daemon_pid: 1,
        outcome: ReplyOutcome::Answer { answer: "a".into() },
        files: Vec::new(),
        drafts: Vec::new(),
    };
    assert!(serde_json::to_value(&plain).unwrap().get("files").is_none());
}

/// #13525: an answer carrying a reply draft leaves the daemon with a
/// `drafts` entry: the blockquote text unchanged, its source, and filter A's
/// flag on the commitment, as char indices. With no tool call in the turn
/// there is no source text, so `thread_id` is null and no id is cited.
#[tokio::test]
async fn a_reply_with_a_draft_carries_its_flagged_drafts_on_the_wire() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let answer = "### Draft reply\n\n**For: Partner deck**\n\n> Hi Lena \u{2014}\n>\n> I'll include it.\n\n*Draft, not sent.*";
    let llm = Arc::new(Scripted::new(vec![text(answer)]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let reply = raw_ask(&socket, "{\"protocol\":1,\"question\":\"hello\"}\n").await;
    running.finish().await;

    assert_eq!(reply["outcome"], json!("answer"), "{reply}");
    let drafts = reply["drafts"].as_array().expect("drafts on the wire");
    assert_eq!(drafts.len(), 1, "{reply}");
    assert_eq!(
        drafts[0]["text"],
        json!("Hi Lena \u{2014}\n\nI'll include it.")
    );
    assert_eq!(
        drafts[0]["source"],
        json!({ "thread_id": null, "message_ids": [] })
    );
    assert_eq!(
        drafts[0]["flags"],
        json!([{ "start": 11, "end": 15, "rule": "commitment", "match": "I'll" }]),
        "{reply}"
    );
}

/// #12832 Dc4: a `files_session` that is not a UI thread id is a bad
/// request: no model call and no file, never a save into `ta-ask:<id>`.
#[tokio::test]
async fn an_invalid_files_session_is_refused_and_saves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("never sent")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    for bad in [
        json!("ta-ask:uat"),
        json!("../x"),
        json!("thr_XYZ"),
        json!(7),
    ] {
        let line = format!(
            "{}\n",
            json!({ "protocol": FILES_PROTOCOL_VERSION, "question": "q", "files_session": bad })
        );
        let reply = raw_ask(&socket, &line).await;
        assert_eq!(
            (reply["outcome"].clone(), reply["kind"].clone()),
            (json!("error"), json!("bad_request")),
            "{bad}: {reply}"
        );
    }
    running.finish().await;
    assert!(llm.requests().is_empty());
    // `ensure` makes the attachments folder; no session folder is in it.
    let sessions = std::fs::read_dir(home.attachments_dir()).unwrap().count();
    assert_eq!(sessions, 0);
}

/// A `MakeWriter` that keeps every formatted log line in memory.
#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// What the daemon's subscriber writes under `run::log_filter(rust_log)`
/// for AWS credential, SDK and own-crate events. Thread-local subscriber and
/// an explicit directive string: no global state, no env mutation.
fn emitted(rust_log: Option<&str>) -> String {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(super::run::log_filter(rust_log))
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(target: "aws_config::profile::credentials", "key-12654");
        tracing::warn!(target: "aws_config::profile::credentials", "warn-12654");
        tracing::info!(target: "aws_credential_types::provider", "provider-12654");
        tracing::info!(target: "aws_sdk_bedrockruntime::client", "sdk-12654");
        tracing::info!(target: "trusty_assistants::ask::daemon", "own-12654");
    });
    let bytes = capture.0.lock().expect("capture lock").clone();
    String::from_utf8(bytes).expect("utf8 log output")
}

/// REGRESSION (#12654): at the default level (`RUST_LOG` unset) and under
/// `RUST_LOG=info`, the AWS credential-provider INFO line that carries the
/// access key ID stays out of the ask-daemon log; AWS WARN and the daemon's
/// own INFO still show.
#[test]
fn aws_credential_info_stays_out_of_the_ask_daemon_log() {
    for rust_log in [None, Some("info")] {
        let out = emitted(rust_log);
        for leaked in ["key-12654", "provider-12654", "sdk-12654"] {
            assert!(
                !out.contains(leaked),
                "{rust_log:?}: {leaked} leaked: {out}"
            );
        }
        assert!(
            out.contains("warn-12654"),
            "{rust_log:?}: AWS WARN must show: {out}"
        );
        assert!(
            out.contains("own-12654"),
            "{rust_log:?}: own INFO must show: {out}"
        );
    }
}

/// An operator's explicit `aws` or `aws_config` directive opens the target it
/// names; an unparsable `RUST_LOG` falls back to `info` with the guard.
#[test]
fn an_explicit_aws_directive_is_honoured_and_a_bad_rust_log_keeps_the_guard() {
    assert!(emitted(Some("info,aws=info")).contains("key-12654"));
    let out = emitted(Some("info,aws_config=info"));
    assert!(out.contains("key-12654"), "aws_config opt-in: {out}");
    assert!(!out.contains("sdk-12654"), "siblings stay guarded: {out}");
    let out = emitted(Some("info,aws_config=notalevel"));
    assert!(
        !out.contains("key-12654"),
        "fallback keeps the guard: {out}"
    );
    assert!(out.contains("own-12654"), "fallback is info: {out}");
}

/// Why: #13116 — launchd restarts a daemon only on a non-zero exit, so only
/// a stop, an idle release and a busy bind may exit 0.
/// Test: itself.
#[test]
fn the_exit_code_keeps_only_stop_idle_and_busy_terminal() {
    use super::run::{DaemonExit, EXIT_MARKER_UNREADABLE, EXIT_SIGNALLED};
    assert_eq!(DaemonExit::Idle.exit_code(), 0);
    assert_eq!(DaemonExit::Busy.exit_code(), 0);
    assert_eq!(DaemonExit::Stopped.exit_code(), 0);
    assert_eq!(
        DaemonExit::StopMarkerUnreadable.exit_code(),
        EXIT_MARKER_UNREADABLE
    );
    assert_ne!(EXIT_MARKER_UNREADABLE, 0);
    assert_eq!(DaemonExit::Shutdown.exit_code(), EXIT_SIGNALLED);
}

/// #12655: the ready line names epoch ms and pid, and none of the substrings
/// the serving/exit parsers match.
#[test]
fn the_ready_log_line_carries_epoch_ms_and_pid() {
    let line = super::run::ready_log_line("e2e", 42, 1_733_350_000_123);
    assert_eq!(line, "ask daemon `e2e`: ready at 1733350000123 ms, pid 42");
    for parsed in [": serving ", " as pid ", ": pid ", " exited ("] {
        assert!(!line.contains(parsed), "{parsed:?} in {line}");
    }
}

/// Serve with `mcp` as the daemon's shared MCP set, as `run_daemon` does.
async fn serve_sharing(socket: &Path, factory: EngineFactory, mcp: SharedMcp) -> Running {
    serve_with(socket, factory, own_uid(), None, mcp).await
}

/// #12453: a stdio MCP server that logs its pid to `pids` and answers the
/// handshake. The first one then reads 4 KiB into `partial` and stops
/// reading, so a larger request blocks mid-write; later ones answer each
/// `tools/call` with `fresh-gen-<n>`, `n` being their start count.
fn generation_server(pids: &Path, partial: &Path) -> String {
    format!(
        r#"#!/bin/sh
echo $$ >> '{pids}'
gen=$(wc -l < '{pids}' | tr -d ' ')
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}},"serverInfo":{{"name":"fake","version":"0.1.0"}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"search","description":"fake","inputSchema":{{"type":"object","properties":{{}}}}}}]}}}}\n' "$id"
      if [ "$gen" = 1 ]; then head -c 4096 > '{partial}'; exec sleep 3600; fi
      ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"fresh-gen-%s"}}]}}}}\n' "$id" "$gen"
      ;;
  esac
done
"#,
        pids = pids.display(),
        partial = partial.display(),
    )
}

/// True once `pid` no longer runs (gone, or a zombie awaiting its reaper).
fn process_gone(pid: &str) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    stat.trim().is_empty() || stat.trim_start().starts_with('Z')
}

/// Poll `ready` every 20 ms for at most `bound`.
async fn until(bound: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + bound;
    while tokio::time::Instant::now() < deadline {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ready()
}

/// #12453: a hang-up while a large MCP tool call is half written drops the
/// daemon's shared MCP set: the old stdio child is killed, and the next ask
/// starts a fresh one whose tool call answers, instead of writing behind the
/// old child's partial frame.
#[tokio::test]
async fn a_hang_up_mid_tool_call_replaces_the_shared_mcp_set() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let (pids, partial) = (tmp.path().join("pids"), tmp.path().join("partial"));
    let script = tmp.path().join("trusty-search.sh");
    trusty_common::exec_stub::write_executable(&script, generation_server(&pids, &partial))
        .expect("write server");
    let servers = tmp.path().join("servers.toml");
    std::fs::write(
        &servers,
        format!(
            // #13633: an ask forwards no search to a server spawned with no `--index`.
            "[[servers]]\nname = \"trusty-search\"\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\nargs = [\"serve\", \"--index\", \"trusty-tools\"]\n",
            script.display().to_string()
        ),
    )
    .expect("write servers.toml");
    let tool = "mcp__trusty-search__search";
    let large = "x".repeat(1 << 20);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(tool, json!({ "query": large })),
        tool_call(tool, json!({ "query": "small" })),
        text("fresh answered"),
    ]));
    let mcp = SharedMcp::default();
    let factory: EngineFactory = {
        let (home, llm, mcp) = (home.clone(), Arc::clone(&llm), mcp.clone());
        Arc::new(move || {
            let llm: Arc<dyn InferenceAdapter> = llm.clone();
            Ok(AskEngine::new(home.clone(), llm)
                .with_mcp_config(servers.clone())
                .with_shared_mcp(mcp.clone()))
        })
    };
    let running = serve_sharing(&socket, factory, mcp).await;

    let mut stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let request = json!({ "protocol": PROTOCOL_VERSION, "question": "Search big" });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    let half_written = until(Duration::from_secs(10), || {
        std::fs::read_to_string(&partial).is_ok_and(|p| p.contains("tools/call"))
    })
    .await;
    assert!(half_written, "the large tool call reached the first child");
    let first_pid = std::fs::read_to_string(&pids).expect("pids");
    let first_pid = first_pid.lines().next().expect("first pid").to_string();
    drop(stream);

    let next = tokio::time::timeout(Duration::from_secs(20), ask_at(&socket, "Search again"))
        .await
        .expect("the next ask answered before the old child's call bound")
        .expect("the next ask is answered");
    assert_eq!(next, "fresh answered");
    let requests = llm.requests();
    let last = serde_json::to_string(&requests[2].messages).expect("serialise");
    assert!(
        last.contains("fresh-gen-2"),
        "a fresh child answered: {last}"
    );
    assert!(
        until(Duration::from_secs(5), || process_gone(&first_pid)).await,
        "the old MCP child {first_pid} still runs"
    );

    let summary = running.finish().await;
    assert_eq!((summary.abandoned, summary.answered), (1, 1), "{summary:?}");
}

/// #12945: a request without `client_surface` parses as before and keeps its
/// bytes; a value this build does not know parses as `Unknown`.
#[test]
fn a_request_without_a_client_surface_parses_and_an_unknown_one_is_unknown() {
    use crate::ask::ClientSurface;
    let old: AskRequest = serde_json::from_str(r#"{"protocol":1,"question":"hi"}"#).unwrap();
    assert_eq!(old.client_surface, None);
    assert_eq!(
        serde_json::to_string(&old).unwrap(),
        r#"{"protocol":1,"question":"hi"}"#
    );
    for (wire, parsed) in [
        ("ipad", ClientSurface::Ipad),
        ("tui", ClientSurface::Tui),
        ("foreign-client-secret", ClientSurface::Unknown),
    ] {
        let line = json!({"protocol": 1, "question": "hi", "client_surface": wire});
        let request: AskRequest = serde_json::from_value(line).unwrap();
        assert_eq!(request.client_surface, Some(parsed), "{wire}");
    }
}

/// #12945: `about_me` prints each request's own surface, `unknown` for an
/// absent or unrecognized one, and never the caller's text; the surface
/// reaches no model message.
#[tokio::test]
async fn about_me_reports_each_requests_surface_and_never_the_callers_text() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let cases = [
        (Some("ipad"), "ipad", "client_reported"),
        (Some("tui"), "tui", "client_reported"),
        (None, "unknown", "absent"),
        (Some("foreign-client-secret"), "unknown", "unrecognized"),
    ];
    let replies = cases
        .iter()
        .flat_map(|_| [tool_call("about_me", json!({})), text("here it is")])
        .collect();
    let llm = Arc::new(Scripted::new(replies));
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    for (index, (surface, expected, source)) in cases.into_iter().enumerate() {
        let question = "How am I connecting?";
        let mut wire = json!({"protocol": 1, "question": question, "thread_key": "testchat"});
        if let Some(surface) = surface {
            wire["client_surface"] = json!(surface);
        }
        let reply = raw_ask(&socket, &format!("{wire}\n")).await;
        assert_eq!(reply["answer"], "here it is", "{reply}");
        let requests = llm.requests();
        let first = &requests[2 * index];
        let offered = first.tools.as_ref().expect("tools");
        assert!(offered.iter().any(|t| t.function.name == "about_me"));
        assert!(!first.messages.iter().any(|m| {
            let content = m.content.as_deref().unwrap_or("");
            content.contains("client_surface") || content.contains("foreign-client-secret")
        }));
        let called = &requests[2 * index + 1];
        let result = called.messages.iter().find(|m| m.role == "tool").unwrap();
        let payload: Value = serde_json::from_str(result.content.as_deref().unwrap()).unwrap();
        let turn = &payload["turn"];
        assert_eq!(turn["client_surface"], expected, "{payload}");
        assert_eq!(turn["client_surface_source"], source, "{payload}");
        // No origin was sent; the origin is its own field, never the surface.
        assert_eq!(turn["origin"], "none");
        assert_eq!(turn["assistant"], "izzie");
        assert_eq!(turn["request_kind"], "ask");
        assert_eq!(payload["model"]["model"], first.model);
        let thread = turn["thread_id"].as_str().unwrap();
        assert!(thread.ends_with(":testchat"), "{thread}");
        assert!(!payload.to_string().contains("foreign-client-secret"));
    }
    running.finish().await;
}

/// Why: #12453 criterion 1 — a goal reaches the model on the next daemon's
/// first ask after an idle exit; nothing about it lived only in memory.
/// Test: itself.
#[tokio::test]
async fn agenda_reaches_the_model_after_an_idle_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let now = chrono::Utc::now();
    crate::lifecycle::agenda::add_goal(&home, "GOAL-AFTER-IDLE-9021", now).unwrap();
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    for round in 0..2 {
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        let running = serve(
            &socket,
            factory(&home, &llm, empty_servers(&tmp)),
            own_uid(),
            None,
        )
        .await;
        ask_at(&socket, "what am I working on?")
            .await
            .expect("answer");
        let summary = running.finish().await;
        assert_eq!(summary.exit, ServeExit::Idle, "round {round}");
        assert!(
            !socket.exists(),
            "round {round}: idle exit removed the socket"
        );
        let system = llm.requests()[0].messages[0]
            .content
            .clone()
            .unwrap_or_default();
        assert!(
            system.contains("\"GOAL-AFTER-IDLE-9021\""),
            "round {round}: {system}"
        );
    }
}

/// Why: #12453 criterion 3 — a daemon already serving when the instance is
/// stopped refuses its next ask with the reason, and writes no turn.
/// Test: itself.
#[tokio::test]
async fn a_running_daemon_refuses_the_next_ask_once_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("first"), text("never")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    assert_eq!(ask_at(&socket, "before").await.expect("answer"), "first");
    std::fs::write(crate::lifecycle::marker_path(&home), b"{}").unwrap();
    let err = ask_at(&socket, "after").await.unwrap_err();
    assert!(matches!(err, AskDaemonError::Ask(_)), "{err}");
    assert!(err.to_string().contains("is stopped"), "{err}");
    let summary = running.finish().await;
    assert_eq!((summary.answered, summary.failed), (1, 1), "{summary:?}");
    assert_eq!(llm.requests().len(), 1, "the model was not called again");
    assert_eq!(TurnLog::for_home(&home).read().unwrap().len(), 1);
}

/// Why: #12453 criterion 3 — the client refuses a stopped instance before it
/// connects or starts anything, naming the reason.
/// Test: itself.
#[tokio::test]
async fn the_client_refuses_a_stopped_instance_before_any_start() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    std::fs::write(crate::lifecycle::marker_path(&home), b"{}").unwrap();
    let launcher = DaemonLauncher::program("/nonexistent/ta-should-not-run");
    let root = home.path().parent().unwrap().to_path_buf();
    let err = ask_instance(Some(&root), "izzie", "hi", AskKind::Ask, Cli, &launcher)
        .await
        .unwrap_err();
    assert!(matches!(err, AskDaemonError::Stopped(_)), "{err}");
    assert!(err.to_string().contains("is stopped"), "{err}");
}
