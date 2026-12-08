//! The approval proof and the presence gate (#13004, Df0 slice D1). No test
//! prompts, reads the login Keychain or depends on the session's SSH state.

use trusty_common::presence_local::PresenceOutcome;

use super::super::approval_gate::GateError;
use super::super::approvals::{ApprovalError, ApprovalRecord, Approvals, approve, propose};
use super::super::proof::{
    AUDIENCE, ApprovalProof, Claims, MAX_CLOCK_SKEW_SECS, METHOD_LOCAL, Nonce, NonceSource,
    PROOF_LIFETIME_SECS, ProofError, ProofKey, TIER_0, UrandomNonces, VerifyError, seal, verify,
};
use super::super::{Clients, HandoffReport, Ledger, Target};
use super::{FakeArchitect, FakeTc, FakeTm, NOW, TEST_KEY, TestGate, home};
use crate::assistants::AssistantHome;

const BODY: &str = "add a retry to the fetcher\nand log each attempt";

fn key() -> ProofKey {
    ProofKey::from_bytes(TEST_KEY)
}

/// A proof sealed over [`BODY`] at `iat`.
fn sealed(iat: i64) -> ApprovalProof {
    let nonce = Nonce::from_bytes([9; 32]);
    let claims = Claims {
        sub: "owner",
        assistant: "izzie",
        key: "k",
        iat,
        nonce: &nonce,
    };
    seal(&key(), claims, BODY).expect("seal")
}

/// Seal [`BODY`] under key `k` for `izzie` through `gate`.
fn try_seal(gate: &TestGate) -> Result<ApprovalProof, GateError> {
    gate.gate().seal("izzie", "k", BODY)
}

/// A nonce source that fails like an unreadable `/dev/urandom`.
struct NoEntropy;

impl NonceSource for NoEntropy {
    fn fresh(&self) -> Result<Nonce, ProofError> {
        Err(ProofError::Random("no entropy".into()))
    }
}

/// Why: criterion 1 — the sealed proof verifies under its key, and changing
/// any one field (or the seal) makes it fail, for every field in turn.
/// Test: itself.
#[test]
fn a_sealed_proof_verifies_and_each_changed_field_fails() {
    let proof = sealed(NOW);
    assert_eq!(verify(&key(), &proof, BODY, NOW), Ok(()));
    assert_eq!(
        verify(&ProofKey::from_bytes([8; 32]), &proof, BODY, NOW),
        Err(VerifyError::BadSeal)
    );
    let flip = |s: &mut String| {
        let last = if s.ends_with('0') { "1" } else { "0" };
        s.pop();
        s.push_str(last);
    };
    let edits: [(&str, fn(&mut ApprovalProof)); 13] = [
        ("v", |p| p.v += 1),
        ("aud", |p| p.aud.push('x')),
        ("sub", |p| p.sub.push('x')),
        ("assistant", |p| p.assistant.push('x')),
        ("key", |p| p.key.push('x')),
        ("iat", |p| p.iat -= 1),
        ("exp", |p| p.exp += 1),
        ("nonce", |p| p.nonce.push('0')),
        ("tier", |p| p.tier = 1),
        ("method", |p| p.method = "device:x".into()),
        ("body_sha256", |p| p.body_sha256.push('0')),
        ("seal", |p| p.seal = p.seal.to_uppercase()),
        ("seal (one digit)", |p| p.seal.replace_range(0..1, "z")),
    ];
    for (field, edit) in edits {
        let mut changed = proof.clone();
        edit(&mut changed);
        assert_ne!(changed, proof, "{field}: the edit changed nothing");
        assert_eq!(
            verify(&key(), &changed, BODY, NOW),
            Err(VerifyError::BadSeal),
            "{field}"
        );
    }
    let mut last_digit = proof.clone();
    flip(&mut last_digit.seal);
    assert_eq!(
        verify(&key(), &last_digit, BODY, NOW),
        Err(VerifyError::BadSeal)
    );
}

