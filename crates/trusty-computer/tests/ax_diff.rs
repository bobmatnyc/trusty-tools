//! `computer_read` diff mode (#13168): only what changed since the grant's
//! previous read, a full read without one, redacted like a full read, and
//! held tokens of unchanged elements still usable.

mod common;

use common::rig::{Rig, WINDOW, pid};
use serde_json::{Value, json};

fn read(rig: &mut Rig, rid: &str, diff: Value) -> Value {
    let reply = rig.call(
        "get_window_state",
        rid,
        json!({"pid": pid(), "window_id": WINDOW, "diff": diff}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    reply["result"].clone()
}

/// The `element_token` of the element labelled `label` in a full read.
fn token(result: &Value, label: &str) -> String {
    result["structuredContent"]["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|e| e["label"] == label)
        .and_then(|e| e["element_token"].as_str())
        .expect("token")
        .to_owned()
}

/// The last `done` audit line of `tool`.
fn last_done(rig: &Rig, tool: &str) -> Value {
    rig.audit()
        .into_iter()
        .rev()
        .find(|l| l["tool"] == tool && l["phase"] == "done")
        .expect("done line")
}

#[test]
fn diff_that_is_not_a_boolean_is_refused() {
    let mut rig = Rig::new();
    for (i, bad) in [json!("yes"), json!(1), json!(null), json!({})]
        .iter()
        .enumerate()
    {
        let args = json!({"pid": pid(), "window_id": WINDOW, "diff": bad});
        let reply = rig.call("get_window_state", &format!("r{i}"), args);
        assert_eq!(reply["code"], "bad_args", "{bad}: {reply}");
    }
    assert!(rig.agent_calls().is_empty(), "{:?}", rig.agent_calls());
}

#[test]
fn driver_never_receives_the_diff_argument() {
    let mut rig = Rig::new();
    read(&mut rig, "r1", json!(true));
    read(&mut rig, "r2", json!(false));
    let calls = rig.daemon(|d| d.calls());
    let reads: Vec<&Value> = calls
        .iter()
        .filter(|(n, _)| n == "get_window_state")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(reads.len(), 2);
    assert!(reads.iter().all(|a| a.get("diff").is_none()), "{reads:?}");
}

#[test]
fn first_diff_read_is_a_full_read() {
    let mut rig = Rig::new();
    let first = read(&mut rig, "r1", json!(true));
    let sc = &first["structuredContent"];
    assert_eq!(sc["diff"], json!({"baseline": false}), "{first}");
    assert_eq!(sc["elements"].as_array().map(Vec::len), Some(4), "{first}");
    assert!(
        sc["tree_markdown"]
            .as_str()
            .is_some_and(|t| t.contains("Press Me"))
    );
    assert_eq!(
        last_done(&rig, "get_window_state")["ax_diff"],
        json!({"baseline": false})
    );
    // A plain read carries no diff marker, and is a baseline for the next diff.
    let plain = read(&mut rig, "r2", json!(false));
    assert!(plain["structuredContent"].get("diff").is_none(), "{plain}");
    let next = read(&mut rig, "r3", json!(true));
    assert_eq!(
        next["structuredContent"]["diff"]["baseline"], true,
        "{next}"
    );
}

#[test]
fn diff_read_lists_only_what_changed() {
    let mut rig = Rig::new();
    read(&mut rig, "r1", json!(false));
    rig.daemon(|d| d.set_snapshot_mode("secure"));
    let diff = read(&mut rig, "r2", json!(true));
    let sc = &diff["structuredContent"];
    for gone in ["elements", "tree_markdown", "snapshot_id"] {
        assert!(sc.get(gone).is_none(), "{gone} in {diff}");
    }
    let d = &sc["diff"];
    assert_eq!(d["baseline"], true);
    assert_eq!(d["added"].as_array().map(Vec::len), Some(1), "{d}");
    assert_eq!(d["added"][0]["element_token"], "tok-pw");
    assert_eq!(d["removed"], json!([]));
    assert_eq!(d["unchanged"], 4);
    assert_eq!(d["lines_added"], json!([]));
    let text = diff["content"].as_array().expect("content");
    assert_eq!(text.len(), 1, "{diff}");
    assert!(!text[0]["text"].as_str().unwrap_or("").contains("Press Me"));
    // A click changes a tree line; the diff names that line only.
    assert_eq!(rig.click("c1", "tok-button")["ok"], true);
    let after = read(&mut rig, "r3", json!(true));
    let d = &after["structuredContent"]["diff"];
    assert_eq!(d["added"], json!([]), "{d}");
    assert_eq!(d["lines_added"], json!(["  - AXStaticText = \"clicks=1\""]));
    assert_eq!(
        d["lines_removed"],
        json!(["  - AXStaticText = \"clicks=0\""])
    );
    // Nothing changed since: an empty diff, byte for byte the same twice.
    let quiet = read(&mut rig, "r4", json!(true));
    assert_eq!(quiet, read(&mut rig, "r5", json!(true)));
    assert_eq!(quiet["structuredContent"]["diff"]["lines_added"], json!([]));
    let audit = last_done(&rig, "get_window_state");
    assert_eq!(
        audit["ax_diff"],
        json!({"baseline": true, "added": 0, "removed": 0, "unchanged": 5,
            "lines_added": 0, "lines_removed": 0})
    );
}

#[test]
fn diff_never_shows_the_menu_bar() {
    let mut rig = Rig::with(&["invoke_menu"], WINDOW);
    read(&mut rig, "r1", json!(false));
    // Menu items appear; the redacted window did not change.
    rig.daemon(|d| d.set_snapshot_mode("menus"));
    let diff = read(&mut rig, "r2", json!(true));
    let d = &diff["structuredContent"]["diff"];
    assert_eq!(d["added"], json!([]), "{diff}");
    assert_eq!(d["removed"], json!([]), "{diff}");
    assert_eq!(d["lines_added"], json!([]), "{diff}");
    let text = diff.to_string();
    for hidden in [
        "tok-m",
        "tok-shut",
        "tok-apple",
        "AXMenuItem",
        "Shut Down",
        "Recent Items",
    ] {
        assert!(!text.contains(hidden), "{hidden} in {diff}");
    }
}

#[test]
fn held_token_of_unchanged_element_still_clicks() {
    let mut rig = Rig::new();
    rig.daemon(|d| d.fresh_tokens());
    let full = read(&mut rig, "r1", json!(false));
    let held = token(&full, "Press Me");
    assert_eq!(held, "s1:tok-button");
    // The diff read supersedes snapshot 1; the button did not change.
    let diff = read(&mut rig, "r2", json!(true));
    assert_eq!(
        diff["structuredContent"]["diff"]["added"],
        json!([]),
        "{diff}"
    );
    let click = rig.click("c1", &held);
    assert_eq!(click["ok"], true, "{click}");
    assert_eq!(rig.fixture()["clicks"], 1);
    assert_eq!(last_done(&rig, "click")["token_remapped"], true);
    // The click's read-back took a newer snapshot: the held token is refused.
    let stale = rig.click("c2", &held);
    assert_eq!(stale["code"], "token_not_exposed", "{stale}");
    assert_eq!(rig.fixture()["clicks"], 1);
    // The next diff read maps it again.
    read(&mut rig, "r3", json!(true));
    assert_eq!(rig.click("c3", &held)["ok"], true);
    assert_eq!(rig.fixture()["clicks"], 2);
}
