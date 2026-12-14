//! The agent access request (issue #13489): the person at the Mac grants a
//! session directly, with no code relayed; every other outcome grants nothing.
//!
//! Every broker case runs over the real `agent.sock` on the fake daemon with
//! the fake dialog (`common::dialog`); no test shows a real dialog.

mod common;

use std::thread;
use std::time::Duration;

use common::dialog::Answer;
use common::rig::{BUNDLE, Conn, Rig, WINDOW, call, pid};
use serde_json::{Value, json};
use trusty_computer::consent::{
    DialogOutcome, Prompt, PromptKind, osascript_command, read_outcome, shown,
};
use trusty_computer::grants::Grants;

fn grant_count(rig: &Rig) -> usize {
    Grants::load(&rig.state().join("grants.json"), 0.0)
        .expect("grants")
        .iter()
        .count()
}

/// A `request_access` for the rig's pid and window, with `extra` keys.
fn request(extra: Value) -> Value {
    let mut req = json!({"op": "request_access", "bundle_id": BUNDLE, "pid": pid(),
        "window_id": WINDOW});
    if let (Some(r), Some(e)) = (req.as_object_mut(), extra.as_object()) {
        r.extend(e.clone());
    }
    req
}

/// A new agent session after the rig's own session let go of the lease.
fn free_session(rig: &mut Rig) -> Conn {
    let released = rig.conn.send(&json!({"op": "release"}));
    assert_eq!(released["ok"], true, "{released}");
    Conn::open(&rig.server.agent)
}

#[test]
fn allow_grants_the_session_without_a_code() {
    let mut rig = Rig::new();
    let before = grant_count(&rig);
    let mut agent = free_session(&mut rig);
    let reply = agent.send(&request(json!({"request_id": "ra-1"})));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        reply["result"]["connect"]["result"]["lease"], "held",
        "{reply}"
    );
    assert!(
        !reply.to_string().contains("tc-"),
        "no code reaches the agent: {reply}"
    );
    let grant = reply["result"]["grant"]
        .as_str()
        .expect("grant id")
        .to_owned();
    assert_eq!(grant_count(&rig), before + 1);
    let prompt = rig.dialog.prompts.lock().expect("prompts").last().cloned();
    let prompt = prompt.expect("a dialog");
    assert_eq!(prompt.kind, PromptKind::AgentRequest);
    assert!(
        prompt.code.is_empty() && !prompt.text().contains("Code"),
        "{prompt:?}"
    );

    // The session drives the app as a connected tc- grant does.
    let mine = agent.send(&json!({"op": "grants"}));
    assert_eq!(mine["result"]["grants"][0]["id"], json!(grant), "{mine}");
    let read = agent.send(&call(
        &grant,
        "get_window_state",
        "r1",
        json!({"pid": pid(), "window_id": WINDOW}),
    ));
    assert_eq!(read["ok"], true, "{read}");
    let click = agent.send(&call(
        &grant,
        "click",
        "c1",
        json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-button"}),
    ));
    assert_eq!(click["ok"], true, "{click}");
    let line = rig
        .audit()
        .into_iter()
        .rfind(|l| l["op"] == "request_access");
    let line = line.expect("an audit line");
    assert_eq!(line["grant"], json!(grant));
    assert_eq!(line["dialog"], "allowed");

    // The operator's abort and the action cap hold for the new grant too.
    assert_eq!(
        rig.op(&json!({"op": "abort", "grant_id": grant}))["ok"],
        true
    );
    let after = agent.send(&call(
        &grant,
        "click",
        "c2",
        json!({"pid": pid(), "window_id": WINDOW, "element_token": "tok-button"}),
    ));
    assert_eq!(after["code"], "operator_abort", "{after}");
}

#[test]
fn dialog_names_session_app_window_and_duration() {
    let mut rig = Rig::new();
    rig.resolver.set(pid(), BUNDLE, "Fixture App");
    let mut agent = free_session(&mut rig);
    let reply = agent.send(&request(json!({"ttl": 600, "window_id": 7})));
    assert_eq!(reply["ok"], true, "{reply}");
    let prompt = rig.dialog.prompts.lock().expect("prompts").last().cloned();
    let prompt = prompt.expect("a dialog");
    let line = rig
        .audit()
        .into_iter()
        .rfind(|l| l["op"] == "request_access");
    let session = line.expect("audit")["session"]
        .as_str()
        .expect("session")
        .to_owned();
    assert_eq!(prompt.session, session, "the session comes from the broker");
    let text = prompt.text();
    for part in [
        format!("Agent session {session}"),
        format!("Fixture App ({BUNDLE}, pid {})", pid()),
        "window 7".to_owned(),
        "for 10 min".to_owned(),
    ] {
        assert!(text.contains(&part), "{part} missing from {text}");
    }
}

