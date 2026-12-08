//! `ta handoff verify`: the approval-proof check the Architect runs for each
//! send that carries a proof (#13006, Df0 D2, verify-command contract 1).
//!
//! Why: the receiver must not read the Keychain item (a second binary raises
//! a dialog) or hold MAC code, so the binary that made the key checks the
//! proof and answers with its exit code.
//! What: stdin is one JSON object of at most [`MAX_STDIN_BYTES`]: `contract`
//! (1), `aud`, `proof`, `text`, `sender`, `kind`, `urgent` (0 or 1). stdout is
//! exactly one line, `ok` or `fail <reason>`; the exit code is 0 verified, 1
//! not verified, 2 bad input. No argument or environment carries data.
//! Checks, in order, stopping at the first failure: the strict stdin parse
//! (`malformed`, exit 2); the strict proof parse (`malformed`); `v`
//! (`version`); `sub` against this process's account (`sub`); the key, read
//! and never created (`key_unavailable`); [`proof::verify`], the one MAC and
//! canonical-bytes core sealing uses (`bad_seal`, `aud`, `sender`, `kind`,
//! `urgent`, `body_hash`, `lifetime`, `expired`, `not_yet_valid`);
//! `assistant` against `sender` (`sender`); [`proof::check_key_line`]
//! (`key_line`); the nonce store (`replay`, `store_error`). Only a proof that
//! passed everything else records its nonce. stderr gets a line for a human
//! that never holds the key, the seal, the nonce or the text.
//! Test: `super::tests::verify_cmd_tests` — the whole module.

use std::io::{Read, Write};

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;
use thiserror::Error;

use super::approval_gate::OwnerLookup;
use super::nonce_store::NonceStore;
use super::proof::{
    self, ApprovalProof, Binding, MAX_PROOF_BYTES, MAX_PROOF_KEY_BYTES, METHOD_LOCAL,
    PROOF_VERSION, ProofKey, TIER_0, VerifyError,
};

/// The one contract version this command reads.
pub const CONTRACT: i64 = 1;

/// The largest stdin accepted, in bytes.
pub const MAX_STDIN_BYTES: usize = 65536;

/// Exit code of a verified proof.
pub const EXIT_VERIFIED: i32 = 0;

/// Exit code of a proof that did not verify.
pub const EXIT_NOT_VERIFIED: i32 = 1;

/// Exit code of stdin that is not one contract-1 object.
pub const EXIT_BAD_INPUT: i32 = 2;

/// The stdin members, each required once.
const INPUT_FIELDS: [&str; 7] = [
    "contract", "aud", "proof", "text", "sender", "kind", "urgent",
];

/// The proof members, each required once.
const PROOF_FIELDS: [&str; 15] = [
    "v",
    "aud",
    "sub",
    "assistant",
    "key",
    "iat",
    "exp",
    "nonce",
    "tier",
    "method",
    "sender",
    "kind",
    "urgent",
    "body_sha256",
    "seal",
];

/// The closed list of `fail` reasons, plus [`Reason::BadInput`], which prints
/// `malformed` and exits 2.
/// Test: `super::tests::verify_cmd_tests::every_reason_has_its_word_and_exit_code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    BadInput,
    Malformed,
    Version,
    Aud,
    Sub,
    BadSeal,
    Expired,
    NotYetValid,
    Lifetime,
    BodyHash,
    Sender,
    Kind,
    Urgent,
    KeyLine,
    Replay,
    StoreError,
    KeyUnavailable,
    Internal,
}

impl Reason {
    /// The word after `fail `; matches `[a-z_]{1,32}`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadInput | Self::Malformed => "malformed",
            Self::Version => "version",
            Self::Aud => "aud",
            Self::Sub => "sub",
            Self::BadSeal => "bad_seal",
            Self::Expired => "expired",
            Self::NotYetValid => "not_yet_valid",
            Self::Lifetime => "lifetime",
            Self::BodyHash => "body_hash",
            Self::Sender => "sender",
            Self::Kind => "kind",
            Self::Urgent => "urgent",
            Self::KeyLine => "key_line",
            Self::Replay => "replay",
            Self::StoreError => "store_error",
            Self::KeyUnavailable => "key_unavailable",
            Self::Internal => "internal",
        }
    }

    /// 2 for [`Reason::BadInput`], else 1.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::BadInput => EXIT_BAD_INPUT,
            _ => EXIT_NOT_VERIFIED,
        }
    }
}

