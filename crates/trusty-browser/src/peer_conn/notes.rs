//! Notes: frames to the worker that nobody waits for (#12983).
//!
//! Why: the banner's names are a courtesy. An op must not wait for the worker to
//! take or answer them, in this browser or another; a lost note costs a name.
//! What: [`Peer::note`] queues a frame and returns; a task writes it. Every
//! frame leaves the queue under the writer's lock, before the next command, so
//! the worker sees notes and commands in the order they were made. The answer is
//! dropped like a late one, and counts as no timeout.
//! Test: `a_silent_worker_holds_no_op_for_a_name` in `tests/parity_pages/marks.rs`.

use std::sync::{Arc, PoisonError};

use tokio::net::unix::OwnedWriteHalf;

use super::Peer;
use crate::entropy::{Entropy, token_urlsafe};
use crate::pyjson::Json;
use crate::wire::{WireError, write_frame};

impl Peer {
    /// Tell the worker `op` about `tab` without waiting for anything.
    ///
    /// What: a note about the same tab that is still unwritten gives way to this
    /// one, so a worker that reads nothing keeps at most one note per tab here.
    pub(crate) fn note(
        self: &Arc<Self>,
        entropy: &dyn Entropy,
        op: &str,
        grant: &str,
        tab: i64,
        args: Vec<(&str, Json)>,
    ) {
        let ident = token_urlsafe(entropy, 18);
        self.waits().remember(&ident);
        let mut frame = Json::object([
            ("id", Json::from(ident.as_str())),
            ("op", Json::from(op)),
            ("email", Json::from(self.email.as_str())),
            ("grant", Json::from(grant)),
            ("tab", Json::Int(tab)),
        ]);
        for (k, v) in args {
            frame.insert(k, v);
        }
        {
            let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
            notes.retain(|(of, _)| *of != tab);
            notes.push((tab, frame));
        }
        let peer = Arc::clone(self);
        tokio::spawn(async move {
            let mut w = peer.writer.lock().await;
            if peer.write_notes(&mut w).await.is_err() {
                peer.kill();
            }
        });
    }

    /// Write the queued notes, oldest first, by whoever holds the writer.
    pub(super) async fn write_notes(&self, w: &mut OwnedWriteHalf) -> Result<(), WireError> {
        loop {
            let next = {
                let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
                if notes.is_empty() {
                    return Ok(());
                }
                notes.remove(0).1
            };
            write_frame(w, &next).await?;
        }
    }
}
