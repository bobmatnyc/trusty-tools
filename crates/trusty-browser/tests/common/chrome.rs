//! A real broker on a temp state, and a Chrome profile played by a thread (#14847).
//!
//! Why: `setup` and `check` are proven against the broker's own grant rules, not a
//! copy of them. What: [`Service`] runs the broker with in-memory keys and an open
//! enrollment check; [`Profile`] pairs, connects and answers worker commands.
#![allow(dead_code)]

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::runtime::Runtime;
use trusty_browser::broker::{Broker, BrokerOptions, HostCheck};
use trusty_browser::peer_darwin::HostRefused;
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::pyjson::Json;
use trusty_browser::vault::{KeyStore, MemoryKeyStore};

use crate::common::{fixture_key, fixture_service};

const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Open;

impl HostCheck for Open {
    fn verify(&self, _: &UnixStream, _: &Path) -> Result<(), HostRefused> {
        Ok(())
    }
}

/// A running broker; `stop` or drop ends it and frees its lock.
pub struct Service {
    rt: Runtime,
    broker: Option<Broker>,
}

impl Service {
    pub fn start(state: &Path) -> Service {
        let store = MemoryKeyStore::new();
        let account = std::fs::canonicalize(state).expect("state exists");
        store
            .set(
                &fixture_service(),
                &account.to_string_lossy(),
                &fixture_key(),
            )
            .expect("key");
        let mut options = BrokerOptions::new(state, Box::new(store));
        options.service = fixture_service();
        options.host_check = Arc::new(Open);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let broker = rt.block_on(async { Broker::start(options) });
        Service {
            rt,
            broker: Some(broker.expect("broker starts")),
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(broker) = self.broker.take() {
            self.rt.block_on(broker.close());
        }
    }
}

fn put(s: &mut UnixStream, body: &str) -> io::Result<()> {
    s.write_all(&(body.len() as u32).to_ne_bytes())?;
    s.write_all(body.as_bytes())
}

fn recv(s: &mut UnixStream) -> io::Result<Json> {
    let mut head = [0u8; 4];
    s.read_exact(&mut head)?;
    let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut body)?;
    Json::parse(&body).map_err(io::Error::other)
}

/// One request on `sock`, one reply.
pub fn once(state: &Path, sock: &str, body: &str) -> Json {
    let mut s = UnixStream::connect(state.join(sock)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20)))
        .expect("timeout");
    put(&mut s, body).expect("send");
    recv(&mut s).expect("reply")
}

/// How the extension answers a tab command.
#[derive(Debug, Clone, Copy)]
pub enum Answer {
    /// As a real one does for a tab that does not exist.
    NoSuchTab,
    /// A tab that exists, with page data nobody may print.
    RealTab,
    /// A refusal by name.
    Refuse(&'static str),
    /// No answer at all.
    Nothing,
}

/// A Chrome profile with the extension.
#[derive(Debug, Clone)]
pub struct Profile {
    pub id: &'static str,
    pub email: &'static str,
    key: &'static str,
    answer: Arc<Mutex<Answer>>,
    /// The ops the extension received.
    pub ops: Arc<Mutex<Vec<String>>>,
}

impl Profile {
    fn new(id: &'static str, email: &'static str, key: &'static str) -> Profile {
        Profile {
            id,
            email,
            key,
            answer: Arc::new(Mutex::new(Answer::NoSuchTab)),
            ops: Arc::default(),
        }
    }

    pub fn alpha() -> Profile {
        Profile::new(
            "0dcdaf05-6de3-4872-9ad0-186105244c23",
            "alpha@example.test",
            "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418",
        )
    }

    pub fn beta() -> Profile {
        Profile::new(
            "73670307-8744-4354-b70b-4ec41884ea1f",
            "beta@example.test",
            "cd1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418",
        )
    }

    pub fn answers(&self, answer: Answer) {
        *self.answer.lock().expect("lock") = answer;
    }

    fn popup(&self, state: &Path, op: &str) {
        let (id, email, key) = (self.id, self.email, self.key);
        let reply = once(
            state,
            "enrollment.sock",
            &format!(r#"{{"op":"{op}","profile":"{id}","email":"{email}","key":"{key}"}}"#),
        );
        assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{op}: {reply:?}");
    }

    /// The popup's first half of Connect: the pairing.
    pub fn pair(&self, state: &Path) {
        self.popup(state, "pair");
    }

    /// The person clicks Connect and Allow.
    pub fn connect(&self, state: &Path) {
        self.pair(state);
        self.wake(state);
        self.popup(state, "connect");
    }

    /// The extension's worker connects, in the same browser run as before.
    pub fn wake(&self, state: &Path) {
        let mut s = UnixStream::connect(state.join("service.sock")).expect("service.sock");
        let (id, email) = (self.id, self.email);
        let hello = format!(
            r#"{{"type":"hello","profile":"{id}","email":"{email}","incarnation":"inc-1","nonce":"{NONCE}"}}"#
        );
        put(&mut s, &hello).expect("hello");
        let challenge = recv(&mut s).expect("challenge");
        let nonce = challenge.get("nonce").and_then(Json::as_str);
        let fields = Hello {
            profile: id,
            email,
            incarnation: "inc-1",
            nonce: NONCE,
        };
        let proof = pairing_proof(self.key, Role::Extension, &fields, nonce.expect("nonce"));
        let proof = proof.expect("proof");
        put(&mut s, &format!(r#"{{"type":"proof","proof":"{proof}"}}"#)).expect("proof");
        let ack = recv(&mut s).expect("ack");
        assert_eq!(ack.get("ok"), Some(&Json::Bool(true)), "{ack:?}");
        let me = self.clone();
        std::thread::spawn(move || {
            while let Ok(cmd) = recv(&mut s) {
                if let Some(reply) = me.reply(&cmd)
                    && put(&mut s, &reply).is_err()
                {
                    return;
                }
            }
        });
    }

    fn reply(&self, cmd: &Json) -> Option<String> {
        let id = cmd.get("id").and_then(Json::as_str)?;
        let op = cmd.get("op").and_then(Json::as_str)?;
        self.ops.lock().expect("lock").push(op.to_owned());
        let tab = cmd.get("tab").cloned().unwrap_or(Json::Null);
        let tab = tab.dumps(false).expect("tab");
        let email = self.email;
        let ok = |result: &str| {
            format!(r#"{{"id":"{id}","ok":true,"email":"{email}","result":{result},"tab":{tab}}}"#)
        };
        let no =
            |error: &str| format!(r#"{{"id":"{id}","ok":false,"error":"{error}","tab":{tab}}}"#);
        if op != "page_tab" {
            return Some(ok("true"));
        }
        match *self.answer.lock().expect("lock") {
            Answer::NoSuchTab => Some(no("TabNotFound")),
            Answer::Refuse(error) => Some(no(error)),
            Answer::RealTab => Some(ok(
                r#"{"access":true,"document":"doc-1","origin":"https://canary.test","title":"CANARY"}"#,
            )),
            Answer::Nothing => None,
        }
    }
}
