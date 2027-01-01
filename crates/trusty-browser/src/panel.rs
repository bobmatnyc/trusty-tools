//! #13300: the Architect side panel, broker side (P1).
//!
//! Why: the owner talks to the live Architect from a Chrome side panel over the
//! already-paired, HMAC-authenticated extension port; no new secret and no new
//! socket. The broker is the one party that knows which profile is paired, so it
//! writes the inbox row, decides the owner flag and later attests the row.
//! What: an active port may send `owner_panel_send` and `panel_status`
//! ([`request`]); the broker appends an `owner-panel` row to
//! `<inbox>/pm-messages.jsonl` ([`crate::panel_send`]), answers
//! `attest_panel_row` on `operator.sock`, and pushes `panel_reply` frames read
//! from `<inbox>/panel-replies.jsonl` ([`crate::panel_replies`]). The inbox and
//! the owner list come only from `<state>/panel.json` ([`load_config`]).
//! Test: `tests/panel_broker.rs`; unit tests in `panel_tests.rs`.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use crate::broker::Core;
use crate::panel_owner::{ConfigOwnerGate, OwnerGate, OwnerList, parse_owner_list};
use crate::panel_pages::{Entry, Page, Pages};
use crate::panel_state::{self, PanelState};
use crate::pyjson::Json;

/// Panel configuration file inside the broker state directory.
pub const CONFIG_FILE: &str = "panel.json";
/// File in the Architect inbox the Architect's status line rewrites on every render.
pub const LIVENESS_FILE: &str = "statusline-usage.json";
/// A status line render this recent means the Architect session is up.
pub const LIVE_WINDOW_SECS: f64 = 600.0;
/// File in the Architect inbox the Architect touches while its session runs (A1).
pub const HEARTBEAT_FILE: &str = "panel-heartbeat";
/// A heartbeat this recent is live; an older one means the session stopped.
pub const HEARTBEAT_WINDOW_SECS: f64 = 180.0;
/// Clock skew tolerated for an mtime in the future.
const SKEW_SECS: f64 = 5.0;

/// Why a panel op failed; [`PanelError::code`] is the wire name.
#[derive(Debug, thiserror::Error)]
pub enum PanelError {
    /// `panel.json` is missing, not owner-only, unreadable, or lacks a key.
    #[error("panel not configured")]
    NotConfigured,
    /// `panel-state.json` is unreadable or corrupt; nothing is written.
    #[error("panel state unavailable")]
    StateUnavailable,
    /// Every `pn-T<xx>` slot is taken.
    #[error("panel task ids exhausted")]
    TaskIdsExhausted,
    /// The row could not be appended to the Architect inbox.
    #[error("architect inbox unavailable: {0}")]
    Inbox(io::Error),
    /// The panel state could not be written.
    #[error("panel state write failed: {0}")]
    Persist(io::Error),
    /// The request failed a field check.
    #[error("invalid request: {0}")]
    Invalid(&'static str),
}

impl PanelError {
    /// The `error` name the port sees.
    pub fn code(&self) -> &'static str {
        match self {
            PanelError::NotConfigured => "PanelNotConfigured",
            PanelError::StateUnavailable | PanelError::Persist(_) => "PanelStateUnavailable",
            PanelError::TaskIdsExhausted => "PanelTaskIdsExhausted",
            PanelError::Inbox(_) => "PanelInboxUnavailable",
            PanelError::Invalid(_) => "InvalidRequest",
        }
    }
}

/// The local panel configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelConfig {
    /// The Architect inbox directory (`architect_inbox`, absolute).
    pub inbox: PathBuf,
    /// The owner list (`owner_emails`).
    pub owners: OwnerList,
    /// #14813: the Architect's session name (`architect_session`), the one session that may
    /// open an attached page; `None` when it is absent or no usable name.
    pub architect_session: Option<String>,
}

/// Read `<state>/panel.json`.
///
/// Why: the owner address and the inbox live in local broker config only, with
/// no default, so a fresh broker writes nothing.
/// What: the file must be an owner-only regular file holding a JSON object with
/// an absolute string `architect_inbox` and an `owner_emails` key; anything else
/// is [`PanelError::NotConfigured`]. A present but malformed `owner_emails` is
/// [`OwnerList::Corrupt`], which the gate reads as not the owner.
/// Test: `missing_config_writes_no_row`, `a_corrupt_owner_list_writes_owner_false`.
pub fn load_config(state_dir: &Path) -> Result<PanelConfig, PanelError> {
    let path = state_dir.join(CONFIG_FILE);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| PanelError::NotConfigured)?;
    if !crate::private::private_file(&meta) {
        return Err(PanelError::NotConfigured);
    }
    let bytes = std::fs::read(&path).map_err(|_| PanelError::NotConfigured)?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| PanelError::NotConfigured)?;
    let inbox = value
        .get("architect_inbox")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(PanelError::NotConfigured)?;
    let owners = value
        .get("owner_emails")
        .map(parse_owner_list)
        .ok_or(PanelError::NotConfigured)?;
    let architect_session = value
        .get("architect_session")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .map(str::to_owned);
    Ok(PanelConfig {
        inbox,
        owners,
        architect_session,
    })
}

