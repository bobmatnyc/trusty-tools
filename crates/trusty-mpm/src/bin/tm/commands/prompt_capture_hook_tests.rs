//! Tests for [`super::capture`]: `tm hook --capture-prompt` against a fake
//! trusty-memory socket (#9389).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::TimeZone as _;
use serde_json::json;
use trusty_common::uds::server::{RpcError, RpcFallback, RpcRouter, RpcServeOptions, serve_until};
use trusty_mpm::core::prompt_capture::{PROMPT_PALACE, PROMPT_ROOM, count_outcomes};

use super::*;

/// A secret-shaped value the refused arm must never log. Built from parts so
/// the whole key never appears in the source (push protection).
const SECRET: &str = concat!(
    "sk-",
    "ant-",
    "api03-",
    "Zq7Xb2Lm9Pw4Rt6Yv8Nc1Hd3Kf5Js0Ga2Qe4Ui6Oo8Bb"
);

/// The refusal text trusty-memory's secret gate answers (`FilterReject::PotentialSecret`).
const GATE_MESSAGE: &str = "memory_remember: Content rejected: contains a likely \
     secret/credential token at byte offset 120 (rule: api-key). Remove or redact the secret \
     before storing; git commit SHAs are allowed and will not trigger this.";

/// How the fake daemon answers `memory_remember`.
#[derive(Clone, Copy)]
enum Answer {
    Store,
    SecretGate,
    Reject,
}

/// Every `memory_remember` the fake was sent, and the ones it stored.
#[derive(Default)]
struct Seen {
    calls: Vec<Value>,
    stored: Vec<Value>,
}

struct Fake {
    answer: Answer,
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl RpcFallback for Fake {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        assert_eq!(method, REMEMBER_METHOD);
        let mut seen = self.seen.lock().expect("seen");
        seen.calls.push(params.clone());
        match self.answer {
            Answer::Store => {
                seen.stored.push(params);
                Ok(json!({ "status": "stored", "drawer_id": "d1", "palace": PROMPT_PALACE }))
            }
            Answer::SecretGate => Err(RpcError::new(-32603, GATE_MESSAGE)),
            Answer::Reject => Err(RpcError::internal("memory_remember: palace write rejected")),
        }
    }
}

/// A fake daemon on a socket in `dir`, serving until the guard drops.
async fn fake(
    dir: &Path,
    answer: Answer,
) -> (PathBuf, Arc<Mutex<Seen>>, tokio::sync::oneshot::Sender<()>) {
    let socket = dir.join("memory.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind the fake socket");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let router = Arc::new(RpcRouter::new().fallback(Fake {
        answer,
        seen: Arc::clone(&seen),
    }));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = rx.await;
        })
        .await;
    });
    (socket, seen, tx)
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, 9, 30, 0)
        .single()
        .expect("a valid instant")
}

/// One hook run's environment, root and socket.
struct Run {
    vars: HashMap<String, OsString>,
    config: MpmConfig,
    root: PathBuf,
    socket: Result<PathBuf, String>,
    timeout: Duration,
}

impl Run {
    fn new(root: &Path, project: &Path, socket: Result<PathBuf, String>) -> Self {
        let mut vars = HashMap::new();
        vars.insert(
            "CLAUDE_PROJECT_DIR".to_string(),
            project.as_os_str().to_owned(),
        );
        vars.insert("TM_SESSION_NAME".to_string(), OsString::from("tt-pm"));
        Self {
            vars,
            config: MpmConfig::default(),
            root: root.to_path_buf(),
            socket,
            timeout: WRITE_TIMEOUT,
        }
    }

    fn var(mut self, name: &str, value: &str) -> Self {
        self.vars.insert(name.to_string(), OsString::from(value));
        self
    }

