//! Proof v2 (#13006, Df0 slice D2): what the seal binds, how the proof
//! travels to the Architect, the published vectors, and every refusal. No
//! test prompts, reads the login Keychain or reaches a real Architect.

use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::super::approval_gate::GateError;
use super::super::approvals::{ApprovalError, ApprovalRecord, Approvals, approve, propose};
use super::super::architect::{SEND_KIND, send_args};
use super::super::proof::{
    AUDIENCE, ApprovalProof, Binding, Claims, MAX_PROOF_BYTES, Nonce, PROOF_LIFETIME_SECS,
    ProofError, ProofKey, VerifyError, body_sha256, canonical, seal, verify,
};
use super::super::{CallError, Clients, HandoffError, HandoffReport, Ledger, Target};
use super::proof_tests::{MESSAGE, arch};
use super::{FakeArchitect, FakeTc, FakeTm, NOW, TEST_KEY, TestGate, home};
use crate::assistants::AssistantHome;

const BODY: &str = "add a retry to the fetcher\nand log each attempt";

fn key() -> ProofKey {
    ProofKey::from_bytes(TEST_KEY)
}

/// Lower-case hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A binding of `text` for audience `aud`, sent by `izzie` with no kind.
fn other<'a>(aud: &'static str, text: &'a str) -> Binding<'a> {
    Binding {
        aud,
        sender: "izzie",
        kind: "",
        urgent: false,
        text,
    }
}

/// Seal `binding` under [`TEST_KEY`] for key `k` at `iat` [`NOW`], with the
/// account `sub`.
fn seal_as(sub: &str, binding: Binding<'_>) -> Result<ApprovalProof, ProofError> {
    let nonce = Nonce::from_bytes([9; 32]);
    let claims = Claims {
        sub,
        assistant: "izzie",
        key: "k",
        iat: NOW,
        nonce: &nonce,
    };
    seal(&key(), claims, binding)
}

/// Recompute `p.seal` over its fields under [`TEST_KEY`], independently of
/// `proof::seal`, so a field `seal` never writes can be tested.
fn reseal(p: &mut ApprovalProof) {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&TEST_KEY).expect("a 32-byte key");
    mac.update(&canonical(p));
    p.seal = hex(&mac.finalize().into_bytes());
}

/// Approve `key` behind `gate`, with an Architect fake that records sends.
async fn approve_with(
    home: &AssistantHome,
    architect: &FakeArchitect,
    gate: &TestGate,
    key: &str,
) -> Result<HandoffReport, ApprovalError> {
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect,
    };
    approve(home, None, key, clients, &gate.gate()).await
}

/// Every proof on a `decided` line of `home`'s approvals ledger.
fn decided_proofs(home: &AssistantHome) -> Vec<Option<ApprovalProof>> {
    let Ok(raw) = std::fs::read_to_string(Approvals::path_for(home)) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<ApprovalRecord>(l).ok())
        .filter_map(|r| match r {
            ApprovalRecord::Decided { proof, .. } => Some(proof),
            ApprovalRecord::Proposed { .. } => None,
        })
        .collect()
}

/// The proof a wire string carries.
fn parse(wire: &str) -> ApprovalProof {
    serde_json::from_str(wire).expect("a proof")
}

/// Why: #13006 criterion 1 — the seal covers the exact text handed to the
/// client, envelope included: `body_sha256` is the hash of the sent text,
/// not of the proposal's task, and one changed byte of the envelope outside
/// the task fails. The proof sent equals the audit copy on `decided`.
/// Test: itself.
#[tokio::test]
async fn the_seal_covers_the_envelope_handed_to_the_client() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let (architect, gate) = (FakeArchitect::default(), TestGate::granted());
    approve_with(&home, &architect, &gate, "k")
        .await
        .expect("approve");
    let (sender, sent) = architect.seen()[0].clone();
    let wire = architect.proofs()[0].clone().expect("a proof was sent");
    let proof = parse(&wire);
    assert_eq!(proof.body_sha256, body_sha256(&sent));
    assert_ne!(proof.body_sha256, body_sha256(BODY));
    assert!(sent.ends_with(&format!("request:\n{BODY}")), "{sent}");
    let bound = Binding {
        aud: AUDIENCE,
        sender: &sender,
        kind: SEND_KIND,
        urgent: false,
        text: &sent,
    };
    assert_eq!(verify(&key(), &proof, bound, NOW), Ok(()));

    let tampered = sent.replacen("channel: ta-ask\n", "channel: ta-asK\n", 1);
    assert_ne!(tampered, sent);
    assert!(tampered.ends_with(&format!("request:\n{BODY}")));
    let moved = Binding {
        text: &tampered,
        ..bound
    };
    assert_eq!(
        verify(&key(), &proof, moved, NOW),
        Err(VerifyError::BodyMismatch)
    );
    // #13006: the `decided` line is an audit copy of the proof sent.
    assert_eq!(decided_proofs(&home), vec![Some(proof)]);
}

