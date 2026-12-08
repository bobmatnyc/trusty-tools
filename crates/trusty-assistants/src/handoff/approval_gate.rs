//! The presence gate in front of every `ta approve --yes` dispatch (#13004).
//!
//! Why: owner decision Djb — the assistant process itself asks for Touch ID
//! or the password, and a result other than Granted approves nothing. A
//! proof is sealed only after a Granted result, so no code path mints one
//! without the owner at this Mac.
//! What: [`PresenceGate::seal`] refuses an SSH session, shows the request key
//! and first line, asks the [`Authenticator`], then reads the key, draws a
//! nonce and seals a [`ApprovalProof`]. Each step's failure is a
//! [`GateError`] and nothing is sealed. Presence, key, nonce, environment
//! and clock are all seams, so no test prompts or touches the Keychain.
//! [`KeychainKeys`] reads (making on first use) the login Keychain item
//! [`KEYCHAIN_SERVICE`] / [`KEYCHAIN_ACCOUNT`]; off macOS it refuses.
//! Test: `super::tests::proof_tests` — the gate tests.

use std::ffi::OsString;

use thiserror::Error;
use trusty_common::presence_local::{Authenticator, PresenceOutcome, headless_reason};

use super::proof::{self, ApprovalProof, Claims, NonceSource, ProofError, ProofKey};

/// The Keychain service of the approval key.
pub const KEYCHAIN_SERVICE: &str = "trusty-assistants.architect-proxy";

/// The Keychain account of the approval key.
pub const KEYCHAIN_ACCOUNT: &str = "request-hmac-v1";

/// The longest first line the prompt shows, in characters.
const SHOWN_LINE_CHARS: usize = 120;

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
    /// `USER` is unset or empty, so the proof would name no owner.
    #[error("the owner's login name is unknown (USER is unset); nothing was approved")]
    NoOwner,
    /// The approval key could not be read or made.
    #[error("the approval key could not be read: {0}; nothing was approved")]
    Key(String),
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
        keychain::get()?
            .ok_or_else(|| GateError::Key("the new key did not persist".into()))
    }
}

/// The presence check, key, nonce, environment and clock one approval uses.
pub struct PresenceGate<'a> {
    pub presence: &'a (dyn Authenticator + Sync),
    pub keys: &'a (dyn KeySource + Sync),
    pub nonces: &'a (dyn NonceSource + Sync),
    /// Reads one environment variable (`SSH_*`, `USER`).
    pub env: &'a (dyn Fn(&str) -> Option<OsString> + Sync),
    /// Unix seconds now.
    pub clock: &'a (dyn Fn() -> i64 + Sync),
    /// Shows one line to the owner before the prompt.
    pub show: &'a (dyn Fn(&str) + Sync),
}

impl PresenceGate<'_> {
    /// Ask the owner to approve `request` under `key`, then seal its proof.
    ///
    /// Why: criteria 1 and 2 of #13004 — a proof exists only after Granted;
    /// SSH and every other presence result seal nothing.
    /// What, in order, stopping at the first failure: an SSH session is
    /// [`GateError::Ssh`]; an empty `USER` is [`GateError::NoOwner`]; shows
    /// `approve request `<key>`: <first line>` and asks the authenticator
    /// with the same text (`Declined` and `Unavailable` map to their
    /// variants); reads the key; draws a nonce; seals with `iat` from the
    /// clock. The body hashed is `request` verbatim.
    /// Test: `super::tests::proof_tests::a_granted_gate_shows_the_request_and_seals_a_verifiable_proof`,
    /// `super::tests::proof_tests::ssh_and_every_non_granted_result_seal_nothing`,
    /// `super::tests::proof_tests::a_key_or_nonce_failure_seals_nothing`,
    /// `super::tests::proof_tests::two_seals_of_one_request_differ`.
    pub fn seal(
        &self,
        assistant: &str,
        key: &str,
        request: &str,
    ) -> Result<ApprovalProof, GateError> {
        if let Some(why) = headless_reason(self.env) {
            return Err(GateError::Ssh(why.to_string()));
        }
        let sub = (self.env)("USER")
            .and_then(|v| v.into_string().ok())
            .filter(|v| !v.is_empty())
            .ok_or(GateError::NoOwner)?;
        let first: String = request
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(SHOWN_LINE_CHARS)
            .collect();
        let reason = format!("approve request `{key}`: {first}");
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
        Ok(proof::seal(&secret, claims, request)?)
    }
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
}