/// The panel's broker-side state, one per broker.
pub(crate) struct Panel {
    /// `None` when the state file was unreadable at start: every op fails closed.
    state: Mutex<Option<PanelState>>,
    /// The owner decision (#12975 seam).
    pub(crate) gate: Box<dyn OwnerGate>,
    /// Wakes the reply tailer (a port became active).
    pub(crate) wake: Notify,
    /// Generations of ports that finished the handshake and got their ack.
    active: Mutex<HashSet<String>>,
    /// Reply id to the port generation it was last written to (in memory only).
    sent: Mutex<HashMap<String, String>>,
}

impl Panel {
    /// Load the persisted state; a corrupt one leaves the panel failing closed.
    pub(crate) fn open(state_dir: &Path) -> Panel {
        let state = match panel_state::load(state_dir) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("trusty-browser: panel disabled: {e}");
                None
            }
        };
        Panel {
            state: Mutex::new(state),
            gate: Box::new(ConfigOwnerGate),
            wake: Notify::new(),
            active: Mutex::new(HashSet::new()),
            sent: Mutex::new(HashMap::new()),
        }
    }

    /// Lock the state (a poisoned lock is still usable state).
    pub(crate) fn lock(&self) -> MutexGuard<'_, Option<PanelState>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active_set(&self) -> MutexGuard<'_, HashSet<String>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A port got its acknowledgement: replies may now be pushed to it.
    pub(crate) fn activate(&self, generation: &str) {
        self.active_set().insert(generation.to_owned());
        self.wake.notify_one();
    }

    /// A port closed.
    pub(crate) fn deactivate(&self, generation: &str) {
        self.active_set().remove(generation);
    }

    pub(crate) fn sent_map(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True when the reply was already written to this port generation.
    pub(crate) fn was_sent(&self, reply_id: &str, generation: &str) -> bool {
        self.sent_map()
            .get(reply_id)
            .is_some_and(|g| g == generation)
    }

    /// Note that the reply was written to this port generation.
    pub(crate) fn mark_sent(&self, reply_id: &str, generation: &str) {
        self.sent_map()
            .insert(reply_id.to_owned(), generation.to_owned());
    }

    /// True when the port of this generation is active.
    pub(crate) fn is_active(&self, generation: &str) -> bool {
        self.active_set().contains(generation)
    }
}

fn mtime_age(path: &Path, now: f64) -> Option<f64> {
    let mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    Some(now - mtime)
}

/// `architect_live`: `true`, `false`, or `"unknown"` for the panel's offline state.
///
/// Why: `<inbox>/panel-heartbeat` is the Architect's own liveness file (A1
/// touches it while the session runs), so it alone may say `false`. Without it,
/// the cheapest existing signal is the mtime of `<inbox>/statusline-usage.json`,
/// which only the Architect session's status line rewrites; an idle session
/// renders nothing, so an old one is `"unknown"`, never `false`. Neither file's
/// content is read (the status line file's first line names an account).
/// What: a heartbeat aged within [`HEARTBEAT_WINDOW_SECS`] is `true`, an older
/// one `false`; with no heartbeat, a status line within [`LIVE_WINDOW_SECS`] is
/// `true`; everything else, a future mtime included, is `"unknown"`.
/// Test: `a_heartbeat_file_decides_architect_live`,
/// `panel_status_reports_configured_and_liveness`.
pub fn architect_live(inbox: &Path, now: f64) -> Json {
    match mtime_age(&inbox.join(HEARTBEAT_FILE), now) {
        Some(age) if (-SKEW_SECS..=HEARTBEAT_WINDOW_SECS).contains(&age) => {
            return Json::Bool(true);
        }
        Some(age) if age > HEARTBEAT_WINDOW_SECS => return Json::Bool(false),
        _ => {}
    }
    match mtime_age(&inbox.join(LIVENESS_FILE), now) {
        Some(age) if (-SKEW_SECS..=LIVE_WINDOW_SECS).contains(&age) => Json::Bool(true),
        _ => Json::from("unknown"),
    }
}

fn reply_with(id: &Json, fields: Vec<(&str, Json)>) -> Json {
    let mut out = Json::object([("id", id.clone())]);
    for (k, v) in fields {
        out.insert(k, v);
    }
    out
}

fn failure(id: &Json, e: &PanelError) -> Json {
    reply_with(
        id,
        vec![
            ("ok", Json::Bool(false)),
            ("error", Json::from(e.code())),
            ("message", Json::from(e.to_string())),
        ],
    )
}

