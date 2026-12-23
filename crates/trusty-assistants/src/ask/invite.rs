//! Rescheduled meeting invites: find the latest version in Gmail, check the
//! readable calendars, and add one private copy with the owner's yes (#12974).
//!
//! Why: the owner's work Gmail holds an invite and its reschedule as two
//! messages sharing one iCalendar UID; the assistant must report the
//! organizer's latest time, say whether the meeting is on a calendar it can
//! read, and, when asked, add a private copy that reaches nobody else.
//! What: [`InviteFindTool`] (`meeting_invite_find`) reads only. It searches
//! the bound account's Gmail, parses each calendar part ([`ics`]), picks the
//! latest version per UID by [`versions::TIE_RULE`], and checks the own calendar
//! and the configured `owner_calendar` by UID; an unreadable calendar is
//! reported as unchecked. [`InviteCopyTool`]
//! (`meeting_invite_add_private_copy`) writes one event to `owner_calendar`
//! through the owner approval gate (`crate::ask::approval`): no attendees,
//! `visibility: private`, `sendUpdates=none`, and a client-set id derived
//! from the UID ([`copy_event_id`]), so a retry can never add a second copy.
//! Every outcome that claims the copy exists rests on a read-back.
//! Test: `crate::ask::invite::tests` — the whole module.

use std::sync::Arc;

use sha2::{Digest, Sha256};
use trusty_code::tools::ToolRegistry;

use super::gw_backend::AccountSource;
use super::workspace_edit::GateScope;
use crate::assistants::AssistantHome;
use crate::handoff::architect::ask_thread_id;

#[path = "invite/backend.rs"]
pub mod backend;
#[path = "invite/copy.rs"]
pub mod copy;
#[path = "invite/find.rs"]
pub mod find;
#[path = "invite/ics.rs"]
pub mod ics;
// #12974: the copy's body and read-back check, split from copy.rs at the size cap.
#[path = "invite/private_copy.rs"]
pub mod private_copy;
// #12974: the organizer pin and the tie rule, split from ics.rs at the size cap.
#[path = "invite/versions.rs"]
pub mod versions;

pub use backend::{InviteBackend, LiveInvite};
pub use copy::InviteCopyTool;
pub use find::InviteFindTool;
pub use private_copy::PrivateCopy;

/// The read tool's registered name.
pub const FIND_TOOL_NAME: &str = "meeting_invite_find";

/// The gated write tool's registered name.
pub const COPY_TOOL_NAME: &str = "meeting_invite_add_private_copy";

/// Every tool name [`register_invite_tools`] registers.
pub const INVITE_TOOLS: &[&str] = &[FIND_TOOL_NAME, COPY_TOOL_NAME];

/// Gate kind of a private copy. Fixed; never taken from the model.
pub const KIND_INVITE_PRIVATE_COPY: &str = "invite.private_copy";

/// Messages the copy tool reads to find the latest version.
pub const COPY_SEARCH_MAX: u32 = 25;

/// Register both invite tools for `home`.
///
/// What: the account is resolved per call from `home`'s `config.toml`; the
/// gate's fallback thread is the instance's plain-ask thread, which the gate
/// refuses outside an ask turn.
/// Test: `register_invite_tools_adds_exactly_the_named_tools`.
pub fn register_invite_tools(registry: &mut ToolRegistry, home: &AssistantHome) {
    let backend: Arc<dyn InviteBackend> = Arc::new(LiveInvite);
    registry.register(Arc::new(InviteFindTool::new(
        AccountSource::for_home(home),
        backend.clone(),
    )));
    let scope = GateScope {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        fallback_thread: ask_thread_id(home.id()),
    };
    registry.register(Arc::new(InviteCopyTool::new(
        AccountSource::for_home(home),
        backend,
        scope,
    )));
}

/// An id of 1..=`max` characters of `[A-Za-z0-9_-]`, so it cannot add a path.
pub(crate) fn is_token(id: &str, max: usize) -> bool {
    (1..=max).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The event id of the private copy of invite `uid` (and `recurrence_id`).
///
/// Why: #12974 — a retry after a lost answer must not add a second copy; a
/// fixed id makes Google refuse a second insert and lets a read-back find
/// the first.
/// What: `ta` plus the first 30 hex digits of SHA-256 over
/// `12974\n<uid>\n<recurrence_id>`: 32 characters of Google's base32hex
/// alphabet (`0-9a-v`). One UID always maps to one id, whatever its time.
/// Test: `the_copy_id_is_stable_and_in_googles_alphabet`.
pub fn copy_event_id(uid: &str, recurrence_id: Option<&str>) -> String {
    let seed = format!("12974\n{uid}\n{}", recurrence_id.unwrap_or(""));
    let hex = format!("{:x}", Sha256::digest(seed.as_bytes()));
    format!("ta{}", &hex[..30])
}

#[cfg(test)]
#[path = "invite/tests/mod.rs"]
mod tests;
