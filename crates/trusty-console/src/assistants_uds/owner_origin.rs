//! Which asks the console forwards to the ask daemon as the owner's (#12453).
//!
//! Why: trusty-assistants lets only an owner-channel turn propose or grant a
//! write action (`ask/owner_turns.rs` `AskOrigin::is_owner_channel`). The
//! console must name that origin only for a request it can tie to the owner,
//! and never for one a client could forge. `tailscale serve` forwards to the
//! loopback listener, so a loopback request may come from any tailnet node.
//! What: [`ask_origin`] is the one decision. It reads only the listener mark
//! the console's own guard inserted ([`AdmittedBy`]); no header and no body
//! field reaches it. A loopback request is never the owner's.
//! Test: `owner_origin_tests.rs` beside this file.

use super::AskOrigin;
use crate::tailnet_peer::AdmittedBy;

/// The origin the console sends with an ask admitted as `admitted`.
///
/// Why: #12453 control 2 — the loopback listener carries `tailscale serve`
/// traffic, where the whois gate never ran.
/// What: `None` for a loopback request and for one no gated listener admitted.
/// Test: `owner_origin_tests::a_loopback_ask_with_forged_owner_headers_is_not_owner`,
/// `owner_origin_tests::loopback_is_never_owner`.
pub(crate) fn ask_origin(admitted: Option<&AdmittedBy>) -> Option<AskOrigin> {
    match admitted {
        // #12453: serve traffic arrives here; never the owner, whatever it carries.
        Some(AdmittedBy::Loopback) | None => None,
        Some(AdmittedBy::Tailnet { .. }) => None,
    }
}
