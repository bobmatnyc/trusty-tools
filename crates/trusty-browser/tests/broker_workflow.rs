//! Workflow mode on a live broker (#11207 design B): `open` ends in an
//! attach-style grant, and each verb runs as page ops under it. One test per
//! refusal; every test below fails on a broker that refuses `open`.

mod common;
#[path = "common/live.rs"]
mod live;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::state_dir;
use live::{EMAIL_B, KEY_B, Live, PROFILE, PROFILE_B, call, closed, tab};
use serde_json::{Value, json};

fn open_frame() -> Value {
    json!({"op": "open", "workflow": "fixture", "ticket": "plain-ticket"})
}

fn claim(s: &mut std::os::unix::net::UnixStream) -> String {
    let reply = call(s, &json!({"op": "claim"}));
    assert_eq!(reply["ok"], json!(true), "{reply}");
    reply["lease"].as_str().expect("lease").to_owned()
}

fn error(reply: &Value) -> &str {
    assert_eq!(reply["ok"], json!(false), "{reply}");
    reply["error"].as_str().expect("error")
}

#[test]
fn open_attaches_to_the_connect_grant_and_audits_it() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.agent();
    let ack = call(&mut s, &open_frame());
    assert_eq!(ack["ok"], json!(true), "{ack}");
    assert_eq!(ack["scope"], json!("profile"), "{ack}");
    assert_eq!(ack["profile"], json!(PROFILE), "{ack}");
    assert!(
        ack["grant"].as_str().is_some_and(|g| g.starts_with("g-")),
        "{ack}"
    );
    let audit = live.audit();
    let line = audit
        .lines()
        .find(|l| l.contains(r#""event":"attach""#))
        .expect("an attach line");
    assert!(line.contains(r#""op":"open","outcome":"ok""#), "{line}");
    live.close();
}

#[test]
fn a_malformed_open_is_refused_and_opens_no_session() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    // The ticket is checked for shape only: missing, non-string, null, empty
    // and over-long tickets are each refused (#11207, Architect condition).
    let bad = [
        json!({"op": "open", "workflow": "fixture"}),
        json!({"op": "open", "workflow": "fixture", "ticket": 7}),
        json!({"op": "open", "workflow": "fixture", "ticket": null}),
        json!({"op": "open", "workflow": "fixture", "ticket": ""}),
        json!({"op": "open", "workflow": "fixture", "ticket": "t".repeat(8193)}),
        json!({"op": "open", "workflow": "fixture", "ticket": "t", "profile": PROFILE}),
        json!({"op": "open", "workflow": "Bad Name", "ticket": "t"}),
    ];
    for frame in bad {
        let mut s = live.agent();
        assert_eq!(error(&call(&mut s, &frame)), "InvalidRequest", "{frame}");
        assert!(
            closed(&mut s),
            "{frame}: the refused open left the socket open"
        );
    }
    assert!(
        !live.audit().contains(r#""op":"open""#),
        "a refused open was audited as attached"
    );
    live.close();
}

#[test]
fn open_without_a_connect_grant_is_not_connected() {
    let dir = state_dir();
    let live = Live::bare(dir.path());
    let mut s = live.agent();
    assert_eq!(error(&call(&mut s, &open_frame())), "NotConnected");
    assert!(closed(&mut s));
    live.close();
}

#[test]
fn open_with_two_connected_profiles_requires_a_choice() {
    let dir = state_dir();
    let mut live = Live::start(dir.path(), json!([tab(7, true)]));
    live.connect(PROFILE_B, EMAIL_B, KEY_B, json!([tab(9, true)]));
    let mut s = live.agent();
    let reply = call(&mut s, &open_frame());
    assert_eq!(error(&reply), "ProfileChoiceRequired");
    assert_eq!(
        reply["profiles"].as_array().map(Vec::len),
        Some(2),
        "{reply}"
    );
    assert!(closed(&mut s));
    live.close();
}

#[test]
fn open_fails_closed_when_the_audit_log_is_unwritable() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let log = dir.path().join("audit.jsonl");
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).expect("chmod");
    let mut s = live.agent();
    let reply = call(&mut s, &open_frame());
    fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).expect("chmod back");
    assert_eq!(error(&reply), "AuditUnavailable");
    assert!(closed(&mut s), "an unaudited open must open no session");
    live.close();
}

