//! The Assistant Runner in process, offline (#12951).
//!
//! Why: hosting, idle, isolation, overlap, failure and restart rules are
//! proven here against real Unix sockets and the scripted adapter. The built
//! binary's signals, readiness and LaunchAgent are in `tests/runner.rs`.
//! Every test bounds its waits and stops its Runner.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::log::{InstanceLog, RoutedWriter, Sink, inherit, scope};
use super::*;
use crate::ask::AskEngine;
use crate::ask::daemon::{EngineFactory, ask_at, instance_socket_in};
use crate::ask::tests::{Scripted, empty_servers, text};
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// A short directory under `/tmp`, so socket paths fit `sun_path` on macOS.
fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ta-r-")
        .tempdir_in("/tmp")
        .expect("tempdir")
}

/// Fast retries, so a failing instance retries several times in a test.
const FAST: Backoff = Backoff {
    first: Duration::from_millis(10),
    cap: Duration::from_millis(40),
};

/// A home for `id` under `root` whose instructions carry `marker`.
pub(crate) fn home_with(root: &Path, id: &str, marker: &str) -> AssistantHome {
    let id = AssistantInstanceId::new(id).expect("valid id");
    let home = AssistantHome::under(root.join("trusty-agents"), id);
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), format!("You are {marker}.\n")).expect("write");
    home
}

/// An engine factory over `home` answering with `llm`.
pub(crate) fn factory_for(
    home: &AssistantHome,
    llm: &Arc<Scripted>,
    servers: PathBuf,
) -> EngineFactory {
    let (home, llm) = (home.clone(), Arc::clone(llm));
    Arc::new(move || {
        let llm: Arc<dyn trusty_code::llm::InferenceAdapter> = llm.clone();
        Ok(AskEngine::new(home.clone(), llm).with_mcp_config(servers.clone()))
    })
}

/// An [`Instance`] at `socket`, logging to `log`.
pub(crate) fn instance_at(
    id: &str,
    socket: PathBuf,
    factory: EngineFactory,
    log: InstanceLog,
) -> Instance {
    Instance {
        id: id.to_string(),
        socket,
        factory,
        mcp: crate::ask::SharedMcp::default(),
        log: Arc::new(log),
    }
}

/// A running Runner; [`Hosted::finish`] stops it.
pub(crate) struct Hosted {
    task: JoinHandle<Vec<InstanceSummary>>,
    stop: Option<oneshot::Sender<()>>,
}

impl Hosted {
    /// Host `instances` and return once every one made its first attempt.
    pub(crate) async fn start(instances: Vec<Instance>, backoff: Backoff) -> Self {
        let (hosted, ready) = Self::spawn(instances, backoff, MIN_STABLE);
        tokio::time::timeout(Duration::from_secs(20), ready)
            .await
            .expect("ready in time")
            .expect("ready sent");
        hosted
    }

    /// Host `instances` without waiting; the readiness receiver.
    fn spawn(
        instances: Vec<Instance>,
        backoff: Backoff,
        min_stable: Duration,
    ) -> (Self, oneshot::Receiver<()>) {
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let options = HostOptions {
            own_uid: trusty_common::uds::self_uid(),
            backoff,
            min_stable,
        };
        let shutdown = async move {
            let _ = stop_rx.await;
        };
        let task = tokio::spawn(host(instances, options, ready_tx, shutdown));
        let hosted = Self {
            task,
            stop: Some(stop_tx),
        };
        (hosted, ready_rx)
    }

    /// Stop the Runner; every instance's summary.
    pub(crate) async fn finish(mut self) -> Vec<InstanceSummary> {
        self.stop.take();
        tokio::time::timeout(Duration::from_secs(20), self.task)
            .await
            .expect("runner stops")
            .expect("join")
    }
}

