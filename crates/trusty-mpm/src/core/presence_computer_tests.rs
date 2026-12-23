//! #13963 slice 1: the `computer_grant` kind — rendering, bounds, gate,
//! approval and take. The device is the fake HMAC device; the key is the
//! test key, never the Keychain.

use std::path::Path;

use super::*;
use crate::core::presence;
use crate::core::presence_enrol::{TicketPurpose, mint_ticket};
use crate::core::presence_request::{
    self, Pending, RequestError, action_hash, create_computer, pending_path,
};
use crate::core::presence_test_support::{
    ARCHITECT, FakeDevice, FakeVerifier, NOW, TTL, architect_alive, grant_files, key, request,
    root, snapshot,
};
use crate::core::presence_verify::{Challenge, verify_and_grant};

/// A nonce in bounds: 32 lowercase hex characters.
pub(super) const NONCE: &str = "0123456789abcdef0123456789abcdef";

/// A Chrome grant; the app pid is the test's live process.
pub(super) fn grant() -> ComputerGrant {
    ComputerGrant {
        app_name: "Google Chrome".to_owned(),
        bundle_id: "com.google.Chrome".to_owned(),
        tools: vec!["click".to_owned(), "type_text".to_owned()],
        ttl_secs: 1800,
        broker_nonce: NONCE.to_owned(),
    }
}

/// A `computer_grant` request for `target` at `now`.
pub(super) fn computer_request_for(root: &Path, target: (u32, u64), now: u64) -> Pending {
    create_computer(root, &key(), target, grant(), TTL, now).expect("create computer request")
}

/// A `computer_grant` request for the live test process.
pub(super) fn computer_request(root: &Path) -> Pending {
    computer_request_for(root, (ARCHITECT.pid, ARCHITECT.start_time), NOW)
}

/// An enrolled device at counter 3, a computer request, and its challenge.
pub(super) fn setup(root: &Path) -> (FakeDevice, Pending, Ceremonies, Challenge) {
    let phone = FakeDevice::new("cred-A", 1);
    phone.enrol(root, 3);
    let pending = computer_request(root);
    let ceremonies = Ceremonies::new();
    let challenge = ceremonies
        .begin(root, &key(), &pending.id, NOW)
        .expect("begin");
    (phone, pending, ceremonies, challenge)
}

/// `verify_computer` at `now` with the test key and `alive`.
pub(super) fn approve_at(
    root: &Path,
    ceremonies: &Ceremonies,
    assertion: &Assertion,
    approvals: &ComputerApprovals,
    alive: &dyn Fn(u32) -> Option<u64>,
    now: u64,
) -> Result<Approval, VerifyError> {
    let key_fn = || Some(key());
    let env = VerifyEnv {
        root,
        key: &key_fn,
        start_time_of: alive,
        now,
    };
    verify_computer(&env, ceremonies, &FakeVerifier, assertion, approvals)
}

/// `take` at `now` with the test key and `alive`.
pub(super) fn take_at(
    root: &Path,
    approvals: &ComputerApprovals,
    id: &str,
    nonce: &str,
    alive: &dyn Fn(u32) -> Option<u64>,
    now: u64,
) -> Result<Approval, TakeError> {
    let key_fn = || Some(key());
    let env = VerifyEnv {
        root,
        key: &key_fn,
        start_time_of: alive,
        now,
    };
    approvals.take(&env, id, nonce)
}

/// AC1: the approver's text is the daemon's rendering of every field.
#[test]
fn the_action_text_is_rendered_from_every_field_13963() {
    let (_d, root) = root();
    let made = computer_request(&root);
    let expected = format!(
        "computer_grant v1\napp=Google Chrome\nbundle=com.google.Chrome\npid={}\nstart={}\ntools=click,type_text\nttl=1800",
        ARCHITECT.pid, ARCHITECT.start_time
    );
    assert_eq!(made.action, expected);
    assert_eq!(made.action_hash, action_hash(&expected));
    assert_eq!(made.kind(), presence_request::Kind::ComputerGrant);
    let loaded = presence_request::load(&root, &key(), &made.id, NOW).expect("load");
    assert_eq!(loaded, made);
    assert!(!made.action.contains(NONCE), "the nonce is never shown");
}

/// AC1: changing any one field changes the hash the assertion is bound to.
#[test]
fn action_hash_covers_all_fields_13963() {
    let base = grant();
    let hash = |g: &ComputerGrant, pid: u32, start: u64| action_hash(&render(g, pid, start));
    let original = hash(&base, 1, 2);
    let edits: [ComputerGrant; 4] = [
        ComputerGrant {
            app_name: "Safari".to_owned(),
            ..base.clone()
        },
        ComputerGrant {
            bundle_id: "com.apple.Safari".to_owned(),
            ..base.clone()
        },
        ComputerGrant {
            tools: vec!["click".to_owned()],
            ..base.clone()
        },
        ComputerGrant {
            ttl_secs: 60,
            ..base.clone()
        },
    ];
    for edited in &edits {
        assert_ne!(hash(edited, 1, 2), original, "{edited:?}");
    }
    assert_ne!(hash(&base, 3, 2), original, "pid");
    assert_ne!(hash(&base, 1, 3), original, "start time");
}

