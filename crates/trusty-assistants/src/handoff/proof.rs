//! The approval proof `ta approve --yes` seals (#13004 D1, #13006 D2).
//!
//! Why: the Architect treats a message from `ta approve` as information,
//! because any local process can send the same text. A proof sealed with a
//! Keychain-held key, only after the owner passed the presence check, and
//! sent with the message, lets the receiver tell an owner-approved request
//! from a copy.
//! What: platform-neutral; no prompt and no Keychain here.
//! - [`ApprovalProof`] — the sealed fields and the HMAC-SHA256 `seal`;
//!   [`ApprovalProof::to_wire`] is the compact JSON `architect_send` carries.
//! - [`Binding`] — what the proof binds besides the claims: the audience and
//!   the exact `sender`, `kind`, `urgent` and `text` of the call.
//! - [`seal`] — builds a tier-0 proof, `exp` set [`PROOF_LIFETIME_SECS`]
//!   after `iat`, and refuses what [`check_sealable`] refuses.
//! - [`verify`] — this crate's own check of a proof against a binding.
//! - [`ProofKey`] / [`Nonce`] — 256-bit secrets whose `Debug` prints nothing.
//! - [`NonceSource`] / [`UrandomNonces`] — the nonce seam.
//!
//! Canonical encoding (what the seal covers, proof v2): the line
//! `trusty-assistants.approval-proof`, then one line per field in the order
//! `v aud sub assistant key iat exp nonce tier method sender kind urgent
//! body_sha256`, each written `<name>=<byte length>:<value>` and ended by
//! `\n`; numbers in decimal. The length prefix makes the encoding unambiguous
//! whatever a value holds.
//! Test: `super::tests::proof_tests`, `super::tests::proof_v2_tests`.

use std::fmt;
use std::io::Read as _;

use hmac::{Hmac, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::architect::ArchitectEnvelope;

/// Proof format version written by this build.
// #13006: v2 binds sender, kind and urgent, and travels with the message.
pub const PROOF_VERSION: u32 = 2;

/// The Architect's audience; a tm or tc proof names its own target.
pub const AUDIENCE: &str = "architect";

/// How long a proof is valid after `iat`: 2 minutes.
// #13006: 120 s, agreed with the verifying side (D1 had 600).
pub const PROOF_LIFETIME_SECS: i64 = 120;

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

/// The largest serialized proof, in bytes; a larger one is refused.
pub const MAX_PROOF_BYTES: usize = 1024;

/// The longest proposal key a proof may name, in bytes.
pub const MAX_PROOF_KEY_BYTES: usize = 128;

/// The first line of the canonical encoding; separates this MAC's domain.
const DOMAIN: &str = "trusty-assistants.approval-proof";

/// One sealed approval. Sent as the `proof` argument of `architect_send`,
/// and copied onto the approvals ledger's `decided` line as an audit record.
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
    // #13006: `default` only so a D1-era audit line still parses; `verify`
    // refuses such a proof by its version.
    /// The `sender` argument of the call.
    #[serde(default)]
    pub sender: String,
    /// The `kind` argument of the call; empty where the call has none.
    #[serde(default)]
    pub kind: String,
    /// The `urgent` argument: 1 when set, else 0.
    #[serde(default)]
    pub urgent: u8,
    /// Lower-case hex SHA-256 of the text sent.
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
            .field("sender", &self.sender)
            .field("kind", &self.kind)
            .field("urgent", &self.urgent)
            .finish_non_exhaustive()
    }
}

