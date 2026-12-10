//! The region zoom (issue #13164): the argument checks, the window-bounds
//! check, the image reduction, and the broker pipeline on the fake daemon
//! (`common::rig`): the out-of-window refusal before the driver, and the
//! screenshot refusals (password field, incomplete tree) before and after
//! the crop.

mod common;

use common::FAKE_PNG;
use common::rig::{Rig, WINDOW, pid};
use serde_json::{Value, json};
use trusty_computer::action_cap::is_counted;
use trusty_computer::pointer::Frame;
use trusty_computer::policy::{Scope, Verdict, check_call, rule};
use trusty_computer::screenshot::MAX_IMAGE_BASE64;
use trusty_computer::zoom::{DRIVER_TOOL, ZOOM_TOOL, image, within};

fn scope() -> Scope {
    Scope {
        pids: [100].into_iter().collect(),
        ..Scope::default()
    }
}

fn code(args: Value) -> Option<&'static str> {
    check_call(ZOOM_TOOL, &args, &scope()).err().map(|e| e.code)
}

#[test]
fn zoom_args_are_checked() {
    let ok = json!({"pid": 100, "window_id": 7, "x1": 0, "y1": 0.5, "x2": 10, "y2": 4});
    assert_eq!(code(ok), None);
    for (args, want) in [
        (
            json!({"pid": 101, "window_id": 7, "x1": 0, "y1": 0, "x2": 1, "y2": 1}),
            "pid_out_of_scope",
        ),
        (
            json!({"pid": 100, "x1": 0, "y1": 0, "x2": 1, "y2": 1}),
            "window_required",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": 0, "y1": 0, "x2": 1}),
            "bad_region",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": -1, "y1": 0, "x2": 1, "y2": 1}),
            "bad_region",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": "0", "y1": 0, "x2": 1, "y2": 1}),
            "bad_region",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": 5, "y1": 0, "x2": 5, "y2": 1}),
            "bad_region",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": 0, "y1": 3, "x2": 1, "y2": 2}),
            "bad_region",
        ),
        (
            json!({"pid": 100, "window_id": 7, "x1": 0, "y1": 0, "x2": 1, "y2": 1, "scope": "desktop"}),
            "zoom_arg",
        ),
    ] {
        assert_eq!(code(args.clone()), Some(want), "{args}");
    }
    assert_eq!(rule(ZOOM_TOOL).map(|r| r.verdict), Some(Verdict::Filter));
    // The driver's own zoom stays DENY: only the bounded broker tool reaches it.
    assert_eq!(rule(DRIVER_TOOL).map(|r| r.verdict), Some(Verdict::Deny));
    assert!(trusty_computer::manifest::TOOLS.contains(&DRIVER_TOOL));
    assert!(!is_counted(ZOOM_TOOL), "an image read is not an action");
}

#[test]
fn region_within_admits_inside_and_refuses_beyond() {
    let frame = Frame {
        width: 400.0,
        height: 300.0,
    };
    assert_eq!(within([0.0, 0.0, 400.0, 300.0], frame), Ok(()));
    assert_eq!(within([10.0, 10.0, 20.0, 20.0], frame), Ok(()));
    for region in [
        [0.0, 0.0, 400.5, 10.0],
        [0.0, 0.0, 10.0, 301.0],
        [0.0, 0.0, f64::NAN, 10.0],
    ] {
        let (code, _) = within(region, frame).expect_err("outside");
        assert_eq!(code, "region_out_of_bounds", "{region:?}");
    }
}

fn jpeg_reply(data: &str) -> Value {
    json!({"content": [{"type": "text", "text": "Zoom region"},
        {"type": "image", "data": data, "mimeType": "image/jpeg"}],
        "structuredContent": {"mime_type": "image/jpeg"}})
}

#[test]
fn zoom_image_keeps_one_image_only() {
    let out = image(&jpeg_reply("abcd"), 9, 7, [1.0, 2.0, 3.0, 4.0]).expect("image");
    assert_eq!(
        out,
        json!({"window_id": 7, "pid": 9, "mime_type": "image/jpeg",
            "region": {"x1": 1.0, "y1": 2.0, "x2": 3.0, "y2": 4.0}, "image": "abcd"})
    );
    let none = json!({"content": [{"type": "text", "text": "x"}]});
    let mut two = jpeg_reply("a");
    two["content"]
        .as_array_mut()
        .expect("parts")
        .push(json!({"type": "image", "data": "b", "mimeType": "image/jpeg"}));
    let mut gif = jpeg_reply("a");
    gif["content"][1]["mimeType"] = json!("image/gif");
    for bad in [none, two, gif] {
        let (code, _) = image(&bad, 9, 7, [0.0; 4]).expect_err("refused");
        assert_eq!(code, "screenshot_unavailable", "{bad}");
    }
    let big = "a".repeat(MAX_IMAGE_BASE64 + 1);
    let (code, _) = image(&jpeg_reply(&big), 9, 7, [0.0; 4]).expect_err("too large");
    assert_eq!(code, "screenshot_too_large");
}

fn zoom_rig() -> Rig {
    let rig = Rig::with(&[ZOOM_TOOL], WINDOW);
    rig.daemon(|d| d.set_frame(400.0, 300.0));
    rig
}

fn zoom(rig: &mut Rig, rid: &str, x2: f64, y2: f64) -> Value {
    let args = json!({"pid": pid(), "window_id": WINDOW, "x1": 10, "y1": 10, "x2": x2, "y2": y2});
    rig.call(ZOOM_TOOL, rid, args)
}

