//! #13963 slice 1: the `computer_grant` verbs on the service. The device is
//! SoftToken (real WebAuthn); the key is the test key, never the Keychain.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use webauthn_authenticator_rs::prelude::{Url, WebauthnAuthenticator};
use webauthn_authenticator_rs::softtoken::SoftToken;

use super::super::{Failure, PresenceService};
use crate::core::presence;
use crate::core::presence_computer::{ComputerGrant, GATE_NOT_HTTPS, GATE_OFF, computer_gate};
use crate::core::presence_config::PresenceConfig;
use crate::core::presence_enrol::{TicketPurpose, mint_ticket};
use crate::core::presence_request::create_computer;
use crate::core::presence_test_support::{
    ARCHITECT, NOW, architect_alive, grant_files, key, root, snapshot,
};
use crate::core::presence_webauthn::WebauthnVerifier;

const RP: &str = "approver.example.com";
const ORIGIN: &str = "https://approver.example.com";
const NONCE: &str = "00112233445566778899aabbccddeeff";

fn service(root: &Path, gate: Result<(), String>) -> PresenceService {
    PresenceService::new(
        Some(root.to_path_buf()),
        Box::new(|| Some(key())),
        Box::new(architect_alive),
        Duration::from_secs(300),
        Box::new(|| NOW),
        WebauthnVerifier::new(RP, ORIGIN),
    )
    .with_computer_gate(gate)
}

fn ask_params() -> Value {
    json!({
        "pid": ARCHITECT.pid, "start_time": ARCHITECT.start_time,
        "app_name": "Google Chrome", "bundle_id": "com.google.Chrome",
        "tools": ["click", "type_text"], "ttl_secs": 1800, "broker_nonce": NONCE,
    })
}

fn enrol(s: &PresenceService) -> (SoftToken, String) {
    let mut token = SoftToken::new(true).expect("softtoken").0;
    let ticket = mint_ticket(&key(), TicketPurpose::Enrol, "ipad", NOW).expect("ticket");
    let started = s
        .call("register.start", json!({ "ticket": ticket }))
        .expect("start");
    assert!(
        started.get("incomplete").is_none(),
        "the PR2b-2 note is gone"
    );
    let options = serde_json::from_value(started["options"].clone()).expect("options");
    let response = token
        .do_registration(Url::parse(ORIGIN).expect("url"), options)
        .expect("register");
    let done = s
        .call(
            "register.finish",
            json!({ "ticket": ticket, "credential": response }),
        )
        .expect("finish");
    (
        token,
        done["credential_id"].as_str().expect("id").to_owned(),
    )
}

/// AC1 and AC2 end to end: the approve reply shows every broker field,
/// verify records an approval and mints nothing, take hands it out once,
/// and a replayed assertion is refused.
#[test]
fn a_computer_grant_round_trips_through_the_service_13963() {
    let (_d, root) = root();
    let s = service(&root, Ok(()));
    let (mut token, credential_id) = enrol(&s);
    let asked = s.call("computer.request", ask_params()).expect("request");
    let id = asked["id"].as_str().expect("id").to_owned();
    let approve = s
        .call("approve", json!({ "request_id": id }))
        .expect("approve");
    assert_eq!(approve["kind"], "computer_grant");
    assert_eq!(
        approve["computer"],
        json!({"app": "Google Chrome", "bundle_id": "com.google.Chrome",
            "pid": ARCHITECT.pid, "start_time": ARCHITECT.start_time,
            "tools": ["click", "type_text"], "ttl_secs": 1800})
    );
    assert!(
        !approve.to_string().contains(NONCE),
        "the nonce is never shown"
    );
    let options = serde_json::from_value(approve["options"].clone()).expect("options");
    let signed = token
        .do_authentication(Url::parse(ORIGIN).expect("url"), options)
        .expect("sign");
    let params = json!({ "request_id": id, "credential_id": credential_id,
        "action_hash": approve["action_hash"], "credential": signed });
    let verified = s.call("verify", params.clone()).expect("verify");
    assert_eq!(verified["approved"], true);
    assert!(grant_files(&root).is_empty(), "no `.presence` file");
    assert!(presence::check(&root, &ARCHITECT, || Some(key()), NOW).is_err());
    let replay = s.call("verify", params);
    assert!(matches!(replay, Err((1, _))), "{replay:?}");
    let taken = s
        .call(
            "computer.take",
            json!({ "request_id": id, "broker_nonce": NONCE }),
        )
        .expect("take");
    assert_eq!(taken["approval"]["bundle_id"], "com.google.Chrome");
    assert!(
        taken["approval"]["mac"]
            .as_str()
            .is_some_and(|m| m.len() == 64)
    );
    let again = s.call(
        "computer.take",
        json!({ "request_id": id, "broker_nonce": NONCE }),
    );
    assert!(matches!(again, Err((1, _))), "{again:?}");
}