impl ApprovalProof {
    /// The compact JSON the `proof` argument carries.
    ///
    /// Why: #13006 — the receiver takes at most [`MAX_PROOF_BYTES`]; a longer
    /// proof is refused, never cut.
    /// What: `serde_json` compact form, every field once; over the limit is
    /// [`ProofError::TooLarge`].
    /// Test: `super::tests::proof_v2_tests::the_wire_form_is_the_compact_proof`,
    /// `super::tests::proof_v2_tests::a_proof_over_1024_bytes_is_never_sent`.
    pub fn to_wire(&self) -> Result<String, ProofError> {
        let wire = serde_json::to_string(self).map_err(|e| ProofError::Encode(e.to_string()))?;
        if wire.len() > MAX_PROOF_BYTES {
            return Err(ProofError::TooLarge(wire.len()));
        }
        Ok(wire)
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
    /// #13006: an Architect proof's key is not 1 to 128 bytes of printable
    /// ASCII without space.
    #[error("the proposal key cannot be sealed: {0}")]
    BadKey(String),
    /// #13006: the text breaks the key-line rule ([`check_key_line`]).
    #[error("the message does not name its key where the receiver reads it: {0}")]
    KeyLine(String),
    /// #13006: the Architect would refuse the text.
    #[error("the message cannot be sent: {0}")]
    Text(String),
    /// #13006: the serialized proof is longer than [`MAX_PROOF_BYTES`].
    #[error("the proof is {0} bytes; at most {MAX_PROOF_BYTES} may be sent")]
    TooLarge(usize),
    /// #13006: the proof could not be serialized.
    #[error("the proof could not be encoded: {0}")]
    Encode(String),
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
    /// #13006: `sender`, `kind` or `urgent` differs from the call's.
    #[error("the proof was sealed for another sender, kind or urgency")]
    BindingMismatch,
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

/// What the caller supplies to [`seal`] about the approval.
#[derive(Debug, Clone, Copy)]
pub struct Claims<'a> {
    pub sub: &'a str,
    pub assistant: &'a str,
    pub key: &'a str,
    /// Issue time, Unix seconds.
    pub iat: i64,
    pub nonce: &'a Nonce,
}

/// What a proof binds about the call that carries it (#13006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding<'a> {
    /// The target: [`AUDIENCE`] for the Architect, else `tm` or `tc`.
    pub aud: &'a str,
    /// The call's `sender` argument.
    pub sender: &'a str,
    /// The call's `kind` argument; empty where the call has none.
    pub kind: &'a str,
    /// The call's `urgent` argument; absent is `false`.
    pub urgent: bool,
    /// The exact text handed to the client, envelope included.
    pub text: &'a str,
}

/// Whether `key` and `binding` may be sealed at all.
///
/// Why: #13006 — the receiver reads the key from the text and caps the proof
/// size, so a proof it can never accept must not be sealed or sent.
/// What: only for the [`AUDIENCE`] target: the key is 1 to
/// [`MAX_PROOF_KEY_BYTES`] bytes of 0x21 to 0x7E, and the text passes the
/// Architect's own limits ([`ArchitectEnvelope::refusal`]) and
/// [`check_key_line`]. tm and tc have no verifier, so any key
/// `validate_key` accepts is sealable for them.
/// Test: `super::tests::proof_v2_tests::a_key_outside_printable_ascii_is_never_sealed`,
/// `super::tests::proof_v2_tests::a_text_breaking_the_key_line_rule_is_never_sealed`,
/// `super::tests::approval_tests::a_key_with_a_space_is_approved_and_dispatched_for_tm`.
pub fn check_sealable(key: &str, binding: &Binding<'_>) -> Result<(), ProofError> {
    // #13006: the key rule is the Architect verifier's; tm and tc keep the
    // keys `validate_key` accepted at 5b701e81e4.
    if binding.aud != AUDIENCE {
        return Ok(());
    }
    let printable = key.bytes().all(|b| (0x21..=0x7e).contains(&b));
    if key.is_empty() || key.len() > MAX_PROOF_KEY_BYTES || !printable {
        return Err(ProofError::BadKey(format!(
            "it must be 1 to {MAX_PROOF_KEY_BYTES} bytes of printable ASCII without space"
        )));
    }
    if let Some(reason) = ArchitectEnvelope::refusal(binding.text) {
        return Err(ProofError::Text(reason));
    }
    check_key_line(binding.text, key)
}

/// The key-line rule the receiver checks (#13006).
///
/// What: split `text` on LF; the first line starting `key: ` must equal
/// `key: <key>` byte for byte and come before the first line equal to
/// `request:`. A text with no such key line, or no `request:` line, fails.
/// Test: `super::tests::proof_v2_tests::a_text_breaking_the_key_line_rule_is_never_sealed`.
pub fn check_key_line(text: &str, key: &str) -> Result<(), ProofError> {
    let lines: Vec<&str> = text.split('\n').collect();
    let key_at = lines.iter().position(|l| l.starts_with("key: "));
    let request_at = lines.iter().position(|l| *l == "request:");
    match (key_at, request_at) {
        (Some(k), Some(r)) if k < r && lines[k].strip_prefix("key: ") == Some(key) => Ok(()),
        (Some(_), Some(_)) => Err(ProofError::KeyLine(
            "the first `key: ` line does not name this key before `request:`".into(),
        )),
        _ => Err(ProofError::KeyLine(
            "no `key: ` line, or no `request:` line".into(),
        )),
    }
}

