//! #12851: `serve` publishes the embedded extension before a worker can connect.
//!
//! The real `trusty-browser serve` binary runs with the test seams (in-memory
//! key store, open enrollment check); `HOME` and `--state` are temp directories,
//! so nothing reaches `~/.trusty`, launchd or the Keychain.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use trusty_browser::assets::{self, Files};
use trusty_browser::proof::{Hello, Role, pairing_proof};
use trusty_browser::pyjson::Json;

const PROFILE: &str = "0dcdaf05-6de3-4872-9ad0-186105244c23";
const EMAIL: &str = "alpha@example.test";
const KEY: &str = "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418";
const NONCE: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const WAIT: Duration = Duration::from_secs(20);

/// The serve child; killed on drop so a failed assert leaks no process.
struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `serve` on `state` and wait for its sockets; stderr lines go to the receiver.
fn serve(state: &Path, home: &Path) -> (Serve, Receiver<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_trusty-browser"))
        .arg("--state")
        .arg(state)
        .arg("serve")
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("TRUSTY_BROWSER_TEST_SEAMS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn serve");
    let err = child.stderr.take().expect("stderr");
    let child = Serve(child);
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(err).lines() {
            let Ok(line) = line else { return };
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let start = Instant::now();
    while !["service.sock", "enrollment.sock"]
        .iter()
        .all(|s| state.join(s).exists())
    {
        assert!(start.elapsed() < WAIT, "serve sockets never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
    (child, rx)
}

fn call(s: &mut UnixStream, body: &str) -> Json {
    s.write_all(&(body.len() as u32).to_ne_bytes())
        .expect("head");
    s.write_all(body.as_bytes()).expect("body");
    let mut head = [0u8; 4];
    s.read_exact(&mut head).expect("reply head");
    let mut reply = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut reply).expect("reply body");
    Json::parse(&reply).expect("json")
}

/// Pair the profile, then run the worker handshake; returns the acknowledgement.
fn handshake_ack(state: &Path) -> Json {
    let mut e = UnixStream::connect(state.join("enrollment.sock")).expect("enrollment");
    e.set_read_timeout(Some(WAIT)).expect("timeout");
    let paired = call(
        &mut e,
        &format!(r#"{{"op":"pair","profile":"{PROFILE}","email":"{EMAIL}","key":"{KEY}"}}"#),
    );
    assert_eq!(paired.get("ok"), Some(&Json::Bool(true)), "{paired:?}");

    let mut s = UnixStream::connect(state.join("service.sock")).expect("service");
    s.set_read_timeout(Some(WAIT)).expect("timeout");
    let hello = format!(
        r#"{{"type":"hello","profile":"{PROFILE}","email":"{EMAIL}","incarnation":"inc-1","nonce":"{NONCE}"}}"#
    );
    let challenge = call(&mut s, &hello);
    let server = challenge
        .get("nonce")
        .and_then(Json::as_str)
        .expect("challenge nonce")
        .to_owned();
    let fields = Hello {
        profile: PROFILE,
        email: EMAIL,
        incarnation: "inc-1",
        nonce: NONCE,
    };
    let proof = pairing_proof(KEY, Role::Extension, &fields, &server).expect("proof");
    let ack = call(&mut s, &format!(r#"{{"type":"proof","proof":"{proof}"}}"#));
    assert_eq!(ack.get("ok"), Some(&Json::Bool(true)), "{ack:?}");
    ack
}

/// The embedded tree with `worker.js` changed and one extra file, as an older release left it.
fn publish_stale(state: &Path) -> String {
    let mut stale: Files = assets::embedded();
    stale.insert(PathBuf::from("worker.js"), b"// an older worker\n".to_vec());
    stale.insert(
        PathBuf::from("retired.js"),
        b"// gone in this release\n".to_vec(),
    );
    assets::publish(state, &stale).expect("publish the stale tree");
    let old = assets::published(state).expect("stale stamp");
    assert_ne!(
        old,
        assets::stamp(&assets::embedded()),
        "the stale tree must differ"
    );
    old
}

fn ack_stamp(ack: &Json) -> Option<String> {
    ack.get("assets").and_then(Json::as_str).map(str::to_owned)
}

/// #12851 AC1, AC2, AC3: a stale published copy is replaced at serve start, so the
/// handshake reports the embedded stamp and a connected worker reloads.
#[test]
fn serve_republishes_a_stale_extension_before_the_handshake() {
    let dir = common::state_dir();
    let home = common::state_dir();
    let state = dir.path();
    publish_stale(state);

    let (_serve, _stderr) = serve(state, home.path());
    let embedded = assets::embedded();
    let want = assets::stamp(&embedded);
    assert_eq!(assets::published(state).as_deref(), Some(want.as_str()));
    let on_disk = assets::read_dir(&state.join("extension")).expect("read published");
    let keys: Vec<_> = on_disk.keys().collect();
    assert_eq!(
        keys,
        embedded.keys().collect::<Vec<_>>(),
        "stale files pruned"
    );
    assert_eq!(
        on_disk[Path::new("worker.js")],
        embedded[Path::new("worker.js")]
    );
    assert_eq!(ack_stamp(&handshake_ack(state)), Some(want));
}

/// #12851 fail-open arm: a publish refusal does not stop `serve`; it warns with both
/// stamps, and the handshake reports the stamp still on disk, never the embedded one.
#[test]
fn serve_warns_and_reports_the_on_disk_stamp_when_publish_fails() {
    let dir = common::state_dir();
    let home = common::state_dir();
    let state = dir.path();
    let old = publish_stale(state);
    // A foreign symlink at a hash path makes `publish` refuse before it touches `extension`.
    std::os::unix::fs::symlink(
        "/nonexistent-12851",
        state.join("assets").join("f".repeat(64)),
    )
    .expect("plant foreign symlink");

    let (_serve, stderr) = serve(state, home.path());
    let want = assets::stamp(&assets::embedded());
    let deadline = Instant::now() + WAIT;
    let warning = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match stderr.recv_timeout(left) {
            Ok(line) if line.contains("not republished") => break line,
            Ok(_) => {}
            Err(e) => panic!("no publish warning on stderr: {e}"),
        }
    };
    assert!(
        warning.contains(&want),
        "names the embedded stamp: {warning}"
    );
    assert!(
        warning.contains(&old),
        "names the published stamp: {warning}"
    );
    assert!(
        warning.contains("Unexpected symlink"),
        "names the cause: {warning}"
    );
    assert_eq!(assets::published(state).as_deref(), Some(old.as_str()));
    assert_eq!(ack_stamp(&handshake_ack(state)), Some(old));
}