    /// Run [`capture`]; return the outcome and the log.
    async fn go(&self, payload: Option<Value>) -> (Outcome, String) {
        let env = |name: &str| self.vars.get(name).cloned();
        let config = || self.config.clone();
        let tmux = || Some("tt-tmux".to_string());
        let c = Capture {
            env: &env,
            config: &config,
            tmux: &tmux,
            root: Some(self.root.clone()),
            socket: self.socket.clone(),
            timeout: self.timeout,
            now: now(),
        };
        let mut log = Vec::new();
        let outcome = capture(&c, payload.map(|p| p.to_string()), &mut log).await;
        (outcome, String::from_utf8(log).expect("utf-8 log"))
    }
}

fn payload(prompt: &str, transcript: Option<&Path>) -> Value {
    let mut p = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-9389",
        "prompt": prompt,
    });
    if let Some(t) = transcript {
        p["transcript_path"] = json!(t.display().to_string());
    }
    p
}

/// A transcript whose last assistant message asks `question`.
fn transcript_asking(dir: &Path, question: &str) -> PathBuf {
    let path = dir.join("t.jsonl");
    let line = json!({ "type": "assistant", "message": { "role": "assistant",
        "content": [{ "type": "text", "text": format!("Done.\n\n{question}") }] } });
    std::fs::write(&path, format!("{line}\n")).expect("write transcript");
    path
}

#[tokio::test]
async fn a_human_prompt_is_stored_with_room_metadata_and_expiry() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let transcript = transcript_asking(dir.path(), "Merge now or wait?");
    let run = Run::new(dir.path(), Path::new("/repos/trusty-tools"), Ok(socket));
    let (outcome, log) = run
        .go(Some(payload("merge now, please", Some(&transcript))))
        .await;
    assert_eq!(outcome, Outcome::Stored, "{log}");
    assert_eq!(log, "");
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.stored.len(), 1);
    let params = &seen.stored[0];
    assert_eq!(params["palace"], PROMPT_PALACE);
    assert_eq!(params["room"], PROMPT_ROOM);
    assert_eq!(params["expires_at"], "2027-03-05T09:30:00Z");
    assert!(params.get("fact_key").is_none(), "{params}");
    let text = params["text"].as_str().expect("text");
    assert!(text.ends_with("\n---\nmerge now, please"), "{text}");
    for part in [
        "Project: /repos/trusty-tools.",
        "Session: tt-pm.",
        "Tmux: tt-tmux.",
        "At: 2026-12-05T09:30:00Z.",
        "Preceding question: Merge now or wait?",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(count_outcomes(dir.path(), Outcome::Stored), 1);
}

/// A short answer to a question is a real prompt and is stored.
#[tokio::test]
async fn a_short_answer_to_a_question_is_stored() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let transcript = transcript_asking(dir.path(), "Option 1 or 2?");
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let (outcome, _) = run.go(Some(payload("2", Some(&transcript)))).await;
    assert_eq!(outcome, Outcome::Stored);
    assert_eq!(seen.lock().expect("seen").stored.len(), 1);
}

/// An unclosed injected-looking tag is prose a human typed: stored (#9389
/// critic round).
#[tokio::test]
async fn a_prompt_with_an_unclosed_reminder_tag_is_stored() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let prompt = "<system-reminder> text is noisy, fix it";
    let (outcome, log) = run.go(Some(payload(prompt, None))).await;
    assert_eq!(outcome, Outcome::Stored, "{log}");
    let seen = seen.lock().expect("seen");
    let text = seen.stored[0]["text"].as_str().expect("text");
    assert!(text.ends_with(&format!("\n---\n{prompt}")), "{text}");
}

/// The transcript already holds the submitted prompt as its last line.
#[tokio::test]
async fn the_question_is_found_when_the_prompt_is_already_written() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let path = transcript_asking(dir.path(), "Merge now or wait?");
    let line = json!({ "type": "user", "message": { "role": "user", "content": "go" } });
    let mut body = std::fs::read_to_string(&path).expect("read");
    body.push_str(&format!("{line}\n"));
    std::fs::write(&path, body).expect("append prompt");
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let (outcome, _) = run.go(Some(payload("go", Some(&path)))).await;
    assert_eq!(outcome, Outcome::Stored, "a short answer to a question");
    let seen = seen.lock().expect("seen");
    let text = seen.stored[0]["text"].as_str().expect("text");
    assert!(
        text.contains("Preceding question: Merge now or wait?"),
        "{text}"
    );
}