fn zoom_calls(rig: &Rig) -> Vec<Value> {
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
fn zoom_inside_the_window_returns_one_image() {
    let mut rig = zoom_rig();
    let reply = zoom(&mut rig, "z1", 110.0, 60.0);
    assert_eq!(reply["ok"], true, "{reply}");
    let result = &reply["result"];
    assert_eq!(result["mime_type"], "image/jpeg", "{reply}");
    assert!(result["image"].is_string());
    assert!(result.get("structuredContent").is_none() && result.get("content").is_none());
    assert_eq!(
        zoom_calls(&rig),
        [json!({"pid": pid(), "window_id": WINDOW, "x1": 10, "y1": 10, "x2": 110.0, "y2": 60.0})],
        "the daemon gets the corners and nothing else"
    );
    // A replay never re-sends pixels.
    let again = zoom(&mut rig, "z1", 110.0, 60.0);
    assert!(again["result"]["image"].is_null(), "{again}");
    assert!(again["result"]["replayed_image"].is_string(), "{again}");
    let done = rig.audit().last().cloned().expect("line");
    assert_eq!(done["tool"], ZOOM_TOOL);
}

#[test]
fn zoom_outside_the_window_is_refused_before_the_driver() {
    let mut rig = zoom_rig();
    let reply = zoom(&mut rig, "z1", 401.0, 60.0);
    assert_eq!(reply["code"], "region_out_of_bounds", "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
    assert!(zoom_calls(&rig).is_empty(), "no crop outside the window");
    // Another window id is refused by the grant scope first.
    let other = json!({"pid": pid(), "window_id": WINDOW + 1, "x1": 0, "y1": 0, "x2": 1, "y2": 1});
    let reply = rig.call(ZOOM_TOOL, "z2", other);
    assert_eq!(reply["code"], "window_out_of_scope", "{reply}");
    assert!(zoom_calls(&rig).is_empty());
}

#[test]
fn zoom_needs_its_grant_name() {
    let mut rig = Rig::new();
    let reply = zoom(&mut rig, "z1", 20.0, 20.0);
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    // The driver's raw tool is denied outright.
    let raw = json!({"pid": pid(), "window_id": WINDOW, "x1": 0, "y1": 0, "x2": 1, "y2": 1});
    let reply = rig.call(DRIVER_TOOL, "z2", raw);
    assert_eq!(reply["code"], "denied_tool", "{reply}");
    assert!(zoom_calls(&rig).is_empty());
}

#[test]
fn zoom_refused_when_a_password_field_shows() {
    for (mode, want) in [
        ("secure", "sensitive_content"),
        ("degraded", "screenshot_unverified"),
    ] {
        let mut rig = zoom_rig();
        rig.daemon(|d| d.set_snapshot_mode(mode));
        let reply = zoom(&mut rig, "z1", 20.0, 20.0);
        assert_eq!(reply["code"], want, "{mode}: {reply}");
        assert!(reply.get("result").is_none(), "{reply}");
        assert!(zoom_calls(&rig).is_empty(), "{mode}: no crop");
    }
}

#[test]
fn zoom_refused_when_a_password_field_appears_during_the_crop() {
    let mut rig = zoom_rig();
    rig.daemon(|d| d.secure_after_zoom());
    let reply = zoom(&mut rig, "z1", 20.0, 20.0);
    assert_eq!(reply["code"], "sensitive_content", "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
    assert_eq!(zoom_calls(&rig).len(), 1, "the crop ran and was dropped");
    let journal = zoom(&mut rig, "z1", 20.0, 20.0);
    assert!(journal["result"]["image"].is_null(), "{journal}");
}

/// No pixels of `rid` reached the reply, the journal or the audit.
fn assert_no_pixels(rig: &mut Rig, rid: &str, reply: &Value) {
    assert!(reply.get("result").is_none(), "{reply}");
    let grant = rig.grant.id.clone();
    let entry = rig
        .inner()
        .journal(&grant)
        .and_then(|j| j.replay(rid).cloned())
        .expect("journal entry");
    assert!(entry.reply.get("result").is_none(), "{:?}", entry.reply);
    assert!(
        !entry.reply.to_string().contains(FAKE_PNG),
        "journal holds the image"
    );
    let audit = serde_json::to_string(&rig.audit()).expect("audit");
    assert!(!audit.contains(FAKE_PNG), "audit holds the image");
}

/// #13164 (critic F-i): a driver zoom that answers `ok: false` while still
/// carrying an image is refused; the pixels are dropped and no second read runs.
#[test]
fn zoom_refused_by_the_driver_drops_its_pixels() {
    let mut rig = zoom_rig();
    rig.daemon(|d| d.refuse_zoom());
    let reply = zoom(&mut rig, "z1", 20.0, 20.0);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["code"], "driver_error", "{reply}");
    assert_eq!(zoom_calls(&rig).len(), 1);
    assert_no_pixels(&mut rig, "z1", &reply);
}

/// #13164 (critic F-ii): when the read after the crop fails, the crop is
/// dropped and the refusal is the read's.
#[test]
fn zoom_refused_when_the_second_read_fails() {
    let mut rig = zoom_rig();
    rig.daemon(|d| d.break_readback_after_zoom());
    let reply = zoom(&mut rig, "z1", 20.0, 20.0);
    assert_eq!(reply["code"], "screenshot_unavailable", "{reply}");
    assert_eq!(zoom_calls(&rig).len(), 1, "the crop ran and was dropped");
    assert_no_pixels(&mut rig, "z1", &reply);
}
