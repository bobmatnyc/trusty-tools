//! The `computer_grant` presence request kind (#13963 slice 1).
//!
//! Why: #13963 — a device approval for one computer-automation grant must
//! show the owner what the broker resolved (app, bundle id, pid, tools,
//! ttl) and must never become an Architect trust-anchor grant. The action
//! text is rendered here from those fields, so no caller's free text ever
//! reaches the approver or the hash. The path stays off until #13185 closes.
//! What: [`ComputerGrant`] is the sealed part of a pending request;
//! [`ComputerGrant::validate`] bounds it; [`render`] builds the action text
//! the request hashes; [`computer_gate`] reads `[presence] computer_grants`
//! (off by default, `https://` origin required); [`verify_computer`] turns
//! one verified assertion into a single-use [`Approval`] held in memory by
//! [`ComputerApprovals`], which [`ComputerApprovals::take`] hands out once.
//! Nothing here calls `presence::mint`.
//! Test: `presence_computer_tests.rs`, `presence_computer_failopen_tests.rs`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::core::presence_config::PresenceConfig;
use crate::core::presence_device::{self, DeviceError};
use crate::core::presence_key::GrantKey;
use crate::core::presence_request::Kind;
use crate::core::presence_store::sealed_message;
use crate::core::presence_verify::{
    Assertion, AssertionVerifier, Ceremonies, VerifyEnv, VerifyError, verify_assertion,
};

/// The kind name on the wire and in the seal.
pub const KIND: &str = "computer_grant";

/// The first line of every rendered action text.
pub const RENDER_VERSION: &str = "computer_grant v1";

/// The refusal while `[presence] computer_grants` is off (the default).
pub const GATE_OFF: &str =
    "computer-grant device approval is off ([presence] computer_grants = false; blocked by #13185)";

/// The refusal when the flag is on but `rp_origin` is not `https://`.
pub const GATE_NOT_HTTPS: &str = "computer_grants requires an https rp_origin";

/// The longest app name accepted, in bytes.
pub const MAX_APP_NAME: usize = 128;

/// The longest bundle id accepted (Apple's `CFBundleIdentifier` limit).
pub const MAX_BUNDLE_ID: usize = 155;

/// The most tools one grant may name.
pub const MAX_TOOLS: usize = 12;

/// The longest tool name accepted, in bytes.
pub const MAX_TOOL: usize = 48;

/// The longest grant the broker mints: its 30-minute lifetime.
pub const MAX_GRANT_TTL_SECS: u64 = 30 * 60;

/// How long a recorded approval may be taken after it is made.
pub const APPROVAL_TTL: Duration = Duration::from_secs(5 * 60);

/// The broker nonce's length bounds, hex characters.
const NONCE_LEN: std::ops::RangeInclusive<usize> = 32..=128;

/// The seal tag of a taken approval.
const APPROVAL_TAG: &str = "tm-computer-approval-v1";

/// The broker-resolved fields one `computer_grant` request seals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerGrant {
    /// The resolved app name.
    pub app_name: String,
    /// The resolved bundle id.
    pub bundle_id: String,
    /// The tools the grant would allow.
    pub tools: Vec<String>,
    /// The grant lifetime, seconds.
    pub ttl_secs: u64,
    /// The broker's nonce: [`ComputerApprovals::take`] needs it back.
    pub broker_nonce: String,
}

impl ComputerGrant {
    /// Refuse a field out of bounds or carrying a character the rendered
    /// text could be confused by.
    ///
    /// Why/What: every field is one line of [`render`]; a control or
    /// [`spoofing_char`] in the app name (the one free-text field), a comma
    /// in a tool, or a bundle id outside `[A-Za-z0-9.-]` could make the
    /// owner read another grant. Bundle id, tools and nonce are ASCII-only.
    /// Test: `out_of_bounds_fields_are_refused_and_write_nothing_13963`.
    pub fn validate(&self) -> Result<(), &'static str> {
        let app = &self.app_name;
        // #13963: zero-width, line/paragraph separators and bidi controls too.
        if app.trim().is_empty()
            || app.len() > MAX_APP_NAME
            || app.chars().any(|c| c.is_control() || spoofing_char(c))
        {
            return Err("the app name is empty, too long or has a control or format character");
        }
        let bundle = &self.bundle_id;
        if bundle.is_empty()
            || bundle.len() > MAX_BUNDLE_ID
            || !bundle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return Err("the bundle id is empty, too long or outside [A-Za-z0-9.-]");
        }
        let tool_ok = |t: &String| {
            !t.is_empty()
                && t.len() <= MAX_TOOL
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        if self.tools.is_empty() || self.tools.len() > MAX_TOOLS || !self.tools.iter().all(tool_ok)
        {
            return Err("the tools are empty, too many, or a name is outside [A-Za-z0-9_.-]");
        }
        if self.ttl_secs == 0 || self.ttl_secs > MAX_GRANT_TTL_SECS {
            return Err("the grant ttl is zero or over 30 minutes");
        }
        let nonce = &self.broker_nonce;
        if !NONCE_LEN.contains(&nonce.len())
            || !nonce
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("the broker nonce is not 32 to 128 lowercase hex characters");
        }
        Ok(())
    }

    /// The fields the pending request's seal adds for this kind.
    pub(crate) fn seal_fields(&self) -> [String; 6] {
        [
            KIND.to_owned(),
            self.app_name.clone(),
            self.bundle_id.clone(),
            self.tools.join(","),
            self.ttl_secs.to_string(),
            self.broker_nonce.clone(),
        ]
    }

    /// The fields an approver is shown; never the broker nonce.
    pub fn shown(&self, pid: u32, start_time: u64) -> Value {
        json!({
            "app": self.app_name, "bundle_id": self.bundle_id, "pid": pid,
            "start_time": start_time, "tools": self.tools, "ttl_secs": self.ttl_secs,
        })
    }
}