/// A missing transcript is a pointer, not a failure.
#[tokio::test]
async fn a_missing_transcript_stores_a_pointer() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let gone = dir.path().join("gone.jsonl");
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let (outcome, _) = run
        .go(Some(payload("rebuild the index tonight", Some(&gone))))
        .await;
    assert_eq!(outcome, Outcome::Stored);
    let seen = seen.lock().expect("seen");
    let text = seen.stored[0]["text"].as_str().expect("text").to_string();
    assert!(
        text.contains(&format!(
            "Transcript pointer: session sess-9389 in {} at byte -",
            gone.display()
        )),
        "{text}"
    );
}

/// A project the user config allow-lists as the Architect, with the stamp.
fn architect(dir: &Path, run: Run) -> Run {
    std::fs::write(dir.join(".trusty-mpm.toml"), "profile = \"supervisor\"\n").expect("toml");
    let toml = format!("[supervisor]\nprojects = [{:?}]\n", dir);
    let mut run = run.var("TRUSTY_MPM_SESSION_PROFILE", "supervisor");
    run.config = toml::from_str(&toml).expect("config");
    run
}

#[tokio::test]
async fn each_skip_shape_stores_nothing() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Store).await;
    let statement = dir.path().join("s.jsonl");
    let line = json!({ "type": "assistant", "message": { "content": [
        { "type": "text", "text": "All done." }] } });
    std::fs::write(&statement, format!("{line}\n")).expect("transcript");
    let run = || Run::new(dir.path(), dir.path(), Ok(socket.clone()));
    let human = payload("fix the flaky test in tm hook", None);
    let mut agent = human.clone();
    agent["agent_id"] = json!("a-1");
    let mut stop = human.clone();
    stop["hook_event_name"] = json!("Stop");
    let shapes: Vec<(&str, Run, Option<Value>)> = vec![
        (
            "sub-agent env",
            run().var("CLAUDE_MPM_SUB_AGENT", "1"),
            Some(human.clone()),
        ),
        ("sub-agent payload", run(), Some(agent)),
        ("other event", run(), Some(stop)),
        ("no payload", run(), None),
        (
            "architect",
            architect(dir.path(), run()),
            Some(human.clone()),
        ),
        (
            "relay",
            run(),
            Some(payload("[Masa Architect 08:53Z] merge #12", None)),
        ),
        (
            "supervisor relay",
            run(),
            Some(payload("[supervisor 08:5xZ] go", None)),
        ),
        (
            "poll wake",
            run(),
            Some(payload("[poll 08:53Z] 3 new alerts -> /a", None)),
        ),
        (
            "cross-session",
            run(),
            Some(payload(
                "<cross-session-message from=\"pm\">\nhi\n</cross-session-message>",
                None,
            )),
        ),
        (
            "system reminder",
            run(),
            Some(payload("<system-reminder>\nctx\n</system-reminder>", None)),
        ),
        (
            "task notification",
            run(),
            Some(payload(
                "<task-notification>\n<task-id>x</task-id>\n</task-notification>",
                None,
            )),
        ),
        ("bare slash", run(), Some(payload("/clear", None))),
        ("short, no transcript", run(), Some(payload("ok", None))),
        (
            "short, no question",
            run(),
            Some(payload("go", Some(&statement))),
        ),
    ];
    let count = shapes.len();
    for (name, run, p) in shapes {
        let (outcome, log) = run.go(p).await;
        assert_eq!(outcome, Outcome::Skipped, "{name}");
        assert_eq!(log, "", "{name}");
    }
    assert!(
        seen.lock().expect("seen").calls.is_empty(),
        "a skip sent a write"
    );
    assert_eq!(count_outcomes(dir.path(), Outcome::Skipped), count);
    assert_eq!(count_outcomes(dir.path(), Outcome::Stored), 0);
}

