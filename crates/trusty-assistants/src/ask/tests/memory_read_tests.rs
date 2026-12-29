//! trusty-memory reads in an ask are held to the instance's own palace
//! (#12453 M42).
//!
//! Why: the operator's trusty-memory server holds every assistant's palace,
//! and its tools take the palace from the caller. An ask must read only the
//! asking instance's own palace, never another's.
//! What: a stdio fixture named `trusty-memory` (synthetic, local script)
//! advertising every tool the ask allowlist ever named; the assertions read
//! the tools the scripted model was offered and the `palace` argument of each
//! `tools/call` the fixture received.
//! Test: this module IS the test surface.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::mcp::composed_name;

use super::connector_scope_tests::{fixture_listing, global, home};
use super::{Scripted, text, tool_call};
use crate::ask::memory_read::{MEMORY_UNAVAILABLE, NO_MEMORIES_YET, READ_FAILED};
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::memory_permissions::test_seam;
use crate::ask::{AskEngine, AskOrigin, turn_prompt};
use crate::assistants::AssistantHome;
use crate::assistants::memory_policy::alias_tests::in_isolated_child;
use crate::tools::assistant_memory::args::HIDE_RETIRED_SINCE;

/// The server name.
const MEMORY: &str = "trusty-memory";

/// The trusty-memory reads that take a `palace` argument.
const PALACE_READS: &[&str] = &[
    "memory_recall",
    "memory_list",
    "kg_query",
    "kg_list_subjects",
];

/// A palace-probing read that takes `palace` but reads no memory; not offered
/// (#13470).
const PALACE_PROBES: &[&str] = &["palace_info"];

/// Reads that cross palaces: `memory_recall_all` and `palace_list` by design,
/// and the two prompt-fact reads, which gather facts from every palace.
const CROSS_PALACE_READS: &[&str] = &[
    "memory_recall_all",
    "palace_list",
    "get_prompt_context",
    "list_prompt_facts",
];

/// A fixture serving every read above, whose `palace_list` lists `a-notes`
/// (#13892: the own-store check of the list and knowledge-graph reads).
fn memory_server(dir: &Path) -> super::connector_scope_tests::Fixture {
    let tools: Vec<&str> = PALACE_READS
        .iter()
        .chain(CROSS_PALACE_READS)
        .chain(PALACE_PROBES)
        .copied()
        .collect();
    fixture_listing(dir, "memory", &tools, &["a-notes"])
}

/// Run one ask whose model makes each of `calls` in turn; the sorted
/// trusty-memory tools it was offered.
async fn ask_with(home: AssistantHome, servers: &Path, calls: &[(String, Value)]) -> Vec<String> {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("ok"));
    let llm = Arc::new(Scripted::new(script));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers)
        .ask("hi")
        .await
        .expect("the ask answers");
    let prefix = composed_name(MEMORY, "");
    let mut offered: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    offered.sort();
    offered
}

/// `(tool, palace)` for each `tools/call` line the fixture logged, but the
/// wrapper's own `palace_list` (#13892), which the model never calls.
fn received(log: &str) -> Vec<(String, Option<String>)> {
    log.lines()
        .filter(|line| !line.contains(r#""name":"palace_list""#))
        .map(|line| {
            let request: Value = serde_json::from_str(line).expect("a JSON-RPC line");
            let params = &request["params"];
            (
                params["name"].as_str().unwrap_or_default().to_string(),
                params["arguments"]["palace"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// Why: criterion 1 — every palace-taking read is held to the own palace,
/// here a configured `[memory] palace`. A foreign palace is refused before
/// the call, even one listed in `[memory] fan_out`; the own palace passes;
/// no palace gets the own one, so the server never answers with its index of
/// every palace.
#[tokio::test]
async fn every_memory_read_is_held_to_the_own_palace() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(
        a.config_path(),
        "[ask]\nmax_turns = 40\n\n[memory]\npalace = \"a-notes\"\nfan_out = [\"home-b\"]\n",
    )
    .unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .flat_map(|tool| {
            let name = composed_name(MEMORY, tool);
            [
                (name.clone(), json!({ "palace": "home-b" })),
                (name.clone(), json!({ "palace": "a-notes" })),
                (name, json!({})),
            ]
        })
        .collect();

    ask_with(a, &servers, &calls).await;

    let expected: Vec<(String, Option<String>)> = PALACE_READS
        .iter()
        .flat_map(|tool| vec![(tool.to_string(), Some("a-notes".to_string())); 2])
        .collect();
    assert_eq!(received(&memory.calls()), expected);
}

/// Why: #12453 G3 — the manifest's `memory.read` scope and `[tools].allow`
/// decide which trusty-memory reads an ask offers; a bare tool name in the
/// list names the server's read. Without `memory.read` none is offered.
#[tokio::test]
async fn a_memory_read_the_manifest_does_not_grant_is_not_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    let dir = tmp.path().canonicalize().unwrap().join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    let grant = |tools: &str| {
        let raw = format!(
            "[agent]\nname='home-a'\nrole='assistant'\nmodel='fixture'\ndescription='Synthetic'\n\
             [llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='Synthetic'\n\
             [tools]\n{tools}\n"
        );
        std::fs::write(dir.join("home-a.toml"), raw).unwrap();
    };
    let _seam = test_seam::install(&a, vec![dir.clone()]);

    grant("allow=['memory_recall','kg_*']\nscopes=['memory.read']");
    let expected: Vec<String> = ["kg_list_subjects", "kg_query", "memory_recall"]
        .iter()
        .map(|tool| composed_name(MEMORY, tool))
        .collect();
    assert_eq!(ask_with(a.clone(), &servers, &[]).await, expected);

    grant("allow=['memory_recall']\nscopes=['memory.write']");
    assert!(ask_with(a, &servers, &[]).await.is_empty());
}

/// Why: #12453 M42 on the bound registry branch — an engine with an account
/// binding builds its registry through `build_registry_bound` directly, and a
/// foreign palace is refused there too; a call naming none gets the own one.
#[tokio::test]
async fn a_foreign_palace_is_refused_on_the_bound_registry_path() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    let recall = composed_name(MEMORY, "memory_recall");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(&recall, json!({ "palace": "home-b", "query": "plans" })),
        tool_call(&recall, json!({ "query": "plans" })),
        text("ok"),
    ]));

    AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .with_account_binding(super::bound_to("personal-test"))
        .ask("hi")
        .await
        .expect("the ask answers");

    assert_eq!(
        received(&memory.calls()),
        // #12453 M47: the derived palace the memory tools use too.
        [(
            "memory_recall".to_string(),
            Some(crate::assistants::derived_palace("home-a"))
        )]
    );
}

/// Why: criterion 2 — the reads that cross palaces and cannot be held to one
/// are not offered; exactly the palace-taking reads are.
#[tokio::test]
async fn cross_palace_memory_reads_are_not_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");

    let offered = ask_with(a, &servers, &[]).await;

    let mut expected: Vec<String> = PALACE_READS
        .iter()
        .map(|t| composed_name(MEMORY, t))
        .collect();
    expected.sort();
    assert_eq!(offered, expected);
}

