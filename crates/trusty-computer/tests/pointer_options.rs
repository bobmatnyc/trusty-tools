//! Scroll by coordinate and by page (issue #13163): the argument checks and
//! their refusal paths, the MCP routing, and the broker pipeline on the fake
//! daemon (`common::rig`): the frame and window-on-top gates before the
//! driver, and the action cap.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::rig::{Rig, WINDOW, pid};
use serde_json::{Map, Value, json};
use trusty_computer::host::Display;
use trusty_computer::mcp::routed_tool;
use trusty_computer::pointer::{CLICK_AT_TOOL, GRANT_FLAG, SCROLL_AT_TOOL, needs_on_top};
use trusty_computer::policy::{Scope, Verdict, check_call, rule};
use trusty_computer::window_order::{
    NOTIFICATION, NOTIFICATION_CENTER, NotificationWait, REFUSAL, UNAVAILABLE, WindowRecord,
};

fn scope() -> Scope {
    Scope {
        pids: [100].into_iter().collect(),
        ..Scope::default()
    }
}

fn code(tool: &str, args: Value) -> Option<&'static str> {
    check_call(tool, &args, &scope()).err().map(|e| e.code)
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

#[test]
fn scroll_options_are_checked() {
    let token = |extra: Value| {
        let mut a = json!({"pid": 100, "element_token": "t"});
        a.as_object_mut().expect("o").extend(obj(extra));
        a
    };
    let at = |extra: Value| {
        let mut a = json!({"pid": 100, "window_id": 7, "x": 3, "y": 4});
        a.as_object_mut().expect("o").extend(obj(extra));
        a
    };
    for (tool, args) in [
        ("scroll", token(json!({"direction": "down"}))),
        (
            "scroll",
            token(json!({"direction": "up", "by": "page", "amount": 2})),
        ),
        (SCROLL_AT_TOOL, at(json!({"direction": "left"}))),
        (
            SCROLL_AT_TOOL,
            at(json!({"direction": "down", "by": "line", "amount": 25})),
        ),
    ] {
        assert_eq!(code(tool, args.clone()), None, "{tool} {args}");
    }
    for (tool, args, want) in [
        // #13163: fail closed on a malformed scroll, element or coordinate.
        ("scroll", token(json!({})), "bad_scroll"),
        (
            "scroll",
            token(json!({"direction": "sideways"})),
            "bad_scroll",
        ),
        (
            "scroll",
            token(json!({"direction": "down", "by": "half"})),
            "bad_scroll",
        ),
        (
            "scroll",
            token(json!({"direction": "down", "amount": 0})),
            "bad_scroll",
        ),
        (
            "scroll",
            token(json!({"direction": "down", "amount": 26})),
            "bad_scroll",
        ),
        (
            "scroll",
            token(json!({"direction": "down", "amount": "3"})),
            "bad_scroll",
        ),
        // The element path still refuses a coordinate and a modifier.
        (
            "scroll",
            token(json!({"direction": "down", "x": 1, "y": 1})),
            "pixel_address",
        ),
        (
            "scroll",
            token(json!({"direction": "down", "modifiers": ["cmd"]})),
            "modifier",
        ),
        (SCROLL_AT_TOOL, at(json!({})), "bad_scroll"),
        (
            SCROLL_AT_TOOL,
            at(json!({"direction": "down", "amount": 100})),
            "bad_scroll",
        ),
        (
            SCROLL_AT_TOOL,
            at(json!({"direction": "down", "element_token": "t"})),
            "coordinate_arg",
        ),
        (
            SCROLL_AT_TOOL,
            at(json!({"direction": "down", "modifiers": ["cmd"]})),
            "coordinate_arg",
        ),
        (
            SCROLL_AT_TOOL,
            at(json!({"direction": "down", "delivery_mode": "foreground"})),
            "coordinate_arg",
        ),
        (
            SCROLL_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": -1, "y": 4, "direction": "down"}),
            "bad_coordinates",
        ),
        (
            SCROLL_AT_TOOL,
            json!({"pid": 100, "x": 1, "y": 4, "direction": "down"}),
            "window_required",
        ),
        (
            SCROLL_AT_TOOL,
            json!({"pid": 101, "window_id": 7, "x": 1, "y": 4, "direction": "down"}),
            "pid_out_of_scope",
        ),
    ] {
        assert_eq!(code(tool, args.clone()), Some(want), "{tool} {args}");
    }
    assert_eq!(
        rule(SCROLL_AT_TOOL).map(|r| r.verdict),
        Some(Verdict::Filter)
    );
    assert!(needs_on_top(SCROLL_AT_TOOL) && !needs_on_top(CLICK_AT_TOOL));
}

