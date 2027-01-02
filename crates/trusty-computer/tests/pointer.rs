//! Coordinate input bounded to the granted window (issue #11696 Phase A):
//! the argument checks, the frame and bounds helpers, the grant flag, and the
//! broker pipeline against the fake daemon, including the delegation-authority
//! refusal of a point outside the window as it is at event time, and the
//! window-on-top gate of a drag (#11756), and the bounded re-check of a drag
//! a system notification covers (#11813).

mod common;

use common::rig::{Conn, Rig, WINDOW, call, consent, grant_req, pid};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_computer::grants::DEFAULT_TOOLS;
use trusty_computer::host::Display;
use trusty_computer::pointer::{
    CLICK_AT_TOOL, DRAG_TOOL, Frame, GRANT_FLAG, disabled, frame, grant_name, within,
};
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

#[test]
fn coordinate_args_are_checked() {
    let click = json!({"pid": 100, "window_id": 7, "x": 1.5, "y": 0});
    assert_eq!(code(CLICK_AT_TOOL, click), None);
    let drag = json!({"pid": 100, "window_id": 7, "from_x": 0, "from_y": 1, "to_x": 2, "to_y": 3});
    assert_eq!(code(DRAG_TOOL, drag), None);
    for (tool, args, want) in [
        (
            CLICK_AT_TOOL,
            json!({"pid": 101, "window_id": 7, "x": 1, "y": 1}),
            "pid_out_of_scope",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "x": 1, "y": 1}),
            "window_required",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": 1}),
            "bad_coordinates",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": -1, "y": 1}),
            "bad_coordinates",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": "1", "y": 1}),
            "bad_coordinates",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": 1, "y": 1, "modifier": ["cmd"]}),
            "coordinate_arg",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": 1, "y": 1, "scope": "desktop"}),
            "coordinate_arg",
        ),
        (
            CLICK_AT_TOOL,
            json!({"pid": 100, "window_id": 7, "x": 1, "y": 1, "from_zoom": true}),
            "coordinate_arg",
        ),
        (
            DRAG_TOOL,
            json!({"pid": 100, "window_id": 7, "from_x": 0, "from_y": 1, "to_x": 2}),
            "bad_coordinates",
        ),
        (
            DRAG_TOOL,
            json!({"pid": 100, "window_id": 7, "from_x": 0, "from_y": 1, "to_x": 2, "to_y": 3, "delivery_mode": "foreground"}),
            "coordinate_arg",
        ),
    ] {
        assert_eq!(code(tool, args.clone()), Some(want), "{tool} {args}");
    }
    for tool in [CLICK_AT_TOOL, DRAG_TOOL] {
        assert_eq!(rule(tool).map(|r| r.verdict), Some(Verdict::Filter));
    }
    // The driver's own pixel tool stays DENY; only the bounded broker tool reaches it.
    assert_eq!(rule("drag").map(|r| r.verdict), Some(Verdict::Deny));
}

/// A daemon capture of `window` reporting a `w` x `h` frame.
fn capture(window: u64, w: f64, h: f64) -> Value {
    json!({"structuredContent": {"window_id": window, "screenshot_frame_valid": true,
        "screenshot_width": w, "screenshot_height": h}})
}

#[test]
fn frame_needs_a_valid_capture_of_the_window() {
    assert_eq!(
        frame(&capture(7, 420.0, 252.0), 7),
        Ok(Frame {
            width: 420.0,
            height: 252.0
        })
    );
    let mut invalid = capture(7, 420.0, 252.0);
    invalid["structuredContent"]["screenshot_frame_valid"] = json!(false);
    let mut errored = capture(7, 420.0, 252.0);
    errored["structuredContent"]["screenshot_error"] = json!("px_frame_mismatch");
    let mut sizeless = capture(7, 420.0, 252.0);
    sizeless["structuredContent"]
        .as_object_mut()
        .map(|o| o.remove("screenshot_height"));
    for bad in [
        capture(8, 420.0, 252.0),
        capture(7, 0.0, 252.0),
        invalid,
        errored,
        sizeless,
        json!({"content": []}),
    ] {
        let code = frame(&bad, 7).err().map(|(c, _)| c);
        assert_eq!(code, Some("frame_unavailable"), "{bad}");
    }
}

