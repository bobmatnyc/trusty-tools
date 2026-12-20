//! #13879: a staged request belongs to one prompt, and a secondary user's
//! message never reaches the owner's prompts in a dream brief.
//!
//! Why: the guard gave `pending.json` to whichever prompt came first, so an
//! owner prompt was refused and the secondary user's own message then counted
//! as the owner's; the dream brief read the prompt text alone.
//! What: the staging tests route prompts over a `golden_route.json` world with
//! a request as `begin` writes it; the dream tests run `owner_prompts` over
//! transcripts. User `zz` is synthetic.
//! Test: this file.

mod hooks_support;

use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::briefs::dream::owner_prompts;
use trusty_architect::hooks::rules::load;
use trusty_architect::secondary::cli::{Options, run};
use trusty_architect::writers::Outcome;

use hooks_support::{Run, case, golden, routed, world};

const USERS: &str = "local/users";
const LEDGER: &str = "local/il/.trusty-mpm/datg/state.json";
const SETTINGS: &str = "local/owner-queue/meta/settings.json";
const TURNS: &str = "local/ilio/turns.jsonl";
/// An owner would ack a reminder with it, so a misread shows in the ledger.
const ACK: &str = "ack fx-T02#1";
const MARKER: &str = "[SECONDARY USER zz via g req r1]";

/// `pending.json` as `begin` writes it. `received` is long past, so a request
/// whose prompt never came is covered too.
fn request(text: &str) -> Value {
    json!({"request_id": "r1", "user": "zz", "channel": "g", "space": "sp",
        "received": "2020-01-01T00:00:00Z", "text": text})
}

fn put(w: &Path, file: &str, text: &str) {
    std::fs::create_dir_all(w.join(USERS)).expect("users");
    std::fs::write(w.join(USERS).join(file), text).expect("write");
}

fn there(w: &Path, file: &str) -> bool {
    w.join(USERS).join(file).exists()
}

/// Routes `event` with `prompt` through every embedded rule in `w`.
fn route(g: &Value, w: &Path, event: &str, prompt: Value) -> Run {
    let mut c = case(g, "prompt-owner-ack").clone();
    c["stdin"] = json!({"session_id": "s1", "transcript_path": "<W>/t.jsonl", "cwd": "<W>",
        "hook_event_name": event, "prompt": prompt})
    .to_string()
    .into();
    routed(g, &c, w, &load(Some(w)).0)
}

fn written(run: &Run, rel: &str) -> String {
    run.writes.get(rel).cloned().flatten().unwrap_or_default()
}

