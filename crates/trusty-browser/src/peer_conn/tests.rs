//! Unit tests for `peer_conn.rs` reply bookkeeping (#12660): late and foreign
//! replies, the expiry race, and the wedged-worker count. No test waits out
//! `PAGE_WAIT`; each drives `expire` and `deliver` directly.

use std::sync::{Arc, Barrier};
use std::time::Duration;

use tokio::net::UnixStream;
use tokio::sync::oneshot;

use super::{Peer, WEDGED_AFTER, reply_timeout};
use crate::pairing::Route;
use crate::pyjson::Json;

fn route() -> Route {
    Route {
        profile: "p".into(),
        email: "a@example.test".into(),
        workflow: None,
        url: None,
        account: None,
        browser_key: "k".into(),
        ticket: None,
    }
}

/// A peer on one end of a socket pair; the other end is returned to keep it open.
fn peer() -> (Arc<Peer>, UnixStream) {
    let (ours, theirs) = UnixStream::pair().expect("pair");
    let (_reader, writer) = ours.into_split();
    (
        Peer::new(writer, &route(), "inc".into(), "gen".into()),
        theirs,
    )
}

/// Send command `id` and let its wait run out; `true` when that ended the link.
fn time_out(peer: &Peer, id: &str) -> bool {
    let (tx, _rx) = oneshot::channel();
    peer.await_reply(id.to_owned(), tx);
    peer.expire(id)
}

/// Whether [`Peer::kill`] ran (its stored notify permit is taken).
async fn was_killed(peer: &Peer) -> bool {
    tokio::time::timeout(Duration::from_millis(50), peer.killed())
        .await
        .is_ok()
}

// #12660: `expire` moves an id from pending to expired in one critical section, so a reply
// racing it is always matched; on e301cab987 a reply landing between the two locks was in
// neither set and answered `false`, which the read loop turned into `UnexpectedReply`.
#[tokio::test]
async fn a_reply_racing_its_expiry_is_late_not_foreign() {
    let (peer, _worker) = peer();
    for n in 0..1000 {
        let id = format!("id{n}");
        let (tx, _rx) = oneshot::channel();
        peer.await_reply(id.clone(), tx);
        let gate = Arc::new(Barrier::new(2));
        let (p, g, i) = (Arc::clone(&peer), Arc::clone(&gate), id.clone());
        let reply = std::thread::spawn(move || {
            g.wait();
            p.deliver(&i, Json::Null)
        });
        gate.wait();
        peer.expire(&id);
        assert!(reply.join().expect("join"), "reply to {id} found no waiter");
    }
}

// #12660: a worker that never answers is ended at the WEDGED_AFTER-th timeout in a row, not
// before; on e301cab987 no count of timeouts ever ended it.
#[tokio::test]
async fn a_third_timeout_in_a_row_ends_a_wedged_worker() {
    let (peer, _worker) = peer();
    for n in 1..WEDGED_AFTER {
        assert!(
            !time_out(&peer, &format!("t{n}")),
            "timeout {n} ended the link"
        );
    }
    assert!(
        !was_killed(&peer).await,
        "the link ended before the threshold"
    );
    assert!(
        time_out(&peer, "last"),
        "the threshold timeout kept the link"
    );
    assert!(
        was_killed(&peer).await,
        "the threshold timeout did not kill"
    );
}

// #12660: any reply the worker sends, on time or late, ends the run of timeouts.
#[tokio::test]
async fn a_reply_between_timeouts_resets_the_wedged_count() {
    let (peer, _worker) = peer();
    let below = WEDGED_AFTER - 1;
    for n in 0..below {
        assert!(!time_out(&peer, &format!("a{n}")));
    }
    let (tx, _rx) = oneshot::channel();
    peer.await_reply("answered".into(), tx);
    assert!(peer.deliver("answered", Json::Null));
    for n in 0..below {
        assert!(
            !time_out(&peer, &format!("b{n}")),
            "count not reset by a reply"
        );
    }
    assert!(peer.deliver("b0", Json::Null), "a late reply is matched");
    for n in 0..below {
        assert!(
            !time_out(&peer, &format!("c{n}")),
            "count not reset by a late reply"
        );
    }
    assert!(!was_killed(&peer).await, "a replying worker was ended");
}

// #12660 ruling (b): a mutating op the broker stopped waiting for answers `OutcomeUnknown`
// (it may or may not have run) and drops its lease unless it is a click; a read answers
// `BrowserDisconnected` and keeps it.
#[test]
fn a_reply_timeout_says_a_mutating_outcome_is_unknown() {
    use crate::refusal::{REPLY_TIMEOUT, unfinished_keeps_lease};
    for (op, code, keeps) in [
        ("page_navigate", "OutcomeUnknown", false),
        ("page_type", "OutcomeUnknown", false),
        ("page_click", "OutcomeUnknown", true),
        ("page_read", "BrowserDisconnected", true),
    ] {
        let refusal = reply_timeout(op);
        assert_eq!(refusal.code, code, "{op}");
        let reason = refusal.details.iter().find(|(k, _)| k == "reason");
        assert_eq!(reason.map(|(_, v)| v.as_str()), Some(Some(REPLY_TIMEOUT)));
        assert!(refusal.details.iter().any(|(k, _)| k == "next"), "{op}");
        assert_eq!(unfinished_keeps_lease(op, &refusal), keeps, "{op}");
    }
}