#[test]
fn within_admits_inside_and_refuses_edges_and_beyond() {
    let f = Frame {
        width: 100.0,
        height: 50.0,
    };
    assert!(within(f, &[(0.0, 0.0), (99.9, 49.9)]).is_ok());
    for p in [(100.0, 10.0), (10.0, 50.0), (f64::NAN, 1.0), (1e9, 1.0)] {
        let code = within(f, &[(1.0, 1.0), p]).err().map(|(c, _)| c);
        assert_eq!(code, Some("coordinates_out_of_bounds"), "{p:?}");
    }
}

#[test]
fn coordinate_tools_need_the_grant_flag() {
    assert_eq!(grant_name(CLICK_AT_TOOL), GRANT_FLAG);
    assert_eq!(grant_name(DRAG_TOOL), GRANT_FLAG);
    assert_eq!(grant_name("click"), "click");
    assert!(!DEFAULT_TOOLS.contains(&GRANT_FLAG));
    // A default grant may not use either tool.
    let mut rig = Rig::new();
    let reply = rig.call(
        CLICK_AT_TOOL,
        "c1",
        json!({"pid": pid(), "window_id": WINDOW, "x": 0, "y": 0}),
    );
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    // Neither tool is grantable by its own name; only the flag grants them.
    for tool in [CLICK_AT_TOOL, DRAG_TOOL] {
        let reply = consent(
            &rig.server.operator,
            &rig.dialog,
            &grant_req(&[tool], WINDOW),
        );
        assert_eq!(reply["code"], "bad_tool", "{tool}: {reply}");
    }
    assert!(driver_calls(&rig, "click").is_empty());
}

/// The daemon calls named `name`, each without the broker's `session` label.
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

fn pointer_rig(w: f64, h: f64) -> Rig {
    let rig = Rig::with(&[GRANT_FLAG], WINDOW);
    rig.daemon(|d| d.set_frame(w, h));
    rig
}

fn click_at(rig: &mut Rig, rid: &str, x: f64, y: f64) -> Value {
    rig.call(
        CLICK_AT_TOOL,
        rid,
        json!({"pid": pid(), "window_id": WINDOW, "x": x, "y": y}),
    )
}

#[test]
fn click_at_reaches_driver_inside_the_frame() {
    let mut rig = pointer_rig(420.0, 252.0);
    let reply = click_at(&mut rig, "c1", 10.0, 20.0);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["confirmation"].is_object(), "{reply}");
    assert!(!reply.to_string().contains(common::FAKE_PNG), "{reply}");
    assert_eq!(
        driver_calls(&rig, "click"),
        [
            json!({"pid": pid(), "window_id": WINDOW, "x": 10.0, "y": 20.0,
            "delivery_mode": "background"})
        ]
    );
    // The frame is read with a capture just before the click.
    let reads = driver_calls(&rig, "get_window_state");
    assert_eq!(reads[0]["include_screenshot"], true, "{reads:?}");
    let forward = rig
        .audit()
        .into_iter()
        .find(|r| r["phase"] == "forward" && r["tool"] == CLICK_AT_TOOL)
        .expect("forward line");
    assert_eq!(forward["frame"], json!({"width": 420.0, "height": 252.0}));
}