/// Why: criterion 1 — the sealed fields are exactly the D1 set, at tier 0.
/// Test: itself.
#[test]
fn a_proof_carries_the_d1_fields_at_tier_0() {
    let proof = sealed(NOW);
    assert_eq!(
        (proof.aud.as_str(), proof.tier, proof.method.as_str()),
        (AUDIENCE, TIER_0, METHOD_LOCAL)
    );
    assert_eq!(proof.sub, "owner");
    assert_eq!(proof.assistant, "izzie");
    assert_eq!(proof.key, "k");
    assert_eq!(proof.nonce.len(), 64, "256 bits of nonce, hex");
    assert_eq!(proof.body_sha256.len(), 64);
    let json = serde_json::to_value(&proof).expect("json");
    for field in [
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
        "body_sha256",
        "seal",
    ] {
        assert!(json.get(field).is_some(), "missing {field}");
    }
}

/// Why: criterion 4 — a proof moved to a different request, or a request
/// body changed by one character, fails.
/// Test: itself.
#[test]
fn a_proof_moved_to_another_request_fails() {
    let proof = sealed(NOW);
    assert_eq!(
        verify(&key(), &proof, "delete the fetcher", NOW),
        Err(VerifyError::BodyMismatch)
    );
    let one_more = format!("{BODY}.");
    assert_eq!(
        verify(&key(), &proof, &one_more, NOW),
        Err(VerifyError::BodyMismatch)
    );
}

/// Why: criterion 3 — `exp` is `iat` plus one fixed lifetime, 10 minutes.
/// Test: itself.
#[test]
fn every_proof_expires_one_fixed_lifetime_after_issue() {
    assert_eq!(PROOF_LIFETIME_SECS, 600);
    for iat in [0, NOW, NOW + 12_345] {
        let proof = sealed(iat);
        assert_eq!(proof.exp - proof.iat, PROOF_LIFETIME_SECS, "iat {iat}");
        assert!(proof.exp > proof.iat);
    }
}

/// Why: criterion 3 — a proof is valid strictly before `exp`; at `exp` and
/// after it is rejected.
/// Test: itself.
#[test]
fn a_proof_at_exp_is_rejected() {
    let proof = sealed(NOW);
    assert_eq!(verify(&key(), &proof, BODY, proof.exp - 1), Ok(()));
    assert_eq!(
        verify(&key(), &proof, BODY, proof.exp),
        Err(VerifyError::Expired)
    );
    assert_eq!(
        verify(&key(), &proof, BODY, proof.exp + 1),
        Err(VerifyError::Expired)
    );
}

/// Why: criterion 3 — an `iat` ahead of the checker's clock by more than
/// the stated skew is rejected; within the skew it passes.
/// Test: itself.
#[test]
fn a_proof_issued_beyond_the_skew_is_rejected() {
    let proof = sealed(NOW);
    assert_eq!(
        verify(&key(), &proof, BODY, NOW - MAX_CLOCK_SKEW_SECS),
        Ok(())
    );
    assert_eq!(
        verify(&key(), &proof, BODY, NOW - MAX_CLOCK_SKEW_SECS - 1),
        Err(VerifyError::IssuedInFuture)
    );
}

/// Why: the key, nonce and seal never reach a log line through `Debug`.
/// Test: itself.
#[test]
fn debug_output_never_prints_the_secrets() {
    let proof = sealed(NOW);
    let shown = format!("{proof:?} {:?} {:?}", key(), Nonce::from_bytes([9; 32]));
    assert!(!shown.contains(&proof.nonce), "{shown}");
    assert!(!shown.contains(&proof.seal), "{shown}");
    assert!(!shown.contains("0707"), "{shown}");
}

