//! The modified coordinate click (issue #13163): the `modifiers` allowlist,
//! the `modified_click` grant flag (off by default, never implied by
//! `coordinate_input`, shown in the consent dialog and the grant listing),
//! and the broker pipeline on the fake daemon (`common::rig`): foreground
//! delivery with the driver's `modifier` list behind the window-on-top gate,
//! and the action cap.

mod common;

use common::rig::{Rig, WINDOW, pid};
use serde_json::{Map, Value, json};
use trusty_computer::grants::Grants;
use trusty_computer::pointer::{
    CLICK_AT_TOOL, GRANT_FLAG, MODIFIED_CLICK_FLAG, SCROLL_AT_TOOL, activates_app, needs_on_top,
};
use trusty_computer::policy::{Scope, check_call};
use trusty_computer::window_order::{REFUSAL, WindowRecord};

fn code(tool: &str, args: Value) -> Option<&'static str> {
    let scope = Scope {
        pids: [100].into_iter().collect(),
        ..Scope::default()
    };
    check_call(tool, &args, &scope).err().map(|e| e.code)
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

#[test]
fn click_at_modifiers_are_allowlisted() {
    let click =
        |mods: Value| json!({"pid": 100, "window_id": 7, "x": 1, "y": 1, "modifiers": mods});
    for mods in [
        json!(["cmd"]),
        json!(["command", "shift"]),
        json!(["option", "shift", "cmd"]),
    ] {
        assert_eq!(code(CLICK_AT_TOOL, click(mods.clone())), None, "{mods}");
    }
    for (mods, want) in [
        (json!(["ctrl"]), "modifier_not_allowed"),
        (json!(["control"]), "modifier_not_allowed"),
        (json!(["fn"]), "modifier_not_allowed"),
        (json!(["cmd", "q"]), "modifier_not_allowed"),
        (json!([]), "bad_modifiers"),
        (json!(["cmd", "command"]), "bad_modifiers"),
        (json!(["cmd", "shift", "option", "cmd"]), "bad_modifiers"),
        (json!("cmd"), "bad_modifiers"),
        (json!([1]), "bad_modifiers"),
        (json!(null), "bad_modifiers"),
    ] {
        assert_eq!(
            code(CLICK_AT_TOOL, click(mods.clone())),
            Some(want),
            "{mods}"
        );
    }
    // The driver's own key stays refused on the coordinate click.
    let raw = json!({"pid": 100, "window_id": 7, "x": 1, "y": 1, "modifier": ["cmd"]});
    assert_eq!(code(CLICK_AT_TOOL, raw), Some("coordinate_arg"));
    // `no_modifiers` still holds on element clicks.
    let element = json!({"pid": 100, "element_token": "t", "modifiers": ["shift"]});
    assert_eq!(code("click", element), Some("modifier"));
    // One predicate: a modified click is foreground and gated; a plain one is not.
    let plain = obj(json!({"x": 1, "y": 1}));
    let modified = obj(json!({"x": 1, "y": 1, "modifiers": ["cmd"]}));
    assert!(!activates_app(CLICK_AT_TOOL, &plain) && !needs_on_top(CLICK_AT_TOOL, &plain));
    assert!(activates_app(CLICK_AT_TOOL, &modified) && needs_on_top(CLICK_AT_TOOL, &modified));
    assert!(!activates_app(SCROLL_AT_TOOL, &plain) && needs_on_top(SCROLL_AT_TOOL, &plain));
}

fn granted_on_screen() -> WindowRecord {
    WindowRecord {
        window_id: WINDOW,
        pid: pid(),
        layer: 0,
        x: 100.0,
        y: 100.0,
        width: 420.0,
        height: 252.0,
    }
}

fn rig_with(extra: &[&str], max_actions: Option<u64>) -> Rig {
    let rig = Rig::with_cap(extra, WINDOW, max_actions);
    rig.daemon(|d| d.set_frame(420.0, 252.0));
    rig.windows.set(Ok(vec![granted_on_screen()]));
    rig
}

fn cmd_click(rig: &mut Rig, rid: &str) -> Value {
    let args = json!({"pid": pid(), "window_id": WINDOW, "x": 10.0, "y": 20.0,
        "modifiers": ["command", "shift"]});
    rig.call(CLICK_AT_TOOL, rid, args)
}

fn clicks(rig: &Rig) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(n, _)| n == "click")
        .map(|(_, mut args)| {
            args.as_object_mut().expect("args").remove("session");
            args
        })
        .collect()
}