/// Answer one worker-initiated frame (it carries `op`) on an active port.
///
/// Why: before #13300 every frame from an active port was a reply to a broker
/// command; panel frames are requests, told apart by their `op` key.
/// What: the frame's `id` (string or integer) is echoed. `owner_panel_send`
/// (keys exactly `id, op, thread, text`, and `page` when one is attached, #14813; with a
/// page also `told`, the sentence the panel showed beside it, #14815)
/// answers `{id, ok, task_id, row_id}`;
/// `panel_status` (keys `id, op`) answers `{id, ok, configured, architect_live}`;
/// `panel_pages` (keys `id, op`) answers `{id, ok, ready, pages}`, the state of each attached page;
/// any other op is `InvalidOperation`. Failures are `{id, ok:false, error, message}`.
/// `panel_reply_ack` (keys `id, op, reply_id`) answers `{id, ok:true}` when the
/// reply is this profile's and is now delivered, else `NotFound`.
/// Test: `an_owner_send_writes_one_attested_row`, `panel_status_reports_configured_and_liveness`,
/// `an_unknown_worker_op_is_refused_and_the_port_stays_up`,
/// `an_unacked_reply_is_redelivered_and_an_acked_one_is_not`.
pub(crate) fn request(core: &Core, peer: &crate::peer_conn::Peer, frame: &Json) -> Json {
    let id = match frame.get("id") {
        Some(id @ (Json::Str(_) | Json::Int(_))) => id.clone(),
        _ => Json::Null,
    };
    if id == Json::Null {
        return failure(&id, &PanelError::Invalid("id"));
    }
    match frame.get("op").and_then(Json::as_str) {
        Some("owner_panel_send") => {
            // #14813: the page is optional, so an extension without it still sends.
            let plain = crate::pairing::key_set_is(frame, &["id", "op", "thread", "text"]);
            let paged = crate::pairing::key_set_is(frame, &["id", "op", "thread", "text", "page"]);
            // #14815: an older panel has no such field, and its page then stays with the Architect.
            let keys = ["id", "op", "thread", "text", "page", "told"];
            if !plain && !paged && !crate::pairing::key_set_is(frame, &keys) {
                return failure(&id, &PanelError::Invalid("fields"));
            }
            let told = match frame.get("told") {
                None => false,
                Some(Json::Str(words)) => words == crate::handoffs::SENTENCE,
                Some(_) => return failure(&id, &PanelError::Invalid("told")),
            };
            let page = match frame.get("page").map(Page::parse).transpose() {
                Ok(page) => page,
                Err(e) => return failure(&id, &e),
            };
            let field = |k| frame.get(k).and_then(Json::as_str);
            let (Some(thread), Some(text)) = (field("thread"), field("text")) else {
                return failure(&id, &PanelError::Invalid("fields"));
            };
            match send(core, peer, thread, text, page, told) {
                Ok(sent) => reply_with(
                    &id,
                    vec![
                        ("ok", Json::Bool(true)),
                        ("task_id", Json::from(sent.task_id)),
                        ("row_id", Json::from(sent.row_id)),
                    ],
                ),
                Err(e) => failure(&id, &e),
            }
        }
        Some("panel_status") if crate::pairing::key_set_is(frame, &["id", "op"]) => {
            let config = load_config(&core.state).ok();
            let ready = core.panel.lock().is_some();
            let live = match &config {
                Some(c) => architect_live(&c.inbox, core.wall_clock.now()),
                None => Json::from("unknown"),
            };
            reply_with(
                &id,
                vec![
                    ("ok", Json::Bool(true)),
                    ("configured", Json::Bool(config.is_some() && ready)),
                    ("architect_live", live),
                ],
            )
        }
        // #14813: what became of the pages this profile attached; `ready` is false while no
        // session may open one. A broker without pages answers `InvalidOperation`.
        Some("panel_pages") if crate::pairing::key_set_is(frame, &["id", "op"]) => {
            crate::handoffs::settle(core); // #14815
            let pages = core.pages.listed(&peer.profile, core.wall_clock.now());
            let named = load_config(&core.state).is_ok_and(|c| c.architect_session.is_some());
            reply_with(
                &id,
                vec![
                    ("ok", Json::Bool(true)),
                    ("ready", Json::Bool(named)),
                    ("pages", pages),
                ],
            )
        }
        Some("panel_pages") => failure(&id, &PanelError::Invalid("fields")),
        Some("panel_status") => failure(&id, &PanelError::Invalid("fields")),
        // #13300: a reply leaves the queue only when the extension acknowledges it.
        Some("panel_reply_ack") => {
            let reply_id = frame.get("reply_id").and_then(Json::as_str);
            let Some(reply_id) =
                reply_id.filter(|_| crate::pairing::key_set_is(frame, &["id", "op", "reply_id"]))
            else {
                return failure(&id, &PanelError::Invalid("fields"));
            };
            match ack(core, &peer.profile, reply_id) {
                Ok(true) => reply_with(&id, vec![("ok", Json::Bool(true))]),
                Ok(false) => reply_with(
                    &id,
                    vec![("ok", Json::Bool(false)), ("error", Json::from("NotFound"))],
                ),
                Err(e) => failure(&id, &e),
            }
        }
        _ => reply_with(
            &id,
            vec![
                ("ok", Json::Bool(false)),
                ("error", Json::from("InvalidOperation")),
            ],
        ),
    }
}

