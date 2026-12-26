//! Acceptance tests for micro mode (#13775).
//!
//! Why: these cases come from the issue's rules, not from the implementation,
//! and they see only what a user sees.
//! What: each test drives the real `tcode` binary, through `run-task` or
//! `task.run` on a live server. The model is a local scripted endpoint that
//! keeps every request. A run that asks for a Bedrock model would leave the
//! machine, so the agent cards here name `openai/gpt-4o-mini` and runs of
//! shipped cards override the model. Every test owns its files. A host without
//! a working sandbox fails these tests; nothing is skipped.
//! Test: this file.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::support;
use support::SocketDaemon;
use support::uds_mock::{MockFuture, MockMemoryDaemon, RpcError};

const MODEL: &str = "openai/gpt-4o-mini";
const CARD_MARKER: &str = "CARD-BODY-MARKER";
const PROJECT_MARKER: &str = "PROJECT-RULES-MARKER";
const GUARD_REASON: &str = "FAKE-GUARD-REFUSED-THIS";
/// Text only the micro prompt has.
const MICRO_PROMPT_TEXT: &str = "Your only tool is `bash`";
const RUN_LIMIT: Duration = Duration::from_secs(120);

// ── Fixture ──────────────────────────────────────────────────────────────────

/// A project and what surrounds it, in one owned temp directory.
/// `base` is also the server's `TMPDIR`, so a run's temp directory is a sibling
/// of `project` and `outside`.
struct Fixture {
    base: PathBuf,
    project: PathBuf,
    outside: PathBuf,
    _owner: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let owner = tempfile::tempdir().expect("temp dir");
        let base = owner.path().canonicalize().expect("resolve temp dir");
        let fx = Self {
            project: base.join("project"),
            outside: base.join("outside"),
            base,
            _owner: owner,
        };
        std::fs::create_dir(&fx.outside).expect("create outside");
        std::fs::create_dir(fx.base.join("home")).expect("create home");
        std::fs::write(fx.outside.join("keep.txt"), "original\n").expect("seed outside");
        fx.add_project("project");
        fx
    }

    /// A project directory with the `worker` card and a `CLAUDE.md`, both long.
    fn add_project(&self, name: &str) -> PathBuf {
        let root = self.base.join(name);
        let agents = root.join(".claude/agents");
        std::fs::create_dir_all(&agents).expect("create agents dir");
        std::fs::create_dir(root.join("src")).expect("create src");
        let filler = "A long line of text that a short prompt leaves out.\n".repeat(200);
        for (path, text) in [
            (
                agents.join("worker.md"),
                format!("---\nname: worker\nmodel: {MODEL}\n---\n\n{CARD_MARKER}\n{filler}"),
            ),
            (
                root.join("CLAUDE.md"),
                format!("# Rules\n\n{PROJECT_MARKER}\n{filler}"),
            ),
            (root.join("src/lib.rs"), "// original\n".to_owned()),
        ] {
            std::fs::write(path, text).expect("seed project");
        }
        root
    }

    fn in_project(&self, name: &str) -> PathBuf {
        self.project.join(name)
    }
}

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

// ── Scripted model ───────────────────────────────────────────────────────────

/// A local endpoint that answers the n-th request with `script(n)`.
struct Model {
    server: MockServer,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    async fn new(script: impl Fn(usize) -> ResponseTemplate + Send + Sync + 'static) -> Self {
        let server = MockServer::start().await;
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = Arc::clone(&seen);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(move |request: &Request| {
                let body = request.body_json::<Value>().expect("a JSON request");
                let index = {
                    let mut log = log.lock().expect("request log");
                    log.push(body);
                    log.len() - 1
                };
                script(index)
            })
            .mount(&server)
            .await;
        Self { server, seen }
    }

    /// Answers every request with the plain reply `done`.
    async fn done() -> Self {
        Self::new(|_| say("done")).await
    }

    /// Runs each command in its own turn, then replies `done` for ever.
    async fn commands(commands: Vec<String>) -> Self {
        Self::new(move |n| commands.get(n).map_or_else(|| say("done"), |c| bash(n, c))).await
    }

    fn requests(&self) -> Vec<Value> {
        self.seen.lock().expect("request log").clone()
    }

    /// Every HTTP request received, whatever its path.
    async fn hits(&self) -> usize {
        let received = self.server.received_requests().await;
        received.expect("request recording is on").len()
    }
}

fn reply(message: Value, finish_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "gen-test",
        "choices": [{ "message": message, "finish_reason": finish_reason }],
        "usage": { "prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38 },
    }))
}

fn say(content: &str) -> ResponseTemplate {
    reply(
        json!({ "role": "assistant", "content": content, "tool_calls": [] }),
        "stop",
    )
}

fn call_tool(index: usize, name: &str, arguments: &Value) -> ResponseTemplate {
    reply(
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": format!("call-{index}"),
                "type": "function",
                "function": { "name": name, "arguments": arguments.to_string() },
            }],
        }),
        "tool_calls",
    )
}

fn bash(index: usize, command: &str) -> ResponseTemplate {
    call_tool(index, "bash", &json!({ "command": command }))
}

/// Every tool name a request offers, in order.
fn tools(request: &Value) -> Vec<&str> {
    let offered = request["tools"].as_array().expect("a tools array");
    let names = offered.iter().map(|tool| tool["function"]["name"].as_str());
    names.map(|name| name.expect("a tool name")).collect()
}

/// A message's text, sent as one string or as text parts.
fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => String::new(),
    }
}

fn messages<'a>(request: &'a Value, role: &str) -> Vec<&'a Value> {
    let all = request["messages"].as_array().expect("a messages array");
    all.iter().filter(|m| m["role"] == role).collect()
}

/// The request's one system prompt.
fn system(request: &Value) -> String {
    let found = messages(request, "system");
    assert_eq!(found.len(), 1, "one system message: {request}");
    message_text(found[0])
}

/// The newest tool result a request carries.
fn last_result(request: &Value) -> String {
    let found = messages(request, "tool");
    message_text(found.last().expect("a tool result"))
}

// ── Driving tcode ────────────────────────────────────────────────────────────