/// B: refused without the flag (named code, nothing driven or counted);
/// allowed with it, foreground with the driver's `modifier` list.
#[test]
fn modified_click_needs_its_grant_flag() {
    let mut rig = rig_with(&[GRANT_FLAG], None);
    let reply = cmd_click(&mut rig, "m1");
    assert_eq!(reply["code"], "modified_click_not_granted", "{reply}");
    assert!(clicks(&rig).is_empty());
    let g = rig.grant.id.clone();
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 0);
    // The plain coordinate click is unchanged under the same grant.
    let plain = json!({"pid": pid(), "window_id": WINDOW, "x": 10.0, "y": 20.0});
    assert_eq!(rig.call(CLICK_AT_TOOL, "p1", plain)["ok"], true);

    let mut rig = rig_with(&[GRANT_FLAG, MODIFIED_CLICK_FLAG], None);
    let reply = cmd_click(&mut rig, "m2");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        clicks(&rig),
        [
            json!({"pid": pid(), "window_id": WINDOW, "x": 10.0, "y": 20.0,
            "modifier": ["cmd", "shift"], "delivery_mode": "foreground"})
        ]
    );
    let line = rig
        .audit()
        .into_iter()
        .find(|r| r["phase"] == "forward" && r["tool"] == CLICK_AT_TOOL)
        .expect("forward line");
    assert_eq!(line["activates_app"], true, "{line}");
    assert_eq!(line["frame"]["on_top"]["windows_in_front"], 0, "{line}");
}

/// B: the flag without `coordinate_input` grants no click at all.
#[test]
fn modified_click_flag_alone_grants_no_coordinate_click() {
    let mut rig = rig_with(&[MODIFIED_CLICK_FLAG], None);
    assert_eq!(cmd_click(&mut rig, "m1")["code"], "tool_not_granted");
    assert!(clicks(&rig).is_empty());
}

/// B: a grant persisted with `coordinate_input` before the flag existed
/// loads without it, so a modified click under it stays refused.
#[test]
fn persisted_coordinate_input_grant_gains_no_modified_click() {
    let mut rig = rig_with(&[GRANT_FLAG], None);
    let path = rig.state().join("grants.json");
    let rows: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("grants")).expect("json");
    let tools = rows[0]["tools"].as_array().expect("tools");
    assert!(tools.contains(&json!(GRANT_FLAG)), "{tools:?}");
    let loaded = Grants::load(&path, 0.0).expect("load");
    let row = loaded.iter().next().expect("row");
    assert!(row.tools.contains(GRANT_FLAG));
    assert!(!row.tools.contains(MODIFIED_CLICK_FLAG));
    assert_eq!(
        cmd_click(&mut rig, "m1")["code"],
        "modified_click_not_granted"
    );
}

/// B: the consent dialog and the operator's grant listing name the flag.
#[test]
fn consent_dialog_and_listing_show_the_flag() {
    let rig = rig_with(&[GRANT_FLAG, MODIFIED_CLICK_FLAG], None);
    let text = rig.dialog.prompts.lock().expect("prompts")[0].text();
    assert!(text.contains(MODIFIED_CLICK_FLAG), "{text}");
    let rows = rig.op(&json!({"op": "grants"}));
    assert!(rows.to_string().contains(MODIFIED_CLICK_FLAG), "{rows}");
    let plain = rig_with(&[GRANT_FLAG], None);
    let text = plain.dialog.prompts.lock().expect("prompts")[0].text();
    assert!(!text.contains(MODIFIED_CLICK_FLAG), "{text}");
}

/// A covered granted window refuses the modified click before the driver.
#[test]
fn covered_modified_click_is_refused_before_the_driver() {
    let mut rig = rig_with(&[GRANT_FLAG, MODIFIED_CLICK_FLAG], None);
    let cover = WindowRecord {
        window_id: 99,
        pid: 4242,
        ..granted_on_screen()
    };
    rig.windows.set(Ok(vec![cover, granted_on_screen()]));
    assert_eq!(cmd_click(&mut rig, "c1")["code"], REFUSAL);
    assert!(clicks(&rig).is_empty());
}

#[test]
fn modified_click_counts_against_the_cap() {
    let mut rig = rig_with(&[GRANT_FLAG, MODIFIED_CLICK_FLAG], Some(1));
    assert_eq!(cmd_click(&mut rig, "a1")["ok"], true);
    assert_eq!(cmd_click(&mut rig, "a2")["code"], "action_cap_reached");
    assert_eq!(clicks(&rig).len(), 1, "no driver call past the cap");
}
