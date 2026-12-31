//! The approval proof and the presence gate (#13004, Df0 slice D1). No test
//! prompts, reads the login Keychain or the account database, or depends on
//! the session's SSH state.

use std::cell::RefCell;

use trusty_common::presence_local::PresenceOutcome;

use super::super::approval_gate::{GateError, PasswdAnswer, account_name, prompt_text};
use super::super::approvals::{
    ApprovalError, ApprovalRecord, Approvals, approve, approve_step, propose,
};
use super::super::proof::{
    AUDIENCE, ApprovalProof, Binding, Claims, MAX_CLOCK_SKEW_SECS, METHOD_LOCAL, Nonce,
    NonceSource, PROOF_LIFETIME_SECS, ProofError, ProofKey, TIER_0, UrandomNonces, VerifyError,
    seal, verify,
};
use super::super::{CallError, Clients, HandoffError, HandoffReport, Ledger, Target, shown_result};
use super::{FakeArchitect, FakeTc, FakeTm, NOW, TEST_KEY, TestGate, home};
use crate::assistants::AssistantHome;

const BODY: &str = "add a retry to the fetcher\nand log each attempt";

// #13006: a v2 proof covers the text sent, so the D1 tests seal an
// Architect-shaped message carrying BODY under key `k`.
/// The text an Architect send of [`BODY`] under key `k` carries.
pub(super) const MESSAGE: &str =
    "assistant: izzie\nkey: k\nrequest:\nadd a retry to the fetcher\nand log each attempt";

fn key() -> ProofKey {
    ProofKey::from_bytes(TEST_KEY)
}

/// The Architect binding of `text`, sent by `izzie` as a question.
pub(super) fn arch(text: &str) -> Binding<'_> {
    Binding {
        aud: AUDIENCE,
        sender: "izzie",
        kind: "question",
        urgent: false,
        text,
    }
}

/// A proof sealed over [`MESSAGE`] at `iat`.
fn sealed(iat: i64) -> ApprovalProof {
    let nonce = Nonce::from_bytes([9; 32]);
    let claims = Claims {
        sub: "owner",
        assistant: "izzie",
        key: "k",
        iat,
        nonce: &nonce,
    };
    seal(&key(), claims, arch(MESSAGE)).expect("seal")
}

/// Ask for [`BODY`] under key `k` for `izzie` through `gate`, sealing
/// [`MESSAGE`].
fn try_seal(gate: &TestGate) -> Result<ApprovalProof, GateError> {
    gate.gate().seal("izzie", "k", BODY, arch(MESSAGE))
}

// #13004: a named type (clippy::type_complexity).
/// One edit to a sealed proof.
type ProofEdit = fn(&mut ApprovalProof);

/// A nonce source that fails like an unreadable `/dev/urandom`.
struct NoEntropy;

impl NonceSource for NoEntropy {
    fn fresh(&self) -> Result<Nonce, ProofError> {
        Err(ProofError::Random("no entropy".into()))
    }
}

/// Why: criterion 1 — the sealed proof verifies under its key, and changing
/// any one field (or the seal) makes it fail, for every field in turn.
/// #13006: `v` is checked before the seal, so its edit is
/// `UnsupportedVersion`; `sender`, `kind` and `urgent` are sealed too.
/// Test: itself.
#[test]
fn a_sealed_proof_verifies_and_each_changed_field_fails() {
    let proof = sealed(NOW);
    assert_eq!(verify(&key(), &proof, arch(MESSAGE), NOW), Ok(()));
    assert_eq!(
        verify(&ProofKey::from_bytes([8; 32]), &proof, arch(MESSAGE), NOW),
        Err(VerifyError::BadSeal)
    );
    let flip = |s: &mut String| {
        let last = if s.ends_with('0') { "1" } else { "0" };
        s.pop();
        s.push_str(last);
    };
    let mut newer = proof.clone();
    newer.v += 1;
    assert_eq!(
        verify(&key(), &newer, arch(MESSAGE), NOW),
        Err(VerifyError::UnsupportedVersion)
    );
    let edits: [(&str, ProofEdit); 15] = [
        ("sender", |p| p.sender.push('x')),
        ("kind", |p| p.kind = "fyi".into()),
        ("urgent", |p| p.urgent = 1),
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
            verify(&key(), &changed, arch(MESSAGE), NOW),
            Err(VerifyError::BadSeal),
            "{field}"
        );
    }
    let mut last_digit = proof.clone();
    flip(&mut last_digit.seal);
    assert_eq!(
        verify(&key(), &last_digit, arch(MESSAGE), NOW),
        Err(VerifyError::BadSeal)
    );
}

