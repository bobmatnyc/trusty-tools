//! Unit tests for `mcp_session.rs`: `browser_connect` while a connection is
//! held, against a scripted `agent.sock` (#12761).

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};

use super::*;

/// What the fake broker answers `profiles` with.
#[derive(Clone, Copy)]
enum Listing {
    /// The first attach's grant is still listed.
    Held,
    /// No grant is listed: the held one ended.
    Ended,
    /// `profiles` is refused.
    Refused,
}

/// Requests seen, as (connection number, op).
type Seen = Arc<Mutex<Vec<(usize, String)>>>;

const LISTED: &str = r#"{"ok":true,"profiles":[{"profile":"p1","grant":"g-1"}]}"#;
const UNLISTED: &str = r#"{"ok":true,"profiles":[]}"#;
const REFUSED: &str = r#"{"ok":false,"error":"InvalidRequest"}"#;
const TABS: &str = r#"{"ok":true,"tabs":[]}"#;

fn reply_for(op: &str, attaches: &Mutex<usize>, listing: Listing) -> String {
    match op {
        "attach" => {
            let mut n = attaches.lock().expect("lock");
            *n += 1;
            format!(r#"{{"ok":true,"grant":"g-{n}","profile":"p1"}}"#)
        }
        "profiles" => match listing {
            Listing::Held => LISTED.to_owned(),
            Listing::Ended => UNLISTED.to_owned(),
            Listing::Refused => REFUSED.to_owned(),
        },
        "describe" => REFUSED.to_owned(),
        _ => TABS.to_owned(),
    }
}

fn serve(mut conn: UnixStream, n: usize, seen: &Seen, attaches: &Mutex<usize>, listing: Listing) {
    loop {
        let mut head = [0u8; 4];
        if conn.read_exact(&mut head).is_err() {
            return;
        }
        let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
        if conn.read_exact(&mut body).is_err() {
            return;
        }
        let request = Json::parse(&body).expect("request json");
        let op = request.get("op").and_then(Json::as_str).unwrap_or("");
        let op = op.to_owned();
        let reply = reply_for(&op, attaches, listing);
        // #12983: a `describe` is logged whole.
        let logged = if op == "describe" {
            request.dumps(false).expect("dumps")
        } else {
            op
        };
        seen.lock().expect("lock").push((n, logged));
        let mut out = (reply.len() as u32).to_ne_bytes().to_vec();
        out.extend_from_slice(reply.as_bytes());
        if conn.write_all(&out).is_err() {
            return;
        }
    }
}

/// A scripted broker on a fresh `agent.sock`; returns its dir, path and request log.
fn broker(listing: Listing) -> (tempfile::TempDir, PathBuf, Seen) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&path).expect("bind");
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        let attaches = Arc::new(Mutex::new(0usize));
        for (n, conn) in listener.incoming().enumerate() {
            let Ok(conn) = conn else { return };
            let (log, attaches) = (Arc::clone(&log), Arc::clone(&attaches));
            std::thread::spawn(move || serve(conn, n, &log, &attaches, listing));
        }
    });
    (dir, path, seen)
}

fn error_of(reply: &Json) -> Option<&str> {
    reply.get("error").and_then(Json::as_str)
}

fn ops(seen: &Seen) -> Vec<(usize, String)> {
    seen.lock().expect("lock").clone()
}

#[test]
fn a_held_connection_whose_grant_ended_reconnects() {
    let (_dir, path, seen) = broker(Listing::Ended);
    let mut session = CodeSession::new(path);
    session.connect(None).expect("first attach");
    // The extension reloaded: the broker no longer lists the held grant.
    let again = session.connect(None).expect("reconnects");
    assert_eq!(again.get("grant").and_then(Json::as_str), Some("g-2"));
    let tabs = session.call("tabs", Vec::new()).expect("tabs");
    assert_eq!(tabs.get("ok"), Some(&Json::Bool(true)));
    let seen = ops(&seen);
    let names: Vec<&str> = seen.iter().map(|(_, op)| op.as_str()).collect();
    assert_eq!(names, ["attach", "profiles", "attach", "tabs"]);
    // The op runs on the new connection, not the stale one.
    assert_ne!(seen[3].0, seen[0].0, "{seen:?}");
}