/// Why: #13006 criterion 1 — `aud` is set per target, so a proof sealed for
/// the Architect fails at tm or tc, and one sealed for tc fails at the
/// Architect.
/// Test: itself.
#[test]
fn a_proof_for_the_architect_fails_at_another_audience() {
    let proof = seal_as("owner", arch(MESSAGE)).expect("seal");
    assert_eq!(proof.aud, "architect");
    for aud in ["tm", "tc"] {
        let elsewhere = Binding {
            aud,
            ..arch(MESSAGE)
        };
        assert_eq!(
            verify(&key(), &proof, elsewhere, NOW),
            Err(VerifyError::WrongAudience),
            "{aud}"
        );
    }
    let for_tc = seal_as("owner", other("tc", MESSAGE)).expect("seal");
    let at_architect = Binding {
        aud: AUDIENCE,
        ..other("tc", MESSAGE)
    };
    assert_eq!(
        verify(&key(), &for_tc, at_architect, NOW),
        Err(VerifyError::WrongAudience)
    );
    let mut renamed = proof.clone();
    renamed.sender = "someone".into();
    reseal(&mut renamed);
    assert_eq!(
        verify(&key(), &renamed, arch(MESSAGE), NOW),
        Err(VerifyError::BindingMismatch)
    );
}

/// Why: #13006 criterion 3 — at the client boundary the `architect_send`
/// arguments carry `proof` as a JSON string equal to the sealed proof, with
/// `text`, `sender` and `kind` as in D1; without a proof the arguments are
/// exactly D1's.
/// Test: itself.
#[test]
fn the_send_arguments_carry_the_proof_as_a_string() {
    let proof = seal_as("owner", arch(MESSAGE)).expect("seal");
    let wire = proof.to_wire().expect("wire");
    let args = send_args("izzie", MESSAGE, Some(&wire));
    assert_eq!(args["proof"], Value::String(wire.clone()));
    let carried = args["proof"].as_str().expect("a string");
    assert_eq!(parse(carried), proof);
    assert_eq!(
        (&args["text"], &args["sender"], &args["kind"]),
        (&json!(MESSAGE), &json!("izzie"), &json!("question"))
    );
    assert!(args.get("urgent").is_none(), "{args}");
    assert_eq!(args.as_object().map(|m| m.len()), Some(4));
    assert_eq!(
        send_args("izzie", MESSAGE, None),
        json!({ "kind": "question", "sender": "izzie", "text": MESSAGE })
    );
}

/// Why: #13006 — the wire form is the compact JSON of every field once,
/// within [`MAX_PROOF_BYTES`], and parses back to the same proof.
/// Test: itself.
#[test]
fn the_wire_form_is_the_compact_proof() {
    let proof = seal_as("owner", arch(MESSAGE)).expect("seal");
    let wire = proof.to_wire().expect("wire");
    assert_eq!(wire, serde_json::to_string(&proof).expect("json"));
    assert!(!wire.contains(": ") && !wire.contains('\n'), "{wire}");
    assert!(wire.len() <= MAX_PROOF_BYTES);
    assert_eq!(parse(&wire), proof);
    let value: Value = serde_json::from_str(&wire).expect("json");
    assert_eq!(value.as_object().map(|m| m.len()), Some(15));
}

/// Why: #13006 criterion 4 — the proof is sealed before each dispatch, so a
/// retry after a failed send carries a new nonce, and the proof never makes
/// the handoff ledger see a different task (no `KeyConflict`).
/// Test: itself.
#[tokio::test]
async fn a_retry_carries_a_fresh_proof_and_no_key_conflict() {
    let (_root, home) = home();
    propose(&home, None, Target::Architect, Some("k"), BODY)
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    architect.fail_next(CallError::NotSent("inbox unwritable".into()));
    let err = approve_with(&home, &architect, &TestGate::granted(), "k")
        .await
        .expect_err("send failed");
    assert!(
        matches!(err, ApprovalError::Handoff(HandoffError::Failed { .. })),
        "{err:?}"
    );
    let retry = approve_with(&home, &architect, &TestGate::granted(), "k")
        .await
        .expect("retry, not a key conflict");
    assert!(!retry.replayed);
    let seen = architect.seen();
    let proofs: Vec<ApprovalProof> = architect
        .proofs()
        .iter()
        .map(|p| parse(p.as_deref().expect("each send carries a proof")))
        .collect();
    assert_eq!((seen.len(), proofs.len()), (2, 2));
    assert_eq!(seen[0], seen[1], "the text sent changed between attempts");
    assert_ne!(proofs[0].nonce, proofs[1].nonce);
    for (proof, (_, text)) in proofs.iter().zip(&seen) {
        assert_eq!(verify(&key(), proof, arch(text), NOW), Ok(()));
    }
}

