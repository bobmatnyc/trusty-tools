//! A live in-process broker with paired, connected fake workers (#11207).
//!
//! Blocking std sockets drive `agent.sock`, `enrollment.sock` and the
//! workers' `service.sock`; the broker runs on its own tokio runtime, so a
//! synchronous test (one that also runs a child process) can use it.
//! Include with `#[path = "common/live.rs"] mod live;` next to `mod common;`.
#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

use crate::common::{fixture_key, fixture_service};

/// The first profile's credential.
pub const PROFILE: &str = "0dcdaf05-6de3-4872-9ad0-186105244c23";
pub const EMAIL: &str = "alpha@example.test";
pub const KEY: &str = "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418";
/// A second profile, for `ProfileChoiceRequired`.
pub const PROFILE_B: &str = "1f2e3d4c-5b6a-4978-8a1b-2c3d4e5f6a7b";
pub const EMAIL_B: &str = "beta@example.test";
pub const KEY_B: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WAIT: Duration = Duration::from_secs(10);
/// The worker's `page_tab` probe and `page_read` results.
const PROBE: &str =
    r#"{"access":true,"document":"doc-1","origin":"https://example.test","title":"Example"}"#;
const READ: &str = r#"{"document":"doc-1","origin":"https://example.test","url":"https://example.test/a","title":"Example","text":"","elements":[{"ref":"e1","role":"button","name":"Go"}],"truncated":false}"#;

/// One tab of the fake browser, as `page_tabs` lists it.
pub fn tab(id: i64, active: bool) -> Value {
    json!({"tab": id, "window": 1, "index": 0, "active": active, "access": true,
        "origin": "https://example.test", "title": "Example"})
}

struct Open;

impl HostCheck for Open {
    fn verify(&self, _: &std::os::unix::net::UnixStream, _: &Path) -> Result<(), HostRefused> {
        Ok(())
    }
}

/// Write one native-endian length-prefixed frame.
pub fn write_frame(s: &mut UnixStream, body: &[u8]) -> std::io::Result<()> {
    let mut out = (body.len() as u32).to_ne_bytes().to_vec();
    out.extend_from_slice(body);
    s.write_all(&out)
}

/// Read one frame; `None` at EOF or on a read error.
pub fn read_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut head = [0u8; 4];
    s.read_exact(&mut head).ok()?;
    let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut body).ok()?;
    Some(body)
}

/// Send `frame` and read the reply (panics on EOF).
pub fn call(s: &mut UnixStream, frame: &Value) -> Value {
    write_frame(s, &serde_json::to_vec(frame).expect("json")).expect("send");
    let reply = read_frame(s).expect("a reply frame");
    serde_json::from_slice(&reply).expect("reply json")
}

/// True when the peer closed `s` (a read sees EOF within the wait).
pub fn closed(s: &mut UnixStream) -> bool {
    s.set_read_timeout(Some(WAIT)).expect("timeout");
    let mut byte = [0u8; 1];
    matches!(s.read(&mut byte), Ok(0))
}

fn connect(path: &Path) -> UnixStream {
    let s = UnixStream::connect(path).expect("connect");
    s.set_read_timeout(Some(WAIT)).expect("timeout");
    s
}

/// A fake extension worker: answers every broker command and records its op.
pub struct Worker {
    stream: UnixStream,
    pub ops: Arc<Mutex<Vec<String>>>,
}

