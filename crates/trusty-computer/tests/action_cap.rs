//! The per-grant action cap (issue #12941): counted tools, the distinct refusal,
//! replay, persistence, fail-closed counting and the status report.
//!
//! Every case runs over the real sockets on the fake daemon (`common::rig`).

mod common;

use common::rig::{Rig, WINDOW, grant_req, pid};
use serde_json::{Value, json};
use trusty_computer::action_cap::DEFAULT_MAX_ACTIONS;
use trusty_computer::grants::Grants;

fn press(rig: &mut Rig, rid: &str) -> Value {
    rig.call("press_key", rid, json!({"pid": pid(), "key": "a"}))
}

fn disk(rig: &Rig, id: &str) -> (u32, u32) {
    let grants = Grants::load(&rig.state().join("grants.json"), 0.0).expect("reload");
    let g = grants.get(id).expect("grant");
    (g.max_actions, g.actions_used)
}

#[test]
fn the_call_past_the_cap_is_refused_and_reads_stay_usable() {
    let mut rig = Rig::with_cap(&["press_key"], WINDOW, Some(2));
    let g = rig.grant.id.clone();
    assert_eq!(press(&mut rig, "p1")["ok"], true);
    assert_eq!(press(&mut rig, "p2")["ok"], true);
    let before = rig.agent_calls();
    let over = press(&mut rig, "p3");
    assert_eq!(over["code"], "action_cap_reached", "{over}");
    let line = rig.audit().last().expect("line").clone();
    assert_eq!(line["refused"], "action_cap_reached", "{line}");
    assert_eq!(rig.agent_calls(), before, "no driver call past the cap");
    // Read-only tools are not counted and still work at the cap.
    assert_eq!(rig.call("list_apps", "r1", json!({}))["ok"], true);
    rig.snap("s1");
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 2);
}

#[test]
fn refused_and_replayed_calls_do_not_count() {
    let mut rig = Rig::with_cap(&["press_key"], WINDOW, Some(5));
    let g = rig.grant.id.clone();
    assert_eq!(press(&mut rig, "p1")["ok"], true);
    assert_eq!(
        press(&mut rig, "p1")["ok"],
        true,
        "a replay answers from the journal"
    );
    // A gate refusal (a window that is not the granted one) is not an action either.
    let args = json!({"pid": pid(), "key": "a", "window_id": 99});
    let refused = rig.call("press_key", "p2", args);
    assert_eq!(refused["code"], "window_out_of_scope", "{refused}");
    assert_eq!(disk(&rig, &g), (5, 1));
}

#[test]
fn the_count_survives_a_restart_and_status_reports_it() {
    let mut rig = Rig::with_cap(&["press_key"], WINDOW, Some(3));
    let g = rig.grant.id.clone();
    press(&mut rig, "p1");
    assert_eq!(disk(&rig, &g), (3, 1), "written before any restart");
    let status = rig.conn.send(&json!({"op": "status"}));
    let row = &status["result"]["actions"][0];
    assert_eq!(
        (
            &row["max_actions"],
            &row["actions_used"],
            &row["actions_remaining"]
        ),
        (&json!(3), &json!(1), &json!(2)),
        "{status}"
    );
    // Reload through the loader, as a restart does: the count and cap are enforced.
    let mut reloaded = Grants::load(&rig.state().join("grants.json"), 0.0).expect("reload");
    let back = reloaded.get(&g).expect("grant");
    assert_eq!((back.max_actions, back.actions_used), (3, 1));
    reloaded.count_action(&g).expect("second action");
    reloaded.count_action(&g).expect("third action");
    let over = reloaded.count_action(&g).expect_err("past the cap");
    assert_eq!(over.code(), "action_cap_reached");
    let view = rig.conn.send(&json!({"op": "grants"}));
    assert_eq!(
        view["result"]["grants"][0]["actions_remaining"], 2,
        "{view}"
    );
    let operator = rig.op(&json!({"op": "grants"}));
    assert_eq!(
        operator["result"]["grants"][0]["max_actions"], 3,
        "{operator}"
    );
}

#[test]
fn persist_failure_on_the_counter_refuses_the_call() {
    let mut rig = Rig::with_cap(&["press_key"], WINDOW, Some(5));
    let g = rig.grant.id.clone();
    assert_eq!(press(&mut rig, "p1")["ok"], true);
    let before = rig.agent_calls();
    std::fs::create_dir_all(rig.state().join("grants.json.tmp").join("x")).expect("block");
    let reply = press(&mut rig, "p2");
    assert_eq!(reply["code"], "grant_store", "{reply}");
    assert_eq!(rig.agent_calls(), before, "the call never ran");
    assert_eq!(
        rig.inner().grant(&g).expect("grant").actions_used,
        1,
        "memory did not advance"
    );
    assert_eq!(disk(&rig, &g), (5, 1));
}

#[test]
fn the_default_cap_and_the_zero_refusal() {
    let rig = Rig::new();
    assert_eq!(rig.grant.max_actions, DEFAULT_MAX_ACTIONS);
    assert_eq!(DEFAULT_MAX_ACTIONS, 200);
    let mut req = grant_req(&[], 1);
    req["max_actions"] = json!(0);
    let shown = rig.dialog.shown();
    let reply = rig.op(&req);
    assert_eq!(reply["code"], "bad_max_actions", "{reply}");
    assert_eq!(rig.dialog.shown(), shown, "refused before any dialog");
    req["max_actions"] = json!("many");
    assert_eq!(rig.op(&req)["code"], "bad_request");
}

#[test]
fn old_rows_default_to_zero_used_and_the_default_cap() {
    let rig = Rig::new();
    let path = rig.state().join("grants.json");
    let text = std::fs::read_to_string(&path).expect("grants");
    let mut rows: Vec<Value> = serde_json::from_str(&text).expect("json");
    for row in &mut rows {
        let row = row.as_object_mut().expect("row");
        row.remove("max_actions");
        row.remove("actions_used");
    }
    std::fs::write(&path, Value::Array(rows).to_string()).expect("rewrite");
    let loaded = Grants::load(&path, 0.0).expect("load");
    let g = loaded.iter().next().expect("row");
    assert_eq!((g.max_actions, g.actions_used), (DEFAULT_MAX_ACTIONS, 0));
}

#[test]
fn a_present_but_malformed_cap_or_abort_field_drops_the_row() {
    let rig = Rig::new();
    let path = rig.state().join("grants.json");
    let text = std::fs::read_to_string(&path).expect("grants");
    let cases = [
        ("aborted", json!("no")),
        ("aborted", Value::Null),
        ("max_actions", json!("many")),
        ("max_actions", json!(-1)),
        ("max_actions", json!(5_000_000_000u64)),
        ("actions_used", json!("none")),
        ("actions_used", json!(5_000_000_000u64)),
        ("actions_used", Value::Null),
    ];
    for (key, bad) in cases {
        let mut rows: Vec<Value> = serde_json::from_str(&text).expect("json");
        rows[0][key] = bad.clone();
        std::fs::write(&path, Value::Array(rows).to_string()).expect("rewrite");
        assert!(
            Grants::load(&path, 0.0).is_err(),
            "{key}={bad} must be refused, not defaulted"
        );
    }
}