/// A format character that can hide or reorder rendered text: U+200B–U+200F
/// (zero-width, LRM/RLM), U+2028–U+202E (separators, bidi embeddings),
/// U+2066–U+2069 (bidi isolates) and U+FEFF (BOM).
///
/// Test: `out_of_bounds_fields_are_refused_and_write_nothing_13963`.
pub fn spoofing_char(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Whether `action` would read as a rendered `computer_grant` block once
/// leading whitespace and [`spoofing_char`]s are skipped.
///
/// Test: `a_claude_request_cannot_copy_the_computer_render_prefix_13963`.
pub fn looks_rendered(action: &str) -> bool {
    action
        .trim_start_matches(|c: char| c.is_whitespace() || c.is_control() || spoofing_char(c))
        .starts_with(KIND)
}

/// The action text of a `computer_grant` request, rendered by the daemon.
///
/// Test: `the_action_text_is_rendered_from_every_field_13963`,
/// `action_hash_covers_all_fields_13963`.
pub fn render(grant: &ComputerGrant, pid: u32, start_time: u64) -> String {
    format!(
        "{RENDER_VERSION}\napp={}\nbundle={}\npid={pid}\nstart={start_time}\ntools={}\nttl={}",
        grant.app_name,
        grant.bundle_id,
        grant.tools.join(","),
        grant.ttl_secs
    )
}

/// Whether `[presence]` allows the computer-grant path.
///
/// Why: #13963 — the device path stays off until #13185 closes, and
/// WebAuthn without a secure origin is no proof.
/// What: `Err(`[`GATE_OFF`]`)` unless `computer_grants = true`; then
/// `Err(`[`GATE_NOT_HTTPS`]`)` unless `rp_origin` starts with `https://`.
/// Test: `the_gate_is_off_by_default_and_needs_https_13963`.
pub fn computer_gate(config: &PresenceConfig) -> Result<(), String> {
    if !config.computer_grants {
        return Err(GATE_OFF.to_owned());
    }
    match config.rp_origin.as_deref() {
        Some(origin) if origin.starts_with("https://") => Ok(()),
        _ => Err(GATE_NOT_HTTPS.to_owned()),
    }
}

/// One device approval of one `computer_grant` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The approved request.
    pub request_id: String,
    /// The target app process.
    pub pid: u32,
    /// Its start time, Unix seconds.
    pub start_time: u64,
    /// The approved fields.
    pub grant: ComputerGrant,
    /// The approving credential.
    pub credential_id: String,
    /// `device:<credential id>`.
    pub method: String,
    /// When it was approved, Unix seconds.
    pub approved_at: u64,
}

impl Approval {
    /// The approval as the taker receives it, sealed under `key`; the
    /// broker nonce is left out.
    pub fn sealed(&self, key: &GrantKey) -> Value {
        let tools = self.grant.tools.join(",");
        let fields = [
            self.request_id.as_str(),
            &self.pid.to_string(),
            &self.start_time.to_string(),
            &self.grant.app_name,
            &self.grant.bundle_id,
            &tools,
            &self.grant.ttl_secs.to_string(),
            &self.method,
            &self.approved_at.to_string(),
        ];
        json!({
            "kind": KIND, "request_id": self.request_id, "pid": self.pid,
            "start_time": self.start_time, "app": self.grant.app_name,
            "bundle_id": self.grant.bundle_id, "tools": self.grant.tools,
            "ttl_secs": self.grant.ttl_secs, "method": self.method,
            "approved_at": self.approved_at,
            "mac": key.seal(&sealed_message(APPROVAL_TAG, &fields)),
        })
    }
}