/// Why: the Fail-Open Check — an own palace that cannot be resolved (a
/// `[memory] palace` that is not a usable palace id) refuses every memory
/// read; none reaches the server, unscoped or otherwise.
#[tokio::test]
async fn an_unresolvable_own_palace_refuses_every_memory_read() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(
        a.config_path(),
        "[ask]\nmax_turns = 20\n\n[memory]\npalace = \"../home-b\"\n",
    )
    .unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .map(|tool| (composed_name(MEMORY, tool), json!({})))
        .collect();

    ask_with(a, &servers, &calls).await;

    assert_eq!(
        memory.calls(),
        "",
        "a memory read ran without an own palace"
    );
}

/// The reply to each of [`PALACE_READS`] in one ask of `home-a`, bound to
/// `a-notes`, beside `home-b` with `config` and no agent config; also whether
/// each was an error, the log, and what the memory server received (#14335).
async fn reads_beside(config: &str) -> (Vec<String>, Vec<bool>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    let own = "[ask]\nmax_turns = 20\n\n[memory]\npalace = \"a-notes\"\n";
    std::fs::write(a.config_path(), own).unwrap();
    let b = home(tmp.path(), "home-b");
    std::fs::write(b.config_path(), config).unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .map(|tool| (composed_name(MEMORY, tool), json!({})))
        .collect();
    let (replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;
    assert_eq!(replies.len(), PALACE_READS.len(), "{replies:?}");
    (replies, flags, log, memory.calls())
}

/// Every read of [`reads_beside`] `config` is refused in plain words, with
/// `reason` logged; no call reaches the server, no reply names the other home
/// or a palace, and the logged error names no palace.
async fn assert_reads_refused(config: &str, reason: &str) {
    let (replies, flags, log, received) = reads_beside(config).await;
    assert_eq!(received, "", "a read of the palace was sent");
    let ids = ["a-notes", "home-b"];
    for (n, reply) in replies.iter().enumerate() {
        let lead = assert_plain_error(reply, flags[n], &ids, reason);
        assert_eq!(lead, MEMORY_UNAVAILABLE.to_lowercase());
    }
    assert_logged(&log, reason);
    for line in log.lines().filter(|l| l.contains("memory tool error")) {
        assert!(!line.contains("-notes"), "{line}");
    }
}

/// Why: #14335 — a palace that another home is bound to is not read, also
/// when that home has no agent config. The ask itself still answers.
#[tokio::test]
async fn a_palace_bound_to_another_home_refuses_every_memory_read() {
    assert_reads_refused(
        "[memory]\npalace = \"a-notes\"\n",
        "another assistant is bound to it",
    )
    .await;
}

/// Why: #14335 — a binding that cannot be read may claim the palace, so the
/// check refuses instead of passing. The log names the home and the fault,
/// and quotes nothing of the file.
#[tokio::test]
async fn an_unreadable_binding_of_another_home_refuses_every_memory_read() {
    assert_reads_refused(
        "[memory]\npalace = \"b-notes",
        "assistant home-b is not known: its config.toml cannot be parsed",
    )
    .await;
}

/// The positive control of the two refusals above (#14335), also beside a
/// home with a fault outside its `[memory]` table.
#[tokio::test]
async fn the_own_palace_is_read_beside_another_home() {
    for fault in ["", "\n[architect]\nauthority = \"boss\"\n"] {
        let config = format!("[memory]\npalace = \"b-notes\"\n{fault}");
        let (_, _, _, calls) = reads_beside(&config).await;
        for tool in PALACE_READS {
            let sent = ((*tool).to_string(), Some("a-notes".to_string()));
            assert!(received(&calls).contains(&sent), "{tool}: {calls}");
        }
    }
}

/// A stdio `trusty-memory` stand-in whose every `tools/call` is answered by
/// the JSON-RPC error `{CODE}` / `{MESSAGE}`, but `palace_list`, which lists
/// no palace (#13892); each request line is logged to `{CALLS}`. Same handshake as `connector_scope_tests`' fixture.
const REFUSING_SCRIPT: &str = r#"#!/bin/sh
while IFS= read -r line; do
  rest=${line#*\"id\":}
  id=${rest%%[!0-9]*}
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{TOOLS}]}}\n' "$id"
      ;;
    *'"name":"palace_list"'*)
      printf '%s\n' "$line" >> '{CALLS}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"palaces\\":[]}"}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '%s\n' "$line" >> '{CALLS}'
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":{CODE},"message":"{MESSAGE}"}}\n' "$id"
      ;;
  esac
