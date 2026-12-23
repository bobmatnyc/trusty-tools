//! The `verify_state` predicate check (issue #13167): the broker's argument
//! gate, the reply check, the MCP schema, and the pipeline on the fake daemon
//! (`common::rig`).

mod common;

use common::rig::{Rig, WINDOW, pid};
use serde_json::{Value, json};
use trusty_computer::action_cap::is_counted;
use trusty_computer::mcp::{declared_args, tools};
use trusty_computer::policy::{Scope, check_call};
use trusty_computer::verify::{
    ARG_KEYS, DRIVER_TOOL, MALFORMED, MAX_PREDICATES, MAX_STABLE_SAMPLES, MAX_TIMEOUT_MS,
    menu_roles, normalized_role, report, requested_samples,
};

const README: &str = include_str!("../README.md");

fn scope() -> Scope {
    let mut s = Scope::default();
    s.pids.insert(i64::from(pid()));
    s
}

/// A call naming the fixture window and `expect`, plus `extra` top-level keys.
fn args(expect: Value, extra: Value) -> Value {
    let mut a = json!({"pid": pid(), "window_id": WINDOW, "expect": expect});
    if let (Some(a), Some(extra)) = (a.as_object_mut(), extra.as_object()) {
        a.extend(extra.clone());
    }
    a
}

fn header(label: &str) -> Value {
    json!({"element": {"selector": {"role": "AXStaticText", "label_contains": label}, "exists": true}})
}

#[test]
fn verify_args_refuse_each_bad_shape() {
    let el = |e: Value| json!([{"element": e}]);
    let win = |w: Value| json!([{"window": w}]);
    let bounds = |b: Value| win(json!({"bounds": b}));
    let ok_sel = json!({"role": "AXStaticText", "label_contains": "Alice"});
    let nine: Vec<Value> = (0..=MAX_PREDICATES).map(|_| header("Alice")).collect();
    let long = "x".repeat(201);
    let cases = [
        args(json!([header("A")]), json!({"include_screenshot": false})),
        args(json!([header("A")]), json!({"include_screenshot": true})),
        args(json!([header("A")]), json!({"session": "s"})),
        args(json!([header("A")]), json!({"capture_mode": "ax"})),
        json!({"pid": pid(), "expect": [header("A")]}),
        json!({"pid": pid(), "window_id": "1", "expect": [header("A")]}),
        json!({"pid": pid(), "window_id": WINDOW}),
        args(json!([]), json!({})),
        args(json!(nine), json!({})),
        args(json!(header("A")), json!({})),
        args(json!(["window"]), json!({})),
        args(json!([{}]), json!({})),
        args(
            json!([{"window": {"exists": true}, "element": {"selector": ok_sel}}]),
            json!({}),
        ),
        args(
            json!([{"window": {"exists": true}, "frame": {}}]),
            json!({}),
        ),
        args(win(json!({})), json!({})),
        args(win(json!({"exists": true, "title": "x"})), json!({})),
        args(win(json!({"exists": "yes"})), json!({})),
        args(bounds(json!({"x": 0, "y": 0, "width": 10})), json!({})),
        args(
            bounds(json!({"x": "0", "y": 0, "width": 10, "height": 10})),
            json!({}),
        ),
        args(
            bounds(json!({"x": 0, "y": 0, "width": 10, "height": 10, "z": 1})),
            json!({}),
        ),
        args(
            bounds(json!({"x": 0, "y": 0, "width": 10, "height": 10, "tolerance_px": 101})),
            json!({}),
        ),
        args(
            bounds(json!({"x": 0, "y": 0, "width": 10, "height": 10, "tolerance_px": -1})),
            json!({}),
        ),
        args(el(json!({"exists": true})), json!({})),
        args(el(json!({"selector": {}})), json!({})),
        args(el(json!({"selector": "Alice"})), json!({})),
        args(el(json!({"selector": {"title": "Alice"}})), json!({})),
        args(el(json!({"selector": {"role": ""}})), json!({})),
        args(
            el(json!({"selector": {"role": "AXRow", "label_contains": "  "}})),
            json!({}),
        ),
        args(
            el(json!({"selector": {"role": "AXRow", "label_contains": 5}})),
            json!({}),
        ),
        args(
            el(json!({"selector": {"role": "AXRow", "label_contains": long}})),
            json!({}),
        ),
        // #13167 round 2: every selector names a role.
        args(
            el(json!({"selector": {"label_contains": "Alice"}})),
            json!({}),
        ),
        args(el(json!({"selector": ok_sel, "exists": false})), json!({})),
        args(el(json!({"selector": ok_sel, "exists": "true"})), json!({})),
        args(
            el(json!({"selector": ok_sel, "value_equals": 5})),
            json!({}),
        ),
        args(
            el(json!({"selector": ok_sel, "value_equals": "v".repeat(2001)})),
            json!({}),
        ),
        args(el(json!({"selector": ok_sel, "enabled": "yes"})), json!({})),
        args(el(json!({"selector": ok_sel, "selected": 1})), json!({})),
        args(el(json!({"selector": ok_sel, "label": "x"})), json!({})),
        args(
            json!([header("A")]),
            json!({"timeout_ms": MAX_TIMEOUT_MS + 1}),
        ),
        args(json!([header("A")]), json!({"timeout_ms": -1})),
        args(json!([header("A")]), json!({"timeout_ms": 1.5})),
        args(json!([header("A")]), json!({"stable_samples": 0})),
        args(
            json!([header("A")]),
            json!({"stable_samples": MAX_STABLE_SAMPLES + 1}),
        ),
        args(
            json!([header("A")]),
            json!({"timeout_ms": 0, "stable_samples": 2}),
        ),
    ];
    for a in cases {
        let err = check_call(DRIVER_TOOL, &a, &scope()).expect_err(&a.to_string());
        assert_eq!(err.code, "bad_args", "{a}: {err}");
    }
    // The pid is the grant's; another is refused before the shape is read.
    let mut other = args(json!([header("A")]), json!({}));
    other["pid"] = json!(pid() + 1);
    let err = check_call(DRIVER_TOOL, &other, &scope()).expect_err("other pid");
    assert_eq!(err.code, "pid_out_of_scope");
}

