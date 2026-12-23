//! The operator `abort` verb (issue #12940): distinct code, no driver call, audited,
//! persisted, and out of the agent's reach.
//!
//! Every case runs over the real sockets on the fake daemon (`common::rig`).

mod common;

use std::process::{Command, Stdio};

use common::rig::{Conn, Rig, call};
use serde_json::{Value, json};
use trusty_computer::grants::Grants;
use trusty_computer::mcp::McpServer;

fn abort(rig: &Rig, grant: &str) -> Value {
    rig.op(&json!({"op": "abort", "grant_id": grant}))
}

#[test]
fn abort_refuses_later_calls_with_operator_abort() {
    let mut rig = Rig::new();
    rig.snap("s1");
    let first = rig.click("c1", "tok-button");
    assert_eq!(first["ok"], true, "{first}");
    let before = rig.agent_calls();
    let g = rig.grant.id.clone();

    let reply = abort(&rig, &g);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["aborted"], json!([g]));

    // Every agent path for the grant: a new call, a replay, a read, connect, refresh.
    let calls = [
        rig.call("list_apps", "r1", json!({})),
        rig.click("c2", "tok-button"),
        rig.click("c1", "tok-button"),
    ];
    for reply in calls {
        assert_eq!(reply["code"], "operator_abort", "{reply}");
    }
    let connect = rig
        .conn
        .send(&json!({"op": "connect", "grant_id": g, "request_id": "x"}));
    assert_eq!(connect["code"], "operator_abort", "{connect}");
    let refresh = rig.conn.send(&json!({"op": "refresh", "grant_id": g}));
    assert_eq!(refresh["code"], "operator_abort", "{refresh}");
    assert_eq!(rig.agent_calls(), before, "no driver call after the abort");
    assert_eq!(
        rig.audit().last().expect("line")["refused"],
        "operator_abort"
    );

    // The operator view names the state; the disk keeps the reason.
    let view = rig.op(&json!({"op": "grants"}));
    assert_eq!(view["result"]["grants"][0]["state"], "aborted", "{view}");
}

#[test]
fn abort_is_audited_with_session_and_time_and_survives_a_restart() {
    let rig = Rig::new();
    let g = rig.grant.id.clone();
    abort(&rig, &g);
    let line = rig
        .audit()
        .into_iter()
        .rev()
        .find(|l| l["op"] == "abort")
        .expect("an abort line");
    assert_eq!(line["grant"], json!(g));
    assert!(
        line["session"].is_string() && line["ts"].is_number(),
        "{line}"
    );

    // A restart loads the row from disk and still answers operator_abort.
    let path = rig.state().join("grants.json");
    let reloaded = Grants::load(&path, 0.0).expect("reload");
    let err = reloaded.live(&g, 0.0).expect_err("aborted");
    assert_eq!(err.code(), "operator_abort");
}

#[test]
fn old_rows_without_the_abort_reason_still_load() {
    let rig = Rig::new();
    let path = rig.state().join("grants.json");
    let text = std::fs::read_to_string(&path).expect("grants");
    let mut rows: Vec<Value> = serde_json::from_str(&text).expect("json");
    for row in &mut rows {
        let row = row.as_object_mut().expect("row");
        row.remove("aborted");
        row.remove("max_actions");
        row.remove("actions_used");
    }
    std::fs::write(&path, Value::Array(rows).to_string()).expect("rewrite");
    let loaded = Grants::load(&path, 0.0).expect("an old row loads");
    let grant = loaded.iter().next().expect("row");
    assert!(!grant.aborted && !grant.revoked);
}

#[test]
fn abort_audit_failure_still_blocks() {
    let mut rig = Rig::new();
    rig.snap("s1");
    let before = rig.agent_calls();
    let g = rig.grant.id.clone();
    std::fs::remove_file(rig.audit_path()).expect("rm");
    std::fs::create_dir(rig.audit_path()).expect("mkdir");

    let reply = abort(&rig, &g);
    assert_eq!(reply["code"], "audit_failed", "{reply}");
    assert!(rig.inner().grant(&g).expect("grant").aborted);

    let after = rig.click("c1", "tok-button");
    assert_ne!(after["ok"], true, "{after}");
    assert_eq!(rig.agent_calls(), before, "no driver call");
    let path = rig.state().join("grants.json");
    let loaded = Grants::load(&path, 0.0).expect("reload");
    assert_eq!(
        loaded.live(&g, 0.0).expect_err("aborted").code(),
        "operator_abort"
    );
}

