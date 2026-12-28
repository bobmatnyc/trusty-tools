//! The per-request usage log (#12518), offline.
//!
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt as _;
use serde_json::json;
use trusty_code::llm::{ChatMessage, ChatRequest, ChatResponse, InferenceAdapter, UsageBlock};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::request_usage::{RequestUsageLine, metered, usage_log_from, wrap};
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME};

/// The usage block trusty-common builds from a recorded Bedrock Converse
/// `usage` object: `{"inputTokens":1834,"outputTokens":212,"totalTokens":2046,
/// "cacheReadInputTokens":1536,"cacheWriteInputTokens":298}`.
fn bedrock_usage() -> UsageBlock {
    serde_json::from_value(json!({
        "prompt_tokens": 1834,
        "completion_tokens": 212,
        "total_tokens": 2046,
        "cache_read_input_tokens": 1536,
        "cache_creation_input_tokens": 298
    }))
    .expect("usage block")
}

fn with_usage(mut response: ChatResponse, usage: UsageBlock, model: &str) -> ChatResponse {
    response.usage = usage;
    response.model = model.into();
    response
}

fn request(model: &str) -> ChatRequest {
    ChatRequest::new(model, vec![ChatMessage::user("SECRET-PROMPT-TEXT")])
}

/// Every line of `path`, parsed.
fn lines(path: &Path) -> Vec<RequestUsageLine> {
    std::fs::read_to_string(path)
        .expect("usage log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("one usage line"))
        .collect()
}

fn line(index: u32, model: &str, counts: [u32; 4]) -> RequestUsageLine {
    RequestUsageLine {
        request_index: index,
        model: model.into(),
        input_tokens: counts[0],
        output_tokens: counts[1],
        cache_read_tokens: counts[2],
        cache_write_tokens: counts[3],
    }
}

const ERGO: &str = "us.anthropic.ergo-1-0";

#[tokio::test]
async fn each_request_writes_one_line_with_its_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("usage.jsonl");
    let inner = Arc::new(Scripted::new(vec![
        with_usage(text("one"), bedrock_usage(), ERGO),
        // No model in the response: the line names the requested one.
        with_usage(text("two"), UsageBlock::default(), ""),
    ]));
    let llm = wrap(inner, Some(log.clone()));

    llm.chat(&request(ERGO)).await.unwrap();
    llm.chat(&request("requested-model")).await.unwrap();

    assert_eq!(
        lines(&log),
        [
            line(0, ERGO, [1834, 212, 1536, 298]),
            line(1, "requested-model", [0, 0, 0, 0]),
        ]
    );
    let raw = std::fs::read_to_string(&log).unwrap();
    assert!(!raw.contains("SECRET-PROMPT-TEXT"), "{raw}");
    let first: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
    let mut keys: Vec<&str> = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "cache_read_tokens",
            "cache_write_tokens",
            "input_tokens",
            "model",
            "output_tokens",
            "request_index"
        ]
    );
}

#[tokio::test]
async fn a_streamed_request_logs_the_usage_its_done_event_carries() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("usage.jsonl");
    let inner = Arc::new(Scripted::new(vec![with_usage(
        text("streamed"),
        bedrock_usage(),
        ERGO,
    )]));
    let llm = wrap(inner, Some(log.clone()));

    let events: Vec<_> = llm
        .chat_stream(&request(ERGO))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(lines(&log), [line(0, ERGO, [1834, 212, 1536, 298])]);
}

#[test]
fn option_off_returns_the_adapter_unwrapped() {
    let inner: Arc<dyn InferenceAdapter> = Arc::new(Scripted::new(vec![]));
    let same = wrap(Arc::clone(&inner), None);
    assert!(
        Arc::ptr_eq(&inner, &same),
        "option off must not wrap the client"
    );
    let wrapped = wrap(Arc::clone(&inner), Some(PathBuf::from("/tmp/x.jsonl")));
    assert!(!Arc::ptr_eq(&inner, &wrapped));
    assert_eq!(wrapped.name(), inner.name());
}