#[test]
fn scroll_with_a_coordinate_routes_to_scroll_at() {
    let token = obj(json!({"element_token": "t", "direction": "down"}));
    assert_eq!(routed_tool("computer_scroll", &token), Some("scroll"));
    for args in [
        json!({"x": 1, "y": 2}),
        json!({"x": 1}),
        json!({"y": 2, "element_token": "t"}),
    ] {
        assert_eq!(
            routed_tool("computer_scroll", &obj(args.clone())),
            Some(SCROLL_AT_TOOL),
            "{args}"
        );
    }
    assert_eq!(
        routed_tool("computer_click_at", &obj(json!({"x": 1}))),
        Some(CLICK_AT_TOOL)
    );
}

/// The daemon calls named `name`, each without the supervisor's `session` label.
fn driver_calls(rig: &Rig, name: &str) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(n, _)| n == name)
        .map(|(_, mut args)| {
            args.as_object_mut().expect("args").remove("session");
            args
        })
        .collect()
}

fn pointer_rig(max_actions: Option<u64>) -> Rig {
    let rig = Rig::with_cap(&[GRANT_FLAG], WINDOW, max_actions);
    rig.daemon(|d| d.set_frame(420.0, 252.0));
    rig
}

/// The granted window on screen at (100, 100), the rig's 420 x 252 frame at 1x.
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

fn scroll_at(rig: &mut Rig, rid: &str, x: f64) -> Value {
    let args = json!({"pid": pid(), "window_id": WINDOW, "x": x, "y": 20.0,
        "direction": "down", "by": "page", "amount": 2});
    rig.call(SCROLL_AT_TOOL, rid, args)
}

fn forward(rig: &Rig, tool: &str) -> Value {
    rig.audit()
        .into_iter()
        .find(|r| r["phase"] == "forward" && r["tool"] == tool)
        .expect("forward line")
}

#[test]
fn scroll_at_reaches_the_driver_when_on_top() {
    let mut rig = pointer_rig(None);
    rig.windows.set(Ok(vec![granted_on_screen()]));
    let reply = scroll_at(&mut rig, "s1", 30.0);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["confirmation"].is_object(), "{reply}");
    assert_eq!(
        driver_calls(&rig, "scroll"),
        [
            json!({"pid": pid(), "window_id": WINDOW, "x": 30.0, "y": 20.0,
            "direction": "down", "by": "page", "amount": 2, "delivery_mode": "background"})
        ]
    );
    let line = forward(&rig, SCROLL_AT_TOOL);
    assert!(line.get("activates_app").is_none(), "{line}");
    assert_eq!(line["frame"]["on_top"]["windows_in_front"], 0, "{line}");
}

/// Df8: a point outside the granted window, or a granted window covered at
/// the point, never reaches the driver and is never forwarded.
#[test]
fn covered_scroll_at_is_refused_before_the_driver() {
    let mut rig = pointer_rig(None);
    rig.windows.set(Ok(vec![granted_on_screen()]));
    let reply = scroll_at(&mut rig, "o1", 420.0);
    assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    let cover = WindowRecord {
        window_id: 99,
        pid: 4242,
        ..granted_on_screen()
    };
    rig.windows.set(Ok(vec![cover, granted_on_screen()]));
    let reply = scroll_at(&mut rig, "o2", 30.0);
    assert_eq!(reply["code"], REFUSAL, "{reply}");
    assert!(driver_calls(&rig, "scroll").is_empty());
    let forwards = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward")
        .count();
    assert_eq!(forwards, 0, "a refused input is never forwarded");
    // A plain coordinate click is still posted to the pid with no order read.
    let reads = rig.windows.reads.load(Ordering::SeqCst);
    let args = json!({"pid": pid(), "window_id": WINDOW, "x": 10.0, "y": 20.0});
    assert_eq!(rig.call(CLICK_AT_TOOL, "p1", args)["ok"], true);
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), reads);
}