/// Df8: the delegation-authority refusal. A point outside the granted window
/// never reaches the driver.
#[test]
fn click_at_outside_the_current_frame_is_refused() {
    let mut rig = pointer_rig(420.0, 252.0);
    for (i, (x, y)) in [(420.0, 10.0), (10.0, 252.0), (5000.0, 5000.0)]
        .into_iter()
        .enumerate()
    {
        let reply = click_at(&mut rig, &format!("o{i}"), x, y);
        assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    }
    assert!(driver_calls(&rig, "click").is_empty());
    let forwards = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward")
        .count();
    assert_eq!(forwards, 0, "a refused point is never forwarded");
}

/// The agent's view of the window is stale: the point was inside when it
/// looked, the window shrank before the call, and the call is refused.
#[test]
fn shrunk_window_refuses_a_point_valid_in_the_agents_view() {
    let mut rig = pointer_rig(420.0, 252.0);
    let reply = click_at(&mut rig, "c1", 300.0, 200.0);
    assert_eq!(reply["ok"], true, "{reply}");
    rig.daemon(|d| d.set_frame(200.0, 150.0));
    let reply = click_at(&mut rig, "c2", 300.0, 200.0);
    assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    assert_eq!(driver_calls(&rig, "click").len(), 1);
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

fn drag(rig: &mut Rig, rid: &str) -> Value {
    let args = json!({"pid": pid(), "window_id": WINDOW, "from_x": 5, "from_y": 6, "to_x": 50, "to_y": 60});
    rig.call(DRAG_TOOL, rid, args)
}

/// #11756: a drag on top along its path reaches the driver, in the foreground.
#[test]
fn drag_at_reaches_driver_when_on_top() {
    assert_eq!(disabled(DRAG_TOOL), None);
    assert!(trusty_computer::manifest::TOOLS.contains(&"drag"));
    let mut rig = pointer_rig(420.0, 252.0);
    rig.windows.set(Ok(vec![granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        driver_calls(&rig, "drag"),
        [
            json!({"pid": pid(), "window_id": WINDOW, "from_x": 5, "from_y": 6,
            "to_x": 50, "to_y": 60, "delivery_mode": "foreground"})
        ]
    );
    let forward = rig
        .audit()
        .into_iter()
        .find(|r| r["phase"] == "forward" && r["tool"] == DRAG_TOOL)
        .expect("forward line");
    assert_eq!(forward["activates_app"], true);
    assert_eq!(forward["frame"]["on_top"]["windows_in_front"], 0);
}

/// #11756 (Df8): a drag whose path another window covers, or whose window is
/// not on screen, or whose window order cannot be read, never reaches the
/// driver and is never forwarded. A click reads no window order.
#[test]
fn covered_drag_is_refused_before_the_driver() {
    let mut rig = pointer_rig(420.0, 252.0);
    let cover = WindowRecord {
        window_id: 99,
        pid: 4242,
        ..granted_on_screen()
    };
    for (i, (list, want)) in [
        (Ok(vec![cover, granted_on_screen()]), REFUSAL),
        (Ok(vec![]), REFUSAL),
        (Err("no window server".to_owned()), UNAVAILABLE),
    ]
    .into_iter()
    .enumerate()
    {
        rig.windows.set(list);
        let reply = drag(&mut rig, &format!("d{i}"));
        assert_eq!(reply["code"], want, "{reply}");
    }
    assert!(driver_calls(&rig, "drag").is_empty());
    let forwards = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward")
        .count();
    assert_eq!(forwards, 0, "a refused drag is never forwarded");
    let reads = rig.windows.reads.load(Ordering::SeqCst);
    assert_eq!(reads, 3);
    let reply = click_at(&mut rig, "c1", 10.0, 20.0);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), reads);
}

#[test]
fn frame_read_failure_refuses_the_input() {
    let mut rig = pointer_rig(420.0, 252.0);
    rig.daemon(|d| d.break_readback());
    let reply = click_at(&mut rig, "c1", 1.0, 1.0);
    assert_eq!(reply["code"], "frame_unavailable", "{reply}");
    let mut rig = pointer_rig(420.0, 252.0);
    rig.daemon(|d| d.set_snapshot_mode("text_only"));
    let reply = click_at(&mut rig, "c1", 1.0, 1.0);
    assert_eq!(reply["code"], "frame_unavailable", "{reply}");
    let reply = rig.call(
        CLICK_AT_TOOL,
        "c2",
        json!({"pid": pid(), "window_id": WINDOW + 1, "x": 1, "y": 1}),
    );
    assert_eq!(reply["code"], "window_out_of_scope", "{reply}");
    assert!(driver_calls(&rig, "click").is_empty());
}

/// The notification process's pid in the broker tests (#11813).
const NC: u32 = 4343;

/// A notification banner of `pid` at layer 21 over the drag's start point.
fn banner(pid: u32) -> WindowRecord {
    WindowRecord {
        window_id: 37,
        pid,
        layer: 21,
        x: 90.0,
        y: 90.0,
        width: 300.0,
        height: 80.0,
    }
}

/// A drag rig whose pid [`NC`] runs the system notification executable.
fn banner_rig(total: Duration, poll: Duration) -> Rig {
    let rig = pointer_rig(420.0, 252.0);
    rig.windows.set_executable(NC, NOTIFICATION_CENTER);
    rig.broker
        .set_notification_wait(NotificationWait { total, poll });
    rig
}

/// Audit lines of `tool` refused with `code`.
fn refusals(rig: &Rig, code: &str) -> Vec<Value> {
    rig.audit()
        .into_iter()
        .filter(|r| r["refused"] == code && r["tool"] == DRAG_TOOL)
        .collect()
}

/// #11813: a banner over the path that clears while the broker waits lets
/// the same drag request reach the driver, with no operator and no new grant;
/// every covered read was refused and audited, and only the clear read sent it.
#[test]
fn notification_that_clears_lets_the_same_drag_reach_the_driver() {
    let mut rig = banner_rig(Duration::from_secs(5), Duration::from_millis(1));
    let covered = vec![banner(NC), granted_on_screen()];
    rig.windows.queue(Ok(covered.clone()));
    rig.windows.queue(Ok(covered));
    rig.windows.set(Ok(vec![granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "drag").len(), 1);
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), 3);
    let waits = refusals(&rig, NOTIFICATION);
    assert_eq!(waits.len(), 2, "{waits:?}");
    assert_eq!(waits[1]["notification_retry"], 1);
    let forwards: Vec<Value> = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward" && r["tool"] == DRAG_TOOL)
        .collect();
    assert_eq!(forwards.len(), 1);
    assert_eq!(forwards[0]["notification_retry"], 2);
}

