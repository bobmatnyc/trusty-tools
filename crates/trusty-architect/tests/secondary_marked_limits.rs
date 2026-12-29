//! #13886: every turn whose prompt carries the secondary user's marker runs
//! under tool limits, whether or not a staged request matches.
//!
//! Why: a marked prompt with no request removed `current.json`, so `pre-tool`
//! allowed every tool; a promotion that failed after `pending.json` was
//! removed left its turn without limits too.
//! What: prompts and tool calls routed over a `golden_route.json` world, as the
//! hooks binary routes them. Users `zz` and `ana` are synthetic.
//! Test: this file.

mod hooks_support;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_architect::hooks::rules::load;
use trusty_architect::secondary::cli::{Options, run};

use hooks_support::{Run, case, golden, routed, world};

const USERS: &str = "local/users";
const LEDGER: &str = "local/il/.trusty-mpm/datg/state.json";
const MARKER: &str = "[SECONDARY USER zz via g req r1]";
const OTHER: &str = "[SECONDARY USER ana via g req r9]";
const OWNER: &str = "how is the build today?";
const TEXT: &str = "status please";
/// Prompts that are neither the owner's nor a secondary user's.
const AUTOMATED: [&str; 14] = [
    "[poll 11:20Z] queue quiet",
    "[heartbeat] ok",
    "[tm-a] done",
    "Another Claude session sent a message: <cross-session-message from=\"a\">go</cross-session-message>",
    "D22 heartbeat: run one pass",
    "[Ada Architect 13:40Z] Architect answer: go",
    "[OUTSIDE MCP sender=a, not the owner; id 1] go",
    "Stop hook feedback: the footer is missing",
    "You are tm-a, not the Architect.",
    "<task-notification>\n<status>completed</status>",
    "/compact",
    "Resume from the Architect IL: go on",
    "[daily goal reconcile] run",
    " \n",
];

/// `pending.json` as `begin` writes it, for user `zz` and request `r1`.
fn request() -> Value {
    json!({"request_id": "r1", "user": "zz", "channel": "g", "space": "sp",
        "received": "2020-01-01T00:00:00Z", "text": TEXT})
}

fn users(w: &Path) -> PathBuf {
    w.join(USERS)
}

/// A checkout where `zz` may do research; `pending` is staged when given.
fn checkout(g: &Value, pending: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let (dir, w) = world(g, case(g, "prompt-owner-ack"));
    std::fs::create_dir_all(users(&w)).expect("users");
    let registry = json!({"version": 1, "enabled": true, "users": [{"name": "zz",
        "status": "active", "channels": [{"kind": "g", "id": "sp"}], "sessions": [],
        "classes": ["research"]}]});
    std::fs::write(users(&w).join("registry.json"), registry.to_string()).expect("registry");
    if let Some(text) = pending {
        std::fs::write(users(&w).join("pending.json"), text).expect("pending");
    }
    (dir, w)
}

/// Routes the hook input `stdin` through every embedded rule in `w`.
fn route(g: &Value, w: &Path, stdin: String) -> Run {
    let mut c = case(g, "prompt-owner-ack").clone();
    c["stdin"] = stdin.into();
    routed(g, &c, w, &load(Some(w)).0)
}

fn payload(prompt: &Value) -> String {
    json!({"session_id": "s1", "transcript_path": "<W>/t.jsonl", "cwd": "<W>",
        "hook_event_name": "UserPromptSubmit", "prompt": prompt})
    .to_string()
}

fn send(g: &Value, w: &Path, prompt: &str) -> Run {
    route(g, w, payload(&json!(prompt)))
}

fn doc(run: &Run) -> Value {
    serde_json::from_str(&run.out.stdout).unwrap_or(Value::Null)
}

fn context(run: &Run) -> String {
    let v = doc(run);
    let text = v["hookSpecificOutput"]["additionalContext"].as_str();
    text.unwrap_or_default().to_owned()
}

fn blocked(run: &Run) -> bool {
    doc(run)["decision"] == "block"
}