#[test]
fn scroll_at_counts_against_the_cap() {
    let mut rig = pointer_rig(Some(2));
    rig.windows.set(Ok(vec![granted_on_screen()]));
    assert_eq!(scroll_at(&mut rig, "a1", 30.0)["ok"], true);
    assert_eq!(scroll_at(&mut rig, "a2", 30.0)["ok"], true);
    let reply = scroll_at(&mut rig, "a3", 30.0);
    assert_eq!(reply["code"], "action_cap_reached", "{reply}");
    assert_eq!(
        driver_calls(&rig, "scroll").len(),
        2,
        "no driver call past the cap"
    );
    let g = rig.grant.id.clone();
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 2);
}

#[test]
fn scroll_at_needs_the_coordinate_grant_and_element_scroll_takes_pages() {
    let mut rig = Rig::new();
    rig.daemon(|d| d.set_frame(420.0, 252.0));
    let reply = scroll_at(&mut rig, "g1", 30.0);
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    // A default grant scrolls an element by page through the driver's scroll.
    rig.windows.set(Ok(vec![granted_on_screen()]));
    rig.snap("s1");
    let args = json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-field",
        "direction": "down", "by": "page"});
    let reply = rig.call("scroll", "e1", args);
    assert_eq!(reply["ok"], true, "{reply}");
    let calls = driver_calls(&rig, "scroll");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        (&calls[0]["by"], &calls[0]["direction"]),
        (&json!("page"), &json!("down"))
    );
    // A malformed element scroll is refused before the driver.
    let bad = json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-field",
        "direction": "down", "by": "screen"});
    assert_eq!(rig.call("scroll", "e2", bad)["code"], "bad_scroll");
    assert_eq!(driver_calls(&rig, "scroll").len(), 1);
}

/// #13163 (T14): an element scroll is refused before the driver when any
/// window in front of the granted one overlaps its frame, or when the window
/// order cannot be read; the refusal is the drag's code, and nothing is
/// forwarded or counted.
#[test]
fn covered_element_scroll_is_refused_before_the_driver() {
    let mut rig = Rig::new();
    rig.snap("s1");
    let args = || {
        json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-field",
            "direction": "down"})
    };
    // A window of another app over one corner of the granted frame.
    let corner = WindowRecord {
        window_id: 99,
        pid: 4242,
        x: 500.0,
        y: 330.0,
        width: 50.0,
        height: 50.0,
        ..granted_on_screen()
    };
    rig.windows.set(Ok(vec![corner, granted_on_screen()]));
    let reply = rig.call("scroll", "c1", args());
    assert_eq!(reply["code"], REFUSAL, "{reply}");
    // The granted window missing from the list fails closed.
    rig.windows.set(Ok(vec![]));
    assert_eq!(rig.call("scroll", "c2", args())["code"], REFUSAL);
    // An unreadable window order fails closed.
    rig.windows.set(Err("no window server".into()));
    assert_eq!(rig.call("scroll", "c3", args())["code"], UNAVAILABLE);
    assert!(driver_calls(&rig, "scroll").is_empty());
    let forwards = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward" && r["tool"] == "scroll")
        .count();
    assert_eq!(forwards, 0, "a refused scroll is never forwarded");
    // A window that only shares an edge does not cover; the scroll goes through.
    let beside = WindowRecord {
        window_id: 99,
        pid: 4242,
        x: 520.0,
        ..granted_on_screen()
    };
    rig.windows.set(Ok(vec![beside, granted_on_screen()]));
    let reply = rig.call("scroll", "c4", args());
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "scroll").len(), 1);
}

/// The Studio display of the release gate, 3440 x 1440 points (#13511).
fn studio() -> Display {
    Display {
        id: 1,
        main: true,
        x: 0.0,
        y: 0.0,
        width: 3440.0,
        height: 1440.0,
        pixel_width: 3440,
        pixel_height: 1440,
    }
}

/// The display-sized Notification Center overlay of pid 4343 at layer 21 (#13511).
fn overlay() -> WindowRecord {
    WindowRecord {
        window_id: 19,
        pid: 4343,
        layer: 21,
        x: 0.0,
        y: 0.0,
        width: 3440.0,
        height: 1440.0,
    }
}