/// Send one raw request line to `socket`, keeping the write half open; the
/// reply as JSON.
async fn raw_ask(socket: &Path, question: &str) -> Value {
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .expect("connect");
    let (read, mut write) = stream.into_split();
    let line = format!(
        "{}\n",
        serde_json::json!({"protocol": 1, "question": question})
    );
    write.write_all(line.as_bytes()).await.expect("send");
    let mut reply = String::new();
    BufReader::new(read)
        .read_line(&mut reply)
        .await
        .expect("reply");
    serde_json::from_str(&reply).expect("json reply")
}

/// Two instances under one temp root, each scripted with `replies`.
struct Pair {
    _tmp: tempfile::TempDir,
    dir: tempfile::TempDir,
    homes: Vec<AssistantHome>,
    llms: Vec<Arc<Scripted>>,
    instances: Vec<Instance>,
}

fn pair(make: impl Fn(&str) -> Scripted) -> Pair {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = short_dir();
    let servers = empty_servers(&tmp);
    let (mut homes, mut llms, mut instances) = (Vec::new(), Vec::new(), Vec::new());
    for id in ["alpha", "beta"] {
        let home = home_with(tmp.path(), id, &format!("MARKER-{id}"));
        let llm = Arc::new(make(id));
        let socket = instance_socket_in(dir.path(), home.id());
        let factory = factory_for(&home, &llm, servers.clone());
        instances.push(instance_at(id, socket, factory, InstanceLog::stderr()));
        homes.push(home);
        llms.push(llm);
    }
    Pair {
        _tmp: tmp,
        dir,
        homes,
        llms,
        instances,
    }
}

#[test]
fn backoff_doubles_and_stays_under_the_cap() {
    let b = Backoff::DEFAULT;
    assert_eq!(b.delay(1), Duration::from_secs(1));
    assert_eq!(b.delay(2), Duration::from_secs(2));
    assert_eq!(b.delay(6), Duration::from_secs(32));
    assert_eq!(b.delay(7), Duration::from_secs(60));
    assert_eq!(b.delay(u32::MAX), Duration::from_secs(60));
}

/// AC1: one process answers each instance on its own socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_answer_through_one_process() {
    let p = pair(|id| {
        Scripted::new(vec![
            text(&format!("from {id}")),
            text(&format!("again {id}")),
        ])
    });
    let sockets: Vec<PathBuf> = p.instances.iter().map(|i| i.socket.clone()).collect();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    assert_eq!(
        ask_at(&sockets[0], "hi").await.expect("alpha"),
        "from alpha"
    );
    assert_eq!(ask_at(&sockets[1], "hi").await.expect("beta"), "from beta");
    for (socket, id) in sockets.iter().zip(["alpha", "beta"]) {
        let reply = raw_ask(socket, "pid?").await;
        assert_eq!(reply["answer"], format!("again {id}"), "{reply}");
        assert_eq!(reply["daemon_pid"], std::process::id(), "{reply}");
    }
    let summaries = hosted.finish().await;
    assert_eq!(
        summaries
            .iter()
            .map(|s| (s.serves, s.answered))
            .collect::<Vec<_>>(),
        [(1, 2), (1, 2)]
    );
    assert!(
        sockets.iter().all(|s| !s.exists()),
        "sockets removed on stop"
    );
    drop(p.dir);
}

/// Must 3 (wake on receipt): the lease is never released, so an instance
/// with no connection and nothing in flight keeps serving.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runner_instance_never_exits_idle() {
    let p = pair(|_| Scripted::new(vec![text("one"), text("two")]));
    let socket = p.instances[0].socket.clone();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    assert_eq!(ask_at(&socket, "q").await.expect("first"), "one");
    // Idle: no connection open, nothing in flight. A per-instance daemon
    // whose lease is released exits here.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(socket.exists(), "still bound after the idle window");
    assert_eq!(ask_at(&socket, "q").await.expect("second"), "two");
    let summaries = hosted.finish().await;
    assert_eq!(summaries[0].serves, 1, "never restarted: {summaries:?}");
    assert_eq!(summaries[0].failures, 0, "{summaries:?}");
}

