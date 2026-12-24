//! Grant lifecycle on a live broker: worker loss, rebinding and browser restart (`grants.py`).

mod common;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{fixture_key, fixture_service, state_dir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::entropy::Monotonic;
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::pyjson::Json;
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

const PROFILE: &str = "0dcdaf05-6de3-4872-9ad0-186105244c23";
const EMAIL: &str = "alpha@example.test";
const KEY: &str = "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418";
const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[derive(Clone)]
struct Manual(Arc<Mutex<f64>>);

impl Monotonic for Manual {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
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

async fn call(s: &mut UnixStream, body: &str) -> Json {
    put(s, body).await;
    recv(s).await
}

/// Write one frame without waiting for a reply.
async fn put(s: &mut UnixStream, body: &str) {
    s.write_all(&(body.len() as u32).to_ne_bytes())
        .await
        .expect("head");
    s.write_all(body.as_bytes()).await.expect("body");
}

/// #13361: answer the worker's next command with `result`; returns the command.
async fn answer(worker: &mut UnixStream, result: &str) -> Json {
    let cmd = recv(worker).await;
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    let email = cmd.get("email").and_then(Json::as_str).expect("email");
    let tab = cmd.get("tab").cloned().unwrap_or(Json::Null);
    let tab = tab.dumps(false).expect("tab");
    let reply =
        format!(r#"{{"id":"{id}","ok":true,"email":"{email}","result":{result},"tab":{tab}}}"#);
    put(worker, &reply).await;
    cmd
}

async fn recv(s: &mut UnixStream) -> Json {
    let mut head = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut head))
        .await
        .expect("in time")
        .expect("reply");
    let mut reply = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut reply).await.expect("reply body");
    Json::parse(&reply).expect("json")
}

async fn once(state: &std::path::Path, sock: &str, body: &str) -> Json {
    let mut s = UnixStream::connect(state.join(sock))
        .await
        .expect("connect");
    call(&mut s, body).await
}

