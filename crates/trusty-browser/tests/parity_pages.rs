//! Page-op parity: replay the Python 0.7.0 page-op capture against the Rust
//! broker and compare every reply, worker command and audit line byte for byte
//! (`tests/fixtures/frames_pages`, `audit_pages.jsonl`, `capture/capture_pages.py`).
//!
//! The capture is sequential: its driver played both the agents and the
//! worker, so each entry (`open`, `send`, `recv`, `close` on a named
//! connection) can be replayed in order. Randomness, the audit clock, the grant
//! clock and the page clocks are the same fixed seams the capture installed.

#[path = "parity_pages/attributes.rs"]
mod attributes;
#[path = "parity_pages/cancel.rs"]
mod cancel;
mod common;
#[path = "parity_pages/console.rs"]
mod console;
#[path = "parity_pages/headers.rs"]
mod headers;
#[path = "parity_pages/marks.rs"]
mod marks;
#[path = "parity_pages/omitted.rs"]
mod omitted;
#[path = "common/secrets.rs"]
mod secrets;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use common::{
    Det, Fixed, Ticks, fixture_key, fixture_service, fixtures, items, json, s, state_dir,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use trusty_browser::audit::Clock;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::entropy::Monotonic;
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::pyjson::Json;
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

/// The capture's seam: every enrollment caller passes the Chrome-host check.
struct Open;

impl HostCheck for Open {
    fn verify(&self, _: &std::os::unix::net::UnixStream, _: &Path) -> Result<(), HostRefused> {
        Ok(())
    }
}

/// A fixed clock (`pages.time.monotonic`, `pages.time.time` in the capture).
struct At(f64);

impl Monotonic for At {
    fn now(&self) -> f64 {
        self.0
    }
}

impl Clock for At {
    fn now(&self) -> f64 {
        self.0
    }
}

fn options(state: &Path, lease_clock: Arc<dyn Monotonic>) -> BrokerOptions {
    let store = MemoryKeyStore::new();
    let account = fs::canonicalize(state)
        .expect("canon")
        .to_string_lossy()
        .into_owned();
    store
        .set(&fixture_service(), &account, &fixture_key())
        .expect("key");
    let mut o = BrokerOptions::new(state, Box::new(store));
    o.service = fixture_service();
    o.audit_clock = Box::new(Ticks(AtomicU64::new(0)));
    o.entropy = Arc::new(Det::default());
    o.clock = Arc::new(Fixed);
    o.lease_clock = lease_clock;
    o.wall_clock = Arc::new(At(1_790_000_000.0));
    o.host_check = Arc::new(Open);
    o
}

async fn recv(s: &mut UnixStream) -> Vec<u8> {
    let mut head = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut head))
        .await
        .expect("reply in time")
        .expect("header");
    let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut body).await.expect("body");
    [head.to_vec(), body].concat()
}

fn entry_bytes(entry: &Json) -> Vec<u8> {
    fs::read(fixtures().join("frames_pages").join(s(entry, "file"))).expect("frame")
}

/// Replay the capture through the entry labelled `until` (all of it for `None`);
/// panics at the first frame that differs and returns the open connections.
async fn replay(state: &Path, until: Option<&str>) -> HashMap<String, UnixStream> {
    let index = json("frames_pages/index.json");
    let mut conns: HashMap<String, UnixStream> = HashMap::new();
    for entry in items(&index) {
        let conn = s(entry, "conn").to_owned();
        let label = entry.get("label").and_then(Json::as_str).map(str::to_owned);
        match s(entry, "action") {
            "open" => {
                let sock = UnixStream::connect(state.join(s(entry, "socket")))
                    .await
                    .expect("connect");
                conns.insert(conn, sock);
            }
            "send" => {
                let sock = conns.get_mut(&conn).expect("open conn");
                // A refusal sent before the request is read can close the socket first.
                let _ = sock.write_all(&entry_bytes(entry)).await;
            }
            "recv" => {
                let sock = conns.get_mut(&conn).expect("open conn");
                let got = recv(sock).await;
                let want = entry_bytes(entry);
                let label = s(entry, "label");
                assert_eq!(
                    String::from_utf8_lossy(&got[4..]),
                    String::from_utf8_lossy(&want[4..]),
                    "{label}"
                );
                assert_eq!(got, want, "{label} bytes");
            }
            "write" => {
                // #11363: the published manifest whose stamp the hello acknowledgement carries.
                let path = state.join(s(entry, "path"));
                fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                fs::write(path, entry_bytes(entry)).expect("write");
            }
            "close" => {
                conns.remove(&conn);
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            other => panic!("unknown action {other}"),
        }
        if until.is_some() && label.as_deref() == until {
            break;
        }
    }
    conns
}

/// Every page op, `release`, `switch`, the journal, each refusal and the
/// asset stamp in the hello acknowledgement answer as Python does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_ops_replay_byte_identically() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let conns = replay(state, None).await;
    assert!(conns.is_empty(), "every connection closed");
    broker.close().await;
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    let want = fs::read_to_string(fixtures().join("audit_pages.jsonl")).expect("fixture audit");
    let (got, want): (Vec<_>, Vec<_>) = (audit.lines().collect(), want.lines().collect());
    for (n, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "audit line {n}");
    }
    assert_eq!(got.len(), want.len(), "audit line count");
}

/// The select-without-`request_id` frames of the capture: `select` takes none,
/// so a malformed probe is `BrowserRefused` and an extra `request_id` is a bare
/// `InvalidRequest` (not the `field`-naming one).
#[test]
fn select_request_id_cases_match_the_capture() {
    let index = json("frames_pages/index.json");
    let reply = |label: &str| {
        let entry = items(&index)
            .iter()
            .find(|e| e.get("label").and_then(Json::as_str) == Some(label))
            .unwrap_or_else(|| panic!("{label}"));
        Json::parse(&entry_bytes(entry)[4..]).expect("json")
    };
    let bare = r#"{"ok":false,"error":"InvalidRequest"}"#;
    let refused = r#"{"ok":false,"error":"BrowserRefused"}"#;
    let named = r#"{"ok":false,"error":"InvalidRequest","field":"request_id"}"#;
    let dumps = |v: Json| v.dumps(false).expect("dumps");
    assert_eq!(dumps(reply("select-with-request-id-reply")), bare);
    assert_eq!(dumps(reply("select-malformed-probe-reply")), refused);
    for label in ["no", "empty", "int"] {
        let got = reply(&format!("page-click-{label}-request-id-reply"));
        assert_eq!(dumps(got), named, "{label}");
    }
}

/// A lease clock the test moves (f64 bits).
#[derive(Default)]
struct Settable(AtomicU64);

impl Settable {
    fn set(&self, t: f64) {
        self.0
            .store(t.to_bits(), std::sync::atomic::Ordering::SeqCst);
    }
}

impl Monotonic for Settable {
    fn now(&self) -> f64 {
        f64::from_bits(self.0.load(std::sync::atomic::Ordering::SeqCst))
    }
}

async fn send_json(sock: &mut UnixStream, frame: &str) {
    let body = frame.as_bytes();
    let mut raw = (body.len() as u32).to_ne_bytes().to_vec();
    raw.extend_from_slice(body);
    sock.write_all(&raw).await.expect("send");
}

async fn recv_json(sock: &mut UnixStream) -> Json {
    let raw = recv(sock).await;
    Json::parse(&raw[4..]).expect("json")
}

/// Answer one worker command with `result`; returns the command.
async fn answer(worker: &mut UnixStream, result: &str) -> Json {
    let cmd = recv_json(worker).await;
    let id = cmd.get("id").and_then(Json::as_str).expect("id").to_owned();
    let tab = cmd.get("tab").cloned().unwrap_or(Json::Null);
    let email = cmd
        .get("email")
        .and_then(Json::as_str)
        .expect("email")
        .to_owned();
    let reply = format!(
        r#"{{"id":"{id}","ok":true,"email":"{email}","result":{result},"tab":{}}}"#,
        tab.dumps(false).expect("tab")
    );
    send_json(worker, &reply).await;
    cmd
}

fn wire(v: &Json) -> String {
    v.dumps(false).expect("dumps")
}

/// A lease idle past its TTL frees the tab for another session, and its old
/// token answers `StaleLease`; a renewed lease does not expire.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_lease_frees_the_tab_for_another_session() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let broker =
        Broker::start(options(state, Arc::clone(&clock) as Arc<dyn Monotonic>)).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let lease = r#"{"op":"page_read","lease":"YtbbXmIbar4-E6OcqOQZedqh522fyHj2"}"#;
    let mut b = conns.remove("b").expect("b");
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    clock.set(5000.0 + 59.999);
    send_json(&mut b, r#"{"op":"select","tab":7}"#).await;
    assert_eq!(
        recv_json(&mut b).await.get("error"),
        Some(&Json::from("TabClaimed"))
    );
    clock.set(5000.0 + 60.0);
    send_json(&mut b, r#"{"op":"select","tab":7}"#).await;
    answer(
        &mut worker,
        r#"{"access":true,"document":"d","origin":"https://example.test","title":"t"}"#,
    )
    .await;
    let taken = recv_json(&mut b).await;
    assert_eq!(taken.get("ok"), Some(&Json::Bool(true)), "{}", wire(&taken));
    send_json(&mut a, lease).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"StaleLease"}"#
    );
    broker.close().await;
}

/// A result line that cannot be written ends the grant (`audit`): a mutating
/// op answers a journaled `OutcomeUnknown`, then the session hears `GrantEnded`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_result_line_ends_the_grant() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let click = r#"{"op":"page_click","lease":"WKYMQmzaE-9QA7jfA8GUGUSwUOcWzFEK","request_id":"rx","ref":"e1"}"#;
    send_json(&mut a, click).await;
    let cmd = recv_json(&mut worker).await;
    // The admitted line is written; make the log shared so the result line fails closed.
    let log = state.join("audit.jsonl");
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).expect("chmod");
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let reply = format!(
        r#"{{"id":"{id}","ok":true,"email":"alpha@example.test","result":{{"document":"d"}},"tab":7}}"#
    );
    send_json(&mut worker, &reply).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"OutcomeUnknown"}"#
    );
    send_json(&mut a, click).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"GrantEnded","reason":"audit"}"#
    );
    broker.close().await;
}

// #11371: emulation resets on every lease end. Each test below fails when its
// reset path is removed (`src/emulation.rs`).
const EMULATED: &str = r#"{"javascript":false,"color_scheme":"dark","width":1440,"height":900}"#;
const RESET: &str = r#"{"javascript":true,"color_scheme":null,"width":0,"height":0}"#;
const A_LEASE: &str = "WKYMQmzaE-9QA7jfA8GUGUSwUOcWzFEK";
const A_EARLY_LEASE: &str = "YtbbXmIbar4-E6OcqOQZedqh522fyHj2";

/// Emulate on `lease` and answer the worker; returns the agent's reply.
async fn emulate(agent: &mut UnixStream, worker: &mut UnixStream, lease: &str) -> Json {
    let frame = format!(
        r#"{{"op":"page_emulate","lease":"{lease}","javascript":false,"color_scheme":"dark","width":1440,"height":900}}"#
    );
    send_json(agent, &frame).await;
    let cmd = answer(worker, EMULATED).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_emulate")));
    assert_eq!(cmd.get("javascript"), Some(&Json::Bool(false)));
    assert_eq!(cmd.get("width"), Some(&Json::Int(1440)));
    recv_json(agent).await
}

