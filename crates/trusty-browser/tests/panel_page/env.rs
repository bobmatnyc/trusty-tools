//! #14813: a broker with a paired panel, a granted profile and an agent, all synthetic.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use trusty_browser::audit::Clock;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

use crate::common::{fixture_key, fixture_service, state_dir};

const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WAIT: Duration = Duration::from_secs(10);
/// The configured session name.
pub const LEAD: &str = "synthetic-lead";
pub const TAB: i64 = 7;
pub const DOCUMENT: &str = "DOCMARKER0001";
pub const ORIGIN: &str = "https://a.example.test";
pub const URL: &str = "https://a.example.test/zz-secret/path?token=zz-secret#/route/zz-secret";
pub const TITLE: &str = "Synthetic title zz-secret";

pub const OWNER: Who = Who {
    profile: "0dcdaf05-6de3-4872-9ad0-186105244c23",
    email: "owner@example.com",
    key_byte: 0x11,
};
pub const GUEST: Who = Who {
    profile: "5a0e7f63-2c1b-4f0e-9d3a-6b1f0c2d9e81",
    email: "guest@example.com",
    key_byte: 0x22,
};

#[derive(Clone, Copy)]
pub struct Who {
    pub profile: &'static str,
    pub email: &'static str,
    /// The synthetic pairing key is this byte, 32 times.
    key_byte: u8,
}

impl Who {
    fn key(&self) -> String {
        hex::encode([self.key_byte; 32])
    }

    fn credential(&self, op: &str) -> Value {
        json!({"op": op, "profile": self.profile, "email": self.email, "key": self.key()})
    }
}

struct Open;

impl HostCheck for Open {
    fn verify(&self, _: &std::os::unix::net::UnixStream, _: &Path) -> Result<(), HostRefused> {
        Ok(())
    }
}

/// A wall clock the test moves.
#[derive(Clone)]
struct Wall(Arc<Mutex<f64>>);

impl Clock for Wall {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Rig {
    pub state: tempfile::TempDir,
    pub inbox: tempfile::TempDir,
    pub broker: Broker,
    /// The extension worker's port of [`OWNER`].
    pub port: UnixStream,
    wall: Wall,
    /// The session name of whatever calls, as the injected process table tells it.
    session: Arc<Mutex<String>>,
}

/// `live`: the real process table.
fn start(state: &Path, wall: &Wall, session: &Arc<Mutex<String>>, live: bool) -> Broker {
    let store = MemoryKeyStore::new();
    let account = fs::canonicalize(state).expect("canon");
    let account = account.to_string_lossy().into_owned();
    store
        .set(&fixture_service(), &account, &fixture_key())
        .expect("key");
    let mut options = BrokerOptions::new(state, Box::new(store));
    options.service = fixture_service();
    options.host_check = Arc::new(Open);
    options.wall_clock = Arc::new(wall.clone());
    if live {
        return Broker::start(options).expect("start");
    }
    let session = Arc::clone(session);
    let table = move |_: i32| -> io::Result<(i32, Vec<String>)> {
        let name = session.lock().unwrap_or_else(PoisonError::into_inner);
        let argv = ["claude", "--name", name.as_str()].map(str::to_owned);
        Ok((4242, argv.to_vec()))
    };
    Broker::start_with_processes(options, table).expect("start")
}

impl Rig {
    pub async fn new() -> Rig {
        Rig::made(false).await
    }

    /// With the real process table.
    #[cfg(target_os = "macos")]
    pub async fn live() -> Rig {
        Rig::made(true).await
    }

    async fn made(live: bool) -> Rig {
        let state = state_dir();
        let inbox = tempfile::tempdir().expect("inbox");
        let wall = Wall(Arc::new(Mutex::new(1_790_000_000.0)));
        let session = Arc::new(Mutex::new(LEAD.to_owned()));
        let broker = start(state.path(), &wall, &session, live);
        pair(state.path(), OWNER).await;
        let port = handshake(state.path(), OWNER, "inc-1").await;
        let rig = Rig {
            state,
            inbox,
            broker,
            port,
            wall,
            session,
        };
        rig.configure(Some(LEAD), &[OWNER.email]);
        rig.grant().await;
        rig
    }

    /// The same state directory under a broker started anew.
    pub async fn restart_broker(self) -> Rig {
        self.broker.close().await;
        let broker = start(self.state.path(), &self.wall, &self.session, false);
        let port = handshake(self.state.path(), OWNER, "inc-1").await;
        let rig = Rig {
            broker,
            port,
            ..self
        };
        rig.grant().await;
        rig
    }

