//! The sandbox-only fixture tool layer (#14169).
//!
//! Why: a parity rerun must offer the real tool list and answer each call from
//! a verified recording, with no real executor reachable.
//! What: the sandbox gate, the loader's refusals, each answer kind, the OKG
//! copy search, and one scripted ask whose tool result comes from the fixture.
//! Test: this module IS the test surface.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::fixture_tools::{
    FIXTURE_UNREADABLE, Fixture, NO_RECORD, PENDING_APPROVAL, RecordedRead, TOOL_FIXTURE_ENV,
    fixture_path, load, okg_lines, registry,
};
use crate::ask::{AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME};
use crate::channels::credentials::test_env::EnvVarGuard;

/// A recorded result no live tool could produce.
const RECORDED: &str = "FIXTURE-RESULT-14169";

/// A function schema named `name`, as a registry lists it.
fn schema(name: &str) -> Value {
    json!({"type": "function", "function": {"name": name, "description": "d", "parameters": {"type": "object"}}})
}

/// A verified read of `tool` with `args` answering `result`.
fn read(tool: &str, args: Value, result: &str, error: bool) -> RecordedRead {
    RecordedRead {
        tool: tool.into(),
        args,
        result: result.into(),
        error,
        verified: true,
    }
}

/// The text of a success, or the message of an error, and which it was.
async fn run(reg: &ToolRegistry, name: &str, args: Value) -> (bool, String) {
    assert!(reg.contains(name), "{name} is not registered");
    match reg.dispatch(name, args).await {
        ToolResult::Success { text, .. } => (true, text),
        ToolResult::Error { message, .. } => (false, message),
    }
}

/// Why: a live assistant never replays; only `TRUSTY_SANDBOX=1` admits a fixture.
#[test]
fn the_fixture_is_honoured_only_in_a_sandbox() {
    let file = Some(OsStr::new("/sandbox/fixture.json"));
    assert_eq!(
        fixture_path(Some(OsStr::new("1")), file),
        Some(Ok(Path::new("/sandbox/fixture.json").to_path_buf()))
    );
    for sandbox in [None, Some("0"), Some("yes")] {
        assert_eq!(fixture_path(sandbox.map(OsStr::new), file), None);
        let empty = fixture_path(sandbox.map(OsStr::new), Some(OsStr::new("")));
        assert_eq!(empty, None);
    }
    assert_eq!(fixture_path(Some(OsStr::new("1")), None), None);
    // #14169: fixture mode on with an empty path is unusable, not off.
    let empty = fixture_path(Some(OsStr::new("1")), Some(OsStr::new("")));
    assert!(matches!(empty, Some(Err(_))), "{empty:?}");
}

/// Why: an unverified read, a wrong version or a broken file must not let
/// any tool run, and must not fall back to the real tools.
#[tokio::test]
async fn an_unverified_or_unreadable_fixture_refuses_every_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("fixture.json");
    for body in [
        json!({"version": 1, "case": "q01", "reads": [{"tool": "t", "args": {}, "result": "r", "verified": false}]}),
        json!({"version": 2, "case": "q01"}),
        json!({"version": 1, "case": "q01", "extra": true}),
    ] {
        std::fs::write(&path, body.to_string()).expect("write");
        assert!(load(&path).is_err(), "{body}");
    }
    assert!(load(&tmp.path().join("absent.json")).is_err());
    let reg = registry(&[schema("mail_search")], None, tmp.path());
    assert_eq!(
        run(&reg, "mail_search", json!({})).await,
        (false, FIXTURE_UNREADABLE.into())
    );
}

/// Why: each answer kind — a recorded read (and a recorded error), a write,
/// and a call nothing recorded.
#[tokio::test]
async fn a_recorded_read_is_replayed_and_a_write_is_pending() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fixture = Fixture {
        version: 1,
        case: "q10".into(),
        reads: vec![
            read(
                "mail_search",
                json!({"query": "a", "max": 5}),
                RECORDED,
                false,
            ),
            read("mail_search", json!({"query": "gone"}), "not found", true),
        ],
        writes: vec!["send_email".into()],
    };
    let schemas = [schema("mail_search"), schema("send_email")];
    let reg = registry(&schemas, Some(fixture), tmp.path());
    // Key order is not part of the match.
    let same = run(&reg, "mail_search", json!({"max": 5, "query": "a"})).await;
    assert_eq!(same, (true, RECORDED.into()));
    let failed = run(&reg, "mail_search", json!({"query": "gone"})).await;
    assert_eq!(failed, (false, "not found".into()));
    let other = run(&reg, "mail_search", json!({"query": "b"})).await;
    assert_eq!(other, (false, NO_RECORD.into()));
    let sent = run(&reg, "send_email", json!({"to": "x"})).await;
    assert_eq!(sent, (true, PENDING_APPROVAL.into()));
}

/// Why: a tool that both reads and writes (`own_calendar`) replays its
/// recorded read and answers any other call as a pending write.
#[tokio::test]
async fn a_recorded_read_wins_over_the_write_answer_of_the_same_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fixture = Fixture {
        version: 1,
        case: "q04".into(),
        reads: vec![read(
            "own_calendar",
            json!({"action": "list"}),
            RECORDED,
            false,
        )],
        writes: vec!["own_calendar".into()],
    };
    let reg = registry(&[schema("own_calendar")], Some(fixture), tmp.path());
    let listed = run(&reg, "own_calendar", json!({"action": "list"})).await;
    assert_eq!(listed, (true, RECORDED.into()));
    let created = run(&reg, "own_calendar", json!({"action": "create"})).await;
    assert_eq!(created, (true, PENDING_APPROVAL.into()));
}