#[test]
fn the_env_value_is_made_absolute_in_the_client() {
    let cwd = Path::new("/work/study");
    assert_eq!(
        usage_log_from(Some("runs/a.jsonl".into()), cwd),
        Some(PathBuf::from("/work/study/runs/a.jsonl"))
    );
    assert_eq!(
        usage_log_from(Some("/abs/a.jsonl".into()), cwd),
        Some(PathBuf::from("/abs/a.jsonl"))
    );
    assert_eq!(usage_log_from(Some("".into()), cwd), None);
    assert_eq!(usage_log_from(None, cwd), None);
}

#[tokio::test]
async fn an_ask_with_a_usage_log_writes_one_line_per_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let ledger = home.stores_dir().join("ask-usage.jsonl");
    let log = tmp.path().join("usage.jsonl");
    let llm = Arc::new(Scripted::new(vec![
        with_usage(
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
            bedrock_usage(),
            ERGO,
        ),
        with_usage(text("Here it is."), bedrock_usage(), ERGO),
    ]));
    let answer = AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_request_usage_log(Some(log.clone()))
        .ask("Find x for me")
        .await
        .unwrap();
    assert_eq!(answer, "Here it is.");
    assert_eq!(
        lines(&log),
        [
            line(0, ERGO, [1834, 212, 1536, 298]),
            line(1, ERGO, [1834, 212, 1536, 298]),
        ]
    );
    let raw = std::fs::read_to_string(&log).unwrap();
    assert!(!raw.contains("Find x"), "{raw}");
    let metered = std::fs::read_to_string(ledger).unwrap();
    let rows: Vec<serde_json::Value> = metered
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    assert_eq!(rows[0]["thread"], rows[1]["thread"]);
    assert!(!metered.contains("Find x"));
}

/// #14364: a home with no `stores/` folder records every request of its first
/// ask, in order, with no `lost` row.
#[tokio::test]
async fn a_home_without_a_stores_folder_records_every_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    std::fs::remove_dir_all(home.stores_dir()).unwrap();
    let ledger = home.stores_dir().join("ask-usage.jsonl");
    let llm = Arc::new(Scripted::new(vec![
        with_usage(
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
            bedrock_usage(),
            ERGO,
        ),
        with_usage(text("Here it is."), bedrock_usage(), ERGO),
    ]));
    let answer = AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .ask("Find x for me")
        .await
        .unwrap();
    assert_eq!(answer, "Here it is.");
    let rows = ledger_rows(&ledger);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["usage"]["request_index"], 0, "{rows:?}");
    assert_eq!(rows[1]["usage"]["request_index"], 1, "{rows:?}");
}

#[tokio::test]
async fn no_study_log_still_meters_the_assistant_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![with_usage(
        text("Here it is."),
        bedrock_usage(),
        ERGO,
    )]));
    let ledger = home.stores_dir().join("ask-usage.jsonl");
    let servers = empty_servers(&tmp);
    let names = || -> Vec<_> {
        let mut names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = names();
    let answer = AskEngine::new(home, llm)
        .with_mcp_config(servers)
        .with_thread_key(Some("thr_1234567890abcdef".into()))
        .with_request_usage_log(None)
        .ask("Anything")
        .await
        .unwrap();
    assert_eq!(answer, "Here it is.");
    assert_eq!(names(), before, "no study file is created");
    let raw = std::fs::read_to_string(ledger).unwrap();
    let row: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(row["thread"], "thr_1234567890abcdef");
    assert_eq!(row["usage"]["cache_read_tokens"], 1536);
    assert!(row["estimated_usd"].is_null());
    assert!(!raw.contains("Anything"));
    assert!(!raw.contains("Here it is."));
}