    /// The extension worker's port anew, as after a worker (`inc-1`) or a browser restart.
    pub async fn reconnect(&mut self, incarnation: &str) {
        self.port.shutdown().await.expect("shutdown");
        self.port = handshake(self.state.path(), OWNER, incarnation).await;
    }

    pub fn configure(&self, session: Option<&str>, owners: &[&str]) {
        let mut config = json!({"architect_inbox": self.inbox.path(), "owner_emails": owners});
        if let Some(name) = session {
            config["architect_session"] = json!(name);
        }
        let path = self.state.path().join("panel.json");
        fs::write(&path, config.to_string()).expect("config");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    /// The popup's Connect for [`OWNER`].
    pub async fn grant(&self) {
        connect(self.state.path(), OWNER).await;
    }

    /// A second paired, connected and granted profile; returns its port.
    pub async fn second_profile(&self) -> UnixStream {
        pair(self.state.path(), GUEST).await;
        let port = handshake(self.state.path(), GUEST, "inc-9").await;
        connect(self.state.path(), GUEST).await;
        port
    }

    /// The caller is a child of the session `name` from now on.
    pub fn caller(&self, name: &str) {
        name.clone_into(&mut self.session.lock().unwrap_or_else(PoisonError::into_inner));
    }

    pub fn pass(&self, secs: f64) {
        *self.wall.0.lock().unwrap_or_else(PoisonError::into_inner) += secs;
    }

    pub async fn agent(&self) -> UnixStream {
        self.agent_on(OWNER).await
    }

    pub async fn agent_on(&self, who: Who) -> UnixStream {
        let mut agent = UnixStream::connect(self.state.path().join("agent.sock"))
            .await
            .expect("agent");
        let ack = call(&mut agent, &json!({"op": "attach", "profile": who.profile})).await;
        assert_eq!(ack["ok"], json!(true), "{ack}");
        agent
    }

    async fn sent(&mut self, frame: Value) -> String {
        let got = call(&mut self.port, &frame).await;
        assert_eq!(got["ok"], json!(true), "{got}");
        got["row_id"].as_str().expect("row_id").to_owned()
    }

    /// The owner sends `text` with the synthetic page; returns the row id.
    pub async fn attach_page(&mut self, text: &str) -> String {
        self.sent(json!({"id": "s1", "op": "owner_panel_send", "thread": "t1",
                         "text": text, "page": page_frame()}))
            .await
    }

    pub async fn send_plain(&mut self, text: &str) -> String {
        self.sent(json!({"id": "s2", "op": "owner_panel_send", "thread": "t1", "text": text}))
            .await
    }

    /// `panel_page` answered without asking the worker.
    pub async fn ask(&self, agent: &mut UnixStream, row: &str) -> Value {
        call(agent, &json!({"op": "panel_page", "row_id": row})).await
    }

    /// `panel_page` whose probe the worker answers; returns the reply and the probe.
    pub async fn open(&mut self, agent: &mut UnixStream, row: &str) -> (Value, Value) {
        send(agent, &json!({"op": "panel_page", "row_id": row})).await;
        let probe = self.answer(&probed()).await;
        (recv(agent).await, probe)
    }

    /// An ordinary `select` of [`TAB`].
    pub async fn select(&mut self, agent: &mut UnixStream) -> Value {
        send(agent, &json!({"op": "select", "tab": TAB})).await;
        self.answer(&probed()).await;
        let got = recv(agent).await;
        assert_eq!(got["ok"], json!(true), "{got}");
        got
    }

    /// The next worker command, answered with `result`.
    pub async fn answer(&mut self, result: &Value) -> Value {
        let cmd = recv(&mut self.port).await;
        let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                           "result": result, "tab": cmd["tab"]});
        send(&mut self.port, &reply).await;
        cmd
    }

    /// The next worker command, refused as `error`.
    pub async fn refuse(&mut self, error: &str) -> Value {
        self.refuse_with(error, json!({})).await
    }

    pub async fn refuse_with(&mut self, error: &str, fields: Value) -> Value {
        let cmd = recv(&mut self.port).await;
        let mut reply = json!({"id": cmd["id"], "ok": false, "error": error});
        for (key, value) in fields.as_object().expect("fields") {
            reply[key] = value.clone();
        }
        send(&mut self.port, &reply).await;
        cmd
    }

    /// The panel's own view of its attached pages.
    pub async fn pages(&mut self) -> Value {
        let got = call(&mut self.port, &json!({"id": "q", "op": "panel_pages"})).await;
        assert_eq!(got["ok"], json!(true), "{got}");
        got["pages"].clone()
    }

