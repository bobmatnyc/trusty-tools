//! #12599: the hook rule loader, matching and merge.

use std::cell::Cell;

use serde_json::{Value, json};

use super::eval::{Call, Verdict, evaluate};
use super::{Action, Builtin, Event, RuleError, RuleSet, load};
use crate::fake::FakeTmux;
use crate::hooks::route::{merge, tmux_session};

const AC3_ID: &str = "no-dialog-in-tm-architect";

fn set(rules: Value) -> RuleSet {
    let doc = json!({"schema_version": 1, "rules": rules}).to_string();
    RuleSet::parse(&doc, "test").expect("valid rule set")
}

fn rule(id: &str, event: &str, when: Value, action: &str) -> Value {
    json!({"id": id, "event": event, "match": when, "action": action,
           "message": format!("{id} message"), "on_error": "fail_open"})
}

fn pre_tool(tool: &str, input: Value) -> Value {
    json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input})
}

fn eval<'r>(s: &'r RuleSet, payload: &Value, session: Option<&str>) -> Verdict<'r> {
    let event = payload["hook_event_name"]
        .as_str()
        .and_then(Event::parse)
        .expect("event");
    let tmux = || session.map(str::to_owned);
    evaluate(s, &Call::new(payload, event), &tmux)
}

fn denied_by(v: &Verdict) -> Option<String> {
    v.deny.map(|r| r.id.clone())
}

/// Why: the embedded set ships in the binary; a broken one would leave
/// every hook ruleless. What: it parses, and carries the AC3 rule and the
/// nine built-in runs, the secondary guard's two included. Test: this test.
#[test]
fn the_embedded_set_loads() {
    let s = RuleSet::embedded().expect("embedded rules parse");
    let ac3 = s.rules.iter().find(|r| r.id == AC3_ID).expect("AC3 rule");
    assert_eq!(ac3.action, Action::Deny);
    assert!(ac3.message.contains("D item"), "{}", ac3.message);
    assert!(
        ac3.message.contains("scripts/start-architect-questions.sh"),
        "{}",
        ac3.message
    );
    let runs: Vec<(Event, Builtin)> = s
        .rules
        .iter()
        .filter_map(|r| r.run.map(|b| (r.event, b)))
        .collect();
    assert_eq!(
        runs,
        [
            (Event::PreToolUse, Builtin::SecondaryGuard),
            (Event::PostToolUse, Builtin::PendingDedupe),
            (Event::UserPromptSubmit, Builtin::PendingDedupe),
            (Event::UserPromptSubmit, Builtin::SecondaryGuard),
            (Event::SessionStart, Builtin::IlioStart),
            (Event::SessionStart, Builtin::DatgStart),
            // #12599 PR 5: ilio-stop first, so its IL-REJECT leads the merged reason.
            (Event::Stop, Builtin::IlioStop),
            (Event::Stop, Builtin::DashFooter),
            // #12599: AC1, the turn_record.py Stop entry.
            (Event::Stop, Builtin::TurnRecord),
        ]
    );
}

/// Why: rules are evaluated in file order. What: a valid file loads every
/// rule, in order, with its regex compiled. Test: this test.
#[test]
fn a_valid_file_loads_in_order() {
    let mut r = rule("b", "PreToolUse", json!({"caller": "any"}), "deny");
    r["match"]["tool_input_regex"] = json!(r"rm\s+-rf");
    let s = set(json!([
        rule("a", "Stop", json!({"caller": "main"}), "deny"),
        r
    ]));
    let ids: Vec<&str> = s.rules.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert!(s.rules[1].regex.is_some());
}