impl Worker {
    fn start(state: &Path, profile: &str, email: &str, key: &str, tabs: Value) -> Worker {
        let mut s = connect(&state.join("service.sock"));
        let hello = json!({"type": "hello", "profile": profile, "email": email,
            "incarnation": "inc-1", "nonce": NONCE});
        let challenge = call(&mut s, &hello);
        let server = challenge["nonce"].as_str().expect("nonce").to_owned();
        let fields = Hello {
            profile,
            email,
            incarnation: "inc-1",
            nonce: NONCE,
        };
        let proof = pairing_proof(key, Role::Extension, &fields, &server).expect("proof");
        let ack = call(&mut s, &json!({"type": "proof", "proof": proof}));
        assert_eq!(ack["ok"], json!(true), "{ack}");
        s.set_read_timeout(None).expect("no timeout");
        let ops = Arc::new(Mutex::new(Vec::new()));
        let (mut conn, seen) = (s.try_clone().expect("clone"), Arc::clone(&ops));
        let tabs = tabs.to_string();
        std::thread::spawn(move || {
            while let Some(body) = read_frame(&mut conn) {
                let cmd: Value = serde_json::from_slice(&body).expect("command json");
                let op = cmd["op"].as_str().unwrap_or_default().to_owned();
                // Literal JSON, so the key order the broker relays never depends on
                // whether serde_json's `preserve_order` is unified into this build.
                let result = match op.as_str() {
                    "page_tabs" => format!(r#"{{"tabs":{tabs}}}"#),
                    "page_tab" => PROBE.to_owned(),
                    "page_read" => READ.to_owned(),
                    _ => r#"{"document":"doc-1"}"#.to_owned(),
                };
                let reply = format!(
                    r#"{{"id":{},"ok":true,"email":{},"result":{result},"tab":{}}}"#,
                    cmd["id"], cmd["email"], cmd["tab"]
                );
                seen.lock().expect("ops").push(op);
                if write_frame(&mut conn, reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        Worker { stream: s, ops }
    }
}

/// A running broker, its state directory and its workers.
pub struct Live {
    pub rt: tokio::runtime::Runtime,
    broker: Option<Broker>,
    pub state: PathBuf,
    pub workers: Vec<Worker>,
}

fn credential(profile: &str, email: &str, key: &str, op: &str) -> Value {
    json!({"op": op, "profile": profile, "email": email, "key": key})
}

impl Live {
    /// Start a broker on `state` with no profile paired.
    pub fn bare(state: &Path) -> Live {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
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
        options.host_check = Arc::new(Open);
        let broker = {
            let _entered = rt.enter();
            Broker::start(options).expect("start")
        };
        Live {
            rt,
            broker: Some(broker),
            state: state.to_path_buf(),
            workers: Vec::new(),
        }
    }

    /// Start a broker with the first profile paired, its worker up and Connect clicked.
    pub fn start(state: &Path, tabs: Value) -> Live {
        let mut live = Live::bare(state);
        live.connect(PROFILE, EMAIL, KEY, tabs);
        live
    }

    /// Pair a profile, start its worker with `tabs`, and click Connect.
    pub fn connect(&mut self, profile: &str, email: &str, key: &str, tabs: Value) {
        let paired = self.popup(&credential(profile, email, key, "pair"));
        assert_eq!(paired["ok"], json!(true), "{paired}");
        let worker = Worker::start(&self.state, profile, email, key, tabs);
        self.workers.push(worker);
        let connected = self.popup(&credential(profile, email, key, "connect"));
        assert_eq!(connected["ok"], json!(true), "{connected}");
    }

    /// One popup op on `enrollment.sock`.
    pub fn popup(&self, frame: &Value) -> Value {
        call(&mut connect(&self.state.join("enrollment.sock")), frame)
    }

    /// The owner's Disconnect for the first profile.
    pub fn revoke(&self) {
        let reply = self.popup(&credential(PROFILE, EMAIL, KEY, "revoke_grants"));
        assert_eq!(reply["ok"], json!(true), "{reply}");
    }

    /// A new `agent.sock` connection.
    pub fn agent(&self) -> UnixStream {
        connect(&self.state.join("agent.sock"))
    }

    /// A workflow session: `open` acknowledged on a new connection.
    pub fn open(&self) -> UnixStream {
        let mut s = self.agent();
        let ack = call(
            &mut s,
            &json!({"op": "open", "workflow": "fixture", "ticket": "plain-ticket"}),
        );
        assert_eq!(ack["ok"], json!(true), "{ack}");
        s
    }

    /// The commands the first worker answered so far.
    pub fn ops(&self) -> Vec<String> {
        self.workers[0].ops.lock().expect("ops").clone()
    }

    /// Close the first worker's port, as Chrome stopping the worker does.
    pub fn drop_worker(&self) {
        let _ = self.workers[0].stream.shutdown(std::net::Shutdown::Both);
    }

    /// The audit log so far.
    pub fn audit(&self) -> String {
        fs::read_to_string(self.state.join("audit.jsonl")).unwrap_or_default()
    }

    /// Stop the broker.
    pub fn close(mut self) {
        if let Some(broker) = self.broker.take() {
            self.rt.block_on(broker.close());
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(broker) = self.broker.take() {
            self.rt.block_on(broker.close());
        }
    }
}