/// A bind that fails is retried with backoff; the other instance serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_instance_failing_leaves_the_others_serving() {
    let mut p = pair(|_| Scripted::new(vec![text("still here")]));
    // A regular file where the socket's directory should be: bind fails.
    let blocker = p.dir.path().join("not-a-dir");
    std::fs::write(&blocker, b"file").expect("blocker");
    p.instances[0].socket = blocker.join("trusty-agents-alpha.sock");
    let good = p.instances[1].socket.clone();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    assert_eq!(ask_at(&good, "q").await.expect("beta"), "still here");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let summaries = hosted.finish().await;
    assert_eq!(summaries[0].serves, 0, "{summaries:?}");
    assert!(summaries[0].failures >= 2, "retried: {summaries:?}");
    assert_eq!((summaries[1].serves, summaries[1].answered), (1, 1));
}

/// A panic in one instance's task restarts that instance alone, and its
/// log names the failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_instance_restarts_alone() {
    let mut p = pair(|_| Scripted::new(vec![text("recovered")]));
    let log_path = p.dir.path().join("alpha.log");
    let calls = Arc::new(AtomicUsize::new(0));
    let inner = Arc::clone(&p.instances[0].factory);
    let counted = Arc::clone(&calls);
    p.instances[0].factory = Arc::new(move || {
        // The first call is the MCP warm-up of the first serve.
        assert!(
            counted.fetch_add(1, Ordering::SeqCst) > 0,
            "injected instance panic"
        );
        inner()
    });
    p.instances[0].log = Arc::new(InstanceLog::at(&log_path));
    let socket = p.instances[0].socket.clone();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(a) = ask_at(&socket, "q").await {
                break a;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("alpha back");
    assert_eq!(answer, "recovered");
    let summaries = hosted.finish().await;
    assert!(summaries[0].failures >= 1, "{summaries:?}");
    let log = std::fs::read_to_string(&log_path).expect("log");
    assert!(
        log.contains("runner `alpha`: instance task failed"),
        "{log}"
    );
    assert!(log.contains("runner `alpha`: serving "), "{log}");
}

/// Each instance's engine reads its own home: its instructions reach only
/// its own model, and its turn lands only in its own turn log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_instances_with_different_configs_each_see_their_own_settings() {
    let p = pair(|_| Scripted::new(vec![text("ok")]));
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    for i in &p.instances {
        ask_at(&i.socket, "who are you").await.expect("answer");
    }
    hosted.finish().await;
    for (n, (llm, home)) in p.llms.iter().zip(&p.homes).enumerate() {
        let own = format!("MARKER-{}", home.id());
        let other = format!("MARKER-{}", p.homes[1 - n].id());
        let requests = llm.requests();
        let system = requests[0].messages[0].content.clone().unwrap_or_default();
        assert!(system.contains(&own), "{own} missing");
        assert!(!system.contains(&other), "{other} leaked into {own}");
        let turns =
            std::fs::read_to_string(home.path().join("stores/ask-turns.jsonl")).expect("turn log");
        assert_eq!(turns.lines().count(), 1, "{turns}");
    }
}

/// Each instance has its own ask lock, so an ask to one does not wait for
/// an ask to the other (server.rs ask lock is per serve).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asks_to_two_instances_overlap() {
    const DELAY: Duration = Duration::from_millis(600);
    let starts: Arc<Mutex<Vec<(String, Instant)>>> = Arc::default();
    let ends: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let p = pair(|id| {
        let (starts, id) = (Arc::clone(&starts), id.to_string());
        let ends = Arc::clone(&ends);
        Scripted::new(vec![text("slow")])
            .delayed(DELAY)
            .on_call(move || {
                starts
                    .lock()
                    .expect("lock")
                    .push((id.clone(), Instant::now()))
            })
            .on_reply(move || ends.lock().expect("lock").push(Instant::now()))
    });
    let sockets: Vec<PathBuf> = p.instances.iter().map(|i| i.socket.clone()).collect();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    let (a, b) = tokio::join!(ask_at(&sockets[0], "q"), ask_at(&sockets[1], "q"));
    assert_eq!(
        (a.expect("a"), b.expect("b")),
        ("slow".into(), "slow".into())
    );
    hosted.finish().await;
    let starts = starts.lock().expect("lock").clone();
    let ends = ends.lock().expect("lock").clone();
    assert_eq!((starts.len(), ends.len()), (2, 2), "{starts:?} {ends:?}");
    let gap = starts[0].1.max(starts[1].1) - starts[0].1.min(starts[1].1);
    assert!(
        gap < DELAY,
        "the second model call began after the first ended: {gap:?}"
    );
    // #13276: time the two model calls only; the turn-log fsync after each
    // reply stalls on a shared disk and is not part of the overlap.
    let span = ends[0].max(ends[1]) - starts[0].1.min(starts[1].1);
    assert!(span < DELAY * 2, "serialised: {span:?}");
}

