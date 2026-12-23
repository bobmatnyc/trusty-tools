//! The display list (issue #13161): the policy row, the reply mapping, the
//! grant name, the audit and the action cap, over the real sockets on the
//! fake daemon (`common::rig`) with a fake host probe.

mod common;

use std::sync::atomic::Ordering;

use common::rig::{Rig, WINDOW};
use serde_json::json;
use trusty_computer::action_cap::is_counted;
use trusty_computer::host::{DISPLAYS_TOOL, Display, displays_reply};
use trusty_computer::policy::{Scope, Verdict, check_call, rule};

fn retina(id: u32, main: bool, x: f64) -> Display {
    Display {
        id,
        main,
        x,
        y: 0.0,
        width: 1512.0,
        height: 982.0,
        pixel_width: 3024,
        pixel_height: 1964,
    }
}

fn external() -> Display {
    Display {
        id: 7,
        main: false,
        x: -1920.0,
        y: -200.0,
        width: 1920.0,
        height: 1080.0,
        pixel_width: 1920,
        pixel_height: 1080,
    }
}

#[test]
fn displays_rule_is_filter_with_no_args() {
    let scope = Scope::default();
    let row = rule(DISPLAYS_TOOL).expect("a policy row");
    assert_eq!(row.verdict, Verdict::Filter);
    assert!(check_call(DISPLAYS_TOOL, &json!({}), &scope).is_ok());
    // #13161: no pid, window or display selector widens the grant; any key is refused.
    for args in [
        json!({"pid": 1}),
        json!({"window_id": 1}),
        json!({"display_id": 1}),
    ] {
        let err = check_call(DISPLAYS_TOOL, &args, &scope).expect_err("refused");
        assert_eq!(err.code, "bad_args", "{args}");
    }
    let err = check_call(DISPLAYS_TOOL, &json!([]), &scope).expect_err("refused");
    assert_eq!(err.code, "bad_args");
    // The driver's main-display tool is unchanged and is not what the broker serves.
    assert_eq!(
        rule("get_screen_size").map(|r| r.verdict),
        Some(Verdict::Allow)
    );
    assert!(!is_counted(DISPLAYS_TOOL), "display geometry is read-only");
}

#[test]
fn displays_reply_maps_each_display() {
    let reply = displays_reply(Ok(vec![retina(1, true, 0.0), external()]));
    assert_eq!(reply["ok"], true, "{reply}");
    let sc = &reply["result"]["structuredContent"];
    assert_eq!(sc["count"], 2);
    let main = &sc["displays"][0];
    assert_eq!(
        (&main["display_id"], &main["main"], &main["scale_factor"]),
        (&json!(1), &json!(true), &json!(2.0))
    );
    assert_eq!(
        (&main["width"], &main["height"]),
        (&json!(1512.0), &json!(982.0))
    );
    assert_eq!(
        (&main["pixel_width"], &main["pixel_height"]),
        (&json!(3024), &json!(1964))
    );
    let ext = &sc["displays"][1];
    assert_eq!(
        (&ext["x"], &ext["y"], &ext["scale_factor"], &ext["main"]),
        (&json!(-1920.0), &json!(-200.0), &json!(1.0), &json!(false))
    );
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("\"count\":2"), "{text}");
}

#[test]
fn displays_reply_refuses_a_bad_read() {
    let mut zero = retina(1, true, 0.0);
    zero.width = 0.0;
    let mut nan = retina(2, true, 0.0);
    nan.y = f64::NAN;
    for read in [
        Err("window server gone".to_owned()),
        Ok(Vec::new()),
        Ok(vec![zero]),
        Ok(vec![retina(1, true, 0.0), nan]),
    ] {
        let reply = displays_reply(read.clone());
        assert_eq!(reply["code"], "display_info_unavailable", "{read:?}");
        assert!(reply.get("result").is_none(), "{reply}");
    }
}

#[test]
fn list_displays_needs_its_grant_name() {
    let mut rig = Rig::new();
    *rig.host.displays.lock().expect("displays") = Ok(vec![retina(1, true, 0.0)]);
    let reply = rig.call(DISPLAYS_TOOL, "d1", json!({}));
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    assert_eq!(
        rig.host.reads.load(Ordering::SeqCst),
        0,
        "no read without the grant"
    );
}

#[test]
fn list_displays_answers_from_the_host_and_is_audited() {
    let mut rig = Rig::with_cap(&[DISPLAYS_TOOL], WINDOW, Some(1));
    let g = rig.grant.id.clone();
    *rig.host.displays.lock().expect("displays") = Ok(vec![retina(1, true, 0.0), external()]);
    let reply = rig.call(DISPLAYS_TOOL, "d1", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["structuredContent"]["count"], 2, "{reply}");
    assert!(
        !rig.agent_calls().iter().any(|c| c == DISPLAYS_TOOL),
        "the daemon is never asked"
    );
    let lines: Vec<_> = rig
        .audit()
        .into_iter()
        .filter(|l| l["tool"] == DISPLAYS_TOOL)
        .collect();
    let phases: Vec<_> = lines.iter().map(|l| l["phase"].clone()).collect();
    assert_eq!(phases, [json!("forward"), json!("done")], "{lines:?}");
    assert_eq!(lines[1]["ok"], true);
    // Uncounted: a cap of one is untouched after two reads.
    rig.call(DISPLAYS_TOOL, "d2", json!({}));
    assert_eq!(rig.inner().grant(&g).expect("grant").actions_used, 0);
    // A failed read is refused and audited, never answered empty.
    *rig.host.displays.lock().expect("displays") = Err("gone".into());
    let refused = rig.call(DISPLAYS_TOOL, "d3", json!({}));
    assert_eq!(refused["code"], "display_info_unavailable", "{refused}");
    let last = rig.audit().last().cloned().expect("line");
    assert_eq!(
        (&last["phase"], &last["ok"]),
        (&json!("done"), &json!(false))
    );
}