/// `rig` with the overlay in front of the granted window and `displays` read.
fn under_overlay(rig: &Rig, displays: Result<Vec<Display>, String>) {
    rig.windows.set_executable(4343, NOTIFICATION_CENTER);
    rig.broker.set_notification_wait(NotificationWait {
        total: Duration::from_millis(40),
        poll: Duration::from_millis(5),
    });
    *rig.host.displays.lock().expect("displays") = displays;
    rig.windows.set(Ok(vec![overlay(), granted_on_screen()]));
}

fn scroll_element(rig: &mut Rig, rid: &str) -> Value {
    let args = json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-field",
        "direction": "down"});
    rig.call("scroll", rid, args)
}

/// #13511: the element scroll gate skips the full-display Notification
/// Center overlay as the drag gate does; the scroll reaches the driver.
#[test]
fn full_display_notification_overlay_admits_the_element_scroll() {
    let mut rig = Rig::new();
    rig.snap("s1");
    under_overlay(&rig, Ok(vec![studio()]));
    let reply = scroll_element(&mut rig, "o1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "scroll").len(), 1);
}

/// #13511: a coordinate scroll under the overlay alone reaches the driver;
/// a point outside the granted window is still refused.
#[test]
fn full_display_notification_overlay_admits_the_coordinate_scroll() {
    let mut rig = pointer_rig(None);
    under_overlay(&rig, Ok(vec![studio()]));
    let reply = scroll_at(&mut rig, "o1", 420.0);
    assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    assert!(driver_calls(&rig, "scroll").is_empty());
    let reply = scroll_at(&mut rig, "o2", 30.0);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "scroll").len(), 1);
}

/// #13511: with the display list unreadable the overlay covers both scrolls.
#[test]
fn overlay_with_an_unreadable_display_list_refuses_both_scrolls() {
    let mut rig = Rig::new();
    rig.snap("s1");
    under_overlay(&rig, Err("no display list".into()));
    let reply = scroll_element(&mut rig, "o1");
    assert_eq!(reply["code"], NOTIFICATION, "{reply}");
    assert!(driver_calls(&rig, "scroll").is_empty());
    let mut rig = pointer_rig(None);
    under_overlay(&rig, Err("no display list".into()));
    let reply = scroll_at(&mut rig, "o2", 30.0);
    assert_eq!(reply["code"], NOTIFICATION, "{reply}");
    assert!(driver_calls(&rig, "scroll").is_empty());
}

/// #13511: both scrolls refuse when macOS gives the event to the overlay, to
/// no window, or cannot answer; an element scroll asks a grid over the window.
#[test]
fn mouse_event_owner_decides_both_scrolls() {
    type Answer = fn(usize) -> Result<Vec<u64>, String>;
    let cases: [(&str, Answer, &str); 3] = [
        ("overlay", |n| Ok(vec![19; n]), NOTIFICATION),
        ("no window", |n| Ok(vec![0; n]), REFUSAL),
        ("query fails", |_| Err("no AppKit".into()), UNAVAILABLE),
    ];
    for (label, answer, want) in cases {
        let mut rig = Rig::new();
        rig.snap("s1");
        under_overlay(&rig, Ok(vec![studio()]));
        rig.hits.set(move |p| answer(p.len()));
        let reply = scroll_element(&mut rig, "o1");
        assert_eq!(reply["code"], want, "element, {label}: {reply}");
        assert!(driver_calls(&rig, "scroll").is_empty(), "{label}");
        // 420 x 252 points: eleven columns, seven rows.
        assert_eq!(rig.hits.asked.lock().expect("asked")[0].len(), 77);
        let mut rig = pointer_rig(None);
        under_overlay(&rig, Ok(vec![studio()]));
        rig.hits.set(move |p| answer(p.len()));
        let reply = scroll_at(&mut rig, "o2", 30.0);
        assert_eq!(reply["code"], want, "coordinate, {label}: {reply}");
        assert!(driver_calls(&rig, "scroll").is_empty(), "{label}");
        assert_eq!(
            rig.hits.asked.lock().expect("asked")[0],
            [(130.0, 120.0)],
            "{label}"
        );
    }
}