/// Why a take handed nothing out.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TakeError {
    /// The presence key could not be read.
    #[error("the presence key could not be read")]
    NoKey,
    /// No approval is held for the id (never approved, already taken, or
    /// the daemon restarted).
    #[error("no approval is held for this request")]
    NotApproved,
    /// The broker nonce differs; the approval stays held.
    #[error("the broker nonce does not match this request")]
    WrongNonce,
    /// The approval is past [`APPROVAL_TTL`] or dated after now.
    #[error("the approval expired")]
    Expired,
    /// The approving device is gone (revoked) or unusable.
    #[error("the approving device was refused: {0}")]
    Device(DeviceError),
    /// The target process is gone or its pid was reused.
    #[error("the approved process is gone or its pid was reused")]
    ProcessGone,
}

/// The daemon's in-memory approvals, one per request id; a restart drops
/// them all (fail-closed).
#[derive(Debug, Default)]
pub struct ComputerApprovals {
    held: Mutex<HashMap<String, Approval>>,
}

impl ComputerApprovals {
    /// An empty set: what a freshly started daemon holds.
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, approval: Approval, now: u64) {
        let mut held = self.lock();
        held.retain(|_, a| a.approved_at <= now && now - a.approved_at <= APPROVAL_TTL.as_secs());
        held.insert(approval.request_id.clone(), approval);
    }

    /// Hand out the approval for `request_id` once.
    ///
    /// Why: #13963 — one approval allows at most one grant.
    /// What: a missing key or a wrong `broker_nonce` refuses and leaves the
    /// approval held. Otherwise it is removed first, then refused unless it
    /// is within [`APPROVAL_TTL`], its device is still enrolled, and its
    /// process still runs with the approved start time.
    /// Test: `a_second_take_is_refused_13963`,
    /// `take_without_a_key_keeps_the_approval_13963`,
    /// `take_with_a_wrong_nonce_is_refused_and_keeps_the_approval_13963`,
    /// `take_after_revoke_is_refused_13963`.
    pub fn take(
        &self,
        env: &VerifyEnv<'_>,
        request_id: &str,
        broker_nonce: &str,
    ) -> Result<Approval, TakeError> {
        let key = (env.key)().ok_or(TakeError::NoKey)?;
        let approval = {
            let mut held = self.lock();
            let found = held.get(request_id).ok_or(TakeError::NotApproved)?;
            if digest(&found.grant.broker_nonce) != digest(broker_nonce) {
                return Err(TakeError::WrongNonce);
            }
            held.remove(request_id).ok_or(TakeError::NotApproved)?
        };
        if approval.approved_at > env.now || env.now - approval.approved_at > APPROVAL_TTL.as_secs()
        {
            return Err(TakeError::Expired);
        }
        presence_device::load(env.root, &key, &approval.credential_id)
            .map_err(TakeError::Device)?;
        if (env.start_time_of)(approval.pid) != Some(approval.start_time) {
            return Err(TakeError::ProcessGone);
        }
        Ok(approval)
    }

    /// Whether an approval is held for `request_id` (tests and status).
    pub fn holds(&self, request_id: &str) -> bool {
        self.lock().contains_key(request_id)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Approval>> {
        // A poisoned map still holds valid approvals; recovery keeps refusing.
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// SHA-256 of a nonce: compared instead of the nonce itself.
fn digest(nonce: &str) -> [u8; 32] {
    Sha256::digest(nonce.as_bytes()).into()
}

/// Turn `assertion` into a held approval of the `computer_grant` request it
/// names.
///
/// Why: #13963 — the hazard the plan names: `verify_and_grant` ends in
/// `presence::mint`, which would give the app pid Architect presence.
/// What: the same checks as `verify_and_grant`, in the same order, through
/// `verify_assertion` with [`Kind::ComputerGrant`]; then it records one
/// [`Approval`] in `approvals` instead of minting. Every refusal before the
/// claim leaves the request, the challenge and `approvals` unchanged.
/// Test: `a_valid_assertion_records_one_approval_and_no_grant_13963`,
/// `computer_verify_never_writes_an_architect_grant_13963`.
pub fn verify_computer(
    env: &VerifyEnv<'_>,
    ceremonies: &Ceremonies,
    verifier: &dyn AssertionVerifier,
    assertion: &Assertion,
    approvals: &ComputerApprovals,
) -> Result<Approval, VerifyError> {
    let checked = verify_assertion(env, ceremonies, verifier, assertion, Kind::ComputerGrant)?;
    let grant = checked
        .pending
        .computer
        .clone()
        .ok_or(VerifyError::WrongKind)?;
    let approval = Approval {
        request_id: checked.pending.id.clone(),
        pid: checked.pending.pid,
        start_time: checked.pending.start_time,
        grant,
        credential_id: checked.device.credential_id.clone(),
        method: checked.device.method(),
        approved_at: env.now,
    };
    approvals.insert(approval.clone(), env.now);
    drop(checked);
    Ok(approval)
}

#[cfg(test)]
#[path = "presence_computer_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "presence_computer_failopen_tests.rs"]
mod failopen_tests;