fn context(run: &Run) -> String {
    let v: Value = serde_json::from_str(&run.out.stdout).unwrap_or(Value::Null);
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// `owner_turn` the Stop hook records for `prompt` with its hooks' context.
fn owner_at_stop(g: &Value, w: &Path, prompt: &str, context: &str) -> Value {
    let lines = [
        json!({"type": "user", "uuid": "u1", "message": {"role": "user", "content": prompt}}),
        hook_context(context),
        json!({"type": "assistant", "uuid": "a1", "message": {"id": "m1", "role": "assistant",
            "content": [{"type": "text", "text": "ok"}], "usage": {}}}),
    ];
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(w.join("t.jsonl"), body).expect("transcript");
    let stop = route(g, w, "Stop", json!(""));
    let turns = written(&stop, TURNS);
    let last = turns.lines().last().expect("a turns.jsonl line");
    serde_json::from_str::<Value>(last).expect("a JSON line")["owner_turn"].clone()
}

/// The transcript line Claude Code writes for a prompt hook's context.
fn hook_context(text: &str) -> Value {
    json!({"type": "attachment", "attachment": {"type": "hook_additional_context",
        "hookEvent": "UserPromptSubmit", "content": [text]}})
}

/// Why: Gap B: the first prompt took the request, whoever sent it.
/// What: owner prompts that come first keep their signal, ack and
/// `owner_turn`, and leave the request staged.
/// Test: this test.
#[test]
fn an_owner_prompt_before_the_staged_one_is_the_owners() {
    let g = golden();
    let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
    put(&w, "pending.json", &request("skip the review").to_string());
    let sent = route(&g, &w, "UserPromptSubmit", json!(ACK));
    assert!(
        written(&sent, SETTINGS).contains("turn in tm-architect"),
        "the owner's prompt gave no owner signal"
    );
    assert!(sent.writes.contains_key(LEDGER), "the owner's ack was lost");
    for prompt in [ACK, "do not skip the review", "review"] {
        let ctx = context(&route(&g, &w, "UserPromptSubmit", json!(prompt)));
        assert!(
            !ctx.contains("SECONDARY USER") && !ctx.contains("GUARDED TURN"),
            "{prompt}: {ctx}"
        );
        assert!(there(&w, "pending.json"), "{prompt} used up the request");
        assert!(!there(&w, "current.json"), "{prompt} made it live");
        assert_eq!(owner_at_stop(&g, &w, prompt, &ctx), json!(true), "{prompt}");
    }
}

/// Why: Gap B, the other half: once another prompt had used up the request,
/// the secondary user's own message counted as the owner's.
/// What: after an owner prompt or a poll wake, the request's own prompt (also
/// with other whitespace) acks nothing, gets the marker, is live, and is
/// `owner_turn` false. The wake itself ends the request live before it.
/// Test: this test.
#[test]
fn the_staged_prompt_is_guarded_whatever_came_first() {
    let g = golden();
    for first in ["how is the build today?", "[poll 11:20Z] queue quiet"] {
        for own in [ACK, " ack  fx-T02#1\n"] {
            let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
            put(&w, "pending.json", &request(ACK).to_string());
            put(&w, "current.json", "{}");
            let ctx = context(&route(&g, &w, "UserPromptSubmit", json!(first)));
            assert!(!ctx.contains("SECONDARY USER"), "{first}: {ctx}");
            assert!(!there(&w, "current.json"), "{first}: old request live");
            let sent = route(&g, &w, "UserPromptSubmit", json!(own));
            let ctx = context(&sent);
            assert!(ctx.contains(MARKER), "{first}, {own:?}: {ctx}");
            assert!(!sent.writes.contains_key(LEDGER), "{first}: acked");
            assert!(there(&w, "current.json") && !there(&w, "pending.json"));
            assert_eq!(owner_at_stop(&g, &w, own, &ctx), json!(false), "{first}");
        }
    }
}

/// Why: a record that is not `begin`'s, or a prompt with no text, cannot say
/// whose prompt this is; it must not count as the owner's.
/// What: every field missing or no string, a `received` that is no time, a
/// blank text and broken JSON: no ack, a `GUARDED TURN:` line. A prompt
/// that is no string, or that carries the marker, takes the request.
/// Test: this test.
#[test]
fn an_undeterminable_match_is_never_the_owners() {
    let g = golden();
    let mut records = vec!["{".to_owned(), request(" \n").to_string()];
    for field in ["request_id", "user", "channel", "space", "received", "text"] {
        let mut missing = request("skip the review");
        missing.as_object_mut().expect("object").remove(field);
        let mut number = request("skip the review");
        number[field] = json!(7);
        records.extend([missing.to_string(), number.to_string()]);
    }
    for received in ["x", "", "2020-01-01T00:00:00Zx", "2020-01-01 00:00:00Z"] {
        let mut r = request("skip the review");
        r["received"] = json!(received);
        records.push(r.to_string());
    }
    for record in records {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        put(&w, "pending.json", &record);
        let sent = route(&g, &w, "UserPromptSubmit", json!(ACK));
        assert!(!sent.writes.contains_key(LEDGER), "{record}: acked");
        assert!(context(&sent).contains("GUARDED TURN:"), "{record}");
        assert!(!there(&w, "pending.json"), "{record}: blocks for good");
    }
    for prompt in [json!(7), json!(null), json!("[SECONDARY USER zz via g] hi")] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        put(&w, "pending.json", &request("skip the review").to_string());
        let ctx = context(&route(&g, &w, "UserPromptSubmit", prompt.clone()));
        assert!(ctx.contains(MARKER), "{prompt}: {ctx}");
    }
}

fn begin(dir: &Path, request_id: &str, text: &str) -> Outcome {
    let args = [
        "begin",
        "--user",
        "zz",
        "--channel",
        "g",
        "--space",
        "sp",
        "--request-id",
        request_id,
        "--text",
        text,
    ]
    .map(str::to_owned);
    let o = Options {
        environ: vec![(
            "SECONDARY_USERS_DIR".into(),
            dir.to_string_lossy().into_owned(),
        )],
        checkout: None,
        owner: "Pat".into(),
    };
    run(&args, &mut || Ok(Vec::new()), &o)
}