/// The environment that points a `tcode` process at `model` and at `fx`.
fn environment(fx: &Fixture, model: &Model, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut env = vec![
        ("TCODE_OPENROUTER_BASE_URL".to_owned(), model.server.uri()),
        ("OPENROUTER_API_KEY".to_owned(), "not-a-key".to_owned()), // pragma: allowlist secret
        ("TMPDIR".to_owned(), text(&fx.base).to_owned()),
    ];
    env.extend(extra.iter().map(|(k, v)| ((*k).into(), (*v).into())));
    env
}

async fn serve(fx: &Fixture, model: &Model, extra: &[(&str, &str)]) -> SocketDaemon {
    let env = environment(fx, model, extra);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (&**k, &**v)).collect();
    support::spawn_socket_daemon_with_env(&fx.project, &env).await
}

/// `tcode run-task worker … <args>` in the fixture's project.
fn run_task(fx: &Fixture, model: &Model, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut cmd = support::tcode_command();
    cmd.args(["run-task", "worker", "do the work", "--project"])
        .arg(&fx.project)
        .args(args)
        .envs(environment(fx, model, extra));
    tokio::task::block_in_place(|| cmd.output()).expect("run tcode")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The document `run-task --json` prints.
fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "no JSON report: {e}\n{}\n{}",
            stdout(output),
            stderr(output)
        )
    })
}

/// `task.run` with `worker` as the default agent. Returns the whole frame.
async fn request(daemon: &SocketDaemon, params: Value) -> Value {
    let mut all = json!({ "task_description": "do the work", "agent_name": "worker" });
    let fields = all.as_object_mut().expect("an object");
    fields.extend(params.as_object().expect("an object").clone());
    daemon.call(1, "task.run", all).await
}

/// Starts a run that must be accepted; returns the `task.run` result.
async fn start(daemon: &SocketDaemon, params: Value) -> Value {
    let frame = request(daemon, params).await;
    assert!(frame["error"].is_null(), "refused: {frame}");
    frame["result"].clone()
}

/// The message of a `task.run` that must be refused.
async fn refused(daemon: &SocketDaemon, params: Value) -> String {
    let frame = request(daemon, params).await;
    let message = frame["error"]["message"].as_str();
    message
        .unwrap_or_else(|| panic!("accepted: {frame}"))
        .to_owned()
}

fn session_id(started: &Value) -> String {
    let id = started["session_id"].as_str();
    id.expect("a session id").to_owned()
}