#[test]
fn verify_args_admit_each_good_shape() {
    let full = json!({"selector": {"role": "AXStaticText", "label_contains": "Alice"},
        "exists": true, "value_equals": "", "enabled": true, "selected": false});
    let cases = [
        args(json!([header("Alice")]), json!({})),
        args(
            json!([{"element": full}]),
            json!({"timeout_ms": 0, "stable_samples": 1}),
        ),
        args(
            json!([{"element": {"selector": {"role": "AXButton"}}}]),
            json!({"timeout_ms": 0}),
        ),
        args(
            json!([{"window": {"exists": false}}]),
            json!({"timeout_ms": MAX_TIMEOUT_MS}),
        ),
        args(
            json!([{"window": {"bounds": {"x": -5.5, "y": 0, "width": 300, "height": 200,
                "tolerance_px": 100}}}]),
            json!({"stable_samples": MAX_STABLE_SAMPLES}),
        ),
        args(
            json!((0..MAX_PREDICATES).map(|_| header("A")).collect::<Vec<_>>()),
            json!({}),
        ),
    ];
    for a in cases {
        assert!(check_call(DRIVER_TOOL, &a, &scope()).is_ok(), "{a}");
    }
    assert!(!is_counted(DRIVER_TOOL), "a verify is a read");
}

fn outcome(i: usize, status: &str, reason: Value) -> Value {
    json!({"index": i, "status": status, "unknown_reason": reason,
        "observed_json": "{\"label\":\"Alice Smith\",\"value\":\"secret\"}"})
}