    pub async fn state_of(&mut self, row: &str) -> Value {
        let pages = self.pages().await;
        let found = pages.as_array().expect("pages").iter();
        let found = found.clone().find(|p| p["row_id"] == json!(row));
        let found = found.expect("the row's page");
        json!([found["state"], found["error"]])
    }

    pub fn rows(&self) -> String {
        fs::read_to_string(self.inbox.path().join("pm-messages.jsonl")).expect("inbox")
    }

    pub fn last_row(&self) -> Value {
        serde_json::from_str(self.rows().lines().last().expect("a row")).expect("json")
    }

    pub fn audit(&self) -> String {
        fs::read_to_string(self.state.path().join("audit.jsonl")).expect("audit")
    }
}

/// The `page` the extension sends.
pub fn page_frame() -> Value {
    json!({"tab": TAB, "document": DOCUMENT, "url": URL, "origin": ORIGIN, "title": TITLE})
}

/// The worker's answer to `page_tab` on the synthetic page.
pub fn probed() -> Value {
    json!({"access": true, "document": DOCUMENT, "origin": ORIGIN, "title": TITLE})
}

async fn enroll(state: &Path, frame: &Value) {
    let mut s = UnixStream::connect(state.join("enrollment.sock"))
        .await
        .expect("enrollment");
    let got = call(&mut s, frame).await;
    assert_eq!(got["ok"], json!(true), "{got}");
}

async fn pair(state: &Path, who: Who) {
    enroll(state, &who.credential("pair")).await;
}

async fn connect(state: &Path, who: Who) {
    enroll(state, &who.credential("connect")).await;
}

/// The worker handshake, retried while the broker still holds the profile's previous port.
async fn handshake(state: &Path, who: Who, incarnation: &str) -> UnixStream {
    let deadline = Instant::now() + WAIT;
    loop {
        let mut s = UnixStream::connect(state.join("service.sock"))
            .await
            .expect("connect");
        let hello = json!({"type": "hello", "profile": who.profile, "email": who.email,
                           "incarnation": incarnation, "nonce": NONCE});
        let challenge = call(&mut s, &hello).await;
        let server = challenge["nonce"].as_str().expect("nonce").to_owned();
        let fields = Hello {
            profile: who.profile,
            email: who.email,
            incarnation,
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

pub async fn send(s: &mut UnixStream, body: &Value) {
    let body = body.to_string();
    let head = u32::try_from(body.len()).expect("size").to_ne_bytes();
    s.write_all(&head).await.expect("head");
    s.write_all(body.as_bytes()).await.expect("body");
}

pub async fn recv(s: &mut UnixStream) -> Value {
    let mut head = [0u8; 4];
    tokio::time::timeout(WAIT, s.read_exact(&mut head))
        .await
        .expect("in time")
        .expect("reply");
    let mut reply = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut reply).await.expect("reply body");
    serde_json::from_slice(&reply).expect("json")
}

pub async fn call(s: &mut UnixStream, body: &Value) -> Value {
    send(s, body).await;
    recv(s).await
}

/// `browser_panel_page` through the real MCP server, started by a process whose
/// arguments read `claude ... --name <session>`; the text of the tool's result.
/// `probe`: the worker is asked for the page, and answers.
#[cfg(target_os = "macos")]
pub async fn mcp_opens(rig: &mut Rig, session: &str, row: &str, probe: bool) -> String {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let script = r#""$SERVER" --state "$STATE"; exit $?"#;
    let mut command = std::process::Command::new("/bin/bash");
    std::os::unix::process::CommandExt::arg0(&mut command, "claude");
    command
        .args(["-c", script, "--name", session])
        .env("SERVER", env!("CARGO_BIN_EXE_trusty-browser-mcp"))
        .env("STATE", rig.state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn");
    let mut input = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let tool = |id: i64, name: &str, args: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
               "params": {"name": name, "arguments": args}})
    };
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "synthetic", "version": "1"}}});
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let connect = tool(2, "browser_connect", json!({}));
    let open = tool(3, "browser_panel_page", json!({"row_id": row}));
    let mut last = String::new();
    for (frame, answered) in [(hello, true), (ready, false), (connect, true), (open, true)] {
        let line = format!("{frame}\n");
        input.write_all(line.as_bytes()).await.expect("write");
        if frame["id"] == json!(3) && probe {
            loop {
                let cmd = rig.answer(&probed()).await;
                if cmd["op"] == json!("page_tab") {
                    break;
                }
            }
        }
        if answered {
            let read = tokio::time::timeout(WAIT, lines.next_line()).await;
            last = read.expect("in time").expect("read").expect("a line");
        }
    }
    drop(input);
    let _ = tokio::time::timeout(WAIT, child.wait()).await;
    last
}
