//! The permission status report (issue #13162): each status mapping, the
//! read-only driver arguments, the prompt refusals, and the broker pipeline on
//! the fake daemon (`common::rig`) with a fake host probe.

mod common;

use common::rig::{Rig, WINDOW};
use serde_json::{Value, json};
use trusty_computer::action_cap::is_counted;
use trusty_computer::permissions::{
    DRIVER_TOOL, EVENT_SYNTHESIZING_NOTE, driver_args, report, status,
};
use trusty_computer::policy::{Scope, check_call};

/// The source of the host probe, to prove no request API is linked.
const HOST_SRC: &str = include_str!("../src/host.rs");

#[test]
fn status_maps_each_value() {
    assert_eq!(status(Some(true)), "granted");
    assert_eq!(status(Some(false)), "denied");
    assert_eq!(status(None), "unknown");
}

fn driver(sc: Value) -> Value {
    json!({"content": [{"type": "text", "text": "x"}], "structuredContent": sc})
}

#[test]
fn report_maps_each_status() {
    let cases = [
        (
            json!({"accessibility": true, "screen_recording": true}),
            Some(true),
            ["granted", "granted", "granted"],
        ),
        (
            json!({"accessibility": false, "screen_recording": false}),
            Some(false),
            ["denied", "denied", "denied"],
        ),
        // Missing, null or non-boolean values are unknown, never granted.
        (
            json!({"accessibility": "yes", "screen_recording": null}),
            None,
            ["unknown", "unknown", "unknown"],
        ),
        (json!({}), Some(true), ["unknown", "unknown", "granted"]),
    ];
    for (sc, post, want) in cases {
        let out = report(&driver(sc.clone()), post);
        let got = &out["structuredContent"];
        assert_eq!(
            [
                &got["accessibility"],
                &got["screen_recording"],
                &got["event_synthesizing"]
            ],
            want.map(|w| json!(w)).each_ref(),
            "{sc} {post:?}"
        );
        assert_eq!(got["subjects"]["event_synthesizing"], "broker");
        assert_eq!(got["subjects"]["accessibility"], "driver");
        assert_eq!(got["notes"]["event_synthesizing"], EVENT_SYNTHESIZING_NOTE);
    }
    // A reply without a structured part is all unknown for the driver's two.
    let out = report(&json!({"content": []}), Some(true));
    assert_eq!(out["structuredContent"]["accessibility"], "unknown");
}

#[test]
fn permission_probe_never_requests() {
    assert_eq!(
        driver_args(),
        json!({"prompt": false, "probe_direct_capture": false})
    );
    assert!(HOST_SRC.contains("fn CGPreflightPostEventAccess"));
    for request in [
        "fn CGRequestPostEventAccess",
        "fn CGRequestScreenCaptureAccess",
        "fn AXIsProcessTrustedWithOptions",
    ] {
        assert!(!HOST_SRC.contains(request), "{request} would prompt");
    }
}

#[test]
fn permission_args_refuse_unknown_keys() {
    let scope = Scope::default();
    assert!(check_call(DRIVER_TOOL, &json!({}), &scope).is_ok());
    assert!(check_call(DRIVER_TOOL, &json!({"prompt": false}), &scope).is_ok());
    for (args, want) in [
        (json!({"prompt": true}), "tcc_prompt"),
        (json!({"probe_direct_capture": true}), "tcc_prompt"),
        (json!({"pid": 1}), "bad_args"),
        (json!({"prompt": false, "session": "x"}), "bad_args"),
    ] {
        let err = check_call(DRIVER_TOOL, &args, &scope).expect_err("refused");
        assert_eq!(err.code, want, "{args}");
    }
    assert!(!is_counted(DRIVER_TOOL), "a status read is not an action");
}

fn permission_calls(rig: &Rig) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(n, _)| n == DRIVER_TOOL)
        // The supervisor adds its own daemon `session`; the rest is the broker's.
        .map(|(_, mut a)| {
            if let Some(o) = a.as_object_mut() {
                o.remove("session");
            }
            a
        })
        .collect()
}

#[test]
fn check_permissions_reports_three_statuses_without_a_prompt() {
    let mut rig = Rig::with_cap(&[DRIVER_TOOL], WINDOW, Some(1));
    *rig.host.post_event.lock().expect("post_event") = Some(true);
    let reply = rig.call(DRIVER_TOOL, "p1", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    let sc = &reply["result"]["structuredContent"];
    // The fake daemon reports accessibility true, screen recording false.
    assert_eq!(
        (
            &sc["accessibility"],
            &sc["screen_recording"],
            &sc["event_synthesizing"]
        ),
        (&json!("granted"), &json!("denied"), &json!("granted")),
        "{reply}"
    );
    assert!(
        sc.get("source").is_none(),
        "only the three statuses are kept"
    );
    // The daemon was asked read-only, with the broker's arguments.
    assert_eq!(permission_calls(&rig), [driver_args()]);
    // A prompt flag is refused before the daemon, and audited.
    let refused = rig.call(DRIVER_TOOL, "p2", json!({"prompt": true}));
    assert_eq!(refused["code"], "tcc_prompt", "{refused}");
    assert_eq!(permission_calls(&rig).len(), 1, "no daemon call on refusal");
    let last = rig.audit().last().cloned().expect("line");
    assert_eq!(last["refused"], "tcc_prompt", "{last}");
    // Uncounted: a cap of one is untouched.
    let g = rig.grant.id.clone();
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 0);
}

#[test]
fn check_permissions_needs_its_grant_name() {
    let mut rig = Rig::new();
    let reply = rig.call(DRIVER_TOOL, "p1", json!({}));
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    assert!(permission_calls(&rig).is_empty());
}