/// A failed verification: the reason, and a line for stderr that never holds
/// the key, the seal, the nonce or the text.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{detail}")]
pub struct Failure {
    pub reason: Reason,
    pub detail: String,
}

fn fail(reason: Reason, detail: impl Into<String>) -> Failure {
    Failure {
        reason,
        detail: detail.into(),
    }
}

/// Reads the approval key without a dialog; `Ok(None)` when none exists.
pub type KeyRead = dyn Fn() -> Result<Option<ProofKey>, String> + Sync;

/// What one verification reads from outside stdin: every one a seam.
pub struct VerifyEnv<'a> {
    /// This process's account name ([`super::approval_gate::process_owner`]).
    pub owner: &'a OwnerLookup,
    /// The approval key, never created here.
    pub key: &'a KeyRead,
    /// Unix seconds now.
    pub clock: &'a (dyn Fn() -> i64 + Sync),
    /// The nonce store, or why it has no path.
    pub store: Result<NonceStore, String>,
}

/// One verification of `input` (the whole stdin).
///
/// Why: #13006 — the receiver takes its verdict from this result alone.
/// What: the checks of the module docs, in that order; `Ok(())` only after
/// the nonce was recorded.
/// Test: `super::tests::verify_cmd_tests::a_sealed_proof_verifies_once_then_replays`,
/// `super::tests::verify_cmd_tests::each_reason_is_produced_by_its_own_input`,
/// `super::tests::verify_cmd_tests::bad_stdin_exits_2_with_malformed`,
/// `super::tests::verify_cmd_tests::a_failed_proof_never_burns_its_nonce`.
pub fn verify_input(env: &VerifyEnv<'_>, input: &[u8]) -> Result<(), Failure> {
    let request = parse_input(input)?;
    let proof = parse_proof(&request.proof)?;
    if proof.v != PROOF_VERSION {
        return Err(fail(Reason::Version, "the proof version is not 2"));
    }
    let owner = (env.owner)().map_err(|e| fail(Reason::Internal, e))?;
    if proof.sub != owner {
        return Err(fail(Reason::Sub, "the proof names another account"));
    }
    let key = match (env.key)() {
        Ok(Some(key)) => key,
        Ok(None) => return Err(fail(Reason::KeyUnavailable, "no approval key exists")),
        Err(e) => return Err(fail(Reason::KeyUnavailable, e)),
    };
    let binding = Binding {
        aud: &request.aud,
        sender: &request.sender,
        kind: &request.kind,
        urgent: request.urgent,
        text: &request.text,
    };
    proof::verify(&key, &proof, binding, (env.clock)())
        .map_err(|e| fail(reason_of(e, &proof, &binding), e.to_string()))?;
    if proof.assistant != request.sender {
        return Err(fail(Reason::Sender, "the proof names another assistant"));
    }
    proof::check_key_line(&request.text, &proof.key)
        .map_err(|e| fail(Reason::KeyLine, e.to_string()))?;
    let store = env
        .store
        .as_ref()
        .map_err(|e| fail(Reason::StoreError, e.clone()))?;
    // #13006: the clock is read again so the entry's age starts at the insert.
    match store.check_and_insert(&proof.nonce, (env.clock)()) {
        Ok(true) => Ok(()),
        Ok(false) => Err(fail(Reason::Replay, "the proof was already used")),
        Err(e) => Err(fail(Reason::StoreError, e.to_string())),
    }
}

