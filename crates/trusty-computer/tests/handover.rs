//! The handover to a person and the grant pause (issue #13166, fixture T7):
//! the agent signal, the named refusal while paused, the idle TTL and lease
//! held through the pause, the absolute TTL still enforced, the audit, and the
//! operator-only resume.
//!
//! Every case runs over the real sockets on the fake daemon (`common::rig`).

mod common;

use std::process::{Command, Stdio};

use common::rig::{Conn, Rig};
use serde_json::{Value, json};
use trusty_computer::grants::{DEFAULT_IDLE_TTL, DEFAULT_TTL, Grants};
use trusty_computer::lease::IDLE_TTL;
use trusty_computer::mcp::McpServer;

fn handover(rig: &mut Rig, extra: Value) -> Value {
    let mut req = json!({"op": "handover", "grant_id": rig.grant.id, "request_id": "h1"});
    if let (Some(r), Some(e)) = (req.as_object_mut(), extra.as_object()) {
        r.extend(e.clone());
    }
    rig.conn.send(&req)
}

fn resume(rig: &Rig, grant: &str) -> Value {
    rig.op(&json!({"op": "resume", "grant_id": grant}))
}

fn paused(rig: &Rig) -> bool {
    rig.inner().grant(&rig.grant.id).expect("grant").paused
}

#[test]
fn handover_pauses_every_call_until_the_operator_resumes() {
    let mut rig = Rig::new();
    rig.snap("s1");
    let reply = handover(&mut rig, json!({"reason": "sign in, please"}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["paused"], true, "{reply}");
    let before = rig.agent_calls();

    // A new call, a read, a replay of an answered request and a refresh: all refused.
    let refused = [
        rig.call("list_apps", "r1", json!({})),
        rig.click("c1", "tok-button"),
        rig.call("get_window_state", "s1", json!({})),
        rig.conn
            .send(&json!({"op": "refresh", "grant_id": rig.grant.id})),
    ];
    for reply in refused {
        assert_eq!(reply["code"], "grant_paused", "{reply}");
    }
    assert_eq!(rig.agent_calls(), before, "no driver call while paused");
    let status = rig.conn.send(&json!({"op": "status"}));
    assert_eq!(status["result"]["actions"][0]["paused"], true, "{status}");
    let view = rig.op(&json!({"op": "grants"}));
    assert_eq!(view["result"]["grants"][0]["paused"], true, "{view}");

    let resumed = resume(&rig, &rig.grant.id.clone());
    assert_eq!(resumed["ok"], true, "{resumed}");
    assert!(!paused(&rig));
    let after = rig.call("list_apps", "r2", json!({}));
    assert_eq!(after["ok"], true, "{after}");
}

#[test]
fn handover_and_resume_are_audited() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    handover(&mut rig, json!({"reason": "captcha"}));
    resume(&rig, &g);
    let audit = rig.audit();
    let line = |op: &str| {
        audit
            .iter()
            .find(|l| l["op"] == op && l.get("refused").is_none())
            .cloned()
            .unwrap_or_else(|| panic!("no {op} line"))
    };
    let signal = line("handover");
    assert_eq!(signal["grant"], json!(g), "{signal}");
    assert_eq!(signal["reason"], "captcha", "{signal}");
    assert!(signal["session"].is_string() && signal["ts"].is_number());
    let back = line("resume");
    assert_eq!(back["grant"], json!(g), "{back}");
    assert!(back["ts"].is_number(), "{back}");
}

#[test]
fn the_ttl_does_not_expire_during_the_pause() {
    // Past both idle limits (lease and grant), short of the absolute TTL.
    let wait = DEFAULT_IDLE_TTL + IDLE_TTL + 60.0;
    assert!(wait < DEFAULT_TTL);

    // Control: without a handover the same wait ends the grant.
    let mut idle = Rig::new();
    idle.advance(wait);
    let gone = idle.call("list_apps", "r1", json!({}));
    assert_eq!(gone["code"], "grant_expired", "{gone}");

    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    assert_eq!(handover(&mut rig, json!({}))["ok"], true);
    rig.advance(wait);
    let lease = rig.op(&json!({"op": "lease"}));
    assert_eq!(lease["result"]["holder"]["grant"], json!(g), "{lease}");
    let view = rig.op(&json!({"op": "grants"}));
    assert_eq!(view["result"]["grants"][0]["state"], "live", "{view}");
    assert_eq!(resume(&rig, &g)["ok"], true);
    let reply = rig.call("list_apps", "r1", json!({}));
    assert_eq!(
        reply["ok"], true,
        "the grant and the lease survived: {reply}"
    );
}

#[test]
fn a_pause_never_passes_the_absolute_expiry() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    assert_eq!(handover(&mut rig, json!({}))["ok"], true);
    rig.advance(DEFAULT_TTL + 1.0);
    let reply = rig.call("list_apps", "r1", json!({}));
    assert_eq!(reply["code"], "grant_expired", "{reply}");
    assert_eq!(resume(&rig, &g)["code"], "grant_expired");
    let lease = rig.op(&json!({"op": "lease"}));
    assert!(lease["result"]["holder"].is_null(), "{lease}");
}