/// A line written inside an instance's scope, or a task spawned from it
/// through `inherit`, lands in that instance's log only.
#[tokio::test]
async fn each_instance_logs_to_its_own_file() {
    use std::io::Write as _;
    use tracing_subscriber::fmt::MakeWriter as _;
    let dir = tempfile::tempdir().expect("dir");
    let (a, b) = (dir.path().join("a.log"), dir.path().join("b.log"));
    let log_a = Arc::new(InstanceLog::at(&a));
    let log_b = Arc::new(InstanceLog::at(&b));
    scope(Arc::clone(&log_a), async {
        let _ = RoutedWriter.make_writer().write_all(b"event-a\n");
        tokio::spawn(inherit(async {
            let _ = RoutedWriter.make_writer().write_all(b"spawned-a\n");
        }))
        .await
        .expect("join");
    })
    .await;
    scope(log_b, async {
        let _ = RoutedWriter.make_writer().write_all(b"event-b\n");
    })
    .await;
    log_a.line("line-a");
    let read = |p: &Path| std::fs::read_to_string(p).expect("log");
    assert_eq!(read(&a), "event-a\nspawned-a\nline-a\n");
    assert_eq!(read(&b), "event-b\n");
}

/// Fail-Open Check: a log that cannot be written does not lose the line or
/// panic; it falls back to stderr.
#[test]
fn an_unwritable_log_falls_back_without_panicking() {
    let dir = tempfile::tempdir().expect("dir");
    let log = InstanceLog::at(dir.path().join("missing-dir/x.log"));
    // #12951 fix round: the line reached the fallback sink. Its bytes on
    // stderr are asserted by `an_unwritable_instance_log_falls_back_to_stderr`.
    assert_eq!(log.line("still reported"), Sink::Stderr);
    let ok = InstanceLog::at(dir.path().join("ok.log"));
    assert_eq!(ok.line("written"), Sink::File);
    assert!(!dir.path().join("missing-dir").exists());
    assert_eq!(
        log.path(),
        Some(dir.path().join("missing-dir/x.log").as_path())
    );
}

#[test]
fn only_a_stable_serve_resets_the_failure_count() {
    let stable = Duration::from_secs(60);
    assert_eq!(failures_after_serve(5, Duration::from_secs(60), stable), 1);
    assert_eq!(
        failures_after_serve(5, Duration::from_secs(3600), stable),
        1
    );
    assert_eq!(
        failures_after_serve(5, Duration::from_millis(10), stable),
        6
    );
    assert_eq!(
        failures_after_serve(u32::MAX, Duration::ZERO, stable),
        u32::MAX
    );
}

