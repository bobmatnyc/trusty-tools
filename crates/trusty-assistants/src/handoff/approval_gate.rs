//! The presence gate in front of every `ta approve --yes` dispatch (#13004).
//!
//! Why: owner decision Djb — the assistant process itself asks for Touch ID
//! or the password, and a result other than Granted approves nothing. A
//! proof is sealed only after a Granted result, so no code path mints one
//! without the owner at this Mac.
//! What: [`PresenceGate::seal`] refuses an SSH session, resolves the
//! approver from the process's uid, shows [`prompt_text`], asks the
//! [`Authenticator`], then reads the key, draws a nonce and seals a
//! [`ApprovalProof`]. Each step's failure is a [`GateError`] and nothing is
//! sealed. Presence, owner, key, nonce, environment and clock are all seams,
//! and [`account_name`] takes its passwd lookup as a seam, so no test
//! prompts, reads the account database or touches the Keychain.
//! [`KeychainKeys`] reads (making on first use) the login Keychain item
//! [`KEYCHAIN_SERVICE`] / [`KEYCHAIN_ACCOUNT`]; off macOS it refuses.
//! Test: `super::tests::proof_tests` — the gate tests.

use std::ffi::OsString;

use thiserror::Error;
use trusty_common::presence_local::{Authenticator, PresenceOutcome, headless_reason};

use super::proof::{self, ApprovalProof, Binding, Claims, NonceSource, ProofError, ProofKey};

/// The Keychain service of the approval key.
pub const KEYCHAIN_SERVICE: &str = "trusty-assistants.architect-proxy";

/// The Keychain account of the approval key.
pub const KEYCHAIN_ACCOUNT: &str = "request-hmac-v1";

/// The most request characters the prompt shows.
const SHOWN_LINE_CHARS: usize = 120;

/// The largest passwd buffer [`account_name`] tries, in bytes.
const MAX_PASSWD_BUF: usize = 1 << 20;

/// Why a gate sealed nothing. Every message ends "nothing was approved".
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GateError {
    /// The session runs over SSH; no one at this Mac can answer.
    #[error("presence refused: {0}; nothing was approved")]
    Ssh(String),
    /// No presence prompt can reach a user here (not macOS, no GUI).
    #[error("presence unavailable: {0}; nothing was approved")]
    Unavailable(String),
    /// The prompt was cancelled, failed or timed out.
    #[error("presence declined: {0}; nothing was approved")]
    Declined(String),
    /// The process's uid resolves to no account name, so the proof would
    /// name no owner.
    #[error("the approver's account could not be resolved: {0}; nothing was approved")]
    NoOwner(String),
    /// The approval key could not be read or made.
    #[error("the approval key could not be read: {0}; nothing was approved")]
    Key(String),
    /// The facts the prompt must name could not be read.
    #[error("the action could not be shown: {0}; nothing was approved")]
    Facts(String),
    /// The nonce or the seal failed.
    #[error("the approval proof could not be sealed: {0}; nothing was approved")]
    Seal(#[from] ProofError),
}

/// Where the approval key lives.
pub trait KeySource {
    /// The stored key, made and stored first when none exists.
    fn load_or_create(&self) -> Result<ProofKey, GateError>;
}

/// The login Keychain item [`KEYCHAIN_SERVICE`] / [`KEYCHAIN_ACCOUNT`].
#[derive(Debug, Clone, Copy, Default)]
pub struct KeychainKeys;

impl KeySource for KeychainKeys {
    fn load_or_create(&self) -> Result<ProofKey, GateError> {
        if let Some(key) = keychain::get()? {
            return Ok(key);
        }
        let fresh = ProofKey::from_bytes(proof::random_bytes()?);
        keychain::set(fresh.as_bytes())?;
        // Read back, so a key that did not land seals nothing.
        keychain::get()?.ok_or_else(|| GateError::Key("the new key did not persist".into()))
    }
}

impl KeychainKeys {
    /// The stored key, read without a dialog and never created (#13006).
    ///
    /// Why: `ta handoff verify` runs unattended for the Architect; it must
    /// not wait for a person, and a missing key means nothing was sealed.
    /// What: turns Keychain user interaction off for this process, then reads
    /// the item. No item is `Ok(None)`; a read that would need a dialog fails
    /// as `GateError::Key`. Off macOS it is always `GateError::Key`.
    /// Test: the command's key seam,
    /// `super::tests::verify_cmd_tests::a_missing_key_is_key_unavailable_and_creates_nothing`;
    /// the live read is a macOS manual check (#13006).
    pub fn read_without_prompt(&self) -> Result<Option<ProofKey>, GateError> {
        keychain::get_without_prompt()
    }
}

// #13004: named seam types (clippy::type_complexity at the test fakes).
/// The approver's account name, or why it is unknown ([`process_owner`]).
pub type OwnerLookup = dyn Fn() -> Result<String, String> + Sync;

/// Reads one environment variable.
pub type EnvLookup = dyn Fn(&str) -> Option<OsString> + Sync;

/// The presence check, owner, key, nonce, environment and clock one
/// approval uses.
pub struct PresenceGate<'a> {
    pub presence: &'a (dyn Authenticator + Sync),
    /// The approver's account name, or why it is unknown ([`process_owner`]).
    pub owner: &'a OwnerLookup,
    pub keys: &'a (dyn KeySource + Sync),
    pub nonces: &'a (dyn NonceSource + Sync),
    /// Reads one environment variable (`SSH_*`).
    pub env: &'a EnvLookup,
    /// Unix seconds now.
    pub clock: &'a (dyn Fn() -> i64 + Sync),
    /// Shows one line to the owner before the prompt.
    pub show: &'a (dyn Fn(&str) + Sync),
}