/// The TEST-ONLY vector key: bytes 0x01 to 0x20. Never a real key.
const VECTOR_KEY: [u8; 32] = [
    0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10,
    0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20,
];

/// The vector nonce: bytes 0xa0 to 0xbf.
const VECTOR_NONCE: [u8; 32] = [
    0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf,
];

/// The vector message, as `architect_send` would carry it.
const VECTOR_MESSAGE: &str =
    "assistant: izzie\nkey: k-1\nrequest:\nadd a retry to the fetcher, caf\u{e9}\n";

/// The vector account: two bytes for its first character.
const VECTOR_SUB: &str = "\u{f6}wner";

/// The vector binding of `text` with the given call fields.
fn vector_binding<'a>(aud: &'a str, sender: &'a str, kind: &'a str, urgent: bool) -> Binding<'a> {
    Binding {
        aud,
        sender,
        kind,
        urgent,
        text: VECTOR_MESSAGE,
    }
}

/// The vector proof for `binding`.
fn vector_proof(binding: Binding<'_>) -> ApprovalProof {
    let nonce = Nonce::from_bytes(VECTOR_NONCE);
    let claims = Claims {
        sub: VECTOR_SUB,
        assistant: "izzie",
        key: "k-1",
        iat: 1_700_000_000,
        nonce: &nonce,
    };
    seal(&ProofKey::from_bytes(VECTOR_KEY), claims, binding).expect("seal")
}

/// The published seal; computed by `/tmp/ta-13006-d2-r1/vectors.py`
/// (Python 3 stdlib `hmac` and `hashlib`), not by the code under test.
const VECTOR_SEAL: &str = "e33378f6dc04befffbf369a5583a5899eeed8bca4052553c894e698a338ed612";

/// Why: #13006 criterion 5 — published vectors the verifying side can
/// reproduce: the exact canonical bytes, `body_sha256` and `seal` for a
/// fixed key, message, nonce and `iat`, computed by an independent script.
/// Test: itself.
#[test]
fn the_published_vector_seals_byte_for_byte() {
    assert_eq!(
        hex(VECTOR_MESSAGE.as_bytes()),
        concat!(
            "617373697374616e743a20697a7a69650a6b65793a206b2d310a726571756573743a0a61",
            "6464206120726574727920746f2074686520666574636865722c20636166c3a90a",
        )
    );
    let proof = vector_proof(vector_binding("architect", "izzie", "question", false));
    assert_eq!(
        hex(&canonical(&proof)),
        concat!(
            "7472757374792d617373697374616e74732e617070726f76616c2d70726f6f660a763d31",
            "3a320a6175643d393a6172636869746563740a7375623d363ac3b6776e65720a61737369",
            "7374616e743d353a697a7a69650a6b65793d333a6b2d310a6961743d31303a3137303030",
            "30303030300a6578703d31303a313730303030303132300a6e6f6e63653d36343a613061",
            "316132613361346135613661376138613961616162616361646165616662306231623262",
            "336234623562366237623862396261626262636264626562660a746965723d313a300a6d",
            "6574686f643d353a6c6f63616c0a73656e6465723d353a697a7a69650a6b696e643d383a",
            "7175657374696f6e0a757267656e743d313a300a626f64795f7368613235363d36343a37",
            "313463623462653862653066343132643133383631393962373332323261383433343633",
            "3731346666643933363464333936356662653239666131613636330a",
        )
    );
    assert_eq!(
        proof.body_sha256,
        "714cb4be8be0f412d1386199b73222a843463714ffd9364d3965fbe29fa1a663"
    );
    assert_eq!(proof.seal, VECTOR_SEAL);
    assert_eq!(proof.exp - proof.iat, PROOF_LIFETIME_SECS);
}

