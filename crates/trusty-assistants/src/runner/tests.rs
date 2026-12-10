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

use super::log::{InstanceLog, RoutedWriter, inherit, scope};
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
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let options = HostOptions {
            own_uid: trusty_common::uds::self_uid(),
            backoff,
        };
        let shutdown = async move {
            let _ = stop_rx.await;
        };
        let task = tokio::spawn(host(instances, options, ready_tx, shutdown));
        tokio::time::timeout(Duration::from_secs(20), ready_rx)
            .await
            .expect("ready in time")
            .expect("ready sent");
        Self {
            task,
            stop: Some(stop_tx),
        }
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
    let p = pair(|id| {
        let (starts, id) = (Arc::clone(&starts), id.to_string());
        Scripted::new(vec![text("slow")])
            .delayed(DELAY)
            .on_call(move || {
                starts
                    .lock()
                    .expect("lock")
                    .push((id.clone(), Instant::now()))
            })
    });
    let sockets: Vec<PathBuf> = p.instances.iter().map(|i| i.socket.clone()).collect();
    let hosted = Hosted::start(p.instances.clone(), FAST).await;
    let began = Instant::now();
    let (a, b) = tokio::join!(ask_at(&sockets[0], "q"), ask_at(&sockets[1], "q"));
    let took = began.elapsed();
    assert_eq!(
        (a.expect("a"), b.expect("b")),
        ("slow".into(), "slow".into())
    );
    hosted.finish().await;
    let starts = starts.lock().expect("lock").clone();
    assert_eq!(starts.len(), 2, "{starts:?}");
    let gap = starts[0].1.max(starts[1].1) - starts[0].1.min(starts[1].1);
    assert!(
        gap < DELAY,
        "the second model call began after the first ended: {gap:?}"
    );
    assert!(took < DELAY * 2, "serialised: {took:?}");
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
    log.line("still reported");
    assert!(!dir.path().join("missing-dir").exists());
    assert_eq!(
        log.path(),
        Some(dir.path().join("missing-dir/x.log").as_path())
    );
}
