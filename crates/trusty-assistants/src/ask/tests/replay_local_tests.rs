//! The replay's local-only model guard (#14169), over synthetic turns only.
//!
//! Why: no record text may reach a model that is not proven local.
//! What: the listener lookup is injected and the model is the scripted
//! adapter behind a fake local server; no model server runs. Each refusal
//! asserts zero chat requests and no record text in the error.
//! Test: this module IS the test surface.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::llm::{ChatMessage, ChatRequest, ChatResponse, InferenceAdapter, InferenceError};

use super::{Scripted, instance, text, tool_call};
use crate::ask::replay::{
    Listener, ListenerLookup, LocalEndpoint, LocalRefusal, LocalServer, OllamaHttp, ProposalStore,
    ProposedActions, ReplayCase, ReplayError, ReplayHarness, ReplayVerdict, parse_netstat,
};
use crate::ask::{AskOrigin, TurnLog, TurnRecord, WEB_SEARCH_TOOL_NAME};
use crate::assistants::AssistantHome;

const PORT: u16 = 11434;
const RECORD_TEXT: &str = "SYNTHETIC-RECORD-TEXT";

type Found = Result<Vec<Listener>, String>;

fn process(name: &str, pid: u32) -> Listener {
    Listener {
        pid,
        name: name.into(),
    }
}

fn ollama() -> Found {
    Ok(vec![process("ollama", 10)])
}

/// Answers each lookup from a queue; the last answer repeats.
struct Lookup(Mutex<VecDeque<Found>>);

impl Lookup {
    fn new(answers: Vec<Found>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(answers.into())))
    }
}

#[async_trait]
impl ListenerLookup for Lookup {
    async fn listeners(&self, port: u16) -> Found {
        assert_eq!(port, PORT);
        let mut answers = self.0.lock().expect("lock");
        if answers.len() > 1 {
            answers.pop_front().expect("an answer")
        } else {
            answers.front().cloned().expect("an answer")
        }
    }
}

/// A local server whose chat is the scripted adapter.
struct Server {
    llm: Arc<Scripted>,
    shown: Result<Value, String>,
}

#[async_trait]
impl LocalServer for Server {
    async fn show(&self) -> Result<Value, String> {
        self.shown.clone()
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.llm.chat(request).await
    }
}

/// Counts the stores; a refused or failed replay makes none.
#[derive(Default)]
struct Stores(AtomicUsize);

impl ProposalStore for Stores {
    fn store(&self, _: &ReplayCase, _: &ProposedActions) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn endpoint() -> LocalEndpoint {
    LocalEndpoint::new(&format!("http://127.0.0.1:{PORT}"), "llama3.2:3b").expect("endpoint")
}

fn build(
    home: &AssistantHome,
    llm: &Arc<Scripted>,
    lookups: Vec<Found>,
    shown: Result<Value, String>,
) -> ReplayHarness {
    let server = Server {
        llm: Arc::clone(llm),
        shown,
    };
    ReplayHarness::injected(
        home.clone(),
        endpoint(),
        Lookup::new(lookups),
        Arc::new(server),
    )
}

/// A harness over an accepted local server that answers from `llm`.
pub(super) fn harness(home: &AssistantHome, llm: &Arc<Scripted>) -> ReplayHarness {
    build(home, llm, vec![ollama()], Ok(json!({})))
}

/// A home with one recorded turn holding [`RECORD_TEXT`].
fn seeded(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let turn = TurnRecord::now(RECORD_TEXT, RECORD_TEXT).with_origin(Some(AskOrigin::Cli));
    TurnLog::for_home(&home).append(&turn).expect("append");
    home
}

/// Replay the seeded turn; the result, and how many proposals were stored.
async fn run(harness: &ReplayHarness) -> (Result<ReplayVerdict, ReplayError>, usize) {
    let stores = Stores::default();
    let case = ReplayCase {
        index: 0,
        needs: Vec::new(),
    };
    let verdict = harness.replay(&case, &stores).await;
    (verdict, stores.0.load(Ordering::SeqCst))
}

/// A tool call, so the loop makes a second request, then an answer.
fn two_rounds() -> Arc<Scripted> {
    Arc::new(Scripted::new(vec![
        tool_call(WEB_SEARCH_TOOL_NAME, json!({"query": "x"})),
        text("Done."),
    ]))
}

/// The refusal of a run that must have stored nothing and quoted no record.
fn refusal(ran: (Result<ReplayVerdict, ReplayError>, usize)) -> LocalRefusal {
    let (result, stored) = ran;
    assert_eq!(stored, 0, "a refused replay stored a proposal");
    let error = result.expect_err("refused");
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains(RECORD_TEXT), "{shown}");
    match error {
        ReplayError::NotLocal(refusal) => refusal,
        other => panic!("not a refusal: {other:?}"),
    }
}

