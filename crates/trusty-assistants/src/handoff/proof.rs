//! The approval proof `ta approve --yes` seals (#13004, Df0 slice D1).
//!
//! Why: the Architect treats a message from `ta approve` as information,
//! because any local process can send the same text. A proof sealed with a
//! Keychain-held key, only after the owner passed the presence check, lets a
//! later checker (slice D2) tell an owner-approved request from a copy.
//! What: platform-neutral; no prompt and no Keychain here.
//! - [`ApprovalProof`] — the sealed fields and the HMAC-SHA256 `seal`.
//! - [`seal`] — builds a tier-0 proof for one request body, `exp` set
//!   [`PROOF_LIFETIME_SECS`] after `iat`.
//! - [`verify`] — checks the seal (constant time), the body hash, the
//!   audience, the version, the lifetime, expiry and future `iat`.
//! - [`ProofKey`] / [`Nonce`] — 256-bit secrets whose `Debug` prints nothing.
//! - [`NonceSource`] / [`UrandomNonces`] — the nonce seam.
//!
//! Canonical encoding (what the seal covers): the line
//! `trusty-assistants.approval-proof`, then one line per field in the order
//! `v aud sub assistant key iat exp nonce tier method body_sha256`, each
//! written `<name>=<byte length>:<value>` and ended by `\n`. The length
//! prefix makes the encoding unambiguous whatever a value holds.
//! Test: `super::tests::proof_tests` — the whole module.

use std::fmt;
use std::io::Read as _;

use hmac::{Hmac, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Proof format version written by this build.
pub const PROOF_VERSION: u32 = 1;

/// The one audience a proof names.
pub const AUDIENCE: &str = "architect";

/// How long a proof is valid after `iat`: 10 minutes.
pub const PROOF_LIFETIME_SECS: i64 = 600;

/// How far `iat` may sit ahead of the checker's clock before it is refused.
pub const MAX_CLOCK_SKEW_SECS: i64 = 30;

/// The only tier D1 emits: questions, status, briefs and routing.
pub const TIER_0: u8 = 0;

/// The presence method of a local Touch ID or password check.
pub const METHOD_LOCAL: &str = "local";

/// Nonce length in bytes (256 bits).
pub const NONCE_LEN: usize = 32;

/// HMAC key length in bytes (256 bits).
pub const KEY_LEN: usize = 32;

/// The first line of the canonical encoding; separates this MAC's domain.
const DOMAIN: &str = "trusty-assistants.approval-proof";

/// One sealed approval. Carried on the approvals ledger's `decided` line.
/// `Debug` omits `nonce` and `seal`.
/// Test: `super::tests::proof_tests::a_sealed_proof_verifies_and_each_changed_field_fails`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProof {
    pub v: u32,
    pub aud: String,
    /// The owner's login name.
    pub sub: String,
    /// The assistant instance id.
    pub assistant: String,
    /// The proposal key.
    pub key: String,
    /// Issue time, Unix seconds.
    pub iat: i64,
    /// `iat` plus [`PROOF_LIFETIME_SECS`].
    pub exp: i64,
    /// Lower-case hex of [`NONCE_LEN`] random bytes.
    pub nonce: String,
    pub tier: u8,
    pub method: String,
    /// Lower-case hex SHA-256 of the request body.
    pub body_sha256: String,
    /// Lower-case hex HMAC-SHA256 of the canonical encoding.
    pub seal: String,
}

impl fmt::Debug for ApprovalProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalProof")
            .field("v", &self.v)
            .field("aud", &self.aud)
            .field("assistant", &self.assistant)
            .field("key", &self.key)
            .field("iat", &self.iat)
            .field("exp", &self.exp)
            .field("tier", &self.tier)
            .finish_non_exhaustive()
    }
}

/// A 256-bit HMAC key. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct ProofKey([u8; KEY_LEN]);

impl fmt::Debug for ProofKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProofKey(..)")
    }
}