/// Why: #13006 criterion 5 — the four negative vectors: changing `aud`,
/// `sender`, `kind` or `urgent` changes the seal to the script's value, and
/// the published seal no longer verifies the changed proof.
/// Test: itself.
#[test]
fn the_vector_fails_when_a_bound_field_changes() {
    let vector_key = ProofKey::from_bytes(VECTOR_KEY);
    let published = vector_proof(vector_binding("architect", "izzie", "question", false));
    let cases = [
        (
            "aud=tm",
            vector_binding("tm", "izzie", "question", false),
            "3fdca5d95f089de7280e3aa8ebc7a9e68d85003b21dacbc73704408efb23a019",
        ),
        (
            "sender=izzie2",
            vector_binding("architect", "izzie2", "question", false),
            "c007c86753733b45e8c9e675076d94aee366ea6d02ecbc93eeba407aefd51844",
        ),
        (
            "kind=fyi",
            vector_binding("architect", "izzie", "fyi", false),
            "f89761b219d31f6cdaa46dc4589e355677d6ea719e649557030bf41c45f5c27d",
        ),
        (
            "urgent=1",
            vector_binding("architect", "izzie", "question", true),
            "a0c3c61b20805d7682bd7b14d8c9b780952e8cda5309f078c87983e2a4b31e6c",
        ),
    ];
    for (case, binding, script_seal) in cases {
        let resealed = vector_proof(binding);
        assert_eq!(resealed.seal, script_seal, "{case}");
        let mut forged = resealed;
        forged.seal = VECTOR_SEAL.to_string();
        assert_eq!(
            verify(&vector_key, &forged, binding, 1_700_000_000),
            Err(VerifyError::BadSeal),
            "{case}"
        );
    }
    assert_eq!(
        verify(
            &vector_key,
            &published,
            vector_binding("architect", "izzie", "question", false),
            1_700_000_000
        ),
        Ok(())
    );
}

/// Why: #13006 criterion 6 — a v1 proof is `UnsupportedVersion`, whether it
/// is a D1-era audit line (no `sender`, `kind` or `urgent`) or a v1 proof
/// with a valid seal.
/// Test: itself.
#[test]
fn a_v1_proof_is_rejected() {
    let mut v1 = seal_as("owner", arch(MESSAGE)).expect("seal");
    v1.v = 1;
    reseal(&mut v1);
    assert_eq!(
        verify(&key(), &v1, arch(MESSAGE), NOW),
        Err(VerifyError::UnsupportedVersion)
    );
    let d1_line = format!(
        "{{\"v\":1,\"aud\":\"architect\",\"sub\":\"owner\",\"assistant\":\"izzie\",\
         \"key\":\"k\",\"iat\":{NOW},\"exp\":{},\"nonce\":\"{}\",\"tier\":0,\
         \"method\":\"local\",\"body_sha256\":\"{}\",\"seal\":\"{}\"}}",
        NOW + 600,
        "09".repeat(32),
        body_sha256(BODY),
        "00".repeat(32),
    );
    let d1: ApprovalProof = serde_json::from_str(&d1_line).expect("a D1 line still parses");
    assert_eq!(
        verify(&key(), &d1, arch(BODY), NOW),
        Err(VerifyError::UnsupportedVersion)
    );
}

/// Why: #13006 criterion 6 — a correctly sealed proof whose `exp - iat` is
/// not exactly 120 is `BadLifetime`, D1's 600 included.
/// Test: itself.
#[test]
fn a_lifetime_other_than_120_is_rejected() {
    assert_eq!(PROOF_LIFETIME_SECS, 120);
    for lifetime in [600, 121, 119] {
        let mut proof = seal_as("owner", arch(MESSAGE)).expect("seal");
        proof.exp = proof.iat + lifetime;
        reseal(&mut proof);
        assert_eq!(
            verify(&key(), &proof, arch(MESSAGE), NOW),
            Err(VerifyError::BadLifetime),
            "{lifetime}"
        );
    }
}