impl PresenceGate<'_> {
    /// Ask the owner to approve `request` under `key`, then seal the proof
    /// of the call `binding` describes.
    ///
    /// Why: criteria 1 and 2 of #13004 — a proof exists only after Granted;
    /// SSH and every other presence result seal nothing. #13006: the proof
    /// covers the exact text dispatched (`binding.text`), not the request.
    /// What, in order, stopping at the first failure: an SSH session is
    /// [`GateError::Ssh`]; an owner that does not resolve, or resolves empty,
    /// is [`GateError::NoOwner`]; a key or text [`proof::check_sealable`]
    /// refuses is [`GateError::Seal`], before any prompt; shows
    /// [`prompt_text`] for `request` and asks the authenticator with the same
    /// text (`Declined` and `Unavailable` map to their variants); reads the
    /// key; draws a nonce; seals with `iat` from the clock.
    /// Test: `super::tests::proof_tests::a_granted_gate_shows_the_request_and_seals_a_verifiable_proof`,
    /// `super::tests::proof_tests::ssh_and_every_non_granted_result_seal_nothing`,
    /// `super::tests::proof_tests::a_key_or_nonce_failure_seals_nothing`,
    /// `super::tests::proof_tests::the_approver_is_the_process_account_not_user`,
    /// `super::tests::proof_tests::two_seals_of_one_request_differ`,
    /// `super::tests::proof_v2_tests::a_key_outside_printable_ascii_is_never_sealed`.
    pub fn seal(
        &self,
        assistant: &str,
        key: &str,
        request: &str,
        binding: Binding<'_>,
    ) -> Result<ApprovalProof, GateError> {
        if let Some(why) = headless_reason(self.env) {
            return Err(GateError::Ssh(why.to_string()));
        }
        // #13004: the approver is the process's account, never `USER`.
        let sub = (self.owner)().map_err(GateError::NoOwner)?;
        if sub.is_empty() {
            return Err(GateError::NoOwner("the account name is empty".into()));
        }
        // #13006: never ask the owner to approve what cannot be sealed.
        proof::check_sealable(key, &binding)?;
        let reason = prompt_text(key, request);
        (self.show)(&reason);
        match self.presence.authenticate(&reason) {
            PresenceOutcome::Granted => {}
            PresenceOutcome::Declined(why) => return Err(GateError::Declined(why)),
            PresenceOutcome::Unavailable(why) => return Err(GateError::Unavailable(why)),
        }
        let secret = self.keys.load_or_create()?;
        let nonce = self.nonces.fresh()?;
        let claims = Claims {
            sub: &sub,
            assistant,
            key,
            iat: (self.clock)(),
            nonce: &nonce,
        };
        Ok(proof::seal(&secret, claims, binding)?)
    }
}