/// Why: the model must see the same tool list a live ask offers.
#[test]
fn every_offered_tool_is_replaced_and_keeps_its_schema() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let schemas = vec![schema("a_tool"), schema("b_tool"), json!({"no": "name"})];
    let reg = registry(&schemas, None, tmp.path());
    assert_eq!(reg.schemas(), schemas[..2].to_vec());
}

/// Why: memory comes from the as-of copy in the sandbox home, nowhere else.
#[test]
fn okg_search_reads_the_sandbox_copy_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let okg = tmp.path().join("okg");
    std::fs::create_dir_all(okg.join("people")).expect("mkdir");
    std::fs::write(
        okg.join("people/ann.md"),
        "# Ann\nAnn likes the Garden plan.\n",
    )
    .expect("write");
    std::fs::write(okg.join("people/ann.txt"), "garden plan in a txt file\n").expect("write");
    std::fs::write(tmp.path().join("outside.md"), "garden plan outside\n").expect("write");
    let hits = okg_lines(&okg, "garden PLAN").expect("search");
    assert_eq!(hits, "people/ann.md:2: Ann likes the Garden plan.");
    assert!(
        okg_lines(&okg, "nothing here")
            .expect("search")
            .starts_with("no OKG line")
    );
    assert!(okg_lines(&okg, "  ").is_err());
}

/// Why: #14169 — a missing, unreadable or over-bound copy must not answer
/// "no match", which the model would report as "no record".
#[test]
fn okg_search_fails_closed_on_a_missing_or_partial_copy() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(okg_lines(&tmp.path().join("absent"), "garden").is_err());
    let okg = tmp.path().join("okg");
    std::fs::create_dir_all(&okg).expect("mkdir");
    std::fs::write(okg.join("a.md"), "Ann likes the garden.\n").expect("write");
    // Not UTF-8, so it cannot be read as text.
    std::fs::write(okg.join("b.md"), [0xff_u8, 0xfe, 0x00]).expect("write");
    assert!(okg_lines(&okg, "nothing here").is_err());
    let hits = okg_lines(&okg, "garden").expect("search");
    assert!(hits.starts_with("a.md:1: Ann likes the garden."), "{hits}");
    assert!(hits.ends_with("(1 OKG files were not read)"), "{hits}");
    std::fs::remove_file(okg.join("b.md")).expect("rm");
    // 401 files: the one past the bound is not read.
    for n in 0..400 {
        std::fs::write(okg.join(format!("f{n:03}.md")), "filler\n").expect("write");
    }
    let past = okg_lines(&okg, "nothing here").expect_err("past the bound");
    assert!(past.contains("1 OKG files were not read"), "{past}");
}

/// Why: #14169 — an empty fixture path in a sandbox must refuse every tool,
/// never run the sandbox's real ones.
#[tokio::test]
#[serial_test::serial]
async fn an_empty_fixture_path_in_a_sandbox_refuses_every_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let args = json!({"query": "garden"});
    let _sandbox = EnvVarGuard::set("TRUSTY_SANDBOX", "1");
    let _fixture = EnvVarGuard::set(TOOL_FIXTURE_ENV, "");
    let script = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, args),
        text("I could not look."),
    ]));
    let llm: Arc<dyn trusty_code::llm::InferenceAdapter> = script.clone();
    AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("What did we decide about the garden?")
        .await
        .expect("the ask answers");
    let requests = script.requests();
    let last = serde_json::to_string(&requests.last().expect("a request").messages).expect("json");
    assert!(
        last.contains(FIXTURE_UNREADABLE),
        "the real okg_search ran: {last}"
    );
}

/// Why: end to end — in a sandbox naming a fixture, the model's tool call is
/// answered by the recording, never by the live `okg_search`.
#[tokio::test]
#[serial_test::serial]
async fn an_ask_in_a_sandbox_answers_from_the_fixture() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let args = json!({"query": "garden"});
    let path = tmp.path().join("fixture.json");
    let body = json!({"version": 1, "case": "q01", "reads": [
        {"tool": OKG_SEARCH_TOOL_NAME, "args": args, "result": RECORDED, "verified": true}]});
    std::fs::write(&path, body.to_string()).expect("write fixture");
    let _sandbox = EnvVarGuard::set("TRUSTY_SANDBOX", "1");
    let _fixture = EnvVarGuard::set(TOOL_FIXTURE_ENV, path.to_str().expect("utf-8 path"));
    let script = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, args),
        text("The garden is planned."),
    ]));
    let llm: Arc<dyn trusty_code::llm::InferenceAdapter> = script.clone();
    AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("What did we decide about the garden?")
        .await
        .expect("the ask answers");
    let requests = script.requests();
    let last = serde_json::to_string(&requests.last().expect("a request").messages).expect("json");
    assert!(
        last.contains(RECORDED),
        "the recorded result did not reach the model"
    );
}