done
"#;

/// A refusing fixture on disk: its script and its `tools/call` log.
struct Refusing {
    script: PathBuf,
    calls: PathBuf,
}

impl Refusing {
    /// The `tools/call` lines the server received.
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.calls).unwrap_or_default()
    }
}

/// A `trusty-memory` fixture under `dir` serving the palace reads and
/// answering every call with JSON-RPC error `code` / `message`, the way the
/// installed daemon answers a read of a palace that does not exist (#13470).
fn refusing_server(dir: &Path, code: i64, message: &str) -> Refusing {
    let script = dir.join("refusing-memory.sh");
    let calls = dir.join("refusing-memory.calls");
    let listed: Vec<String> = PALACE_READS
        .iter()
        .chain(CROSS_PALACE_READS)
        .chain(PALACE_PROBES)
        .map(|t| {
            format!(
                r#"{{"name":"{t}","description":"fixture tool","inputSchema":{{"type":"object","properties":{{}}}}}}"#
            )
        })
        .collect();
    let body = REFUSING_SCRIPT
        .replace("{CALLS}", &calls.display().to_string())
        .replace("{TOOLS}", &listed.join(","))
        .replace("{CODE}", &code.to_string())
        .replace("{MESSAGE}", message);
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&script, &body).expect("write fixture");
    std::process::Command::new(&script)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("warm the fixture");
    Refusing { script, calls }
}

/// Home `home-a` under `dir` whose own palace is `a-notes`.
fn home_with_own_palace(dir: &Path) -> AssistantHome {
    let a = home(dir, "home-a");
    std::fs::write(a.config_path(), "[memory]\npalace = \"a-notes\"\n").unwrap();
    a
}

/// Run one ask whose model makes each of `calls`; the text of every tool
/// message the model was sent back, in call order.
async fn tool_replies(
    home: AssistantHome,
    servers: &Path,
    calls: &[(String, Value)],
) -> Vec<String> {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("ok"));
    let llm = Arc::new(Scripted::new(script));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers)
        .ask("what do you remember about me?")
        .await
        .expect("the ask answers");
    llm.requests()
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Why: #13470 criterion 1 and 3 — an assistant that has never saved has no
/// palace, and the installed daemon answers a read of it with `-32004 palace
/// not found`. The model must see an empty result, not an error it then
/// reports as "the palace ID is being rejected"; only reads reach the server,
/// so the read creates nothing.
#[tokio::test]
async fn a_read_of_an_own_palace_not_yet_created_finds_no_memories() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = refusing_server(tmp.path(), -32004, "palace not found: a-notes");
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let calls = vec![
        (
            composed_name(MEMORY, "memory_recall"),
            json!({ "query": "my plans" }),
        ),
        (composed_name(MEMORY, "memory_list"), json!({})),
    ];

    let replies = tool_replies(a, &servers, &calls).await;

    assert_eq!(replies.len(), 2, "{replies:?}");
    for reply in &replies {
        assert!(
            reply.contains(r#""results":[]"#),
            "not an empty result: {reply}"
        );
        assert!(
            !reply.contains("palace not found"),
            "the error leaked: {reply}"
        );
    }
    // #13892: a list of an own palace with no store is never sent.
    assert_eq!(
        received(&memory.calls()),
        [("memory_recall".to_string(), Some("a-notes".to_string()))]
    );
}