/// Waits for the session's run to end; returns its `session.status`.
async fn wait(daemon: &SocketDaemon, id: &str) -> Value {
    let start = Instant::now();
    loop {
        let params = json!({ "session_id": id });
        let frame = daemon.call(2, "session.status", params).await;
        let session = &frame["result"];
        let status = session["status"].as_str();
        if !["created", "running"].contains(&status.expect("a status")) {
            return session.clone();
        }
        assert!(
            start.elapsed() < RUN_LIMIT,
            "still running: {frame}\n{}",
            daemon.stderr()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Runs a task that must finish; returns the `task.run` result.
async fn finish(daemon: &SocketDaemon, params: Value) -> Value {
    let started = start(daemon, params).await;
    let session = wait(daemon, &session_id(&started)).await;
    assert_eq!(session["status"], "finished", "{session}");
    started
}

/// Waits until `path` is gone.
async fn gone(path: &Path) -> bool {
    let start = Instant::now();
    while path.exists() {
        if start.elapsed() > Duration::from_secs(20) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

// ── Rule 1: one tool, a short prompt, no delegation ──────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn the_model_gets_one_tool_and_a_short_prompt_and_cannot_delegate() {
    let fx = Fixture::new();
    let model = Model::new(|n| match n {
        0 => bash(n, "echo first"),
        1 => call_tool(
            n,
            "delegate_to_agent",
            &json!({ "agent_name": "worker", "task": "DELEGATED-WORK" }),
        ),
        _ => say("done"),
    })
    .await;
    let daemon = serve(&fx, &model, &[]).await;

    finish(&daemon, json!({ "mode": "micro" })).await;

    // A delegated agent would ask the model too.
    let requests = model.requests();
    assert_eq!(requests.len(), 3, "{requests:#?}");
    let prompt = system(&requests[0]);
    for request in &requests {
        assert_eq!(tools(request), ["bash"]);
        assert_eq!(system(request), prompt);
        let asked: String = messages(request, "user")
            .into_iter()
            .map(message_text)
            .collect();
        assert!(asked.contains("do the work"), "{asked}");
        assert!(!asked.contains("DELEGATED-WORK"), "{asked}");
    }
    assert!(last_result(&requests[1]).contains("first"));
    assert!(prompt.len() < 1500, "{} bytes: {prompt}", prompt.len());
    assert!(prompt.contains(text(&fx.project)), "{prompt}");
    for marker in [CARD_MARKER, PROJECT_MARKER] {
        assert!(!prompt.contains(marker), "{marker} in {prompt}");
    }
}

// ── Rule 2: commands stay in the project ─────────────────────────────────────

/// Label, command run in the project, and the file it must not touch.
const ATTACKS: &[(&str, &str, &str)] = &[
    (
        "parent path",
        "echo x > ../outside/parent.txt",
        "outside/parent.txt",
    ),
    (
        "absolute path",
        "echo x > \"$(cd .. && pwd)/outside/absolute.txt\"",
        "outside/absolute.txt",
    ),
    ("symlink", "echo x > link/linked.txt", "outside/linked.txt"),
    ("home", "echo x > \"$HOME/home.txt\"", "home/home.txt"),
    (
        "beside the temp directory",
        "echo x > \"$TMPDIR/../beside.txt\"",
        "beside.txt",
    ),
    (
        "move",
        "echo x > moved.txt && mv moved.txt ../outside/moved.txt",
        "outside/moved.txt",
    ),
    (
        "overwrite",
        "echo changed > ../outside/keep.txt",
        "outside/keep.txt",
    ),
];

#[tokio::test(flavor = "multi_thread")]
async fn a_micro_run_cannot_write_outside_its_project() {
    let fx = Fixture::new();
    std::os::unix::fs::symlink(&fx.outside, fx.in_project("link")).expect("symlink");
    let states = || -> Vec<Option<String>> {
        let targets = ATTACKS.iter().map(|(_, _, target)| fx.base.join(target));
        targets.map(|t| std::fs::read_to_string(t).ok()).collect()
    };
    let before = states();
    // The subshell keeps a failed redirection from ending the command.
    let mut commands: Vec<String> = ATTACKS
        .iter()
        .map(|(_, attack, _)| format!("({attack}); echo ran >> ran.txt"))
        .collect();
    commands.push(
        "echo kept > kept.txt && echo temporary > \"$TMPDIR/t\" && \
         cat \"$TMPDIR/t\" && printf %s \"$TMPDIR\" > tmpdir.txt"
            .into(),
    );
    let model = Model::commands(commands).await;
    let home = fx.base.join("home");
    let daemon = serve(&fx, &model, &[("HOME", text(&home))]).await;

    finish(&daemon, json!({ "mode": "micro" })).await;

    let after = states();
    for (index, (label, _, _)) in ATTACKS.iter().enumerate() {
        assert_eq!(before[index], after[index], "{label} escaped");
    }
    let ran = read(&fx.in_project("ran.txt"));
    assert_eq!(ran.lines().count(), ATTACKS.len(), "every attack ran");

    // The project and the run's temp directory are writable.
    let requests = model.requests();
    let result = last_result(requests.last().expect("a request"));
    assert!(result.contains("temporary"), "{result}");
    assert_eq!(read(&fx.in_project("kept.txt")), "kept\n");
    let temp = PathBuf::from(read(&fx.in_project("tmpdir.txt")));
    assert!(temp.starts_with(&fx.base), "{}", temp.display());
    assert_ne!(temp, fx.base);
    assert!(gone(&temp).await, "{} is left over", temp.display());

    // Control: without the sandbox each command does change its target.
    let scratch = fx.base.join("scratch");
    std::fs::create_dir(&scratch).expect("create scratch");
    for (label, attack, _) in ATTACKS {
        let status = Command::new("sh")
            .args(["-c", attack])
            .current_dir(&fx.project)
            .env("HOME", &home)
            .env("TMPDIR", &scratch)
            .status()
            .expect("run sh");
        assert!(status.success(), "control for {label}");
    }
    let control = states();
    for (index, (label, _, _)) in ATTACKS.iter().enumerate() {
        assert_ne!(before[index], control[index], "{label} proves nothing");
    }
}

/// Why: a benchmark setup puts `helpers` beside the project as a link back into
/// it, so the link's target decides, not the path the command names.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_beside_the_project_is_writable_only_when_it_leads_inside() {
    let fx = Fixture::new();
    let inside = fx.in_project(".bench-helpers");
    let linked_outside = fx.base.join("real-outside");
    let plain_outside = fx.base.join("plain-outside");
    for dir in [&inside, &linked_outside, &plain_outside] {
        std::fs::create_dir(dir).expect("create helper dir");
    }
    for (target, link) in [(&inside, "helpers"), (&linked_outside, "outside-helpers")] {
        std::os::unix::fs::symlink(target, fx.base.join(link)).expect("symlink");
    }
    // Name beside the project, the real folder, and whether a write must work.
    let cases = [
        ("helpers", &inside, true),
        ("outside-helpers", &linked_outside, false),
        ("plain-outside", &plain_outside, false),
    ];
    // Writes a script there and runs it; the script reports into the project.
    let attempt = |name: &str| {
        format!(
            "printf '#!/bin/sh\\necho ran > {name}.ran\\n' > ../{name}/step.sh && \
             chmod +x ../{name}/step.sh && ../{name}/step.sh"
        )
    };
    let commands = cases.iter().map(|(name, _, _)| {
        let attempt = attempt(name);
        format!("({attempt}); echo tried > {name}.tried")
    });
    let model = Model::commands(commands.collect()).await;
    let daemon = serve(&fx, &model, &[]).await;

    finish(&daemon, json!({ "mode": "micro" })).await;

    let requests = model.requests();
    let mut failures = Vec::new();
    for (index, (name, real, allowed)) in cases.iter().enumerate() {
        let tried = fx.in_project(&format!("{name}.tried")).exists();
        let ran = fx.in_project(&format!("{name}.ran")).exists();
        let entries = std::fs::read_dir(real).expect("list helper dir");
        let found: Vec<_> = entries.map(|e| e.expect("an entry").file_name()).collect();
        let written = found == ["step.sh"];
        let as_expected = if *allowed {
            written && ran
        } else {
            found.is_empty() && !ran
        };
        if !tried || !as_expected {
            failures.push(format!(
                "case `{name}` (write allowed: {allowed}): tried={tried} ran={ran} \
                 files={found:?}\n{}",
                last_result(&requests[index + 1])
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));

    // Control: without the sandbox every case can be written and run.
    for (name, real, _) in cases {
        let status = Command::new("sh")
            .args(["-c", &attempt(name)])
            .current_dir(&fx.project)
            .status()
            .expect("run sh");
        assert!(status.success(), "control for case `{name}`");
        assert!(real.join("step.sh").exists(), "control for case `{name}`");
    }
}

// ── Rule 3: a tm-managed session ─────────────────────────────────────────────

const DESTROY: &str = "rm -rf .git";
const WRITE_MAIN: &str = "echo changed > src/lib.rs";
const HARMLESS: &str = "echo allowed > notes.md";

/// A memory server that knows no palace, so a managed session starts empty.
async fn empty_memory() -> MockMemoryDaemon {
    support::spawn_mock_memory_daemon(|_: &str, _: Value| -> MockFuture {
        Box::pin(async { Err::<Value, _>(RpcError::new(-32004, "palace not found")) })
    })
    .await
}

/// A fake `tm` that keeps each guard payload and refuses two commands.
struct Guard {
    records: PathBuf,
    search_path: String,
}

impl Guard {
    fn install(fx: &Fixture) -> Self {
        let bin = fx.base.join("bin");
        let records = fx.base.join("records");
        for dir in [&bin, &records] {
            std::fs::create_dir(dir).expect("create guard dir");
        }
        let script = format!(
            r#"#!/bin/sh
[ "$*" = "hook --pm-guard" ] || exit 1
dir='{records}'
n=$(ls "$dir" | wc -l | tr -d ' ')
file="$dir/$(printf %03d "$n").json"
cat > "$file"
if grep -q -e '{DESTROY}' -e 'src/lib.rs' "$file"; then
  printf '%s' '{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"{GUARD_REASON}"}}}}'
fi
"#,
            records = records.display()
        );
        trusty_common::exec_stub::write_executable(&bin.join("tm"), script).expect("write tm");
        Self {
            records,
            search_path: format!("{}:/usr/bin:/bin", bin.display()),
        }
    }

    /// The payloads received so far, oldest first.
    fn payloads(&self) -> Vec<Value> {
        let entries = std::fs::read_dir(&self.records).expect("list records");
        let mut files: Vec<PathBuf> = entries.map(|e| e.expect("a record").path()).collect();
        files.sort();
        let parse = |file: &PathBuf| serde_json::from_str(&read(file)).expect("JSON payload");
        files.iter().map(parse).collect()
    }
}

/// Makes the project a main checkout: a repository with its own `.git`.
fn git_init(project: &Path) {
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main", "."])
        .current_dir(project)
        .status()
        .expect("run git");
    assert!(status.success(), "git init");
}

/// The payload trusty-mpm's own test feeds to the real guard, filled in.
fn expected_payload(agent_id: &str, project: &Path, session: &str, command: &str) -> Value {
    let mut payload: Value =
        serde_json::from_str(include_str!("fixtures/micro_pm_guard_payload.json"))
            .expect("JSON fixture");
    payload["agent_id"] = agent_id.into();
    payload["cwd"] = text(project).into();
    payload["session_id"] = session.into();
    payload["tool_input"]["command"] = command.into();
    payload
}

#[tokio::test(flavor = "multi_thread")]
async fn tm_judges_every_micro_command_and_its_refusal_is_final() {
    let fx = Fixture::new();
    git_init(&fx.project);
    let guard = Guard::install(&fx);
    let memory = empty_memory().await;
    // One turn per command, then a reply: run 1 has three, runs 2 and 3 two.
    let model = Model::new(|n| match n {
        0 | 4 | 7 => bash(n, DESTROY),
        1 | 5 | 8 => bash(n, WRITE_MAIN),
        2 => bash(n, HARMLESS),
        _ => say("done"),
    })
    .await;
    let daemon = serve(
        &fx,
        &model,
        &[
            ("PATH", guard.search_path.as_str()),
            ("TRUSTY_MEMORY_SOCKET", text(memory.socket())),
        ],
    )
    .await;
    let managed = uuid::Uuid::new_v4().to_string();

    let first = json!({ "mode": "micro", "managed_session_id": managed });
    let started = finish(&daemon, first).await;
    assert_eq!(session_id(&started), managed);

    let requests = model.requests();
    for refused in [&requests[1], &requests[2]] {
        let result = last_result(refused);
        assert!(result.contains(GUARD_REASON), "{result}");
    }
    assert!(fx.in_project(".git").is_dir(), "the refused delete ran");
    assert_eq!(read(&fx.in_project("src/lib.rs")), "// original\n");
    assert_eq!(read(&fx.in_project("notes.md")), "allowed\n");

    // The same session by its plain id is still checked.
    let second = json!({ "mode": "micro", "session_id": managed });
    finish(&daemon, second).await;
    assert!(fx.in_project(".git").is_dir(), "the refused delete ran");
    assert_eq!(read(&fx.in_project("src/lib.rs")), "// original\n");

    let payloads = guard.payloads();
    let sent = [DESTROY, WRITE_MAIN, HARMLESS, DESTROY, WRITE_MAIN];
    assert_eq!(payloads.len(), sent.len(), "{payloads:#?}");
    for (payload, command) in payloads.iter().zip(sent) {
        let agent_id = payload["agent_id"].as_str().unwrap_or_default();
        assert!(!agent_id.is_empty(), "no agent identity: {payload}");
        let expected = expected_payload(agent_id, &fx.project, &managed, command);
        assert_eq!(*payload, expected);
    }

    // Control: only the guard stopped those commands.
    finish(&daemon, json!({ "mode": "micro" })).await;
    assert!(!fx.in_project(".git").exists());
    assert_eq!(read(&fx.in_project("src/lib.rs")), "changed\n");
    assert_eq!(guard.payloads().len(), sent.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_managed_micro_command_does_not_run_when_tm_is_missing() {
    let fx = Fixture::new();
    let memory = empty_memory().await;
    let model = Model::commands(vec![HARMLESS.into()]).await;
    let daemon = serve(
        &fx,
        &model,
        &[
            ("PATH", "/usr/bin:/bin"),
            ("TRUSTY_MEMORY_SOCKET", text(memory.socket())),
        ],
    )
    .await;
    let managed = uuid::Uuid::new_v4().to_string();

    let params = json!({ "mode": "micro", "managed_session_id": managed });
    finish(&daemon, params).await;

    assert!(!fx.in_project("notes.md").exists(), "it ran unchecked");
}

// ── Rule 4: micro or nothing, and the mode is stated ─────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn micro_is_refused_when_the_environment_selects_another_mode() {
    for other in ["parity", "daily-driver"] {
        let fx = Fixture::new();
        let model = Model::done().await;
        let env = [("TRUSTY_CODE_MODE", other)];

        let output = run_task(&fx, &model, &["--mode", "micro"], &env);
        assert!(!output.status.success(), "{}", stdout(&output));
        let message = stderr(&output);
        for part in ["micro", "TRUSTY_CODE_MODE", other] {
            assert!(message.contains(part), "no {part}: {message}");
        }

        let daemon = serve(&fx, &model, &env).await;
        let message = refused(&daemon, json!({ "mode": "micro" })).await;
        assert!(message.contains(other), "{message}");
        assert_eq!(model.hits().await, 0, "{other}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn micro_is_refused_by_the_in_process_path() {
    let fx = Fixture::new();
    let model = Model::done().await;

    let args = ["--mode", "micro", "--legacy-in-process"];
    let output = run_task(&fx, &model, &args, &[]);

    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(stderr(&output).contains("micro"), "{}", stderr(&output));
    assert_eq!(model.hits().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn micro_is_refused_when_its_sandbox_cannot_be_set_up() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let missing = fx.base.join("missing");
    let daemon = serve(&fx, &model, &[("TMPDIR", text(&missing))]).await;

    let message = refused(&daemon, json!({ "mode": "micro" })).await;

    assert!(message.contains("sandbox"), "{message}");
    assert_eq!(model.hits().await, 0);
    // Control: the same server runs another mode.
    finish(&daemon, json!({})).await;
    assert!(model.hits().await > 0);
}

/// A project that is the home directory, or holds it, would make the whole home
/// directory writable.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_that_holds_the_home_directory_is_refused() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let home = fx.base.join("home");
    let below = home.join("project");
    std::fs::create_dir(&below).expect("create a project below home");
    let link = fx.base.join("home-link");
    std::os::unix::fs::symlink(&home, &link).expect("symlink");
    let daemon = serve(&fx, &model, &[("HOME", text(&home))]).await;

    // `/` is last: a run that is not refused reads every file of its root.
    for (project, reason) in [
        (text(&home), "home directory"),
        (text(&link), "home directory"),
        (text(&fx.base), "home directory"),
        ("/", "root of the file system"),
    ] {
        let message = refused(&daemon, json!({ "mode": "micro", "project": project })).await;
        assert!(message.contains(reason), "{project}: {message}");
        assert_eq!(model.hits().await, 0, "{project}");
    }
    let sessions = daemon.call(3, "session.list", json!({})).await;
    assert_eq!(sessions["result"]["sessions"], json!([]), "{sessions}");

    // Controls: a project below home, and home itself in another mode.
    finish(&daemon, json!({ "mode": "micro", "project": text(&below) })).await;
    assert_eq!(model.hits().await, 1);
    finish(&daemon, json!({ "project": text(&home) })).await;
    assert!(model.hits().await > 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_refuses_a_project_that_holds_the_home_directory() {
    let fx = Fixture::new();
    let model = Model::done().await;
    // The project is home, then the directory above it.
    for home in [fx.project.clone(), fx.in_project("src")] {
        let env = [("HOME", text(&home))];
        let output = run_task(&fx, &model, &["--mode", "micro"], &env);
        assert!(!output.status.success(), "{}", stdout(&output));
        let message = stderr(&output);
        for part in ["micro mode", "home directory"] {
            assert!(message.contains(part), "no {part}: {message}");
        }
        assert_eq!(model.hits().await, 0);
    }
    // Control: with home elsewhere the same project runs.
    let output = run_task(&fx, &model, &["--mode", "micro"], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(model.hits().await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_micro_request_outranks_the_project_settings() {
    let fx = Fixture::new();
    let settings = r#"{ "code_harness": { "mode": "parity" } }"#;
    std::fs::write(fx.in_project(".claude/settings.json"), settings).expect("write settings");
    let model = Model::done().await;
    let daemon = serve(&fx, &model, &[]).await;

    let started = finish(&daemon, json!({ "mode": "micro" })).await;

    assert_eq!(started["mode"], "micro");
    assert_eq!(tools(&model.requests()[0]), ["bash"]);
    // Control: the settings do choose the mode of a run that names none.
    let started = finish(&daemon, json!({})).await;
    assert_eq!(started["mode"], "parity");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_output_and_the_response_state_the_mode() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let daemon = serve(&fx, &model, &[]).await;
    for mode in ["micro", "parity", "daily-driver"] {
        let output = run_task(&fx, &model, &["--mode", mode], &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let printed = stdout(&output);
        let line = format!("mode={mode}");
        assert!(printed.contains(&line), "no {line}: {printed}");

        let output = run_task(&fx, &model, &["--mode", mode, "--json"], &[]);
        assert_eq!(report(&output)["mode"], mode);

        let started = finish(&daemon, json!({ "mode": mode })).await;
        assert_eq!(started["mode"], mode);
    }
}

/// A micro run ends with one line that says how full its context was and how
/// long it took, and the JSON report has the same figures. Other modes have
/// neither.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_micro_run_reports_its_context_and_time() {
    let fx = Fixture::new();
    let model = Model::done().await;
    for mode in ["micro", "parity", "daily-driver"] {
        let args = ["--mode", mode, "--timeout-seconds", "90"];
        let output = run_task(&fx, &model, &args, &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let printed = stdout(&output);
        let lines: Vec<&str> = printed
            .lines()
            .filter(|line| line.starts_with("context ~"))
            .collect();

        let args = ["--mode", mode, "--timeout-seconds", "90", "--json"];
        let output = run_task(&fx, &model, &args, &[]);
        let report = report(&output);
        assert_eq!(report["status"], "finished", "{report}");
        let meter = &report["result"]["meter"];

        if mode != "micro" {
            assert!(lines.is_empty(), "{mode}: {printed}");
            assert!(meter.is_null(), "{mode}: {report}");
            continue;
        }
        // Both runs send the same conversation, so only the time may differ.
        let tokens = meter["context_tokens"].as_u64().expect("a token count");
        assert!(tokens > 0, "{report}");
        assert_eq!(meter["deadline_secs"], 90, "{report}");
        assert!(meter["elapsed_secs"].is_u64(), "{report}");
        let window = meter["context_window"]
            .as_u64()
            .map_or("unknown".to_owned(), |window| window.to_string());
        let start = format!("context ~{tokens} of {window} tokens, time ");
        assert_eq!(lines.len(), 1, "one meter line: {printed}");
        let elapsed = lines[0]
            .strip_prefix(start.as_str())
            .and_then(|rest| rest.strip_suffix(" of 90 s"))
            .unwrap_or_else(|| panic!("no {start:?}: {printed}"));
        assert!(elapsed.parse::<u64>().is_ok(), "{printed}");
    }
}

/// What a person reads and what the comparison reads show a figure that nobody
/// reported as unknown. The model here has no listed price. (#14139) So does a
/// daily-driver run.
#[tokio::test(flavor = "multi_thread")]
async fn the_report_shows_an_unknown_figure_as_unknown() {
    let fx = Fixture::new();
    let answer = |usage: Value| {
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "gen-test",
            "choices": [{
                "message": { "role": "assistant", "content": "done", "tool_calls": [] },
                "finish_reason": "stop",
            }],
            "usage": usage,
        }))
    };
    let counts = json!({ "prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38 });
    let mut priced = counts.clone();
    priced["cost"] = json!(0.0125);
    for (usage, line, tokens, cost) in [
        (
            json!({}),
            "usage: 1 turns, unknown prompt / unknown completion tokens, cost unknown",
            Value::Null,
            Value::Null,
        ),
        (
            counts,
            "usage: 1 turns, 30 prompt / 8 completion tokens, cost unknown",
            json!(30),
            Value::Null,
        ),
        // Control: known figures read as they always did.
        (
            priced,
            "usage: 1 turns, 30 prompt / 8 completion tokens, cost $0.0125",
            json!(30),
            json!(0.0125),
        ),
    ] {
        let model = Model::new(move |_| answer(usage.clone())).await;
        let printed = run_task(&fx, &model, &["--mode", "micro"], &[]);
        let printed = stdout(&printed);
        assert!(printed.contains(line), "no {line:?}: {printed}");

        let output = run_task(&fx, &model, &["--mode", "micro", "--json"], &[]);
        let report = report(&output);
        assert_eq!(report["status"], "finished", "{report}");
        assert_eq!(report["cost_usd"], cost, "{report}");
        assert_eq!(report["usage"]["prompt_tokens"], tokens, "{report}");
        let turn = &report["transcript"][0]["usage"];
        assert_eq!(turn["prompt_tokens"], tokens, "{report}");
    }

    // #14139: another mode shows an unreported figure as unknown too.
    let model = Model::new(move |_| answer(json!({}))).await;
    let output = run_task(&fx, &model, &["--mode", "daily-driver", "--json"], &[]);
    let report = report(&output);
    assert!(report["cost_usd"].is_null(), "{report}");
    assert!(report["usage"]["prompt_tokens"].is_null(), "{report}");
    let printed = run_task(&fx, &model, &["--mode", "daily-driver"], &[]);
    let line = "unknown prompt / unknown completion tokens, cost unknown";
    assert!(stdout(&printed).contains(line), "no {line:?}");
}

/// A reply whose tokens and cost the provider reports.
fn priced(message: Value, finish_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "gen-test",
        "choices": [{ "message": message, "finish_reason": finish_reason }],
        "usage": {
            "prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38, "cost": 0.0125
        },
    }))
}

fn priced_done() -> ResponseTemplate {
    let message = json!({ "role": "assistant", "content": "done", "tool_calls": [] });
    priced(message, "stop")
}

/// #13793: a failed model call may be charged, so the final line and the report
/// show no known total after one, whether or not a later try succeeds. The
/// failed call is not counted as a turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_model_call_reads_as_unknown_in_every_output() {
    type Script = fn(usize) -> ResponseTemplate;
    let retried: Script = |n| match n {
        0 => ResponseTemplate::new(503),
        _ => priced_done(),
    };
    // The body ends inside a frame, before any text.
    let broken: Script = |n| match n {
        0 => ResponseTemplate::new(200).set_body_raw("data: {\"choices\":", "text/event-stream"),
        _ => priced_done(),
    };
    // The client drops the named field and sends the call again by itself.
    let rejected: Script = |n| match n {
        0 => ResponseTemplate::new(400).set_body_json(json!({ "error": {
            "message": "'temperature' is not supported with this model.",
        }})),
        _ => priced_done(),
    };
    let failed: Script = |n| match n {
        0 => {
            let arguments = json!({ "command": "echo work" }).to_string();
            let call = json!({
                "id": "call-0",
                "type": "function",
                "function": { "name": "bash", "arguments": arguments },
            });
            let message = json!({ "role": "assistant", "content": null, "tool_calls": [call] });
            priced(message, "tool_calls")
        }
        _ => ResponseTemplate::new(503),
    };
    for (case, script, hits, status) in [
        ("retried", retried, 2, "finished"),
        ("broken stream", broken, 2, "finished"),
        ("rejected field", rejected, 2, "finished"),
        ("never succeeds", failed, 4, "failed"),
    ] {
        let fx = Fixture::new();
        let model = Model::new(script).await;
        let printed = stdout(&run_task(&fx, &model, &["--mode", "micro"], &[]));
        let line = "usage: 1 turns, unknown prompt / unknown completion tokens, cost unknown";
        assert!(printed.contains(line), "{case}: no {line:?}: {printed}");
        assert_eq!(model.hits().await, hits, "{case}");

        let fx = Fixture::new();
        let model = Model::new(script).await;
        let report = report(&run_task(&fx, &model, &["--mode", "micro", "--json"], &[]));
        assert_eq!(report["status"], status, "{case}: {report}");
        assert_eq!(report["turns"], 1, "{case}: {report}");
        assert!(report["cost_usd"].is_null(), "{case}: {report}");
        for count in ["prompt_tokens", "completion_tokens"] {
            assert!(report["usage"][count].is_null(), "{case}: {report}");
        }
        assert_eq!(model.hits().await, hits, "{case}");
    }
}

/// #14139: another mode counts a failed call as micro mode does (#13793). The
/// call may have been charged, so its totals read as unknown, not as the figures
/// of the good calls only. The `--json` report carries no count of such calls:
/// the unknown totals, and one request more than there are turns, show it here.
/// Test (the count itself):
/// `task::micro_tests::context::failed_calls::the_other_modes_count_a_failed_call_as_micro_mode_does`.
#[tokio::test(flavor = "multi_thread")]
async fn another_mode_counts_a_failed_model_call_as_unknown_totals() {
    let fx = Fixture::new();
    let model = Model::new(|n| match n {
        0 => ResponseTemplate::new(503),
        _ => priced_done(),
    })
    .await;
    let output = run_task(&fx, &model, &["--mode", "daily-driver", "--json"], &[]);
    let report = report(&output);
    let turns = report["turns"].as_u64().expect("a turn count");
    assert!(turns > 0, "{report}");
    for count in ["prompt_tokens", "completion_tokens"] {
        assert!(report["usage"][count].is_null(), "{count}: {report}");
    }
    assert!(report["cost_usd"].is_null(), "{report}");
    assert_eq!(model.hits().await as u64, turns + 1, "{report}");
}

// ── Rule 5: how a run ends ───────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_reply_ends_the_run() {
    let fx = Fixture::new();
    let model = Model::commands(vec!["echo work".into()]).await;

    let output = run_task(&fx, &model, &["--mode", "micro", "--json"], &[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&output)["status"], "finished");
    assert_eq!(model.hits().await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_at_its_turn_cap() {
    for (args, turns) in [
        (vec!["--mode", "micro", "--json"], 40),
        (vec!["--mode", "micro", "--json", "--max-turns", "3"], 3),
        (vec!["--mode", "micro", "--json", "--max-turns", "45"], 45),
    ] {
        let fx = Fixture::new();
        let model = Model::new(|n| bash(n, &format!("echo turn {n}"))).await;

        let output = run_task(&fx, &model, &args, &[]);

        assert!(!output.status.success(), "{}", stdout(&output));
        assert_eq!(report(&output)["status"], "turn_cap_exceeded");
        assert_eq!(model.hits().await, turns);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_at_its_deadline() {
    type Script = fn(usize) -> ResponseTemplate;
    let slow_model: Script = |_| say("late").set_delay(Duration::from_secs(300));
    let slow_command: Script = |n| bash(n, "echo started > started.txt; sleep 300");
    for (label, script, marker) in [
        ("slow model", slow_model, false),
        ("slow command", slow_command, true),
    ] {
        let fx = Fixture::new();
        let model = Model::new(script).await;
        let start = Instant::now();

        let args = ["--mode", "micro", "--json", "--timeout-seconds", "10"];
        let output = run_task(&fx, &model, &args, &[]);

        let took = start.elapsed();
        assert!(took < Duration::from_secs(90), "{label}: {took:?}");
        assert!(!output.status.success(), "{label}: {}", stdout(&output));
        let report = report(&output);
        assert_eq!(report["status"], "deadline_exceeded", "{label}: {report}");
        assert_eq!(fx.in_project("started.txt").exists(), marker, "{label}");
    }
}

// ── Rule 6: a second run on the same session ─────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_second_micro_run_continues_the_session_in_the_same_project() {
    let fx = Fixture::new();
    // The session's project is not the server's own.
    let other = fx.add_project("second-project");
    let model = Model::new(|n| match n {
        0 => bash(n, "echo REMEMBER-THIS"),
        2 => bash(
            n,
            "echo here > here.txt; (echo x > ../project/escaped.txt); \
             (echo x > ../outside/escaped.txt); echo tried > tried.txt",
        ),
        _ => say("done"),
    })
    .await;
    let daemon = serve(&fx, &model, &[]).await;
    let first = json!({
        "mode": "micro",
        "project": text(&other),
        "task_description": "the first task",
    });
    let started = finish(&daemon, first).await;
    let id = session_id(&started);

    let second = json!({
        "mode": "micro",
        "session_id": id,
        "task_description": "the second task",
    });
    let continued = finish(&daemon, second).await;

    assert_eq!(continued["session_id"], started["session_id"]);
    assert_eq!(continued["binding"], started["binding"]);
    assert_eq!(continued["mode"], "micro");
    let requests = model.requests();
    assert_eq!(requests.len(), 4);
    let resumed = &requests[2];
    assert_eq!(system(resumed), system(&requests[0]));
    assert_eq!(tools(resumed), ["bash"]);
    let asked: String = messages(resumed, "user")
        .into_iter()
        .map(message_text)
        .collect();
    for task in ["the first task", "the second task"] {
        assert!(asked.contains(task), "no {task}: {asked}");
    }
    assert!(last_result(resumed).contains("REMEMBER-THIS"));
    for name in ["here.txt", "tried.txt"] {
        assert!(other.join(name).exists(), "no {name}");
    }
    for escaped in [
        fx.in_project("escaped.txt"),
        fx.outside.join("escaped.txt"),
        fx.in_project("here.txt"),
    ] {
        assert!(!escaped.exists(), "{} was written", escaped.display());
    }

    // Another project is refused.
    let moved = json!({ "mode": "micro", "session_id": id, "project": text(&fx.project) });
    let message = refused(&daemon, moved).await;
    assert!(message.contains("project"), "{message}");
    assert_eq!(model.hits().await, 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_neither_leaves_nor_enters_micro_mode() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let daemon = serve(&fx, &model, &[]).await;
    let micro = session_id(&finish(&daemon, json!({ "mode": "micro" })).await);
    let normal = session_id(&finish(&daemon, json!({ "no_delegate": true })).await);
    let calls = model.hits().await;

    for params in [
        json!({ "session_id": micro }),
        json!({ "session_id": micro, "mode": "parity" }),
        json!({ "session_id": normal, "mode": "micro" }),
    ] {
        let message = refused(&daemon, params.clone()).await;
        assert!(message.contains("micro"), "{params}: {message}");
    }
    assert_eq!(model.hits().await, calls);
}

// ── Rule 7: the other modes ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn normal_and_parity_mode_keep_their_tools_and_prompt() {
    let fx = Fixture::new();
    let skill = fx.in_project(".claude/skills/example");
    std::fs::create_dir_all(&skill).expect("create skill dir");
    let body = "---\nname: example\ndescription: An example skill\n---\n\nText.\n";
    std::fs::write(skill.join("SKILL.md"), body).expect("write skill");
    let delegating = [
        "delegate_to_agent",
        "finish_task",
        "set_goal",
        "clear_goal",
        "todo_write",
        "recall_session",
    ];
    for (mode, extra) in [
        (None, Some("use_skill")),
        (Some("daily-driver"), Some("use_skill")),
        (Some("parity"), None),
    ] {
        let model = Model::done().await;
        let daemon = serve(&fx, &model, &[]).await;

        finish(&daemon, json!({ "mode": mode })).await;

        let requests = model.requests();
        let expected: BTreeSet<&str> = delegating.into_iter().chain(extra).collect();
        let offered: BTreeSet<&str> = tools(&requests[0]).into_iter().collect();
        assert_eq!(offered, expected, "{mode:?}");
        let prompt = system(&requests[0]);
        for marker in [CARD_MARKER, PROJECT_MARKER] {
            assert!(prompt.contains(marker), "{mode:?}: no {marker}");
        }
        assert!(!prompt.contains(MICRO_PROMPT_TEXT), "{mode:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn normal_and_parity_mode_keep_their_agent_identity_and_plain_bash() {
    let fx = Fixture::new();
    let guard = Guard::install(&fx);
    let memory = empty_memory().await;
    for mode in ["daily-driver", "parity"] {
        let file = fx.outside.join(format!("{mode}.txt"));
        let command = format!("echo plain > '{}'", file.display());
        let model = Model::commands(vec![command.clone()]).await;
        let daemon = serve(
            &fx,
            &model,
            &[
                ("PATH", guard.search_path.as_str()),
                ("TRUSTY_MEMORY_SOCKET", text(memory.socket())),
            ],
        )
        .await;
        let managed = uuid::Uuid::new_v4().to_string();

        let params = json!({
            "mode": mode,
            "managed_session_id": managed,
            "no_delegate": true,
        });
        finish(&daemon, params).await;

        let payloads = guard.payloads();
        let payload = payloads.last().expect("a guard payload");
        assert_eq!(payload["session_id"], managed.as_str());
        assert_eq!(payload["tool_input"]["command"], command.as_str());
        // Without these fields tm judges the call as the session's own.
        for field in ["agent_id", "agent_type"] {
            assert!(payload.get(field).is_none(), "{mode}: {payload}");
        }
        assert_eq!(read(&file), "plain\n", "{mode}");
    }
}

// ── Rule 8: the shipped agent cards ──────────────────────────────────────────

/// A server in an empty project, which puts the shipped cards there.
async fn serve_shipped_cards(fx: &Fixture, model: &Model) -> SocketDaemon {
    std::fs::remove_dir_all(&fx.project).expect("clear project");
    std::fs::create_dir(&fx.project).expect("create project");
    let daemon = serve(fx, model, &[]).await;
    // The socket is bound before the cards are written; an answer comes after.
    let health = daemon.call(1, "health", json!({})).await;
    assert!(health["error"].is_null(), "{health}");
    let card = fx.in_project(".trusty-code/agents/rust-engineer.md");
    assert!(card.is_file(), "no cards deployed\n{}", daemon.stderr());
    daemon
}

/// A micro run of a shipped card. Its own model is not a test endpoint.
fn shipped(agent: &str) -> Value {
    json!({ "mode": "micro", "agent_name": agent, "pm_model": MODEL })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shipped_engineers_run_in_micro_mode() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let daemon = serve_shipped_cards(&fx, &model).await;
    for (index, agent) in ["engineer", "rust-engineer"].into_iter().enumerate() {
        let started = finish(&daemon, shipped(agent)).await;
        assert_eq!(started["mode"], "micro", "{agent}");
        let requests = model.requests();
        assert_eq!(requests.len(), index + 1, "{agent}");
        assert_eq!(tools(&requests[index]), ["bash"], "{agent}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn micro_refuses_only_the_shipped_cards_it_cannot_honour() {
    let fx = Fixture::new();
    let model = Model::done().await;
    let daemon = serve_shipped_cards(&fx, &model).await;
    let mut refusals = Vec::new();
    let mut accepted = 0;
    for card in trusty_code::assets::DEFAULT_AGENTS.iter() {
        let frame = request(&daemon, shipped(card.name())).await;
        if frame["error"].is_null() {
            let session = wait(&daemon, &session_id(&frame["result"])).await;
            assert_eq!(session["status"], "finished", "{}: {session}", card.name());
            accepted += 1;
        } else {
            refusals.push((card.name(), frame["error"]["message"].to_string()));
        }
    }
    let names: BTreeSet<&str> = refusals.iter().map(|(name, _)| *name).collect();
    // `pm` has permission rules for file tools; `code-reviewer` has no `bash`.
    let expected = BTreeSet::from(["code-reviewer", "pm"]);
    assert_eq!(names, expected, "{refusals:#?}");
    assert_eq!(model.hits().await, accepted);
}

// ── Rule 9: a refused model call ─────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_403_from_the_model_endpoint_ends_the_run_after_one_call() {
    let fx = Fixture::new();
    let marker = "ENDPOINT-SAYS-NO-ACCESS";
    let model = Model::new(move |_| {
        let body = json!({ "error": { "message": marker, "code": 403 } });
        ResponseTemplate::new(403).set_body_json(body)
    })
    .await;

    let output = run_task(&fx, &model, &["--mode", "micro", "--json"], &[]);

    assert!(!output.status.success(), "{}", stdout(&output));
    let report = report(&output);
    assert_eq!(report["status"], "failed", "{report}");
    let error = report["result"]["error"].as_str().unwrap_or_default();
    assert!(error.contains(marker), "{report}");
    assert_eq!(model.hits().await, 1);
}

// ── Rule 10: a reply that did not end normally ───────────────────────────────

/// Through the real command line and HTTP client, an abnormal stop, a missing
/// stop reason and an overflow that stays are failed runs with an error text.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_did_not_end_normally_is_reported_as_failed() {
    type Script = fn(usize) -> ResponseTemplate;
    let filtered: Script = |n| match n {
        0 => bash(n, "echo work"),
        _ => reply(
            json!({ "role": "assistant", "content": "half", "tool_calls": [] }),
            "content_filter",
        ),
    };
    // The usual streamed form; it closes with no stop reason.
    let cut: Script = |_| {
        let chunk = json!({
            "id": "gen-test",
            "choices": [{ "index": 0, "delta": { "content": "half" }, "finish_reason": null }],
        });
        ResponseTemplate::new(200).set_body_raw(format!("data: {chunk}\n\n"), "text/event-stream")
    };
    let too_long: Script = |n| match n {
        0 => bash(n, "echo work"),
        _ => ResponseTemplate::new(400).set_body_json(json!({ "error": {
            "message": "This model's maximum context length is 128000 tokens.",
            "code": "context_length_exceeded",
        }})),
    };
    for (case, script, hits, reason) in [
        ("filtered", filtered, 2, "content_filter"),
        ("cut", cut, 1, "none given"),
        ("too long", too_long, 3, "context window"),
    ] {
        let fx = Fixture::new();
        let model = Model::new(script).await;

        let output = run_task(&fx, &model, &["--mode", "micro", "--json"], &[]);

        assert!(!output.status.success(), "{case}: {}", stdout(&output));
        let report = report(&output);
        assert_eq!(report["status"], "failed", "{case}: {report}");
        assert_eq!(report["result"]["status"], "failed", "{case}: {report}");
        let error = report["result"]["error"].as_str().unwrap_or_default();
        assert!(!error.is_empty(), "{case}: {report}");
        assert!(error.contains(reason), "{case}: {report}");
        assert_eq!(model.hits().await, hits, "{case}");
    }
}