#[test]
fn abort_without_an_id_ends_every_live_grant_and_a_new_grant_re_enables() {
    let mut rig = Rig::new();
    let other = rig.mint(2);
    let reply = rig.op(&json!({"op": "abort"}));
    assert_eq!(
        reply["result"]["aborted"].as_array().map(Vec::len),
        Some(2),
        "{reply}"
    );
    for id in [&rig.grant.id, &other.id] {
        assert!(rig.inner().grant(id).expect("grant").aborted);
    }
    assert_eq!(
        rig.op(&json!({"op": "abort", "grant_id": "g-nope"}))["code"],
        "no_grant"
    );
    assert_eq!(
        rig.call("list_apps", "r1", json!({}))["code"],
        "operator_abort"
    );
    // No un-abort: the only way back is a new grant with a new consent.
    let fresh = rig.mint(1);
    let code = rig.code(&fresh.id);
    let mut conn = Conn::open(&rig.server.agent);
    assert_eq!(
        conn.send(&json!({"op": "connect", "code": code}))["ok"],
        true
    );
    let ok = conn.send(&call(&fresh.id, "list_apps", "n1", json!({})));
    assert_eq!(ok["ok"], true, "{ok}");
}

#[test]
fn no_agent_path_reaches_abort() {
    let mut rig = Rig::new();
    let g = rig.grant.id.clone();
    // The agent socket does not know the operator verbs.
    for op in ["abort", "revoke", "lockout", "grant_confirm"] {
        let reply = rig.conn.send(&json!({"op": op, "grant_id": g}));
        assert_eq!(reply["code"], "unknown_op", "{op}: {reply}");
    }
    // A call cannot name it either.
    let reply = rig.call("abort", "a1", json!({"grant_id": g}));
    assert_eq!(reply["code"], "unknown_tool", "{reply}");
    assert_eq!(
        rig.call("list_apps", "a2", json!({}))["ok"],
        true,
        "still live"
    );

    // No MCP tool is the verb; a made-up name or a smuggled argument is refused.
    let names: Vec<String> = trusty_computer::mcp::tools()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    assert!(
        names
            .iter()
            .all(|n| !n.contains("abort") && !n.contains("revoke")),
        "{names:?}"
    );
    let mut mcp = McpServer::new(rig.state());
    let args = serde_json::Map::new();
    for name in ["computer_abort", "computer_revoke", "computer_lockout"] {
        assert_eq!(
            mcp.call(name, &args)["structuredContent"]["code"],
            "unknown_tool"
        );
    }
    let mut smuggled = serde_json::Map::new();
    smuggled.insert("abort".into(), json!(true));
    assert_eq!(
        mcp.call("computer_status", &smuggled)["structuredContent"]["code"],
        "bad_args"
    );
    assert!(!rig.inner().grant(&g).expect("grant").aborted);
}

#[test]
fn mcp_session_sees_the_distinct_code_after_an_abort() {
    let rig = Rig::new();
    let other = rig.mint(2);
    let mut mcp = McpServer::new(rig.state());
    let mut args = serde_json::Map::new();
    args.insert("code".into(), json!(rig.code(&other.id)));
    let connected = mcp.call("computer_connect", &args);
    assert_eq!(connected["isError"], false, "{connected}");
    abort(&rig, &other.id);
    let reply = mcp.call("computer_apps", &serde_json::Map::new());
    assert_eq!(reply["isError"], true, "{reply}");
    assert_eq!(
        reply["structuredContent"]["code"], "operator_abort",
        "{reply}"
    );
}

#[test]
fn the_operator_cli_abort_verb_aborts_through_the_socket() {
    let rig = Rig::new();
    let g = rig.grant.id.clone();
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-computer"))
        .arg("--state")
        .arg(rig.state())
        .args(["abort", &g])
        .stdin(Stdio::null())
        .output()
        .expect("run trusty-computer");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(rig.inner().grant(&g).expect("grant").aborted);
}
