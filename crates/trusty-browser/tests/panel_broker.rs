//! #13300: the Architect side panel on a live broker — owner gate, attestation,
//! reply routing and task ids, over the real sockets.
//!
//! Every email here is synthetic (`@example.com`). No sleep orders anything: each
//! wait is a bounded condition poll.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use common::{fixture_key, fixture_service, state_dir};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use trusty_browser::audit::Clock;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OWNER: Who = Who {
    profile: "0dcdaf05-6de3-4872-9ad0-186105244c23",
    email: "owner@example.com",
    key_byte: 0x11,
};
const GUEST: Who = Who {
    profile: "5a0e7f63-2c1b-4f0e-9d3a-6b1f0c2d9e81",
    email: "guest@example.com",
    key_byte: 0x22,
};
const WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Who {
    profile: &'static str,
    email: &'static str,
    /// The synthetic pairing key is this byte, 32 times (hex-encoded by [`Who::key`]).
    key_byte: u8,
}

impl Who {
    fn key(&self) -> String {
        hex::encode([self.key_byte; 32])
    }
}

struct Open;

impl HostCheck for Open {
    fn verify(&self, _: &std::os::unix::net::UnixStream, _: &Path) -> Result<(), HostRefused> {
        Ok(())
    }
}

/// A wall clock the test sets (seconds since the epoch).
#[derive(Clone)]
struct Wall(Arc<std::sync::Mutex<f64>>);