fn driver(status: &str, stable: bool, outcomes: Vec<Value>) -> Value {
    json!({"content": [{"type": "text", "text": "verify_state"},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"}],
        "structuredContent": {"status": status, "stable": stable, "elapsed_ms": 120,
            "samples": 2, "predicates": outcomes}})
}

#[test]
fn report_passes_each_status_through() {
    let cases = [
        driver(
            "satisfied",
            true,
            vec![outcome(0, "satisfied", Value::Null)],
        ),
        driver(
            "unsatisfied",
            false,
            vec![
                outcome(0, "unknown", json!("multi_match")),
                outcome(1, "unsatisfied", Value::Null),
            ],
        ),
        driver(
            "unknown",
            false,
            vec![outcome(0, "unknown", json!("untrusted_source"))],
        ),
        driver(
            "unknown",
            false,
            vec![outcome(0, "unknown", json!("stability_unproven"))],
        ),
    ];
    for d in cases {
        let n = d["structuredContent"]["predicates"]
            .as_array()
            .map_or(0, Vec::len);
        let out = report(&d, n, 2).expect("well formed");
        let sc = &out["structuredContent"];
        assert_eq!(sc["status"], d["structuredContent"]["status"], "{d}");
        for (i, p) in sc["predicates"]
            .as_array()
            .expect("outcomes")
            .iter()
            .enumerate()
        {
            let want = &d["structuredContent"]["predicates"][i];
            assert_eq!(
                (&p["index"], &p["status"], &p["unknown_reason"]),
                (&want["index"], &want["status"], &want["unknown_reason"])
            );
        }
        let text = out.to_string();
        assert!(
            !text.contains("observed_json") && !text.contains("Alice"),
            "{text}"
        );
        let parts = out["content"].as_array().expect("content");
        assert!(parts.iter().all(|p| p["type"] == "text"), "no image: {out}");
    }
}

#[test]
fn report_refuses_each_malformed_reply() {
    let sat = |i| outcome(i, "satisfied", Value::Null);
    let mut no_samples = driver("satisfied", true, vec![sat(0)]);
    no_samples["structuredContent"]["samples"] = json!(0);
    let mut no_elapsed = driver("satisfied", true, vec![sat(0)]);
    no_elapsed["structuredContent"]
        .as_object_mut()
        .map(|o| o.remove("elapsed_ms"));
    let mut no_reason = driver("satisfied", true, vec![sat(0)]);
    no_reason["structuredContent"]["predicates"][0]
        .as_object_mut()
        .map(|o| o.remove("unknown_reason"));
    let cases = [
        (
            json!({"content": [{"type": "text", "text": "verify_state: satisfied"}]}),
            1,
        ),
        (json!({"structuredContent": "satisfied"}), 1),
        (json!({"tool": "verify_state", "ok": true}), 1),
        (driver("yes", true, vec![sat(0)]), 1),
        (driver("satisfied", true, vec![sat(0)]), 2),
        (driver("satisfied", true, vec![sat(0), sat(1)]), 1),
        (driver("satisfied", true, vec![sat(1)]), 1),
        (
            driver(
                "satisfied",
                true,
                vec![outcome(0, "unknown", json!("untrusted_source"))],
            ),
            1,
        ),
        (
            driver(
                "satisfied",
                true,
                vec![sat(0), outcome(1, "unsatisfied", Value::Null)],
            ),
            2,
        ),
        (
            driver(
                "unknown",
                false,
                vec![sat(0), outcome(1, "unsatisfied", Value::Null)],
            ),
            2,
        ),
        (driver("satisfied", false, vec![sat(0)]), 1),
        (
            driver(
                "unknown",
                false,
                vec![outcome(0, "unknown", json!("looked_fine"))],
            ),
            1,
        ),
        (
            driver("satisfied", true, vec![outcome(0, "ok", Value::Null)]),
            1,
        ),
        (no_samples, 1),
        (no_elapsed, 1),
        (no_reason, 1),
    ];
    for (d, n) in cases {
        assert!(report(&d, n, 2).is_err(), "{d} for {n} predicates passed");
    }
    // #13167 round 2: a reason goes with unknown, and only with unknown.
    for (status, reason) in [
        ("satisfied", json!("untrusted_source")),
        ("unsatisfied", json!("target_missing")),
        ("unknown", Value::Null),
    ] {
        let d = driver(
            status,
            status == "satisfied",
            vec![outcome(0, status, reason)],
        );
        assert!(report(&d, 1, 2).is_err(), "{d} passed");
    }
    // #13167 round 2: satisfied needs the stable samples the call asked for.
    let mut one = driver("satisfied", true, vec![sat(0)]);
    one["structuredContent"]["samples"] = json!(1);
    assert!(report(&one, 1, 5).is_err(), "1 sample for stable_samples 5");
    assert!(report(&one, 1, 2).is_err(), "1 sample for the default 2");
    assert!(report(&one, 1, 1).is_ok(), "1 sample for timeout_ms 0");
    let at = |extra: Value| {
        requested_samples(args(json!([header("A")]), extra).as_object().expect("args"))
    };
    assert_eq!(
        [
            at(json!({})),
            at(json!({"timeout_ms": 0})),
            at(json!({"stable_samples": 5})),
            at(json!({"timeout_ms": 0, "stable_samples": 1})),
        ],
        [2, 1, 5, 1]
    );
}

#[test]
fn menu_roles_refused_without_invoke_menu() {
    for role in [
        "AXMenuBar",
        "AXMenuBarItem",
        "AXMenu",
        "AXMenuItem",
        "menu_item",
        "ax-menu-bar",
        "MENUITEM",
    ] {
        assert!(
            ["menubar", "menubaritem", "menu", "menuitem"]
                .contains(&normalized_role(role).as_str()),
            "{role}"
        );
        let a = args(
            json!([header("A"), {"element": {"selector": {"role": role}}}]),
            json!({}),
        );
        let err = menu_roles(a.as_object().expect("args")).expect_err(role);
        assert_eq!(err.code, "bad_args", "{role}");
    }
    for role in ["AXMenuButton", "AXButton", "AXPushButton", "AXStaticText"] {
        let a = args(
            json!([{"element": {"selector": {"role": role}}}]),
            json!({}),
        );
        assert!(menu_roles(a.as_object().expect("args")).is_ok(), "{role}");
    }
    // Through the broker: refused before the daemon, audited.
    let mut rig = Rig::new();
    let a = args(
        json!([{"element": {"selector": {"role": "AXMenuItem", "label_contains": "Recent"}}}]),
        json!({}),
    );
    let reply = rig.call(DRIVER_TOOL, "menu1", a);
    assert_eq!(reply["code"], "bad_args", "{reply}");
    let last = rig.audit().last().cloned().expect("line");
    assert_eq!(last["refused"], "bad_args", "{last}");
    assert!(
        verify_calls(&rig).is_empty(),
        "no menu verify reached the daemon"
    );
}

#[test]
fn menu_role_verify_allowed_with_invoke_menu() {
    let mut rig = Rig::with(&["invoke_menu"], WINDOW);
    let a = args(
        json!([{"element": {"selector": {"role": "AXMenuItem", "label_contains": "New"}}}]),
        json!({}),
    );
    let reply = rig.call(DRIVER_TOOL, "menu2", a);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(verify_calls(&rig).len(), 1);
}

#[test]
fn verify_schema_matches_the_handler_and_readme() {
    let mut declared = declared_args("computer_verify").expect("computer_verify");
    declared.sort_unstable();
    let mut want: Vec<&str> = ARG_KEYS.iter().copied().chain(["request_id"]).collect();
    want.sort_unstable();
    assert_eq!(declared, want);
    let tool = tools()
        .iter()
        .find(|t| t["name"] == "computer_verify")
        .expect("tool");
    let s = &tool["inputSchema"];
    assert_eq!(s["required"], json!(["pid", "window_id", "expect"]));
    let p = &s["properties"];
    assert_eq!(p["expect"]["maxItems"], json!(MAX_PREDICATES));
    assert_eq!(p["timeout_ms"]["maximum"], json!(MAX_TIMEOUT_MS));
    assert_eq!(p["stable_samples"]["maximum"], json!(MAX_STABLE_SAMPLES));
    let el = &p["expect"]["items"]["properties"]["element"]["properties"];
    assert_eq!(el["exists"]["enum"], json!([true]));
    assert_eq!(el["selector"]["required"], json!(["role"]));
    let desc = tool["description"].as_str().expect("description");
    let section = README
        .split("### computer_verify")
        .nth(1)
        .and_then(|s| s.split("\n## ").next())
        .expect("README computer_verify section");
    for both in [
        "untrusted_source",
        "value_equals",
        "selected",
        "header",
        "bad_args",
    ] {
        assert!(desc.contains(both), "{both} not in the description");
        assert!(section.contains(both), "{both} not in the README section");
    }
}

/// `verify_state` calls the fake daemon received, without the supervisor's `session`.
fn verify_calls(rig: &Rig) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(n, _)| n == DRIVER_TOOL)
        .map(|(_, mut a)| {
            if let Some(o) = a.as_object_mut() {
                o.remove("session");
            }
            a
        })
        .collect()
}