/// Why: criterion 1 — the sealed fields are exactly the v2 set (#13006: the
/// D1 set plus `sender`, `kind` and `urgent`), at tier 0, and no other.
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
    assert_eq!(
        (proof.sender.as_str(), proof.kind.as_str(), proof.urgent),
        ("izzie", "question", 0)
    );
    assert_eq!(proof.nonce.len(), 64, "256 bits of nonce, hex");
    assert_eq!(proof.body_sha256.len(), 64);
    let json = serde_json::to_value(&proof).expect("json");
    let fields = [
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
    for field in fields {
        assert!(json.get(field).is_some(), "missing {field}");
    }
    let object = json.as_object().expect("an object");
    assert_eq!(object.len(), fields.len(), "{object:?}");
}

/// Why: criterion 4 — a proof moved to a different request, or a request
/// body changed by one character, fails.
/// Test: itself.
#[test]
fn a_proof_moved_to_another_request_fails() {
    let proof = sealed(NOW);
    assert_eq!(
        verify(&key(), &proof, arch("delete the fetcher"), NOW),
        Err(VerifyError::BodyMismatch)
    );
    let one_more = format!("{MESSAGE}.");
    assert_eq!(
        verify(&key(), &proof, arch(&one_more), NOW),
        Err(VerifyError::BodyMismatch)
    );
}

/// Why: criterion 3 — `exp` is `iat` plus one fixed lifetime, 2 minutes
/// (#13006: was 10).
/// Test: itself.
#[test]
fn every_proof_expires_one_fixed_lifetime_after_issue() {
    assert_eq!(PROOF_LIFETIME_SECS, 120);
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
    assert_eq!(verify(&key(), &proof, arch(MESSAGE), proof.exp - 1), Ok(()));
    assert_eq!(
        verify(&key(), &proof, arch(MESSAGE), proof.exp),
        Err(VerifyError::Expired)
    );
    assert_eq!(
        verify(&key(), &proof, arch(MESSAGE), proof.exp + 1),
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
        verify(&key(), &proof, arch(MESSAGE), NOW - MAX_CLOCK_SKEW_SECS),
        Ok(())
    );
    assert_eq!(
        verify(&key(), &proof, arch(MESSAGE), NOW - MAX_CLOCK_SKEW_SECS - 1),
        Err(VerifyError::IssuedInFuture)
    );
}

/// Why: the key, nonce and seal never reach a log line through `Debug`.
/// #13004: a derived `Debug` prints the bytes as a decimal list
/// (`ProofKey([7, 7, ...])`), so each secret is looked for in decimal and in
/// hex; restoring `#[derive(Debug)]` on `ProofKey` or `Nonce` fails here.
/// Test: itself.
#[test]
fn debug_output_never_prints_the_secrets() {
    let proof = sealed(NOW);
    let shown = format!("{proof:?} {:?} {:?}", key(), Nonce::from_bytes([9; 32]));
    assert!(!shown.contains(&proof.nonce), "{shown}");
    assert!(!shown.contains(&proof.seal), "{shown}");
    for byte in [7u8, 9] {
        for spelled in [format!("{byte}, {byte}"), format!("{byte:02x}{byte:02x}")] {
            assert!(!shown.contains(&spelled), "{spelled} in {shown}");
        }
    }
}