/// The next worker command is the emulation reset of tab 7; answers it.
async fn expect_reset(worker: &mut UnixStream) {
    let cmd = answer(worker, RESET).await;
    assert_eq!(
        cmd.get("op"),
        Some(&Json::from("page_emulate")),
        "{}",
        wire(&cmd)
    );
    assert_eq!(cmd.get("tab"), Some(&Json::Int(7)));
    assert_eq!(cmd.get("javascript"), Some(&Json::Bool(true)));
    assert_eq!(cmd.get("color_scheme"), Some(&Json::Null));
    assert_eq!(cmd.get("width"), Some(&Json::Int(0)));
    assert_eq!(cmd.get("height"), Some(&Json::Int(0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_emulated_tab_resets_on_release() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let reply = emulate(&mut a, &mut worker, A_LEASE).await;
    assert_eq!(
        wire(&reply),
        r#"{"ok":true,"tab":7,"javascript":false,"color_scheme":"dark","width":1440,"height":900}"#
    );
    send_json(
        &mut a,
        &format!(r#"{{"op":"release","lease":"{A_LEASE}"}}"#),
    )
    .await;
    // The release answers only after the reset; the watcher alone would answer first.
    let early = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut a)).await;
    assert!(
        early.is_err(),
        "release answered before the emulation reset"
    );
    expect_reset(&mut worker).await;
    assert_eq!(wire(&recv_json(&mut a).await), r#"{"ok":true}"#);
    broker.close().await;
}

/// A lease that expired while its tab was emulated: the next `select` resets
/// the tab before it probes, so the new holder never sees the old state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_lease_resets_a_tab_left_emulated() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    let reply = emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    clock.set(5000.0 + 60.0);
    send_json(&mut b, r#"{"op":"select","tab":7}"#).await;
    expect_reset(&mut worker).await;
    let probe = answer(
        &mut worker,
        r#"{"access":true,"document":"d","origin":"https://example.test","title":"t"}"#,
    )
    .await;
    assert_eq!(probe.get("op"), Some(&Json::from("page_tab")));
    assert_eq!(recv_json(&mut b).await.get("ok"), Some(&Json::Bool(true)));
    broker.close().await;
}

/// An emulated lease that expires with nobody calling still resets (the watcher).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_emulated_lease_resets_without_a_caller() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    clock.set(5000.0 + 60.0);
    expect_reset(&mut worker).await;
    broker.close().await;
}

/// A session that closes while its tab is emulated resets the tab.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_session_resets_its_emulated_tab() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_LEASE).await;
    drop(a);
    // Well inside the watcher's one-second period, so only the session-end reset meets it.
    let soon = tokio::time::timeout(Duration::from_millis(500), expect_reset(&mut worker)).await;
    assert!(soon.is_ok(), "no reset at session end");
    broker.close().await;
}

/// A reset the worker refuses keeps its record: the watcher sends it again
/// until the worker accepts, so the emulation cannot reach a later lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_emulation_reset_is_retried() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    clock.set(5000.0 + 60.0);
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_emulate")));
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    send_json(
        &mut worker,
        &format!(r#"{{"id":"{id}","ok":false,"error":"Unavailable"}}"#),
    )
    .await;
    let retry = tokio::time::timeout(Duration::from_secs(5), expect_reset(&mut worker)).await;
    assert!(retry.is_ok(), "the refused reset was not retried");
    broker.close().await;
}

/// #13605: a reset the worker answers `TabNotFound` is dropped, never re-sent:
/// the tab is closed, so a retry can never succeed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_of_a_closed_tab_is_not_retried() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    clock.set(5000.0 + 60.0);
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_emulate")));
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    send_json(
        &mut worker,
        &format!(r#"{{"id":"{id}","ok":false,"error":"TabNotFound","tab":7}}"#),
    )
    .await;
    // Three watcher periods: a re-queued record would be sent again in one.
    let again = tokio::time::timeout(Duration::from_secs(3), recv_json(&mut worker)).await;
    assert!(
        again.is_err(),
        "a closed tab's reset was sent again: {}",
        again.map(|c| wire(&c)).unwrap_or_default()
    );
    broker.close().await;
}

/// #13605: a reset refused twice waits out a backoff on the lease clock
/// before the next attempt, instead of retrying every watcher period.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_twice_refused_emulation_reset_backs_off() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    clock.set(5000.0 + 60.0);
    refuse_next(&mut worker, "Unavailable", "").await;
    refuse_next(&mut worker, "Unavailable", "").await;
    // The lease clock stands still, so the backoff holds the third attempt.
    let early = tokio::time::timeout(Duration::from_secs(3), recv_json(&mut worker)).await;
    assert!(
        early.is_err(),
        "the reset was retried inside its backoff: {}",
        early.map(|c| wire(&c)).unwrap_or_default()
    );
    clock.set(5000.0 + 120.0);
    let retry = tokio::time::timeout(Duration::from_secs(5), expect_reset(&mut worker)).await;
    assert!(retry.is_ok(), "the reset was not retried after its backoff");
    broker.close().await;
}

/// #13605: the doubling backoff of a refused reset grows to 60 lease-clock
/// seconds and stays there: from the eighth refusal on, the next attempt is
/// held at 59 s and sent at 60 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeatedly_refused_emulation_reset_backs_off_at_most_a_minute() {
    // #13605: AC2 bound
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    // Refusals 1 and 2 at 5060: the first carries no backoff.
    let mut now = 5000.0 + 60.0;
    clock.set(now);
    refuse_next(&mut worker, "Unavailable", "").await;
    refuse_next(&mut worker, "Unavailable", "").await;
    // Refusals 3 to 8, each 100 s after the last: past every uncapped wait (at most 32 s).
    for _ in 3..=8 {
        now += 100.0;
        clock.set(now);
        refuse_next(&mut worker, "Unavailable", "").await;
    }
    // Refusals 8 and 9 would wait 64 s uncapped; each waits exactly 60 s.
    for attempt in [9, 10] {
        clock.set(now + 59.0);
        let early = tokio::time::timeout(Duration::from_secs(3), recv_json(&mut worker)).await;
        assert!(
            early.is_err(),
            "attempt {attempt} was sent before the 60 s cap: {}",
            early.map(|c| wire(&c)).unwrap_or_default()
        );
        now += 60.0;
        clock.set(now);
        let cmd = tokio::time::timeout(Duration::from_secs(5), recv_json(&mut worker))
            .await
            .unwrap_or_else(|_| panic!("attempt {attempt} was held past the 60 s cap"));
        assert_eq!(
            cmd.get("op"),
            Some(&Json::from("page_emulate")),
            "{}",
            wire(&cmd)
        );
        assert_eq!(
            cmd.get("javascript"),
            Some(&Json::Bool(true)),
            "{}",
            wire(&cmd)
        );
        refuse_next_cmd(&mut worker, &cmd, "Unavailable").await;
    }
    broker.close().await;
}

/// Select fails closed: while a refused reset is pending, a new lease on the
/// tab is refused before any `page_tab` probe, and its claim is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn select_refuses_a_tab_whose_emulation_reset_failed() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    emulate(&mut a, &mut worker, A_EARLY_LEASE).await;
    clock.set(5000.0 + 60.0);
    send_json(&mut b, r#"{"op":"select","tab":7}"#).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(
        cmd.get("op"),
        Some(&Json::from("page_emulate")),
        "{}",
        wire(&cmd)
    );
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    send_json(
        &mut worker,
        &format!(r#"{{"id":"{id}","ok":false,"error":"Unavailable"}}"#),
    )
    .await;
    let reply = tokio::time::timeout(Duration::from_secs(5), recv_json(&mut b))
        .await
        .expect("select answered without a page_tab probe");
    assert_eq!(
        wire(&reply),
        r#"{"ok":false,"error":"EmulationResetPending","tab":7,"retryable":true}"#
    );
    // The next worker command is the retried reset, never a probe.
    expect_reset(&mut worker).await;
    broker.close().await;
}

// #11808: an action on a frame-scoped ref answers with the child frame it ran
// in, and its `operation` audit line names that child's host in `frames`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_action_is_audited_with_the_frame_origin() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let typed = format!(
        r#"{{"op":"page_type","lease":"{A_LEASE}","request_id":"f1","ref":"7:22.0","text":"hi"}}"#
    );
    send_json(&mut a, &typed).await;
    let frame = r#"{"id":7,"origin":"https://b.test:8443"}"#;
    let cmd = answer(
        &mut worker,
        &format!(r#"{{"document":"d","frame":{frame}}}"#),
    )
    .await;
    assert_eq!(cmd.get("ref"), Some(&Json::from("7:22.0")));
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":true,"tab":7,"document":"d","frame":{frame}}}"#)
    );
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    let last = audit.lines().last().expect("a line");
    let last = Json::parse(last.as_bytes()).expect("json");
    assert_eq!(last.get("op"), Some(&Json::from("page_type")), "{audit}");
    assert_eq!(last.get("outcome"), Some(&Json::from("ok")));
    assert_eq!(
        last.get("frames"),
        Some(&Json::Array(vec![Json::from("b.test")]))
    );
    // A malformed frame is refused, never relayed as a frame action.
    let bad =
        format!(r#"{{"op":"page_hover","lease":"{A_LEASE}","request_id":"f2","ref":"7:22.0"}}"#);
    send_json(&mut a, &bad).await;
    let zero = r#"{"document":"d","frame":{"id":0,"origin":"https://b.test"}}"#;
    answer(&mut worker, zero).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"BrowserRefused"}"#
    );
    broker.close().await;
}

/// Refuse the next worker command with `error` and the extra JSON `fields`.
async fn refuse_next(worker: &mut UnixStream, error: &str, fields: &str) {
    let cmd = recv_json(worker).await;
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let reply = format!(r#"{{"id":"{id}","ok":false,"error":"{error}"{fields}}}"#);
    send_json(worker, &reply).await;
}

/// The last audit line of `state`.
fn last_audit(state: &Path) -> Json {
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    Json::parse(audit.lines().last().expect("a line").as_bytes()).expect("json")
}

// #11808: a refused frame action, an unfinished one included, still names its
// child frame to the agent and in the `operation` audit line's `frames`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_frame_action_is_audited_with_the_frame_origin() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let frame = r#"{"id":7,"origin":"https://b.test:8443"}"#;
    let hosts = Some(Json::Array(vec![Json::from("b.test")]));
    let typed = format!(
        r#"{{"op":"page_type","lease":"{A_LEASE}","request_id":"r1","ref":"7:22.0","text":"hi"}}"#
    );
    send_json(&mut a, &typed).await;
    let denied = format!(r#","tab":7,"origin":"https://b.test:8443","frame":{frame}"#);
    refuse_next(&mut worker, "PermissionNeeded", &denied).await;
    // #12639: a worker that names no remedy still reaches the agent with the reload and Connect one.
    let next = trusty_browser::refusal::ACCESS_NEXT;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(
            r#"{{"ok":false,"error":"PermissionNeeded","tab":7,"origin":"https://b.test:8443","next":"{next}","frame":{frame}}}"#
        )
    );
    let line = last_audit(state);
    assert_eq!(line.get("outcome"), Some(&Json::from("PermissionNeeded")));
    assert_eq!(line.get("frames"), hosts.as_ref());
    let clicked =
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"r2","ref":"7:22.1"}}"#);
    send_json(&mut a, &clicked).await;
    refuse_next(
        &mut worker,
        "OutcomeUnknown",
        &format!(r#","frame":{frame}"#),
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":false,"error":"OutcomeUnknown","frame":{frame}}}"#)
    );
    let line = last_audit(state);
    assert_eq!(line.get("op"), Some(&Json::from("page_click")));
    assert_eq!(line.get("outcome"), Some(&Json::from("OutcomeUnknown")));
    assert_eq!(line.get("frames"), hosts.as_ref());
    broker.close().await;
}

/// #12255: an `OutcomeUnknown` click reaches the agent with the worker's
/// `reason`, `site` and `landed` (in `UNFINISHED_FIELDS` order, then `frame`);
/// an unlisted field, or a value that is not a short token, is dropped. Each
/// case runs on its own broker and lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_click_outcome_names_its_site_and_where_it_landed() {
    let frame = r#"{"id":7,"origin":"https://b.test:8443"}"#;
    let cases = [
        (
            format!(
                r#","frame":{frame},"landed":"top","stray":1,"site":"act.witness","reason":"click_not_witnessed""#
            ),
            format!(
                r#"{{"ok":false,"error":"OutcomeUnknown","reason":"click_not_witnessed","site":"act.witness","landed":"top","frame":{frame}}}"#
            ),
        ),
        (
            r#","reason":"https://a.test/secret","site":7,"landed":"top""#.to_owned(),
            r#"{"ok":false,"error":"OutcomeUnknown","landed":"top"}"#.to_owned(),
        ),
    ];
    for (fields, want) in cases {
        let dir = state_dir();
        let state = dir.path();
        let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
        let mut conns = replay(state, Some("select-reply")).await;
        let mut a = conns.remove("a").expect("a");
        let mut worker = conns.remove("worker").expect("worker");
        let click = format!(
            r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"u1","ref":"7:22.1"}}"#
        );
        send_json(&mut a, &click).await;
        refuse_next(&mut worker, "OutcomeUnknown", &fields).await;
        assert_eq!(wire(&recv_json(&mut a).await), want, "{fields}");
        broker.close().await;
    }
}

/// #12244: a `DebuggerBusy` refusal reaches the agent with the worker's
/// `holder`, `cause` and `next` (in `REFUSAL_FIELDS` order, an unlisted field
/// dropped), and keeps the lease, so the next click still reaches the worker.
/// #12438: the `operation` audit line records a known `holder` token, never a
/// free-text one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_debugger_busy_click_names_the_holder_and_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let click = |id: &str| {
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"{id}","ref":"e1"}}"#)
    };
    send_json(&mut a, &click("b1")).await;
    let worker_fields = r#","next":"close it, then retry","stray":1,"cause":"Cannot access a chrome-extension:// URL of different extension","holder":"extension-frame","tab":7"#;
    refuse_next(&mut worker, "DebuggerBusy", worker_fields).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"DebuggerBusy","tab":7,"holder":"extension-frame","cause":"Cannot access a chrome-extension:// URL of different extension","next":"close it, then retry"}"#
    );
    let line = last_audit(state);
    assert_eq!(line.get("outcome"), Some(&Json::from("DebuggerBusy")));
    assert_eq!(line.get("holder"), Some(&Json::from("extension-frame")));
    send_json(&mut a, &click("b2")).await;
    refuse_next(
        &mut worker,
        "DebuggerBusy",
        r#","holder":"1Password menu","tab":7"#,
    )
    .await;
    recv_json(&mut a).await;
    let line = last_audit(state);
    assert_eq!(line.get("outcome"), Some(&Json::from("DebuggerBusy")));
    assert_eq!(
        line.get("holder"),
        None,
        "a free-text holder stays out of the log"
    );
    broker.close().await;
}