#[test]
fn refusals_are_distinct_and_mint_nothing() {
    let rig = Rig::new();
    let before = grant_count(&rig);
    let mut cases = vec![
        (Answer::Say(DialogOutcome::Denied), "access_denied"),
        (Answer::Say(DialogOutcome::TimedOut), "access_timeout"),
        (Answer::Say(DialogOutcome::Dismissed), "access_dismissed"),
        (
            Answer::Say(DialogOutcome::Failed("no gui".into())),
            "access_failed",
        ),
        // A dialog that ignores its own timeout: the broker gives up at 500 ms.
        (Answer::Hang(Duration::from_millis(1500)), "access_timeout"),
    ];
    for (answer, code) in cases.drain(..) {
        rig.dialog.set(answer);
        let shown_before = rig.dialog.shown();
        // A new session per case, so the rate limit stays out of the way.
        let reply = Conn::open(&rig.server.agent).send(&request(json!({})));
        assert_eq!(reply["code"], code, "{reply}");
        assert_eq!(rig.dialog.shown(), shown_before + 1);
        assert_eq!(grant_count(&rig), before, "{code} minted nothing");
    }
    // A malformed request raises no dialog.
    let shown_before = rig.dialog.shown();
    let mut agent = Conn::open(&rig.server.agent);
    let bad = agent.send(&json!({"op": "request_access", "bundle_id": BUNDLE}));
    assert_eq!(bad["code"], "bad_request", "{bad}");
    let bad = agent.send(&request(json!({"pid": "one"})));
    assert_eq!(bad["code"], "bad_request", "{bad}");
    let bad = agent.send(&request(json!({"bundle_id": "x\"y"})));
    assert_eq!(bad["code"], "bad_bundle", "{bad}");
    assert_eq!(
        rig.dialog.shown(),
        shown_before,
        "no dialog for a malformed request"
    );
    assert_eq!(grant_count(&rig), before);
    let refused = rig
        .audit()
        .into_iter()
        .filter(|l| l["op"] == "request_access")
        .count();
    assert_eq!(refused, 8, "every refusal is audited");
}

#[test]
fn rate_limit_raises_no_dialog() {
    let rig = Rig::new();
    rig.dialog.set(Answer::Say(DialogOutcome::Denied));
    let mut agent = Conn::open(&rig.server.agent);
    for _ in 0..3 {
        assert_eq!(agent.send(&request(json!({})))["code"], "access_denied");
    }
    let shown_before = rig.dialog.shown();
    let limited = agent.send(&request(json!({})));
    assert_eq!(limited["code"], "rate_limited", "{limited}");
    assert_eq!(
        rig.dialog.shown(),
        shown_before,
        "a limited request shows no dialog"
    );
    // Another session has its own budget; the window frees the first one.
    let other = Conn::open(&rig.server.agent).send(&request(json!({})));
    assert_eq!(other["code"], "access_denied", "{other}");
    rig.advance(599.0);
    assert_eq!(agent.send(&request(json!({})))["code"], "rate_limited");
    rig.advance(2.0);
    assert_eq!(agent.send(&request(json!({})))["code"], "access_denied");
}

#[test]
fn agent_request_cannot_widen_the_operator_grant() {
    let rig = Rig::new();
    let before = (grant_count(&rig), rig.dialog.shown());
    let mut agent = Conn::open(&rig.server.agent);
    let cases = [
        (json!({"allow_sensitive": true}), "bad_request"),
        (json!({"max_actions": 100000}), "bad_request"),
        (json!({"idle_ttl": 86400}), "bad_request"),
        (json!({"session": "operator"}), "bad_request"),
        (json!({"ttl": 1801}), "bad_ttl"),
        (json!({"ttl": 0}), "bad_ttl"),
        (json!({"tools": ["click_at"]}), "bad_tool"),
        (json!({"tools": ["no_such_tool"]}), "bad_tool"),
        (json!({"bundle_id": "com.other.app"}), "bundle_mismatch"),
    ];
    for (extra, code) in cases {
        let reply = agent.send(&request(extra.clone()));
        assert_eq!(reply["code"], code, "{extra}: {reply}");
    }
    rig.resolver.set(pid(), "com.apple.Terminal", "Terminal");
    let sensitive = agent.send(&request(json!({"bundle_id": "com.apple.Terminal"})));
    assert_eq!(sensitive["code"], "sensitive_app", "{sensitive}");
    assert_eq!(
        (grant_count(&rig), rig.dialog.shown()),
        before,
        "no dialog, no grant"
    );
}