/// ssh or an unknown process on loopback, no listener, a failed lookup and
/// two listeners are each refused before any chat request, naming the find.
#[tokio::test]
async fn every_unproven_listener_is_refused_with_no_model_call() {
    let cases: Vec<(Found, &str)> = vec![
        (Ok(vec![process("ssh", 7)]), "`ssh` (pid 7)"),
        (Ok(vec![process("mystery", 8)]), "`mystery` (pid 8)"),
        (Ok(vec![]), "nothing listens on port 11434"),
        (Err("netstat timed out".into()), "netstat timed out"),
        (
            Ok(vec![process("ollama", 10), process("ssh", 7)]),
            "`ssh` (pid 7), `ollama` (pid 10)",
        ),
        (
            Ok(vec![process("ollama", 10), process("ollama", 11)]),
            "more than one process",
        ),
    ];
    for (found, named) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let llm = two_rounds();
        let harness = build(&home, &llm, vec![found], Ok(json!({})));
        let said = refusal(run(&harness).await).to_string();
        assert!(said.contains(named), "{named}: {said}");
        assert_eq!(llm.requests().len(), 0, "{named}: a model call was made");
    }
}

/// Only plain `http` on a literal loopback address is an endpoint, so a
/// harness for any other host cannot be made.
#[test]
fn only_a_plain_loopback_api_root_is_an_endpoint() {
    for host in ["192.168.1.9", "api.openai.com", "localhost", "0.0.0.0"] {
        assert_eq!(
            LocalEndpoint::new(&format!("http://{host}:11434"), "m"),
            Err(LocalRefusal::NotLoopback(host.into()))
        );
    }
    for url in [
        "https://127.0.0.1:11434",
        "http://user:SECRET@127.0.0.1:11434",
        "http://127.0.0.1:11434/v1",
        "http://127.0.0.1:11434/?q=SECRET",
        "SECRET",
    ] {
        let error = LocalEndpoint::new(url, "m").expect_err(url);
        assert!(matches!(error, LocalRefusal::Endpoint(_)), "{url}");
        assert!(!error.to_string().contains("SECRET"), "{error}");
    }
    for model in ["", "gpt-oss:120b-cloud", "kimi-k2:cloud"] {
        assert!(
            matches!(
                LocalEndpoint::new("http://127.0.0.1:11434", model),
                Err(LocalRefusal::Model(_))
            ),
            "{model}"
        );
    }
    assert!(LocalEndpoint::new("http://[::1]:11434", "m").is_ok());
}

/// A model Ollama forwards to a remote host, or cannot describe, is refused.
#[tokio::test]
async fn a_model_ollama_runs_remotely_is_refused() {
    for shown in [
        Ok(json!({"remote_host": "https://ollama.com:443"})),
        Ok(json!({"remote_model": "gpt-oss:120b"})),
        Ok(json!("not an object")),
        Err("/api/show answered 404".into()),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let llm = two_rounds();
        let harness = build(&home, &llm, vec![ollama()], shown.clone());
        let refused = refusal(run(&harness).await);
        assert!(matches!(refused, LocalRefusal::Model(_)), "{refused:?}");
        assert_eq!(llm.requests().len(), 0, "{shown:?}");
    }
}

/// A listener that changes after the first request stops the run before the
/// second, even when the first listener comes back; and a change between the
/// admission and the first request stops it before any.
#[tokio::test]
async fn a_listener_that_changes_mid_run_stops_before_the_next_call() {
    let ssh = || Ok(vec![process("ssh", 7)]);
    let restarted = || Ok(vec![process("ollama", 11)]);
    for (lookups, calls) in [
        (vec![ollama(), ssh(), ollama()], 0),
        (vec![ollama(), ollama(), ssh(), ollama()], 1),
        (vec![ollama(), ollama(), restarted()], 1),
        (vec![ollama(), ollama(), Ok(vec![])], 1),
        (vec![ollama(), ollama(), Err("failed".into())], 1),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let llm = two_rounds();
        let harness = build(&home, &llm, lookups.clone(), Ok(json!({})));
        refusal(run(&harness).await);
        assert_eq!(llm.requests().len(), calls, "{lookups:?}");
    }
}

/// The guard runs on every replay: a second one on the same harness is
/// refused once the port belongs to ssh.
#[tokio::test]
async fn a_second_replay_checks_the_listener_again() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let llm = Arc::new(Scripted::new(vec![text("Done."), text("Done.")]));
    let lookups = vec![ollama(), ollama(), Ok(vec![process("ssh", 7)])];
    let harness = build(&home, &llm, lookups, Ok(json!({})));
    run(&harness).await.0.expect("the first replay runs");
    let refused = refusal(run(&harness).await);
    assert!(
        matches!(refused, LocalRefusal::NotAModelServer { .. }),
        "{refused:?}"
    );
    assert_eq!(llm.requests().len(), 1);
}