impl ProofKey {
    /// A key holding `bytes`.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// A key from stored bytes; `None` unless exactly [`KEY_LEN`] long.
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        <[u8; KEY_LEN]>::try_from(bytes).ok().map(Self)
    }

    /// The raw bytes, for storing a new key.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

/// [`NONCE_LEN`] random bytes. `Debug` never prints them.
#[derive(Clone, PartialEq, Eq)]
pub struct Nonce([u8; NONCE_LEN]);

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Nonce(..)")
    }
}

impl Nonce {
    /// A nonce holding `bytes`.
    pub fn from_bytes(bytes: [u8; NONCE_LEN]) -> Self {
        Self(bytes)
    }
}

/// Why a proof could not be made.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProofError {
    /// No random bytes could be read.
    #[error("no random bytes: {0}")]
    Random(String),
    /// The HMAC could not be keyed.
    #[error("the HMAC could not be keyed: {0}")]
    Seal(String),
}

/// Why a proof failed [`verify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum VerifyError {
    #[error("the seal does not match the proof")]
    BadSeal,
    #[error("the proof was sealed for a different request body")]
    BodyMismatch,
    #[error("the proof names another audience")]
    WrongAudience,
    #[error("the proof version is not supported")]
    UnsupportedVersion,
    #[error("the proof's lifetime is not the fixed lifetime")]
    BadLifetime,
    #[error("the proof has expired")]
    Expired,
    #[error("the proof was issued in the future")]
    IssuedInFuture,
}

/// The source of fresh nonces.
pub trait NonceSource {
    /// A fresh random nonce.
    fn fresh(&self) -> Result<Nonce, ProofError>;
}

/// Nonces from the operating system's CSPRNG (`/dev/urandom`).
#[derive(Debug, Clone, Copy, Default)]
pub struct UrandomNonces;

impl NonceSource for UrandomNonces {
    fn fresh(&self) -> Result<Nonce, ProofError> {
        random_bytes().map(Nonce)
    }
}

/// `N` bytes from `/dev/urandom`.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], ProofError> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| ProofError::Random(e.to_string()))?;
    Ok(bytes)
}

/// Lower-case hex SHA-256 of `body`.
pub fn body_sha256(body: &str) -> String {
    format!("{:x}", Sha256::digest(body.as_bytes()))
}

/// What the caller supplies to [`seal`]; the rest is fixed or derived.
#[derive(Debug, Clone, Copy)]
pub struct Claims<'a> {
    pub sub: &'a str,
    pub assistant: &'a str,
    pub key: &'a str,
    /// Issue time, Unix seconds.
    pub iat: i64,
    pub nonce: &'a Nonce,
}

/// Seal a tier-0, `local` proof for `body`.
///
/// Why: criterion 1 of #13004 — the proof binds the owner, the assistant,
/// the request key and body, and a fresh nonce, under the Keychain key.
/// What: `aud` is [`AUDIENCE`], `v` is [`PROOF_VERSION`], `exp` is `iat` plus
/// [`PROOF_LIFETIME_SECS`]; `seal` is the HMAC-SHA256 of the canonical
/// encoding (module docs). Postcondition: `verify(key, &proof, body, iat)`
/// is `Ok`.
/// Test: `super::tests::proof_tests::a_sealed_proof_verifies_and_each_changed_field_fails`,
/// `super::tests::proof_tests::every_proof_expires_one_fixed_lifetime_after_issue`.
pub fn seal(key: &ProofKey, claims: Claims<'_>, body: &str) -> Result<ApprovalProof, ProofError> {
    let mut proof = ApprovalProof {
        v: PROOF_VERSION,
        aud: AUDIENCE.to_string(),
        sub: claims.sub.to_string(),
        assistant: claims.assistant.to_string(),
        key: claims.key.to_string(),
        iat: claims.iat,
        exp: claims.iat.saturating_add(PROOF_LIFETIME_SECS),
        nonce: hex(&claims.nonce.0),
        tier: TIER_0,
        method: METHOD_LOCAL.to_string(),
        body_sha256: body_sha256(body),
        seal: String::new(),
    };
    let mac = mac(key, &canonical(&proof))?;
    proof.seal = hex(&mac.finalize().into_bytes());
    Ok(proof)
}

