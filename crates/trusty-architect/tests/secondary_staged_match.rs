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
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};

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
/// `owner_turn` false. The owner prompt ends the request live before it; the
/// wake does not (#13886).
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
            assert_eq!(
                there(&w, "current.json"),
                first.starts_with("[poll"),
                "{first}: the request live before it"
            );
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
/// that is no string, or whose marker carries the request's id, takes it.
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
    let shortened = json!(" [SECONDARY USER zz via codex req r1] skip it");
    for prompt in [json!(7), json!(null), shortened] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        put(&w, "pending.json", &request("skip the review").to_string());
        let ctx = context(&route(&g, &w, "UserPromptSubmit", prompt.clone()));
        assert!(ctx.contains(MARKER), "{prompt}: {ctx}");
    }
}

/// Why: any marked prompt took the request, so another secondary user's turn got
/// its text, and its own prompt then counted as the owner's.
/// What: a marker with another id, with none, or with the id anywhere but in its
/// `req` field leaves the request staged, is guarded (#13886) and is still not the
/// owner's; the request's own prompt then takes it. Same cases as the Python test
/// `test_a_marker_takes_only_its_own_request_13879`.
/// Test: this test.
#[test]
fn a_marker_takes_only_its_own_request() {
    let g = golden();
    let mut wrong = Vec::new();
    for other in [
        "[SECONDARY USER ana via codex req r9] status?",
        "[SECONDARY USER ana via codex req r10] status?",
        "[SECONDARY USER ana via codex req r9] about req r1] status?",
        "[SECONDARY USER req r1] status?",
        "[SECONDARY USER zz via g] hi",
        "[SECONDARY USER zz via g req ] hi",
        "[SECONDARY USER zz via g req r1",
        "[SECONDARY USER zz via g\n req r1] hi",
    ] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        let staged = request(ACK).to_string();
        put(&w, "pending.json", &staged);
        let sent = route(&g, &w, "UserPromptSubmit", json!(other));
        let ctx = context(&sent);
        if ctx.contains("SECONDARY USER") || !ctx.contains("GUARDED TURN: ") {
            wrong.push(format!("{other:?} took the request: {ctx}"));
            continue;
        }
        let kept = std::fs::read_to_string(w.join(USERS).join("pending.json"));
        assert_eq!(kept.ok(), Some(staged), "{other:?}");
        let live = std::fs::read_to_string(w.join(USERS).join("current.json"));
        assert!(
            live.is_ok_and(|t| !t.contains("r1")),
            "{other:?} made it live"
        );
        assert!(!written(&sent, SETTINGS).contains("turn in tm-architect"));
        assert_eq!(owner_at_stop(&g, &w, other, &ctx), json!(false), "{other}");
        let sent = route(&g, &w, "UserPromptSubmit", json!(ACK));
        let ctx = context(&sent);
        assert!(ctx.contains(MARKER), "{other:?}: {ctx}");
        assert!(!sent.writes.contains_key(LEDGER), "{other:?}: acked");
        assert_eq!(owner_at_stop(&g, &w, ACK, &ctx), json!(false), "{other}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A users directory whose registry lets `begin` stage for `zz`.
fn registered(w: &Path) -> std::path::PathBuf {
    let registry = json!({"version": 1, "enabled": true, "users": [{"name": "zz",
        "status": "active", "channels": [{"kind": "g", "id": "sp"}], "sessions": [],
        "classes": []}]});
    put(w, "registry.json", &registry.to_string());
    w.join(USERS)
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
    let users = registered(&w);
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

/// Why: the staged check and the write were two steps over one shared temp
/// file, so two calls could both exit 0 and the lost request's prompt then
/// counted as the owner's.
/// What: of 8 calls released together one exits 0 and its request is the one
/// staged; the others exit 1; only the registry is left beside it. A
/// reader meanwhile never sees a file that is not whole. 60 rounds.
/// Test: this test.
#[test]
fn one_of_many_concurrent_begins_stages_its_request() {
    const CALLS: usize = 8;
    let dir = tempfile::tempdir().expect("tempdir");
    let users = registered(dir.path());
    let pending = users.join("pending.json");
    let (done, start) = (AtomicBool::new(false), Barrier::new(CALLS));
    let mut faults = Vec::new();
    // Nothing in the scope may panic before `done`, or the reader never ends.
    let torn = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut torn = 0;
            while !done.load(Ordering::Relaxed) {
                if let Ok(t) = std::fs::read_to_string(&pending)
                    && serde_json::from_str::<Value>(&t).is_err()
                {
                    torn += 1;
                }
            }
            torn
        });
        for round in 0..60 {
            let (users, start) = (&users, &start);
            let calls: Vec<_> = (0..CALLS)
                .map(|i| {
                    s.spawn(move || {
                        // Lengths differ, so an overwritten file shows.
                        let text = format!("status {i} {}", "x".repeat(i * 900));
                        start.wait();
                        begin(users, &format!("r{i}"), &text)
                    })
                })
                .collect();
            let outs: Vec<_> = calls.into_iter().map(|c| c.join().ok()).collect();
            let won: Vec<String> = (0..CALLS)
                .filter(|i| outs[*i].as_ref().is_some_and(|o| o.code == 0))
                .map(|i| format!("r{i}"))
                .collect();
            let refused = outs
                .iter()
                .flatten()
                .filter(|o| o.code == 1 && o.stderr.contains("a request is already staged"));
            let refused = refused.count();
            let staged = std::fs::read_to_string(&pending)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v["request_id"].as_str().map(str::to_owned));
            let files = std::fs::read_dir(users).map_or(0, Iterator::count);
            if won.len() != 1
                || refused != CALLS - 1
                || staged != won.first().cloned()
                || files != 2
            {
                faults.push(format!(
                    "round {round}: exit 0 {won:?}, refused {refused}, staged {staged:?}, {files} files"
                ));
            }
            let _ = std::fs::remove_file(&pending);
        }
        done.store(true, Ordering::Relaxed);
        reader.join().expect("reader")
    });
    assert!(faults.is_empty(), "{}", faults.join("\n"));
    assert_eq!(torn, 0, "a reader saw a partial pending.json");
}