/// A cloud, brief or `lemonade/` model in the home's config is never used: an
/// accepted replay asks only the local model, a refused one asks nothing.
#[tokio::test]
async fn the_homes_own_provider_is_never_used() {
    for ask in [
        "model = \"bedrock/us.anthropic.claude-opus-5-5\"\nbrief_model = \"openai/gpt\"\n",
        "model = \"lemonade/qwen\"\nbase_url = \"http://10.0.0.9:13305/api/v1\"\n",
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        std::fs::write(home.config_path(), format!("id = \"izzie\"\n[ask]\n{ask}"))
            .expect("write config");

        let llm = two_rounds();
        let (verdict, stored) = run(&harness(&home, &llm)).await;
        assert!(
            matches!(&verdict, Ok(ReplayVerdict::Scored { proposed, .. }) if proposed.answer.is_some()),
            "{verdict:?}"
        );
        assert_eq!(stored, 1);
        let models: Vec<String> = llm.requests().into_iter().map(|r| r.model).collect();
        assert_eq!(models, ["local/llama3.2:3b", "local/llama3.2:3b"]);

        let llm = two_rounds();
        let tunnel = vec![Ok(vec![process("ssh", 7)])];
        refusal(run(&build(&home, &llm, tunnel, Ok(json!({})))).await);
        assert_eq!(llm.requests().len(), 0, "{ask}");
    }
}

/// A failed local request fails the replay: nothing is stored or scored.
#[tokio::test]
async fn a_failed_local_call_is_a_failed_replay() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let llm = Arc::new(Scripted::new(vec![]));
    let (result, stored) = run(&harness(&home, &llm)).await;
    let error = result.expect_err("the call failed");
    assert!(matches!(error, ReplayError::LocalCall(_)), "{error:?}");
    assert!(!format!("{error:?}").contains(RECORD_TEXT));
    assert_eq!(stored, 0);
}

/// Serve `app` on an ephemeral loopback port.
async fn serve(app: axum::Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move { axum::serve(listener, app).await });
    port
}

/// The HTTP client sends the bare model id to the endpoint, and a redirect to
/// another port is an error that sends that port nothing.
#[tokio::test]
async fn the_http_server_never_follows_a_redirect() {
    let elsewhere = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&elsewhere);
    let other = serve(axum::Router::new().fallback(move || {
        hits.fetch_add(1, Ordering::SeqCst);
        async { "{}" }
    }))
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let port = serve(axum::Router::new().fallback(
        move |uri: axum::http::Uri, body: axum::Json<Value>| {
            log.lock()
                .expect("lock")
                .push((uri.path().to_string(), body.0["model"].clone()));
            async move { axum::response::Redirect::temporary(&format!("http://127.0.0.1:{other}/")) }
        },
    ))
    .await;
    let endpoint =
        LocalEndpoint::new(&format!("http://127.0.0.1:{port}"), "hf/a:3b").expect("endpoint");
    let server = OllamaHttp::new(endpoint).expect("client");
    let request = ChatRequest::new("local/hf/a:3b", vec![ChatMessage::user(RECORD_TEXT)]);
    let error = server.chat(&request).await.expect_err("a redirect");
    assert!(
        matches!(error, InferenceError::Api { status: 307, .. }),
        "{error:?}"
    );
    server.show().await.expect_err("a redirect");
    assert_eq!(
        elsewhere.load(Ordering::SeqCst),
        0,
        "a redirect was followed"
    );
    assert_eq!(
        *seen.lock().expect("lock"),
        [
            ("/v1/chat/completions".to_string(), json!("hf/a:3b")),
            ("/api/show".to_string(), json!("hf/a:3b")),
        ]
    );
}

/// Real `netstat -anv -p tcp` row shapes: IPv4, wildcard and IPv6 listeners, a
/// name with a space, an established row; a listening row that does not parse
/// is an error.
#[test]
fn netstat_rows_parse_or_fail_closed() {
    let tail = "00100 00000006 000000000181a56d 00000000 00000800 1 0 000000";
    let row = |local: &str, state: &str, owner: &str| {
        format!("tcp4 0 0 {local} *.* {state} 0 0 131072 131072 {owner} {tail}\n")
    };
    let text = [
        "Proto Recv-Q Send-Q  Local Address  Foreign Address (state) process:pid\n".to_string(),
        row("127.0.0.1.11434", "LISTEN", "ssh:84004"),
        row("*.11434", "LISTEN", "ollama:10"),
        row("::1.11434", "LISTEN", "Google Chrome:12"),
        row("127.0.0.1.13305", "LISTEN", "ssh:99"),
        row("127.0.0.1.11434", "ESTABLISHED", "claude:13"),
    ]
    .concat();
    assert_eq!(
        parse_netstat(&text, PORT),
        Ok(vec![
            process("ssh", 84004),
            process("ollama", 10),
            process("Google Chrome", 12),
        ])
    );
    assert_eq!(parse_netstat(&text, 1), Ok(vec![]));
    for bad in [
        "tcp4 0 0 127.0.0.1.11434 *.* LISTEN",
        "tcp4 0 0 127.0.0.1.11434 *.* LISTEN 0 0 131072 131072 ollama",
        "tcp4 LISTEN",
    ] {
        assert!(parse_netstat(bad, PORT).is_err(), "{bad}");
    }
}
