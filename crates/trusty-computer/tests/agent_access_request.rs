//! The agent access request (issue #13489): the person at the Mac grants a
//! session directly, with no code relayed; every other outcome grants nothing.
//!
//! Every broker case runs over the real `agent.sock` on the fake daemon with
//! the fake dialog (`common::dialog`); no test shows a real dialog.

mod common;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use common::dialog::{Answer, Hold};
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
        // Past the cooldown a refused dialog starts.
        rig.advance(61.0);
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
    // A failed helper starts no cooldown, so only the session budget counts here.
    rig.dialog
        .set(Answer::Say(DialogOutcome::Failed("x".into())));
    let mut agent = Conn::open(&rig.server.agent);
    for _ in 0..3 {
        assert_eq!(agent.send(&request(json!({})))["code"], "access_failed");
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
    assert_eq!(other["code"], "access_failed", "{other}");
    rig.advance(599.0);
    assert_eq!(agent.send(&request(json!({})))["code"], "rate_limited");
    rig.advance(2.0);
    assert_eq!(agent.send(&request(json!({})))["code"], "access_failed");
}

/// Raise `n` failed-helper dialogs on one new connection, then close it.
fn spend(rig: &Rig, n: usize) {
    let mut conn = Conn::open(&rig.server.agent);
    for _ in 0..n {
        let reply = conn.send(&request(json!({})));
        assert_eq!(reply["code"], "access_failed", "{reply}");
    }
}

#[test]
fn reconnect_does_not_reset_the_budget() {
    let rig = Rig::new();
    rig.dialog
        .set(Answer::Say(DialogOutcome::Failed("x".into())));
    let before = grant_count(&rig);
    // Connect, use the session budget, close, repeat: the broker-wide cap holds.
    spend(&rig, 3);
    spend(&rig, 3);
    let shown_before = rig.dialog.shown();
    let reply = Conn::open(&rig.server.agent).send(&request(json!({})));
    assert_eq!(reply["code"], "rate_limited", "{reply}");
    assert_eq!(
        rig.dialog.shown(),
        shown_before,
        "no dialog after a reconnect"
    );
    assert_eq!(grant_count(&rig), before);
}

#[test]
fn broker_wide_cap_holds_across_sessions() {
    let rig = Rig::new();
    rig.dialog
        .set(Answer::Say(DialogOutcome::Failed("x".into())));
    let before = grant_count(&rig);
    for _ in 0..6 {
        spend(&rig, 1);
    }
    let shown_before = rig.dialog.shown();
    let reply = Conn::open(&rig.server.agent).send(&request(json!({})));
    assert_eq!(reply["code"], "rate_limited", "{reply}");
    assert_eq!(rig.dialog.shown(), shown_before, "no dialog past the cap");
    assert_eq!(grant_count(&rig), before);
    rig.advance(601.0);
    spend(&rig, 1);
}

#[test]
fn refused_dialog_starts_a_cooldown() {
    let rig = Rig::new();
    let before = grant_count(&rig);
    for answer in [DialogOutcome::Denied, DialogOutcome::Dismissed] {
        rig.dialog.set(Answer::Say(answer));
        let first = Conn::open(&rig.server.agent).send(&request(json!({})));
        assert_ne!(first["code"], "rate_limited", "{first}");
        rig.dialog.set(Answer::Say(DialogOutcome::Confirmed));
        let shown_before = rig.dialog.shown();
        // Another connection, inside the cooldown: no dialog, no grant.
        rig.advance(59.0);
        let next = Conn::open(&rig.server.agent).send(&request(json!({})));
        assert_eq!(next["code"], "rate_limited", "{next}");
        assert_eq!(
            rig.dialog.shown(),
            shown_before,
            "no dialog in the cooldown"
        );
        assert_eq!(grant_count(&rig), before);
        rig.advance(2.0);
    }
    rig.dialog
        .set(Answer::Say(DialogOutcome::Failed("x".into())));
    spend(&rig, 1);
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
    // #13718: the dialog is held open until the lockout lands, not slept past.
    let rig = Rig::with_dialog_timeout(Duration::from_secs(30));
    let before = grant_count(&rig);
    let hold = Hold::new();
    rig.dialog.set(Answer::Hold(Arc::clone(&hold)));
    let agent = rig.server.agent.clone();
    let first = thread::spawn(move || Conn::open(&agent).send(&request(json!({}))));
    hold.wait_entered();
    let second = Conn::open(&rig.server.agent).send(&request(json!({})));
    assert_eq!(second["code"], "request_pending", "{second}");
    assert_eq!(
        rig.dialog.shown(),
        2,
        "the rig's grant dialog and one request"
    );
    assert_eq!(rig.op(&json!({"op": "lockout"}))["ok"], true);
    hold.release();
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
fn format_characters_are_stripped() {
    let raw = "Safe\u{202E}ppA\u{200B}x\u{2028}y\u{2029}z\u{FEFF}\u{200D}\u{2066}\u{00A0}Caf\u{e9}";
    assert_eq!(shown(raw, 80), "SafeppAx y z Caf\u{e9}");
    let text = agent_prompt(raw, "s-1\u{202E}").text();
    for bad in [
        '\u{202E}', '\u{200B}', '\u{2028}', '\u{2029}', '\u{FEFF}', '\u{2066}',
    ] {
        assert!(!text.contains(bad), "{bad:?} in {text:?}");
    }
    assert_eq!(text.matches('\n').count(), 2, "{text:?}");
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