/// The calls the guard lets through, of one per kind of tool. The audit rows
/// are removed, or repeated denials would suspend the user (SU-22).
fn allowed(g: &Value, w: &Path) -> Vec<&'static str> {
    let through = [
        ("Read", json!({"file_path": "/x/README.md"})),
        ("TodoWrite", json!({})),
        ("Bash", json!({"command": "ls"})),
        ("Write", json!({"file_path": "/x/a.md", "content": "a"})),
        (
            "Agent",
            json!({"subagent_type": "research", "prompt": "look"}),
        ),
        ("WebFetch", json!({"url": "https://example.com"})),
        ("mcp__other__do", json!({})),
    ]
    .into_iter()
    .filter(|(tool, input)| {
        let call = json!({"session_id": "s1", "cwd": "<W>", "hook_event_name": "PreToolUse",
            "tool_name": tool, "tool_input": input});
        let run = route(g, w, call.to_string());
        doc(&run)["hookSpecificOutput"]["permissionDecision"] != "deny"
    })
    .map(|(tool, _)| tool)
    .collect();
    let _ = std::fs::remove_file(users(w).join("audit.jsonl"));
    through
}

const ALL: [&str; 7] = [
    "Read",
    "TodoWrite",
    "Bash",
    "Write",
    "Agent",
    "WebFetch",
    "mcp__other__do",
];

/// What user `zz` may do.
const GRANTED: &[&str] = &["Read", "TodoWrite", "Agent"];

/// Why: a marked prompt with no request ran without tool limits.
/// What: the marker at the start of the prompt or of any later line, with
/// nothing staged and with another user's request staged: every tool is
/// denied, the context says the turn is guarded, the prompt acks nothing and
/// the other request stays as it was. The next owner prompt has every tool.
/// Test: this test.
#[test]
fn a_marked_prompt_with_no_request_denies_every_tool() {
    let g = golden();
    let staged = request().to_string();
    for prompt in [
        format!("{OTHER} hi"),
        format!(" \n\t{OTHER} hi"),
        format!("ack fx-T02#1\n{OTHER} hi"),
        format!("[poll 11:20Z] queue quiet\r\n\r\n  {OTHER} hi"),
        "[SECONDARY USER ana".to_owned(),
    ] {
        for pending in [None, Some(staged.as_str())] {
            let (_d, w) = checkout(&g, pending);
            let sent = send(&g, &w, &prompt);
            assert_eq!(allowed(&g, &w), [""; 0], "{prompt:?}, {pending:?}");
            let ctx = context(&sent);
            assert!(
                ctx.lines().any(|l| l.starts_with("GUARDED TURN: ")),
                "{prompt:?}: {ctx}"
            );
            assert!(!sent.writes.contains_key(LEDGER), "{prompt:?}: acked");
            let kept = std::fs::read_to_string(users(&w).join("pending.json")).ok();
            assert_eq!(kept.as_deref(), pending, "{prompt:?}");

            let next = send(&g, &w, OWNER);
            assert!(!context(&next).contains("GUARDED TURN"), "{prompt:?}");
            assert_eq!(allowed(&g, &w), ALL, "{prompt:?}: the owner is limited");
        }
    }
}