/// #12951 fix round: a listener that fails right after every bind backs
/// off like a failed bind; each rebind re-spawns the MCP set, so a fixed
/// short retry would churn children for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flapping_listener_backs_off() {
    const SERVE: Duration = Duration::from_millis(20);
    let backoff = Backoff {
        first: Duration::from_millis(20),
        cap: Duration::from_millis(400),
    };
    let mut p = pair(|_| Scripted::new(vec![]));
    let warmups = Arc::new(AtomicUsize::new(0));
    let (inner, counted) = (Arc::clone(&p.instances[0].factory), Arc::clone(&warmups));
    p.instances[0].factory = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        inner()
    });
    p.instances[0].id = "flapper-backoff".to_string();
    fault::LISTENER_LOST
        .lock()
        .expect("lock")
        .push(("flapper-backoff".to_string(), SERVE));
    let (hosted, _ready) = Hosted::spawn(
        vec![p.instances[0].clone()],
        backoff,
        Duration::from_secs(10),
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    // #13327: a loaded host can leave the window short of the third serve;
    // wait on that observable condition instead of a longer sleep.
    let deadline = Instant::now() + Duration::from_secs(10);
    while warmups.load(Ordering::SeqCst) < 3 {
        assert!(Instant::now() < deadline, "the fault never ran 3 serves");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let summaries = hosted.finish().await;
    let s = &summaries[0];
    // Backing off: 20+40+80+160+320+400 ms of waits fill the window in about
    // seven serves. Reset at every bind, each cycle is ~40 ms: ~30 serves.
    assert!(s.serves >= 3, "the fault ran: {s:?}");
    assert!(
        s.serves <= 10,
        "the flapping listener did not back off: {s:?}"
    );
    // #13327: the stop can land inside a serve (or its MCP start), and that
    // serve ends by the stop, not by a lost listener, so it is no failure.
    // Every serve but that last one failed; none is left unaccounted for.
    assert!(
        s.failures == s.serves || s.failures + 1 == s.serves,
        "a serve ended without failing and without the stop: {s:?}"
    );
    // One MCP start per serve; the stop can land before the last start.
    let started = warmups.load(Ordering::SeqCst);
    assert!(
        started == s.serves || started + 1 == s.serves,
        "one MCP start per serve: {started} starts for {s:?}"
    );
}

/// #12951 fix round: the stop is not held behind a hung MCP start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_mcp_start_does_not_block_the_stop() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = short_dir();
    let home = home_with(tmp.path(), "hung", "MARKER-hung");
    // A stdio server that never answers the handshake (bounded at 10 s).
    let servers = tmp.path().join("servers.toml");
    std::fs::write(
        &servers,
        "[[servers]]\nname = \"trusty-memory\"\n[servers.transport]\ntype = \"stdio\"\ncommand = \"/bin/sleep\"\nargs = [\"30\"]\n",
    )
    .expect("servers.toml");
    let llm = Arc::new(Scripted::new(vec![]));
    let socket = instance_socket_in(dir.path(), home.id());
    let factory = factory_for(&home, &llm, servers);
    let instance = instance_at("hung", socket.clone(), factory, InstanceLog::stderr());
    let (hosted, ready) = Hosted::spawn(vec![instance], FAST, MIN_STABLE);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "never bound");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The MCP start is hung: no readiness yet.
    assert!(
        tokio::time::timeout(Duration::from_millis(500), ready)
            .await
            .is_err(),
        "the MCP start did not hang; the test proves nothing"
    );
    let began = Instant::now();
    let summaries = hosted.finish().await;
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "stop waited {:?}",
        began.elapsed()
    );
    assert_eq!(summaries[0].serves, 1, "{summaries:?}");
    assert!(!socket.exists(), "socket removed on stop");
}

/// #12951 fix round: a restart loop repeating the same lines adds nothing;
/// a changed line is written.
#[test]
fn a_repeated_line_is_written_once_per_state_change() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("x.log");
    let log = InstanceLog::at(&path);
    for _ in 0..5 {
        let _ = log.line_once("not hosted (stopped)");
        let _ = log.line_once("not started (none)");
    }
    assert_eq!(log.line_once("not hosted (stopped)"), None);
    assert_eq!(log.line_once("not hosted (other)"), Some(Sink::File));
    let text = std::fs::read_to_string(&path).expect("log");
    assert_eq!(
        text,
        "not hosted (stopped)\nnot started (none)\nnot hosted (other)\n"
    );
}
