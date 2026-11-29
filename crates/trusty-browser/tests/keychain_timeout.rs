//! #12110: a Keychain read that never answers is bounded and never hangs a socket.
//!
//! Every store here is a fake; nothing reaches a real Keychain.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::pyjson::Json;
use trusty_browser::vault::{BoundedKeyStore, KeyStore, MemoryKeyStore, VaultError};

/// The bound the tests use in place of `KEYCHAIN_GET_TIMEOUT`.
const BOUND: Duration = Duration::from_millis(150);
/// How long a test waits before it calls a call hung.
const HUNG: Duration = Duration::from_secs(3);

/// A store whose `get` blocks until the test drops `release`'s sender.
struct Blocking {
    calls: AtomicUsize,
    release: Mutex<mpsc::Receiver<()>>,
    /// #12232: one message per `get` entered, so a test can wait for the worker.
    started: Mutex<mpsc::Sender<()>>,
}

impl Blocking {
    fn new() -> (Arc<Blocking>, mpsc::Sender<()>) {
        let (store, release, _started) = Blocking::with_started();
        (store, release)
    }

    /// Also returns the receiver that gets one message each time `get` is entered.
    fn with_started() -> (Arc<Blocking>, mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let store = Blocking {
            calls: AtomicUsize::new(0),
            release: Mutex::new(rx),
            started: Mutex::new(started_tx),
        };
        (Arc::new(store), tx, started_rx)
    }
}

impl KeyStore for Blocking {
    fn get(&self, _: &str, _: &str) -> Result<Option<String>, VaultError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        let _ = started.send(());
        drop(started);
        let rx = self.release.lock().unwrap_or_else(|e| e.into_inner());
        let _ = rx.recv();
        Ok(Some("late".into()))
    }
    fn set(&self, _: &str, _: &str, _: &str) -> Result<(), VaultError> {
        Ok(())
    }
    fn delete(&self, _: &str, _: &str) -> Result<bool, VaultError> {
        Ok(false)
    }
}

/// `store.get` on another thread; a panic names a call that did not return within [`HUNG`].
fn get_within(store: &Arc<BoundedKeyStore>) -> (Result<Option<String>, VaultError>, Duration) {
    let (tx, rx) = mpsc::channel();
    let store = Arc::clone(store);
    std::thread::spawn(move || {
        let start = Instant::now();
        let r = store.get("svc", "acct");
        let _ = tx.send((r, start.elapsed()));
    });
    rx.recv_timeout(HUNG)
        .expect("get hung past the outer test timeout")
}

#[test]
fn a_blocked_get_returns_the_timeout_error_within_the_bound() {
    let (fake, _release) = Blocking::new();
    let store = Arc::new(BoundedKeyStore::new(fake, BOUND));
    let (got, took) = get_within(&store);
    assert!(
        matches!(got, Err(VaultError::KeychainTimeout(b)) if b == BOUND),
        "{got:?}"
    );
    assert!(took >= BOUND, "returned before the bound: {took:?}");
    assert!(took < BOUND * 4, "returned long after the bound: {took:?}");
}

#[test]
fn a_second_get_while_one_is_stuck_fails_fast_without_a_second_thread() {
    let (fake, release, started) = Blocking::with_started();
    let store = Arc::new(BoundedKeyStore::new(Arc::clone(&fake) as _, BOUND));
    let (first, _) = get_within(&store);
    assert!(
        matches!(first, Err(VaultError::KeychainTimeout(_))),
        "{first:?}"
    );
    // #12232: the bound can expire before the worker thread is scheduled, so
    // wait for it to enter the inner `get` before counting read threads.
    started
        .recv_timeout(HUNG)
        .expect("the first read thread never started");
    for _ in 0..3 {
        let (again, took) = get_within(&store);
        assert!(matches!(again, Err(VaultError::KeychainBusy)), "{again:?}");
        assert!(
            took < BOUND,
            "a stuck read made the next get wait: {took:?}"
        );
    }
    assert_eq!(
        fake.calls.load(Ordering::SeqCst),
        1,
        "a second read thread started"
    );
    // Once the stuck read returns the slot frees and the store answers again.
    drop(release);
    let deadline = Instant::now() + HUNG;
    loop {
        match get_within(&store).0 {
            Ok(v) => break assert_eq!(v.as_deref(), Some("late")),
            Err(VaultError::KeychainBusy) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            other => panic!("the slot never freed: {other:?}"),
        }
    }
}