#[test]
fn claim_leases_the_active_tab_and_a_second_session_gets_tab_claimed() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(5, false), tab(7, true)]));
    let mut a = live.open();
    let reply = call(&mut a, &json!({"op": "claim"}));
    assert_eq!(
        (reply["ok"].clone(), reply["tab"].clone()),
        (json!(true), json!(7)),
        "{reply}"
    );
    let lease = reply["lease"].as_str().expect("lease").to_owned();
    // A repeat claim keeps this session's lease.
    assert_eq!(claim(&mut a), lease);
    let mut b = live.open();
    let refused = call(&mut b, &json!({"op": "claim"}));
    assert_eq!(error(&refused), "TabClaimed");
    assert!(
        refused["holder"].is_string() && refused["expires_at"].is_f64(),
        "{refused}"
    );
    assert_eq!(
        live.ops(),
        [
            "page_tabs",
            "page_tab",
            "page_tabs",
            "page_tab",
            "page_tabs"
        ]
    );
    live.close();
}

#[test]
fn claim_with_no_active_tab_is_tab_not_found() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([]));
    let mut s = live.open();
    assert_eq!(error(&call(&mut s, &json!({"op": "claim"}))), "TabNotFound");
    live.close();
}

#[test]
fn claim_with_two_active_tabs_is_ambiguous() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(5, true), tab(7, true)]));
    let mut s = live.open();
    assert_eq!(
        error(&call(&mut s, &json!({"op": "claim"}))),
        "AmbiguousTab"
    );
    assert_eq!(live.ops(), ["page_tabs"], "no tab was probed or leased");
    live.close();
}

#[test]
fn claim_with_the_worker_gone_is_browser_disconnected() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    live.drop_worker();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        error(&call(&mut s, &json!({"op": "claim"}))),
        "BrowserDisconnected"
    );
    live.close();
}

#[test]
fn snapshot_and_click_with_a_foreign_or_released_lease_are_stale() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut a = live.open();
    let lease = claim(&mut a);
    let mut b = live.open();
    let snap = json!({"op": "snapshot", "lease": lease, "request_id": "s1"});
    let click = json!({"op": "click", "lease": lease, "request_id": "c1", "marker": "e1"});
    assert_eq!(error(&call(&mut b, &snap)), "StaleLease");
    assert_eq!(error(&call(&mut b, &click)), "StaleLease");
    let released = call(&mut a, &json!({"op": "release", "lease": lease}));
    assert_eq!(released, json!({"ok": true}));
    assert_eq!(error(&call(&mut a, &snap)), "StaleLease");
    assert_eq!(error(&call(&mut a, &click)), "StaleLease");
    assert_eq!(
        live.ops(),
        ["page_tabs", "page_tab"],
        "no stale op reached the worker"
    );
    live.close();
}

#[test]
fn a_click_retry_answers_from_the_journal_and_a_changed_retry_conflicts() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    let click = json!({"op": "click", "lease": lease, "request_id": "c1", "marker": "e1"});
    let first = call(&mut s, &click);
    assert_eq!(first, json!({"ok": true, "tab": 7, "document": "doc-1"}));
    assert_eq!(
        call(&mut s, &click),
        first,
        "a retry answers from the journal"
    );
    let changed = json!({"op": "click", "lease": lease, "request_id": "c1", "marker": "e2"});
    assert_eq!(error(&call(&mut s, &changed)), "Conflict");
    let ops = live.ops();
    assert_eq!(
        ops.iter().filter(|o| *o == "page_click").count(),
        1,
        "{ops:?}"
    );
    live.close();
}

#[test]
fn a_snapshot_retry_rereads_and_a_changed_retry_conflicts() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    let snap = json!({"op": "snapshot", "lease": lease, "request_id": "s1"});
    let first = call(&mut s, &snap);
    assert_eq!(first["url"], json!("https://example.test/a"), "{first}");
    assert_eq!(call(&mut s, &snap)["ok"], json!(true));
    let click = json!({"op": "click", "lease": lease, "request_id": "s1", "marker": "e1"});
    assert_eq!(
        error(&call(&mut s, &click)),
        "Conflict",
        "a read's id names the read"
    );
    let other = json!({"op": "snapshot", "lease": "someone-else", "request_id": "s1"});
    assert_eq!(error(&call(&mut s, &other)), "Conflict");
    let ops = live.ops();
    assert_eq!(
        ops.iter().filter(|o| *o == "page_read").count(),
        2,
        "{ops:?}"
    );
    live.close();
}