#[test]
fn a_held_connection_whose_grant_is_listed_is_already_connected() {
    let (_dir, path, seen) = broker(Listing::Held);
    let mut session = CodeSession::new(path);
    session.connect(None).expect("first attach");
    let refused = session.connect(None).expect_err("a live grant is held");
    assert_eq!(error_of(&refused), Some("AlreadyConnected"));
    let names: Vec<String> = ops(&seen).into_iter().map(|(_, op)| op).collect();
    assert_eq!(names, ["attach", "profiles"]);
}

/// Fail-open arm: a probe that fails keeps the held connection and answers `AlreadyConnected`.
#[test]
fn a_failed_grant_probe_keeps_the_held_connection() {
    let (_dir, path, seen) = broker(Listing::Refused);
    let mut session = CodeSession::new(path);
    session.connect(None).expect("first attach");
    let refused = session.connect(None).expect_err("the probe failed");
    assert_eq!(error_of(&refused), Some("AlreadyConnected"));
    session.call("tabs", Vec::new()).expect("tabs");
    let seen = ops(&seen);
    let names: Vec<&str> = seen.iter().map(|(_, op)| op.as_str()).collect();
    assert_eq!(names, ["attach", "profiles", "tabs"]);
    // The op still runs on the held connection.
    assert_eq!(seen[2].0, seen[0].0, "{seen:?}");
}

/// #12983: the names go out after every attach, a reconnect included; an older
/// broker refuses the op, and the session works all the same.
#[test]
fn each_attach_describes_the_client_and_folder_and_a_refusal_changes_nothing() {
    let (_dir, path, seen) = broker(Listing::Ended);
    let mut session = CodeSession::new(path.clone()).described(Some("shop".to_owned()));
    session.client(&"n".repeat(300));
    for grant in ["g-1", "g-2"] {
        let reply = session.connect(None).expect("attach");
        assert_eq!(reply.get("grant").and_then(Json::as_str), Some(grant));
        session.call("tabs", Vec::new()).expect("tabs");
    }
    let log = seen.lock().expect("lock").clone();
    let names: Vec<&str> = log.iter().map(|(_, op)| op.as_str()).collect();
    let sent = format!(
        r#"{{"op":"describe","client":"{}","project":"shop"}}"#,
        "n".repeat(256)
    );
    let one = ["attach", &sent, "tabs"];
    assert_eq!(names, [&one[..], &["profiles"], &one[..]].concat());
    // Without names, as every session before, nothing more is sent.
    let mut plain = CodeSession::new(path);
    plain.connect(None).expect("attach");
    plain.call("tabs", Vec::new()).expect("tabs");
    let names: Vec<String> = ops(&seen).into_iter().map(|(_, op)| op).skip(7).collect();
    assert_eq!(names, ["attach", "tabs"]);
}

/// #14102: four reads at the vault client's own bound, then the worker's waits.
#[test]
fn a_slow_vault_read_fits_the_read_timeout() {
    let reads = 4 * trusty_secrets::granted::RESOLVE_WAIT.as_secs();
    let worker = 2 * crate::peer_conn::PAGE_WAIT as u64;
    let wait = slow_reply("page_headers").unwrap_or(TIMEOUT);
    assert!(wait.as_secs() > reads + worker, "{wait:?}");
}

/// #14102: a turn, a clear and the op's own command, after the orphans' budget;
/// a write to a worker that stopped reading adds 5 s and ends the connection.
#[test]
fn a_takeover_fits_the_read_timeout() {
    let commands = 2 * crate::peer_conn::PAGE_WAIT as u64 + 5;
    let one = crate::headers::takeover::GATE_WAIT.as_secs() + commands;
    let budget = crate::pages_orphans::CLOSE_BUDGET as u64;
    // `select` may first wait for a few emulation resets.
    let resets = 5 * crate::peer_conn::PAGE_WAIT as u64;
    for (op, worst) in [
        ("select", one + resets),
        ("close_tab", one),
        ("close_orphans", budget + one),
    ] {
        let wait = slow_reply(op).unwrap_or(TIMEOUT);
        assert!(wait.as_secs() > worst, "{op}: {wait:?}, {worst} s");
    }
}
