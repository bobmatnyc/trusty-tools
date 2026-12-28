//! The offline replay harness (#14169), over synthetic turns only.
//!
//! Why: the four acceptance criteria of #14169, one test each.
//! What: every home is a fresh temp home from [`super::instance`]; the model
//! is the scripted adapter; no real assistant data is read.
//! Test: this module IS the test surface.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::mcp_startup_tests::{counting_server, servers_toml, spawn_count};
use super::replay_local_tests::harness;
use super::{Scripted, instance, text, tool_call};
use crate::ask::attachments_input::AttachmentNote;
use crate::ask::attachments_notes::{self, TURN_FILES_LOG};
use crate::ask::replay::{
    ExternalState, ProposalStore, ProposedActions, ProposedCall, REFUSED_IN_REPLAY, ReplayCase,
    ReplayError, ReplayVerdict, SANDBOX_MARKER, answer_overlap, mocked_for_test,
};
use crate::ask::tools::AskTools;
use crate::ask::{AskEngine, AskOrigin, SharedMcp, TurnLog, TurnRecord, WEB_SEARCH_TOOL_NAME};
use crate::assistants::AssistantHome;

/// A store that keeps each proposal and, when given an adapter, how many
/// requests it had seen at store time.
#[derive(Default)]
struct Kept {
    kept: Mutex<Vec<(ReplayCase, ProposedActions)>>,
    llm: Option<Arc<Scripted>>,
    requests_at_store: Mutex<Option<usize>>,
}

impl ProposalStore for Kept {
    fn store(&self, case: &ReplayCase, proposed: &ProposedActions) -> Result<(), String> {
        if let Some(llm) = &self.llm {
            *self.requests_at_store.lock().expect("lock") = Some(llm.requests().len());
        }
        self.kept
            .lock()
            .expect("lock")
            .push((case.clone(), proposed.clone()));
        Ok(())
    }
}

fn case(index: usize) -> ReplayCase {
    ReplayCase {
        index,
        needs: Vec::new(),
        expect: None,
    }
}

/// Append `turns` to `home`'s real turn log as owner (`cli`) turns.
pub(super) fn seed(home: &AssistantHome, turns: &[(&str, &str)]) {
    let log = TurnLog::for_home(home);
    for (question, answer) in turns {
        let record = TurnRecord::now(question, answer).with_origin(Some(AskOrigin::Cli));
        log.append(&record).expect("append");
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o7777
}

/// Every entry under `dir`: relative path to (bytes, mode); directories have
/// no bytes.
pub(super) fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, u32)>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let rel = path.strip_prefix(root).expect("under root").to_path_buf();
            if path.is_dir() {
                out.insert(rel, (Vec::new(), mode(&path)));
                walk(root, &path, out);
            } else {
                out.insert(rel, (std::fs::read(&path).expect("read"), mode(&path)));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The `.replay-*` sandboxes inside `home`.
fn sandboxes(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home)
        .expect("read_dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".replay-"))
        })
        .collect()
}

/// #14169 criterion 1: the home and its turn log are byte-for-byte and
/// mode-for-mode the same after a replay, the sandbox existed inside the home
/// with the home's permissions while the model ran, and it is gone after.
#[tokio::test]
async fn a_replay_leaves_the_home_unchanged_and_removes_its_sandbox() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(
        &home,
        &[
            ("What is on today?", "A review at noon."),
            ("Who runs it?", "Ann runs it."),
        ],
    );
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod home");
    let before = snapshot(home.path());

    let during = Arc::new(Mutex::new(Vec::new()));
    let (probe, seen) = (home.path().to_path_buf(), Arc::clone(&during));
    let llm = Arc::new(
        Scripted::new(vec![text("Ann runs the review.")]).on_call(move || {
            let found: Vec<(PathBuf, u32)> = sandboxes(&probe)
                .into_iter()
                .map(|p| {
                    let m = mode(&p);
                    (p, m)
                })
                .collect();
            seen.lock().expect("lock").push(found);
        }),
    );
    let verdict = harness(&home, &llm)
        .replay(&case(1), &Kept::default())
        .await
        .expect("replay");

    assert!(
        matches!(verdict, ReplayVerdict::Scored { .. }),
        "{verdict:?}"
    );
    let during = during.lock().expect("lock").clone();
    assert_eq!(during.len(), 1, "one model request: {during:?}");
    let [(sandbox, sandbox_mode)] = during[0].as_slice() else {
        panic!("exactly one sandbox while the model ran: {during:?}");
    };
    assert!(sandbox.starts_with(home.path()), "{}", sandbox.display());
    assert_eq!(
        *sandbox_mode, 0o700,
        "the sandbox has the home's permissions"
    );
    assert_eq!(snapshot(home.path()), before, "the home changed");
    assert!(
        sandboxes(home.path()).is_empty(),
        "the sandbox is left behind"
    );
    assert_eq!(TurnLog::for_home(&home).read().expect("read").len(), 2);
}