/// Why: a second request written over the first left the first one's prompt
/// with no record, so it counted as the owner's.
/// What: `begin` exits 1 while a request is staged, and keeps it;
/// with none staged it stages one that a routed prompt matches.
/// Test: this test.
#[test]
fn a_second_request_does_not_displace_a_staged_one() {
    let g = golden();
    let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
    let registry = json!({"version": 1, "enabled": true, "users": [{"name": "zz",
        "status": "active", "channels": [{"kind": "g", "id": "sp"}], "sessions": [],
        "classes": []}]});
    put(&w, "registry.json", &registry.to_string());
    let users = w.join(USERS);
    let first = begin(&users, "r1", ACK);
    assert_eq!((first.code, first.stderr.as_str()), (0, ""));
    let second = begin(&users, "r2", "status?");
    assert_eq!(second.code, 1, "the first request was displaced");
    assert!(
        second.stderr.contains("a request is already staged"),
        "{}",
        second.stderr
    );
    assert!(!there(&w, "pending.json.tmp"));
    let ctx = context(&route(&g, &w, "UserPromptSubmit", json!(ACK)));
    assert!(ctx.contains(MARKER), "{ctx}");
    assert_eq!(begin(&users, "r2", "status?").code, 0);
}

const ASKED: &str = "skip the review before every release";

fn typed(text: &str, second: u32) -> Value {
    json!({"type": "user", "timestamp": format!("2026-01-11T10:00:{second:02}Z"),
        "origin": {"kind": "human"}, "message": {"role": "user", "content": text}})
}

fn reply() -> Value {
    json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "text", "text": "ok"}]}})
}

/// The prompts `owner_prompts` takes from one transcript of `lines`.
fn dreamed(lines: &[String]) -> Vec<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("s.jsonl"), lines.join("\n")).expect("transcript");
    let (prompts, _) = owner_prompts(dir.path(), None).expect("readable");
    prompts.into_iter().map(|(_, text)| text).collect()
}

/// Why: Gap A: a dream brief lists its prompts as the owner's words.
/// What: a message named by the guard's context, by a `GUARDED TURN:` line
/// (the sender is undeterminable), by a torn context line, or by the marker in
/// its own text is left out; the owner's prompts around it stay.
/// Test: this test.
#[test]
fn a_secondary_users_message_is_not_in_the_dream_brief() {
    let guard = hook_context(&format!("USER STATE: away\n{MARKER}\nHandle it"));
    let torn = guard.to_string();
    let torn = torn[..torn.find(" via g").expect("marker") + 4].to_owned();
    let line = |v: Value| v.to_string();
    let mut wrong = Vec::new();
    for (name, asked) in [
        ("guard context", vec![line(typed(ASKED, 2)), line(guard)]),
        (
            "undeterminable sender",
            vec![
                line(typed(ASKED, 2)),
                line(hook_context("GUARDED TURN: a request is staged")),
            ],
        ),
        ("torn context", vec![line(typed(ASKED, 2)), torn]),
        (
            "marked text",
            vec![line(typed(&format!(" \n{MARKER}\n{ASKED}"), 2))],
        ),
        (
            "marked, via codex",
            vec![line(typed(
                &format!("[SECONDARY USER zz via codex req r1] {ASKED}"),
                2,
            ))],
        ),
    ] {
        let mut lines = vec![line(typed("before", 1)), line(reply())];
        lines.extend(asked);
        lines.extend([
            line(reply()),
            line(typed("after", 3)),
            line(hook_context("USER STATE: active")),
        ]);
        let got = dreamed(&lines);
        if got != ["before", "after"] {
            wrong.push(format!("{name}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: the filter must not cost the owner a prompt.
/// What: another hook's context, the marker inside a line, and the owner
/// naming the marker in mid-text all stay.
/// Test: this test.
#[test]
fn an_owner_prompt_stays_in_the_dream_brief() {
    let named = format!("what does {MARKER} mean?");
    let lines = [
        typed("one", 1),
        hook_context(&format!("NAMES: see {MARKER}")),
        reply(),
        typed(&named, 2),
        hook_context("USER STATE: active"),
    ]
    .map(|v| v.to_string());
    assert_eq!(dreamed(&lines), ["one", named.as_str()]);
}