#[tokio::test]
async fn a_secret_prompt_is_refused_counted_once_and_never_logged() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::SecretGate).await;
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let before = count_outcomes(dir.path(), Outcome::Refused);
    let prompt = format!("use this key for the deploy: {SECRET}");
    let (outcome, log) = run.go(Some(payload(&prompt, None))).await;
    assert_eq!(outcome, Outcome::Refused);
    assert_eq!(count_outcomes(dir.path(), Outcome::Refused), before + 1);
    assert_eq!(count_outcomes(dir.path(), Outcome::Stored), 0);
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.calls.len(), 1, "the gate saw the write");
    assert!(seen.stored.is_empty());
    assert!(log.contains("secret gate refused"), "{log}");
    assert!(!log.contains(SECRET), "the log holds the secret: {log}");
    assert!(
        !log.contains("Zq7Xb2"),
        "the log holds part of the secret: {log}"
    );
    let ledger = std::fs::read_to_string(capture_core::ledger_path(dir.path())).expect("ledger");
    assert!(!ledger.contains("Zq7Xb2"), "{ledger}");
}

/// The daemon answers the write with an error: counted, logged, exit path `Ok`.
#[tokio::test]
async fn a_rejected_write_is_counted_and_logged() {
    let dir = tempfile::tempdir().expect("dir");
    let (socket, seen, _guard) = fake(dir.path(), Answer::Reject).await;
    let run = Run::new(dir.path(), dir.path(), Ok(socket));
    let (outcome, log) = run
        .go(Some(payload("rebuild the index tonight", None)))
        .await;
    assert_eq!(outcome, Outcome::Failed);
    assert_eq!(count_outcomes(dir.path(), Outcome::Failed), 1);
    assert!(seen.lock().expect("seen").stored.is_empty());
    assert!(log.contains("palace write failed (rejected)"), "{log}");
    assert!(log.contains("palace write rejected"), "{log}");
}

/// No daemon: a missing socket file, and a socket that cannot be resolved.
#[tokio::test]
async fn a_missing_socket_is_counted_and_logged() {
    let dir = tempfile::tempdir().expect("dir");
    let gone = dir.path().join("gone.sock");
    let run = Run::new(dir.path(), dir.path(), Ok(gone.clone()));
    let (outcome, log) = run
        .go(Some(payload("rebuild the index tonight", None)))
        .await;
    assert_eq!(outcome, Outcome::Failed);
    assert!(log.contains("palace write failed (unreachable)"), "{log}");
    assert!(log.contains(&gone.display().to_string()), "{log}");
    let run = Run::new(dir.path(), dir.path(), Err("no home".into()));
    let (outcome, log) = run
        .go(Some(payload("rebuild the index tonight", None)))
        .await;
    assert_eq!(outcome, Outcome::Failed);
    assert!(
        log.contains("palace write failed (socket_unresolved)"),
        "{log}"
    );
    assert_eq!(count_outcomes(dir.path(), Outcome::Failed), 2);
}

/// A daemon that accepts and never answers is cut off at the bound.
#[tokio::test]
async fn a_hung_daemon_is_cut_off_at_the_bound() {
    let dir = tempfile::tempdir().expect("dir");
    let socket = dir.path().join("hung.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let mut run = Run::new(dir.path(), dir.path(), Ok(socket));
    run.timeout = Duration::from_millis(200);
    let started = std::time::Instant::now();
    let (outcome, log) = run
        .go(Some(payload("rebuild the index tonight", None)))
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(outcome, Outcome::Failed);
    assert!(log.contains("palace write failed"), "{log}");
    assert_eq!(count_outcomes(dir.path(), Outcome::Failed), 1);
}

#[test]
fn cli_parses_hook_capture_prompt() {
    use clap::Parser as _;
    let cli = crate::cli::Cli::try_parse_from(["tm", "hook", "--capture-prompt"]).expect("parse");
    assert!(matches!(
        cli.command,
        Some(crate::cli::Command::Hook {
            capture_prompt: true,
            turn_task: false,
            ..
        })
    ));
}