/// #12240: a bound no runner's scheduling delay reaches, for the success path.
const NEVER: Duration = Duration::from_secs(3600);

/// A store that answers at once and records the thread each `get` ran on.
struct Answering {
    memory: MemoryKeyStore,
    threads: Mutex<Vec<std::thread::ThreadId>>,
}

impl KeyStore for Answering {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError> {
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        threads.push(std::thread::current().id());
        drop(threads);
        self.memory.get(service, account)
    }
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError> {
        self.memory.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError> {
        self.memory.delete(service, account)
    }
}

#[test]
fn an_answering_store_still_returns_its_value() {
    let fake = Arc::new(Answering {
        memory: MemoryKeyStore::new(),
        threads: Mutex::new(Vec::new()),
    });
    fake.set("svc", "acct", "value").expect("seed");
    // #12240: the bound counts from the call, worker start included, so a
    // 150 ms bound raced the scheduler on a loaded runner. This test asserts
    // the answer, not timing: `NEVER` leaves only a wrong or lost answer to fail.
    let store = BoundedKeyStore::new(Arc::clone(&fake) as _, NEVER);
    assert_eq!(
        store.get("svc", "acct").expect("get").as_deref(),
        Some("value")
    );
    // An absent key is still `None`, never conflated with a timeout.
    assert_eq!(store.get("svc", "other").expect("get"), None);
    // Both answers came through the bounded worker, never a direct inner call.
    let me = std::thread::current().id();
    let threads = fake.threads.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(threads.len(), 2, "{threads:?}");
    assert!(
        threads.iter().all(|t| *t != me),
        "an inner get ran on the caller: {threads:?}"
    );
}

struct Open;

impl HostCheck for Open {
    fn verify(
        &self,
        _: &std::os::unix::net::UnixStream,
        _: &std::path::Path,
    ) -> Result<(), HostRefused> {
        Ok(())
    }
}

async fn call(state: &std::path::Path, sock: &str, body: &str) -> Json {
    let mut s = UnixStream::connect(state.join(sock))
        .await
        .expect("connect");
    s.write_all(&(body.len() as u32).to_ne_bytes())
        .await
        .expect("head");
    s.write_all(body.as_bytes()).await.expect("body");
    let mut head = [0u8; 4];
    tokio::time::timeout(HUNG, s.read_exact(&mut head))
        .await
        .expect("the socket hung past the outer test timeout")
        .expect("reply");
    let mut reply = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut reply).await.expect("reply body");
    Json::parse(&reply).expect("json")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_keychain_read_answers_the_socket_with_an_error() {
    let dir = common::state_dir();
    let state = dir.path();
    let (fake, _release) = Blocking::new();
    let store = BoundedKeyStore::new(fake, BOUND);
    let mut options = BrokerOptions::new(state, Box::new(store));
    options.host_check = Arc::new(Open);
    let broker = Broker::start(options).expect("start");
    // `pair` seals the browser key, which reads the wrapping key from the store.
    // #12110: example.com is the leak guard's allowed placeholder domain.
    let pair = r#"{"op":"pair","profile":"0dcdaf05-6de3-4872-9ad0-186105244c23","email":"alpha@example.com","key":"bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418"}"#;
    let reply = call(state, "enrollment.sock", pair).await;
    assert_eq!(
        reply.get("error"),
        Some(&Json::from("EnrollmentFailed")),
        "{reply:?}"
    );
    // The broker lock is free again: another socket still answers at once.
    let listed = call(state, "operator.sock", r#"{"op":"pairings"}"#).await;
    assert_eq!(listed.get("ok"), Some(&Json::Bool(true)), "{listed:?}");
    broker.close().await;
}