/// Why: #13006 — an Architect proof names only a key of 1 to 128 bytes of
/// printable ASCII without space; any other key is never sealed for the
/// Architect, and the gate refuses it before it asks the owner. The rule is
/// the Architect's only (tm and tc: `a_key_with_a_space_is_approved_and_dispatched_for_tm`).
/// Test: itself.
#[test]
fn a_key_outside_printable_ascii_is_never_sealed() {
    let long = "a".repeat(129);
    for bad in [
        "",
        "a b",
        "k\u{e4}",
        "k\u{202e}",
        "k\u{2028}",
        long.as_str(),
    ] {
        // #13006: the key rule binds the Architect only.
        let binding = arch(MESSAGE);
        let nonce = Nonce::from_bytes([9; 32]);
        let claims = Claims {
            sub: "owner",
            assistant: "izzie",
            key: bad,
            iat: NOW,
            nonce: &nonce,
        };
        let err = seal(&key(), claims, binding).expect_err("refused");
        assert!(matches!(err, ProofError::BadKey(_)), "{bad:?}: {err:?}");
        let gate = TestGate::granted();
        let err = gate
            .gate()
            .seal("izzie", bad, BODY, binding)
            .expect_err("refused");
        assert!(
            matches!(err, GateError::Seal(ProofError::BadKey(_))),
            "{err:?}"
        );
        assert!(gate.asked().is_empty(), "{bad:?}: the owner was asked");
    }
    let edge = "~".repeat(128);
    let nonce = Nonce::from_bytes([9; 32]);
    let claims = Claims {
        sub: "owner",
        assistant: "izzie",
        key: &edge,
        iat: NOW,
        nonce: &nonce,
    };
    let text = format!("key: {edge}\nrequest:\n{BODY}");
    seal(&key(), claims, arch(&text)).expect("128 bytes of `~` is a key");
}

/// Why: #13006 — the receiver reads the key from the first `key: ` line,
/// which must name this key byte for byte before `request:`; a text where
/// that fails, or that the Architect would refuse, is never sealed and the
/// owner is never asked.
/// Test: itself.
#[test]
fn a_text_breaking_the_key_line_rule_is_never_sealed() {
    let broken = [
        BODY,
        "assistant: izzie\nrequest:\nkey: k\n",
        "key: k2\nkey: k\nrequest:\nx",
        "key: kk\nrequest:\nx",
        "key: k \nrequest:\nx",
        "key: k\r\nrequest:\nx",
        "key: k\n",
        "key: k\nrequest: \nx",
    ];
    for text in broken {
        let gate = TestGate::granted();
        let err = gate
            .gate()
            .seal("izzie", "k", BODY, arch(text))
            .expect_err("refused");
        assert!(
            matches!(err, GateError::Seal(ProofError::KeyLine(_))),
            "{text:?}: {err:?}"
        );
        assert!(gate.asked().is_empty(), "{text:?}: the owner was asked");
    }
    let bell = format!("key: k\nrequest:\nring{}", char::from(7u8));
    let long = format!("key: k\nrequest:\n{}", "x".repeat(4000));
    for text in [bell.as_str(), long.as_str()] {
        let err = seal_as("owner", arch(text)).expect_err("refused");
        assert!(matches!(err, ProofError::Text(_)), "{err:?}");
    }
    let later = "key: k\nrequest:\nkey: other\n";
    seal_as("owner", arch(later)).expect("a key line inside the request is text");
}

/// Why: #13006 — a proof whose wire form is over [`MAX_PROOF_BYTES`] is
/// refused, never cut.
/// Test: itself.
#[test]
fn a_proof_over_1024_bytes_is_never_sent() {
    let big = "o".repeat(1000);
    let err = seal_as(&big, arch(MESSAGE)).expect_err("too large");
    assert!(
        matches!(err, ProofError::TooLarge(n) if n > MAX_PROOF_BYTES),
        "{err:?}"
    );
}

/// Why: #13006 criterion 7, the Fail-Open Check — a key outside the allowed
/// set, a proof over 1024 bytes and a key-store failure each send nothing,
/// with or without a proof, record no decision, and give the owner a
/// failure, not an approved send.
/// Test: itself.
#[tokio::test]
async fn every_refusal_sends_nothing_and_records_nothing() {
    let mut huge = TestGate::granted();
    huge.owner = Box::new(|| Ok("o".repeat(1000)));
    let mut locked = TestGate::granted();
    locked.keys.fail = true;
    let cases = [
        ("bad key", TestGate::granted()),
        ("k\u{e4}", TestGate::granted()),
        ("k", huge),
        ("k", locked),
    ];
    for (proposal_key, gate) in cases {
        let (_root, home) = home();
        propose(&home, None, Target::Architect, Some(proposal_key), BODY)
            .await
            .expect("propose");
        let architect = FakeArchitect::default();
        let err = approve_with(&home, &architect, &gate, proposal_key)
            .await
            .expect_err("refused");
        assert!(
            matches!(&err, ApprovalError::NotApproved { key, .. } if key == proposal_key),
            "{err:?}"
        );
        assert!(err.to_string().contains("nothing was approved"), "{err}");
        assert!(architect.seen().is_empty(), "{proposal_key:?}: sent");
        assert!(architect.proofs().is_empty(), "{proposal_key:?}: sent");
        assert!(decided_proofs(&home).is_empty(), "{proposal_key:?}");
        assert!(!Ledger::path_for(&home).exists());
    }
}