#[test]
fn resume_is_operator_only() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    handover(&mut rig, json!({}));
    let agent = rig.conn.send(&json!({"op": "resume", "grant_id": g}));
    assert_eq!(agent["code"], "unknown_op", "{agent}");
    // A paused grant refuses every call first; a call cannot name `resume` either.
    let tool = rig.call("resume", "x1", json!({"grant_id": g}));
    assert_eq!(tool["code"], "grant_paused", "{tool}");
    let names: Vec<String> = trusty_computer::mcp::tools()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    assert!(names.iter().all(|n| !n.contains("resume")), "{names:?}");
    let mut mcp = McpServer::new(rig.state());
    let reply = mcp.call("computer_resume", &serde_json::Map::new());
    assert_eq!(reply["structuredContent"]["code"], "unknown_tool");
    assert!(paused(&rig), "still paused");
    // The operator socket has no handover.
    let op = rig.op(&json!({"op": "handover", "grant_id": g}));
    assert_eq!(op["code"], "unknown_op", "{op}");
}

#[test]
fn handover_arguments_are_checked() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    let long = "x".repeat(201);
    for (extra, code) in [
        (json!({"pid": 1}), "bad_request"),
        (json!({"reason": long}), "bad_request"),
        (json!({"reason": 7}), "bad_request"),
        (json!({"reason": "line\nbreak"}), "bad_request"),
        (json!({"grant_id": 5}), "grant_required"),
        (json!({"grant_id": "g-nope"}), "grant_not_bound"),
    ] {
        let reply = handover(&mut rig, extra);
        assert_eq!(reply["code"], code, "{reply}");
    }
    assert!(!paused(&rig), "no refused handover paused the grant");
    assert_eq!(resume(&rig, &g)["code"], "not_paused");
    assert_eq!(resume(&rig, "g-nope")["code"], "no_grant");
    assert_eq!(rig.op(&json!({"op": "resume"}))["code"], "grant_required");

    // A queued session cannot pause its grant: it does not hold the lease.
    let other = rig.mint(2);
    let mut queued = Conn::open(&rig.server.agent);
    let code = rig.code(&other.id);
    let joined = queued.send(&json!({"op": "connect", "code": code}));
    assert_eq!(joined["result"]["lease"], "queued", "{joined}");
    let reply = queued.send(&json!({"op": "handover", "grant_id": other.id}));
    assert_eq!(reply["code"], "lease_not_held", "{reply}");

    assert_eq!(handover(&mut rig, json!({}))["ok"], true);
    assert_eq!(handover(&mut rig, json!({}))["code"], "grant_paused");
}

#[test]
fn abort_ends_a_paused_grant() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    handover(&mut rig, json!({}));
    let reply = rig.op(&json!({"op": "abort", "grant_id": g}));
    assert_eq!(reply["ok"], true, "{reply}");
    let call = rig.call("list_apps", "r1", json!({}));
    assert_eq!(call["code"], "operator_abort", "{call}");
    assert_eq!(resume(&rig, &g)["code"], "operator_abort");
}

#[test]
fn the_pause_survives_a_restart() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    handover(&mut rig, json!({}));
    let path = rig.state().join("grants.json");
    let loaded = Grants::load(&path, 0.0).expect("reload");
    assert!(loaded.get(&g).expect("grant").paused);

    // A malformed pause drops the row and the load refuses; it never resumes.
    let text = std::fs::read_to_string(&path).expect("grants");
    let mut rows: Vec<Value> = serde_json::from_str(&text).expect("json");
    rows[0]["paused"] = json!("no");
    std::fs::write(&path, Value::Array(rows).to_string()).expect("rewrite");
    assert!(Grants::load(&path, 0.0).is_err());
}

#[test]
fn resume_audit_failure_leaves_the_grant_paused() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    handover(&mut rig, json!({}));
    std::fs::remove_file(rig.audit_path()).expect("rm");
    std::fs::create_dir(rig.audit_path()).expect("mkdir");
    let reply = resume(&rig, &g);
    assert_eq!(reply["code"], "audit_failed", "{reply}");
    assert!(paused(&rig), "an unaudited resume does not happen");
}

#[test]
fn mcp_handover_and_the_cli_resume_verb() {
    let rig = Rig::new();
    let other = rig.mint(2);
    let mut mcp = McpServer::new(rig.state());
    let mut args = serde_json::Map::new();
    args.insert("code".into(), json!(rig.code(&other.id)));
    assert_eq!(mcp.call("computer_connect", &args)["isError"], false);
    // The rig's session holds the lease; let the MCP session have it.
    rig.op(&json!({"op": "revoke", "grant_id": rig.grant.id}));
    let mut reason = serde_json::Map::new();
    reason.insert("reason".into(), json!("please sign in"));
    let reply = mcp.call("computer_handover", &reason);
    assert_eq!(reply["isError"], false, "{reply}");
    let refused = mcp.call("computer_apps", &serde_json::Map::new());
    assert_eq!(
        refused["structuredContent"]["code"], "grant_paused",
        "{refused}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_trusty-computer"))
        .arg("--state")
        .arg(rig.state())
        .args(["resume", &other.id])
        .stdin(Stdio::null())
        .output()
        .expect("run trusty-computer");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!rig.inner().grant(&other.id).expect("grant").paused);
    let ok = mcp.call("computer_apps", &serde_json::Map::new());
    assert_eq!(ok["isError"], false, "{ok}");
}