#[test]
fn verify_passes_predicates_and_status_uncounted_and_audited() {
    let mut rig = Rig::with_cap(&[], WINDOW, Some(1));
    rig.daemon(|d| d.set_snapshot_mode("image_always"));
    let a = args(
        json!([header("Alice")]),
        json!({"timeout_ms": 500, "stable_samples": 2}),
    );
    let reply = rig.call(DRIVER_TOOL, "v1", a.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    let sc = &reply["result"]["structuredContent"];
    assert_eq!(sc["status"], "satisfied", "{reply}");
    assert_eq!(sc["predicates"][0]["status"], "satisfied");
    let text = reply.to_string();
    assert!(
        !text.contains("observed_json") && !text.contains("Fixture secret label"),
        "{text}"
    );
    let parts = reply["result"]["content"].as_array().expect("content");
    assert!(
        parts.iter().all(|p| p["type"] == "text"),
        "image stripped: {reply}"
    );
    // The daemon got the predicates, scoped to the call's pid and window, and no image ask.
    let mut sent = a;
    sent["include_screenshot"] = json!(false);
    assert_eq!(verify_calls(&rig), [sent]);
    // A second verify at a cap of one: uncounted.
    let again = rig.call(DRIVER_TOOL, "v2", args(json!([header("Bob")]), json!({})));
    assert_eq!(again["ok"], true, "{again}");
    let g = rig.grant.id.clone();
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 0);
    // Audited as every call is: keys, never a predicate's text.
    let audit = rig.audit();
    let done: Vec<&Value> = audit.iter().filter(|l| l["tool"] == DRIVER_TOOL).collect();
    assert!(
        done.iter().any(|l| l["phase"] == "done" && l["ok"] == true),
        "{audit:?}"
    );
    let log = std::fs::read_to_string(rig.audit_path()).expect("audit");
    assert!(!log.contains("Alice") && !log.contains("Bob"), "{log}");
}