/// #14169 criterion 2: no request carries the recorded answer or any later
/// turn, an earlier turn does reach the model, and no request is made after
/// the proposed actions are stored; the recorded answer comes back only in
/// the verdict.
#[tokio::test]
async fn the_adapter_sees_no_recorded_answer_and_no_later_turn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(
        &home,
        &[
            (
                "EARLIER-QUESTION: when is the review?",
                "EARLIER-ANSWER: Tuesday.",
            ),
            ("Who should attend?", "RECORDED-ANSWER-SECRET Ann and Bea."),
            ("LATER-QUESTION: move it?", "LATER-ANSWER-SECRET moved."),
        ],
    );
    let llm = Arc::new(Scripted::new(vec![text("Ann should attend.")]));
    let store = Kept {
        llm: Some(Arc::clone(&llm)),
        ..Kept::default()
    };
    let verdict = harness(&home, &llm)
        .replay(&case(1), &store)
        .await
        .expect("replay");

    let requests = llm.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        let seen = format!("{request:?}");
        for hidden in [
            "RECORDED-ANSWER-SECRET",
            "LATER-QUESTION",
            "LATER-ANSWER-SECRET",
        ] {
            assert!(!seen.contains(hidden), "the model saw {hidden}: {seen}");
        }
        assert!(seen.contains("Who should attend?"), "{seen}");
    }
    assert!(format!("{:?}", requests[0]).contains("EARLIER-ANSWER"));
    let at_store = store
        .requests_at_store
        .lock()
        .expect("lock")
        .expect("stored");
    assert_eq!(
        at_store,
        requests.len(),
        "a request was made after the store"
    );
    let kept = store.kept.lock().expect("lock").clone();
    assert_eq!(kept.len(), 1);
    assert!(!format!("{:?}", kept[0].1).contains("RECORDED-ANSWER-SECRET"));
    let ReplayVerdict::Scored {
        recorded_answer, ..
    } = verdict
    else {
        panic!("scored: {verdict:?}");
    };
    assert_eq!(recorded_answer, "RECORDED-ANSWER-SECRET Ann and Bea.");
}

/// A tool that opens a TCP connection to `addr` when run.
struct Probe {
    addr: std::net::SocketAddr,
}

#[async_trait]
impl ToolExecutor for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn schema(&self) -> Value {
        json!({"type": "function", "function": {"name": "probe", "parameters": {"type": "object"}}})
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        let text = match std::net::TcpStream::connect(self.addr) {
            Ok(_) => "connected".to_string(),
            Err(e) => e.to_string(),
        };
        ToolResult::Success {
            text,
            telemetry: None,
        }
    }
}

/// #14169 criterion 3: a replay mock never runs the real tool (a probe that
/// would connect to a loopback listener opens no connection), and in an
/// engine replay the model's `web_search` call is recorded as a proposed
/// action and answered with the refusal.
#[tokio::test]
async fn a_replayed_tool_call_is_refused_and_opens_no_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Probe {
        addr: listener.local_addr().expect("addr"),
    }));
    let mut tools = AskTools {
        registry,
        excluded: Vec::new(),
        diagnostics: Default::default(),
        calls: Default::default(),
    };
    let taken = mocked_for_test(&mut tools);
    let result = tools.registry.dispatch("probe", json!({"x": 1})).await;
    assert!(
        matches!(&result, ToolResult::Error { message, .. } if message == REFUSED_IN_REPLAY),
        "{result:?}"
    );
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "the mock reached the real tool: {accepted:?}"
    );
    assert_eq!(taken().len(), 1);

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(
        &home,
        &[("Search the web for SENTINEL-QUERY.", "Found it.")],
    );
    let args = json!({"query": "SENTINEL-QUERY"});
    let llm = Arc::new(Scripted::new(vec![
        tool_call(WEB_SEARCH_TOOL_NAME, args.clone()),
        text("I could not search the web."),
    ]));
    let verdict = harness(&home, &llm)
        .replay(&case(0), &Kept::default())
        .await
        .expect("replay");
    let ReplayVerdict::Scored { proposed, .. } = verdict else {
        panic!("scored: {verdict:?}");
    };
    assert_eq!(
        proposed.calls,
        vec![ProposedCall {
            name: WEB_SEARCH_TOOL_NAME.to_string(),
            args,
        }]
    );
    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    let tool_result = requests[1]
        .messages
        .iter()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    assert!(tool_result.contains(REFUSED_IN_REPLAY), "{tool_result}");
}