/// Write the row, then keep its page in memory under the row's id (#14813).
///
/// Why: the Architect can read the row the moment it is written, so the pages
/// stay locked until this one is kept. A message without a page is kept too: the
/// Architect then hears that, not that a link was lost.
/// What: ends the link [`crate::panel_pages::LIFE_SECS`] later even when nobody asks.
/// Test: `a_page_leaves_no_trace_in_the_row_the_state_or_the_logs` in `tests/panel_page.rs`.
fn send(
    core: &Core,
    peer: &crate::peer_conn::Peer,
    thread: &str,
    text: &str,
    page: Option<Page>,
    told: bool,
) -> Result<crate::panel_send::Sent, PanelError> {
    let now = core.wall_clock.now();
    let mut entries = core.pages.entries(now);
    let sent = crate::panel_send::send(core, peer, thread, text)?;
    let ends = page.is_some();
    let entry = Entry {
        row_id: sent.row_id.clone(),
        profile: peer.profile.clone(),
        incarnation: peer.incarnation.clone(),
        owner: sent.owner,
        sent: now,
        told,
        ended: (!ends).then_some(crate::panel_pages::NO_PAGE),
        page,
        opened_by: None,
        handed: None,
        used: now,
        refused: None,
    };
    Pages::keep(&mut entries, entry);
    drop(entries);
    let life = std::time::Duration::from_secs_f64(crate::panel_pages::LIFE_SECS);
    if let (true, Ok(runtime)) = (ends, tokio::runtime::Handle::try_current()) {
        let this = core.this.clone();
        runtime.spawn(async move {
            tokio::time::sleep(life).await;
            if let Some(core) = this.upgrade() {
                drop(core.pages.entries(core.wall_clock.now()));
            }
        });
    }
    Ok(sent)
}

/// Mark `profile`'s reply delivered and save; `Ok(false)` when it is not theirs or unknown.
fn ack(core: &Core, profile: &str, reply_id: &str) -> Result<bool, PanelError> {
    let mut guard = core.panel.lock();
    let state = guard.as_mut().ok_or(PanelError::StateUnavailable)?;
    let mut next = state.clone();
    if !next.ack(profile, reply_id) {
        return Ok(false);
    }
    if next != *state {
        panel_state::save(&core.state, &next)?;
        *state = next;
    }
    core.panel.sent_map().remove(reply_id);
    Ok(true)
}

/// `attest_panel_row` on `operator.sock`: the write-time record of a row this broker wrote.
///
/// Why: the Architect verifies an `owner-panel` row without a shared key; a
/// hand-written row, or a real row edited after the write, has no record.
/// What: keys exactly `op, row_id, sha256`; the sha256 (hex, any case) must equal
/// the digest recorded at write time for that row id. The reply is
/// `{ok:true, owner, thread, task_id}` as recorded then, so a verifier reads the
/// owner flag from the broker, never from the row. Else `NotFound`; a bad shape
/// is `InvalidRequest`.
/// Test: `a_forged_row_fails_attestation`, `an_edited_row_fails_attestation`,
/// `attestation_returns_the_recorded_owner_flag`.
pub(crate) fn attest(core: &Core, request: &Json) -> Json {
    if !crate::pairing::key_set_is(request, &["op", "row_id", "sha256"]) {
        return crate::refusal::Refusal::new("InvalidRequest").response();
    }
    let field = |k| request.get(k).and_then(Json::as_str);
    let (Some(row_id), Some(sha)) = (field("row_id"), field("sha256")) else {
        return crate::refusal::Refusal::new("InvalidRequest").response();
    };
    let sha = sha.to_ascii_lowercase();
    let guard = core.panel.lock();
    match guard.as_ref().and_then(|s| s.attests(row_id, &sha)) {
        Some(r) => Json::object([
            ("ok", Json::Bool(true)),
            ("owner", Json::Bool(r.owner)),
            ("thread", Json::from(r.thread.as_str())),
            ("task_id", Json::from(r.task_id.as_str())),
        ]),
        None => crate::refusal::Refusal::new("NotFound").response(),
    }
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod tests;