/// The one text shown on stderr and in the presence dialog for `request`.
///
/// Why: #13004 — the owner approves what this text says, so the request must
/// not redraw the terminal, hide behind a blank line, or lose its tail
/// without saying so.
/// What: ``approve request `<key>`: <line>``. `<line>` is the first line of
/// `request` holding non-whitespace, trimmed, with every character
/// `needs_escape` names written as an escape (`\t`, `\r`, `\u{1b}`), and
/// cut on a character boundary at `SHOWN_LINE_CHARS`. When the line was
/// cut, or other non-blank lines follow, a `[NOT ALL SHOWN: ...]` suffix
/// counts the characters and lines left out. A blank request shows
/// `(the request is blank)`. The key is escaped the same way. A line made
/// only of characters that render as nothing still counts as the first line
/// with content: it shows as its escapes, and later lines are counted.
/// Test: `super::tests::proof_tests::the_prompt_escapes_every_control_and_bidi_character`,
/// `super::tests::proof_tests::the_prompt_escapes_every_default_ignorable_class`,
/// `super::tests::proof_tests::hidden_tag_characters_never_show_as_the_visible_text_alone`,
/// `super::tests::proof_tests::an_invisible_first_line_shows_as_escapes_and_counts_the_rest`,
/// `super::tests::proof_tests::a_blank_first_line_shows_the_first_line_with_content`,
/// `super::tests::proof_tests::a_long_or_multi_line_request_says_what_is_not_shown`.
pub fn prompt_text(key: &str, request: &str) -> String {
    let mut content = request.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = content.next();
    let more_lines = content.count();
    // #13006: not `shown`, which would shadow the function of that name.
    let mut head = String::new();
    let (mut width, mut cut) = (0usize, 0usize);
    for c in first.unwrap_or_default().chars() {
        let piece = visible(c);
        let len = piece.chars().count();
        if cut == 0 && width + len <= SHOWN_LINE_CHARS {
            head.push_str(&piece);
            width += len;
        } else {
            cut += 1;
        }
    }
    if first.is_none() {
        head.push_str("(the request is blank)");
    }
    let mut missing = Vec::new();
    if cut > 0 {
        missing.push(format!("{cut} more character{} on this line", plural(cut)));
    }
    if more_lines > 0 {
        missing.push(format!("{more_lines} more line{}", plural(more_lines)));
    }
    let key = shown(key);
    let mut text = format!("approve request `{key}`: {head}");
    if !missing.is_empty() {
        text.push_str(&format!(" [NOT ALL SHOWN: {}]", missing.join(", ")));
    }
    text
}

/// `text` as shown to the owner on a terminal: every character
/// [`needs_escape`] names, and tab, CR and LF, written as an escape.
///
/// Why: #13006 — every owner-facing print of a proposal key or task uses the
/// prompt's escaping, so no print can hide or reorder text on the terminal.
/// What: display only; callers keep the raw bytes for sealing, dispatch,
/// storage and comparison.
/// Test: `super::tests::approval_tests::a_replayed_notice_escapes_a_bidi_key`,
/// `super::tests::approval_tests::the_review_escapes_control_characters_in_the_task`.
pub fn shown(text: &str) -> String {
    text.chars().map(visible).collect()
}

/// `c` as shown: itself, or an escape when [`needs_escape`] names it.
fn visible(c: char) -> String {
    match c {
        '\t' => "\\t".to_string(),
        '\r' => "\\r".to_string(),
        '\n' => "\\n".to_string(),
        c if needs_escape(c) => c.escape_unicode().to_string(),
        c => c.to_string(),
    }
}

/// C0 and C1 controls and DEL, the line and paragraph separators, the
/// interlinear annotation controls, and every [`is_default_ignorable`]
/// character (bidirectional controls, zero-width characters, tags and the
/// rest that render as nothing).
pub(crate) fn needs_escape(c: char) -> bool {
    // #13004: anything that renders as nothing would hide text from the owner.
    c.is_control()
        || matches!(c, '\u{2028}'..='\u{2029}' | '\u{FFF9}'..='\u{FFFB}')
        || is_default_ignorable(c)
}

/// The Unicode property Default_Ignorable_Code_Point.
fn is_default_ignorable(c: char) -> bool {
    // Unicode 15.1 DerivedCoreProperties.txt, Default_Ignorable_Code_Point.
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// `"s"` unless `n` is 1.
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The account name of this process's effective uid.
///
/// Why: #13004 — `USER` is whatever the caller set, so a proof naming it
/// names whoever the caller chose; the uid is what the kernel says runs `ta`.
/// What: `geteuid`, then [`account_name`] over the system's `getpwuid_r`.
/// Test: `super::tests::proof_tests::account_name_fails_closed_on_every_lookup_failure`
/// covers the lookup arms; no test calls the system lookup, so none depends
/// on the host's account database (#13004).
pub fn process_owner() -> Result<String, String> {
    // SAFETY: geteuid(2) takes no arguments, touches no memory and cannot fail.
    let uid = unsafe { libc::geteuid() };
    account_name(uid, &system_passwd)
}

/// One passwd lookup's answer, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswdAnswer {
    /// The lookup returned this nonzero error code (`ERANGE`: buffer too small).
    Code(i32),
    /// The lookup succeeded and found no entry for the uid.
    NoEntry,
    /// The entry's account name bytes, without the NUL.
    Name(Vec<u8>),
}