/// The contract reason of a [`proof::verify`] failure; a binding mismatch is
/// split into `sender`, `kind` and `urgent` by field.
fn reason_of(e: VerifyError, proof: &ApprovalProof, binding: &Binding<'_>) -> Reason {
    match e {
        VerifyError::UnsupportedVersion => Reason::Version,
        VerifyError::BadSeal => Reason::BadSeal,
        VerifyError::WrongAudience => Reason::Aud,
        VerifyError::BindingMismatch if proof.sender != binding.sender => Reason::Sender,
        VerifyError::BindingMismatch if proof.kind != binding.kind => Reason::Kind,
        VerifyError::BindingMismatch => Reason::Urgent,
        VerifyError::BodyMismatch => Reason::BodyHash,
        VerifyError::BadLifetime => Reason::Lifetime,
        VerifyError::Expired => Reason::Expired,
        VerifyError::IssuedInFuture => Reason::NotYetValid,
    }
}

/// Run one verification over `stdin`, writing the verdict line to `stdout`
/// and a human line to `stderr`; returns the exit code.
///
/// Why: #13006 — exactly one stdout line in every path, so the receiver can
/// parse it; stdin is read to at most one byte past the limit.
/// What: an unreadable or over-limit stdin is `fail malformed`, exit 2.
/// Test: `super::tests::verify_cmd_tests::each_reason_is_produced_by_its_own_input`,
/// `super::tests::verify_cmd_tests::bad_stdin_exits_2_with_malformed`.
pub fn run_with(
    env: &VerifyEnv<'_>,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut input = Vec::new();
    let limit = u64::try_from(MAX_STDIN_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let verdict = match stdin.take(limit).read_to_end(&mut input) {
        Ok(_) => verify_input(env, &input),
        Err(e) => Err(fail(
            Reason::BadInput,
            format!("stdin could not be read: {}", e.kind()),
        )),
    };
    let (line, code) = match &verdict {
        Ok(()) => ("ok".to_string(), EXIT_VERIFIED),
        Err(f) => (format!("fail {}", f.reason.as_str()), f.reason.exit_code()),
    };
    if let Err(f) = &verdict {
        // stderr is best effort; the verdict is the exit code and stdout.
        let _ = writeln!(
            stderr,
            "ta handoff verify: {}: {}",
            f.reason.as_str(),
            f.detail
        );
    }
    if writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return EXIT_NOT_VERIFIED.max(code);
    }
    code
}

/// `ta handoff verify` on the real process: stdin, stdout, stderr, the
/// account from the uid, the Keychain read without a dialog, the system
/// clock, and the user's nonce store; returns the exit code.
/// Test: `handoff_verify_refuses_bad_stdin_with_exit_2_and_one_line`
/// (`tests/handoff_cli.rs`); the Keychain read is a macOS manual check.
pub fn run_stdio() -> i32 {
    let owner = super::approval_gate::process_owner;
    let key = || {
        super::approval_gate::KeychainKeys
            .read_without_prompt()
            .map_err(|e| e.to_string())
    };
    let clock = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    };
    let env = VerifyEnv {
        owner: &owner,
        key: &key,
        clock: &clock,
        store: NonceStore::user_default().map_err(|e| e.to_string()),
    };
    run_with(
        &env,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}

/// The contract-1 stdin, parsed.
struct Request {
    aud: String,
    proof: String,
    text: String,
    sender: String,
    kind: String,
    urgent: bool,
}

/// Strict parse of stdin; every failure is [`Reason::BadInput`].
fn parse_input(input: &[u8]) -> Result<Request, Failure> {
    let bad = |what: &str| {
        fail(
            Reason::BadInput,
            format!("stdin is not a contract-1 object: {what}"),
        )
    };
    if input.len() > MAX_STDIN_BYTES {
        return Err(bad("over 65536 bytes"));
    }
    // #13006: never print serde's message; it can quote the input.
    let Entries(entries) =
        serde_json::from_slice::<Entries>(input).map_err(|_| bad("not one JSON object"))?;
    let values = exact(entries, &INPUT_FIELDS).ok_or_else(|| bad("members"))?;
    let [contract, aud, proof, text, sender, kind, urgent]: [Value; 7] =
        values.try_into().map_err(|_| bad("members"))?;
    if int(&contract) != Some(CONTRACT) {
        return Err(bad("contract"));
    }
    let urgent = match int(&urgent) {
        Some(0) => false,
        Some(1) => true,
        _ => return Err(bad("urgent")),
    };
    let s = |v: Value| string(v).ok_or_else(|| bad("a member is not a string"));
    Ok(Request {
        aud: s(aud)?,
        proof: s(proof)?,
        text: s(text)?,
        sender: s(sender)?,
        kind: s(kind)?,
        urgent,
    })
}