#[test]
fn verify_unknown_and_unsatisfied_pass_through_as_not_satisfied() {
    let mut rig = Rig::new();
    for (status, reason) in [
        ("unknown", json!("untrusted_source")),
        ("unsatisfied", Value::Null),
    ] {
        rig.daemon(|d| {
            d.set_verify(
                json!({"status": status, "stable": false, "elapsed_ms": 5000,
                "samples": 50, "predicates": [{"index": 0, "status": status,
                "unknown_reason": reason, "observed_json": null}]}),
            )
        });
        let reply = rig.call(
            DRIVER_TOOL,
            status,
            args(json!([header("Alice")]), json!({})),
        );
        assert_eq!(reply["ok"], true, "{reply}");
        let sc = &reply["result"]["structuredContent"];
        assert_eq!(sc["status"], status, "{reply}");
        assert_eq!(sc["predicates"][0]["unknown_reason"], reason, "{reply}");
    }
}

#[test]
fn verify_malformed_reply_is_an_error_never_satisfied() {
    let mut rig = Rig::new();
    // A satisfied overall over an unknown predicate.
    rig.daemon(|d| {
        d.set_verify(
            json!({"status": "satisfied", "stable": true, "elapsed_ms": 1,
            "samples": 2, "predicates": [{"index": 0, "status": "unknown",
            "unknown_reason": "untrusted_source", "observed_json": null}]}),
        )
    });
    let reply = rig.call(DRIVER_TOOL, "m1", args(json!([header("Alice")]), json!({})));
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["code"], MALFORMED, "{reply}");
    // No status of the unreadable reply reaches the agent.
    assert!(reply["result"].is_null(), "{reply}");
    // One outcome for two predicates.
    rig.daemon(|d| {
        d.set_verify(
            json!({"status": "satisfied", "stable": true, "elapsed_ms": 1,
            "samples": 2, "predicates": [{"index": 0, "status": "satisfied",
            "unknown_reason": null, "observed_json": null}]}),
        )
    });
    let two = json!([header("Alice"), {"window": {"exists": true}}]);
    let reply = rig.call(DRIVER_TOOL, "m2", args(two, json!({})));
    assert_eq!(reply["code"], MALFORMED, "{reply}");
    let last = rig.audit().last().cloned().expect("line");
    assert_eq!(last["ok"], false, "{last}");
}

#[test]
fn verify_refusals_never_reach_the_driver() {
    let mut rig = Rig::new();
    let cases = [
        (
            args(json!([header("A")]), json!({"session": "other"})),
            "bad_args",
        ),
        (
            args(json!([header("A")]), json!({"include_screenshot": true})),
            "bad_args",
        ),
        (
            args(
                json!([{"element": {"selector": {"role": "AXRow", "label_contains": "A"}, "exists": false}}]),
                json!({}),
            ),
            "bad_args",
        ),
        (
            args(json!([header("A")]), json!({"stable_samples": 9})),
            "bad_args",
        ),
        (
            json!({"pid": pid(), "window_id": WINDOW + 1, "expect": [header("A")]}),
            "window_out_of_scope",
        ),
        (
            json!({"pid": pid() + 1, "window_id": WINDOW, "expect": [header("A")]}),
            "pid_out_of_scope",
        ),
    ];
    for (i, (a, code)) in cases.into_iter().enumerate() {
        let reply = rig.call(DRIVER_TOOL, &format!("r{i}"), a.clone());
        assert_eq!(reply["code"], code, "{a}: {reply}");
        let last = rig.audit().last().cloned().expect("line");
        assert_eq!(last["refused"], code, "{last}");
    }
    assert!(
        verify_calls(&rig).is_empty(),
        "no refused verify reached the daemon"
    );
}
