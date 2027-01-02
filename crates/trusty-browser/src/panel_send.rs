//! #13300: `owner_panel_send` — one `owner-panel` row in the Architect inbox.
//!
//! Why: the Architect's poller wakes on a `decision` row in
//! `<inbox>/pm-messages.jsonl`; the broker, which knows the paired profile, is
//! the only writer whose rows the Architect can later have attested.
//! What: [`send`] checks the thread and text as `architect-mcp.py` does, reads
//! the config, asks the owner gate, mints or reuses the thread's task id,
//! records `(row_id, sha256(line))` in the persisted state, then appends the
//! line with one `O_APPEND` write. A failed append rolls the record back.
//! Test: `an_owner_send_writes_one_attested_row`, `missing_config_writes_no_row`,
//! `text_checks_match_architect_mcp` in `panel_tests.rs`.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::broker::Core;
use crate::entropy::token_hex;
use crate::panel::{PanelError, load_config};
use crate::panel_owner::OwnerQuery;
use crate::panel_state::{self, RowRecord, iso, mmdd};
use crate::peer_conn::Peer;
use crate::pyjson::Json;

/// Longest panel text, in code points (`architect-mcp.py` `MAX_TEXT`).
pub const MAX_TEXT: usize = 4_000;
/// Longest thread name.
pub const MAX_THREAD: usize = 64;
/// Inbox queue file.
pub const MESSAGES_FILE: &str = "pm-messages.jsonl";
/// The row's `source`.
pub const SOURCE: &str = "owner-panel";
/// The row's `kind`: `pm_intake.classify` always wakes on it.
pub const KIND: &str = "decision";

/// What a successful send returns to the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The thread's `pn-T<xx>@MMDD`.
    pub task_id: String,
    /// The row's `row_id`.
    pub row_id: String,
    /// The owner flag the row was written with.
    pub owner: bool,
}

/// `architect-mcp.py` `CTRL_RE`: C0 controls except tab, newline and CR, plus DEL.
fn is_control(c: char) -> bool {
    matches!(c, '\x00'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f')
}

/// Text rules of `architect-mcp.py` `queue_message`.
pub fn check_text(text: &str) -> Result<(), PanelError> {
    if text.trim().is_empty() {
        return Err(PanelError::Invalid("text is empty"));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(PanelError::Invalid("text is too long"));
    }
    if text.chars().any(is_control) {
        return Err(PanelError::Invalid("text contains control characters"));
    }
    Ok(())
}

/// A thread name: 1-64 of `[A-Za-z0-9._-]`.
pub fn check_thread(thread: &str) -> Result<(), PanelError> {
    let ok = !thread.is_empty()
        && thread.len() <= MAX_THREAD
        && thread
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(PanelError::Invalid("thread"))
    }
}

/// Lowercase hex sha256 of a row line (no trailing newline): the attested digest.
pub fn line_digest(line: &str) -> String {
    hex::encode(Sha256::digest(line.as_bytes()))
}

fn append(inbox: &Path, line: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(inbox.join(MESSAGES_FILE))?;
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    file.write_all(&bytes)
}

/// Write one `owner-panel` row for an active port.
///
/// Why: the panel's only path into the Architect; the row must carry the
/// thread's task id and an owner flag the gate decided.
/// What: row keys, in order: `ts, session ("panel:<thread>"), kind ("decision"),
/// source ("owner-panel"), sender ("owner-panel"), nonce (8 hex), text, task_id,
/// thread, row_id (16 hex), owner`, written ASCII-escaped on one line. The state (task id and row record) is saved
/// before the append; nothing is written when the config, state, or checks fail.
/// Test: `an_owner_send_writes_one_attested_row`, `a_non_owner_email_writes_owner_false`,
/// `a_line_separator_in_text_stays_one_line`,
/// `missing_config_writes_no_row`, `a_thread_keeps_its_task_id`.
pub fn send(core: &Core, peer: &Peer, thread: &str, text: &str) -> Result<Sent, PanelError> {
    check_thread(thread)?;
    check_text(text)?;
    let config = load_config(&core.state)?;
    let owner = core.panel.gate.is_owner(&OwnerQuery {
        // Only `serve_peer`, after the acknowledgement, calls `send`.
        port_active: core.panel.is_active(&peer.generation),
        paired_email: &peer.email,
        owners: &config.owners,
    });
    let now = core.wall_clock.now();
    let mut guard = core.panel.lock();
    let current = guard.as_mut().ok_or(PanelError::StateUnavailable)?;
    let mut next = current.clone();
    let task_id = next.task_for(thread, &peer.profile, &mmdd(now))?;
    let row_id = token_hex(&*core.entropy, 8);
    let row = Json::object([
        ("ts", Json::from(iso(now))),
        ("session", Json::from(format!("panel:{thread}"))),
        ("kind", Json::from(KIND)),
        ("source", Json::from(SOURCE)),
        ("sender", Json::from(SOURCE)),
        ("nonce", Json::from(token_hex(&*core.entropy, 4))),
        ("text", Json::from(text)),
        ("task_id", Json::from(task_id.as_str())),
        ("thread", Json::from(thread)),
        ("row_id", Json::from(row_id.as_str())),
        ("owner", Json::Bool(owner)),
    ]);
    // #13300: ASCII-escaped, so U+2028, U+2029 and U+0085 cannot split the row
    // under `pm_intake`'s `splitlines()`; the digest covers these exact bytes.
    let line = row
        .dumps(true)
        .map_err(|_| PanelError::Invalid("row encoding"))?;
    next.record_row(RowRecord {
        row_id: row_id.clone(),
        sha256: line_digest(&line),
        owner,
        thread: thread.to_owned(),
        task_id: task_id.clone(),
    });
    panel_state::save(&core.state, &next)?;
    if let Err(e) = append(&config.inbox, &line) {
        // The record names bytes no file holds; drop it anyway so attestation stays exact.
        let _ = panel_state::save(&core.state, current);
        return Err(PanelError::Inbox(e));
    }
    *current = next;
    Ok(Sent {
        task_id,
        row_id,
        owner,
    })
}
