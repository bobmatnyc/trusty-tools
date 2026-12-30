//! #13963 slice 1 Fail-Open Check: every error arm of the `computer_grant`
//! path refuses, records no approval, writes no `.presence` grant and (before
//! the claim) leaves the request in place. Issue ACs 2 and 3.

use std::path::Path;

use super::tests::{NONCE, approve_at, computer_request_for, setup, take_at};
use super::*;
use crate::core::presence;
use crate::core::presence_enrol::{TicketPurpose, mint_ticket};
use crate::core::presence_request::{RequestError, pending_path};
use crate::core::presence_test_support::{
    ARCHITECT, FakeDevice, FakeVerifier, NOW, TTL, architect_alive, grant_files, key, root,
    snapshot,
};
use crate::core::presence_verify::verify_and_grant;

/// A second live app process, for the cross-request arm.
const OTHER: (u32, u64) = (5151, 1_799_995_000);

fn two_alive(pid: u32) -> Option<u64> {
    if pid == OTHER.0 {
        Some(OTHER.1)
    } else {
        architect_alive(pid)
    }
}

/// The refusal left nothing behind: no approval, no grant, files unchanged.
fn nothing_written(
    root: &Path,
    before: &std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    approvals: &ComputerApprovals,
    id: &str,
) {
    assert!(!approvals.holds(id), "an approval was recorded");
    assert!(grant_files(root).is_empty(), "a grant file was written");
    assert_eq!(
        &snapshot(root),
        before,
        "a refusal writes and consumes nothing"
    );
}

/// AC3: a request past its TTL is refused.
#[test]
fn expired_request_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let late = NOW + TTL.as_secs();
    let refused = approve_at(
        &root,
        &ceremonies,
        &phone.sign(&challenge, &pending, 4, true),
        &approvals,
        &architect_alive,
        late,
    );
    assert_eq!(refused, Err(VerifyError::Request(RequestError::Expired)));
    nothing_written(&root, &before, &approvals, &pending.id);
}

/// AC3: an assertion without user verification is refused.
#[test]
fn no_user_verification_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let refused = approve_at(
        &root,
        &ceremonies,
        &phone.sign(&challenge, &pending, 4, false),
        &approvals,
        &architect_alive,
        NOW,
    );
    assert_eq!(refused, Err(VerifyError::UserNotVerified));
    nothing_written(&root, &before, &approvals, &pending.id);
}

/// AC3: a device revoked before it answers is refused.
#[test]
fn revoked_device_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let ticket = mint_ticket(&key(), TicketPurpose::Revoke, "cred-A", NOW).expect("ticket");
    presence_device::revoke(&root, &key(), &ticket, "cred-A", NOW).expect("revoke");
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let refused = approve_at(
        &root,
        &ceremonies,
        &phone.sign(&challenge, &pending, 4, true),
        &approvals,
        &architect_alive,
        NOW,
    );
    assert!(
        matches!(refused, Err(VerifyError::Device(_))),
        "{refused:?}"
    );
    nothing_written(&root, &before, &approvals, &pending.id);
}

/// AC3: a device that was never enrolled is refused.
#[test]
fn unenrolled_device_is_refused_13963() {
    let (_d, root) = root();
    let (_phone, pending, ceremonies, challenge) = setup(&root);
    let stranger = FakeDevice::new("cred-B", 9);
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let refused = approve_at(
        &root,
        &ceremonies,
        &stranger.sign(&challenge, &pending, 4, true),
        &approvals,
        &architect_alive,
        NOW,
    );
    assert!(
        matches!(refused, Err(VerifyError::Device(_))),
        "{refused:?}"
    );
    nothing_written(&root, &before, &approvals, &pending.id);
}

/// AC2 and AC3: an assertion over another request's challenge is refused.
#[test]
fn an_assertion_for_another_requests_challenge_is_refused_13963() {
    let (_d, root) = root();
    let (phone, first, ceremonies, first_challenge) = setup(&root);
    let second = computer_request_for(&root, OTHER, NOW);
    ceremonies
        .begin(&root, &key(), &second.id, NOW)
        .expect("begin second");
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    // Signed over the first challenge, submitted for the second request.
    let mut crossed = phone.sign(&first_challenge, &first, 4, true);
    crossed.request_id = second.id.clone();
    crossed.action_hash = second.action_hash.clone();
    let refused = approve_at(&root, &ceremonies, &crossed, &approvals, &two_alive, NOW);
    assert!(
        matches!(refused, Err(VerifyError::Rejected(_))),
        "{refused:?}"
    );
    nothing_written(&root, &before, &approvals, &second.id);
    assert!(!approvals.holds(&first.id));
}