/// Why: #13470 criterion 2 — with the own palace missing, a read naming
/// another palace is still refused before the call, so the empty answer can
/// never come from, or open, any palace but the own one.
#[tokio::test]
async fn a_missing_own_palace_never_redirects_a_read_to_another_palace() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = refusing_server(tmp.path(), -32004, "palace not found: a-notes");
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let recall = composed_name(MEMORY, "memory_recall");
    let calls = vec![
        (
            recall.clone(),
            json!({ "palace": "home-b", "query": "plans" }),
        ),
        (recall, json!({ "palace": "a-notes", "query": "plans" })),
    ];

    let replies = tool_replies(a, &servers, &calls).await;

    assert_eq!(replies.len(), 2, "{replies:?}");
    // #13439: the refusal in plain words; its raw reason is logged.
    assert!(replies[0].contains("not allowed"), "{}", replies[0]);
    assert!(!replies[0].contains(r#""results":[]"#), "{}", replies[0]);
    assert!(replies[1].contains(r#""results":[]"#), "{}", replies[1]);
    assert_eq!(
        received(&memory.calls()),
        [("memory_recall".to_string(), Some("a-notes".to_string()))]
    );
}

/// Why: #13470 criterion 5 — only "palace not found" for the own palace reads
/// as empty. Another palace's absence and any other daemon error still reach
/// the model as an error; #13439: as the plain read-failed lead, with
/// the daemon's message in the log only.
#[tokio::test]
async fn other_memory_errors_still_reach_the_model_as_errors() {
    let cases: &[(i64, &str)] = &[
        (-32004, "palace not found: a-notes-archive"),
        (-32004, "palace not found: home-b"),
        (-32603, "internal error: the drawer store is locked"),
    ];
    for (code, message) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let memory = refusing_server(tmp.path(), *code, message);
        let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
        let a = home_with_own_palace(tmp.path());
        let calls = vec![(
            composed_name(MEMORY, "memory_recall"),
            json!({ "query": "plans" }),
        )];

        let (replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;

        assert_eq!(replies.len(), 1, "{message}: {replies:?}");
        // #13439: an error result in plain words; the raw message is logged.
        let ids = ["a-notes", "home-b"];
        let lead = assert_plain_error(&replies[0], flags[0], &ids, message);
        assert_eq!(lead, READ_FAILED.to_lowercase(), "{message}");
        assert_logged(&log, message);
        assert!(
            !replies[0].contains(r#""results":[]"#),
            "{message}: {}",
            replies[0]
        );
    }
}

/// Why: #13470 criterion 4 — palace-probing tools are not offered on an ask;
/// the model reads memories, it does not inspect or list palaces.
#[tokio::test]
async fn palace_probing_tools_are_not_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");

    let offered = ask_with(a, &servers, &[]).await;

    for probe in ["palace_info", "palace_list"] {
        let name = composed_name(MEMORY, probe);
        assert!(!offered.contains(&name), "{name} was offered: {offered:?}");
    }
}

/// The terms #13439 keeps out of a memory error.
const INTERNAL_TERMS: &[&str] = &[
    "palace",
    "drawer",
    "okg",
    "json-rpc",
    "jsonrpc",
    "namespace",
    "trusty-memory",
    "mcp__",
    "memory_",
];

/// Asserts the memory tool error `reply` is plain words only (#13439
/// criterion 4: the raw detail goes to the log only), and that its tool result was
/// an error (`is_error`, Fail-Open check 4). The result is one plain
/// sentence: no "Details" offer, no raw `detail`, no internal term, no
/// digit (a raw error code), no `id` word and none of `ids`. Returns it,
/// lowercased, for a test of what it says.
pub(super) fn assert_plain_error(
    reply: &str,
    is_error: bool,
    ids: &[&str],
    detail: &str,
) -> String {
    assert!(is_error, "not an error result: {reply}");
    let body = fenced_body(reply).trim();
    assert!(!body.contains("Details"), "a details offer: {reply}");
    assert!(
        !body.contains(detail),
        "raw `{detail}` in the result: {reply}"
    );
    let lower = body.to_lowercase();
    assert!(lower.ends_with('.'), "not a sentence: {reply}");
    for term in INTERNAL_TERMS {
        assert!(!lower.contains(term), "`{term}` in the result: {reply}");
    }
    let id_word = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "id" || w == "ids");
    assert!(!id_word, "an id word in the result: {reply}");
    assert!(
        !lower.chars().any(|c| c.is_ascii_digit()),
        "an error code in the result: {reply}"
    );
    for id in ids {
        assert!(!body.contains(id), "`{id}` in the result: {reply}");
    }
    lower
}

/// Asserts the raw `detail` a memory tool error left out of its result was
/// logged at its error site (#13439).
pub(super) fn assert_logged(log: &str, detail: &str) {
    let logged = log
        .lines()
        .any(|l| l.contains("ask: memory tool error") && l.contains(detail));
    assert!(logged, "`{detail}` not logged:\n{log}");
}

/// `ask` run under a log capture: its output and, in call order, whether
/// each memory tool call of it returned an error (#13439 Fail-Open check 4).
pub(super) async fn with_error_flags<T>(
    ask: impl std::future::Future<Output = T>,
) -> (T, Vec<bool>) {
    let (out, flags, _) = with_error_log(ask).await;
    (out, flags)
}

/// [`with_error_flags`], plus the captured log (#13439: the raw details).
///
/// What: reads the `ask: tool call` line each call logs with its outcome;
/// the second dispatcher keeps a sibling test from caching "never" for that
/// callsite (see `crate::test_env::CaptureWriter`).
pub(super) async fn with_error_log<T>(
    ask: impl std::future::Future<Output = T>,
) -> (T, Vec<bool>, String) {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    let out = ask.await;
    drop(guard);
    let log = capture.contents();
    let flags = log
        .lines()
        .filter(|l| l.contains("ask: tool call name=") && l.contains("memory_"))
        .map(|l| l.contains(" result=error"))
        .collect();
    (out, flags, log)
}

/// Why: #13439 criterion 4 — a memory read the daemon fails, or that the ask
/// refuses, reached the model as raw text naming the palace and the error
/// code, and the reply repeated it. Each is now one plain sentence;
/// the raw reason goes to the log only (#13439).
#[tokio::test]
async fn a_failed_or_refused_memory_read_leads_plainly_and_logs_the_details() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = refusing_server(
        tmp.path(),
        -32603,
        "internal error: the drawer store is locked",
    );
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let recall = composed_name(MEMORY, "memory_recall");
    let calls = vec![
        (recall.clone(), json!({ "query": "plans" })),
        (
            recall.clone(),
            json!({ "palace": "home-b", "query": "plans" }),
        ),
        (recall, json!({ "namespace": "home-b", "query": "plans" })),
    ];

    let (replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;

    assert_eq!(replies.len(), 3, "{replies:?}");
    let ids = ["a-notes", "home-b"];
    let details = ["the drawer store is locked", "home-b", "namespace"];
    for (n, detail) in details.iter().enumerate() {
        // #13439: plain words in the result; the raw reason in the log.
        assert_plain_error(&replies[n], flags[n], &ids, detail);
        assert_logged(&log, detail);
    }
}

/// Why: #13439 criterion 4 — an own palace that cannot be resolved refused
/// every read with its raw reason; the refusal is now plain words, and the
/// reason is logged only (#13439). No read reaches the server.
#[tokio::test]
async fn an_unresolvable_own_palace_read_leads_plainly_and_logs_the_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(a.config_path(), "[memory]\npalace = \"../home-b\"\n").unwrap();
    let calls = vec![(
        composed_name(MEMORY, "memory_recall"),
        json!({ "query": "plans" }),
    )];

    let (replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;

    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_plain_error(
        &replies[0],
        flags[0],
        &["home-a", "home-b"],
        "cannot be resolved",
    );
    assert_logged(&log, "cannot be resolved");
    assert_eq!(
        memory.calls(),
        "",
        "a memory read ran without an own palace"
    );
}

/// The prompt's rule on memory wording (#13439).
const MEMORY_WORDS: &str = "In your reply, describe your memory in plain words: never name a \
     palace, drawer, OKG, internal id or tool name. When a memory tool fails, say so in the \
     plain words of its result.\n";

/// Why: #13439 (c) — the prompt called memory a "palace", and the model
/// repeated the word. The offered prompt now holds the memory-wording rule,
/// and outside that rule never says "palace", on a full and on an event
/// turn holding `memory_recall`.
#[test]
fn the_offered_prompt_calls_nothing_a_palace_and_holds_the_wording_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let a = home(tmp.path(), "home-a");
    let loaded = [composed_name(MEMORY, "memory_recall")];
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Event)] {
        let prompt = turn_prompt(&a, "be brief", origin, &loaded);
        assert!(prompt.contains(&loaded[0]), "{origin:?}: {prompt}");
        assert!(prompt.contains(MEMORY_WORDS), "{origin:?}: {prompt}");
        let rest = prompt.replacen(MEMORY_WORDS, "", 1).to_lowercase();
        assert!(!rest.contains("palace"), "{origin:?}: {prompt}");
    }
}