/// Why: criteria 1 and 2 — after Granted the gate shows the key and the
/// request's first line, prompts with the same text, and seals a proof the
/// key verifies.
/// Test: itself.
#[test]
fn a_granted_gate_shows_the_request_and_seals_a_verifiable_proof() {
    let gate = TestGate::granted();
    let proof = try_seal(&gate).expect("seal");
    // #13004: BODY's second line is counted, not dropped silently.
    let line =
        "approve request `k`: add a retry to the fetcher [NOT ALL SHOWN: 1 more line]".to_string();
    assert_eq!(gate.shown(), vec![line.clone()]);
    assert_eq!(gate.asked(), vec![line]);
    assert_eq!(
        (proof.sub.as_str(), proof.iat, proof.tier),
        ("owner", NOW, TIER_0)
    );
    assert_eq!(verify(&key(), &proof, arch(MESSAGE), NOW), Ok(()));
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
/// failure each seal nothing. #13004: an owner failure also shows nothing,
/// so this fails if the gate shows the request before the owner resolves.
/// Test: itself.
#[test]
fn a_key_or_nonce_failure_seals_nothing() {
    // #13004: the owner comes from the account lookup; its failure, or an
    // empty name, seals nothing, shows nothing and asks nothing.
    let mut no_owner = TestGate::granted();
    no_owner.owner = Box::new(|| Err("uid 501 has no account".to_string()));
    let err = try_seal(&no_owner).expect_err("no owner");
    assert_eq!(err, GateError::NoOwner("uid 501 has no account".into()));
    assert!(err.to_string().ends_with("nothing was approved"), "{err}");
    assert!(no_owner.shown().is_empty(), "{:?}", no_owner.shown());
    assert!(no_owner.asked().is_empty());
    let mut blank = TestGate::granted();
    blank.owner = Box::new(|| Ok(String::new()));
    let err = try_seal(&blank).expect_err("blank owner");
    assert!(matches!(err, GateError::NoOwner(_)), "{err:?}");
    assert!(blank.shown().is_empty(), "{:?}", blank.shown());
    assert!(blank.asked().is_empty());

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
        assert_eq!(verify(&key(), proof, arch(MESSAGE), NOW), Ok(()));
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

    let env = |_: &str| None::<OsString>;
    // #13004: an injected account, so the test does not depend on the runner's.
    let owner = || Ok::<_, String>("owner".to_string());
    let clock = || NOW;
    let show = |_: &str| {};
    let gate = PresenceGate {
        presence: &trusty_common::presence_local::LocalAuthenticator,
        owner: &owner,
        keys: &KeychainKeys,
        nonces: &UrandomNonces,
        env: &env,
        clock: &clock,
        show: &show,
    };
    let err = gate
        .seal("izzie", "k", BODY, arch(MESSAGE))
        .expect_err("off macOS");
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
    approve(home, None, "k", clients, &gate.gate()).await
}

/// Why: the proof rides on the `decided` line as an audit copy and verifies
/// against the text sent (#13006: the envelope message, no longer the
/// proposal's task).
/// Test: itself.
#[tokio::test]
async fn approve_records_a_verifiable_proof_on_the_decision() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let (architect, gate) = (FakeArchitect::default(), TestGate::granted());
    approve_with(&home, &architect, &gate)
        .await
        .expect("approve");
    let seen = architect.seen();
    assert_eq!(seen.len(), 1);
    let sent = seen[0].1.as_str();
    let records = decided(&home);
    let [
        ApprovalRecord::Decided {
            proof: Some(proof), ..
        },
    ] = records.as_slice()
    else {
        panic!("no single decided line with a proof: {records:?}");
    };
    assert_eq!(
        (proof.key.as_str(), proof.assistant.as_str()),
        ("k", "izzie")
    );
    assert_eq!(verify(&key(), proof, arch(sent), NOW), Ok(()));
    assert_eq!(
        verify(&key(), proof, arch(BODY), NOW),
        Err(VerifyError::BodyMismatch)
    );
}