/// Why: a rule file the schema does not describe must never half-load.
/// What: not JSON, a wrong version, an unknown field at every level and an
/// unknown enum value each refuse the whole file. Test: this test.
#[test]
fn malformed_and_unknown_fields_refuse_the_file() {
    let ok = rule("a", "PreToolUse", json!({"caller": "any"}), "deny");
    let mut extra_rule = ok.clone();
    extra_rule["note"] = json!("x");
    let mut extra_match = ok.clone();
    extra_match["match"]["path"] = json!("x");
    let mut bad_caller = ok.clone();
    bad_caller["match"]["caller"] = json!("pm");
    let mut no_caller = ok.clone();
    no_caller["match"] = json!({});
    let mut bad_event = ok.clone();
    bad_event["event"] = json!("Notification");
    let docs = [
        "{not json".to_owned(),
        json!({"schema_version": 1, "rules": [ok], "extra": 1}).to_string(),
        json!({"schema_version": 1, "rules": [extra_rule]}).to_string(),
        json!({"schema_version": 1, "rules": [extra_match]}).to_string(),
        json!({"schema_version": 1, "rules": [bad_caller]}).to_string(),
        json!({"schema_version": 1, "rules": [no_caller]}).to_string(),
        json!({"schema_version": 1, "rules": [bad_event]}).to_string(),
        json!({"rules": []}).to_string(),
    ];
    for doc in &docs {
        let e = RuleSet::parse(doc, "f").expect_err(doc);
        assert!(matches!(e, RuleError::Parse { .. }), "{doc}: {e}");
    }
    let v2 = json!({"schema_version": 2, "rules": []}).to_string();
    assert!(matches!(
        RuleSet::parse(&v2, "f"),
        Err(RuleError::Version { found: 2, .. })
    ));
}

/// Why: limits the schema cannot express are checked at load, never at
/// match time. What: each case refuses the file with `Invalid` naming the
/// rule. Test: this test.
#[test]
fn invalid_rules_refuse_the_file() {
    let any = json!({"caller": "any"});
    let with = |mut r: Value, k: &str, v: Value| {
        r[k] = v;
        r
    };
    let mut regex = rule("x", "PreToolUse", any.clone(), "deny");
    regex["match"]["tool_input_regex"] = json!("(?<=a)b");
    let mut stop_tool = rule("x", "Stop", any.clone(), "deny");
    stop_tool["match"]["tool"] = json!("Bash");
    let cases = [
        (
            rule("x", "Stop", any.clone(), "run"),
            "action run needs run",
        ),
        (
            with(
                rule("x", "Stop", any.clone(), "deny"),
                "run",
                json!("ilio_stop"),
            ),
            "run is only for action run",
        ),
        (
            rule("x", "SessionStart", any.clone(), "deny"),
            "deny cannot apply",
        ),
        (
            with(
                with(
                    rule("x", "SessionStart", any.clone(), "run"),
                    "run",
                    json!("ilio_start"),
                ),
                "on_error",
                json!("fail_closed"),
            ),
            "fail_closed cannot apply",
        ),
        // #12599 PR 3: the datg port is its SessionStart arm only.
        (
            with(
                rule("x", "Stop", any.clone(), "run"),
                "run",
                json!("datg_start"),
            ),
            "datg_start runs on SessionStart only",
        ),
        // #12599: the turn record reads a Stop payload only.
        (
            with(
                rule("x", "PostToolUse", any.clone(), "run"),
                "run",
                json!("turn_record"),
            ),
            "turn_record runs on Stop only",
        ),
        (rule("x", "Stop", any.clone(), "allow"), "allow applies"),
        (
            rule("x", "Stop", any.clone(), "context"),
            "context cannot apply",
        ),
        (stop_tool, "tool predicates"),
        (rule(" ", "Stop", any.clone(), "deny"), "id is empty"),
        (regex, "pattern"),
    ];
    for (r, want) in cases {
        let doc = json!({"schema_version": 1, "rules": [r]}).to_string();
        let e = RuleSet::parse(&doc, "f").expect_err(want).to_string();
        assert!(e.contains(want), "{want}: {e}");
    }
    let dup = rule("x", "Stop", any, "deny");
    let doc = json!({"schema_version": 1, "rules": [dup.clone(), dup]}).to_string();
    let e = RuleSet::parse(&doc, "f").expect_err("dup").to_string();
    assert!(e.contains("duplicate id"), "{e}");
}