/// An own-palace fact a recall may return (#13523).
const OWN_FACT: &str = "Parking spot is B12";
/// A second own-palace fact (#13523).
const OWN_FACT_2: &str = "Locker code is 4417";
/// A ruling the daemon folds in from the `supervisor` palace when
/// `TRUSTY_MEMORY_RULINGS_PALACES=supervisor` (#13523).
const FOREIGN_RULING: &str = "SUPERVISOR-RULING never merge a red check";

/// A `trusty-memory` fixture under `dir` serving the palace reads, whose every
/// `tools/call` answers `payload` as its one text frame, the way the daemon
/// frames a tool result (#13523).
fn answering_server(dir: &Path, payload: &str) -> super::connector_scope_tests::Fixture {
    assert!(!payload.contains(['%', '\'']), "printf-unsafe payload");
    let memory = memory_server(dir);
    // The JSON string literal of `payload`, each backslash doubled for printf.
    let literal = serde_json::to_string(payload).expect("a string serializes");
    let escaped = literal[1..literal.len() - 1].replace('\\', "\\\\");
    let script = std::fs::read_to_string(&memory.script).expect("read the fixture");
    let script = script.replace("fixture ok", &escaped);
    trusty_common::exec_stub::write_executable(&memory.script, script).expect("rewrite");
    std::process::Command::new(&memory.script)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("warm the fixture");
    memory
}

/// One recall row in the shape `serialize_recall` writes (#13536); `palace_id`
/// is left out when `None`.
fn hit(palace_id: Option<Value>, content: &str) -> Value {
    let mut row = json!({
        "drawer_id": format!("drawer-{}", content.len()),
        "content": content,
        "score": 0.9,
        "layer": 2,
        "tags": [],
        "importance": 0.5,
        "drawer_type": "fact",
        "access_count": 0,
        "accumulated_boost": 0.0,
        "last_accessed_at": null,
    });
    if let (Some(palace_id), Some(map)) = (palace_id, row.as_object_mut()) {
        map.insert("palace_id".into(), palace_id);
    }
    row
}

/// The JSON page inside a fenced tool reply.
fn page_of(reply: &str) -> Value {
    serde_json::from_str(fenced_body(reply))
        .unwrap_or_else(|e| panic!("not a JSON page ({e}): {reply}"))
}

/// The `content` of each hit on `page`, in order.
fn contents(page: &Value) -> Vec<&str> {
    page["results"]
        .as_array()
        .expect("a results array")
        .iter()
        .map(|h| h["content"].as_str().unwrap_or_default())
        .collect()
}