/// Check `proof` against `key`, the request `body` and the clock `now`.
///
/// Why: criteria 1, 3 and 4 of #13004 — any changed field or body, an expired
/// proof and one issued too far ahead must all fail.
/// What: the seal first, compared in constant time; then the body hash, the
/// audience, the version and `exp - iat == PROOF_LIFETIME_SECS`; then
/// `now >= exp` is [`VerifyError::Expired`] and
/// `iat > now + MAX_CLOCK_SKEW_SECS` is [`VerifyError::IssuedInFuture`].
/// Remembering seen nonces is the checker's job (slice D2), not this one's.
/// Test: `super::tests::proof_tests::a_sealed_proof_verifies_and_each_changed_field_fails`,
/// `super::tests::proof_tests::a_proof_at_exp_is_rejected`,
/// `super::tests::proof_tests::a_proof_issued_beyond_the_skew_is_rejected`,
/// `super::tests::proof_tests::a_proof_moved_to_another_request_fails`.
pub fn verify(
    key: &ProofKey,
    proof: &ApprovalProof,
    body: &str,
    now: i64,
) -> Result<(), VerifyError> {
    let Some(tag) = unhex(&proof.seal) else {
        return Err(VerifyError::BadSeal);
    };
    let Ok(mac) = mac(key, &canonical(proof)) else {
        return Err(VerifyError::BadSeal);
    };
    mac.verify_slice(&tag).map_err(|_| VerifyError::BadSeal)?;
    if proof.body_sha256 != body_sha256(body) {
        return Err(VerifyError::BodyMismatch);
    }
    if proof.aud != AUDIENCE {
        return Err(VerifyError::WrongAudience);
    }
    if proof.v != PROOF_VERSION {
        return Err(VerifyError::UnsupportedVersion);
    }
    if proof.exp.checked_sub(proof.iat) != Some(PROOF_LIFETIME_SECS) {
        return Err(VerifyError::BadLifetime);
    }
    if now >= proof.exp {
        return Err(VerifyError::Expired);
    }
    if proof.iat > now.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return Err(VerifyError::IssuedInFuture);
    }
    Ok(())
}

/// The canonical encoding the seal covers (module docs).
fn canonical(p: &ApprovalProof) -> Vec<u8> {
    let fields: [(&str, String); 11] = [
        ("v", p.v.to_string()),
        ("aud", p.aud.clone()),
        ("sub", p.sub.clone()),
        ("assistant", p.assistant.clone()),
        ("key", p.key.clone()),
        ("iat", p.iat.to_string()),
        ("exp", p.exp.to_string()),
        ("nonce", p.nonce.clone()),
        ("tier", p.tier.to_string()),
        ("method", p.method.clone()),
        ("body_sha256", p.body_sha256.clone()),
    ];
    let mut out = format!("{DOMAIN}\n").into_bytes();
    for (name, value) in fields {
        out.extend_from_slice(format!("{name}={}:", value.len()).as_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

fn mac(key: &ProofKey, message: &[u8]) -> Result<Hmac<Sha256>, ProofError> {
    let mut mac = <Hmac<Sha256> as hmac::Mac>::new_from_slice(&key.0)
        .map_err(|e| ProofError::Seal(e.to_string()))?;
    mac.update(message);
    Ok(mac)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Lower-case hex to bytes; `None` for odd length or any character outside
/// `0-9a-f`, so each byte string has exactly one accepted spelling.
fn unhex(text: &str) -> Option<Vec<u8>> {
    fn nibble(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    }
    // #13004: `as_chunks` (clippy::chunks_exact_to_as_chunks); a remainder
    // means an odd length.
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[hi, lo]| Some((nibble(hi)? << 4) | nibble(lo)?))
        .collect()
}
