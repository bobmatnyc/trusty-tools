//! The ask socket's listen backlog, read without waiting (#11650).
//!
//! Why: the idle exit and the shutdown drain must both see a connection whose
//! `connect()` has returned before the runtime reports it. #14330: split out
//! of `server.rs` for the SLOC cap; the functions are unchanged.
//! What: [`accept_queued`] takes one queued connection, [`admit_queued`] hands
//! it to the runtime, [`drain_backlog`] empties the queue.
//! Test: `super::tests::a_connection_queued_before_the_release_keeps_the_daemon`.

use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream};

use tokio::net::UnixStream;

use super::server::ServeExit;

/// Accept every connection already queued on the unlinked socket.
///
/// Why: a client that connected just before the unlink sits in the backlog;
/// dropping it unanswered would turn a race into a failed ask.
/// What: [`accept_queued`] until the queue is empty, so this never waits.
/// After a shutdown each queued connection is dropped unread.
pub(super) fn drain_backlog(
    listener: &StdUnixListener,
    exit: ServeExit,
    accept: &impl Fn(UnixStream),
) {
    loop {
        match accept_queued(listener) {
            Ok(Some(_)) if exit == ServeExit::Shutdown => {} // the client sees EOF
            Ok(Some(stream)) => admit_queued(stream, accept),
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(error = %e, "ask daemon: queued connections not drained");
                return;
            }
        }
    }
}

/// Take one connection from the kernel's listen backlog, without waiting.
///
/// Why: #11650 — the idle decision must see every connection whose
/// `connect()` has returned. The runtime's accept only reports one after its
/// reactor has run, so a queued connection could be missed.
/// What: `Ok(None)` when the queue is empty (`WouldBlock`); an interrupted
/// call or a connection its client reset first is skipped; any other error
/// is returned.
/// Test: `super::tests::a_connection_queued_before_the_release_keeps_the_daemon`.
pub(super) fn accept_queued(listener: &StdUnixListener) -> std::io::Result<Option<StdUnixStream>> {
    use std::io::ErrorKind;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(Some(stream)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                ) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Hand a connection taken by [`accept_queued`] to `accept`, on the runtime.
pub(super) fn admit_queued(stream: StdUnixStream, accept: &impl Fn(UnixStream)) {
    match stream
        .set_nonblocking(true)
        .and_then(|()| UnixStream::from_std(stream))
    {
        Ok(stream) => accept(stream),
        Err(e) => tracing::warn!(error = %e, "ask daemon: queued connection dropped"),
    }
}