/// One `memory_recall` of `payload` by home `home-a` (own palace `a-notes`):
/// the reply, whether it was an error, and the captured log.
async fn recall_of(payload: &str) -> (String, bool, String) {
    let tmp = tempfile::tempdir().unwrap();
    let memory = answering_server(tmp.path(), payload);
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let calls = vec![(
        composed_name(MEMORY, "memory_recall"),
        json!({ "query": "plans" }),
    )];
    let (mut replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(flags.len(), 1, "{log}");
    (replies.remove(0), flags[0], log)
}

/// Why: #13523 criteria 1, 2, 7 and 9 — with
/// `TRUSTY_MEMORY_RULINGS_PALACES=supervisor` the daemon folds a `supervisor`
/// ruling into an own-palace recall and names its source palace (#13536). The
/// ask returned the result unchanged, so the foreign ruling reached the model.
/// Only own hits reach it now, in order; every other envelope field is kept,
/// and the shortened page is not reported as complete.
#[tokio::test]
async fn a_folded_ruling_from_another_palace_never_reaches_the_assistant() {
    let payload = json!({
        "palace": "a-notes",
        "query": "plans",
        "results": [
            hit(Some(json!("a-notes")), OWN_FACT),
            hit(Some(json!("supervisor")), FOREIGN_RULING),
            hit(Some(json!("a-notes")), OWN_FACT_2),
        ],
        "dropped_below_floor": 1,
        "truncated": true,
        "returned": 3,
        "withheld": 2,
        "truncation_notice": "2 of 5 hits were withheld; full: true retrieves the rest.",
    });

    let (reply, is_error, _) = recall_of(&payload.to_string()).await;

    assert!(!reply.contains(FOREIGN_RULING), "a foreign ruling: {reply}");
    assert!(!reply.contains("supervisor"), "a foreign palace: {reply}");
    assert!(!is_error, "{reply}");
    let page = page_of(&reply);
    assert_eq!(contents(&page), [OWN_FACT, OWN_FACT_2], "{reply}");
    for key in ["palace", "query", "dropped_below_floor", "withheld"] {
        assert_eq!(page[key], payload[key], "{key}: {reply}");
    }
    assert_eq!(page["truncation_notice"], payload["truncation_notice"]);
    assert_eq!(page["truncated"], json!(true), "{reply}");
    assert_eq!(page["returned"], json!(2), "{reply}");
}

/// Why: #13523 criterion 3 — fail closed: a hit whose `palace_id` is
/// missing, `null` or not a string is dropped. The dropped count is logged at
/// warn, and no log line carries any hit's content.
#[tokio::test]
async fn a_hit_without_a_string_palace_id_is_dropped_and_counted_without_its_content() {
    let malformed = ["NO-PALACE-ROW", "NULL-PALACE-ROW", "NUMBER-PALACE-ROW"];
    let malformed_2 = "OBJECT-PALACE-ROW-WITH-A-LONGER-NAME";
    let payload = json!({
        "palace": "a-notes",
        "query": "plans",
        "results": [
            hit(None, malformed[0]),
            hit(Some(Value::Null), malformed[1]),
            hit(Some(json!(7)), malformed[2]),
            hit(Some(json!({ "id": "a-notes" })), malformed_2),
            hit(Some(json!("a-notes")), OWN_FACT),
        ],
        "dropped_below_floor": 0,
        "truncated": false,
    });

    let (reply, is_error, log) = recall_of(&payload.to_string()).await;

    assert!(!is_error, "{reply}");
    assert_eq!(contents(&page_of(&reply)), [OWN_FACT], "{reply}");
    let warned = log
        .lines()
        .any(|l| l.contains("WARN") && l.contains("#13523") && l.contains("unattributed=4"));
    assert!(warned, "no dropped-hit count at warn:\n{log}");
    for content in malformed.into_iter().chain([malformed_2, OWN_FACT]) {
        assert!(!log.contains(content), "`{content}` was logged:\n{log}");
    }
}

/// Why: #13523 criterion 6 — a recall whose every hit is foreign is a valid
/// empty page, not an error, and it is not reported as complete.
#[tokio::test]
async fn a_recall_whose_every_hit_is_foreign_is_an_empty_page_not_an_error() {
    let payload = json!({
        "palace": "a-notes",
        "query": "plans",
        "results": [hit(Some(json!("supervisor")), FOREIGN_RULING)],
        "dropped_below_floor": 0,
        "truncated": false,
    });

    let (reply, is_error, _) = recall_of(&payload.to_string()).await;

    assert!(!is_error, "{reply}");
    let page = page_of(&reply);
    assert_eq!(page["results"], json!([]), "{reply}");
    assert_eq!(page["palace"], json!("a-notes"), "{reply}");
    assert_eq!(page["truncated"], json!(true), "{reply}");
}

/// Why: #13523 criterion 5 — a recall result that is not JSON, or carries no
/// hits array, cannot be checked, so it fails as the plain read-failed lead;
/// its raw text never reaches the model.
#[tokio::test]
async fn a_recall_result_with_no_hits_array_fails_and_never_passes_through() {
    let cases = [
        ("fixture ok".to_string(), "fixture ok"),
        (
            json!({ "palace": "a-notes", "notes": [FOREIGN_RULING] }).to_string(),
            FOREIGN_RULING,
        ),
        (
            json!({ "palace": "a-notes", "results": FOREIGN_RULING }).to_string(),
            FOREIGN_RULING,
        ),
        (
            json!([hit(Some(json!("a-notes")), FOREIGN_RULING)]).to_string(),
            FOREIGN_RULING,
        ),
    ];
    for (payload, raw) in &cases {
        let (reply, is_error, _) = recall_of(payload).await;

        let lead = assert_plain_error(&reply, is_error, &["a-notes"], raw);
        assert_eq!(lead, READ_FAILED.to_lowercase(), "{payload}");
    }
}

/// Why: #13523 — the filter is for reads that return recall hits; the reads
/// that do not (`memory_list`, `kg_query`, `kg_list_subjects`) keep returning
/// the server's result as it stands.
#[tokio::test]
async fn reads_that_return_no_recall_hits_pass_through_unfiltered() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = json!({
        "palace": "a-notes",
        "drawers": [{ "drawer_id": "d-1", "content": OWN_FACT }],
        "truncated": false,
        // #13432: the daemon's echo of the hide `memory_list` is always sent.
        "hide_retired": true,
    })
    .to_string();
    let memory = answering_server(tmp.path(), &payload);
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let plain = ["memory_list", "kg_query", "kg_list_subjects"];
    let calls: Vec<(String, Value)> = plain
        .iter()
        .map(|tool| (composed_name(MEMORY, tool), json!({})))
        .collect();

    let (replies, flags) = with_error_flags(tool_replies(a, &servers, &calls)).await;

    assert_eq!(replies.len(), plain.len(), "{replies:?}");
    for (reply, is_error) in replies.iter().zip(&flags) {
        assert!(!is_error, "{reply}");
        assert_eq!(fenced_body(reply), payload);
    }
}

/// Why: #13523 criterion 4 — with no resolvable own palace there is nothing
/// to filter against, so every read is refused as memory-unavailable before
/// the call, even against a server that would answer an own hit.
#[tokio::test]
async fn an_unresolvable_own_palace_refuses_before_any_result_is_filtered() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = json!({
        "palace": "a-notes",
        "query": "plans",
        "results": [hit(Some(json!("a-notes")), OWN_FACT)],
    });
    let memory = answering_server(tmp.path(), &payload.to_string());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(a.config_path(), "[memory]\npalace = \"../home-b\"\n").unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .map(|tool| (composed_name(MEMORY, tool), json!({ "query": "plans" })))
        .collect();

    let (replies, flags) = with_error_flags(tool_replies(a, &servers, &calls)).await;

    assert_eq!(replies.len(), PALACE_READS.len(), "{replies:?}");
    for (reply, is_error) in replies.iter().zip(&flags) {
        let lead = assert_plain_error(reply, *is_error, &["home-a", "home-b"], OWN_FACT);
        assert_eq!(lead, MEMORY_UNAVAILABLE.to_lowercase(), "{reply}");
    }
    assert_eq!(
        memory.calls(),
        "",
        "a memory read ran without an own palace"
    );
}