impl Clock for Wall {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Env {
    state: tempfile::TempDir,
    inbox: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            state: state_dir(),
            inbox: tempfile::tempdir().expect("inbox"),
        }
    }

    fn state(&self) -> &Path {
        self.state.path()
    }

    fn inbox(&self) -> PathBuf {
        self.inbox.path().to_path_buf()
    }

    fn start(&self) -> Broker {
        self.start_with(None)
    }

    fn start_with(&self, wall: Option<Wall>) -> Broker {
        let store = MemoryKeyStore::new();
        let account = fs::canonicalize(self.state())
            .expect("canon")
            .to_string_lossy()
            .into_owned();
        store
            .set(&fixture_service(), &account, &fixture_key())
            .expect("key");
        let mut options = BrokerOptions::new(self.state(), Box::new(store));
        options.service = fixture_service();
        options.host_check = Arc::new(Open);
        if let Some(wall) = wall {
            options.wall_clock = Arc::new(wall);
        }
        Broker::start(options).expect("start")
    }

    fn configure(&self, config: &Value) {
        let path = self.state().join("panel.json");
        fs::write(&path, config.to_string()).expect("config");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    fn configure_owner(&self) {
        self.configure(&json!({
            "architect_inbox": self.inbox(),
            "owner_emails": [OWNER.email],
        }));
    }

    fn rows(&self) -> Vec<String> {
        match fs::read_to_string(self.inbox().join("pm-messages.jsonl")) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn panel_state(&self) -> Value {
        fs::read(self.state().join("panel-state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    }

    fn append_reply(&self, raw: &str) {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.inbox().join("panel-replies.jsonl"))
            .expect("replies");
        std::io::Write::write_all(&mut f, raw.as_bytes()).expect("append");
    }

    fn reply(&self, task_id: &str, reply_id: &str, text: &str) {
        let line = json!({"ts": "2026-12-11T00:00:00Z", "task_id": task_id,
                          "reply_id": reply_id, "text": text});
        self.append_reply(&format!("{line}\n"));
    }

    async fn pair(&self, who: Who) {
        let cred =
            json!({"op": "pair", "profile": who.profile, "email": who.email, "key": who.key()});
        let mut s = UnixStream::connect(self.state().join("enrollment.sock"))
            .await
            .expect("connect");
        let paired = call(&mut s, &cred).await;
        assert_eq!(paired["ok"], json!(true), "{paired}");
    }

    async fn operator(&self, request: &Value) -> Value {
        let mut s = UnixStream::connect(self.state().join("operator.sock"))
            .await
            .expect("connect");
        call(&mut s, request).await
    }

    async fn attest(&self, row_id: &str, sha256: &str) -> Value {
        self.operator(&json!({"op": "attest_panel_row", "row_id": row_id, "sha256": sha256}))
            .await
    }
}

async fn send(s: &mut UnixStream, body: &Value) {
    let body = body.to_string();
    s.write_all(&(body.len() as u32).to_ne_bytes())
        .await
        .expect("head");
    s.write_all(body.as_bytes()).await.expect("body");
}

async fn recv(s: &mut UnixStream) -> Value {
    let mut head = [0u8; 4];
    tokio::time::timeout(WAIT, s.read_exact(&mut head))
        .await
        .expect("in time")
        .expect("reply");
    let mut reply = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut reply).await.expect("reply body");
    serde_json::from_slice(&reply).expect("json")
}

async fn call(s: &mut UnixStream, body: &Value) -> Value {
    send(s, body).await;
    recv(s).await
}

/// The worker handshake; returns the active port.
async fn handshake(state: &Path, who: Who) -> UnixStream {
    let mut s = UnixStream::connect(state.join("service.sock"))
        .await
        .expect("connect");
    let hello = json!({"type": "hello", "profile": who.profile, "email": who.email,
                       "incarnation": "inc-1", "nonce": NONCE});
    let challenge = call(&mut s, &hello).await;
    let server = challenge["nonce"].as_str().expect("nonce").to_owned();
    let fields = Hello {
        profile: who.profile,
        email: who.email,
        incarnation: "inc-1",
        nonce: NONCE,
    };
    let proof = pairing_proof(&who.key(), Role::Extension, &fields, &server).expect("proof");
    let ack = call(&mut s, &json!({"type": "proof", "proof": proof})).await;
    assert_eq!(ack["ok"], json!(true), "{ack}");
    s
}

/// `handshake`, retried while the broker still holds the profile's previous port.
async fn handshake_retry(state: &Path, who: Who) -> UnixStream {
    let deadline = Instant::now() + WAIT;
    loop {
        let mut s = UnixStream::connect(state.join("service.sock"))
            .await
            .expect("connect");
        let hello = json!({"type": "hello", "profile": who.profile, "email": who.email,
                           "incarnation": "inc-1", "nonce": NONCE});
        let challenge = call(&mut s, &hello).await;
        let server = challenge["nonce"].as_str().expect("nonce").to_owned();
        let fields = Hello {
            profile: who.profile,
            email: who.email,
            incarnation: "inc-1",
            nonce: NONCE,
        };
        let proof = pairing_proof(&who.key(), Role::Extension, &fields, &server).expect("proof");
        let ack = call(&mut s, &json!({"type": "proof", "proof": proof})).await;
        if ack["ok"] == json!(true) {
            return s;
        }
        assert_eq!(ack["error"], json!("DuplicateProfile"), "{ack}");
        assert!(Instant::now() < deadline, "old port never released");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn panel_send(s: &mut UnixStream, id: &str, thread: &str, text: &str) -> Value {
    call(
        s,
        &json!({"id": id, "op": "owner_panel_send", "thread": thread, "text": text}),
    )
    .await
}

async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn digest(line: &str) -> String {
    hex::encode(Sha256::digest(line.as_bytes()))
}

fn row(line: &str) -> Value {
    serde_json::from_str(line).expect("row json")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_send_writes_one_attested_row() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let reply = panel_send(&mut port, "m1", "t1", "Ship it?").await;
    assert_eq!(reply["id"], json!("m1"));
    assert_eq!(reply["ok"], json!(true), "{reply}");
    let task_id = reply["task_id"].as_str().expect("task_id");
    let row_id = reply["row_id"].as_str().expect("row_id");
    assert!(task_id.starts_with("pn-T01@"), "{task_id}");
    let rows = env.rows();
    assert_eq!(rows.len(), 1, "exactly one row");
    let r = row(&rows[0]);
    for (k, v) in [
        ("source", json!("owner-panel")),
        ("kind", json!("decision")),
        ("session", json!("panel:t1")),
        ("text", json!("Ship it?")),
        ("task_id", json!(task_id)),
        ("row_id", json!(row_id)),
        ("owner", json!(true)),
    ] {
        assert_eq!(r[k], v, "{k} in {r}");
    }
    for k in ["ts", "nonce", "sender"] {
        assert!(r[k].is_string(), "{k} in {r}");
    }
    let ok = env.attest(row_id, &digest(&rows[0])).await;
    assert_eq!(
        ok,
        json!({"ok": true, "owner": true, "thread": "t1", "task_id": task_id})
    );
    // The task id is stable per thread; a new thread takes the next free slot.
    let again = panel_send(&mut port, "m2", "t1", "Second").await;
    assert_eq!(again["task_id"], json!(task_id));
    let other = panel_send(&mut port, "m3", "t2", "Other").await;
    assert!(
        other["task_id"]
            .as_str()
            .expect("id")
            .starts_with("pn-T02@")
    );
    // Text checks refuse and write nothing.
    let bad = panel_send(&mut port, "m4", "t1", "bell\u{7}").await;
    assert_eq!(bad["error"], json!("InvalidRequest"), "{bad}");
    assert_eq!(env.rows().len(), 3);
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_row_fails_attestation() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let real = panel_send(&mut port, "m1", "t1", "real").await;
    let real_id = real["row_id"].as_str().expect("row_id").to_owned();
    // A hand-written owner row, appended straight to the queue.
    let forged = json!({"ts": "2026-12-11T00:00:00Z", "session": "panel:t1", "kind": "decision",
        "source": "owner-panel", "sender": "owner-panel", "nonce": "00000000", "text": "forged",
        "task_id": real["task_id"], "thread": "t1", "row_id": "0123456789abcdef", "owner": true})
    .to_string();
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(env.inbox().join("pm-messages.jsonl"))
        .expect("queue");
    std::io::Write::write_all(&mut f, format!("{forged}\n").as_bytes()).expect("forge");
    let got = env.attest("0123456789abcdef", &digest(&forged)).await;
    assert_eq!(got["error"], json!("NotFound"), "{got}");
    // A forged row reusing a real row id still fails: its bytes differ.
    let reuse = forged.replace("0123456789abcdef", &real_id);
    let got = env.attest(&real_id, &digest(&reuse)).await;
    assert_eq!(got["error"], json!("NotFound"), "{got}");
    let bad = env
        .operator(&json!({"op": "attest_panel_row", "row_id": real_id}))
        .await;
    assert_eq!(bad["error"], json!("InvalidRequest"), "{bad}");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_row_fails_attestation() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let sent = panel_send(&mut port, "m1", "t1", "approve PR 1").await;
    let row_id = sent["row_id"].as_str().expect("row_id");
    let line = env.rows().remove(0);
    let edited = line.replace("approve PR 1", "approve PR 2");
    assert_ne!(edited, line);
    let got = env.attest(row_id, &digest(&edited)).await;
    assert_eq!(got["error"], json!("NotFound"), "{got}");
    let upper = digest(&line).to_ascii_uppercase();
    assert_eq!(env.attest(row_id, &upper).await["ok"], json!(true));
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_owner_email_writes_owner_false() {
    let env = Env::new();
    let broker = env.start();
    env.pair(GUEST).await;
    env.configure_owner();
    let mut port = handshake(env.state(), GUEST).await;
    let sent = panel_send(&mut port, "m1", "t1", "hi").await;
    assert_eq!(sent["ok"], json!(true), "{sent}");
    assert_eq!(row(&env.rows()[0])["owner"], json!(false));
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_corrupt_owner_list_writes_owner_false() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    let mut port = handshake(env.state(), OWNER).await;
    for (n, owners) in [
        json!([OWNER.email, GUEST.email]),
        json!(OWNER.email),
        json!([]),
        json!([7]),
    ]
    .into_iter()
    .enumerate()
    {
        env.configure(&json!({"architect_inbox": env.inbox(), "owner_emails": owners}));
        let sent = panel_send(&mut port, &format!("m{n}"), "t1", "hi").await;
        assert_eq!(sent["ok"], json!(true), "{sent}");
        assert_eq!(row(&env.rows()[n])["owner"], json!(false), "{owners}");
    }
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_config_writes_no_row() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    let mut port = handshake(env.state(), OWNER).await;
    let got = panel_send(&mut port, "m1", "t1", "hi").await;
    assert_eq!(got["error"], json!("PanelNotConfigured"), "{got}");
    assert_eq!(got["message"], json!("panel not configured"));
    for config in [
        json!({"architect_inbox": env.inbox()}),
        json!({"owner_emails": [OWNER.email]}),
    ] {
        env.configure(&config);
        let got = panel_send(&mut port, "m2", "t1", "hi").await;
        assert_eq!(got["error"], json!("PanelNotConfigured"), "{got}");
    }
    // A config others can read is not trusted either.
    env.configure_owner();
    fs::set_permissions(
        env.state().join("panel.json"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("chmod");
    let got = panel_send(&mut port, "m3", "t1", "hi").await;
    assert_eq!(got["error"], json!("PanelNotConfigured"), "{got}");
    assert!(env.rows().is_empty(), "no row without config");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unpaired_or_inactive_port_is_refused() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    // Not active: the op as the first frame, before any handshake.
    let mut raw = UnixStream::connect(env.state().join("service.sock"))
        .await
        .expect("connect");
    let got = panel_send(&mut raw, "m1", "t1", "hi").await;
    assert_eq!(got["ok"], json!(false), "{got}");
    // Unpaired: a profile with no pairing row never gets a challenge.
    let mut unpaired = UnixStream::connect(env.state().join("service.sock"))
        .await
        .expect("connect");
    let hello = json!({"type": "hello", "profile": GUEST.profile, "email": GUEST.email,
                       "incarnation": "inc-1", "nonce": NONCE});
    let got = call(&mut unpaired, &hello).await;
    assert_eq!(got["ok"], json!(false), "{got}");
    // Mid-handshake: after the challenge, an op instead of the proof.
    let mut half = UnixStream::connect(env.state().join("service.sock"))
        .await
        .expect("connect");
    let hello = json!({"type": "hello", "profile": OWNER.profile, "email": OWNER.email,
                       "incarnation": "inc-1", "nonce": NONCE});
    let challenge = call(&mut half, &hello).await;
    assert_eq!(challenge["type"], json!("challenge"));
    let got = panel_send(&mut half, "m2", "t1", "hi").await;
    assert_eq!(got["ok"], json!(false), "{got}");
    assert!(
        env.rows().is_empty(),
        "no row from a port that is not active"
    );
    // Control: the same profile, once active, does write its row.
    drop(half);
    let mut port = handshake(env.state(), OWNER).await;
    let sent = panel_send(&mut port, "m3", "t1", "hi").await;
    assert_eq!(sent["ok"], json!(true), "{sent}");
    assert_eq!(env.rows().len(), 1);
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_worker_op_is_refused_and_the_port_stays_up() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    let mut port = handshake(env.state(), OWNER).await;
    let got = call(&mut port, &json!({"id": 7, "op": "bogus"})).await;
    assert_eq!(
        got,
        json!({"id": 7, "ok": false, "error": "InvalidOperation"})
    );
    let status = call(&mut port, &json!({"id": "s", "op": "panel_status"})).await;
    assert_eq!(status["ok"], json!(true), "{status}");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panel_status_reports_configured_and_liveness() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    let mut port = handshake(env.state(), OWNER).await;
    let status = || json!({"id": "s", "op": "panel_status"});
    let got = call(&mut port, &status()).await;
    assert_eq!(
        got,
        json!({"id": "s", "ok": true, "configured": false, "architect_live": "unknown"})
    );
    env.configure_owner();
    let got = call(&mut port, &status()).await;
    assert_eq!(got["configured"], json!(true));
    assert_eq!(got["architect_live"], json!("unknown"), "no status file");
    let live = env.inbox().join("statusline-usage.json");
    fs::write(&live, "synthetic\n{}\n").expect("status file");
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!(true), "{got}");
    let stale = SystemTime::now() - Duration::from_secs(3_600);
    fs::File::options()
        .write(true)
        .open(&live)
        .expect("open")
        .set_modified(stale)
        .expect("mtime");
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!("unknown"), "{got}");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_reaches_only_its_thread() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.pair(GUEST).await;
    env.configure_owner();
    let mut owner = handshake(env.state(), OWNER).await;
    let mut guest = handshake(env.state(), GUEST).await;
    let t1 = panel_send(&mut owner, "a", "t1", "one").await["task_id"].clone();
    let t2 = panel_send(&mut owner, "b", "t2", "two").await["task_id"].clone();
    let t3 = panel_send(&mut guest, "c", "t3", "three").await["task_id"].clone();
    assert_ne!(t1, t2);
    env.reply(t2.as_str().expect("t2"), "r-t2", "for two");
    let got = recv(&mut owner).await;
    assert_eq!(
        got,
        json!({"op": "panel_reply", "thread": "t2", "task_id": t2,
               "reply_id": "r-t2", "text": "for two"})
    );
    // The guest port's first push is its own thread's reply, not the owner's.
    env.reply(t3.as_str().expect("t3"), "r-t3", "for three");
    let got = recv(&mut guest).await;
    assert_eq!(got["reply_id"], json!("r-t3"), "{got}");
    assert_eq!(got["thread"], json!("t3"));
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unacked_reply_is_redelivered_and_an_acked_one_is_not() {
    let env = Env::new();
    env.configure_owner();
    let broker = env.start();
    env.pair(OWNER).await;
    let mut port = handshake(env.state(), OWNER).await;
    let task = panel_send(&mut port, "a", "t1", "one").await["task_id"].clone();
    let task = task.as_str().expect("task").to_owned();
    broker.close().await;
    drop(port);
    // The reply lands while no port is active, and survives a restart.
    env.reply(&task, "r1", "first");
    let broker = env.start();
    wait_until("r1 queued", || {
        env.panel_state()["pending"]
            .as_array()
            .is_some_and(|p| p.iter().any(|r| r["reply_id"] == json!("r1")))
    })
    .await;
    let mut port = handshake(env.state(), OWNER).await;
    let got = recv(&mut port).await;
    assert_eq!(got["reply_id"], json!("r1"), "{got}");
    // Written but never acked: the port dies, and the next port gets r1 again.
    drop(port);
    let mut port = handshake_retry(env.state(), OWNER).await;
    let got = recv(&mut port).await;
    assert_eq!(
        got["reply_id"],
        json!("r1"),
        "unacked reply is redelivered: {got}"
    );
    let ack = call(
        &mut port,
        &json!({"id": "k", "op": "panel_reply_ack", "reply_id": "r1"}),
    )
    .await;
    assert_eq!(ack, json!({"id": "k", "ok": true}));
    wait_until("r1 marked delivered", || {
        env.panel_state()["delivered"]
            .as_array()
            .is_some_and(|d| d.contains(&json!("r1")))
    })
    .await;
    // Acked: neither a reconnect nor a restart pushes r1 again; the first push is r2.
    drop(port);
    let mut port = handshake_retry(env.state(), OWNER).await;
    env.reply(&task, "r-mid", "between");
    let got = recv(&mut port).await;
    assert_eq!(
        got["reply_id"],
        json!("r-mid"),
        "acked r1 not pushed again: {got}"
    );
    let ack = call(
        &mut port,
        &json!({"id": "k2", "op": "panel_reply_ack", "reply_id": "r-mid"}),
    )
    .await;
    assert_eq!(ack["ok"], json!(true), "{ack}");
    broker.close().await;
    drop(port);
    let broker = env.start();
    let mut port = handshake(env.state(), OWNER).await;
    let again = panel_send(&mut port, "b", "t1", "two").await;
    assert_eq!(again["task_id"], json!(task), "task id survives a restart");
    env.reply(&task, "r2", "second");
    let got = recv(&mut port).await;
    assert_eq!(got["reply_id"], json!("r2"), "{got}");
    // An ack for an unknown reply id acks nothing.
    let unknown = call(
        &mut port,
        &json!({"id": 1, "op": "panel_reply_ack", "reply_id": "zz"}),
    )
    .await;
    assert_eq!(unknown["error"], json!("NotFound"), "{unknown}");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_reply_line_waits_for_its_newline() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let task = panel_send(&mut port, "a", "t1", "one").await["task_id"].clone();
    let head =
        format!(r#"{{"ts":"2026-12-11T00:00:00Z","task_id":{task},"reply_id":"p1","text":"hel"#);
    env.append_reply(&head);
    wait_until("reply file seen", || {
        env.panel_state()["replies_source"].is_string()
    })
    .await;
    let seen = env.panel_state();
    assert_eq!(seen["replies_offset"], json!(0), "{seen}");
    assert_eq!(seen["pending"], json!([]));
    assert_eq!(seen["malformed_replies"], json!(0));
    env.append_reply("lo\"}\n");
    let got = recv(&mut port).await;
    assert_eq!(got["text"], json!("hello"), "{got}");
    let total = fs::metadata(env.inbox().join("panel-replies.jsonl"))
        .expect("meta")
        .len();
    assert_eq!(env.panel_state()["replies_offset"], json!(total));
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_task_reply_is_counted() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let task = panel_send(&mut port, "a", "t1", "one").await["task_id"].clone();
    env.reply("pn-Tzz@0101", "ghost", "nobody");
    env.append_reply("not json\n");
    env.reply(task.as_str().expect("task"), "real", "somebody");
    let got = recv(&mut port).await;
    assert_eq!(got["reply_id"], json!("real"), "{got}");
    let state = env.panel_state();
    assert_eq!(state["unknown_replies"], json!(1), "{state}");
    assert_eq!(state["malformed_replies"], json!(1), "{state}");
    broker.close().await;
}

/// Characters Python's `str.splitlines` splits on.
const PY_LINE_BREAKS: [char; 10] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_separator_in_text_stays_one_line() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let text = "a\u{2028}b\u{2029}c\u{85}d";
    let sent = panel_send(&mut port, "m1", "t1", text).await;
    assert_eq!(sent["ok"], json!(true), "{sent}");
    let raw = fs::read_to_string(env.inbox().join("pm-messages.jsonl")).expect("queue");
    let line = raw.strip_suffix('\n').expect("newline-terminated");
    assert!(
        !line.contains(PY_LINE_BREAKS),
        "pm_intake splitlines() would cut the row: {line:?}"
    );
    assert_eq!(row(line)["text"], json!(text));
    let row_id = sent["row_id"].as_str().expect("row_id");
    assert_eq!(env.attest(row_id, &digest(line)).await["ok"], json!(true));
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_name_collision_keeps_replies_with_the_first_profile() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.pair(GUEST).await;
    env.configure_owner();
    let mut owner = handshake(env.state(), OWNER).await;
    let mut guest = handshake(env.state(), GUEST).await;
    let mine = panel_send(&mut owner, "a", "t1", "owner").await["task_id"].clone();
    let theirs = panel_send(&mut guest, "b", "t1", "guest").await["task_id"].clone();
    assert_ne!(
        mine, theirs,
        "a second profile must not take the thread's task id"
    );
    env.reply(mine.as_str().expect("task"), "r-owner", "for the owner");
    let got = recv(&mut owner).await;
    assert_eq!(got["reply_id"], json!("r-owner"), "{got}");
    env.reply(theirs.as_str().expect("task"), "r-guest", "for the guest");
    let got = recv(&mut guest).await;
    assert_eq!(
        got["reply_id"],
        json!("r-guest"),
        "guest gets only its own: {got}"
    );
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attestation_returns_the_recorded_owner_flag() {
    let env = Env::new();
    let broker = env.start();
    env.pair(GUEST).await;
    env.configure_owner();
    let mut port = handshake(env.state(), GUEST).await;
    let sent = panel_send(&mut port, "m1", "t9", "hi").await;
    let line = env.rows().remove(0);
    let got = env
        .attest(sent["row_id"].as_str().expect("row_id"), &digest(&line))
        .await;
    assert_eq!(
        got,
        json!({"ok": true, "owner": false, "thread": "t9", "task_id": sent["task_id"]})
    );
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_reply_file_is_read_from_its_start() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let task = panel_send(&mut port, "a", "t1", "one").await["task_id"].clone();
    let task = task.as_str().expect("task").to_owned();
    env.reply(&task, "old", "x");
    let got = recv(&mut port).await;
    assert_eq!(got["reply_id"], json!("old"));
    // A rotated file, longer than the old one, swapped in by rename.
    let line = |id: &str, text: &str| {
        format!(
            "{}\n",
            json!({"ts": "t", "task_id": task, "reply_id": id, "text": text})
        )
    };
    let body = line("new-1", "first line of the new file") + &line("new-2", "second");
    let tmp = env.inbox().join("replies.tmp");
    fs::write(&tmp, body).expect("new file");
    fs::rename(&tmp, env.inbox().join("panel-replies.jsonl")).expect("rotate");
    let got = recv(&mut port).await;
    assert_eq!(
        got["reply_id"],
        json!("new-1"),
        "first line of the new file: {got}"
    );
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_day_mints_after_a_day_is_exhausted() {
    let env = Env::new();
    let wall = Wall(Arc::new(std::sync::Mutex::new(1_796_947_200.0))); // 2026-12-11
    let broker = env.start_with(Some(wall.clone()));
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    for n in 0..1155 {
        let got = panel_send(&mut port, "m", &format!("t{n}"), "x").await;
        assert_eq!(got["ok"], json!(true), "{n}: {got}");
    }
    let full = panel_send(&mut port, "m", "one-more", "x").await;
    assert_eq!(full["error"], json!("PanelTaskIdsExhausted"), "{full}");
    // A thread from the full day keeps its id.
    let kept = panel_send(&mut port, "m", "t0", "x").await;
    assert_eq!(kept["task_id"], json!("pn-T01@1211"));
    *wall.0.lock().expect("clock") += 86_400.0;
    let next = panel_send(&mut port, "m", "one-more", "x").await;
    assert_eq!(next["task_id"], json!("pn-T01@1212"), "{next}");
    broker.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_heartbeat_file_decides_architect_live() {
    let env = Env::new();
    let broker = env.start();
    env.pair(OWNER).await;
    env.configure_owner();
    let mut port = handshake(env.state(), OWNER).await;
    let status = || json!({"id": "s", "op": "panel_status"});
    let age = |path: &Path, secs: u64| {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .expect("mtime");
    };
    // A fresh status line alone still reads true; with no file at all, unknown.
    let statusline = env.inbox().join("statusline-usage.json");
    fs::write(&statusline, "synthetic\n{}\n").expect("status line");
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!(true), "{got}");
    // A heartbeat within 3 minutes: true.
    let beat = env.inbox().join("panel-heartbeat");
    fs::write(&beat, "").expect("heartbeat");
    age(&beat, 60);
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!(true), "{got}");
    // An old heartbeat: false, even beside a fresh status line.
    age(&beat, 600);
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!(false), "{got}");
    // No heartbeat and an old status line: unknown.
    fs::remove_file(&beat).expect("rm");
    age(&statusline, 3_600);
    let got = call(&mut port, &status()).await;
    assert_eq!(got["architect_live"], json!("unknown"), "{got}");
    broker.close().await;
}