async fn handshake(state: &std::path::Path, incarnation: &str) -> UnixStream {
    let mut s = UnixStream::connect(state.join("service.sock"))
        .await
        .expect("connect");
    let hello = format!(
        r#"{{"type":"hello","profile":"{PROFILE}","email":"{EMAIL}","incarnation":"{incarnation}","nonce":"{NONCE}"}}"#
    );
    let challenge = call(&mut s, &hello).await;
    let server = challenge
        .get("nonce")
        .and_then(Json::as_str)
        .expect("nonce")
        .to_owned();
    let fields = Hello {
        profile: PROFILE,
        email: EMAIL,
        incarnation,
        nonce: NONCE,
    };
    let proof = pairing_proof(KEY, Role::Extension, &fields, &server).expect("proof");
    let mut ack = call(&mut s, &format!(r#"{{"type":"proof","proof":"{proof}"}}"#)).await;
    // A grant the new incarnation may not rebind is ended with a `grant_end` frame first.
    if ack.get("op").and_then(Json::as_str) == Some("grant_end") {
        ack = recv(&mut s).await;
    }
    assert_eq!(ack.get("ok"), Some(&Json::Bool(true)), "{ack:?}");
    s
}

fn grant_count(reply: &Json) -> usize {
    match reply.get("profiles") {
        Some(Json::Array(list)) => list.len(),
        _ => usize::MAX,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_survives_a_worker_stop_until_the_browser_restarts() {
    let dir = state_dir();
    let state = dir.path();
    let store = MemoryKeyStore::new();
    let account = fs::canonicalize(state)
        .expect("canon")
        .to_string_lossy()
        .into_owned();
    store
        .set(&fixture_service(), &account, &fixture_key())
        .expect("key");
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let mut options = BrokerOptions::new(state, Box::new(store));
    options.service = fixture_service();
    options.clock = Arc::new(clock.clone());
    options.host_check = Arc::new(Open);
    let broker = Broker::start(options).expect("start");
    let cred = format!(r#""profile":"{PROFILE}","email":"{EMAIL}","key":"{KEY}""#);
    let paired = once(
        state,
        "enrollment.sock",
        &format!(r#"{{"op":"pair",{cred}}}"#),
    )
    .await;
    assert_eq!(paired.get("ok"), Some(&Json::Bool(true)));

    let worker = handshake(state, "inc-1").await;
    let connected = once(
        state,
        "enrollment.sock",
        &format!(r#"{{"op":"connect",{cred}}}"#),
    )
    .await;
    assert_eq!(
        connected.get("ok"),
        Some(&Json::Bool(true)),
        "{connected:?}"
    );
    // #11570: Chrome stops the idle MV3 worker; the port closes while the browser stays open.
    drop(worker);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Far past the old 45 s grace the grant is still listed and attachable.
    *clock.0.lock().expect("clock") = 1000.0 + 31.0 * 60.0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        grant_count(&once(state, "agent.sock", r#"{"op":"profiles"}"#).await),
        1
    );
    let attached = once(state, "agent.sock", r#"{"op":"attach"}"#).await;
    assert_eq!(attached.get("ok"), Some(&Json::Bool(true)), "{attached:?}");
    // The woken worker, same browser incarnation, rebinds the grant.
    let worker = handshake(state, "inc-1").await;
    assert_eq!(
        grant_count(&once(state, "agent.sock", r#"{"op":"profiles"}"#).await),
        1
    );
    drop(worker);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // A second stop, another long wait: still listed.
    *clock.0.lock().expect("clock") = 1000.0 + 120.0 * 60.0;
    assert_eq!(
        grant_count(&once(state, "agent.sock", r#"{"op":"profiles"}"#).await),
        1
    );
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    assert!(!audit.contains(r#""outcome":"browser_gone""#), "{audit}");

    // A browser restart brings a new incarnation: only that ends the grant.
    let worker = handshake(state, "inc-2").await;
    assert_eq!(
        grant_count(&once(state, "agent.sock", r#"{"op":"profiles"}"#).await),
        0
    );
    drop(worker);
    broker.close().await;
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    assert!(audit.contains(r#""event":"grant_reuse""#), "{audit}");
    assert!(audit.contains(r#""outcome":"browser_gone""#), "{audit}");
}

fn start(state: &std::path::Path, clock: &Manual) -> Broker {
    let store = MemoryKeyStore::new();
    let account = fs::canonicalize(state)
        .expect("canon")
        .to_string_lossy()
        .into_owned();
    store
        .set(&fixture_service(), &account, &fixture_key())
        .expect("key");
    let mut options = BrokerOptions::new(state, Box::new(store));
    options.service = fixture_service();
    options.clock = Arc::new(clock.clone());
    options.host_check = Arc::new(Open);
    Broker::start(options).expect("start")
}

fn cred() -> String {
    format!(r#""profile":"{PROFILE}","email":"{EMAIL}","key":"{KEY}""#)
}

/// Pair, attach a worker and connect; returns the grant id. The worker is dropped.
async fn connected(state: &std::path::Path) -> String {
    let c = cred();
    let paired = once(state, "enrollment.sock", &format!(r#"{{"op":"pair",{c}}}"#)).await;
    assert_eq!(paired.get("ok"), Some(&Json::Bool(true)));
    let worker = handshake(state, "inc-1").await;
    let reply = once(
        state,
        "enrollment.sock",
        &format!(r#"{{"op":"connect",{c}}}"#),
    )
    .await;
    drop(worker);
    reply
        .get("grant")
        .and_then(Json::as_str)
        .expect("grant")
        .to_owned()
}

async fn listed(state: &std::path::Path) -> usize {
    grant_count(&once(state, "agent.sock", r#"{"op":"profiles"}"#).await)
}

/// #11528: a restart keeps the grant; the stored incarnation decides its fate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_keeps_a_grant_until_a_new_incarnation() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let first = start(state, &clock);
    let grant = connected(state).await;
    first.close().await;

    let stored = fs::read_to_string(state.join("grants.json")).expect("store");
    assert!(stored.contains(&grant), "{stored}");
    assert!(!stored.contains(KEY), "the store must not hold the key");

    let second = start(state, &clock);
    assert_eq!(listed(state).await, 1, "grant must survive the restart");
    // #11570: no timer ends it; the same incarnation rebinds it long after the restart.
    *clock.0.lock().expect("clock") = 1000.0 + 31.0 * 60.0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(listed(state).await, 1, "no grace timer may end the grant");
    let worker = handshake(state, "inc-1").await;
    assert_eq!(listed(state).await, 1);
    drop(worker);
    second.close().await;

    // A new worker incarnation after a restart ends the grant.
    let third = start(state, &clock);
    let worker = handshake(state, "inc-2").await;
    assert_eq!(
        listed(state).await,
        0,
        "a different incarnation must not rebind"
    );
    drop(worker);
    third.close().await;
    // And the ended grant does not come back on the next start.
    let fourth = start(state, &clock);
    assert_eq!(listed(state).await, 0, "the ended grant must not come back");
    fourth.close().await;
}

/// #11528: no grant outlives its revocation, even across a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_grant_does_not_return_after_a_restart() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let first = start(state, &clock);
    let grant = connected(state).await;
    let revoked = once(
        state,
        "operator.sock",
        &format!(r#"{{"op":"revoke_grant","grant":"{grant}"}}"#),
    )
    .await;
    assert_eq!(revoked.get("ok"), Some(&Json::Bool(true)), "{revoked:?}");
    first.close().await;
    let second = start(state, &clock);
    assert_eq!(listed(state).await, 0);
    second.close().await;
}

/// #11529: a refused hello carries the published asset stamp, so a stale worker that never
/// reaches the acknowledgement can still reload itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_handshake_carries_the_published_asset_stamp() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let broker = start(state, &clock);
    let c = cred();
    let paired = once(state, "enrollment.sock", &format!(r#"{{"op":"pair",{c}}}"#)).await;
    assert_eq!(paired.get("ok"), Some(&Json::Bool(true)));
    trusty_browser::assets::extension_path(state).expect("publish");
    let stamp = trusty_browser::assets::published(state).expect("stamp");

    let mut s = UnixStream::connect(state.join("service.sock"))
        .await
        .expect("connect");
    let hello = format!(
        r#"{{"type":"hello","profile":"{PROFILE}","email":"{EMAIL}","incarnation":"inc-1","nonce":"{NONCE}"}}"#
    );
    let challenge = call(&mut s, &hello).await;
    assert_eq!(
        challenge.get("type").and_then(Json::as_str),
        Some("challenge")
    );
    let bad = "0".repeat(64);
    let refusal = call(&mut s, &format!(r#"{{"type":"proof","proof":"{bad}"}}"#)).await;
    assert_eq!(refusal.get("ok"), Some(&Json::Bool(false)), "{refusal:?}");
    assert_eq!(
        refusal.get("assets").and_then(Json::as_str),
        Some(stamp.as_str()),
        "{refusal:?}"
    );
    broker.close().await;
}

/// #11528 criterion (c): when a rewrite AND the delete both fail, the store is stale, so the
/// broker refuses new grants until a later persist succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_store_refuses_new_grants_until_a_persist_succeeds() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use trusty_browser::grant_store::StoreIo;

    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let failing = Arc::new(AtomicBool::new(false));
    let (w, r) = (failing.clone(), failing.clone());
    let real = StoreIo::default();
    let (real_write, real_remove) = (real.write.clone(), real.remove.clone());
    let io = StoreIo {
        write: Arc::new(move |p, t| {
            if w.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("injected write failure"));
            }
            real_write(p, t)
        }),
        remove: Arc::new(move |p| {
            if r.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("injected delete failure"));
            }
            real_remove(p)
        }),
    };
    let store = MemoryKeyStore::new();
    let account = fs::canonicalize(state)
        .expect("canon")
        .to_string_lossy()
        .into_owned();
    store
        .set(&fixture_service(), &account, &fixture_key())
        .expect("key");
    let mut options = BrokerOptions::new(state, Box::new(store));
    options.service = fixture_service();
    options.clock = Arc::new(clock.clone());
    options.host_check = Arc::new(Open);
    let broker = Broker::start_with_store_io(options, io).expect("start");

    let c = cred();
    let connect = format!(r#"{{"op":"connect",{c}}}"#);
    let paired = once(state, "enrollment.sock", &format!(r#"{{"op":"pair",{c}}}"#)).await;
    assert_eq!(paired.get("ok"), Some(&Json::Bool(true)));
    let worker = handshake(state, "inc-1").await;
    let first = once(state, "enrollment.sock", &connect).await;
    let grant = first.get("grant").and_then(Json::as_str).expect("grant");

    // Revoke while the disk refuses both the rewrite and the delete.
    failing.store(true, Ordering::SeqCst);
    let revoked = once(
        state,
        "operator.sock",
        &format!(r#"{{"op":"revoke_grant","grant":"{grant}"}}"#),
    )
    .await;
    assert_eq!(revoked.get("ok"), Some(&Json::Bool(true)), "{revoked:?}");
    let refused = once(state, "enrollment.sock", &connect).await;
    assert_eq!(refused.get("ok"), Some(&Json::Bool(false)), "{refused:?}");
    assert_eq!(
        refused.get("error").and_then(Json::as_str),
        Some("GrantStoreStale"),
        "{refused:?}"
    );

    // The disk recovers: the next connect persists, clears the condition and connects.
    failing.store(false, Ordering::SeqCst);
    let again = once(state, "enrollment.sock", &connect).await;
    assert_eq!(again.get("ok"), Some(&Json::Bool(true)), "{again:?}");
    let stored = fs::read_to_string(state.join("grants.json")).expect("store");
    assert!(!stored.contains(grant), "revoked grant left in {stored}");
    drop(worker);
    broker.close().await;
}

/// Revoke a grant, then put back the store that still names it, as a rewrite and delete
/// that both failed would leave it.
async fn stale_store_after_revoke(state: &std::path::Path, clock: &Manual) {
    let first = start(state, clock);
    let grant = connected(state).await;
    let stale = fs::read(state.join("grants.json")).expect("store");
    let revoked = once(
        state,
        "operator.sock",
        &format!(r#"{{"op":"revoke_grant","grant":"{grant}"}}"#),
    )
    .await;
    assert_eq!(revoked.get("ok"), Some(&Json::Bool(true)), "{revoked:?}");
    first.close().await;
    fs::write(state.join("grants.json"), stale).expect("stale store");
}

/// #11582: a stale store naming a revoked grant does not restore it; `grant_end` is the tombstone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_store_does_not_restore_a_revoked_grant() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    stale_store_after_revoke(state, &clock).await;
    let second = start(state, &clock);
    assert_eq!(listed(state).await, 0, "a revoked grant must not return");
    second.close().await;
}

/// #11582: an audit log that cannot be read restores nothing (fail closed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_audit_log_restores_no_grant() {
    use std::os::unix::fs::PermissionsExt;
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    stale_store_after_revoke(state, &clock).await;
    let log = state.join("audit.jsonl");
    fs::set_permissions(&log, fs::Permissions::from_mode(0o000)).expect("chmod");
    let second = start(state, &clock);
    let count = listed(state).await;
    second.close().await;
    fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).expect("chmod back");
    assert_eq!(count, 0, "an unreadable audit log must not restore grants");
}

/// #12761: an extension reload brings a new browser incarnation, which ends the grant. A session
/// still attached to it must hear `GrantEnded` (reason `browser_gone`) and be closed, not answer
/// `BrowserDisconnected` on every op; a new Connect then attaches again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_hears_grant_ended_after_a_new_browser_incarnation() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let broker = start(state, &clock);
    let old = connected(state).await;
    // The old worker's port closes as the extension reloads; the grant turns away.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut held = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    let attached = call(&mut held, r#"{"op":"attach"}"#).await;
    assert_eq!(attached.get("ok"), Some(&Json::Bool(true)), "{attached:?}");

    // The reloaded extension says hello with a new incarnation: the grant ends.
    let worker = handshake(state, "inc-2").await;
    assert_eq!(
        listed(state).await,
        0,
        "a new incarnation must end the grant"
    );

    let reply = call(&mut held, r#"{"op":"tabs"}"#).await;
    assert_eq!(
        reply.get("error").and_then(Json::as_str),
        Some("GrantEnded"),
        "{reply:?}"
    );
    assert_eq!(
        reply.get("reason").and_then(Json::as_str),
        Some("browser_gone"),
        "{reply:?}"
    );
    // The broker closes the session after GrantEnded.
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), held.read(&mut byte))
        .await
        .expect("in time");
    assert_eq!(read.expect("read"), 0, "the ended session must be closed");

    // Connect again: a new grant, and a fresh attach reaches it.
    let c = cred();
    let again = once(
        state,
        "enrollment.sock",
        &format!(r#"{{"op":"connect",{c}}}"#),
    )
    .await;
    let new = again.get("grant").and_then(Json::as_str).expect("grant");
    assert_ne!(new, old, "Connect after the reload makes a new grant");
    let reattached = once(state, "agent.sock", r#"{"op":"attach"}"#).await;
    assert_eq!(
        reattached.get("grant").and_then(Json::as_str),
        Some(new),
        "{reattached:?}"
    );
    drop(worker);
    broker.close().await;
}

/// #12639 AC3: `browser_disconnect` closes the agent's socket and `browser_connect` attaches again.
/// The browser's grant, which carries the extension's host reach and so every tab's `access`, must
/// stay listed through that: the same grant answers the new attach, the worker hears no
/// `grant_end`, and no second Connect (the owner's click) is needed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disconnect_then_connect_keeps_the_browser_grant() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let broker = start(state, &clock);
    let grant = connected(state).await;
    let mut worker = handshake(state, "inc-1").await;

    // One agent attaches, then disconnects (its socket closes).
    let mut first = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    let attached = call(&mut first, r#"{"op":"attach"}"#).await;
    assert_eq!(
        attached.get("grant").and_then(Json::as_str),
        Some(grant.as_str()),
        "{attached:?}"
    );
    drop(first);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        listed(state).await,
        1,
        "a disconnect must not end the grant"
    );

    // Any agent connects again, by default or naming the profile: the same grant, no click.
    for hello in [
        r#"{"op":"attach"}"#.to_owned(),
        format!(r#"{{"op":"attach","profile":"{PROFILE}"}}"#),
    ] {
        let again = once(state, "agent.sock", &hello).await;
        assert_eq!(
            again.get("grant").and_then(Json::as_str),
            Some(grant.as_str()),
            "{hello}: {again:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(listed(state).await, 1);

    // The worker keeps its row and its host reach: no grant_end reached it.
    let mut head = [0u8; 4];
    if let Ok(read) =
        tokio::time::timeout(Duration::from_millis(300), worker.read_exact(&mut head)).await
    {
        read.expect("worker frame head");
        let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
        worker.read_exact(&mut body).await.expect("worker frame");
        let frame = Json::parse(&body).expect("json");
        assert_ne!(
            frame.get("op").and_then(Json::as_str),
            Some("grant_end"),
            "{frame:?}"
        );
    }
    drop(worker);
    broker.close().await;
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    assert!(!audit.contains(r#""event":"grant_end""#), "{audit}");
    assert_eq!(audit.matches(r#""event":"connect""#).count(), 1, "{audit}");
}

/// #13361: Chrome stops the idle MV3 worker and wakes it again: the same browser incarnation
/// comes back under a new worker generation. The session that opened a tab before the restart
/// still closes it, and the close reaches the new worker; another session still may not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opener_closes_its_tab_after_a_worker_restart() {
    let dir = state_dir();
    let state = dir.path();
    let clock = Manual(Arc::new(Mutex::new(1000.0)));
    let broker = start(state, &clock);
    connected(state).await;
    let mut worker = handshake(state, "inc-1").await;
    let mut opener = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    let attached = call(&mut opener, r#"{"op":"attach"}"#).await;
    assert_eq!(attached.get("ok"), Some(&Json::Bool(true)), "{attached:?}");
    let open = r#"{"op":"open_tab","request_id":"o12","url":"https://example.test/"}"#;
    put(&mut opener, open).await;
    let opened = r#"{"tab":12,"window":1,"access":true,"document":"d12","origin":"https://example.test","title":"New"}"#;
    let cmd = answer(&mut worker, opened).await;
    assert_eq!(cmd.get("op").and_then(Json::as_str), Some("page_open_tab"));
    let reply = recv(&mut opener).await;
    assert_eq!(reply.get("tab"), Some(&Json::Int(12)), "{reply:?}");

    // The worker restarts: its port closes, then the same incarnation says hello again.
    drop(worker);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut worker = handshake(state, "inc-1").await;

    let mut other = UnixStream::connect(state.join("agent.sock"))
        .await
        .expect("connect");
    let attached = call(&mut other, r#"{"op":"attach"}"#).await;
    assert_eq!(attached.get("ok"), Some(&Json::Bool(true)), "{attached:?}");
    let refused = call(
        &mut other,
        r#"{"op":"close_tab","request_id":"x12","tab":12}"#,
    )
    .await;
    assert_eq!(
        refused.get("error").and_then(Json::as_str),
        Some("TabNotLeased"),
        "another session closed the opener's tab: {refused:?}"
    );

    put(
        &mut opener,
        r#"{"op":"close_tab","request_id":"c12","tab":12}"#,
    )
    .await;
    let close = tokio::time::timeout(
        Duration::from_secs(2),
        answer(&mut worker, r#"{"closed":true}"#),
    )
    .await;
    let reply = recv(&mut opener).await;
    let cmd = close.unwrap_or_else(|_| panic!("no page_close_tab reached the worker: {reply:?}"));
    assert_eq!(cmd.get("op").and_then(Json::as_str), Some("page_close_tab"));
    assert_eq!(cmd.get("tab"), Some(&Json::Int(12)), "{cmd:?}");
    assert_eq!(reply.get("closed"), Some(&Json::Bool(true)), "{reply:?}");
    drop(worker);
    broker.close().await;
}