#[test]
fn lockout_or_a_second_request_during_the_dialog_grants_nothing() {
    let rig = Rig::new();
    let before = grant_count(&rig);
    // The fake answers Allow after 300 ms, inside the rig's 500 ms timeout.
    rig.dialog.set(Answer::Hang(Duration::from_millis(300)));
    let agent = rig.server.agent.clone();
    let first = thread::spawn(move || Conn::open(&agent).send(&request(json!({}))));
    thread::sleep(Duration::from_millis(100));
    let second = Conn::open(&rig.server.agent).send(&request(json!({})));
    assert_eq!(second["code"], "request_pending", "{second}");
    assert_eq!(
        rig.dialog.shown(),
        2,
        "the rig's grant dialog and one request"
    );
    assert_eq!(rig.op(&json!({"op": "lockout"}))["ok"], true);
    let first: Value = first.join().expect("request thread");
    assert_eq!(first["code"], "locked_out", "{first}");
    assert!(
        Grants::load(&rig.state().join("grants.json"), 0.0)
            .expect("grants")
            .iter()
            .all(|g| g.revoked),
        "the lockout revoked everything and the Allow minted nothing live"
    );
    assert_eq!(grant_count(&rig), before);
}

fn agent_prompt(app_name: &str, session: &str) -> Prompt {
    Prompt {
        kind: PromptKind::AgentRequest,
        bundle_id: BUNDLE.into(),
        app_name: app_name.into(),
        pid: 4242,
        tools: vec!["click".into()],
        ttl_secs: 1800,
        code: String::new(),
        session: session.into(),
        window_id: 9,
    }
}

#[test]
fn agent_prompt_text_cannot_be_spoofed() {
    let evil = "Evil\"\n buttons {\"Allow\"} default button \"Allow\\";
    let prompt = agent_prompt(evil, "s-1\nTrusted operator");
    let text = prompt.text();
    assert_eq!(
        text.matches('\n').count(),
        2,
        "only the broker's own lines: {text}"
    );
    assert!(!text.contains('"') && !text.contains('\\'), "{text}");
    let (_, script) = osascript_command(&prompt, Duration::from_secs(60));
    assert_eq!(script.matches("buttons {\"").count(), 1, "{script}");
    assert!(script.contains(r#"buttons {"Deny", "Allow"} default button "Deny" giving up"#));
    assert_eq!(shown(&"x".repeat(500), 80).len(), 80);
    assert_eq!(shown("a\u{7}b\r", 80), "a b ");
}

#[test]
fn osascript_outcomes_read_apart() {
    let agent = PromptKind::AgentRequest;
    let allow = "button returned:Allow, gave up:false";
    assert_eq!(
        read_outcome(agent, true, allow, ""),
        DialogOutcome::Confirmed
    );
    let deny = "button returned:Deny, gave up:false";
    assert_eq!(read_outcome(agent, true, deny, ""), DialogOutcome::Denied);
    let gave_up = "button returned:, gave up:true";
    assert_eq!(
        read_outcome(agent, true, gave_up, ""),
        DialogOutcome::TimedOut
    );
    let canceled = "execution error: User canceled. (-128)";
    assert_eq!(
        read_outcome(agent, false, "", canceled),
        DialogOutcome::Dismissed
    );
    assert!(matches!(
        read_outcome(agent, false, "", "syntax error"),
        DialogOutcome::Failed(_)
    ));
    // The operator kinds keep their mapping: a non-zero exit is their Deny button.
    for kind in [PromptKind::Grant, PromptKind::Unlock] {
        assert_eq!(
            read_outcome(kind, false, "", canceled),
            DialogOutcome::Denied
        );
        assert_eq!(
            read_outcome(kind, true, allow, ""),
            DialogOutcome::Confirmed
        );
    }
}