/// #12440: a read of a hidden tab that forced no frame is never answered ok.
/// The worker's `NotPainted` reaches the agent with its `reason` and `next`
/// and keeps the lease, so the next read reaches the worker; an older
/// extension's ok read carrying an `unpainted` note is refused the same way,
/// and its text never reaches the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unpainted_read_is_refused_not_painted_and_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}","include_text":true}}"#);
    let next = "Call page_read again; the frame may land on a later read. If it still refuses, bring the tab to the front with browser_switch, then read";
    send_json(&mut a, &read).await;
    refuse_next(
        &mut worker,
        "NotPainted",
        r#","tab":7,"reason":"timed_out""#,
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(
            r#"{{"ok":false,"error":"NotPainted","tab":7,"reason":"timed_out","next":"{next}"}}"#
        )
    );
    assert_eq!(
        last_audit(state).get("outcome"),
        Some(&Json::from("NotPainted"))
    );
    send_json(&mut a, &read).await;
    let fallback = r#"{"document":"d1","origin":"https://example.test","url":"https://example.test/","title":"t","text":"Loading…","elements":[],"truncated":false,"unpainted":"debugger_busy"}"#;
    answer(&mut worker, fallback).await;
    let reply = wire(&recv_json(&mut a).await);
    assert_eq!(
        reply,
        format!(r#"{{"ok":false,"error":"NotPainted","reason":"debugger_busy","next":"{next}"}}"#)
    );
    send_json(&mut a, &read).await;
    answer(&mut worker, READ7).await;
    let ok = recv_json(&mut a).await;
    assert_eq!(ok.get("ok"), Some(&Json::Bool(true)), "{}", wire(&ok));
    assert_eq!(ok.get("unpainted"), None);
    broker.close().await;
}

/// #14415: a screenshot that got no image, in time or at all, reaches the agent
/// as `NotPainted` with its reason and that reason's `next` step, and keeps the
/// lease, so the next read reaches the worker. An unexpected worker exception still answers
/// `BrowserDisconnected` and drops the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_screenshot_names_its_reason_and_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let shoot = format!(r#"{{"op":"page_screenshot","lease":"{A_LEASE}"}}"#);
    let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
    for (reason, why) in [
        ("timed_out", "the tab gave no image in time"),
        ("capture_failed", "Chrome gave no image of the tab"),
    ] {
        let next = format!(
            "The browser is still connected, but {why}. Call page_screenshot again; if it still refuses, bring the tab to the front with browser_switch, then take the screenshot"
        );
        send_json(&mut a, &shoot).await;
        let fields = format!(r#","tab":7,"reason":"{reason}""#);
        refuse_next(&mut worker, "NotPainted", &fields).await;
        assert_eq!(
            wire(&recv_json(&mut a).await),
            format!(
                r#"{{"ok":false,"error":"NotPainted","tab":7,"reason":"{reason}","next":"{next}"}}"#
            )
        );
        send_json(&mut a, &read).await;
        answer(&mut worker, READ7).await;
        let kept = recv_json(&mut a).await;
        assert_eq!(kept.get("ok"), Some(&Json::Bool(true)), "{}", wire(&kept));
    }

    send_json(&mut a, &shoot).await;
    let thrown = r#","reason":"worker_exception","site":"page_screenshot","exception":"error""#;
    refuse_next(&mut worker, "BrowserDisconnected", thrown).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":false,"error":"BrowserDisconnected"{thrown}}}"#)
    );
    send_json(&mut a, &read).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"StaleLease"}"#
    );
    broker.close().await;
}

/// #12446: a click reply names the path that ran. A script click reaches the
/// agent with `path` and the refused attach's `holder`, and its `operation`
/// audit line records both; a trusted click records `path` alone; a holder on a
/// trusted click is refused. A refusal's `fallback` (why the script click did
/// not run) reaches the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_click_is_audited_with_its_path_and_holder() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let click = |id: &str| {
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"{id}","ref":"e1"}}"#)
    };
    send_json(&mut a, &click("p1")).await;
    answer(
        &mut worker,
        r#"{"document":"d","path":"script","holder":"extension-frame"}"#,
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"d","path":"script","holder":"extension-frame"}"#
    );
    let line = last_audit(state);
    assert_eq!(line.get("outcome"), Some(&Json::from("ok")));
    assert_eq!(line.get("path"), Some(&Json::from("script")));
    assert_eq!(line.get("holder"), Some(&Json::from("extension-frame")));
    send_json(&mut a, &click("p2")).await;
    answer(&mut worker, r#"{"document":"d","path":"trusted"}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"d","path":"trusted"}"#
    );
    let line = last_audit(state);
    assert_eq!(line.get("path"), Some(&Json::from("trusted")));
    assert_eq!(line.get("holder"), None);
    send_json(&mut a, &click("p3")).await;
    answer(
        &mut worker,
        r#"{"document":"d","path":"trusted","holder":"unknown"}"#,
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"BrowserRefused"}"#
    );
    send_json(&mut a, &click("p4")).await;
    refuse_next(
        &mut worker,
        "DebuggerBusy",
        r#","tab":7,"holder":"extension-frame","stage":"attach","fallback":"obscured""#,
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"DebuggerBusy","tab":7,"holder":"extension-frame","stage":"attach","fallback":"obscured"}"#
    );
    broker.close().await;
}

/// #12438: a stalled click's `stage` reaches the agent and the `operation`
/// audit line, on an `OutcomeUnknown` and on a refusal; a stage that is not
/// a known token stays out of the log. Each case runs on its own broker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_click_is_audited_with_its_stage() {
    let cases = [
        (
            "OutcomeUnknown",
            r#","reason":"timed_out","site":"act.bound","stage":"page_enable""#,
            // #12660: a timed-out click also names its cause and next step.
            format!(
                r#"{{"ok":false,"error":"OutcomeUnknown","reason":"timed_out","site":"act.bound","stage":"page_enable"{}}}"#,
                act_timeout_tail()
            ),
            Some("page_enable"),
        ),
        (
            "DebuggerBusy",
            r#","tab":7,"holder":"unknown","stage":"attach""#,
            r#"{"ok":false,"error":"DebuggerBusy","tab":7,"holder":"unknown","stage":"attach"}"#
                .to_owned(),
            Some("attach"),
        ),
        (
            "Obscured",
            r#","tab":7,"stage":"somewhere_else""#,
            r#"{"ok":false,"error":"Obscured","tab":7,"stage":"somewhere_else"}"#.to_owned(),
            None,
        ),
    ];
    for (error, fields, want, stage) in cases {
        let dir = state_dir();
        let state = dir.path();
        let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
        let mut conns = replay(state, Some("select-reply")).await;
        let mut a = conns.remove("a").expect("a");
        let mut worker = conns.remove("worker").expect("worker");
        let click = format!(
            r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"s1","ref":"7:22.1"}}"#
        );
        send_json(&mut a, &click).await;
        refuse_next(&mut worker, error, fields).await;
        assert_eq!(wire(&recv_json(&mut a).await), want, "{fields}");
        let line = last_audit(state);
        assert_eq!(line.get("outcome"), Some(&Json::from(error)));
        assert_eq!(
            line.get("stage"),
            stage.map(Json::from).as_ref(),
            "{fields}"
        );
        broker.close().await;
    }
}

/// #12660: an `OutcomeUnknown` the worker answered with its `reason` (a click
/// that outran its bound at stage `dispatch`) keeps the lease, so the next
/// action reaches the worker; one with no `reason` still drops it (`StaleLease`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_click_naming_its_reason_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let click = |id: &str| {
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"{id}","ref":"e1"}}"#)
    };
    send_json(&mut a, &click("k1")).await;
    let fields = r#","reason":"timed_out","site":"act.bound","stage":"dispatch""#;
    refuse_next(&mut worker, "OutcomeUnknown", fields).await;
    // #12660: the reply also names its cause and next step (`a_timed_out_click_names_its_cause_and_next_step`).
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("reason").and_then(Json::as_str),
        Some("timed_out"),
        "{}",
        wire(&reply)
    );
    // The next click goes to the worker; the broker does not answer StaleLease itself.
    send_json(&mut a, &click("k2")).await;
    let early = tokio::time::timeout(Duration::from_millis(500), recv_json(&mut a)).await;
    assert!(
        early.is_err(),
        "answered without the worker: {:?}",
        early.map(|r| wire(&r))
    );
    answer(&mut worker, r#"{"document":"d","path":"trusted"}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"d","path":"trusted"}"#
    );
    // An OutcomeUnknown with no reason (the shape of a lost reply) still drops the lease.
    send_json(&mut a, &click("k3")).await;
    refuse_next(&mut worker, "OutcomeUnknown", "").await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"OutcomeUnknown"}"#
    );
    send_json(&mut a, &click("k4")).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"StaleLease"}"#
    );
    broker.close().await;
}

/// #12660: only a click keeps its lease on a worker-answered `OutcomeUnknown`.
/// A navigate answered the same way may have changed the tab's document and
/// origin, so its lease is dropped and the next navigate is `StaleLease`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_navigate_naming_its_reason_drops_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let navigate = |id: &str| {
        format!(
            r#"{{"op":"page_navigate","lease":"{A_LEASE}","request_id":"{id}","url":"https://next.example.test/p"}}"#
        )
    };
    send_json(&mut a, &navigate("n1")).await;
    let fields = r#","reason":"timed_out","site":"act.bound""#;
    refuse_next(&mut worker, "OutcomeUnknown", fields).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("error").and_then(Json::as_str),
        Some("OutcomeUnknown"),
        "{}",
        wire(&reply)
    );
    // A kept lease would forward n2 to the worker and leave the agent unanswered.
    send_json(&mut a, &navigate("n2")).await;
    let next = tokio::time::timeout(Duration::from_secs(5), recv_json(&mut a)).await;
    assert_eq!(
        next.map(|r| wire(&r)).ok().as_deref(),
        Some(r#"{"ok":false,"error":"StaleLease"}"#)
    );
    broker.close().await;
}

/// #12660: the `cause` and `next` fields a timed-out action's reply ends with
/// (`refusal::ACT_TIMEOUT_CAUSE`, `refusal::TIMEOUT_NEXT`), as wire JSON.
fn act_timeout_tail() -> String {
    use trusty_browser::refusal::{ACT_TIMEOUT_CAUSE, TIMEOUT_NEXT};
    format!(r#","cause":"{ACT_TIMEOUT_CAUSE}","next":"{TIMEOUT_NEXT}""#)
}

/// #12660 criterion 1: a click the worker stopped at its 5 s bound (the page's
/// main thread was busy) reaches the agent with a `cause` saying so and a
/// `next` step, after the worker's `reason`, `site` and `stage`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_click_names_its_cause_and_next_step() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let click =
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"t1","ref":"e1"}}"#);
    send_json(&mut a, &click).await;
    let fields = r#","reason":"timed_out","site":"act.bound","stage":"dispatch""#;
    refuse_next(&mut worker, "OutcomeUnknown", fields).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(
            r#"{{"ok":false,"error":"OutcomeUnknown","reason":"timed_out","site":"act.bound","stage":"dispatch"{}}}"#,
            act_timeout_tail()
        )
    );
    broker.close().await;
}

/// Wait out the broker's 8 s reply wait on the already-received command `cmd`;
/// returns the agent's reply. #12660.
async fn time_out(agent: &mut UnixStream, cmd: &Json) -> Json {
    assert!(cmd.get("id").is_some(), "{}", wire(cmd));
    let wait = Duration::from_secs_f64(trusty_browser::peer_conn::PAGE_WAIT + 4.0);
    tokio::time::timeout(wait, recv_json(agent))
        .await
        .expect("the broker answers once its wait runs out")
}