/// Bounds: a field that could forge a line, or is out of range, refuses
/// and writes nothing.
#[test]
fn out_of_bounds_fields_are_refused_and_write_nothing_13963() {
    let (_d, root) = root();
    let before = snapshot(&root);
    let with = |edit: &dyn Fn(&mut ComputerGrant)| {
        let mut g = grant();
        edit(&mut g);
        g
    };
    let bad = [
        with(&|g| g.app_name = "Chrome\nbundle=com.apple.Terminal".to_owned()),
        with(&|g| g.app_name = " ".to_owned()),
        // #13963: zero-width, separator, bidi and BOM characters.
        with(&|g| g.app_name = "Chrome\u{2028}bundle=com.apple.Terminal".to_owned()),
        with(&|g| g.app_name = "Chrome\u{2029}bundle=com.apple.Terminal".to_owned()),
        with(&|g| g.app_name = "Chr\u{200B}ome".to_owned()),
        with(&|g| g.app_name = "Chrome\u{200F}".to_owned()),
        with(&|g| g.app_name = "\u{202E}emorhC".to_owned()),
        with(&|g| g.app_name = "\u{202A}Chrome".to_owned()),
        with(&|g| g.app_name = "\u{2066}Chrome\u{2069}".to_owned()),
        with(&|g| g.app_name = "\u{FEFF}Chrome".to_owned()),
        with(&|g| g.bundle_id = "com.google\u{200B}.Chrome".to_owned()),
        with(&|g| g.tools = vec!["click\u{202E}".to_owned()]),
        with(&|g| g.app_name = "x".repeat(MAX_APP_NAME + 1)),
        with(&|g| g.bundle_id = "com.google.Chrome\n".to_owned()),
        with(&|g| g.bundle_id = "com google".to_owned()),
        with(&|g| g.bundle_id = "a".repeat(MAX_BUNDLE_ID + 1)),
        with(&|g| g.tools = Vec::new()),
        with(&|g| g.tools = vec!["click,run_shell".to_owned()]),
        with(&|g| g.tools = vec!["t".to_owned(); MAX_TOOLS + 1]),
        with(&|g| g.tools = vec!["x".repeat(MAX_TOOL + 1)]),
        with(&|g| g.ttl_secs = 0),
        with(&|g| g.ttl_secs = MAX_GRANT_TTL_SECS + 1),
        with(&|g| g.broker_nonce = "abc".to_owned()),
        with(&|g| g.broker_nonce = NONCE.to_uppercase()),
    ];
    for g in bad {
        let refused = create_computer(
            &root,
            &key(),
            (ARCHITECT.pid, ARCHITECT.start_time),
            g.clone(),
            TTL,
            NOW,
        );
        assert!(
            matches!(refused, Err(RequestError::OutOfBounds(_))),
            "{g:?}: {refused:?}"
        );
    }
    assert_eq!(snapshot(&root), before);
    let accented = with(&|g| g.app_name = "Café Ünïcode".to_owned());
    assert_eq!(
        accented.validate(),
        Ok(()),
        "plain non-ASCII text is allowed"
    );
}

/// AC3 gate: off by default; on only with an `https://` origin.
#[test]
fn the_gate_is_off_by_default_and_needs_https_13963() {
    let default = PresenceConfig::default();
    assert!(!default.computer_grants);
    assert_eq!(computer_gate(&default), Err(GATE_OFF.to_owned()));
    let on = |origin: Option<&str>| PresenceConfig {
        computer_grants: true,
        rp_origin: origin.map(str::to_owned),
        ..PresenceConfig::default()
    };
    for origin in [
        None,
        Some("http://approver.example.com"),
        Some("approver.example.com"),
    ] {
        assert_eq!(
            computer_gate(&on(origin)),
            Err(GATE_NOT_HTTPS.to_owned()),
            "{origin:?}"
        );
    }
    assert_eq!(
        computer_gate(&on(Some("https://approver.example.com"))),
        Ok(())
    );
    let parsed: crate::core::config::MpmConfig = toml::from_str(
        "[presence]\ncomputer_grants = true\nrp_origin = \"https://approver.example.com\"\n",
    )
    .expect("parse");
    assert_eq!(computer_gate(&parsed.presence), Ok(()));
}