/// Seal a tier-0, `local` proof for one call.
///
/// Why: #13006 — the proof binds the owner, the assistant, the request key,
/// the target and the exact bytes dispatched, under the Keychain key, so a
/// proof moved to another text, target, sender, kind or urgency fails.
/// What: refuses what [`check_sealable`] refuses; `v` is [`PROOF_VERSION`],
/// `aud`, `sender`, `kind` and `urgent` come from `binding`, `body_sha256`
/// hashes `binding.text` verbatim, `exp` is `iat` plus
/// [`PROOF_LIFETIME_SECS`]; `seal` is the HMAC-SHA256 of the canonical
/// encoding (module docs). A proof whose wire form is over
/// [`MAX_PROOF_BYTES`] is [`ProofError::TooLarge`]. Postcondition:
/// `verify(key, &proof, binding, iat)` is `Ok`.
/// Test: `super::tests::proof_v2_tests::the_published_vector_seals_byte_for_byte`,
/// `super::tests::proof_tests::a_sealed_proof_verifies_and_each_changed_field_fails`,
/// `super::tests::proof_tests::every_proof_expires_one_fixed_lifetime_after_issue`.
pub fn seal(
    key: &ProofKey,
    claims: Claims<'_>,
    binding: Binding<'_>,
) -> Result<ApprovalProof, ProofError> {
    check_sealable(claims.key, &binding)?;
    let mut proof = ApprovalProof {
        v: PROOF_VERSION,
        aud: binding.aud.to_string(),
        sub: claims.sub.to_string(),
        assistant: claims.assistant.to_string(),
        key: claims.key.to_string(),
        iat: claims.iat,
        exp: claims.iat.saturating_add(PROOF_LIFETIME_SECS),
        nonce: hex(&claims.nonce.0),
        tier: TIER_0,
        method: METHOD_LOCAL.to_string(),
        sender: binding.sender.to_string(),
        kind: binding.kind.to_string(),
        urgent: u8::from(binding.urgent),
        body_sha256: body_sha256(binding.text),
        seal: String::new(),
    };
    let mac = mac(key, &canonical(&proof))?;
    proof.seal = hex(&mac.finalize().into_bytes());
    // #13006: refused here, not cut later, when it is too large to send.
    proof.to_wire()?;
    Ok(proof)
}

/// Check `proof` against `key`, the call's `binding` and the clock `now`.
///
/// Why: #13006 — this crate's own statement of what the receiver checks: a
/// changed field, text, target, sender, kind or urgency, an old version, a
/// wrong lifetime, an expired proof and one issued too far ahead all fail.
/// What, in order: `v` other than [`PROOF_VERSION`] is
/// [`VerifyError::UnsupportedVersion`]; the seal, compared in constant time;
/// `aud` other than `binding.aud` is [`VerifyError::WrongAudience`];
/// `sender`, `kind` or `urgent` other than the binding's is
/// [`VerifyError::BindingMismatch`]; the body hash of `binding.text`;
/// `exp - iat != PROOF_LIFETIME_SECS` is [`VerifyError::BadLifetime`];
/// `now >= exp` is [`VerifyError::Expired`]; `iat` beyond `now` plus
/// [`MAX_CLOCK_SKEW_SECS`] is [`VerifyError::IssuedInFuture`]. Remembering
/// seen nonces is the receiver's job, not this one's.
/// Test: `super::tests::proof_v2_tests::a_proof_for_the_architect_fails_at_another_audience`,
/// `super::tests::proof_v2_tests::a_v1_proof_is_rejected`,
/// `super::tests::proof_v2_tests::a_lifetime_other_than_120_is_rejected`,
/// `super::tests::proof_tests::a_proof_at_exp_is_rejected`,
/// `super::tests::proof_tests::a_proof_issued_beyond_the_skew_is_rejected`,
/// `super::tests::proof_tests::a_proof_moved_to_another_request_fails`.
pub fn verify(
    key: &ProofKey,
    proof: &ApprovalProof,
    binding: Binding<'_>,
    now: i64,
) -> Result<(), VerifyError> {
    // #13006: the version first, so a v1 proof is named as one.
    if proof.v != PROOF_VERSION {
        return Err(VerifyError::UnsupportedVersion);
    }
    let Some(tag) = unhex(&proof.seal) else {
        return Err(VerifyError::BadSeal);
    };
    let Ok(mac) = mac(key, &canonical(proof)) else {
        return Err(VerifyError::BadSeal);
    };
    mac.verify_slice(&tag).map_err(|_| VerifyError::BadSeal)?;
    if proof.aud != binding.aud {
        return Err(VerifyError::WrongAudience);
    }
    if proof.sender != binding.sender
        || proof.kind != binding.kind
        || proof.urgent != u8::from(binding.urgent)
    {
        return Err(VerifyError::BindingMismatch);
    }
    if proof.body_sha256 != body_sha256(binding.text) {
        return Err(VerifyError::BodyMismatch);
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

/// The canonical encoding the seal covers (module docs); `seal` is not in it.
/// Test: `super::tests::proof_v2_tests::the_published_vector_seals_byte_for_byte`.
pub fn canonical(p: &ApprovalProof) -> Vec<u8> {
    let fields: [(&str, String); 14] = [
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
        // #13006: the three call bindings, before `body_sha256`.
        ("sender", p.sender.clone()),
        ("kind", p.kind.clone()),
        ("urgent", p.urgent.to_string()),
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