/// Why: #13523 — the filter skips only the reads named as returning no recall
/// hits; any other read, including one added to `MEMORY_READ_TOOLS` later
/// such as `memory_recall_deep`, is filtered by default.
#[test]
fn only_reads_named_as_not_hit_lists_skip_the_filter() {
    use crate::ask::memory_read::MEMORY_READ_TOOLS;
    use crate::ask::own_hits::{NOT_HIT_LISTS, is_hit_list};

    for tool in NOT_HIT_LISTS {
        assert!(MEMORY_READ_TOOLS.contains(tool), "{tool} is not a read");
        assert!(!is_hit_list(&composed_name(MEMORY, tool)), "{tool}");
    }
    for tool in ["memory_recall", "memory_recall_deep", "a_future_read"] {
        assert!(is_hit_list(&composed_name(MEMORY, tool)), "{tool}");
    }
}

/// The `arguments` of each `tools/call` of `tool` the fixture logged.
fn arguments_of(log: &str, tool: &str) -> Vec<Value> {
    log.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|request| request["params"]["name"] == tool)
        .map(|request| request["params"]["arguments"].clone())
        .collect()
}

/// Why: #13432 criteria 1 and 2 — on the read wrapper the model can see the
/// daemon's own schema, so it can ask for retired drawers or superseded
/// facts. The list still reaches the server with `hide_retired: true`, and a
/// recall with `include_superseded: false`.
#[tokio::test]
async fn a_wrapped_list_hides_retired_and_a_recall_cannot_opt_back_in() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = json!({
        "palace": "a-notes",
        "drawers": [{ "drawer_id": "d-1", "content": OWN_FACT }],
        "results": [hit(Some(json!("a-notes")), OWN_FACT)],
        "hide_retired": true,
    })
    .to_string();
    let memory = answering_server(tmp.path(), &payload);
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home_with_own_palace(tmp.path());
    let calls = vec![
        (
            composed_name(MEMORY, "memory_list"),
            json!({ "hide_retired": false }),
        ),
        (
            composed_name(MEMORY, "memory_recall"),
            json!({ "query": "plans", "include_superseded": true }),
        ),
    ];

    let (replies, flags) = with_error_flags(tool_replies(a, &servers, &calls)).await;

    assert_eq!(flags, vec![false, false], "{replies:?}");
    let log = memory.calls();
    let listed = arguments_of(&log, "memory_list");
    assert_eq!(listed.len(), 1, "{log}");
    assert_eq!(listed[0]["hide_retired"], json!(true), "{log}");
    let recalled = arguments_of(&log, "memory_recall");
    assert_eq!(recalled.len(), 1, "{log}");
    assert_eq!(recalled[0]["include_superseded"], json!(false), "{log}");
}

/// Why: #13432 criterion 3 — a list reply whose `hide_retired` echo is
/// missing, false or not a boolean comes from a daemon that may have listed
/// retired drawers. It is a failed read: no drawer reaches the model, the
/// lead is the plain read failure, and the log names the version needed.
#[tokio::test]
async fn a_wrapped_list_without_the_daemon_echo_shows_no_memory() {
    let needed = format!("trusty-memory {HIDE_RETIRED_SINCE}");
    for echo in [None, Some(json!(false)), Some(json!("true"))] {
        let tmp = tempfile::tempdir().unwrap();
        let mut payload = json!({
            "palace": "a-notes",
            "drawers": [{ "drawer_id": "d-1", "content": OWN_FACT }],
        });
        if let Some(echo) = &echo {
            payload["hide_retired"] = echo.clone();
        }
        let memory = answering_server(tmp.path(), &payload.to_string());
        let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
        let a = home_with_own_palace(tmp.path());
        let calls = vec![(composed_name(MEMORY, "memory_list"), json!({}))];

        let (replies, flags, log) = with_error_log(tool_replies(a, &servers, &calls)).await;

        assert_eq!(replies.len(), 1, "{echo:?}: {replies:?}");
        let lead = assert_plain_error(&replies[0], flags[0], &["a-notes"], &needed);
        assert_eq!(lead, READ_FAILED.to_lowercase(), "{echo:?}");
        assert!(!replies[0].contains(OWN_FACT), "{echo:?}: {}", replies[0]);
        assert_logged(&log, &needed);
    }
}

/// The three reads #13892 holds to the approved palace id.
const HELD_BY_ID: &[&str] = &["memory_list", "kg_query", "kg_list_subjects"];

/// A trusty-memory read that records the arguments of every call.
struct Recorder {
    name: String,
    calls: Arc<std::sync::Mutex<Vec<Value>>>,
}

#[async_trait::async_trait]
impl trusty_code::tools::ToolExecutor for Recorder {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": { "name": self.name, "parameters": { "type": "object" } },
        })
    }

    async fn execute(&self, args: Value) -> trusty_code::tools::ToolResult {
        // #14051: the wrapper's prompts-room lookup is not a forwarded read.
        if args["room"] != json!("prompts") {
            self.calls.lock().expect("calls").push(args);
        }
        trusty_code::tools::ToolResult::ok(r#"{"drawers":[],"hide_retired":true}"#)
    }
}

/// The daemon's `palace_list`, answering `palaces`: the palaces with a store
/// of their own on the daemon the reads dial (#13892).
struct ListedPalaces {
    name: String,
    palaces: Vec<&'static str>,
}

#[async_trait::async_trait]
impl trusty_code::tools::ToolExecutor for ListedPalaces {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": { "name": self.name, "parameters": { "type": "object" } },
        })
    }

    async fn execute(&self, _args: Value) -> trusty_code::tools::ToolResult {
        trusty_code::tools::ToolResult::ok(json!({ "palaces": self.palaces }).to_string())
    }
}