/// The account name for `uid`, from `lookup(uid, buffer_len)`.
///
/// Why: #13004 — every failure must name no owner, and each failure arm must
/// be testable without the host's account database.
/// What: asks with a 1024-byte buffer, doubling it on `ERANGE` up to
/// `MAX_PASSWD_BUF`. Any other error code, `ERANGE` at the cap, no entry, or
/// a name that is not UTF-8 is an `Err` naming the uid.
/// Test: `super::tests::proof_tests::account_name_fails_closed_on_every_lookup_failure`.
pub fn account_name(
    uid: libc::uid_t,
    lookup: &dyn Fn(libc::uid_t, usize) -> PasswdAnswer,
) -> Result<String, String> {
    let mut len = 1024;
    loop {
        match lookup(uid, len) {
            PasswdAnswer::Code(libc::ERANGE) if len < MAX_PASSWD_BUF => len *= 2,
            PasswdAnswer::Code(rc) => {
                let why = std::io::Error::from_raw_os_error(rc);
                return Err(format!("uid {uid}: {why}"));
            }
            PasswdAnswer::NoEntry => return Err(format!("uid {uid} has no account")),
            PasswdAnswer::Name(bytes) => {
                return String::from_utf8(bytes)
                    .map_err(|_| format!("uid {uid}: the account name is not UTF-8"));
            }
        }
    }
}

/// The system passwd database's answer for `uid`, through `getpwuid_r` with
/// a `len`-byte buffer.
fn system_passwd(uid: libc::uid_t, len: usize) -> PasswdAnswer {
    let mut buf: Vec<libc::c_char> = vec![0; len];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `entry` is writable storage for one `passwd`, `buf` is
    // `buf.len()` writable bytes, and `found` is a writable pointer slot;
    // all three outlive the call.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 {
        return PasswdAnswer::Code(rc);
    }
    if found.is_null() {
        return PasswdAnswer::NoEntry;
    }
    // SAFETY: a zero return with a non-null `found` means `found` points at
    // the filled-in `entry`, whose `pw_name` is a NUL-terminated string
    // inside `buf`; both are alive and unmodified for this borrow.
    let name = unsafe { std::ffi::CStr::from_ptr((*found).pw_name) };
    PasswdAnswer::Name(name.to_bytes().to_vec())
}

// #13004: the only macOS-only code of the proof path.
#[cfg(target_os = "macos")]
mod keychain {
    use super::{GateError, KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE, ProofKey};

    fn entry() -> Result<keyring::Entry, GateError> {
        keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .map_err(|e| GateError::Key(e.to_string()))
    }

    /// The stored key; `None` when there is no item.
    pub(super) fn get() -> Result<Option<ProofKey>, GateError> {
        match entry()?.get_secret() {
            Ok(bytes) => ProofKey::from_slice(&bytes)
                .map(Some)
                .ok_or_else(|| GateError::Key("the stored key is not 32 bytes".into())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(GateError::Key(e.to_string())),
        }
    }

    /// Store `bytes` as the key item.
    pub(super) fn set(bytes: &[u8]) -> Result<(), GateError> {
        entry()?
            .set_secret(bytes)
            .map_err(|e| GateError::Key(e.to_string()))
    }

    // #13006: Security.framework is already linked through keyring's
    // apple-native backend; this declares the one call it does not expose.
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainSetUserInteractionAllowed(state: u8) -> i32;
    }

    /// [`get`] with Keychain user interaction off for this process, so a
    /// read that needs a dialog fails (`errSecInteractionNotAllowed`).
    pub(super) fn get_without_prompt() -> Result<Option<ProofKey>, GateError> {
        // SAFETY: takes one `Boolean` by value and touches no caller memory.
        let rc = unsafe { SecKeychainSetUserInteractionAllowed(0) };
        if rc != 0 {
            return Err(GateError::Key(format!(
                "Keychain interaction could not be turned off (OSStatus {rc})"
            )));
        }
        get()
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    use super::{GateError, ProofKey};

    const NONE: &str = "this platform has no login Keychain";

    pub(super) fn get() -> Result<Option<ProofKey>, GateError> {
        Err(GateError::Key(NONE.into()))
    }

    pub(super) fn set(_: &[u8]) -> Result<(), GateError> {
        Err(GateError::Key(NONE.into()))
    }

    pub(super) fn get_without_prompt() -> Result<Option<ProofKey>, GateError> {
        get()
    }
}