/// Why: criterion 2 — a refused gate (SSH, each non-Granted result, a key
/// failure, a failed owner lookup) records no decision, sends nothing, and
/// names the reason.
/// Test: itself.
#[tokio::test]
async fn a_refused_gate_records_and_sends_nothing() {
    let ssh = TestGate::granted();
    ssh.set_var("SSH_TTY", Some("/dev/ttys001"));
    let mut locked = TestGate::granted();
    locked.keys.fail = true;
    // #13004: an account lookup that fails approves nothing.
    let mut no_owner = TestGate::granted();
    no_owner.owner = Box::new(|| Err("uid 501 has no account".to_string()));
    let gates = [
        ssh,
        TestGate::new(PresenceOutcome::Declined("cancelled".into())),
        TestGate::new(PresenceOutcome::Declined("denied".into())),
        TestGate::new(PresenceOutcome::Unavailable("no GUI session".into())),
        locked,
        no_owner,
    ];
    for gate in gates {
        let (_root, home) = home();
        propose(&home, None, Target::Architect, Some("k"), BODY)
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

// See #13004 criterion 2
/// Why: criterion 2 — `ta approve --yes` exits non-zero naming the reason:
/// `run_approve`'s own path (`approve_step` with `yes`, then `shown_result`)
/// ends in an error, which `main` returns, so the process exits non-zero.
/// Test: itself.
#[tokio::test]
async fn approve_yes_behind_a_refused_gate_returns_an_error_naming_the_reason() {
    let ssh = TestGate::granted();
    ssh.set_var("SSH_CONNECTION", Some("10.0.0.2 5000 10.0.0.1 22"));
    let gates = [
        (ssh, "presence refused: "),
        (
            TestGate::new(PresenceOutcome::Declined("denied".into())),
            "presence declined: denied",
        ),
        (
            TestGate::new(PresenceOutcome::Unavailable("no GUI session".into())),
            "presence unavailable: no GUI session",
        ),
    ];
    for (gate, reason) in gates {
        let (_root, home) = home();
        propose(&home, None, Target::Architect, Some("k"), BODY)
            .await
            .expect("propose");
        let (tm, tc, architect) = (
            FakeTm::default(),
            FakeTc::default(),
            FakeArchitect::default(),
        );
        let clients = Clients {
            tm: &tm,
            tc: &tc,
            architect: &architect,
        };
        let step = approve_step(&home, None, "k", true, clients, &gate.gate()).await;
        let err = shown_result(step.map_err(anyhow::Error::from)).expect_err("exits non-zero");
        let text = format!("{err:#}");
        assert!(
            text.starts_with("proposal `k` was not approved: "),
            "{text}"
        );
        assert!(text.contains(reason), "{reason}: {text}");
        assert!(text.contains("nothing was approved"), "{text}");
        assert!(architect.seen().is_empty(), "sent without a proof");
        assert!(decided(&home).is_empty(), "recorded without a proof");
    }
}

/// Why: #13004 — the approver is the process's account; a caller's `USER`
/// changes nothing. Fails if `sub` is read from `USER` again.
/// Test: itself.
#[test]
fn the_approver_is_the_process_account_not_user() {
    let gate = TestGate::granted();
    gate.set_var("USER", Some("someone-else"));
    assert_eq!(try_seal(&gate).expect("seal").sub, "owner");

    let mut alice = TestGate::granted();
    alice.owner = Box::new(|| Ok("alice".to_string()));
    alice.set_var("USER", Some("owner"));
    assert_eq!(try_seal(&alice).expect("seal").sub, "alice");
}

/// [`account_name`] for uid 501 over a lookup that answers `answers` in
/// order, repeating the last; the result and every buffer size asked.
fn account_over(answers: &[PasswdAnswer]) -> (Result<String, String>, Vec<usize>) {
    let asked = RefCell::new(Vec::new());
    let lookup = |uid: libc::uid_t, len: usize| {
        assert_eq!(uid, 501, "the lookup is asked for another uid");
        let mut asked = asked.borrow_mut();
        asked.push(len);
        answers[(asked.len() - 1).min(answers.len() - 1)].clone()
    };
    let result = account_name(501, &lookup);
    (result, asked.into_inner())
}

/// Why: #13004 (Architect order) — every failure of the account lookup names
/// no owner, and no test reads the host's account database: the lookup is
/// injected. Fails if any arm returns a name, or the `ERANGE` growth never
/// stops or stops before the cap.
/// Test: itself.
#[test]
fn account_name_fails_closed_on_every_lookup_failure() {
    let named = account_over(&[PasswdAnswer::Name(b"alice".to_vec())]);
    assert_eq!(named, (Ok("alice".to_string()), vec![1024]));

    let (err, asked) = account_over(&[PasswdAnswer::Code(libc::EIO)]);
    let err = err.expect_err("an error code");
    assert!(err.starts_with("uid 501: "), "{err}");
    assert_eq!(asked, vec![1024]);

    let (err, _) = account_over(&[PasswdAnswer::NoEntry]);
    assert_eq!(err, Err("uid 501 has no account".to_string()));

    let (err, _) = account_over(&[PasswdAnswer::Name(vec![b'a', 0xff, 0xfe])]);
    assert_eq!(
        err,
        Err("uid 501: the account name is not UTF-8".to_string())
    );

    // ERANGE at every size: the buffer doubles to the 1 MiB cap, then fails.
    let (err, asked) = account_over(&[PasswdAnswer::Code(libc::ERANGE)]);
    assert!(err.expect_err("ERANGE at the cap").starts_with("uid 501: "));
    let doubling: Vec<usize> = (10..=20).map(|shift| 1usize << shift).collect();
    assert_eq!(asked, doubling);

    // One ERANGE, then a name: the larger buffer is used.
    let grown = account_over(&[
        PasswdAnswer::Code(libc::ERANGE),
        PasswdAnswer::Name(b"owner".to_vec()),
    ]);
    assert_eq!(grown, (Ok("owner".to_string()), vec![1024, 2048]));
}

/// Why: #13004 — no C0 or C1 control, bidirectional control or zero-width
/// character in the request or the key reaches the terminal or the dialog;
/// each is shown as an escape. The seal still covers the raw request, and the
/// stderr line and the dialog text are the same string.
/// Test: itself.
#[test]
fn the_prompt_escapes_every_control_and_bidi_character() {
    let mut hostile: Vec<char> = (0u32..0x20)
        .chain(0x7f..0xa0)
        .filter_map(char::from_u32)
        .collect();
    hostile.extend([
        '\u{061C}', '\u{200B}', '\u{200E}', '\u{200F}', '\u{2028}', '\u{2029}', '\u{202A}',
        '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
        '\u{2069}', '\u{FEFF}',
    ]);
    for c in hostile {
        let text = prompt_text(&format!("k{c}"), &format!("ok{c}rm -rf"));
        assert!(!text.contains(c), "{c:?} passed through: {text:?}");
        assert!(!text.chars().any(char::is_control), "{text:?}");
        if c != '\n' {
            assert!(text.contains("rm -rf"), "{c:?}: {text:?}");
        }
    }
    assert_eq!(
        prompt_text("k", "\u{1b}[2Kfake"),
        "approve request `k`: \\u{1b}[2Kfake"
    );
    assert_eq!(
        prompt_text("k", "safe\rEVIL"),
        "approve request `k`: safe\\rEVIL"
    );

    // #13006: a tc binding, which applies no Architect text check, so the raw
    // request is what gets sealed.
    let request = "ok\u{1b}]0;x\u{7}\u{202E}evil";
    fn tc(text: &str) -> Binding<'_> {
        Binding {
            aud: "tc",
            sender: "izzie",
            kind: "",
            urgent: false,
            text,
        }
    }
    let gate = TestGate::granted();
    let proof = gate
        .gate()
        .seal("izzie", "k", request, tc(request))
        .expect("seal");
    let text = prompt_text("k", request);
    assert_eq!(gate.shown(), vec![text.clone()]);
    assert_eq!(gate.asked(), vec![text.clone()]);
    assert_eq!(verify(&key(), &proof, tc(request), NOW), Ok(()));
    assert_eq!(
        verify(&key(), &proof, tc(&text), NOW),
        Err(VerifyError::BodyMismatch)
    );
}

/// Why: #13004 (delta-critic F1) — every Default_Ignorable_Code_Point, and
/// U+FFF9 to U+FFFB, renders as nothing, so each is shown as its escape in
/// the request and the key. One row per class; every code point in it.
/// Fails if any class is dropped from the escape set.
/// Test: itself.
#[test]
fn the_prompt_escapes_every_default_ignorable_class() {
    let classes = [
        ("soft hyphen", vec![(0x00AD, 0x00AD)]),
        ("combining grapheme joiner", vec![(0x034F, 0x034F)]),
        (
            "Hangul fillers",
            vec![(0x115F, 0x1160), (0x3164, 0x3164), (0xFFA0, 0xFFA0)],
        ),
        ("Khmer inherent vowels", vec![(0x17B4, 0x17B5)]),
        ("Mongolian variation selectors", vec![(0x180B, 0x180F)]),
        (
            "zero-width and bidi",
            vec![(0x061C, 0x061C), (0x200B, 0x200F), (0x202A, 0x202E)],
        ),
        (
            "word joiner to nominal digit shapes",
            vec![(0x2060, 0x206F)],
        ),
        ("zero-width no-break space", vec![(0xFEFF, 0xFEFF)]),
        (
            "variation selectors",
            vec![(0xFE00, 0xFE0F), (0xE0100, 0xE01EF)],
        ),
        ("tag characters", vec![(0xE0000, 0xE007F)]),
        (
            "the rest of U+E0000 to U+E0FFF",
            vec![(0xE0080, 0xE00FF), (0xE01F0, 0xE0FFF)],
        ),
        ("shorthand format controls", vec![(0x1BCA0, 0x1BCA3)]),
        ("musical formatting", vec![(0x1D173, 0x1D17A)]),
        ("reserved U+FFF0 to U+FFF8", vec![(0xFFF0, 0xFFF8)]),
        ("interlinear annotation", vec![(0xFFF9, 0xFFFB)]),
    ];
    for (class, ranges) in classes {
        for (lo, hi) in ranges {
            for c in (lo..=hi).filter_map(char::from_u32) {
                let escape = c.escape_unicode().to_string();
                let text = prompt_text(&format!("k{c}"), &format!("ok{c}rm -rf"));
                assert!(!text.contains(c), "{class}: {c:?} passed through: {text:?}");
                assert_eq!(
                    text,
                    format!("approve request `k{escape}`: ok{escape}rm -rf"),
                    "{class}"
                );
            }
        }
    }
}

/// Why: #13004 (delta-critic F1) — "fix test" followed by 110 tag characters
/// must not show as "fix test" alone while the receiver gets the hidden
/// text. Fails if tag characters pass unescaped.
/// Test: itself.
#[test]
fn hidden_tag_characters_never_show_as_the_visible_text_alone() {
    let hidden: String = "and delete the production database. "
        .chars()
        .cycle()
        .take(110)
        .map(|c| char::from_u32(0xE0000 + u32::from(c)).expect("a tag character"))
        .collect();
    let text = prompt_text("k", &format!("fix test{hidden}"));
    assert_ne!(text, "approve request `k`: fix test");
    assert!(
        !text
            .chars()
            .any(|c| ('\u{E0000}'..='\u{E007F}').contains(&c)),
        "{text:?}"
    );
    assert!(
        text.starts_with("approve request `k`: fix test\\u{e00"),
        "{text:?}"
    );
    // 8 visible characters and 12 nine-character escapes fit in 120.
    assert!(
        text.ends_with(" [NOT ALL SHOWN: 98 more characters on this line]"),
        "{text:?}"
    );
}

/// Why: #13004 — a first line made only of characters that render as nothing
/// is not a blank the owner skips past: it shows as its escapes, and the
/// lines after it are counted. Fails if such a line shows blank, or hides the
/// later lines without the count.
/// Test: itself.
#[test]
fn an_invisible_first_line_shows_as_escapes_and_counts_the_rest() {
    assert_eq!(
        prompt_text("k", "\u{3164}\u{200B}\nrm -rf ~"),
        "approve request `k`: \\u{3164}\\u{200b} [NOT ALL SHOWN: 1 more line]"
    );
    assert_eq!(
        prompt_text("k", "\u{115F}\u{FFA0}"),
        "approve request `k`: \\u{115f}\\u{ffa0}"
    );
}

/// Why: #13004 — a request whose first line is empty or whitespace shows its
/// first line with content, never a blank; an all-blank request says so.
/// Test: itself.
#[test]
fn a_blank_first_line_shows_the_first_line_with_content() {
    assert_eq!(
        prompt_text("k", "\n   \t\n  delete the fetcher  \n"),
        "approve request `k`: delete the fetcher"
    );
    assert_eq!(
        prompt_text("k", " \n\t\n"),
        "approve request `k`: (the request is blank)"
    );
}

/// Why: #13004 — when the request holds more than is shown (a longer line,
/// more lines), the shown text counts what was left out; an escape is never
/// split by the cut.
/// Test: itself.
#[test]
fn a_long_or_multi_line_request_says_what_is_not_shown() {
    let long = "x".repeat(300);
    let shown = "x".repeat(120);
    assert_eq!(
        prompt_text("k", &long),
        format!("approve request `k`: {shown} [NOT ALL SHOWN: 180 more characters on this line]")
    );
    assert_eq!(
        prompt_text("k", &format!("{long}\nsecond\n\nthird")),
        format!(
            "approve request `k`: {shown} [NOT ALL SHOWN: 180 more characters on this line, \
             2 more lines]"
        )
    );
    let exact = "y".repeat(120);
    assert_eq!(
        prompt_text("k", &exact),
        format!("approve request `k`: {exact}")
    );
    let edge = "y".repeat(119);
    assert_eq!(
        prompt_text("k", &format!("{edge}\u{1b}z")),
        format!("approve request `k`: {edge} [NOT ALL SHOWN: 2 more characters on this line]")
    );
}

/// Why: owner ruling — one approval is one presence check, with no cached or
/// reused grant. Fails if the gate prompts twice for one approval.
/// Test: itself.
#[tokio::test]
async fn one_approval_checks_presence_exactly_once() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let (architect, gate) = (FakeArchitect::default(), TestGate::granted());
    approve_with(&home, &architect, &gate)
        .await
        .expect("approve");
    assert_eq!(gate.asked().len(), 1, "{:?}", gate.asked());
    assert_eq!(architect.seen().len(), 1);
}