/// Why: criteria 1 and 2 — after Granted the gate shows the key and the
/// request's first line, prompts with the same text, and seals a proof the
/// key verifies.
/// Test: itself.
#[test]
fn a_granted_gate_shows_the_request_and_seals_a_verifiable_proof() {
    let gate = TestGate::granted();
    let proof = try_seal(&gate).expect("seal");
    let line = "approve request `k`: add a retry to the fetcher".to_string();
    assert_eq!(gate.shown(), vec![line.clone()]);
    assert_eq!(gate.asked(), vec![line]);
    assert_eq!(
        (proof.sub.as_str(), proof.iat, proof.tier),
        ("owner", NOW, TIER_0)
    );
    assert_eq!(verify(&key(), &proof, BODY, NOW), Ok(()));
}

/// Why: criterion 2 — over SSH, and on every presence result other than
/// Granted, nothing is sealed and the error names the reason.
/// Test: itself.
#[test]
fn ssh_and_every_non_granted_result_seal_nothing() {
    let ssh = TestGate::granted();
    ssh.set_var("SSH_CONNECTION", Some("10.0.0.2 5000 10.0.0.1 22"));
    let err = try_seal(&ssh).expect_err("ssh");
    assert!(matches!(err, GateError::Ssh(_)), "{err:?}");
    assert!(ssh.asked().is_empty(), "prompted over SSH");

    let outcomes = [
        PresenceOutcome::Declined("the prompt was cancelled or failed".into()),
        PresenceOutcome::Declined("denied".into()),
        PresenceOutcome::Declined("the prompt was not answered in time".into()),
        PresenceOutcome::Unavailable("no GUI session".into()),
        PresenceOutcome::Unavailable("LocalAuthentication is not available".into()),
    ];
    for outcome in outcomes {
        let gate = TestGate::new(outcome.clone());
        let err = try_seal(&gate).expect_err("refused");
        assert_eq!(gate.asked().len(), 1);
        let expected = match outcome {
            PresenceOutcome::Declined(why) => GateError::Declined(why),
            PresenceOutcome::Unavailable(why) => GateError::Unavailable(why),
            PresenceOutcome::Granted => unreachable!("only refusals are listed"),
        };
        assert_eq!(err, expected);
        assert!(err.to_string().ends_with("nothing was approved"), "{err}");
    }
}

/// Why: no fail-open — an unknown owner, a key-read failure and a nonce
/// failure each seal nothing.
/// Test: itself.
#[test]
fn a_key_or_nonce_failure_seals_nothing() {
    let no_user = TestGate::granted();
    no_user.set_var("USER", None);
    let err = try_seal(&no_user).expect_err("no user");
    assert_eq!(err, GateError::NoOwner);
    assert!(no_user.asked().is_empty());

    let mut locked = TestGate::granted();
    locked.keys.fail = true;
    let err = try_seal(&locked).expect_err("key");
    assert!(matches!(err, GateError::Key(_)), "{err:?}");

    let mut dry = TestGate::granted();
    dry.nonces = Box::new(NoEntropy);
    let err = try_seal(&dry).expect_err("nonce");
    assert!(
        matches!(err, GateError::Seal(ProofError::Random(_))),
        "{err:?}"
    );
}

/// Why: criterion 4 — two approvals of the same request carry different
/// nonces and different seals, and each verifies.
/// Test: itself.
#[test]
fn two_seals_of_one_request_differ() {
    let gate = TestGate::granted();
    let first = try_seal(&gate).expect("first");
    let second = try_seal(&gate).expect("second");
    assert_ne!(first.nonce, second.nonce);
    assert_ne!(first.seal, second.seal);
    assert_ne!(
        UrandomNonces.fresh().expect("a"),
        UrandomNonces.fresh().expect("b")
    );
    for proof in [&first, &second] {
        assert_eq!(verify(&key(), proof, BODY, NOW), Ok(()));
    }
}