/// AC2: the same assertion for the same request approves once only; the
/// one approval is taken once.
#[test]
fn a_replayed_assertion_is_refused_and_consumes_nothing_twice_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let assertion = phone.sign(&challenge, &pending, 4, true);
    approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    )
    .expect("first");
    let after_first = snapshot(&root);
    let replay = approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    );
    assert_eq!(replay, Err(VerifyError::NoCeremony));
    assert_eq!(snapshot(&root), after_first);
    take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW).expect("one take");
    assert_eq!(
        take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW),
        Err(TakeError::NotApproved)
    );
    assert!(grant_files(&root).is_empty());
}

/// A counter that did not move forward (a cloned device) is refused.
#[test]
fn counter_regressed_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let refused = approve_at(
        &root,
        &ceremonies,
        &phone.sign(&challenge, &pending, 3, true),
        &approvals,
        &architect_alive,
        NOW,
    );
    assert_eq!(refused, Err(VerifyError::CounterRegressed));
    nothing_written(&root, &before, &approvals, &pending.id);
}

/// A daemon restart drops every challenge and every held approval.
#[test]
fn daemon_restart_drops_ceremony_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let assertion = phone.sign(&challenge, &pending, 4, true);
    let restarted = Ceremonies::new();
    let approvals = ComputerApprovals::new();
    let before = snapshot(&root);
    let refused = approve_at(
        &root,
        &restarted,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    );
    assert_eq!(refused, Err(VerifyError::NoCeremony));
    nothing_written(&root, &before, &approvals, &pending.id);
    // An approval held before a restart is gone after it.
    let old = ComputerApprovals::new();
    approve_at(&root, &ceremonies, &assertion, &old, &architect_alive, NOW).expect("approved");
    let fresh = ComputerApprovals::new();
    assert_eq!(
        take_at(&root, &fresh, &pending.id, NONCE, &architect_alive, NOW),
        Err(TakeError::NotApproved)
    );
}

/// The plan's hazard: a `computer_grant` approval never writes an Architect
/// trust-anchor grant, through either verify path.
#[test]
fn computer_verify_never_writes_an_architect_grant_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let assertion = phone.sign(&challenge, &pending, 4, true);
    let key_fn = || Some(key());
    let env = VerifyEnv {
        root: &root,
        key: &key_fn,
        start_time_of: &architect_alive,
        now: NOW,
    };
    let minted = verify_and_grant(&env, &ceremonies, &FakeVerifier, &assertion);
    assert_eq!(minted, Err(VerifyError::WrongKind));
    assert!(pending_path(&root, &pending.id).expect("path").exists());
    let approvals = ComputerApprovals::new();
    approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    )
    .expect("approved");
    take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW).expect("taken");
    assert!(grant_files(&root).is_empty(), "no `.presence` file");
    assert!(presence::check(&root, &ARCHITECT, || Some(key()), NOW).is_err());
}

/// A take past [`APPROVAL_TTL`] is refused and consumes the approval.
#[test]
fn take_after_the_approval_ttl_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let assertion = phone.sign(&challenge, &pending, 4, true);
    approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    )
    .expect("approved");
    let late = NOW + APPROVAL_TTL.as_secs() + 1;
    let refused = take_at(
        &root,
        &approvals,
        &pending.id,
        NONCE,
        &architect_alive,
        late,
    );
    assert_eq!(refused, Err(TakeError::Expired));
    assert!(!approvals.holds(&pending.id));
}

/// A take after the app exited, or its pid was reused, is refused.
#[test]
fn take_when_the_app_is_gone_is_refused_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let assertion = phone.sign(&challenge, &pending, 4, true);
    approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    )
    .expect("approved");
    let reused = |pid: u32| architect_alive(pid).map(|s| s + 1);
    let refused = take_at(&root, &approvals, &pending.id, NONCE, &reused, NOW);
    assert_eq!(refused, Err(TakeError::ProcessGone));
    assert!(!approvals.holds(&pending.id));
}