/// Call `tool` once with `args` through [`crate::ask::memory_read::wrap`],
/// with the sharing check having approved name `a-notes` as reaching id
/// `a-real` (an alias), on a daemon that lists `a-real`; whether the call
/// failed, and the args forwarded.
async fn held_read(tool: &str, args: Value) -> (bool, Vec<Value>) {
    let (failed, forwarded, _) = held_read_on(tool, args, "a-real", Some(&["a-real"])).await;
    (failed, forwarded)
}

/// [`held_read`] with approved id `reached`, on a daemon whose `palace_list`
/// answers `listed`, or has no `palace_list` when `None`; also the result text.
async fn held_read_on(
    tool: &str,
    args: Value,
    reached: &str,
    listed: Option<&[&'static str]>,
) -> (bool, Vec<Value>, String) {
    let name = composed_name(MEMORY, tool);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut scratch = trusty_code::tools::ToolRegistry::new();
    scratch.register(Arc::new(Recorder {
        name: name.clone(),
        calls: Arc::clone(&calls),
    }));
    if let Some(palaces) = listed {
        scratch.register(Arc::new(ListedPalaces {
            name: composed_name(MEMORY, "palace_list"),
            palaces: palaces.to_vec(),
        }));
    }
    let own = crate::ask::memory_read::OwnPalace {
        name: "a-notes".into(),
        reached: reached.into(),
    };
    let (_, wrapped) = crate::ask::memory_read::wrap(&scratch, vec![name], Ok(own));
    assert_eq!(wrapped.len(), 1, "{tool}");
    let result = wrapped[0].execute(args).await;
    let forwarded = calls.lock().expect("calls").clone();
    (result.is_error(), forwarded, result.content().to_string())
}

/// Why: #13892 — whether the own palace has a store is asked of the daemon
/// the reads dial. A registry this process derives on its own can belong to
/// another daemon (`TRUSTY_MEMORY_SOCKET` is not read by the stdio bridge, and
/// a server entry may set its own environment), so a store there is no proof
/// the dialed daemon will not resolve the id through an alias.
/// What: this process's registry holds `a-real` only; the dialed daemon lists
/// `a-elsewhere` only. A read of `a-elsewhere` is sent; a read of `a-real`
/// is not, and reads as nothing saved.
#[tokio::test]
async fn whether_the_own_store_exists_is_asked_of_the_daemon_the_reads_dial() {
    if !in_isolated_child(
        "ask::tests::memory_read_tests::whether_the_own_store_exists_is_asked_of_the_daemon_the_reads_dial",
        &["a-real"],
    ) {
        return;
    }
    let listed: &[&str] = &["a-elsewhere"];
    for tool in HELD_BY_ID {
        let (failed, forwarded, text) =
            held_read_on(tool, json!({}), "a-elsewhere", Some(listed)).await;
        assert!(!failed, "{tool}: {text}");
        assert_eq!(forwarded.len(), 1, "{tool}: {text}");
        assert_eq!(forwarded[0]["palace"], json!("a-elsewhere"), "{tool}");

        let (failed, forwarded, text) = held_read_on(tool, json!({}), "a-real", Some(listed)).await;
        assert!(!failed, "{tool}: {text}");
        assert!(forwarded.is_empty(), "{tool}: {forwarded:?}");
        assert_eq!(text, NO_MEMORIES_YET, "{tool}");
    }
}

/// Why: #13892 — a daemon that cannot say which palaces it holds cannot prove
/// the own one has a store, so the read is refused and nothing is sent.
#[tokio::test]
async fn a_list_or_kg_read_is_refused_when_the_daemon_cannot_list_its_palaces() {
    if !in_isolated_child(
        "ask::tests::memory_read_tests::a_list_or_kg_read_is_refused_when_the_daemon_cannot_list_its_palaces",
        &[],
    ) {
        return;
    }
    for tool in HELD_BY_ID {
        let (failed, forwarded, text) = held_read_on(tool, json!({}), "a-real", None).await;
        assert!(failed, "{tool}: {text}");
        assert!(forwarded.is_empty(), "{tool}: {forwarded:?}");
    }
}

/// Why: #13892 — a read naming another palace, here the one the alias was
/// re-pointed at, is refused before the call; nothing reaches the server.
#[tokio::test]
async fn a_list_or_kg_read_naming_another_palace_is_refused() {
    for tool in HELD_BY_ID {
        for other in ["b-notes", "home-b"] {
            let (failed, forwarded) = held_read(tool, json!({ "palace": other })).await;
            assert!(failed, "{tool} {other}");
            assert!(forwarded.is_empty(), "{tool} {other}: {forwarded:?}");
        }
    }
}

/// Why: #13892 — a read naming no palace reaches the approved id, never the
/// name, which an operator can re-point at another palace mid-turn.
#[tokio::test]
async fn a_list_or_kg_read_naming_no_palace_reaches_the_approved_id() {
    for tool in HELD_BY_ID {
        let (failed, forwarded) = held_read(tool, json!({})).await;
        assert!(!failed, "{tool}");
        assert_eq!(forwarded.len(), 1, "{tool}");
        assert_eq!(forwarded[0]["palace"], json!("a-real"), "{tool}");
    }
}

/// Why: #13892 — a read naming the approved palace, by its name or by the id
/// it reached, still works, and is sent as the approved id.
#[tokio::test]
async fn a_list_or_kg_read_naming_the_approved_palace_reaches_the_approved_id() {
    for tool in HELD_BY_ID {
        for own in ["a-notes", "a-real"] {
            let (failed, forwarded) = held_read(tool, json!({ "palace": own })).await;
            assert!(!failed, "{tool} {own}");
            assert_eq!(forwarded.len(), 1, "{tool} {own}");
            assert_eq!(forwarded[0]["palace"], json!("a-real"), "{tool} {own}");
        }
    }
}