/// The happy path: one approval held, the request consumed, no grant file.
#[test]
fn a_valid_assertion_records_one_approval_and_no_grant_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let approvals = ComputerApprovals::new();
    let assertion = phone.sign(&challenge, &pending, 4, true);
    let approval = approve_at(
        &root,
        &ceremonies,
        &assertion,
        &approvals,
        &architect_alive,
        NOW,
    )
    .expect("approved");
    assert_eq!(approval.grant, grant());
    assert_eq!(approval.pid, ARCHITECT.pid);
    assert_eq!(approval.method, "device:cred-A");
    assert!(approvals.holds(&pending.id));
    assert!(grant_files(&root).is_empty());
    assert!(!pending_path(&root, &pending.id).expect("path").exists());
}

/// AC2: an approval is taken once; the second take gets nothing.
#[test]
fn a_second_take_is_refused_13963() {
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
    let taken = take_at(
        &root,
        &approvals,
        &pending.id,
        NONCE,
        &architect_alive,
        NOW + 1,
    )
    .expect("first take");
    assert_eq!(taken.request_id, pending.id);
    let sealed = taken.sealed(&key());
    assert!(sealed.get("broker_nonce").is_none());
    assert_eq!(sealed["bundle_id"], "com.google.Chrome");
    let again = take_at(
        &root,
        &approvals,
        &pending.id,
        NONCE,
        &architect_alive,
        NOW + 1,
    );
    assert_eq!(again, Err(TakeError::NotApproved));
}

/// A caller without the broker nonce gets nothing and burns nothing.
#[test]
fn take_with_a_wrong_nonce_is_refused_and_keeps_the_approval_13963() {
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
    let wrong = "f".repeat(32);
    let refused = take_at(
        &root,
        &approvals,
        &pending.id,
        &wrong,
        &architect_alive,
        NOW,
    );
    assert_eq!(refused, Err(TakeError::WrongNonce));
    assert!(approvals.holds(&pending.id));
    take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW).expect("the broker");
}

/// A take while the key cannot be read refuses and keeps the approval, so
/// a passing key fault cannot burn it.
#[test]
fn take_without_a_key_keeps_the_approval_13963() {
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
    let no_key = || None;
    let env = VerifyEnv {
        root: &root,
        key: &no_key,
        start_time_of: &architect_alive,
        now: NOW,
    };
    assert_eq!(
        approvals.take(&env, &pending.id, NONCE),
        Err(TakeError::NoKey)
    );
    assert!(approvals.holds(&pending.id));
    take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW).expect("then taken");
}

/// AC3 revoked device: a device revoked after it approved cannot be taken.
#[test]
fn take_after_revoke_is_refused_13963() {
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
    let ticket = mint_ticket(&key(), TicketPurpose::Revoke, "cred-A", NOW).expect("ticket");
    presence_device::revoke(&root, &key(), &ticket, "cred-A", NOW).expect("revoke");
    let refused = take_at(&root, &approvals, &pending.id, NONCE, &architect_alive, NOW);
    assert!(matches!(refused, Err(TakeError::Device(_))), "{refused:?}");
    assert!(!approvals.holds(&pending.id), "consumed, not handed out");
}

/// The hazard both ways: the Architect path refuses a computer request,
/// and the computer path refuses a `claude` request; neither changes a file.
#[test]
fn a_claude_verify_refuses_a_computer_request_13963() {
    let (_d, root) = root();
    let (phone, pending, ceremonies, challenge) = setup(&root);
    let assertion = phone.sign(&challenge, &pending, 4, true);
    let before = snapshot(&root);
    let key_fn = || Some(key());
    let env = VerifyEnv {
        root: &root,
        key: &key_fn,
        start_time_of: &architect_alive,
        now: NOW,
    };
    let refused = verify_and_grant(&env, &ceremonies, &FakeVerifier, &assertion);
    assert_eq!(refused, Err(VerifyError::WrongKind));
    assert_eq!(snapshot(&root), before);
    assert!(presence::check(&root, &ARCHITECT, || Some(key()), NOW).is_err());

    let (_d2, root2) = crate::core::presence_test_support::root();
    let phone2 = FakeDevice::new("cred-A", 1);
    phone2.enrol(&root2, 3);
    let claude = request(&root2, "write config.toml");
    let ceremonies2 = Ceremonies::new();
    let challenge2 = ceremonies2
        .begin(&root2, &key(), &claude.id, NOW)
        .expect("begin");
    let approvals = ComputerApprovals::new();
    let before2 = snapshot(&root2);
    let refused2 = approve_at(
        &root2,
        &ceremonies2,
        &phone2.sign(&challenge2, &claude, 4, true),
        &approvals,
        &architect_alive,
        NOW,
    );
    assert_eq!(refused2, Err(VerifyError::WrongKind));
    assert_eq!(snapshot(&root2), before2);
    assert!(!approvals.holds(&claude.id));
}