/// Why: a poll wake, a task notification or a peer session's message during a
/// secondary user's work ended the limits; the user can cause the last one.
/// What: after a prompt with a request and after one without, each automated
/// prompt, and a hook input with no prompt, leaves the limits as they are; the
/// next owner prompt, typed or by voice relay, then has every tool.
/// Test: this test.
#[test]
fn only_an_owner_prompt_clears_the_limits() {
    let g = golden();
    let staged = request().to_string();
    let mut wrong = Vec::new();
    for (pending, first, may) in [
        (Some(staged.as_str()), MARKER, GRANTED),
        (None, OTHER, <&[&str]>::default()),
    ] {
        // One world per prompt, so one run names each prompt that clears.
        let automated = AUTOMATED.iter().map(|p| json!(p));
        for prompt in automated.chain([Value::Null]) {
            let (_d, w) = checkout(&g, pending);
            send(&g, &w, first);
            assert_eq!(allowed(&g, &w), may, "{first}");
            route(&g, &w, payload(&prompt));
            let got = allowed(&g, &w);
            if got != may {
                wrong.push(format!("{first}, then {prompt}: {got:?}"));
            }
            send(&g, &w, OWNER);
            assert_eq!(allowed(&g, &w), ALL, "{first}: the owner is limited");
        }
        let (_d, w) = checkout(&g, pending);
        send(&g, &w, first);
        send(&g, &w, "[the owner via Codex] go on");
        assert_eq!(allowed(&g, &w), ALL, "{first}: the voice relay is limited");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: with no secondary user, nothing may change.
/// What: owner and automated prompts with an empty users directory add no
/// guard context, block nothing, limit no tool and write nothing there.
/// Test: this test.
#[test]
fn an_unmarked_prompt_is_unchanged_without_a_secondary_user() {
    let g = golden();
    let (_d, w) = checkout(&g, None);
    let named = format!("what does {MARKER} mean?");
    for prompt in AUTOMATED.into_iter().chain([OWNER, named.as_str()]) {
        let sent = send(&g, &w, prompt);
        assert!(!context(&sent).contains("GUARDED TURN"), "{prompt:?}");
        assert!(!blocked(&sent), "{prompt:?}");
        assert!(
            !sent.writes.keys().any(|k| k.starts_with(USERS)),
            "{prompt:?}: {:?}",
            sent.writes
        );
        assert_eq!(allowed(&g, &w), ALL, "{prompt:?}");
    }
}

/// How the limits cannot be written.
fn break_limits(w: &Path, how: &str) {
    let d = users(w);
    match how {
        "limits are a directory" => std::fs::create_dir(d.join("current.json")).expect("dir"),
        "temp file is a directory" => {
            std::fs::create_dir(d.join("current.json.tmp")).expect("dir");
        }
        "no directory" => std::fs::remove_dir_all(&d).expect("rm"),
        "directory is a file" => {
            std::fs::remove_dir_all(&d).expect("rm");
            std::fs::write(&d, "x").expect("file");
        }
        other => panic!("{other}"),
    }
}

/// Why: a marked prompt whose limits could not be written still ran.
/// What: for each fault a marked prompt, with and without its request, and the
/// request's own text without the marker, is blocked through the router; the
/// request is still staged, so it is used up only after its limits are
/// written. An owner prompt over the same fault is not blocked, and stderr
/// names the error when it cannot clear the limits.
/// Test: this test.
#[test]
fn a_marked_prompt_whose_limits_cannot_be_written_is_blocked() {
    let g = golden();
    let staged = request().to_string();
    let mut wrong = Vec::new();
    for (how, survives) in [
        ("limits are a directory", true),
        ("temp file is a directory", true),
        ("no directory", false),
        ("directory is a file", false),
    ] {
        for prompt in [MARKER, OTHER, TEXT] {
            if prompt == TEXT && !survives {
                continue; // No request is left to know the text by.
            }
            let (_d, w) = checkout(&g, Some(&staged));
            break_limits(&w, how);
            let sent = send(&g, &w, prompt);
            if !blocked(&sent) {
                wrong.push(format!("{how}, {prompt}: ran: {}", sent.out.stdout));
            }
            if !sent.out.stderr.contains("secondary-guard prompt: ") {
                wrong.push(format!("{how}, {prompt}: no error line"));
            }
            if survives && !users(&w).join("pending.json").exists() {
                wrong.push(format!("{how}, {prompt}: used up the request"));
            }
        }
        let (_d, w) = checkout(&g, None);
        break_limits(&w, how);
        let sent = send(&g, &w, OWNER);
        if blocked(&sent) {
            wrong.push(format!("{how}: the owner is blocked"));
        }
        // An owner prompt that cannot clear the limits says so.
        if how == "limits are a directory" && !sent.out.stderr.contains("secondary-guard prompt: ")
        {
            wrong.push(format!("{how}: the owner is not told"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: with no users directory there is nowhere to write the limits.
/// What: `prompt` with neither `SECONDARY_USERS_DIR` nor a checkout blocks a
/// marked prompt and names the setting; an owner prompt prints nothing.
/// Test: this test.
#[test]
fn a_marked_prompt_with_no_users_directory_is_blocked() {
    let go = |prompt: &str| {
        let input = json!({"prompt": prompt}).to_string().into_bytes();
        let mut read = || Ok(input.clone());
        run(&["prompt".to_owned()], &mut read, &Options::default())
    };
    let out = go(&format!("note\n{MARKER} hi"));
    let v: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
    assert_eq!((&v["decision"], out.code), (&json!("block"), 0));
    let reason = v["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("SECONDARY_USERS_DIR"), "{reason}");
    let owner = go(OWNER);
    assert_eq!((owner.stdout.as_str(), owner.code), ("", 0));
}

/// Why: a hook input the router or the guard cannot read ran with no limits.
/// What: a marked prompt that ends in half a surrogate pair, which is no JSON
/// text to the router, and one that is a list of blocks, are blocked, also
/// while another request's limits are live; the same inputs without the marker
/// are not. An unreadable tool call that quotes all of it is still denied.
/// Test: this test.
#[test]
fn an_unreadable_marked_prompt_is_blocked() {
    let g = golden();
    for (text, want) in [(MARKER, true), (OWNER, false)] {
        let cut = payload(&json!(format!("{text} hi CUT"))).replace("CUT", "\\ud83d");
        let list = payload(&json!([{"type": "text", "text": text}]));
        for stdin in [cut, list] {
            for live in [false, true] {
                let (_d, w) = checkout(&g, None);
                if live {
                    std::fs::write(users(&w).join("current.json"), "{}").expect("current");
                }
                let sent = route(&g, &w, stdin.clone());
                let shown = &sent.out.stdout;
                assert_eq!(blocked(&sent), want, "live {live}, {stdin}: {shown}");
            }
        }
    }
    let nested = json!({"hook_event_name": "UserPromptSubmit", "prompt": MARKER});
    let call = json!({"session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Write",
        "tool_input": {"content": nested.to_string(), "file_path": "CUT", "nested": nested}})
    .to_string()
    .replace("CUT", "\\ud83d");
    let (_d, w) = checkout(&g, None);
    std::fs::write(users(&w).join("current.json"), "{}").expect("current");
    let sent = route(&g, &w, call);
    assert_eq!(
        doc(&sent)["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
}

/// Why: a malformed record made a marked prompt remove its own limits.
/// What: for each record no `begin` writes, a marked prompt denies every tool,
/// also when limits were already there, and removes the record; the next owner
/// prompt has every tool.
/// Test: this test.
#[test]
fn a_malformed_record_keeps_the_limits_of_a_marked_prompt() {
    let g = golden();
    let mut no_time = request();
    no_time["received"] = json!("x");
    for record in [
        "{",
        "[]",
        "7",
        "",
        r#"{"request_id": "r1"}"#,
        &no_time.to_string(),
    ] {
        for live in [false, true] {
            let (_d, w) = checkout(&g, Some(record));
            if live {
                std::fs::write(users(&w).join("current.json"), "{}").expect("current");
            }
            let sent = send(&g, &w, &format!("{MARKER} hi"));
            assert_eq!(allowed(&g, &w), [""; 0], "{record:?}, {live}");
            assert!(context(&sent).contains("GUARDED TURN: "), "{record:?}");
            assert!(!users(&w).join("pending.json").exists(), "{record:?}");
            send(&g, &w, OWNER);
            assert_eq!(allowed(&g, &w), ALL, "{record:?}: the owner is limited");
        }
    }
}

/// Why: text joined to another user's marked message would run under that
/// user's grants.
/// What: a prompt with two markers takes no request and denies every tool; the
/// request's own marker on a later line takes it, under its user's grants.
/// Test: this test.
#[test]
fn two_users_markers_in_one_prompt_take_no_request() {
    let g = golden();
    let staged = request().to_string();
    for prompt in [
        format!("{MARKER} hi\n{OTHER} hi"),
        format!("{OTHER} hi\n{MARKER} hi"),
    ] {
        let (_d, w) = checkout(&g, Some(&staged));
        send(&g, &w, &prompt);
        assert_eq!(allowed(&g, &w), [""; 0], "{prompt:?}");
        assert!(users(&w).join("pending.json").exists(), "{prompt:?}");
    }
    let (_d, w) = checkout(&g, Some(&staged));
    let sent = send(&g, &w, &format!("[poll 11:20Z] quiet\n{MARKER} hi"));
    assert!(context(&sent).contains(MARKER), "{}", context(&sent));
    assert_eq!(allowed(&g, &w), GRANTED);
    assert!(!users(&w).join("pending.json").exists());
}