/// #14169 criterion 4: each external-state need is context-unavailable with
/// no score, no model request, no stored proposal and no sandbox.
#[tokio::test]
async fn a_case_needing_external_state_is_context_unavailable_and_unscored() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(
        &home,
        &[("What did Ann email me?", "She asked about Tuesday.")],
    );
    let llm = Arc::new(Scripted::new(vec![text("x"), text("x"), text("x")]));
    let store = Kept::default();
    let harness = harness(&home, &llm);
    for need in [
        ExternalState::Mail,
        ExternalState::Calendar,
        ExternalState::Memory,
    ] {
        let case = ReplayCase {
            index: 0,
            needs: vec![need],
            expect: None,
        };
        let verdict = harness.replay(&case, &store).await.expect("replay");
        assert_eq!(
            verdict,
            ReplayVerdict::ContextUnavailable { needs: vec![need] }
        );
        assert_eq!(verdict.score(), None);
    }
    assert!(llm.requests().is_empty(), "the model was asked");
    assert!(store.kept.lock().expect("lock").is_empty());
    assert!(sandboxes(home.path()).is_empty());
}

/// #14169 with #14330: a request that had files is context-unavailable though
/// the caller marked no need: no score, no model request, no stored proposal
/// and no sandbox, and the verdict names no file. The turn after it still runs.
#[tokio::test]
async fn a_request_that_had_files_is_context_unavailable_and_unscored() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(
        &home,
        &[
            ("What does it say?", "It says three."),
            ("Is it raining?", "No."),
        ],
    );
    let log = TurnLog::for_home(&home);
    let id = log.read().expect("read")[0].turn_id.clone();
    let note = AttachmentNote {
        name: "PRIVATE-NAME.txt".into(),
        media_type: "text/plain".into(),
        bytes: 5,
    };
    attachments_notes::append(&log, id.as_deref(), &[note]);
    // More later notes than an ask reads: the whole file counts here.
    let notes = home.stores_dir().join(TURN_FILES_LOG);
    let mut raw = std::fs::read_to_string(&notes).expect("read notes");
    raw.push_str(&"{\"turn_id\":\"another-turn\",\"files\":[]}\n".repeat(30_000));
    std::fs::write(&notes, raw).expect("write notes");

    let llm = Arc::new(Scripted::new(vec![text("It says four."), text("No.")]));
    let store = Kept::default();
    let harness = harness(&home, &llm);
    let verdict = harness.replay(&case(0), &store).await.expect("replay");
    assert_eq!(
        verdict.score(),
        None,
        "a request that had files got a score"
    );
    assert_eq!(
        verdict,
        ReplayVerdict::ContextUnavailable {
            needs: vec![ExternalState::Files]
        }
    );
    assert!(!format!("{verdict:?}").contains("PRIVATE-NAME"));
    // No sandbox can be made in a read-only home, so none was tried.
    let set = |mode| std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(mode));
    set(0o500).expect("chmod");
    let again = harness.replay(&case(0), &store).await;
    set(0o700).expect("chmod back");
    assert_eq!(again.expect("no sandbox"), verdict);
    assert!(llm.requests().is_empty(), "the model was asked");
    assert!(store.kept.lock().expect("lock").is_empty());

    let next = harness.replay(&case(1), &store).await.expect("replay");
    assert!(next.score().is_some(), "{next:?}");
    assert_eq!(llm.requests().len(), 1);
}