/// Strict parse of the proof; every failure is [`Reason::Malformed`].
fn parse_proof(raw: &str) -> Result<ApprovalProof, Failure> {
    let bad = |what: &str| fail(Reason::Malformed, format!("the proof is malformed: {what}"));
    if raw.len() > MAX_PROOF_BYTES {
        return Err(bad("over 1024 bytes"));
    }
    let Entries(entries) =
        serde_json::from_str::<Entries>(raw).map_err(|_| bad("not one JSON object"))?;
    let values = exact(entries, &PROOF_FIELDS).ok_or_else(|| bad("members"))?;
    let [
        v,
        aud,
        sub,
        assistant,
        key,
        iat,
        exp,
        nonce,
        tier,
        method,
        sender,
        kind,
        urgent,
        body,
        seal,
    ]: [Value; 15] = values.try_into().map_err(|_| bad("members"))?;
    let num = |v: &Value| int(v).ok_or_else(|| bad("a number is not a plain integer"));
    let text = |v: Value| string(v).ok_or_else(|| bad("a member is not a string"));
    let hex = |v: Value| {
        string(v)
            .filter(|s| is_hex64(s))
            .ok_or_else(|| bad("hex is not 64 lower-case characters"))
    };
    let v = num(&v)?;
    let (iat, exp) = (num(&iat)?, num(&exp)?);
    if num(&tier)? != i64::from(TIER_0) {
        return Err(bad("tier"));
    }
    let urgent = u8::try_from(num(&urgent)?).map_err(|_| bad("urgent"))?;
    let method = text(method)?;
    if method != METHOD_LOCAL {
        return Err(bad("method"));
    }
    let key = text(key)?;
    let printable = key.bytes().all(|b| (0x21..=0x7e).contains(&b));
    if key.is_empty() || key.len() > MAX_PROOF_KEY_BYTES || !printable {
        return Err(bad("key"));
    }
    Ok(ApprovalProof {
        // A `v` that is not a u32 is not 2; the version check names it.
        v: u32::try_from(v).unwrap_or(u32::MAX),
        aud: text(aud)?,
        sub: text(sub)?,
        assistant: text(assistant)?,
        key,
        iat,
        exp,
        nonce: hex(nonce)?,
        tier: TIER_0,
        method,
        sender: text(sender)?,
        kind: text(kind)?,
        urgent,
        body_sha256: hex(body)?,
        seal: hex(seal)?,
    })
}

/// A JSON object's members in order, duplicates kept, so a duplicate is seen.
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Entries;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    out.push(entry);
                }
                Ok(Entries(out))
            }
        }
        d.deserialize_map(Members)
    }
}

/// The values of `entries` in the order of `names`, when each name occurs
/// exactly once and nothing else does.
fn exact(entries: Vec<(String, Value)>, names: &[&str]) -> Option<Vec<Value>> {
    if entries.len() != names.len() {
        return None;
    }
    let mut slots: Vec<Option<Value>> = vec![None; names.len()];
    for (name, value) in entries {
        let slot = slots.get_mut(names.iter().position(|n| *n == name)?)?;
        if slot.replace(value).is_some() {
            return None;
        }
    }
    slots.into_iter().collect()
}

/// A JSON number written as a plain integer that fits `i64`.
fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

fn string(v: Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s),
        _ => None,
    }
}

/// 64 characters of `0-9a-f`.
fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
