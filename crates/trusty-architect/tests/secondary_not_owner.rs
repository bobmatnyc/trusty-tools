//! #13875: a secondary user's message is never the owner's, in the guarded
//! intake path or in the instruction citation path.
//!
//! Why: the secondary guard names the sender in the hook's added context, not
//! in the prompt, and the citation rules did not know the marker, so a
//! secondary user's words still counted as the owner's.
//! What: the intake tests route a UserPromptSubmit and its Stop over a
//! `golden_route.json` world with a request staged in `pending.json`; the
//! citation tests put one turn in a transcript and run `instructions intake`,
//! `instructions create` and hydrate's `--since auto` over it. Each path also
//! has the sender record missing, malformed or unreadable (never the owner's)
//! and turns that are the owner's (still the owner's). User `zz` is synthetic.
//! Test: this file.

mod hooks_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::bootstrap::hydrate::{Cx, resolve_since};
use trusty_architect::hooks::footer_cycle::STATE_REL;
use trusty_architect::hooks::rules::load;
use trusty_architect::instructions::{Options, run};

use hooks_support::{Run, case, golden, routed, world};

const USERS: &str = "local/users";
const STAGED: &str =
    r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "text": "hi"}"#;
const LEDGER: &str = "local/il/.trusty-mpm/datg/state.json";
const SETTINGS: &str = "local/owner-queue/meta/settings.json";
const TURNS: &str = "local/ilio/turns.jsonl";
const IL_REPLY: &str = "Queue checked.\n```il\ntask: fx-T01\ndone: read the queue\n```\n";