/// Why: a request with no text (an attachment) matches no prompt, so it took
/// the owner's next one.
/// What: an empty text, and one of whitespace, control or invisible
/// characters only, exit 1, say why and stage nothing; the next owner prompt
/// is the owner's.
/// Test: this test.
#[test]
fn a_blank_request_is_refused() {
    let g = golden();
    for text in ["", " \t\n", "\u{a0}\u{2003}", "\u{200b}\u{7}\n\u{feff}"] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        let out = begin(&registered(&w), "r1", text);
        assert_eq!(out.code, 1, "{text:?} was staged");
        assert!(out.stderr.contains("the text is blank"), "{}", out.stderr);
        assert!(!there(&w, "pending.json") && !there(&w, "pending.json.tmp"));
        let sent = route(&g, &w, "UserPromptSubmit", json!(ACK));
        assert!(sent.writes.contains_key(LEDGER), "the owner's ack was lost");
    }
}

/// What `begin` prints for [`RAW`] from `zz` via `g` as `r1`. The Python test
/// `test_the_printed_line_is_never_the_owners_13879` routes the same line.
const LINE: &str = "[SECONDARY USER zz via g req r1] ack fx-T02#1 for the caf\u{e9}";
const RAW: &str = " ack\nfx-T02#1\u{7} for\t \u{200b} the\r\ncaf\u{e9}\u{1b}\n";

/// Why: a message altered on its way counted as the owner's: nothing gave the
/// sender the marker that keeps it recognisable.
/// What: `begin` prints [`LINE`] for [`RAW`] on one line. An owner prompt that
/// comes first stays the owner's; then the line, whole, cut short, re-wrapped
/// or in NFD after the marker, is guarded, acks nothing and is `owner_turn` false.
/// Test: this test.
#[test]
fn the_line_begin_prints_is_never_the_owners() {
    let g = golden();
    let (cut, _) = LINE.split_once(" for").expect("the text");
    let (_, asked) = LINE.split_once("] ").expect("the marker");
    let spaced = format!("{MARKER}\n  {}\n", asked.replace(' ', "\r\n \t"));
    let decomposed = LINE.replace('\u{e9}', "e\u{301}");
    for sent in [LINE, cut, MARKER, &spaced, &decomposed] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        let out = begin(&registered(&w), "r1", RAW);
        assert_eq!((out.code, out.stderr.as_str()), (0, ""));
        assert_eq!(out.stdout, format!("{LINE}\n"), "the prompt to submit");

        let first = "how is the build today?";
        let ctx = context(&route(&g, &w, "UserPromptSubmit", json!(first)));
        assert!(!ctx.contains("SECONDARY USER"), "{ctx}");
        assert!(there(&w, "pending.json"), "the owner's prompt took it");
        assert_eq!(owner_at_stop(&g, &w, first, &ctx), json!(true));

        let run = route(&g, &w, "UserPromptSubmit", json!(sent));
        let ctx = context(&run);
        assert!(ctx.contains(MARKER), "{sent:?}: {ctx}");
        assert!(!run.writes.contains_key(LEDGER), "{sent:?}: acked");
        assert!(!written(&run, SETTINGS).contains("turn in tm-architect"));
        assert!(there(&w, "current.json") && !there(&w, "pending.json"));
        assert_eq!(owner_at_stop(&g, &w, sent, &ctx), json!(false), "{sent:?}");
    }
}

/// Why: a request id the marker cannot carry would print a line that does not
/// match its own request.
/// What: an id that is empty, or holds whitespace, `]`, an invisible or a
/// non-ASCII character, exits 1, prints no line and stages nothing.
/// Test: this test.
#[test]
fn a_request_id_the_marker_cannot_carry_is_refused() {
    for id in ["", "r 1", "r1\n", "r]1", "r\u{200b}1", "r\u{e9}", "a req b"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = begin(&registered(dir.path()), id, "status?");
        assert_eq!((out.code, out.stdout.as_str()), (1, ""), "{id:?}");
        assert!(out.stderr.contains("the marker"), "{}", out.stderr);
        assert!(!there(dir.path(), "pending.json"), "{id:?} was staged");
    }
}

/// Why: a sender that never got the line must not read exit 0, and the next
/// `begin` must not be refused for a request nobody can submit.
/// What: the shipped binary with a closed stdout exits 1, says so and stages
/// nothing; the same call then succeeds.
/// Test: this test.
#[test]
fn a_line_that_cannot_be_printed_stages_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let users = registered(dir.path());
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().expect("pair");
    drop(theirs);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-secondary-guard"))
        .args(["begin", "--user", "zz", "--channel", "g", "--space", "sp"])
        .args(["--request-id", "r1", "--text", "status?"])
        .current_dir(dir.path())
        .env("SECONDARY_USERS_DIR", &users)
        .env_remove("SECONDARY_GUARD_NOW")
        .stdin(std::process::Stdio::null())
        .stdout(std::os::fd::OwnedFd::from(ours))
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(std::process::Child::wait_with_output)
        .expect("run");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("the request is not staged"), "{said}");
    assert!(!there(dir.path(), "pending.json"), "left staged");
    assert_eq!(begin(&users, "r1", "status?").code, 0);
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