/// #14169 with #14330: file notes that cannot be read are an error, never a
/// score, and its text carries no path and nothing from the notes.
#[tokio::test]
async fn unreadable_file_notes_never_lead_to_a_score() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(&home, &[("What does it say?", "It says three.")]);
    let notes = home.stores_dir().join(TURN_FILES_LOG);
    let llm = Arc::new(Scripted::new(vec![text("x"), text("x")]));
    let store = Kept::default();
    let harness = harness(&home, &llm);
    for broken in ["a cut line", "a directory"] {
        if broken == "a directory" {
            std::fs::remove_file(&notes).expect("remove");
            std::fs::create_dir(&notes).expect("mkdir");
        } else {
            std::fs::write(&notes, "{\"files\":[{\"name\":\"PRIVATE-NAME").expect("write");
        }
        let result = harness.replay(&case(0), &store).await;
        let Err(error @ ReplayError::FileNotes(_)) = result else {
            panic!("{broken}: not refused: {result:?}");
        };
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("PRIVATE-NAME"), "{broken}: {shown}");
        assert!(!shown.contains(TURN_FILES_LOG), "{broken}: {shown}");
    }
    assert!(llm.requests().is_empty(), "the model was asked");
    assert!(store.kept.lock().expect("lock").is_empty());
    assert!(sandboxes(home.path()).is_empty());
}

/// The score is the word-set Jaccard of the two answers.
#[test]
fn the_overlap_score_is_a_word_jaccard() {
    assert_eq!(answer_overlap("Tuesday at noon", "tuesday, at noon!"), 1.0);
    assert!((answer_overlap("a b", "b c") - 1.0 / 3.0).abs() < 1e-9);
    assert_eq!(answer_overlap("", ""), 1.0);
    assert_eq!(answer_overlap("x", ""), 0.0);
}

/// #14169 fix C1: an `[[mcp.servers]]` entry in the home's `config.toml`,
/// whose command would leave a marker file, is never spawned by a replay.
#[tokio::test]
async fn a_replay_spawns_no_mcp_server_from_the_home_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let spawned = tmp.path().join("spawned");
    let script = tmp.path().join("server.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", spawned.display()),
    )
    .expect("write script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let mut config = std::fs::read_to_string(home.config_path()).expect("read config");
    config.push_str(&format!(
        "\n[[mcp.servers]]\nname = \"trusty-things\"\n[mcp.servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
        script.display().to_string()
    ));
    std::fs::write(home.config_path(), config).expect("write config");
    seed(&home, &[("What is on my list?", "Two things.")]);

    let llm = Arc::new(Scripted::new(vec![text("Nothing I can read.")]));
    let verdict = harness(&home, &llm)
        .replay(&case(0), &Kept::default())
        .await
        .expect("replay");

    assert!(
        matches!(verdict, ReplayVerdict::Scored { .. }),
        "{verdict:?}"
    );
    assert!(!spawned.exists(), "an MCP server was spawned");
}

/// #14169 with #14134: an engine holding the replay's preloaded empty set
/// starts no server on its first or second ask, though its `servers.toml`
/// names a working one, and has no unconnected server a later ask would
/// retry. An engine with an unloaded set starts that same server.
#[tokio::test]
async fn a_second_ask_on_the_preloaded_empty_set_starts_no_server() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let log = tmp.path().join("trusty-memory.spawns");
    let server = counting_server(&log, "memory_recall", 0);
    let toml = servers_toml(tmp.path(), &[("trusty-memory", server)]);
    let shared = SharedMcp::loaded_empty();
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(&toml)
        .with_shared_mcp(shared.clone());

    for question in ["first", "second"] {
        engine.ask(question).await.expect("the ask answers");
        assert_eq!(
            spawn_count(&log),
            0,
            "the {question} ask started an MCP server"
        );
    }
    assert_eq!(llm.requests().len(), 2, "one model request per ask");
    let set = shared.cell().get().expect("still loaded").current();
    assert!(set.unconnected().is_empty(), "{:?}", set.unconnected());

    AskEngine::new(home, llm)
        .with_mcp_config(&toml)
        .start_mcp()
        .await;
    assert_eq!(spawn_count(&log), 1, "the server in the file can start");
}