/// AC3 gate: with `[presence] computer_grants = false` (the default) every
/// computer method refuses with exit 3 and the gate message, and nothing
/// is written; `pending` does not list a computer request.
#[test]
fn gate_off_refuses_every_computer_method_13963() {
    let (_d, root) = root();
    let s = service(&root, computer_gate(&PresenceConfig::default()));
    let grant = ComputerGrant {
        app_name: "Google Chrome".to_owned(),
        bundle_id: "com.google.Chrome".to_owned(),
        tools: vec!["click".to_owned()],
        ttl_secs: 60,
        broker_nonce: NONCE.to_owned(),
    };
    // A request left from a time the gate was on.
    let left = create_computer(
        &root,
        &key(),
        (ARCHITECT.pid, ARCHITECT.start_time),
        grant,
        Duration::from_secs(300),
        NOW,
    )
    .expect("create");
    let before = snapshot(&root);
    for (verb, params) in [
        ("computer.request", ask_params()),
        (
            "computer.take",
            json!({ "request_id": left.id, "broker_nonce": NONCE }),
        ),
        ("approve", json!({ "request_id": left.id })),
        (
            "verify",
            json!({ "request_id": left.id, "credential_id": "c",
                "action_hash": left.action_hash, "credential": {} }),
        ),
    ] {
        let out = s.call(verb, params);
        assert_eq!(out, Err((3, GATE_OFF.to_owned())), "{verb}");
    }
    assert_eq!(snapshot(&root), before);
    let listed = s.call("pending", json!({})).expect("pending");
    assert_eq!(listed["pending"], json!([]));
}

/// AC3 gate: enabling it with a non-https origin still refuses.
#[test]
fn http_rp_origin_refused_when_enabled_13963() {
    let (_d, root) = root();
    let config = PresenceConfig {
        computer_grants: true,
        rp_id: Some(RP.to_owned()),
        rp_origin: Some("http://approver.example.com".to_owned()),
        ..PresenceConfig::default()
    };
    let s = service(&root, computer_gate(&config));
    let before = snapshot(&root);
    let out = s.call("computer.request", ask_params());
    assert_eq!(out, Err((3, GATE_NOT_HTTPS.to_owned())));
    assert_eq!(snapshot(&root), before);
}

/// `mpm.presence.request` cannot carry a kind or computer fields.
#[test]
fn kind_cannot_be_set_through_mpm_presence_request_13963() {
    let (_d, root) = root();
    let s = service(&root, Ok(()));
    let before = snapshot(&root);
    let out: Result<Value, Failure> = s.call(
        "request",
        json!({"pid": ARCHITECT.pid, "start_time": ARCHITECT.start_time,
            "project": "p", "session": "s", "action": "a",
            "kind": "computer_grant", "bundle_id": "com.google.Chrome"}),
    );
    assert!(matches!(out, Err((2, _))), "{out:?}");
    assert_eq!(snapshot(&root), before);
}

/// `pending` lists both kinds with their rendered fields, never the nonce.
#[test]
fn pending_lists_live_requests_without_the_nonce_13963() {
    let (_d, root) = root();
    let s = service(&root, Ok(()));
    let asked = s.call("computer.request", ask_params()).expect("request");
    let listed = s.call("pending", json!({})).expect("pending");
    let rows = listed["pending"].as_array().expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], asked["id"]);
    assert_eq!(rows[0]["kind"], "computer_grant");
    assert_eq!(rows[0]["computer"]["bundle_id"], "com.google.Chrome");
    assert!(!listed.to_string().contains(NONCE));
}

/// A second live app process, so both kinds can be asked within the
/// per-pid rate window.
const OTHER: (u32, u64) = (5151, 1_799_995_000);

fn two_alive(pid: u32) -> Option<u64> {
    if pid == OTHER.0 {
        Some(OTHER.1)
    } else {
        architect_alive(pid)
    }
}

/// #13963 reverse spoof: each `approve` reply names its kind, so the page
/// can never show a `claude` approval as a computer grant.
#[test]
fn approve_replies_name_their_kind_13963() {
    let (_d, root) = root();
    let s = PresenceService::new(
        Some(root.to_path_buf()),
        Box::new(|| Some(key())),
        Box::new(two_alive),
        Duration::from_secs(300),
        Box::new(|| NOW),
        WebauthnVerifier::new(RP, ORIGIN),
    )
    .with_computer_gate(Ok(()));
    enrol(&s);
    let claude = s
        .call(
            "request",
            json!({"pid": ARCHITECT.pid, "start_time": ARCHITECT.start_time,
                "project": "p", "session": "s", "action": "write config.toml"}),
        )
        .expect("claude request");
    let reply = s
        .call("approve", json!({ "request_id": claude["id"] }))
        .expect("approve claude");
    assert_eq!(reply["kind"], "claude");
    let mut params = ask_params();
    params["pid"] = json!(OTHER.0);
    params["start_time"] = json!(OTHER.1);
    let computer = s
        .call("computer.request", params)
        .expect("computer request");
    let reply = s
        .call("approve", json!({ "request_id": computer["id"] }))
        .expect("approve computer");
    assert_eq!(reply["kind"], "computer_grant");
}

/// #13963 reverse spoof: `mpm.presence.request` refuses an action that
/// copies a rendered computer-grant block, and writes nothing.
#[test]
fn a_claude_request_posing_as_a_computer_grant_is_refused_13963() {
    let (_d, root) = root();
    let s = service(&root, Ok(()));
    let before = snapshot(&root);
    let forged = format!(
        "computer_grant v1\napp=Google Chrome\nbundle=com.google.Chrome\npid={}\nstart={}\ntools=click\nttl=1800",
        ARCHITECT.pid, ARCHITECT.start_time
    );
    let out = s.call(
        "request",
        json!({"pid": ARCHITECT.pid, "start_time": ARCHITECT.start_time,
            "project": "p", "session": "s", "action": forged}),
    );
    assert!(matches!(out, Err((1, _))), "{out:?}");
    assert_eq!(snapshot(&root), before);
}
