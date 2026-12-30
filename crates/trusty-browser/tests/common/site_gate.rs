//! The site rules of `secrets.grant` and `secrets.resolve`, in front of a test
//! secrets server (#14102).
//!
//! Why: the server reads `secrets.header_sites` from the account's own file,
//! which no test may write, and a test server that ignored `destination`
//! would let a broken caller pass. What: a socket that holds its own list. It
//! refuses an unlisted `destination` at the grant and again at the read, and a
//! read whose `destination` is not the grant's, absent included; then it
//! drops the field and passes the request on. The rules are the server's own;
//! `the_real_server_applies_the_same_site_rules` holds them side by side.
//! Shared by `headers_grant_tests.rs` and `tests/common/secrets.rs`.

// Each test binary uses its own part of this.
#![allow(dead_code)]

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Default)]
pub struct SiteGate {
    real: PathBuf,
    /// `(key, origin)` pairs a value may go to.
    listed: Mutex<BTreeSet<(String, String)>>,
    /// Each minted token's own destination.
    grants: Mutex<HashMap<String, Value>>,
    /// Act as a server from before the field.
    old: AtomicBool,
    /// The `(method, destination)` of every request, refused ones included.
    pub seen: Mutex<Vec<(String, Value)>>,
}

impl SiteGate {
    /// Serve `front` before the server that is starting on `real`.
    pub fn start(front: &Path, real: &Path) -> Arc<SiteGate> {
        for _ in 0..500 {
            if UnixStream::connect(real).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let listener = UnixListener::bind(front).expect("bind the gate");
        std::fs::set_permissions(front, PermissionsExt::from_mode(0o600)).expect("chmod");
        let gate = Arc::new(SiteGate {
            real: real.to_path_buf(),
            ..SiteGate::default()
        });
        let serving = Arc::clone(&gate);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let gate = Arc::clone(&serving);
                std::thread::spawn(move || gate.serve(stream));
            }
        });
        gate
    }

    pub fn list(&self, key: &str, origin: &str) {
        let pair = (key.to_owned(), origin.to_owned());
        self.listed.lock().expect("list").insert(pair);
    }

    pub fn unlist(&self, key: &str, origin: &str) {
        let pair = (key.to_owned(), origin.to_owned());
        assert!(self.listed.lock().expect("list").remove(&pair));
    }

    /// From now on refuse the field, as a server older than it does.
    pub fn grow_old(&self) {
        self.old.store(true, Ordering::SeqCst);
    }

    fn serve(&self, mut stream: UnixStream) {
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        // A liveness probe connects and sends nothing.
        let Ok(mut request) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let reply = match self.judge(&mut request) {
            Err((code, kind, message)) => {
                let error = json!({"code": code, "message": message, "data": {"kind": kind}});
                format!(
                    "{}\n",
                    json!({"jsonrpc": "2.0", "id": request["id"], "error": error})
                )
            }
            Ok(destination) => {
                let reply = self.forward(&request);
                let token = serde_json::from_str::<Value>(&reply)
                    .ok()
                    .and_then(|r| r["result"]["token"].as_str().map(str::to_owned));
                if let (true, Some(token)) = (request["method"] == "secrets.grant", token) {
                    let mut grants = self.grants.lock().expect("grants");
                    grants.insert(token, destination);
                }
                reply
            }
        };
        let _ = stream.write_all(reply.as_bytes());
    }

    /// The destination of a request that passes, or its error; takes the field out.
    fn judge(&self, request: &mut Value) -> Result<Value, (i64, &'static str, String)> {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let asked = request["params"]["destination"].clone();
        let row = (method.clone(), asked);
        self.seen.lock().expect("seen").push(row);
        if !["secrets.grant", "secrets.resolve"].contains(&method.as_str()) {
            return Ok(Value::Null);
        }
        let fields = request["params"].as_object_mut().expect("params");
        let destination = fields.remove("destination").unwrap_or(Value::Null);
        let refused = |code, kind| Err((code, kind, format!("{method}: {kind}")));
        if self.old.load(Ordering::SeqCst) && !destination.is_null() {
            return refused(-32602, "invalid_params");
        }
        let mut keys: Vec<&Value> = Vec::new();
        if method == "secrets.resolve" {
            let grants = self.grants.lock().expect("grants");
            let own = fields["token"].as_str().and_then(|t| grants.get(t));
            if own.is_some_and(|own| *own != destination) {
                return refused(-32082, "grant_refused");
            }
            keys.push(&fields["key"]);
        } else {
            keys.extend(fields["keys"].as_array().expect("keys"));
        }
        if let Some(origin) = destination.as_str() {
            let listed = self.listed.lock().expect("list");
            for key in keys {
                let key = key.as_str().expect("key").to_owned();
                if !listed.contains(&(key, origin.to_owned())) {
                    return refused(-32091, "site_not_listed");
                }
            }
        }
        Ok(destination)
    }

    fn forward(&self, request: &Value) -> String {
        let mut reply = String::new();
        let mut real = UnixStream::connect(&self.real).expect("the real server");
        real.write_all(format!("{request}\n").as_bytes())
            .expect("forward");
        real.shutdown(Shutdown::Write).expect("half-close");
        real.read_to_string(&mut reply).expect("reply");
        reply
    }
}