/// Refusals raised before the read still leave an `operation` audit line.
#[test]
fn snapshot_refusals_before_the_read_are_audited() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    let snap = json!({"op": "snapshot", "lease": lease, "request_id": "s1"});
    assert_eq!(call(&mut s, &snap)["ok"], json!(true));
    let changed = json!({"op": "snapshot", "lease": "someone-else", "request_id": "s1"});
    assert_eq!(error(&call(&mut s, &changed)), "Conflict");
    for rid in [json!(""), json!(null), json!(7)] {
        let bad = json!({"op": "snapshot", "lease": lease, "request_id": rid});
        let reply = call(&mut s, &bad);
        assert_eq!(error(&reply), "InvalidRequest", "{bad}");
        assert_eq!(reply["field"], json!("request_id"), "{reply}");
    }
    let audit = live.audit();
    let count = |outcome: &str| {
        let needle = format!(r#""op":"page_read","outcome":"{outcome}""#);
        audit.lines().filter(|l| l.contains(&needle)).count()
    };
    assert_eq!(count("Conflict"), 1, "{audit}");
    assert_eq!(count("InvalidRequest"), 3, "{audit}");
    assert_eq!(live.ops().iter().filter(|o| *o == "page_read").count(), 1);
    live.close();
}

#[test]
fn snapshot_past_the_journal_limit_is_session_full() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    for n in 0..trusty_browser::leases::JOURNAL_LIMIT {
        let snap = json!({"op": "snapshot", "lease": lease, "request_id": format!("s{n}")});
        assert_eq!(call(&mut s, &snap)["ok"], json!(true), "snapshot {n}");
    }
    let full = json!({"op": "snapshot", "lease": lease, "request_id": "one-more"});
    assert_eq!(error(&call(&mut s, &full)), "SessionFull");
    let audited = live
        .audit()
        .lines()
        .filter(|l| l.contains(r#""op":"page_read","outcome":"SessionFull""#))
        .count();
    assert_eq!(audited, 1, "SessionFull is audited");
    live.close();
}

#[test]
fn a_workflow_session_refuses_page_ops_and_malformed_verbs() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    let bad = [
        json!({"op": "page_read", "lease": lease}),
        json!({"op": "select", "tab": 7}),
        json!({"op": "tabs"}),
        json!({"op": "claim", "tab": 7}),
        json!({"op": "click", "lease": lease, "request_id": "c1"}),
        json!({"op": "snapshot", "lease": lease}),
        json!({"op": "open", "workflow": "fixture", "ticket": "plain-ticket"}),
    ];
    for frame in bad {
        assert_eq!(error(&call(&mut s, &frame)), "InvalidRequest", "{frame}");
    }
    assert_eq!(
        live.ops(),
        ["page_tabs", "page_tab"],
        "no refused frame reached the worker"
    );
    let audit = live.audit();
    let refused = audit
        .lines()
        .filter(|l| l.contains(r#""op":"invalid","outcome":"InvalidRequest""#))
        .count();
    assert_eq!(refused, 7, "each refused frame is audited:\n{audit}");
    live.close();
}

#[test]
fn a_revoked_grant_ends_the_workflow_session() {
    let dir = state_dir();
    let live = Live::start(dir.path(), json!([tab(7, true)]));
    let mut s = live.open();
    let lease = claim(&mut s);
    live.revoke();
    let snap = json!({"op": "snapshot", "lease": lease, "request_id": "s1"});
    let reply = call(&mut s, &snap);
    assert_eq!(
        reply,
        json!({"ok": false, "error": "GrantEnded", "reason": "revoked"})
    );
    assert!(
        closed(&mut s),
        "the broker closes the session after GrantEnded"
    );
    let mut again = live.agent();
    assert_eq!(error(&call(&mut again, &open_frame())), "NotConnected");
    live.close();
}