#[tokio::test]
async fn a_failed_write_answers_and_leaves_an_index_gap() {
    // #12518: the write failure is warn-only; the ask still answers and the
    // lost line shows as a gap in `request_index`.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("not-yet");
    let log = dir.join("usage.jsonl");
    let inner = Arc::new(Scripted::new(vec![
        with_usage(text("one"), bedrock_usage(), ERGO),
        with_usage(text("two"), bedrock_usage(), ERGO),
    ]));
    let llm = wrap(inner, Some(log.clone()));

    let first = llm.chat(&request(ERGO)).await;
    assert_eq!(first.unwrap().first_text().as_deref(), Some("one"));
    assert!(
        !log.exists(),
        "nothing is written under a missing directory"
    );

    std::fs::create_dir(&dir).unwrap();
    llm.chat(&request(ERGO)).await.unwrap();
    assert_eq!(lines(&log), [line(1, ERGO, [1834, 212, 1536, 298])]);
}

const THREAD: &str = "thr_1234567890abcdef";

/// Every row of a metered ledger, parsed.
fn ledger_rows(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .expect("ledger")
        .lines()
        .map(|l| serde_json::from_str(l).expect("one ledger row"))
        .collect()
}

#[tokio::test]
async fn a_metered_row_stamps_at_with_six_fraction_digits() {
    // See #12453: Python 3.9 `fromisoformat` reads at most 6 fraction digits.
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("ask-usage.jsonl");
    let inner = Arc::new(Scripted::new(vec![with_usage(
        text("one"),
        bedrock_usage(),
        ERGO,
    )]));
    let llm = metered(inner, ledger.clone(), THREAD.into());

    llm.chat(&request(ERGO)).await.unwrap();

    let rows = ledger_rows(&ledger);
    let at = rows[0]["at"].as_str().expect("at is a string");
    let fraction = at
        .strip_suffix('Z')
        .and_then(|s| s.rsplit_once('.'))
        .map(|(_, f)| f)
        .unwrap_or_else(|| panic!("no UTC fraction in {at}"));
    assert_eq!(fraction.len(), 6, "{at}");
    assert!(fraction.bytes().all(|b| b.is_ascii_digit()), "{at}");
}

#[tokio::test]
async fn a_lost_metered_write_is_counted_on_the_next_good_write() {
    // See #12453: the ask still answers, and the next ask's good write to the
    // same ledger records how many rows were lost. #14364: a file in the
    // folder's place blocks the write; a missing folder no longer does.
    let tmp = tempfile::tempdir().unwrap();
    let stores = tmp.path().join("stores");
    let ledger = stores.join("ask-usage.jsonl");
    std::fs::write(&stores, "not a folder").unwrap();
    let inner: Arc<dyn InferenceAdapter> = Arc::new(Scripted::new(vec![
        with_usage(text("one"), bedrock_usage(), ERGO),
        with_usage(text("two"), bedrock_usage(), ERGO),
        with_usage(text("three"), bedrock_usage(), ERGO),
    ]));

    let first_ask = metered(Arc::clone(&inner), ledger.clone(), THREAD.into());
    let first = first_ask.chat(&request(ERGO)).await;
    assert_eq!(first.unwrap().first_text().as_deref(), Some("one"));
    assert!(!ledger.exists(), "the stores folder is blocked");

    std::fs::remove_file(&stores).unwrap();
    let next_ask = metered(inner, ledger.clone(), THREAD.into());
    next_ask.chat(&request(ERGO)).await.unwrap();
    next_ask.chat(&request(ERGO)).await.unwrap();

    let rows = ledger_rows(&ledger);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["lost"], 1, "{rows:?}");
    assert_eq!(rows[0]["thread"], THREAD);
    assert!(rows[1].get("lost").is_none(), "{rows:?}");
    assert_eq!(rows[1]["usage"]["request_index"], 0);
    assert!(rows[2].get("lost").is_none(), "the count resets: {rows:?}");
}