/// #11813: a banner that stays past the wait is refused with its own code,
/// a message for an operator naming pid and layer, and the time waited; the
/// driver never sees the drag. A broker that ignored notification windows
/// would send it.
#[test]
fn notification_that_persists_is_refused_for_an_operator() {
    let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
    rig.windows.set(Ok(vec![banner(NC), granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["code"], NOTIFICATION, "{reply}");
    let detail = reply["error"].as_str().expect("detail");
    for part in [
        "pid 4343",
        "layer 21",
        "system notification",
        "an operator must dismiss",
    ] {
        assert!(detail.contains(part), "{part}: {detail}");
    }
    assert!(
        !detail.contains("focus the granted window first"),
        "{detail}"
    );
    assert!(reply["waited_ms"].as_u64().is_some(), "{reply}");
    assert!(driver_calls(&rig, "drag").is_empty());
    assert!(rig.windows.reads.load(Ordering::SeqCst) >= 2);
    let lines = refusals(&rig, NOTIFICATION);
    assert!(!lines.is_empty());
    for line in &lines {
        // Argument keys and lengths, never values.
        assert!(line["args"]["keys"].is_array(), "{line}");
        assert!(!line.to_string().contains("\"from_x\":5"), "{line}");
    }
    let forwards = rig
        .audit()
        .into_iter()
        .filter(|r| r["phase"] == "forward")
        .count();
    assert_eq!(forwards, 0, "a covered drag is never forwarded");
}

/// #11813: only the system notification process is a banner. A raised
/// window of another process, even one whose executable is named
/// NotificationCenter, or whose executable cannot be read, and a layer-0
/// window of the notification process, are ordinary covers: refused at once,
/// one read each, no wait.
#[test]
fn notification_lookalike_of_another_process_is_an_ordinary_cover() {
    let mut rig = banner_rig(Duration::from_secs(5), Duration::from_millis(1));
    rig.windows.set_executable(
        4444,
        "/Applications/NotificationCenter.app/Contents/MacOS/NotificationCenter",
    );
    let flat = WindowRecord {
        layer: 0,
        ..banner(NC)
    };
    for (i, cover) in [banner(4444), banner(4545), flat].into_iter().enumerate() {
        rig.windows.set(Ok(vec![cover, granted_on_screen()]));
        let before = rig.windows.reads.load(Ordering::SeqCst);
        let reply = drag(&mut rig, &format!("d{i}"));
        assert_eq!(reply["code"], REFUSAL, "{i}: {reply}");
        assert_eq!(rig.windows.reads.load(Ordering::SeqCst), before + 1, "{i}");
    }
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// #11813: a banner clear of the drag path delays nothing.
#[test]
fn notification_off_the_drag_path_does_not_delay_the_drag() {
    let mut rig = banner_rig(Duration::from_secs(5), Duration::from_millis(1));
    let aside = WindowRecord {
        x: 600.0,
        y: 0.0,
        ..banner(NC)
    };
    rig.windows.set(Ok(vec![aside, granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), 1);
    assert_eq!(driver_calls(&rig, "drag").len(), 1);
}

/// #11813: the wait holds no broker lock, so an operator revoke answers at
/// once and ends the wait with the revoke's refusal; the drag is never sent.
#[test]
fn operator_revoke_ends_a_notification_wait() {
    let mut rig = banner_rig(Duration::from_secs(10), Duration::from_millis(20));
    rig.windows.set(Ok(vec![banner(NC), granted_on_screen()]));
    // The rig's session holds the lease; drag on it from another thread.
    let mut agent = std::mem::replace(&mut rig.conn, Conn::open(&rig.server.agent));
    let args = json!({"pid": pid(), "window_id": WINDOW, "from_x": 5, "from_y": 6, "to_x": 50, "to_y": 60});
    let req = call(&rig.grant.id, DRAG_TOOL, "d1", args);
    let begun = Instant::now();
    let dragging = std::thread::spawn(move || agent.send(&req));
    while rig.windows.reads.load(Ordering::SeqCst) < 2 {
        assert!(
            begun.elapsed() < Duration::from_secs(5),
            "the wait did not start"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let revoked = rig.op(&json!({"op": "revoke", "grant_id": rig.grant.id}));
    assert_eq!(revoked["ok"], true, "{revoked}");
    let reply = dragging.join().expect("drag thread");
    assert!(
        begun.elapsed() < Duration::from_secs(5),
        "the wait ran to its cap"
    );
    assert_ne!(reply["ok"], true, "{reply}");
    assert_ne!(reply["code"], NOTIFICATION, "{reply}");
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// The release-gate Studio display: 3440 x 1440 points at the origin (#13511).
fn studio_display(rig: &Rig) {
    *rig.host.displays.lock().expect("displays") = Ok(vec![Display {
        id: 1,
        main: true,
        x: 0.0,
        y: 0.0,
        width: 3440.0,
        height: 1440.0,
        pixel_width: 3440,
        pixel_height: 1440,
    }]);
}

/// The display-sized overlay of `pid` at `layer`: window 19, the whole display.
fn widget_overlay(pid: u32, layer: i64) -> WindowRecord {
    WindowRecord {
        window_id: 19,
        pid,
        layer,
        x: 0.0,
        y: 0.0,
        width: 3440.0,
        height: 1440.0,
    }
}

/// A drag under `cover` on the Studio display is refused `want` at once (one read, no wait).
fn refused_at_once(cover: WindowRecord, want: &str) {
    let mut rig = banner_rig(Duration::from_secs(5), Duration::from_millis(1));
    rig.windows.set_executable(
        4444,
        "/Applications/NotificationCenter.app/Contents/MacOS/NotificationCenter",
    );
    studio_display(&rig);
    // Clear of the Dock's 160-point edge bands, so only a whole-frame cover meets the drag.
    let granted = WindowRecord {
        x: 400.0,
        y: 400.0,
        ..granted_on_screen()
    };
    rig.windows.set(Ok(vec![cover, granted]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["code"], want, "{reply}");
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), 1);
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// #13511 (a): the full-display Notification Center overlay at layer 21 is
/// no cover; when macOS names the granted window along the path (the rig's
/// default answer), the drag reaches the driver on the first read, with no
/// notification wait.
#[test]
fn full_display_notification_overlay_admits_the_drag() {
    let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
    studio_display(&rig);
    rig.windows
        .set(Ok(vec![widget_overlay(NC, 21), granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "drag").len(), 1);
    assert_eq!(rig.windows.reads.load(Ordering::SeqCst), 1);
    let forward = rig
        .audit()
        .into_iter()
        .find(|r| r["phase"] == "forward" && r["tool"] == DRAG_TOOL)
        .expect("forward line");
    assert_eq!(forward["frame"]["on_top"]["windows_in_front"], 1);
}

/// #13511 (b): the same geometry and layer owned by another process (here
/// one whose executable is named NotificationCenter) is an ordinary cover.
#[test]
fn overlay_geometry_of_another_process_still_refuses_at_any_layer() {
    // 20 is the Dock's layer: only the Dock's own window may shrink to its edges.
    for layer in [0, 3, 20, 21, 25, 1000] {
        refused_at_once(widget_overlay(4444, layer), REFUSAL);
    }
}

/// #13511 (c): a Notification Center window smaller than the display (a
/// banner) on the drag path still covers, beside the overlay.
#[test]
fn notification_banner_beside_the_overlay_still_refuses_the_drag() {
    let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
    studio_display(&rig);
    rig.windows.set(Ok(vec![
        banner(NC),
        widget_overlay(NC, 21),
        granted_on_screen(),
    ]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["code"], NOTIFICATION, "{reply}");
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// #13511 (d): a display-sized Notification Center window at layer 0 or
/// below is an ordinary cover, as before.
#[test]
fn display_sized_notification_window_at_a_normal_layer_still_refuses() {
    refused_at_once(widget_overlay(NC, 0), REFUSAL);
    refused_at_once(widget_overlay(NC, -1), REFUSAL);
}

/// #13511 (e): an overlay whose owner's executable cannot be read
/// (`proc_pidpath` fails) is a cover (fail closed).
#[test]
fn overlay_with_an_unreadable_owner_still_refuses_the_drag() {
    refused_at_once(widget_overlay(4545, 21), REFUSAL);
}

/// #13511: with the display list unreadable no window is the overlay, so a
/// drag under it is refused and never reaches the driver.
#[test]
fn overlay_with_an_unreadable_display_list_still_refuses_the_drag() {
    let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
    *rig.host.displays.lock().expect("displays") = Err("no display list".into());
    rig.windows
        .set(Ok(vec![widget_overlay(NC, 21), granted_on_screen()]));
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["code"], NOTIFICATION, "{reply}");
    assert!(rig.host.reads.load(Ordering::SeqCst) >= 1);
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// #13511: the overlay admits no point outside the granted window; neither
/// end of a drag may leave its frame.
#[test]
fn drag_outside_the_frame_under_the_overlay_is_refused() {
    let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
    studio_display(&rig);
    rig.windows
        .set(Ok(vec![widget_overlay(NC, 21), granted_on_screen()]));
    for (rid, from_x, to_x) in [("d1", 5, 420), ("d2", 420, 5)] {
        let args = json!({"pid": pid(), "window_id": WINDOW, "from_x": from_x, "from_y": 6,
            "to_x": to_x, "to_y": 60});
        let reply = rig.call(DRAG_TOOL, rid, args);
        assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    }
    assert!(driver_calls(&rig, "drag").is_empty());
}

/// #13511: under the overlay the window that takes the mouse event decides.
/// Anything but the granted window at any sampled point, and every failed or
/// partial answer, refuses before the driver; the overlay itself keeps the
/// notification code.
#[test]
fn mouse_event_owner_decides_the_drag() {
    // The answer with `other` in the middle of the path and the granted window elsewhere.
    fn mid(n: usize, other: u64) -> Vec<u64> {
        let mut hits = vec![WINDOW; n];
        hits[n / 2] = other;
        hits
    }
    type Answer = fn(usize) -> Result<Vec<u64>, String>;
    let cases: [(&str, Answer, &str); 6] = [
        ("overlay", |n| Ok(mid(n, 19)), NOTIFICATION),
        ("unlisted window", |n| Ok(mid(n, 555)), REFUSAL),
        ("no window", |n| Ok(mid(n, 0)), REFUSAL),
        ("query fails", |_| Err("no AppKit".into()), UNAVAILABLE),
        ("short answer", |n| Ok(vec![WINDOW; n - 1]), UNAVAILABLE),
        ("empty answer", |_| Ok(vec![]), UNAVAILABLE),
    ];
    for (label, answer, want) in cases {
        let mut rig = banner_rig(Duration::from_millis(40), Duration::from_millis(5));
        studio_display(&rig);
        rig.windows
            .set(Ok(vec![widget_overlay(NC, 21), granted_on_screen()]));
        rig.hits.set(move |p| answer(p.len()));
        let reply = drag(&mut rig, "d1");
        assert_eq!(reply["code"], want, "{label}: {reply}");
        assert!(driver_calls(&rig, "drag").is_empty(), "{label}");
    }
}

/// #13511: the broker asks along the desktop path, both ends included, and a
/// banner in the overlay that clears lets the same drag through (#11813).
#[test]
fn banner_in_the_overlay_that_clears_lets_the_drag_through() {
    let mut rig = banner_rig(Duration::from_secs(5), Duration::from_millis(1));
    studio_display(&rig);
    rig.windows
        .set(Ok(vec![widget_overlay(NC, 21), granted_on_screen()]));
    let asks = std::sync::atomic::AtomicU64::new(0);
    rig.hits.set(move |p| {
        let shown = asks.fetch_add(1, Ordering::SeqCst) < 2;
        Ok(vec![if shown { 19 } else { WINDOW }; p.len()])
    });
    let reply = drag(&mut rig, "d1");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(driver_calls(&rig, "drag").len(), 1);
    assert_eq!(refusals(&rig, NOTIFICATION).len(), 2);
    let asked = rig.hits.asked.lock().expect("asked");
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0].first(), Some(&(105.0, 106.0)));
    assert_eq!(asked[0].last(), Some(&(150.0, 160.0)));
}

/// #13511: a point outside the granted window refuses before macOS is asked.
#[test]
fn points_outside_the_window_are_never_asked() {
    let mut rig = pointer_rig(420.0, 252.0);
    rig.windows.set(Ok(vec![granted_on_screen()]));
    let args = json!({"pid": pid(), "window_id": WINDOW, "from_x": 5, "from_y": 6,
        "to_x": 420, "to_y": 60});
    let reply = rig.call(DRAG_TOOL, "d1", args);
    assert_eq!(reply["code"], "coordinates_out_of_bounds", "{reply}");
    assert!(rig.hits.asked.lock().expect("asked").is_empty());
}