/// Why: platform rule — off macOS the real authenticator and Keychain refuse,
/// so `ta approve --yes` approves nothing there ("presence unavailable").
/// Test: itself.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_system_gate_refuses_off_macos() {
    use std::ffi::OsString;

    use super::super::approval_gate::{KeySource, KeychainKeys, PresenceGate};

    let env = |name: &str| (name == "USER").then(|| OsString::from("owner"));
    let clock = || NOW;
    let show = |_: &str| {};
    let gate = PresenceGate {
        presence: &trusty_common::presence_local::LocalAuthenticator,
        keys: &KeychainKeys,
        nonces: &UrandomNonces,
        env: &env,
        clock: &clock,
        show: &show,
    };
    let err = gate.seal("izzie", "k", BODY).expect_err("off macOS");
    assert!(matches!(err, GateError::Unavailable(_)), "{err:?}");
    assert!(err.to_string().starts_with("presence unavailable"));
    let key_err = KeychainKeys.load_or_create().expect_err("no Keychain");
    assert!(matches!(key_err, GateError::Key(_)), "{key_err:?}");
}

/// The `decided` lines of `home`'s approvals ledger.
fn decided(home: &AssistantHome) -> Vec<ApprovalRecord> {
    std::fs::read_to_string(Approvals::path_for(home))
        .expect("approvals")
        .lines()
        .filter_map(|l| serde_json::from_str::<ApprovalRecord>(l).ok())
        .filter(|r| matches!(r, ApprovalRecord::Decided { .. }))
        .collect()
}

/// Approve `key` behind `gate`, with an Architect fake that records sends.
async fn approve_with(
    home: &AssistantHome,
    architect: &FakeArchitect,
    gate: &TestGate,
) -> Result<HandoffReport, ApprovalError> {
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect,
    };
    approve(home, "k", clients, &gate.gate()).await
}

/// Why: the proof travels with the approval — it rides on the `decided`
/// line and verifies against the proposal's task.
/// Test: itself.
#[tokio::test]
async fn approve_records_a_verifiable_proof_on_the_decision() {
    let (_root, home) = home();
    propose(&home, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let (architect, gate) = (FakeArchitect::default(), TestGate::granted());
    approve_with(&home, &architect, &gate)
        .await
        .expect("approve");
    assert_eq!(architect.seen().len(), 1);
    let records = decided(&home);
    let [ApprovalRecord::Decided { proof: Some(proof), .. }] = records.as_slice() else {
        panic!("no single decided line with a proof: {records:?}");
    };
    assert_eq!((proof.key.as_str(), proof.assistant.as_str()), ("k", "izzie"));
    assert_eq!(verify(&key(), proof, BODY, NOW), Ok(()));
}

/// Why: criterion 2 — a refused gate (SSH, each non-Granted result, a key
/// failure) records no decision, sends nothing, and names the reason.
/// Test: itself.
#[tokio::test]
async fn a_refused_gate_records_and_sends_nothing() {
    let ssh = TestGate::granted();
    ssh.set_var("SSH_TTY", Some("/dev/ttys001"));
    let mut locked = TestGate::granted();
    locked.keys.fail = true;
    let gates = [
        ssh,
        TestGate::new(PresenceOutcome::Declined("cancelled".into())),
        TestGate::new(PresenceOutcome::Declined("denied".into())),
        TestGate::new(PresenceOutcome::Unavailable("no GUI session".into())),
        locked,
    ];
    for gate in gates {
        let (_root, home) = home();
        propose(&home, Target::Architect, Some("k"), BODY)
            .await
            .expect("propose");
        let architect = FakeArchitect::default();
        let err = approve_with(&home, &architect, &gate)
            .await
            .expect_err("refused");
        assert!(
            matches!(&err, ApprovalError::NotApproved { key, .. } if key == "k"),
            "{err:?}"
        );
        assert!(err.to_string().contains("nothing was approved"), "{err}");
        assert!(architect.seen().is_empty(), "sent without a proof");
        assert!(decided(&home).is_empty(), "recorded without a proof");
        assert!(!Ledger::path_for(&home).exists());
    }
}
