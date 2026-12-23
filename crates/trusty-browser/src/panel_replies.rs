//! #13300: the reply path — tail `<inbox>/panel-replies.jsonl`, push `panel_reply`.
//!
//! Why: the Architect answers a panel thread by appending
//! `{ts, task_id, reply_id, text}`; the reply must reach that thread's port
//! only, and survive a lost port or a broker restart (at-least-once; the panel
//! drops repeats by `reply_id`).
//! What: one task ([`run`]) polls every [`POLL`] (a `stat` when nothing changed)
//! and also wakes when a port becomes active. [`ingest`] consumes complete lines
//! only (a partial last line waits), at most [`MAX_READ`] bytes per pass,
//! counts unknown-task and malformed lines, and queues the rest as pending in
//! the saved state. [`deliver`] writes each pending reply once to each active
//! port generation of its thread's profile; `panel_reply_ack` removes it.
//! Test: `a_reply_reaches_only_its_thread`, `an_unacked_reply_is_redelivered_and_an_acked_one_is_not`,
//! `a_partial_reply_line_waits_for_its_newline`, `an_unknown_task_reply_is_counted`
//! in `tests/panel_broker.rs`.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::sync::Arc;
use std::time::Duration;

use crate::broker::Core;
use crate::panel::load_config;
use crate::panel_state::{self, PanelState, Reply};
use crate::pyjson::Json;

/// Reply file in the Architect inbox.
pub const REPLIES_FILE: &str = "panel-replies.jsonl";
/// Poll interval of the tailer.
pub const POLL: Duration = Duration::from_millis(500);
/// Most bytes read from the reply file per pass.
pub const MAX_READ: u64 = 1 << 20;
/// Longest reply text, in code points.
pub const MAX_REPLY_TEXT: usize = 16_384;
/// Longest reply id.
pub const MAX_REPLY_ID: usize = 128;

/// The tailer: ingest, deliver, then wait for the poll or a port activation.
pub async fn run(core: Arc<Core>) {
    loop {
        ingest(&core);
        deliver(&core).await;
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = core.panel.wake.notified() => {}
        }
    }
}

/// One reply line, checked; `None` for anything malformed.
fn parse_reply(line: &[u8]) -> Option<(String, String, String)> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let field = |k: &str| value.get(k).and_then(serde_json::Value::as_str);
    let task_id = field("task_id").filter(|s| !s.is_empty())?;
    let reply_id = field("reply_id").filter(|s| !s.is_empty() && s.len() <= MAX_REPLY_ID)?;
    let text = field("text").filter(|s| s.chars().count() <= MAX_REPLY_TEXT)?;
    Some((task_id.to_owned(), reply_id.to_owned(), text.to_owned()))
}

/// Read complete new lines from `file` at `state.replies_offset` into `state`.
fn consume(file: &mut File, size: u64, state: &mut PanelState) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(state.replies_offset))?;
    let mut chunk = Vec::new();
    file.take(MAX_READ.min(size - state.replies_offset))
        .read_to_end(&mut chunk)?;
    let end = match chunk.iter().rposition(|&b| b == b'\n') {
        Some(i) => i + 1,
        // #13300: one line longer than a whole pass can never complete in one read; skip it.
        None if chunk.len() as u64 >= MAX_READ => {
            state.malformed_replies += 1;
            state.replies_offset += chunk.len() as u64;
            return Ok(());
        }
        None => return Ok(()),
    };
    for line in chunk[..end].split(|&b| b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Some((task_id, reply_id, text)) = parse_reply(line) else {
            state.malformed_replies += 1;
            continue;
        };
        let Some(t) = state.thread_of(&task_id) else {
            state.unknown_replies += 1;
            continue;
        };
        let (thread, profile) = (t.thread.clone(), t.profile.clone());
        if state.knows_reply(&reply_id) {
            continue;
        }
        let reply = Reply {
            thread,
            profile,
            task_id,
            reply_id,
            text,
        };
        state.pending.push(reply);
    }
    state.replies_offset += end as u64;
    Ok(())
}

/// Move new complete reply lines into the pending queue and save.
///
/// Why: the offset and the pending queue are saved together, so a restart
/// neither loses a read reply nor reads it twice.
/// What: no config, no state, or no reply file is a no-op. A file shorter than
/// the offset, or with another `(dev, inode)` (rotated or replaced), is read
/// from 0; delivered markers drop repeats. A failed
/// save leaves the in-memory state as it was, so the next pass retries.
/// Test: `a_partial_reply_line_waits_for_its_newline`, `an_unknown_task_reply_is_counted`,
/// `a_replaced_reply_file_is_read_from_its_start`.
pub(crate) fn ingest(core: &Core) {
    let Ok(config) = load_config(&core.state) else {
        return;
    };
    let path = config.inbox.join(REPLIES_FILE);
    let source = path.to_string_lossy().into_owned();
    let mut guard = core.panel.lock();
    let Some(current) = guard.as_mut() else {
        return;
    };
    let Ok(mut file) = File::open(&path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    let size = meta.len();
    // #13300: a file replaced by rename has a new inode; its offset starts at 0.
    let identity = Some((meta.dev(), meta.ino()));
    let same_source = current.replies_source.as_deref() == Some(source.as_str())
        && current.replies_file == identity;
    if same_source && size == current.replies_offset {
        return; // Nothing new: the common pass costs one `stat`, no clone.
    }
    let mut next = current.clone();
    if !same_source {
        next.replies_source = Some(source);
        next.replies_file = identity;
        next.replies_offset = 0;
    }
    if size < next.replies_offset {
        next.replies_offset = 0;
    }
    if consume(&mut file, size, &mut next).is_err() || next == *current {
        return;
    }
    match panel_state::save(&core.state, &next) {
        Ok(()) => *current = next,
        Err(e) => eprintln!("trusty-browser: panel reply state not saved: {e}"),
    }
}

/// Push every unacknowledged reply to its profile's active port, once per port.
///
/// Why: at-least-once: a reply leaves the queue only on the extension's
/// `panel_reply_ack`, so a port that dies after the write loses nothing; the
/// panel drops repeats by `reply_id`.
/// What: frames are `{op:"panel_reply", thread, task_id, reply_id, text}`, in
/// queue order. A reply already written to this port generation is skipped; a
/// new port, or a broker restart, gets every pending reply again.
/// Test: `an_unacked_reply_is_redelivered_and_an_acked_one_is_not`, `a_reply_reaches_only_its_thread`.
pub(crate) async fn deliver(core: &Core) {
    let pending = match core.panel.lock().as_ref() {
        Some(s) => s.pending.clone(),
        None => return,
    };
    for reply in pending {
        let peer = core.lock().peer(&reply.profile);
        let Some(peer) = peer.filter(|p| core.panel.is_active(&p.generation)) else {
            continue;
        };
        if core.panel.was_sent(&reply.reply_id, &peer.generation) {
            continue;
        }
        let frame = Json::object([
            ("op", Json::from("panel_reply")),
            ("thread", Json::from(reply.thread.as_str())),
            ("task_id", Json::from(reply.task_id.as_str())),
            ("reply_id", Json::from(reply.reply_id.as_str())),
            ("text", Json::from(reply.text.as_str())),
        ]);
        if peer.send(&frame).await.is_ok() {
            core.panel.mark_sent(&reply.reply_id, &peer.generation);
        }
    }
}