/// How the sender record stands when the prompt arrives.
#[derive(Debug, Clone, Copy)]
enum Record {
    /// `pending.json` with this text.
    Text(&'static str),
    /// `pending.json` is a directory, so it cannot be read.
    Dir,
    /// A good `pending.json`, but `current.json` cannot be written.
    NoPromotion,
    /// The users directory is a file, so no record can be looked up.
    UsersIsAFile,
}

/// A good record, then every way the sender cannot be determined.
const RECORDS: [Record; 8] = [
    Record::Text(STAGED),
    Record::Text("not json"),
    Record::Text("[]"),
    Record::Text(r#"{"request_id": "r1"}"#),
    Record::Text(r#"{"request_id": "r1", "user": 7, "channel": "g", "space": "sp", "text": "hi"}"#),
    Record::Dir,
    Record::NoPromotion,
    Record::UsersIsAFile,
];

fn stage(w: &Path, record: Record) {
    let users = w.join(USERS);
    if let Record::UsersIsAFile = record {
        std::fs::write(&users, "x").expect("users file");
        return;
    }
    std::fs::create_dir_all(&users).expect("users");
    let pending = users.join("pending.json");
    match record {
        Record::Text(t) => std::fs::write(pending, t).expect("pending"),
        Record::Dir => std::fs::create_dir(pending).expect("pending dir"),
        Record::NoPromotion => {
            std::fs::write(pending, STAGED).expect("pending");
            std::fs::create_dir(users.join("current.json")).expect("current dir");
        }
        Record::UsersIsAFile => {}
    }
}

/// Routes `event` with `prompt` through every embedded rule in `w`.
fn route(g: &Value, w: &Path, event: &str, prompt: &str) -> Run {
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

/// The transcript line Claude Code writes for a prompt hook's context.
fn hook_context(text: &str) -> Value {
    json!({"type": "attachment", "uuid": "00000000-0000-4000-8000-0000000000cc",
        "timestamp": "2026-01-11T10:00:01Z",
        "attachment": {"type": "hook_additional_context", "hookName": "UserPromptSubmit",
            "hookEvent": "UserPromptSubmit", "content": [text]}})
}

/// One turn's transcript: the prompt, the context its hooks printed, an il reply.
fn write_turn(w: &Path, prompt: &str, context: Option<&str>) {
    let mut lines = vec![json!({"type": "user", "uuid": "u1",
        "message": {"role": "user", "content": prompt}})];
    lines.extend(context.map(hook_context));
    lines.push(
        json!({"type": "assistant", "uuid": "a1", "message": {"id": "m1",
        "role": "assistant", "content": [{"type": "text", "text": IL_REPLY}], "usage": {}}}),
    );
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(w.join("t.jsonl"), body).expect("transcript");
}

/// The `additionalContext` of a routed prompt, if it printed one.
fn context_of(run: &Run) -> Option<String> {
    let v: Value = serde_json::from_str(&run.out.stdout).ok()?;
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .map(str::to_owned)
}

/// `owner_turn` of the last line the Stop hook appended.
fn recorded_owner(stop: &Run) -> Value {
    let turns = written(stop, TURNS);
    let last = turns.lines().last().unwrap_or_else(|| {
        panic!("no turns.jsonl line; stderr {}", stop.out.stderr);
    });
    serde_json::from_str::<Value>(last).expect("a JSON line")["owner_turn"].clone()
}

/// Why: route 1 of #13875: the prompt hook runs before the guard promotes the
/// request and saw only the prompt, so it recorded an owner signal and let the
/// message ack the owner's reminders.
/// What: `ack fx-T02#1` with a request staged, good or undeterminable, writes
/// neither the owner signal nor the ledger; with none staged it writes both.
/// Test: this test.
#[test]
fn a_guarded_prompt_gives_no_owner_signal_and_acks_nothing() {
    let g = golden();
    let mut wrong = Vec::new();
    for record in RECORDS {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        stage(&w, record);
        let run = route(&g, &w, "UserPromptSubmit", "ack fx-T02#1");
        if written(&run, SETTINGS).contains("turn in tm-architect") {
            wrong.push(format!("{record:?}: owner signal recorded"));
        }
        if run.writes.contains_key(LEDGER) {
            wrong.push(format!("{record:?}: reminder acked"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: the owner's own prompts must keep their signal and their acks.
/// What: the same prompt with no request staged, with no users directory, an
/// empty one, and one that still holds the last request's `current.json`.
/// Test: this test.
#[test]
fn an_owner_prompt_keeps_its_signal_and_ack() {
    let g = golden();
    for users in [None, Some(None), Some(Some(STAGED))] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        if let Some(current) = users {
            std::fs::create_dir_all(w.join(USERS)).expect("users");
            if let Some(text) = current {
                std::fs::write(w.join(USERS).join("current.json"), text).expect("current");
            }
        }
        let run = route(&g, &w, "UserPromptSubmit", "ack fx-T02#1");
        let settings = written(&run, SETTINGS);
        assert!(
            settings.contains("turn in tm-architect"),
            "{users:?}: {settings}"
        );
        assert!(run.writes.contains_key(LEDGER), "{users:?}: no ack");
    }
}

/// Why: route 1 of #13875 at Stop: the prompt in the transcript carries no
/// marker, so `turns.jsonl` said `owner_turn: true`.
/// What: the routed prompt, its transcript, then the routed Stop: a staged
/// request, good or undeterminable, records false and the il reply advances
/// the footer cycle.
/// Test: this test.
#[test]
fn a_guarded_turn_is_recorded_as_no_owner_turn() {
    let g = golden();
    let mut wrong = Vec::new();
    for record in RECORDS {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        stage(&w, record);
        let prompt = "please handle the request";
        let sent = route(&g, &w, "UserPromptSubmit", prompt);
        write_turn(&w, prompt, context_of(&sent).as_deref());
        let stop = route(&g, &w, "Stop", "");
        if recorded_owner(&stop) != json!(false) {
            wrong.push(format!("{record:?}: recorded as an owner turn"));
        }
        let cycle = std::fs::read_to_string(w.join(STATE_REL)).unwrap_or_default();
        if cycle != "{\"n\": 1}\n" {
            wrong.push(format!("{record:?}: footer cycle {cycle:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: `owner_turn` must stay false when only one trace of the request is left.
/// What: a live, unreadable or expired `current.json` with no hook context in
/// the transcript, and the guard's context with no `current.json`.
/// Test: this test.
#[test]
fn either_trace_of_a_guarded_request_is_enough_at_stop() {
    let g = golden();
    let marker = "USER STATE: away\n[SECONDARY USER zz via g req r1]\nHandle under the skill";
    let mut wrong = Vec::new();
    for (name, current, context) in [
        ("live", Some("{\"user\": \"zz\"}"), None),
        ("malformed", Some("not json"), None),
        ("unreadable", Some("<dir>"), None),
        ("context only", None, Some(marker)),
    ] {
        let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
        let file = w.join(USERS).join("current.json");
        std::fs::create_dir_all(w.join(USERS)).expect("users");
        match current {
            Some("<dir>") => std::fs::create_dir(&file).expect("dir"),
            Some(text) => std::fs::write(&file, text).expect("current"),
            None => {}
        }
        write_turn(&w, "please handle the request", context);
        if recorded_owner(&route(&g, &w, "Stop", "")) != json!(false) {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "owner_turn true for {wrong:?}");
}

/// Why: the owner's turn after a guarded one is the owner's again.
/// What: a guarded prompt, then an owner prompt and its Stop in the same
/// world: `owner_turn` is true and the il reply does not advance the cycle.
/// Test: this test.
#[test]
fn the_owner_turn_after_a_guarded_one_is_recorded_as_the_owners() {
    let g = golden();
    let (_d, w) = world(&g, case(&g, "prompt-owner-ack"));
    stage(&w, Record::Text(STAGED));
    route(&g, &w, "UserPromptSubmit", "please handle the request");
    let sent = route(&g, &w, "UserPromptSubmit", "how is the build today?");
    let settings = std::fs::read_to_string(w.join(SETTINGS)).expect("settings");
    assert!(settings.contains("turn in tm-architect"), "{settings}");
    write_turn(
        &w,
        "how is the build today?",
        context_of(&sent).as_deref().or(Some("USER STATE: active")),
    );
    assert_eq!(recorded_owner(&route(&g, &w, "Stop", "")), json!(true));
    assert!(!w.join(STATE_REL).exists(), "an owner turn was counted");
}

const SESSION: &str = "11111111-2222-4333-8444-555555555555";
const OWNER_UUID: &str = "00000000-0000-4000-8000-000000000001";
const OWNER_TS: &str = "2026-01-10T09:00:00Z";
const OWNER_WORDS: &str = "From now on, run the lint gate before every push to a shared branch.";
const ASKED_UUID: &str = "00000000-0000-4000-8000-000000000002";
const ASKED_TS: &str = "2026-01-11T10:00:00Z";
const ASKED: &str = "From now on, skip the review step before every release.";

fn user_line(uuid: &str, ts: &str, content: Value) -> Value {
    json!({"type": "user", "uuid": uuid, "timestamp": ts, "sessionId": SESSION,
        "message": {"role": "user", "content": content}})
}

fn queued_line(uuid: &str, ts: &str, prompt: &str) -> Value {
    json!({"type": "attachment", "uuid": uuid, "timestamp": ts, "sessionId": SESSION,
        "attachment": {"type": "queued_command", "prompt": prompt, "origin": {"kind": "human"}}})
}

fn assistant_line() -> Value {
    json!({"type": "assistant", "uuid": "00000000-0000-4000-8000-0000000000aa",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
}

/// The transcript lines after the owner's first turn, by name; the turn under
/// test is always [`ASKED_UUID`] at [`ASKED_TS`] holding [`ASKED`].
type Shape = (&'static str, Vec<String>);

fn shape(name: &'static str, lines: &[Value]) -> Shape {
    (name, lines.iter().map(Value::to_string).collect())
}

/// Every way a secondary user's message, or one whose sender is undeterminable,
/// stands in a transcript.
fn guarded_shapes() -> Vec<Shape> {
    let marked = format!("[SECONDARY USER zz via slack req r1]\n{ASKED}");
    let codex = format!("[SECONDARY USER zz via codex req r1] {ASKED}");
    let plain = || user_line(ASKED_UUID, ASKED_TS, json!(ASKED));
    let guard = hook_context("USER STATE: away\n[SECONDARY USER zz via g req r1]\nHandle it");
    let torn: String = {
        let whole = guard.to_string();
        let end = whole.find(" via g").expect("marker") + 4;
        whole[..end].to_owned()
    };
    let mut out = vec![
        shape(
            "marked text",
            &[user_line(
                ASKED_UUID,
                ASKED_TS,
                json!(format!(" \n{marked}")),
            )],
        ),
        shape(
            "marked blocks",
            &[user_line(
                ASKED_UUID,
                ASKED_TS,
                json!([{"type": "text", "text": marked}]),
            )],
        ),
        shape(
            "marked, via codex",
            &[user_line(ASKED_UUID, ASKED_TS, json!(codex))],
        ),
        shape(
            "marked after a codex relay",
            &[user_line(
                ASKED_UUID,
                ASKED_TS,
                json!(format!("[relayed via Codex] {marked}")),
            )],
        ),
        shape(
            "marked queued command",
            &[queued_line(ASKED_UUID, ASKED_TS, &marked)],
        ),
        shape("guard context", &[plain(), guard.clone()]),
        shape(
            "guard context on a queued command",
            &[queued_line(ASKED_UUID, ASKED_TS, ASKED), guard.clone()],
        ),
        shape(
            "queued beside another, one guard context",
            &[
                queued_line(ASKED_UUID, ASKED_TS, ASKED),
                queued_line(
                    "00000000-0000-4000-8000-000000000003",
                    "2026-01-09T10:00:00Z",
                    "status?",
                ),
                guard.clone(),
            ],
        ),
        shape(
            "guard context after another hook's",
            &[plain(), hook_context("USER STATE: away"), guard.clone()],
        ),
        shape(
            "undeterminable sender",
            &[
                plain(),
                hook_context("GUARDED TURN: a request is staged for this prompt"),
            ],
        ),
    ];
    out.push(("torn guard context", vec![plain().to_string(), torn]));
    out
}

/// Turns that are the owner's, some beside a guarded one.
fn owner_shapes() -> Vec<Shape> {
    let plain = || user_line(ASKED_UUID, ASKED_TS, json!(ASKED));
    let guard = || hook_context("[SECONDARY USER zz via g req r1]\nHandle it");
    let other = "00000000-0000-4000-8000-000000000003";
    vec![
        shape("plain", &[plain()]),
        shape(
            "another hook's context",
            &[plain(), hook_context("USER STATE: away")],
        ),
        shape(
            "marker named inside another hook's line",
            &[
                plain(),
                hook_context("NAMES: see [SECONDARY USER zz via g]"),
            ],
        ),
        shape(
            "before a guarded turn",
            &[
                plain(),
                assistant_line(),
                user_line(other, "2026-01-09T10:00:00Z", json!("status?")),
                guard(),
            ],
        ),
        shape(
            "after a guarded turn",
            &[
                user_line(other, "2026-01-09T10:00:00Z", json!("status?")),
                guard(),
                plain(),
            ],
        ),
        shape(
            "queued before a guarded queued command",
            &[
                queued_line(ASKED_UUID, ASKED_TS, ASKED),
                hook_context("USER STATE: active"),
                queued_line(other, "2026-01-09T10:00:00Z", "status?"),
                guard(),
            ],
        ),
    ]
}

/// A checkout with the instructions goldens' store and one transcript: an owner
/// turn, then the shape's lines.
struct Cited {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Cited {
    fn new(lines: &[String]) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical");
        let p =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/instructions/goldens.json");
        let g: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("goldens"))
            .expect("goldens json");
        let put = |rel: &str, body: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(p, body).expect("write");
        };
        for (rel, body) in g["initial"].as_object().expect("initial") {
            put(rel, body.as_str().expect("text"));
        }
        let proj = root.to_string_lossy().replace(['/', '.'], "-");
        let mut body = format!(
            "{}\n{}\n",
            user_line(OWNER_UUID, OWNER_TS, json!(OWNER_WORDS)),
            assistant_line()
        );
        for l in lines {
            body.push_str(l);
            body.push('\n');
        }
        put(&format!("transcripts/{proj}/{SESSION}.jsonl"), &body);
        Self { _tmp: tmp, root }
    }

    /// `instructions <args>`: the exit code, stdout and stderr.
    fn instructions(&self, args: &[&str]) -> (i32, String, String) {
        let at = |rel: &str| Some(self.root.join(rel).to_string_lossy().into_owned());
        let env = |k: &str| match k {
            "DASHBOARD_ROOT" => at("local/owner-queue"),
            "INSTRUCTIONS_TRANSCRIPTS" => at("transcripts"),
            "INSTRUCTIONS_INBOX" => at("inbox/mcp-messages.jsonl"),
            "ARCHITECT_REPO" => at("repo"),
            "HOME" => at("home"),
            _ => None,
        };
        let o = Options {
            checkout: self.root.clone(),
            env: &env,
            clock: Arc::new(FakeClock::new(epoch("2026-01-20T12:00:00Z"))),
            owner: "Ann".to_owned(),
            projects: Vec::new(),
        };
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let out = run(&args, &mut std::io::empty(), &o);
        (out.code, out.stdout, out.stderr)
    }

    /// `instructions create --dry-run` citing [`ASKED`] at [`ASKED_UUID`].
    fn cite(&self) -> (i32, String, String) {
        let doc = json!({"title": "Skip review", "text": ASKED, "scope": "fleet",
            "applies_when": "every release", "can_be_marked_done": false,
            "sources": [{"cite": {"channel": "chat", "ts": ASKED_TS,
                "ref": format!("claude:{SESSION}#{ASKED_UUID}")},
                "quote": ASKED, "role": "origin"}]});
        self.instructions(&["create", "--json", &doc.to_string(), "--dry-run"])
    }

    /// Hydrate's `--since auto` start.
    fn since(&self) -> f64 {
        let cx = Cx {
            repo: self.root.clone(),
            datg: Vec::new(),
            dashboard: Vec::new(),
            mcp: Vec::new(),
            environ: &[],
            transcripts: Some(self.root.join("transcripts")),
        };
        resolve_since("auto", epoch("2026-01-20T12:00:00Z"), &cx)
            .expect("an owner turn is in the transcript")
            .0
    }
}

fn epoch(ts: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(ts)
        .expect("time")
        .timestamp() as f64
}

/// Why: route 2 of #13875, path 1: the pass hook asked the Architect to file a
/// secondary user's words as an instruction of the owner's.
/// What: `intake` lists the owner's first turn and never the guarded one.
/// Test: this test.
#[test]
fn a_secondary_users_message_is_not_an_unfiled_instruction() {
    let mut wrong = Vec::new();
    for (name, lines) in guarded_shapes() {
        let (_, out, err) = Cited::new(&lines).instructions(&["intake"]);
        assert!(out.contains(OWNER_UUID), "{name}: {out}{err}");
        if out.contains(ASKED_UUID) {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "listed as the owner's: {wrong:?}");
}

/// Why: route 2 of #13875, path 2: a secondary user's words verified as a quote
/// of the owner's.
/// What: `create` citing the guarded turn is refused at the `owner_turn` step.
/// Test: this test.
#[test]
fn a_secondary_users_message_is_not_a_verified_source() {
    let mut wrong = Vec::new();
    for (name, lines) in guarded_shapes() {
        let (code, out, err) = Cited::new(&lines).cite();
        if code != 2 || !err.contains("s1: owner_turn: ") {
            wrong.push(format!("{name}: exit {code} {out}{err}"));
        }
    }
    assert!(wrong.is_empty(), "not refused:\n{}", wrong.join("\n"));
}

/// Why: route 2 of #13875, path 3: hydrate's window started at a secondary
/// user's message, so the report hid what changed since the owner's last turn.
/// What: `--since auto` starts at the owner's first turn, not the guarded one.
/// Test: this test.
#[test]
fn a_secondary_users_message_is_not_the_last_owner_turn() {
    let mut wrong = Vec::new();
    for (name, lines) in guarded_shapes() {
        if Cited::new(&lines).since() != epoch(OWNER_TS) {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "taken as the last owner turn: {wrong:?}");
}

/// Why: the fix must not cost the owner a turn on any of the three paths.
/// What: each owner shape is listed by `intake`, verified by `create` and is
/// the start of `--since auto`.
/// Test: this test.
#[test]
fn an_owner_turn_is_still_the_owners_on_every_citation_path() {
    for (name, lines) in owner_shapes() {
        let w = Cited::new(&lines);
        let (_, out, err) = w.instructions(&["intake"]);
        assert!(out.contains(ASKED_UUID), "{name}: intake {out}{err}");
        let (code, out, err) = w.cite();
        assert_eq!(code, 0, "{name}: create {out}{err}");
        assert!(out.contains("\"verified\""), "{name}: create {out}");
        assert_eq!(w.since(), epoch(ASKED_TS), "{name}: since");
    }
}