/// Why: each predicate is a separate gate. What: tool, the input pattern,
/// the session and the caller each decide a match on their own. Test: this
/// test.
#[test]
fn tool_regex_session_and_caller_predicates_match() {
    let mut by_regex = rule("regex", "PreToolUse", json!({"caller": "any"}), "deny");
    by_regex["match"]["tool_input_regex"] = json!(r#""command":"rm\s+-rf"#);
    let s = set(json!([by_regex]));
    let hit = pre_tool("Bash", json!({"command": "rm  -rf /"}));
    let miss = pre_tool("Bash", json!({"command": "ls"}));
    assert_eq!(denied_by(&eval(&s, &hit, None)).as_deref(), Some("regex"));
    assert_eq!(denied_by(&eval(&s, &miss, None)), None);

    let s = set(json!([rule(
        "tool",
        "PreToolUse",
        json!({"tool": "Bash", "caller": "any"}),
        "deny"
    )]));
    assert!(eval(&s, &pre_tool("Bash", json!({})), None).deny.is_some());
    assert!(eval(&s, &pre_tool("Read", json!({})), None).deny.is_none());

    let s = set(json!([rule(
        "sess",
        "Stop",
        json!({"session_name": "s1", "caller": "any"}),
        "deny"
    )]));
    let stop = json!({"hook_event_name": "Stop"});
    assert!(eval(&s, &stop, Some("s1")).deny.is_some());
    assert!(eval(&s, &stop, Some("s2")).deny.is_none());

    let s = set(json!([rule(
        "sub",
        "Stop",
        json!({"caller": "subagent"}),
        "deny"
    )]));
    let sub = json!({"hook_event_name": "Stop", "agent_id": "a1"});
    assert!(eval(&s, &sub, None).deny.is_some());
    assert!(eval(&s, &stop, None).deny.is_none());
    let s = set(json!([rule(
        "main",
        "Stop",
        json!({"caller": "main"}),
        "deny"
    )]));
    assert!(eval(&s, &sub, None).deny.is_none());
    assert!(eval(&s, &stop, None).deny.is_some());
}

/// Why: AC: the first matching deny wins. What: with an allow, a context
/// and two denies matching, the verdict is the first deny alone. Test: this
/// test.
#[test]
fn the_first_matching_deny_wins() {
    let any = json!({"caller": "any"});
    let s = set(json!([
        rule("allow", "PreToolUse", any.clone(), "allow"),
        rule("ctx", "PreToolUse", any.clone(), "context"),
        rule("deny1", "PreToolUse", any.clone(), "deny"),
        rule("deny2", "PreToolUse", any, "deny"),
    ]));
    let v = eval(&s, &pre_tool("Bash", json!({})), None);
    assert_eq!(denied_by(&v).as_deref(), Some("deny1"));
    assert!(v.allow.is_none() && v.context.is_empty() && v.run.is_empty());
}

/// Why: the tmux lookup costs a process; most calls need no session.
/// What: no `session_name` rule never asks; two such rules ask once; a
/// payload `session_name` is used without asking. Test: this test.
#[test]
fn the_session_is_resolved_lazily_and_once() {
    let calls = Cell::new(0);
    let tmux = || {
        calls.set(calls.get() + 1);
        Some("tm-architect".to_owned())
    };
    let plain = set(json!([rule(
        "p",
        "PreToolUse",
        json!({"caller": "any"}),
        "context"
    )]));
    let call = pre_tool("Bash", json!({}));
    let _ = evaluate(&plain, &Call::new(&call, Event::PreToolUse), &tmux);
    assert_eq!(calls.get(), 0, "asked with no session rule");
    let sess = json!({"session_name": "other", "caller": "any"});
    let two = set(json!([
        rule("a", "PreToolUse", sess.clone(), "context"),
        rule("b", "PreToolUse", sess, "context"),
    ]));
    let _ = evaluate(&two, &Call::new(&call, Event::PreToolUse), &tmux);
    assert_eq!(calls.get(), 1, "asked more than once");
    let mut named = call.clone();
    named["session_name"] = json!("other");
    let v = evaluate(&two, &Call::new(&named, Event::PreToolUse), &tmux);
    assert_eq!((calls.get(), v.context.len()), (1, 2));
}

/// Why: a rule that cannot tell the session must follow its own policy.
/// What: with no session, `fail_open` skips the deny and `fail_closed`
/// takes it; both leave a note. Test: this test.
#[test]
fn an_unknown_session_follows_on_error() {
    let when = json!({"session_name": "tm-architect", "caller": "any"});
    let open = set(json!([rule("open", "Stop", when.clone(), "deny")]));
    let mut closed = rule("closed", "Stop", when, "deny");
    closed["on_error"] = json!("fail_closed");
    let closed = set(json!([closed]));
    let stop = json!({"hook_event_name": "Stop"});
    let v = eval(&open, &stop, None);
    assert!(v.deny.is_none());
    assert!(
        v.notes[0].contains("open: no session name"),
        "{:?}",
        v.notes
    );
    assert!(v.notes[0].contains("fail_open"), "{:?}", v.notes);
    let v = eval(&closed, &stop, None);
    assert_eq!(denied_by(&v).as_deref(), Some("closed"));
    assert!(v.notes[0].contains("fail_closed"), "{:?}", v.notes);
}

/// Why: AC3 of #12599: the Architect's main thread never opens a dialog.
/// What: the embedded rule denies AskUserQuestion for the main caller in
/// tm-architect, and leaves a subagent, another session and another tool
/// alone. Test: this test.
#[test]
fn the_ac3_rule_denies_only_main_in_tm_architect() {
    let s = RuleSet::embedded().expect("embedded");
    let ask = pre_tool("AskUserQuestion", json!({"questions": []}));
    assert_eq!(
        denied_by(&eval(&s, &ask, Some("tm-architect"))).as_deref(),
        Some(AC3_ID)
    );
    let mut sub = ask.clone();
    sub["agent_id"] = json!("agent-1");
    assert_eq!(denied_by(&eval(&s, &sub, Some("tm-architect"))), None);
    assert_eq!(
        denied_by(&eval(&s, &ask, Some("tm-architect-questions"))),
        None
    );
    assert_eq!(
        denied_by(&eval(&s, &ask, None)),
        None,
        "unknown session fails open"
    );
    let bash = pre_tool("Bash", json!({"command": "ls"}));
    assert_eq!(denied_by(&eval(&s, &bash, Some("tm-architect"))), None);
    let mut named = ask;
    named["session_name"] = json!("tm-architect");
    assert_eq!(
        denied_by(&eval(&s, &named, Some("elsewhere"))).as_deref(),
        Some(AC3_ID)
    );
}

fn ids(s: &RuleSet) -> Vec<&str> {
    s.rules.iter().map(|r| r.id.as_str()).collect()
}

/// Why: a bad override must never block a turn or drop an embedded rule,
/// the AC3 deny included (#12599).
/// What: malformed, wrong-version, invalid-rule and unreadable override
/// files each load the full embedded set, with one warning naming the file;
/// a missing file is the embedded set with no warning. Test: this test.
#[test]
fn a_bad_override_keeps_the_embedded_set() {
    let dir = tempfile::tempdir().expect("tmp");
    let (s, warn) = load(Some(dir.path()));
    assert!(warn.is_none());
    let embedded = ids(&s).into_iter().map(str::to_owned).collect::<Vec<_>>();
    assert!(embedded.iter().any(|id| id == AC3_ID));
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    let file = cfg.join("hook-rules.json");
    let bad_rule = json!({"schema_version": 1, "rules": [
        rule("x", "SessionStart", json!({"caller": "any"}), "deny")]});
    for text in [
        "{\"schema_version\": 1,".to_owned(),
        json!({"schema_version": 2, "rules": []}).to_string(),
        bad_rule.to_string(),
    ] {
        std::fs::write(&file, &text).expect("write");
        let (s, warn) = load(Some(dir.path()));
        let warn = warn.expect("warning");
        assert!(
            warn.contains("hook-rules.json") && warn.contains("fail open"),
            "{warn}"
        );
        assert_eq!(ids(&s), embedded, "{text}");
    }
    std::fs::remove_file(&file).expect("rm");
    std::fs::create_dir(&file).expect("dir in its place");
    let (s, warn) = load(Some(dir.path()));
    assert!(warn.expect("warning").contains("cannot read"));
    assert_eq!(ids(&s), embedded);
}

/// Why: the override merges by rule id (#12599), so an Architect can
/// reword or retune one embedded rule without restating the rest.
/// What: an override holding the AC3 id and a new id loads the embedded
/// set with the AC3 rule replaced in place and the new rule appended; the
/// AC3 call is denied with the override's message. Test: this test.
#[test]
fn an_override_rule_replaces_the_embedded_rule_with_its_id() {
    let dir = tempfile::tempdir().expect("tmp");
    let (base, _) = load(Some(dir.path()));
    let mut ac3 = rule(
        AC3_ID,
        "PreToolUse",
        json!({"tool": "AskUserQuestion", "caller": "main"}),
        "deny",
    );
    ac3["message"] = json!("reworded");
    let extra = rule("extra", "Stop", json!({"caller": "any"}), "deny");
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    let doc = json!({"schema_version": 1, "rules": [extra, ac3]});
    std::fs::write(cfg.join("hook-rules.json"), doc.to_string()).expect("write");
    let (s, warn) = load(Some(dir.path()));
    assert_eq!(warn, None);
    let mut want = ids(&base);
    want.push("extra");
    assert_eq!(ids(&s), want);
    let ask = pre_tool("AskUserQuestion", json!({}));
    let v = eval(&s, &ask, Some("elsewhere"));
    let hit = v.deny.expect("AC3 id denies");
    assert_eq!(
        (hit.id.as_str(), hit.message.as_str()),
        (AC3_ID, "reworded")
    );
}

/// Why: one event can run several built-ins; Claude Code reads one
/// document. What: one document passes through byte for byte; several fold
/// into one with reasons and contexts joined; a non-object is dropped with
/// a note. Test: this test.
#[test]
fn merge_folds_documents_into_one() {
    assert_eq!(merge(Vec::new()), (String::new(), Vec::new()));
    let one = "{\"decision\": \"block\", \"reason\": \"a\"}".to_owned();
    assert_eq!(merge(vec![one.clone()]), (one.clone(), Vec::new()));
    let two = "{\"decision\": \"block\", \"reason\": \"b\"}".to_owned();
    let (out, notes) = merge(vec![one, "not json".into(), two]);
    let v: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v, json!({"decision": "block", "reason": "a\nb"}));
    assert_eq!(notes.len(), 1);
    let ctx = |t: &str| {
        json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": t}})
            .to_string()
    };
    let (out, _) = merge(vec![ctx("x"), ctx("y")]);
    let v: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v["hookSpecificOutput"]["additionalContext"], "x\ny");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
}

/// Why: the tmux fallback must not run outside tmux. What: no `$TMUX` makes
/// no call; inside tmux the pane's session is asked for. Test: this test.
#[test]
fn the_tmux_session_is_read_only_inside_tmux() {
    let fake = FakeTmux::new();
    assert_eq!(tmux_session(&|_| None, &fake), None);
    assert!(fake.calls().is_empty());
    // #8443: a pane that is not a `%N` id never reaches `-t`.
    let bare = |k: &str| match k {
        "TMUX" => Some("/tmp/tmux-1/default,1,0".to_owned()),
        "TMUX_PANE" => Some("main".to_owned()),
        _ => None,
    };
    assert_eq!(tmux_session(&bare, &fake), None);
    assert!(fake.calls().is_empty());
    let env = |k: &str| match k {
        "TMUX" => Some("/tmp/tmux-1/default,1,0".to_owned()),
        "TMUX_PANE" => Some("%3".to_owned()),
        _ => None,
    };
    // The fake answers "", which is no session.
    assert_eq!(tmux_session(&env, &fake), None);
    assert_eq!(
        fake.calls(),
        [vec!["display-message", "-p", "-t", "%3", "#S"]]
    );
}