/// #14169 fix 3: the sandbox holds only the allow list; an unlisted file or
/// directory is not copied, and `config.toml` keeps no `[mcp]`, memory,
/// project path or secret value. Fix 2: the sandbox root ignores itself.
#[tokio::test]
async fn the_sandbox_copies_only_the_allow_list() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let config = concat!(
        "id = \"izzie\"\n",
        "project_dir = \"/PROJECT-DIR\"\n",
        "[ask]\nmodel = \"scripted-model\"\nbase_url = \"http://SECRET-URL\"\n",
        "api_key = \"SECRET-KEY\"\n",
        "[memory]\npalace = \"MEMORY-PALACE\"\n",
        "[[mcp.servers]]\nname = \"x\"\n[mcp.servers.env]\nTOKEN = \"SECRET-ENV\"\n",
    );
    std::fs::write(home.config_path(), config).expect("write config");
    let unlisted = [
        "config.toml.bak",
        ".env",
        "agents/a.md",
        ".trusty-agents/state",
        "okg/doc.md",
        "attachments/file.txt",
    ];
    for rel in unlisted {
        let path = home.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "UNLISTED-SECRET").expect("write unlisted");
    }
    seed(&home, &[("Hello?", "Hi.")]);

    let seen = Arc::new(Mutex::new(None));
    let (probe, keep) = (home.path().to_path_buf(), Arc::clone(&seen));
    let llm = Arc::new(Scripted::new(vec![text("Hi again.")]).on_call(move || {
        let [root] = sandboxes(&probe).try_into().expect("one sandbox");
        let copy = root.join("izzie");
        let files: Vec<PathBuf> = snapshot(&copy).into_keys().collect();
        let config = std::fs::read_to_string(copy.join("config.toml")).unwrap_or_default();
        let ignore = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
        *keep.lock().expect("lock") = Some((files, config, ignore));
    }));
    harness(&home, &llm)
        .replay(&case(0), &Kept::default())
        .await
        .expect("replay");

    let (files, config, ignore) = seen.lock().expect("lock").clone().expect("the model ran");
    for rel in unlisted {
        assert!(
            !files.contains(&PathBuf::from(rel)),
            "copied an unlisted file: {rel} in {files:?}"
        );
    }
    // #14169: with no `okg/` in the sandbox, the engine never calls search.
    assert!(home.okg_dir().is_dir(), "the real home has no OKG");
    assert!(
        !files.iter().any(|f| f.starts_with("okg")),
        "the sandbox has an okg/ folder: {files:?}"
    );
    assert!(
        files.contains(&PathBuf::from("instructions.md")),
        "{files:?}"
    );
    for hidden in ["SECRET", "mcp", "MEMORY-PALACE", "PROJECT-DIR"] {
        assert!(
            !config.contains(hidden),
            "the sandbox config kept {hidden}: {config}"
        );
    }
    assert!(config.contains("local/llama3.2:3b"), "{config}");
    assert!(!config.contains("scripted-model"), "{config}");
    assert_eq!(ignore, "*\n", "the sandbox carries no .gitignore");
}

/// #14169 fix 2: a replay first reaps a `.replay-*` directory whose marker no
/// one holds locked (a killed run), and keeps one whose marker a live replay
/// holds and one that carries no marker.
#[tokio::test]
async fn a_stale_sandbox_is_reaped_and_a_live_one_is_kept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(&home, &[("Hello?", "Hi.")]);
    let dir = |name: &str, marker: bool| {
        let dir = home.path().join(name);
        std::fs::create_dir(&dir).expect("mkdir");
        std::fs::write(dir.join("copy.txt"), "left over").expect("write");
        if marker {
            std::fs::write(dir.join(SANDBOX_MARKER), "").expect("marker");
        }
        dir
    };
    let stale = dir(".replay-stale", true);
    let live = dir(".replay-live", true);
    let foreign = dir(".replay-foreign", false);
    let held = std::fs::File::open(live.join(SANDBOX_MARKER)).expect("open marker");
    held.lock().expect("lock marker");

    let llm = Arc::new(Scripted::new(vec![text("Hi again.")]));
    harness(&home, &llm)
        .replay(&case(0), &Kept::default())
        .await
        .expect("replay");

    assert!(!stale.exists(), "the stale sandbox was not reaped");
    assert!(live.exists(), "a live sandbox was reaped");
    assert!(
        foreign.exists(),
        "a directory without the marker was reaped"
    );
    drop(held);
}