/// Answer `cmd` late, after the broker stopped waiting for it. #12660.
async fn answer_late(worker: &mut UnixStream, cmd: &Json, result: &str) {
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let email = cmd.get("email").and_then(Json::as_str).expect("email");
    let tab = wire(&cmd.get("tab").cloned().unwrap_or(Json::Null));
    let reply =
        format!(r#"{{"id":"{id}","ok":true,"email":"{email}","result":{result},"tab":{tab}}}"#);
    send_json(worker, &reply).await;
}

/// The worker's `page_read` result for tab 7, as the capture tests answer it.
const READ7: &str = r#"{"document":"d1","origin":"https://example.test","url":"https://example.test/","title":"t","text":"","elements":[],"truncated":false}"#;

/// #12660 criterion 2: a `page_read` the worker never answers (its page's main
/// thread is busy) answers with reason `reply_timeout`, a cause and a next
/// step after the 8 s wait, and keeps the worker connection: the late reply is
/// dropped quietly, the next read on the same lease reaches the worker, and
/// another session's op still runs on the same connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link() {
    use trusty_browser::refusal::{REPLY_TIMEOUT_CAUSE, TIMEOUT_NEXT};
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    let read = format!(r#"{{"op":"page_read","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut a, &read).await;
    let stalled = recv_json(&mut worker).await;
    assert_eq!(stalled.get("op"), Some(&Json::from("page_read")));
    assert_eq!(
        wire(&time_out(&mut a, &stalled).await),
        format!(
            r#"{{"ok":false,"error":"BrowserDisconnected","reason":"reply_timeout","site":"broker.wait","cause":"{REPLY_TIMEOUT_CAUSE}","next":"{TIMEOUT_NEXT}"}}"#
        )
    );
    // The stall ends: the late reply must not end the worker connection.
    answer_late(&mut worker, &stalled, READ7).await;
    send_json(&mut a, &read).await;
    let next = tokio::time::timeout(Duration::from_secs(2), answer(&mut worker, READ7)).await;
    let reply = wire(&recv_json(&mut a).await);
    let cmd = next.unwrap_or_else(|_| panic!("the next read never reached the worker: {reply}"));
    assert_eq!(cmd.get("op"), Some(&Json::from("page_read")));
    assert!(reply.starts_with(r#"{"ok":true,"tab":7,"#), "{reply}");
    // Another session's link stands: its op runs on the same worker connection.
    send_json(&mut b, r#"{"op":"tabs"}"#).await;
    answer(&mut worker, &format!(r#"{{"tabs":[{TAB7}]}}"#)).await;
    let listed = recv_json(&mut b).await;
    assert_eq!(
        listed.get("ok"),
        Some(&Json::Bool(true)),
        "{}",
        wire(&listed)
    );
    broker.close().await;
}

/// #12660: a reply carrying an id no command waits for (a late reply whose id
/// the broker no longer remembers, or a foreign one) is dropped and the worker
/// connection stays: the next read reaches the worker. On e301cab987 the read
/// loop answered `UnexpectedReply` and ended the link for every session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_no_command_waits_for_keeps_the_browser_link() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let stray = r#"{"id":"never-issued","ok":true,"email":"x","result":null,"tab":7}"#;
    send_json(&mut worker, stray).await;
    let read = format!(r#"{{"op":"page_read","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut a, &read).await;
    let next = tokio::time::timeout(Duration::from_secs(2), answer(&mut worker, READ7)).await;
    let reply = wire(&recv_json(&mut a).await);
    next.unwrap_or_else(|_| panic!("the read never reached the worker: {reply}"));
    assert!(reply.starts_with(r#"{"ok":true,"tab":7,"#), "{reply}");
    broker.close().await;
}

/// The worker's `page_read` result for tab 12, on the document `PROBED` names.
const READ12: &str = r#"{"document":"d","origin":"https://example.test","url":"https://example.test/","title":"t","text":"","elements":[],"truncated":false}"#;

/// Read on `lease` and answer the worker with `result` within 2 s; returns the agent's reply.
async fn read_through(
    agent: &mut UnixStream,
    worker: &mut UnixStream,
    lease: &str,
    result: &str,
) -> String {
    send_json(agent, &format!(r#"{{"op":"page_read","lease":"{lease}"}}"#)).await;
    let cmd = tokio::time::timeout(Duration::from_secs(2), answer(worker, result)).await;
    let reply = wire(&recv_json(agent).await);
    let cmd =
        cmd.unwrap_or_else(|_| panic!("the read on {lease} never reached the worker: {reply}"));
    assert_eq!(cmd.get("op"), Some(&Json::from("page_read")));
    reply
}

/// #12660 criterion 2: one stalled tab does not disconnect other sessions.
/// Session A's read on tab 7 outlasts the broker's wait; session B's lease on
/// tab 12 still reaches the worker and succeeds, and so does A's own lease.
/// On e301cab987's parent the timeout called `kill()`, which ended the worker
/// connection and with it every session's lease, so B's read never reached
/// the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_stalled_tab_keeps_other_sessions_leases_and_link() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    let selected = select(&mut b, &mut worker, 12).await;
    let b_lease = selected.get("lease").and_then(Json::as_str).expect("lease");
    let read = format!(r#"{{"op":"page_read","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut a, &read).await;
    let stalled = recv_json(&mut worker).await;
    let late = time_out(&mut a, &stalled).await;
    assert_eq!(
        late.get("reason"),
        Some(&Json::from("reply_timeout")),
        "{}",
        wire(&late)
    );
    let theirs = read_through(&mut b, &mut worker, b_lease, READ12).await;
    assert!(theirs.starts_with(r#"{"ok":true,"tab":12,"#), "{theirs}");
    let ours = read_through(&mut a, &mut worker, A_EARLY_LEASE, READ7).await;
    assert!(ours.starts_with(r#"{"ok":true,"tab":7,"#), "{ours}");
    broker.close().await;
}

/// #12660 criterion 3: after an opened tab's click times out in the worker and
/// the next read outlasts the broker's wait, the session still closes the tab
/// it opened: the opener link survives the timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opened_tab_closes_after_a_click_and_a_read_time_out() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let opened = open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    let lease = opened.get("lease").and_then(Json::as_str).expect("lease");
    let click = format!(r#"{{"op":"page_click","lease":"{lease}","request_id":"k12","ref":"e1"}}"#);
    send_json(&mut a, &click).await;
    let fields = r#","reason":"timed_out","site":"act.bound","stage":"dispatch""#;
    refuse_next(&mut worker, "OutcomeUnknown", fields).await;
    let clicked = recv_json(&mut a).await;
    assert_eq!(clicked.get("error"), Some(&Json::from("OutcomeUnknown")));
    send_json(
        &mut a,
        &format!(r#"{{"op":"page_read","lease":"{lease}"}}"#),
    )
    .await;
    let stalled = recv_json(&mut worker).await;
    let late = time_out(&mut a, &stalled).await;
    assert_eq!(
        late.get("reason"),
        Some(&Json::from("reply_timeout")),
        "{}",
        wire(&late)
    );
    send_json(&mut a, r#"{"op":"close_tab","request_id":"c12","tab":12}"#).await;
    let close = tokio::time::timeout(
        Duration::from_secs(2),
        answer(&mut worker, r#"{"closed":true}"#),
    )
    .await;
    let reply = wire(&recv_json(&mut a).await);
    let cmd = close.unwrap_or_else(|_| panic!("no page_close_tab reached the worker: {reply}"));
    assert_eq!(cmd.get("op"), Some(&Json::from("page_close_tab")));
    assert_eq!(reply, r#"{"ok":true,"tab":12,"closed":true}"#);
    broker.close().await;
}

/// #11211 AC2: `page_screenshot` on a tab this session does not lease (another
/// session's live lease, or no lease) is refused `StaleLease` by `leased` and
/// sends the worker no capture; the holder's own lease does reach the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_screenshot_refuses_a_tab_this_session_does_not_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut b = conns.remove("b").expect("b");
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let shoot = |lease: &str| format!(r#"{{"op":"page_screenshot","lease":"{lease}"}}"#);
    for lease in [A_EARLY_LEASE, "not-a-lease-of-this-session"] {
        send_json(&mut b, &shoot(lease)).await;
        assert_eq!(
            wire(&recv_json(&mut b).await),
            r#"{"ok":false,"error":"StaleLease"}"#,
            "{lease}"
        );
    }
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "a refused screenshot reached the worker");
    send_json(&mut a, &shoot(A_EARLY_LEASE)).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_screenshot")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(7)));
    broker.close().await;
}

/// #11208: `close_tab` on a tab this session does not lease answers
/// `TabNotLeased` and reaches no worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_tab_refuses_a_tab_this_session_does_not_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    for tab in [7, 99] {
        let close = format!(r#"{{"op":"close_tab","request_id":"c{tab}","tab":{tab}}}"#);
        send_json(&mut b, &close).await;
        assert_eq!(
            wire(&recv_json(&mut b).await),
            format!(r#"{{"ok":false,"error":"TabNotLeased","tab":{tab}}}"#)
        );
    }
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "a refused close reached the worker");
    broker.close().await;
}

/// #11208 AC3: a user tab this session leased with `browser_select` but did not
/// open is refused `TabNotOpened`, stays open and keeps its lease; a tab the
/// session opened with `open_tab` closes, and its lease ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_tab_refuses_a_selected_user_tab_and_closes_an_opened_one() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    send_json(&mut a, r#"{"op":"close_tab","request_id":"c7","tab":7}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"TabNotOpened","tab":7}"#
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "the user tab's close reached the worker");
    let read = format!(r#"{{"op":"page_read","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut a, &read).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_read")), "lease kept");
    refuse_next_cmd(&mut worker, &cmd, "OutcomeUnknown").await;
    recv_json(&mut a).await;
    let open = r#"{"op":"open_tab","request_id":"o1","url":"https://example.test/"}"#;
    send_json(&mut a, open).await;
    let opened = r#"{"tab":12,"window":1,"access":true,"document":"d12","origin":"https://example.test","title":"New"}"#;
    answer(&mut worker, opened).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(reply.get("tab"), Some(&Json::Int(12)), "{}", wire(&reply));
    let lease = reply.get("lease").and_then(Json::as_str).expect("lease");
    let lease = lease.to_owned();
    send_json(&mut a, r#"{"op":"close_tab","request_id":"c12","tab":12}"#).await;
    let cmd = answer(&mut worker, r#"{"closed":true}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_close_tab")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(12)));
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":12,"closed":true}"#
    );
    send_json(
        &mut a,
        &format!(r#"{{"op":"page_read","lease":"{lease}"}}"#),
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"StaleLease"}"#
    );
    broker.close().await;
}

/// #12716: `agent` opens `tab` with `open_tab` and the worker answers; returns the reply.
async fn open_tab(agent: &mut UnixStream, worker: &mut UnixStream, tab: i64, url: &str) -> Json {
    let open = format!(r#"{{"op":"open_tab","request_id":"o{tab}","url":"{url}"}}"#);
    send_json(agent, &open).await;
    let opened = format!(
        r#"{{"tab":{tab},"window":1,"access":true,"document":"d{tab}","origin":"https://example.test","title":"New"}}"#
    );
    let cmd = answer(worker, &opened).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_open_tab")));
    let reply = recv_json(agent).await;
    assert_eq!(reply.get("tab"), Some(&Json::Int(tab)), "{}", wire(&reply));
    reply
}

/// #12716 AC1: a session closes a tab it opened after its lease expired;
/// ownership is by opener, not by a live lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_tab_closes_an_opened_tab_after_its_lease_expired() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    clock.set(5000.0 + 60.0);
    send_json(&mut a, r#"{"op":"close_tab","request_id":"c12","tab":12}"#).await;
    let close = tokio::time::timeout(
        Duration::from_secs(2),
        answer(&mut worker, r#"{"closed":true}"#),
    )
    .await;
    let reply = wire(&recv_json(&mut a).await);
    let cmd = close.unwrap_or_else(|_| panic!("no page_close_tab reached the worker: {reply}"));
    assert_eq!(cmd.get("op"), Some(&Json::from("page_close_tab")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(12)));
    assert_eq!(reply, r#"{"ok":true,"tab":12,"closed":true}"#);
    broker.close().await;
}

/// #12716 AC3: a tab another session opened is refused `TabNotLeased` while
/// that lease is live and after it expired; once another session leases the
/// opener's tab, the opener's close is refused too. No close reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_tab_refuses_a_foreign_tab_with_a_live_or_expired_lease() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    let refused = r#"{"ok":false,"error":"TabNotLeased","tab":12}"#;
    for (rid, at) in [("live", 5000.0), ("expired", 5060.0)] {
        clock.set(at);
        let close = format!(r#"{{"op":"close_tab","request_id":"{rid}","tab":12}}"#);
        send_json(&mut b, &close).await;
        assert_eq!(wire(&recv_json(&mut b).await), refused, "{rid}");
    }
    send_json(&mut b, r#"{"op":"select","tab":12}"#).await;
    answer(
        &mut worker,
        r#"{"access":true,"document":"d12","origin":"https://example.test","title":"t"}"#,
    )
    .await;
    let taken = recv_json(&mut b).await;
    assert_eq!(taken.get("ok"), Some(&Json::Bool(true)), "{}", wire(&taken));
    send_json(&mut a, r#"{"op":"close_tab","request_id":"c12","tab":12}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        refused,
        "opener under b's lease"
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "a refused close reached the worker");
    broker.close().await;
}

/// #12716: the worker's `page_tabs` entry for user tab 7.
const TAB7: &str = r#"{"tab":7,"window":1,"index":0,"active":true,"access":true,"origin":"https://example.test","title":"Example"}"#;
/// #12716: the worker's `page_tabs` entry for opened tab 12.
const TAB12: &str = r#"{"tab":12,"window":1,"index":1,"active":false,"access":true,"origin":"https://example.test","title":"New"}"#;

/// #12716: `agent` lists tabs and the worker answers `page_tabs` with `entries`; returns the reply.
async fn list_tabs(agent: &mut UnixStream, worker: &mut UnixStream, entries: &[&str]) -> String {
    send_json(agent, r#"{"op":"tabs"}"#).await;
    let listed = format!(r#"{{"tabs":[{}]}}"#, entries.join(","));
    let cmd = answer(worker, &listed).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_tabs")));
    wire(&recv_json(agent).await)
}

/// #12716: the `browser_tabs` reply listing `entries` as the broker shapes them.
fn tabs_reply(entries: &[&str]) -> String {
    format!(r#"{{"ok":true,"tabs":[{}]}}"#, entries.join(","))
}

/// #12716: `entry` with the `orphaned` key the broker appends.
fn orphaned(entry: &str) -> String {
    format!(r#"{},"orphaned":true}}"#, &entry[..entry.len() - 1])
}

/// #12716: end session `agent` and give the broker time to tear it down.
async fn detach(agent: UnixStream) {
    drop(agent);
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// #12716 AC2: a tab a session opened and left open is listed `orphaned: true`
/// to a later session; every other entry is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detached_sessions_opened_tab_is_listed_orphaned() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    detach(a).await;
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12716 AC2: session end closes no tab: the worker hears no `page_close_tab`,
/// and the opened tab is still there, listed as orphaned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_end_closes_no_tab() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    drop(a);
    while let Ok(cmd) =
        tokio::time::timeout(Duration::from_millis(500), recv_json(&mut worker)).await
    {
        let op = cmd.get("op").and_then(Json::as_str);
        assert_ne!(op, Some("page_close_tab"), "a tab closed: {}", wire(&cmd));
    }
    let listed = list_tabs(&mut b, &mut worker, &[TAB12]).await;
    assert_eq!(listed, tabs_reply(&[&orphaned(TAB12)]));
    broker.close().await;
}

/// #12716 AC2: a user tab the ended session only selected (leased, never
/// opened) is not orphaned; the tab it opened is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_selected_user_tab_is_never_orphaned() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    // `a` still leases user tab 7 from the capture's `select`.
    let read = format!(r#"{{"op":"page_read","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut a, &read).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("tab"), Some(&Json::Int(7)), "a leases tab 7");
    refuse_next_cmd(&mut worker, &cmd, "InvalidOperation").await;
    recv_json(&mut a).await;
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    detach(a).await;
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12716 AC2: an orphan stays listed across a failed `page_tabs`, and leaves
/// the list once the worker no longer lists its tab (the user closed it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphan_the_worker_no_longer_lists_is_pruned() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    detach(a).await;
    let marked = tabs_reply(&[TAB7, &orphaned(TAB12)]);
    assert_eq!(list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await, marked);
    send_json(&mut b, r#"{"op":"tabs"}"#).await;
    refuse_next(&mut worker, "InvalidOperation", "").await;
    let refused = wire(&recv_json(&mut b).await);
    assert_eq!(refused, r#"{"ok":false,"error":"InvalidOperation"}"#);
    let kept = list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await;
    assert_eq!(kept, marked, "a failed listing pruned the orphan");
    let closed = list_tabs(&mut b, &mut worker, &[TAB7]).await;
    assert_eq!(closed, tabs_reply(&[TAB7]));
    let back = list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await;
    assert_eq!(
        back,
        tabs_reply(&[TAB7, TAB12]),
        "a pruned orphan came back"
    );
    broker.close().await;
}

/// #12716 AC2: an opened tab whose lease expired while its session lives is
/// not orphaned; it is once that session ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lease_expiry_with_the_session_alive_orphans_no_tab() {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let lease_clock = Arc::clone(&clock) as Arc<dyn Monotonic>;
    let broker = Broker::start(options(dir.path(), lease_clock)).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    clock.set(5000.0 + 60.0);
    let alive = list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await;
    assert_eq!(
        alive,
        tabs_reply(&[TAB7, TAB12]),
        "orphaned while its session lives"
    );
    detach(a).await;
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12977: the worker's `page_tabs` entry for opened tab 13.
const TAB13: &str = r#"{"tab":13,"window":1,"index":2,"active":false,"access":true,"origin":"https://example.test","title":"New"}"#;
/// #12977: a `select` probe answer.
const PROBED: &str =
    r#"{"access":true,"document":"d","origin":"https://example.test","title":"t"}"#;

/// #12977: attach a further session on the capture's profile grant.
async fn attach(state: &Path) -> UnixStream {
    let mut agent = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    send_json(&mut agent, r#"{"op":"attach"}"#).await;
    let ack = recv_json(&mut agent).await;
    assert_eq!(ack.get("ok"), Some(&Json::Bool(true)), "{}", wire(&ack));
    agent
}

/// #12977: `agent` takes a lease on `tab`; the worker answers the probe.
async fn select(agent: &mut UnixStream, worker: &mut UnixStream, tab: i64) -> Json {
    send_json(agent, &format!(r#"{{"op":"select","tab":{tab}}}"#)).await;
    let cmd = answer(worker, PROBED).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_tab")));
    let reply = recv_json(agent).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    reply
}

/// #12977: the next worker command is `page_close_tab` of `tab`; returns it.
async fn close_cmd(worker: &mut UnixStream, tab: i64) -> Json {
    let cmd = recv_json(worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_close_tab")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(tab)), "{}", wire(&cmd));
    cmd
}

/// #12977: confirm the already-received close command `cmd`.
async fn confirm_close(worker: &mut UnixStream, cmd: &Json) {
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let email = cmd.get("email").and_then(Json::as_str).expect("email");
    let tab = cmd.get("tab").cloned().expect("tab");
    let reply = format!(
        r#"{{"id":"{id}","ok":true,"email":"{email}","result":{{"closed":true}},"tab":{}}}"#,
        wire(&tab)
    );
    send_json(worker, &reply).await;
}

/// #12977: no command reaches the worker within 300 ms.
async fn worker_quiet(worker: &mut UnixStream, why: &str) {
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(worker)).await;
    assert!(quiet.is_err(), "{why}: {:?}", quiet.ok().map(|c| wire(&c)));
}

/// #12977: session `a` opens tabs 12 and 13 and ends; returns `b`, `worker` and the broker.
async fn two_orphans(state: &Path) -> (Broker, UnixStream, UnixStream) {
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    open_tab(&mut a, &mut worker, 13, "https://example.test/").await;
    detach(a).await;
    (broker, b, worker)
}

/// #12977 AC1: one call closes every orphan, the worker hears exactly one close
/// per orphan, the reply names both, and `browser_tabs` marks neither again.
/// A retry with the same `request_id` answers from the journal and closes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_closes_every_orphan_and_reports_them() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    let frame = r#"{"op":"close_orphans","request_id":"x1"}"#;
    send_json(&mut b, frame).await;
    for tab in [12, 13] {
        let cmd = close_cmd(&mut worker, tab).await;
        confirm_close(&mut worker, &cmd).await;
    }
    let want = r#"{"ok":true,"closed":[12,13],"skipped":[]}"#;
    assert_eq!(wire(&recv_json(&mut b).await), want);
    worker_quiet(&mut worker, "a third close reached the worker").await;
    send_json(&mut b, frame).await;
    assert_eq!(wire(&recv_json(&mut b).await), want, "retry");
    worker_quiet(&mut worker, "a retry closed a tab again").await;
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12, TAB13]).await,
        tabs_reply(&[TAB7, TAB12, TAB13])
    );
    broker.close().await;
}

/// #12977 AC2: an orphan another session leases is skipped `TabClaimed` and no
/// close of it reaches the worker; the other orphan closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_never_closes_a_tab_another_session_leases() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    select(&mut b, &mut worker, 12).await;
    let mut c = attach(dir.path()).await;
    send_json(&mut c, r#"{"op":"close_orphans","request_id":"x1"}"#).await;
    let cmd = close_cmd(&mut worker, 13).await;
    confirm_close(&mut worker, &cmd).await;
    assert_eq!(
        wire(&recv_json(&mut c).await),
        r#"{"ok":true,"closed":[13],"skipped":[{"tab":12,"reason":"TabClaimed"}]}"#
    );
    worker_quiet(&mut worker, "the leased tab's close reached the worker").await;
    assert_eq!(
        list_tabs(&mut c, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12977: a close the worker refuses (`TabNotFound`, which the extension also
/// answers for a tab still open) is not reported closed and the tab stays orphaned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_keeps_an_orphan_the_worker_refused() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    open_tab(&mut a, &mut worker, 12, "https://example.test/").await;
    detach(a).await;
    send_json(&mut b, r#"{"op":"close_orphans","request_id":"x1"}"#).await;
    let cmd = close_cmd(&mut worker, 12).await;
    refuse_next_cmd(&mut worker, &cmd, "TabNotFound").await;
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":true,"closed":[],"skipped":[{"tab":12,"reason":"TabNotFound"}]}"#
    );
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12977: with `tabs`, only a listed orphan closes; a listed id that is not an
/// orphan is skipped `NotOrphaned` with no close sent; an unlisted orphan stays.
/// A malformed `tabs` is refused before anything reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_closes_only_listed_orphans() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    for tabs in [r#""12""#, "[-1]", "[1.5]"] {
        let frame = format!(r#"{{"op":"close_orphans","request_id":"bad","tabs":{tabs}}}"#);
        send_json(&mut b, &frame).await;
        assert_eq!(
            wire(&recv_json(&mut b).await),
            r#"{"ok":false,"error":"InvalidRequest"}"#,
            "{tabs}"
        );
    }
    let frame = r#"{"op":"close_orphans","request_id":"x1","tabs":[12,7,12]}"#;
    send_json(&mut b, frame).await;
    let cmd = close_cmd(&mut worker, 12).await;
    confirm_close(&mut worker, &cmd).await;
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":true,"closed":[12],"skipped":[{"tab":7,"reason":"NotOrphaned"}]}"#
    );
    worker_quiet(
        &mut worker,
        "a close of an unlisted or non-orphan tab was sent",
    )
    .await;
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12, TAB13]).await,
        tabs_reply(&[TAB7, TAB12, &orphaned(TAB13)])
    );
    broker.close().await;
}

/// #12977: the caller's claims end with the call, after a confirmed close and
/// after a refused one: another session then leases either tab.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_leaves_no_claim_behind() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    send_json(&mut b, r#"{"op":"close_orphans","request_id":"x1"}"#).await;
    let cmd = close_cmd(&mut worker, 12).await;
    confirm_close(&mut worker, &cmd).await;
    let cmd = close_cmd(&mut worker, 13).await;
    refuse_next_cmd(&mut worker, &cmd, "TabNotFound").await;
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":true,"closed":[12],"skipped":[{"tab":13,"reason":"TabNotFound"}]}"#
    );
    let mut c = attach(dir.path()).await;
    for tab in [12, 13] {
        select(&mut c, &mut worker, tab).await;
    }
    broker.close().await;
}

/// #12977: while the close of an orphan is in flight (its reply held back),
/// another session's `select` of that tab is answered `TabClaimed` and sends
/// the worker nothing; once the reply arrives the call reports the tab closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_refuses_a_lease_while_the_close_is_in_flight() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    let mut c = attach(dir.path()).await;
    send_json(
        &mut b,
        r#"{"op":"close_orphans","request_id":"x1","tabs":[12]}"#,
    )
    .await;
    // The close reached the worker; its reply is held until `confirm_close`.
    let held = close_cmd(&mut worker, 12).await;
    send_json(&mut c, r#"{"op":"select","tab":12}"#).await;
    // The select is answered before the worker is checked, so the check is not a race.
    let reply = recv_json(&mut c).await;
    worker_quiet(&mut worker, "the select reached the worker mid-close").await;
    assert_eq!(
        reply.get("error"),
        Some(&Json::from("TabClaimed")),
        "{}",
        wire(&reply)
    );
    confirm_close(&mut worker, &held).await;
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":true,"closed":[12],"skipped":[]}"#
    );
    broker.close().await;
}

/// #12977: a close answered `{"closed":false}` is skipped `BrowserRefused`,
/// not reported closed, and the tab stays orphaned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_treats_closed_false_as_not_closed() {
    let dir = state_dir();
    let (broker, mut b, mut worker) = two_orphans(dir.path()).await;
    send_json(
        &mut b,
        r#"{"op":"close_orphans","request_id":"x1","tabs":[12]}"#,
    )
    .await;
    let cmd = answer(&mut worker, r#"{"closed":false}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_close_tab")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(12)), "{}", wire(&cmd));
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":true,"closed":[],"skipped":[{"tab":12,"reason":"BrowserRefused"}]}"#
    );
    assert_eq!(
        list_tabs(&mut b, &mut worker, &[TAB7, TAB12]).await,
        tabs_reply(&[TAB7, &orphaned(TAB12)])
    );
    broker.close().await;
}

/// #12639: a tab opened without access names the reload and Connect, never a bare `access: false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opened_tab_without_access_names_the_remedy() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let open = r#"{"op":"open_tab","request_id":"o1","url":"http://127.0.0.1:8080/"}"#;
    send_json(&mut a, open).await;
    let opened =
        r#"{"tab":12,"window":1,"access":false,"document":null,"origin":null,"title":null}"#;
    answer(&mut worker, opened).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("access"),
        Some(&Json::Bool(false)),
        "{}",
        wire(&reply)
    );
    let next = trusty_browser::refusal::ACCESS_NEXT;
    assert_eq!(
        reply.get("next"),
        Some(&Json::from(next)),
        "{}",
        wire(&reply)
    );
    broker.close().await;
}

/// #12639: a navigation or history op that landed without access names the remedy; one still
/// loading (`settled:false`) stays as the worker sent it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settled_landing_without_access_names_the_remedy() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let next = trusty_browser::refusal::ACCESS_NEXT;
    let landed = r#"{"access":false,"document":null,"origin":null,"settled":true}"#;
    let loading = r#"{"access":false,"document":null,"origin":null,"settled":false}"#;
    let cases = [
        (
            "page_navigate",
            r#","url":"http://127.0.0.1:8080/""#,
            landed,
            Some(next),
        ),
        ("page_back", "", landed, Some(next)),
        ("page_reload", "", loading, None),
    ];
    for (i, (op, extra, answered, want)) in cases.into_iter().enumerate() {
        let req =
            format!(r#"{{"op":"{op}","lease":"{A_EARLY_LEASE}","request_id":"n{i}"{extra}}}"#);
        send_json(&mut a, &req).await;
        let cmd = answer(&mut worker, answered).await;
        assert_eq!(cmd.get("op"), Some(&Json::from(op)));
        let reply = recv_json(&mut a).await;
        assert_eq!(
            reply.get("access"),
            Some(&Json::Bool(false)),
            "{op}: {}",
            wire(&reply)
        );
        assert_eq!(
            reply.get("next").and_then(Json::as_str),
            want,
            "{op}: {}",
            wire(&reply)
        );
    }
    broker.close().await;
}

/// Refuse the already-received worker command `cmd` with `error`.
async fn refuse_next_cmd(worker: &mut UnixStream, cmd: &Json, error: &str) {
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let reply = format!(r#"{{"id":"{id}","ok":false,"error":"{error}"}}"#);
    send_json(worker, &reply).await;
}

/// #11211: a screenshot hands out a `capture_id`; a coordinate action maps its
/// image pixels to CSS pixels and is refused `StaleCapture` after 5 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_maps_clicks_and_goes_stale() {
    use base64::Engine as _;
    let dir = state_dir();
    let state = dir.path();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let broker =
        Broker::start(options(state, Arc::clone(&clock) as Arc<dyn Monotonic>)).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let lease = "YtbbXmIbar4-E6OcqOQZedqh522fyHj2";
    let read = format!(r#"{{"op":"page_read","lease":"{lease}"}}"#);
    send_json(&mut a, &read).await;
    answer(
        &mut worker,
        r#"{"document":"d1","origin":"https://example.test","url":"https://example.test/","title":"t","text":"","elements":[],"truncated":false}"#,
    )
    .await;
    recv_json(&mut a).await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(1600u32.to_be_bytes());
    png.extend(1200u32.to_be_bytes());
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let metrics = r#"{"css_width":800,"css_height":600,"device_pixel_ratio":2,"zoom":1,"scroll_x":0,"scroll_y":0}"#;
    let shoot = format!(r#"{{"op":"page_screenshot","lease":"{lease}"}}"#);
    send_json(&mut a, &shoot).await;
    let shot = format!(
        r#"{{"document":"d1","data":"{data}","region":{{"x":0,"y":0,"width":800,"height":600}},"metrics":{metrics}}}"#
    );
    let cmd = answer(&mut worker, &shot).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_screenshot")));
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("width"),
        Some(&Json::Int(1600)),
        "{}",
        wire(&reply)
    );
    assert_eq!(reply.get("height"), Some(&Json::Int(1200)));
    let id = reply
        .get("capture_id")
        .and_then(Json::as_str)
        .expect("capture_id")
        .to_owned();
    let click = |rid: &str, capture: &str, x: i64| {
        format!(
            r#"{{"op":"page_click_at","lease":"{lease}","request_id":"{rid}","capture_id":"{capture}","x":{x},"y":100}}"#
        )
    };
    send_json(&mut a, &click("k1", &id, 1600)).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"OutOfViewport","tab":7}"#
    );
    send_json(&mut a, &click("k2", &id, 200)).await;
    let cmd = answer(&mut worker, r#"{"document":"d1"}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_click_at")));
    assert_eq!(cmd.get("x"), Some(&Json::Float(100.25)));
    assert_eq!(cmd.get("y"), Some(&Json::Float(50.25)));
    assert_eq!(cmd.get("document"), Some(&Json::from("d1")));
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"d1"}"#
    );
    clock.set(5000.0 + 5.5);
    for (rid, capture) in [("k3", id.as_str()), ("k4", "unknown")] {
        send_json(&mut a, &click(rid, capture, 200)).await;
        assert_eq!(
            wire(&recv_json(&mut a).await),
            r#"{"ok":false,"error":"StaleCapture","tab":7}"#,
            "{capture}"
        );
    }
    broker.close().await;
}

/// #12777: a screenshot refused as too large reaches the agent of the MCP
/// server with the captured size and the limit. A size that is not a positive
/// integer is dropped, so is any other field the worker adds, and no other
/// refusal carries the two sizes. The lease holds throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_too_large_refusal_tells_the_agent_the_size_and_the_limit() {
    use trusty_browser::mcp_session::CodeSession;
    use trusty_browser::mcp_tools::{Mode, Server};
    let both = r#","captured_base64_chars":700004,"limit_base64_chars":700000"#;
    let mut cases = vec![
        (
            "CaptureTooLarge",
            r#","limit_base64_chars":700000,"stray":1,"data":"iVBO","url":"https://a.test/x","captured_base64_chars":700004"#
                .to_owned(),
            both,
        ),
        ("CaptureTooLarge", String::new(), ""),
        ("DebuggerBusy", both.to_owned(), ""),
    ];
    for bad in [
        r#""700004""#,
        "-1",
        "0",
        "1.5",
        "true",
        "null",
        "[1]",
        r#"{"n":1}"#,
    ] {
        let fields = format!(r#","captured_base64_chars":{bad},"limit_base64_chars":{bad}"#);
        cases.push(("CaptureTooLarge", fields, ""));
    }
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut worker = conns.remove("worker").expect("worker");
    let (socket, shots) = (state.join("agent.sock"), cases.len());
    let agent = tokio::task::spawn_blocking(move || {
        let mode = Mode::Connect(CodeSession::new(socket), None);
        let mut server = Server { mode };
        let args = |text: &str| Json::parse(text.as_bytes()).expect("args");
        server.call_tool("browser_connect", &args("{}"))?;
        let leased = server.call_tool("browser_select", &args(r#"{"tab":8}"#))?;
        let shoot = args(&format!(r#"{{"lease":"{}"}}"#, s(&leased, "lease")));
        let mut shot = || server.call_tool("page_screenshot", &shoot);
        Ok::<_, String>((0..shots).map(|_| shot()).collect::<Vec<_>>())
    });
    let tab = r#"{"access":true,"document":"d8","origin":"https://example.test","title":"t"}"#;
    answer(&mut worker, tab).await;
    for (code, fields, _) in &cases {
        refuse_next(&mut worker, code, &format!(r#","tab":8{fields}"#)).await;
    }
    let replies = agent.await.expect("join").expect("connected and leased");
    for ((code, fields, shown), reply) in cases.iter().zip(replies) {
        let want = format!(
            r#"Error executing tool page_screenshot: {{"ok":false,"error":"{code}","tab":8{shown}}}"#
        );
        assert_eq!(reply, Err(want), "{fields}");
    }
    broker.close().await;
}

/// #11211 review: a PNG whose aspect ratio is not its region's (the viewport
/// resized between the metrics read and the shot) is refused `StaleCapture`
/// and hands out no `capture_id`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_whose_aspect_disagrees_with_its_region_is_stale() {
    use base64::Engine as _;
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let lease = "YtbbXmIbar4-E6OcqOQZedqh522fyHj2";
    send_json(
        &mut a,
        &format!(r#"{{"op":"page_read","lease":"{lease}"}}"#),
    )
    .await;
    answer(
        &mut worker,
        r#"{"document":"d1","origin":"https://example.test","url":"https://example.test/","title":"t","text":"","elements":[],"truncated":false}"#,
    )
    .await;
    recv_json(&mut a).await;
    // An 800x600 region at 2x, but the picture is 1600x1000: 100 CSS px shorter.
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(1600u32.to_be_bytes());
    png.extend(1000u32.to_be_bytes());
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let metrics = r#"{"css_width":800,"css_height":600,"device_pixel_ratio":2,"zoom":1,"scroll_x":0,"scroll_y":0}"#;
    send_json(
        &mut a,
        &format!(r#"{{"op":"page_screenshot","lease":"{lease}"}}"#),
    )
    .await;
    let shot = format!(
        r#"{{"document":"d1","data":"{data}","region":{{"x":0,"y":0,"width":800,"height":600}},"metrics":{metrics}}}"#
    );
    answer(&mut worker, &shot).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"StaleCapture","tab":7}"#
    );
    broker.close().await;
}

/// #11211 review: an `open_tab` whose outcome is unknown is journaled, so a
/// retry with the same `request_id` answers the same refusal and sends the
/// worker no second `page_open_tab`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_open_tab_is_journaled_and_never_opens_a_second_tab() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let open = r#"{"op":"open_tab","request_id":"o1","url":"https://example.test/"}"#;
    send_json(&mut a, open).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_open_tab")));
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let email = cmd.get("email").and_then(Json::as_str).expect("email");
    let failed =
        format!(r#"{{"id":"{id}","ok":false,"email":"{email}","error":"OutcomeUnknown"}}"#);
    send_json(&mut worker, &failed).await;
    let unknown = r#"{"ok":false,"error":"OutcomeUnknown"}"#;
    assert_eq!(wire(&recv_json(&mut a).await), unknown);
    send_json(&mut a, open).await;
    let second = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(
        second.is_err(),
        "a second page_open_tab reached the worker: {}",
        second.map(|c| wire(&c)).unwrap_or_default()
    );
    assert_eq!(wire(&recv_json(&mut a).await), unknown);
    broker.close().await;
}

/// Assert the worker hears no `page_open_tab` before it goes quiet for 300 ms.
async fn no_tab_opened(worker: &mut UnixStream) {
    while let Ok(cmd) = tokio::time::timeout(Duration::from_millis(300), recv_json(worker)).await {
        let op = cmd.get("op").and_then(Json::as_str);
        assert_ne!(op, Some("page_open_tab"), "a tab opened: {}", wire(&cmd));
    }
}

/// #11208 AC2: `open_tab` opens no tab without a live grant held by an
/// attached session. A connection that never attached, a request that carries
/// any tab lease (its own or another session's), and a session whose grant was
/// revoked are each refused, and the worker hears no `page_open_tab`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_tab_opens_no_tab_without_a_held_grant() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("attach-b-ack")).await;
    let mut a = conns.remove("a").expect("a");
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    let open = r#"{"op":"open_tab","request_id":"o1","url":"https://example.test/"}"#;
    let mut bare = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    send_json(&mut bare, open).await;
    assert_eq!(
        wire(&recv_json(&mut bare).await),
        r#"{"ok":false,"error":"InvalidRequest"}"#
    );
    for (own, lease) in [
        (true, A_EARLY_LEASE),
        (false, A_EARLY_LEASE),
        (false, "stale"),
    ] {
        let sock = if own { &mut a } else { &mut b };
        let leased = format!(
            r#"{{"op":"open_tab","request_id":"o2","url":"https://example.test/","lease":"{lease}"}}"#
        );
        send_json(sock, &leased).await;
        assert_eq!(
            wire(&recv_json(sock).await),
            r#"{"ok":false,"error":"InvalidRequest"}"#,
            "{lease}"
        );
    }
    no_tab_opened(&mut worker).await;
    let mut operator = UnixStream::connect(state.join("operator.sock"))
        .await
        .expect("connect");
    send_json(
        &mut operator,
        r#"{"op":"revoke_grant","grant":"g-27f66c0d132f"}"#,
    )
    .await;
    let revoked = recv_json(&mut operator).await;
    assert_eq!(
        revoked.get("ok"),
        Some(&Json::Bool(true)),
        "{}",
        wire(&revoked)
    );
    send_json(&mut b, open).await;
    assert_eq!(
        wire(&recv_json(&mut b).await),
        r#"{"ok":false,"error":"GrantEnded","reason":"revoked"}"#
    );
    no_tab_opened(&mut worker).await;
    broker.close().await;
}

// #12246, #12437: typing into secret fields. Python has no counterpart, so
// these frames are hand-authored against the Rust broker.
const TYPED: &str = "typed-secret-12437";
const SITE: &str = "https://example.test";
/// #12437: the verbs of the removed per-site typing grant.
const TYPING_GRANT_OPS: [&str; 4] = [
    "typing_grant",
    "typing_grants",
    "revoke_typing_grant",
    "revoke_typing_grants",
];

/// The credential the replay enrolled: the captured `pair` frame without `op`.
/// The broker matches profile, email and key exactly, so it is read from the
/// capture rather than retyped (see #12246).
fn credential() -> String {
    let frame = fs::read(fixtures().join("frames_pages/001-enroll-pair.bin")).expect("pair frame");
    let text = std::str::from_utf8(&frame[4..]).expect("utf8 pair frame");
    text.strip_prefix(r#"{"op":"pair","#)
        .and_then(|rest| rest.strip_suffix('}'))
        .expect("pair frame shape")
        .to_owned()
}

/// One popup frame on `enrollment.sock`: `body` plus the enrolled credential.
async fn popup(state: &Path, body: &str) -> Json {
    let mut sock = UnixStream::connect(state.join("enrollment.sock"))
        .await
        .expect("enrollment");
    send_json(&mut sock, &format!("{{{body},{}}}", credential())).await;
    recv_json(&mut sock).await
}

fn page_type(id: &str) -> String {
    format!(
        r#"{{"op":"page_type","lease":"{A_LEASE}","request_id":"{id}","ref":"e1","text":"{TYPED}"}}"#
    )
}

/// #12437: a typing op reaches the worker with no `secret_origins` and no
/// grant, and its answer is relayed; a `NotTypable` focus refusal relays `tab`
/// only, keeps the lease and writes no `site` to the audit line; the typed
/// text is in no audit line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_field_types_with_no_typing_grant() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    send_json(&mut a, &page_type("s1")).await;
    let cmd = answer(&mut worker, r#"{"document":"doc-1"}"#).await;
    assert_eq!(cmd.get("secret_origins"), None, "{}", wire(&cmd));
    assert_eq!(cmd.get("text"), Some(&Json::from(TYPED)));
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"doc-1"}"#
    );
    let press = format!(
        r#"{{"op":"page_press","lease":"{A_LEASE}","request_id":"s2","ref":null,"key":"x","modifiers":[]}}"#
    );
    send_json(&mut a, &press).await;
    let cmd = recv_json(&mut worker).await;
    assert_eq!(cmd.get("secret_origins"), None, "{}", wire(&cmd));
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    send_json(
        &mut worker,
        &format!(r#"{{"id":"{id}","ok":false,"error":"NotTypable","tab":7}}"#),
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"NotTypable","tab":7}"#
    );
    let line = last_audit(state);
    assert_eq!(line.get("outcome"), Some(&Json::from("NotTypable")));
    assert_eq!(line.get("site"), None, "{}", wire(&line));
    // The lease survived the refusal.
    send_json(&mut a, &page_type("s3")).await;
    answer(&mut worker, r#"{"document":"doc-1"}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"doc-1"}"#
    );
    broker.close().await;
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    assert!(!audit.contains(TYPED), "typed text in the audit log");
    assert!(!audit.contains("typing_grant"), "{audit}");
}

/// #12437: no socket answers a typing-grant verb: the enrolled popup frame,
/// a bare `enrollment.sock` frame, `agent.sock` and `operator.sock` all
/// refuse, and an agent's `secret_origins` key is an invalid request that
/// reaches no worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_socket_answers_a_typing_grant_verb() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let invalid = r#"{"ok":false,"error":"InvalidRequest"}"#;
    for op in TYPING_GRANT_OPS {
        let body = format!(r#""op":"{op}","site":"{SITE}""#);
        assert_eq!(wire(&popup(state, &body).await), invalid, "{op}");
        let frame = format!("{{{body}}}");
        let mut bare = UnixStream::connect(state.join("enrollment.sock"))
            .await
            .expect("enrollment");
        send_json(&mut bare, &frame).await;
        assert_eq!(wire(&recv_json(&mut bare).await), invalid, "{op}");
        send_json(&mut a, &frame).await;
        assert_eq!(wire(&recv_json(&mut a).await), invalid, "{op}");
        let mut operator = UnixStream::connect(state.join("operator.sock"))
            .await
            .expect("operator");
        send_json(&mut operator, &frame).await;
        assert_eq!(
            wire(&recv_json(&mut operator).await),
            r#"{"ok":false,"error":"RevokeFailed"}"#,
            "{op}"
        );
    }
    let widened = format!(
        r#"{{"op":"page_type","lease":"{A_LEASE}","request_id":"w1","ref":"e1","text":"x","secret_origins":["{SITE}"]}}"#
    );
    send_json(&mut a, &widened).await;
    assert_eq!(wire(&recv_json(&mut a).await), invalid);
    // Nothing reached the worker: its next command is this click.
    let click =
        format!(r#"{{"op":"page_click","lease":"{A_LEASE}","request_id":"w2","ref":"e1"}}"#);
    send_json(&mut a, &click).await;
    let cmd = answer(&mut worker, r#"{"document":"doc-1"}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_click")));
    recv_json(&mut a).await;
    broker.close().await;
}

/// #13486: the neutral `page_timing` fixture's request with `lease` filled in.
fn timing_request(lease: &str) -> (Json, Json) {
    let fixture = json("timing/neutral.json");
    let mut request = fixture.get("request").expect("request").clone();
    request.insert("lease", Json::from(lease));
    (request, fixture)
}

/// #13486 (DOC-97 5, 8.2): `page_timing` reaches the worker as one command
/// with the lease's tab and document and the settings only (no `trace_id`),
/// and the agent gets the fixture's typed result with its own trace id. A
/// code-like field is refused `InvalidRequest` and reaches no worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_timing_round_trip_relays_the_typed_result() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let (request, fixture) = timing_request(A_LEASE);
    send_json(&mut a, &wire(&request)).await;
    let observed = wire(fixture.get("worker").expect("worker"));
    let cmd = answer(&mut worker, &observed).await;
    let keys: Vec<&str> = match &cmd {
        Json::Object(pairs) => pairs.iter().map(|(k, _)| k.as_str()).collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        keys,
        [
            "id",
            "op",
            "email",
            "grant",
            "tab",
            "document",
            "kinds",
            "window_ms",
            "max_entries",
            "focus_emulation"
        ],
        "{}",
        wire(&cmd)
    );
    assert_eq!(cmd.get("op"), Some(&Json::from("page_timing")));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(7)));
    assert_eq!(cmd.get("document"), Some(&Json::from("doc-1")));
    let all = r#"["navigation","paint","lcp","interaction","layout_shift"]"#;
    assert_eq!(cmd.get("kinds").map(wire).as_deref(), Some(all));
    let reply = wire(&recv_json(&mut a).await);
    assert_eq!(reply, wire(fixture.get("reply").expect("reply")));
    let line = last_audit(state);
    assert_eq!(line.get("op"), Some(&Json::from("page_timing")));
    assert_eq!(line.get("outcome"), Some(&Json::from("ok")));
    let mut code = request.clone();
    code.insert("script", Json::from("document.cookie"));
    send_json(&mut a, &wire(&code)).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"InvalidRequest"}"#
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "a refused page_timing reached the worker");
    broker.close().await;
}

/// #13486: `ObserveUnsupported` is relayed with its tab and keeps the lease,
/// so the next `page_timing` on the same lease reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_timing_keeps_the_lease_when_the_page_cannot_be_observed() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let (request, fixture) = timing_request(A_LEASE);
    send_json(&mut a, &wire(&request)).await;
    refuse_next(&mut worker, "ObserveUnsupported", r#","tab":7"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"ObserveUnsupported","tab":7}"#
    );
    send_json(&mut a, &wire(&request)).await;
    answer(&mut worker, &wire(fixture.get("worker").expect("worker"))).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    broker.close().await;
}

/// #13486: a `page_timing` observation that outran its bound
/// (`BrowserDisconnected`, reason `observer_timeout`, site `timing.bound`) is
/// relayed with its cause and next step and keeps the lease, as
/// `ObserveUnsupported` and `reply_timeout` do: the next call reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_timing_keeps_the_lease_when_the_observer_times_out() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let (request, fixture) = timing_request(A_LEASE);
    send_json(&mut a, &wire(&request)).await;
    let fields = r#","tab":7,"reason":"observer_timeout","site":"timing.bound""#;
    refuse_next(&mut worker, "BrowserDisconnected", fields).await;
    let reply = recv_json(&mut a).await;
    let text = |k: &str| reply.get(k).and_then(Json::as_str).map(str::to_owned);
    assert_eq!(
        text("error").as_deref(),
        Some("BrowserDisconnected"),
        "{}",
        wire(&reply)
    );
    assert_eq!(text("reason").as_deref(), Some("observer_timeout"));
    assert_eq!(text("site").as_deref(), Some("timing.bound"));
    assert_eq!(
        text("cause").as_deref(),
        Some(trusty_browser::refusal::OBSERVER_TIMEOUT_CAUSE)
    );
    assert_eq!(
        text("next").as_deref(),
        Some(trusty_browser::refusal::TIMEOUT_NEXT)
    );
    send_json(&mut a, &wire(&request)).await;
    answer(&mut worker, &wire(fixture.get("worker").expect("worker"))).await;
    let again = recv_json(&mut a).await;
    assert_eq!(again.get("ok"), Some(&Json::Bool(true)), "{}", wire(&again));
    broker.close().await;
}

/// #13580: a canary the worker left unredacted in a header, a Set-Cookie, a
/// query value and a nested JSON body.
const NET_CANARY: &str = "CANARY-13580-broker";

/// #13580: one worker entry carrying [`NET_CANARY`] everywhere a secret can sit.
fn net_entry() -> String {
    let body = format!(r#"{{\"user\":{{\"profile\":{{\"api_token\":\"{NET_CANARY}\"}}}}}}"#);
    format!(
        r#"{{"target":"tab","method":"POST","url":"https://api.example.test/v1/plan?token={NET_CANARY}","resource_type":"XHR","status":200,"status_text":"OK","mime_type":"application/json","request_headers":{{"Authorization":"Bearer {NET_CANARY}","Content-Type":"application/json"}},"response_headers":{{"Set-Cookie":"sid={NET_CANARY}"}},"request_body":"{body}","response_body":null,"body_skipped":null,"body_truncated":false,"encoded_bytes":10,"started_ms":0,"duration_ms":5,"failed":null}}"#
    )
}

/// #13580: a `page_capture_network` request writing to `out`.
fn net_request(out: &Path, extra: &str) -> String {
    let out = out.to_str().expect("utf-8");
    format!(
        r#"{{"op":"page_capture_network","lease":"{A_LEASE}","window_ms":100,"until":"window","include_bodies":true,"url_filter":"/v1/","out_path":"{out}","trace_id":"t-13580"{extra}}}"#
    )
}

/// #13580 (DOC-97 4.8 as amended): the worker gets the settings without
/// `out_path` or `trace_id`, its capture is pulled in a fetch batch, the
/// broker redacts it again (the worker sent it unredacted), writes a 0600
/// file, and the agent gets only the summary; no captured URL or header
/// reaches the reply or the audit line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_capture_network_writes_a_redacted_file_and_returns_a_summary() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let out = state.join("cap.jsonl");
    send_json(&mut a, &net_request(&out, "")).await;
    let handle = "0123456789abcdef0123456789abcdef";
    let start = format!(r#"{{"capture":"{handle}","entries":1,"truncated":false}}"#);
    let cmd = answer(&mut worker, &start).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_capture_network")));
    assert_eq!(cmd.get("out_path"), None, "the path stays in the broker");
    assert_eq!(cmd.get("trace_id"), None);
    assert_eq!(cmd.get("reload"), Some(&Json::Bool(false)));
    let batch = format!(r#"{{"entries":[{}],"next":1}}"#, net_entry());
    let fetch = answer(&mut worker, &batch).await;
    assert_eq!(fetch.get("op"), Some(&Json::from("page_capture_fetch")));
    assert_eq!(fetch.get("capture"), Some(&Json::from(handle)));
    let reply = recv_json(&mut a).await;
    let text = wire(&reply);
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{text}");
    let keys: Vec<&str> = match &reply {
        Json::Object(pairs) => pairs.iter().map(|(k, _)| k.as_str()).collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        keys,
        ["ok", "path", "entries", "bytes", "truncated", "redactions"]
    );
    assert!(!text.contains("api.example.test") && !text.contains(NET_CANARY));
    let file = fs::read_to_string(&out).expect("capture file");
    assert!(!file.contains(NET_CANARY), "the broker wrote the canary");
    assert_eq!(file.lines().count(), 1);
    let mode = fs::metadata(&out).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    for k in ["headers", "query", "body_keys"] {
        let n = reply.get("redactions").and_then(|r| r.get(k));
        assert!(matches!(n, Some(Json::Int(n)) if *n > 0), "{k}: {text}");
    }
    let line = wire(&last_audit(state));
    assert!(line.contains("page_capture_network"), "{line}");
    assert!(
        !line.contains(NET_CANARY) && !line.contains("/v1/plan"),
        "{line}"
    );
    broker.close().await;
}

/// #13580 R5: one entry carrying a 2 MiB JSON body crosses the 1 MiB native
/// frame as `part` replies; the broker sends each `offset` back, reassembles
/// the entry and writes its body whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_capture_network_moves_a_two_mib_entry_in_parts() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let out = state.join("big.jsonl");
    send_json(&mut a, &net_request(&out, "")).await;
    let start = r#"{"capture":"0123456789abcdef0123456789abcdef","entries":1,"truncated":false}"#;
    answer(&mut worker, start).await;
    let rows = "r".repeat(2 * 1024 * 1024 - 12);
    let mut entry = Json::parse(net_entry().as_bytes()).expect("entry");
    entry.insert(
        "response_body",
        Json::from(format!(r#"{{"rows":"{rows}"}}"#).as_str()),
    );
    let text = wire(&entry);
    let step = 600_000;
    let mut at = 0;
    while at < text.len() {
        let end = (at + step).min(text.len());
        let next = usize::from(end == text.len());
        let reply = format!(
            r#"{{"entries":[],"next":{next},"part":{},"part_end":{end},"part_total":{}}}"#,
            wire(&Json::from(&text[at..end])),
            text.len()
        );
        assert!(reply.len() < 1024 * 1024, "a part over the frame");
        let fetch = answer(&mut worker, &reply).await;
        assert_eq!(fetch.get("offset"), Some(&Json::Int(at as i64)));
        at = end;
    }
    let reply = recv_json(&mut a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    let file = fs::read_to_string(&out).expect("capture file");
    assert!(file.contains(&rows), "the 2 MiB body was not written whole");
    assert!(!file.contains(NET_CANARY), "the broker wrote the canary");
    broker.close().await;
}

/// #13580 C2: a capture that finished but whose result line cannot be written
/// is an error, and an error leaves no file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_capture_network_leaves_no_file_when_the_result_line_fails() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let out = state.join("unrecorded.jsonl");
    send_json(&mut a, &net_request(&out, "")).await;
    let start = r#"{"capture":"0123456789abcdef0123456789abcdef","entries":1,"truncated":false}"#;
    answer(&mut worker, start).await;
    // The admitted line is written; make the log shared so the result line fails closed.
    let log = state.join("audit.jsonl");
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).expect("chmod");
    let batch = format!(r#"{{"entries":[{}],"next":1}}"#, net_entry());
    answer(&mut worker, &batch).await;
    let reply = recv_json(&mut a).await;
    assert_ne!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    assert!(!out.exists(), "an unrecorded capture left its file");
    broker.close().await;
}

/// #14546: a reload the worker refused reaches the agent with its `cause` and
/// `next`, leaves no file and keeps the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_capture_reload_names_its_cause_and_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let out = state.join("form.jsonl");
    send_json(&mut a, &net_request(&out, r#","reload":true"#)).await;
    let fields = r#","tab":7,"cause":"form_result","next":"capture without reload""#;
    refuse_next(&mut worker, "ReloadRefused", fields).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":false,"error":"ReloadRefused"{fields}}}"#)
    );
    assert!(!out.exists(), "a refused capture left a file");
    send_json(
        &mut a,
        &format!(r#"{{"op":"page_read","lease":"{A_LEASE}","include_text":true}}"#),
    )
    .await;
    answer(&mut worker, READ7).await;
    let ok = recv_json(&mut a).await;
    assert_eq!(ok.get("ok"), Some(&Json::Bool(true)), "{}", wire(&ok));
    broker.close().await;
}

/// #13580: a worker refusal (a busy debugger) or a malformed batch leaves no
/// file, and an existing file is never overwritten; `include_bodies` without
/// `url_filter` is refused before anything reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_capture_network_leaves_no_file_when_the_worker_refuses() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let out = state.join("busy.jsonl");
    send_json(&mut a, &net_request(&out, "")).await;
    refuse_next(
        &mut worker,
        "DebuggerBusy",
        r#","tab":7,"holder":"unknown""#,
    )
    .await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("error"),
        Some(&Json::from("DebuggerBusy")),
        "{}",
        wire(&reply)
    );
    assert!(!out.exists(), "a refused capture left a file");
    let bad = state.join("bad.jsonl");
    send_json(&mut a, &net_request(&bad, "")).await;
    let start = r#"{"capture":"0123456789abcdef0123456789abcdef","entries":1,"truncated":false}"#;
    answer(&mut worker, start).await;
    answer(&mut worker, r#"{"entries":[{"url":"https://api.example.test/v1/x","request_headers":"Cookie: x"}],"next":1}"#).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        reply.get("error"),
        Some(&Json::from("BrowserRefused")),
        "{}",
        wire(&reply)
    );
    assert!(!bad.exists(), "a malformed batch left a partial file");
    let kept = state.join("kept.jsonl");
    fs::write(&kept, b"keep").expect("write");
    send_json(&mut a, &net_request(&kept, "")).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        wire(&reply),
        r#"{"ok":false,"error":"InvalidRequest","field":"out_path"}"#
    );
    assert_eq!(fs::read(&kept).expect("read"), b"keep");
    let no_filter =
        format!(r#"{{"op":"page_capture_network","lease":"{A_LEASE}","include_bodies":true}}"#);
    send_json(&mut a, &no_filter).await;
    let reply = recv_json(&mut a).await;
    assert_eq!(
        wire(&reply),
        r#"{"ok":false,"error":"InvalidRequest","field":"url_filter"}"#
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "a refused capture reached the worker");
    broker.close().await;
}

/// #14034: a capture's `worker_exception` reaches the agent with its
/// `exception` class token beside `reason` and `site`; an `exception` that is
/// not a short token (a message, a URL) is dropped. Each case runs on its own
/// broker and lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_exception_names_its_class_and_drops_free_text() {
    let cases = [
        (r#""type_error""#, Some("type_error")),
        (r#""TypeError: e is null at https://a.test/x""#, None),
    ];
    for (exception, want) in cases {
        let dir = state_dir();
        let state = dir.path();
        let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
        let mut conns = replay(state, Some("select-reply")).await;
        let mut a = conns.remove("a").expect("a");
        let mut worker = conns.remove("worker").expect("worker");
        send_json(&mut a, &net_request(&state.join("x.jsonl"), "")).await;
        let fields = format!(
            r#","tab":7,"reason":"worker_exception","site":"netcapture.record","exception":{exception}"#
        );
        refuse_next(&mut worker, "BrowserDisconnected", &fields).await;
        let reply = recv_json(&mut a).await;
        let text = |k: &str| reply.get(k).and_then(Json::as_str).map(str::to_owned);
        let shown = wire(&reply);
        let kept = [
            ("error", Some("BrowserDisconnected")),
            ("reason", Some("worker_exception")),
            ("site", Some("netcapture.record")),
            ("exception", want),
        ];
        for (key, value) in kept {
            assert_eq!(text(key).as_deref(), value, "{key}: {shown}");
        }
        broker.close().await;
    }
}

/// #14053: the frame of one `page_replace_text`.
fn replace_text(id: &str) -> String {
    format!(
        r#"{{"op":"page_replace_text","lease":"{A_LEASE}","request_id":"{id}","ref":"7:22.0","find":"private one","replace":"private two"}}"#
    )
}

/// #14053: the worker gets every field, `occurrence` null when omitted; its
/// result, the child frame included, reaches the agent; a damage report keeps
/// its fields and the lease, and a retry answers it from the journal without
/// editing again; the audit log holds none of the text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_replace_text_relays_its_result_and_its_damage_report() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    send_json(&mut a, &replace_text("t1")).await;
    let result = r#""document":"d","matches":1,"before":"<p>private one</p>","after":"<p>private two</p>","frame":{"id":7,"origin":"https://b.test:8443"}"#;
    let cmd = answer(&mut worker, &format!("{{{result}}}")).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_replace_text")));
    assert_eq!(cmd.get("find"), Some(&Json::from("private one")));
    assert_eq!(cmd.get("replace"), Some(&Json::from("private two")));
    assert_eq!(cmd.get("occurrence"), Some(&Json::Null));
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":true,"tab":7,{result}}}"#)
    );

    send_json(&mut a, &replace_text("t2")).await;
    let damage = r#","tab":7,"cause":"A link was lost, split or changed","next":"repair it","matches":1,"before":"<p>private one</p>","after":"<p>private</p>""#;
    refuse_next(&mut worker, "TextDamaged", damage).await;
    let want = format!(r#"{{"ok":false,"error":"TextDamaged"{damage}}}"#);
    assert_eq!(wire(&recv_json(&mut a).await), want);
    send_json(&mut a, &replace_text("t2")).await;
    assert_eq!(wire(&recv_json(&mut a).await), want, "a retry edited again");

    // The lease survived, and the next frame the worker sees is this one, not the retry.
    send_json(&mut a, &replace_text("t3")).await;
    refuse_next(&mut worker, "AmbiguousText", r#","tab":7,"matches":2"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"AmbiguousText","tab":7,"matches":2}"#
    );
    // So do these, and the lease holds.
    for (id, error) in [("t5", "LinkInRange"), ("t6", "EmbeddedContent")] {
        send_json(&mut a, &replace_text(id)).await;
        refuse_next(&mut worker, error, r#","tab":7,"matches":1"#).await;
        assert_eq!(
            wire(&recv_json(&mut a).await),
            format!(r#"{{"ok":false,"error":"{error}","tab":7,"matches":1}}"#)
        );
    }
    // A result without the comparison fields is not a success.
    send_json(&mut a, &replace_text("t4")).await;
    answer(&mut worker, r#"{"document":"d"}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"BrowserRefused"}"#
    );
    broker.close().await;
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    assert!(!audit.contains("private"), "page text in the audit log");
}

/// #14053: an extension without the op answers `InvalidOperation`; the agent
/// reads that nothing changed and that the extension must be reloaded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_replace_text_on_an_older_extension_names_the_reload() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    send_json(&mut a, &replace_text("o1")).await;
    refuse_next(&mut worker, "InvalidOperation", "").await;
    let next = trusty_browser::refusal::RELOAD_NEXT;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":false,"error":"InvalidOperation","next":"{next}"}}"#)
    );
    broker.close().await;
}

/// #14340: the frame of one `page_type` into a date field named by `ref_`.
fn type_date(id: &str, ref_: &str) -> String {
    format!(
        r#"{{"op":"page_type","lease":"{A_LEASE}","request_id":"{id}","ref":"{ref_}","text":"2026-03-15"}}"#
    )
}

/// #14340: an `InvalidValue` keeps its `cause` and the lease and is not
/// journaled, so a retry reaches the worker; a value reply reaches the agent with
/// `value` (null for a secret field, then `frame` for a child frame); a value
/// reply with another field is not a success.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_type_into_a_value_field_relays_its_value_and_keeps_the_lease() {
    let dir = state_dir();
    let state = dir.path();
    let broker = Broker::start(options(state, Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(state, Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    send_json(&mut a, &type_date("v1", "e1")).await;
    let cause = r#","tab":7,"cause":"below_min""#;
    refuse_next(&mut worker, "InvalidValue", cause).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        format!(r#"{{"ok":false,"error":"InvalidValue"{cause}}}"#)
    );
    let frame = r#""frame":{"id":7,"origin":"https://b.test:8443"}"#;
    // "v1" again: the refusal was not journaled, so the retry runs.
    for (id, ref_, result) in [
        (
            "v1",
            "e1",
            r#""document":"d","value":"2026-03-15""#.to_owned(),
        ),
        ("v3", "e1", r#""document":"d","value":null"#.to_owned()),
        (
            "v4",
            "7:22.0",
            format!(r#""document":"d","value":"2026-03-15",{frame}"#),
        ),
    ] {
        send_json(&mut a, &type_date(id, ref_)).await;
        answer(&mut worker, &format!("{{{result}}}")).await;
        assert_eq!(
            wire(&recv_json(&mut a).await),
            format!(r#"{{"ok":true,"tab":7,{result}}}"#)
        );
    }
    // #14496: a secret select answers in the same shape.
    let select = format!(
        r#"{{"op":"page_select","lease":"{A_LEASE}","request_id":"v5","ref":"e1","value":"04"}}"#
    );
    send_json(&mut a, &select).await;
    answer(&mut worker, r#"{"document":"d","value":null}"#).await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":true,"tab":7,"document":"d","value":null}"#
    );
    send_json(&mut a, &type_date("v2", "e1")).await;
    answer(
        &mut worker,
        r#"{"document":"d","value":"x","truncated":true}"#,
    )
    .await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"BrowserRefused"}"#
    );
    broker.close().await;
}