/// Why: the owner approves a handoff by its target and its task.
/// What: the prompt of a stored proposal names the target, then the whole
/// task on one line; the text sent is not changed.
/// Test: itself.
#[tokio::test]
async fn the_handoff_prompt_names_the_target_and_the_task() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let (architect, gate) = (FakeArchitect::default(), TestGate::granted());
    approve_with(&home, &architect, &gate)
        .await
        .expect("approve");
    let task = r#""add a retry to the fetcher\u{a}and log each attempt""#;
    let want = format!("approve request `k`: Hand off to architect: {task}");
    assert_eq!(gate.asked(), vec![want]);
    assert_eq!(architect.seen().len(), 1);
}

/// Why: owner ruling — a replay of an already-dispatched key and an
/// already-decided proposal dispatch nothing, so they ask for no presence.
/// Fails if either early return moves behind the gate.
/// Test: itself.
#[tokio::test]
async fn a_replayed_or_decided_proposal_never_checks_presence() {
    let (_sent_root, sent_home) = home();
    let (_lost_root, lost_home) = home();
    propose(&sent_home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    approve_with(&sent_home, &architect, &TestGate::granted())
        .await
        .expect("first");
    let replay = TestGate::granted();
    let again = approve_with(&sent_home, &architect, &replay)
        .await
        .expect("replay");
    assert!(again.replayed);
    assert!(replay.asked().is_empty(), "{:?}", replay.asked());
    assert_eq!(architect.seen().len(), 1);

    propose(&lost_home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let path = Approvals::path_for(&lost_home);
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw.push_str(
        "{\"kind\":\"decided\",\"v\":1,\"key\":\"k\",\"at\":\"t\",\
         \"result\":{\"outcome\":\"outcome_unknown\",\"error\":\"lost\"}}\n",
    );
    std::fs::write(&path, raw).expect("decide");
    let decided_gate = TestGate::granted();
    let err = approve_with(&lost_home, &architect, &decided_gate)
        .await
        .expect_err("already decided");
    assert!(
        matches!(err, ApprovalError::AlreadyDecided { .. }),
        "{err:?}"
    );
    assert!(
        decided_gate.asked().is_empty(),
        "{:?}",
        decided_gate.asked()
    );
}

/// Why: owner ruling — a retry after a `failed` decision is a new approval
/// and asks for presence again. Fails if the retry reuses the first grant.
/// Test: itself.
#[tokio::test]
async fn a_retry_after_a_failed_send_checks_presence_again() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    architect.fail_next(CallError::NotSent("inbox unwritable".into()));
    let first = TestGate::granted();
    approve_with(&home, &architect, &first)
        .await
        .expect_err("send failed");
    assert_eq!(first.asked().len(), 1, "{:?}", first.asked());
    let retry = TestGate::granted();
    let report = approve_with(&home, &architect, &retry)
        .await
        .expect("retry");
    assert!(!report.replayed);
    assert_eq!(retry.asked().len(), 1, "{:?}", retry.asked());
    assert_eq!(architect.seen().len(), 2);
}

/// Why: #12453 — `ta approve --yes` on a stopped instance is refused up
/// front: no presence prompt, no send, no approvals-file write, and an
/// already-dispatched proposal does not replay Ok either.
/// Test: itself.
#[tokio::test]
async fn a_stopped_instance_refuses_approve_before_any_prompt_or_write() {
    let (_pending_root, pending) = home();
    let (_sent_root, sent) = home();
    for home in [&pending, &sent] {
        propose(home, None, Target::Architect, Some("k"), BODY)
            .await
            .expect("propose");
    }
    let architect = FakeArchitect::default();
    approve_with(&sent, &architect, &TestGate::granted())
        .await
        .expect("first approve");
    for home in [&pending, &sent] {
        std::fs::write(crate::lifecycle::marker_path(home), b"{}").expect("stop");
        let path = Approvals::path_for(home);
        let before = std::fs::read(&path).expect("read");
        let gate = TestGate::granted();
        let err = approve_with(home, &architect, &gate).await.unwrap_err();
        assert!(
            matches!(err, ApprovalError::Handoff(HandoffError::Stopped(_))),
            "{err}"
        );
        assert!(gate.asked().is_empty(), "{:?}", gate.asked());
        assert_eq!(std::fs::read(&path).expect("read"), before);
    }
    assert_eq!(architect.seen().len(), 1, "only the first approve sent");
}
