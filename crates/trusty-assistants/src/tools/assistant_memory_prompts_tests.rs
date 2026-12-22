//! #14051: the bound memory tools never list or forget the `prompts` room.
//!
//! Why: tm's prompt capture writes palace `owner-profile`, room `prompts`; an
//! assistant bound to that palace got tm's prompts from `memory_list` and could
//! forget them, since trusty-memory leaves the room out of recall only.
//! What: a `uds_mock` daemon holding one own fact and two captured prompts,
//! whose `memory_list` honours `room`, `tag` and `limit` as the daemon does,
//! driven through `run_in_policy` (the ta tool path) and `execute_in_palace`
//! (the ask's own-palace tools).
//! Test: this module IS the test surface.

use super::super::{Replaces, ToolResult, execute_in_palace, run_in_policy};
use super::*;
use crate::uds_mock::{self, RpcError};
use std::sync::{Arc, Mutex};

/// The palace tm's prompt capture writes to, bound as the own palace.
const PALACE: &str = "owner-profile";
/// The own fact, in the default room.
const FACT: &str = "Prefers short replies";
/// The own fact's drawer id.
const FACT_ID: &str = "7b0c1f2e-0000-4000-8000-000000000001";
/// The captured prompts' drawer ids, in the `prompts` room.
const PROMPT_IDS: [&str; 2] = [
    "7b0c1f2e-0000-4000-8000-0000000000a1",
    "7b0c1f2e-0000-4000-8000-0000000000a2",
];

/// `(drawer id, room, tags, text)` rows of the mock daemon.
type Rows = Arc<Mutex<Vec<(String, String, Vec<String>, String)>>>;

/// One fact and two prompts; the prompts sort first, as recent drawers can.
fn rows() -> Rows {
    let prompt = |id: &str, n: u8| {
        let tags = vec!["prompt-capture".to_string()];
        (
            id.to_string(),
            "prompts".into(),
            tags,
            format!("tm prompt {n}"),
        )
    };
    Arc::new(Mutex::new(vec![
        prompt(PROMPT_IDS[0], 1),
        prompt(PROMPT_IDS[1], 2),
        (
            FACT_ID.into(),
            "general".into(),
            vec!["prompt-capture".into()],
            FACT.into(),
        ),
    ]))
}

/// A daemon over `rows` that records each `(method, params)` it receives.
async fn daemon(rows: Rows, calls: Arc<Mutex<Vec<(String, Value)>>>) -> uds_mock::MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, params: Value| {
        let (rows, calls, method) = (rows.clone(), calls.clone(), method.to_string());
        Box::pin(async move {
            let mut rows = rows.lock().map_err(|_| RpcError::internal("poisoned"))?;
            let mut seen = calls.lock().map_err(|_| RpcError::internal("poisoned"))?;
            seen.push((method.clone(), params.clone()));
            match method.as_str() {
                "memory_list" => {
                    let room = params["room"].as_str().map(|r| r.trim().to_lowercase());
                    let tag = params["tag"].as_str();
                    let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                    let drawers: Vec<Value> = rows
                        .iter()
                        .filter(|r| room.as_deref().is_none_or(|room| r.1 == room))
                        .filter(|r| tag.is_none_or(|t| r.2.iter().any(|x| x == t)))
                        .take(limit)
                        .map(|r| json!({"drawer_id": r.0, "content": r.3, "tags": r.2}))
                        .collect();
                    let mut out = json!({ "palace": params["palace"], "drawers": drawers });
                    if params["hide_retired"] == json!(true) {
                        out["hide_retired"] = json!(true);
                    }
                    Ok(out)
                }
                "memory_forget" => {
                    let id = params["drawer_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_lowercase();
                    let before = rows.len();
                    rows.retain(|r| r.0 != id);
                    let status = if rows.len() < before {
                        "deleted"
                    } else {
                        "not_found"
                    };
                    Ok(json!({ "status": status, "drawer_id": id }))
                }
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await
}

/// The bound policy of an assistant whose own palace is [`PALACE`].
fn policy() -> MemoryPolicy {
    MemoryPolicy {
        assistant_id: "assistant".into(),
        namespace: PALACE.into(),
        revision: "r".into(),
        cross_palace_query: false,
        reached: None,
    }
}

/// The text of every row the tool result `text` lists.
fn listed(text: &str) -> Vec<String> {
    let reply: Value = serde_json::from_str(text).unwrap_or_default();
    let page = if reply["result"].is_object() {
        &reply["result"]
    } else {
        &reply
    };
    ["drawers", "results"]
        .iter()
        .filter_map(|k| page[*k].as_array())
        .flatten()
        .filter_map(|r| r["content"].as_str().map(str::to_string))
        .collect()
}

/// The methods `calls` received, in order.
fn methods(calls: &Arc<Mutex<Vec<(String, Value)>>>) -> Vec<String> {
    calls
        .lock()
        .expect("calls")
        .iter()
        .map(|c| c.0.clone())
        .collect()
}

/// Why: #14051 criterion 1 — whatever tag, wing or limit the model passes, a
/// list on the ta tool path and on the ask's own-palace tools shows the own
/// fact and no captured prompt. The prompts sort first, so a page of one
/// shows the fact only because the list was widened by the prompts' count.
#[tokio::test]
async fn a_list_never_returns_a_prompts_drawer_whatever_its_arguments() {
    let calls = Arc::default();
    let daemon = daemon(rows(), Arc::clone(&calls)).await;
    let variants = [
        json!({}),
        json!({ "tag": "prompt-capture" }),
        json!({ "wing": "default" }),
        json!({ "limit": 1 }),
    ];
    for args in variants {
        let bound = run_in_policy(
            daemon.socket(),
            &policy(),
            "memory_list",
            args.clone(),
            Replaces::Refused,
        )
        .await;
        let ask = execute_in_palace(
            daemon.socket(),
            "assistant",
            PALACE,
            "memory_list",
            args.clone(),
        )
        .await;
        for (path, result) in [("bound", bound), ("ask", ask)] {
            let text = match result {
                ToolResult::Success(text) => text,
                ToolResult::Error { message, .. } => panic!("{path} {args}: {message}"),
            };
            assert_eq!(listed(&text), [FACT], "{path} {args}: {text}");
        }
    }
}

/// Why: #14051 criterion 1 — a list that names the `prompts` room, in any
/// case or padding, answers nothing with a plain note and reaches no daemon.
#[tokio::test]
async fn a_list_naming_the_prompts_room_returns_nothing_and_calls_no_daemon() {
    let calls = Arc::default();
    let daemon = daemon(rows(), Arc::clone(&calls)).await;
    for room in ["prompts", " Prompts ", "PROMPTS"] {
        let args = json!({ "room": room });
        let bound = run_in_policy(
            daemon.socket(),
            &policy(),
            "memory_list",
            args.clone(),
            Replaces::Refused,
        )
        .await;
        let ask =
            execute_in_palace(daemon.socket(), "assistant", PALACE, "memory_list", args).await;
        for result in [bound, ask] {
            assert!(
                matches!(&result, ToolResult::Success(text) if text == PROMPTS_NOT_LISTED),
                "{room}: {result:?}"
            );
        }
    }
    assert!(methods(&calls).is_empty(), "{:?}", methods(&calls));
}

/// Why: #14051 criterion 2 — a forget of a captured prompt, by its listed id
/// or another spelling of the same UUID, is refused before any delete is
/// sent, on the ta tool path and on the ask's forget, and the prompt stays.
/// The own fact is still forgotten.
#[tokio::test]
async fn a_forget_of_a_prompts_drawer_is_refused_and_leaves_it() {
    let rows = rows();
    let calls = Arc::default();
    let daemon = daemon(Arc::clone(&rows), Arc::clone(&calls)).await;
    let simple = PROMPT_IDS[1].replace('-', "").to_uppercase();
    for id in [PROMPT_IDS[0], PROMPT_IDS[1], simple.as_str()] {
        let args = json!({ "drawer_id": id });
        let bound = run_in_policy(
            daemon.socket(),
            &policy(),
            "memory_forget",
            args.clone(),
            Replaces::Refused,
        )
        .await;
        let ask =
            execute_in_palace(daemon.socket(), "assistant", PALACE, "memory_forget", args).await;
        for result in [bound, ask] {
            let message = match result {
                ToolResult::Error { message, .. } => message,
                ToolResult::Success(text) => panic!("{id}: a prompt was forgotten: {text}"),
            };
            assert!(message.contains(NOT_IN_PALACE), "{id}: {message}");
            assert!(message.contains("prompts room"), "{id}: {message}");
        }
    }
    assert!(!methods(&calls).contains(&"memory_forget".to_string()));
    assert_eq!(rows.lock().expect("rows").len(), 3, "a prompt was removed");

    let forgot = run_in_policy(
        daemon.socket(),
        &policy(),
        "memory_forget",
        json!({ "drawer_id": FACT_ID }),
        Replaces::Refused,
    )
    .await;
    assert!(matches!(forgot, ToolResult::Success(_)), "{forgot:?}");
    assert_eq!(rows.lock().expect("rows").len(), 2);
}

/// Why: #14051 — a prompts lookup the daemon answered in a shape that cannot
/// be read fails closed: no list and no forget runs on a guess.
#[tokio::test]
async fn an_unreadable_prompts_lookup_lists_nothing() {
    for reply in [
        json!({ "palace": PALACE }),
        json!({ "drawers": [{ "content": "no id" }] }),
    ] {
        assert!(prompt_ids(&reply).is_err(), "{reply}");
        let answer = reply.clone();
        let daemon = uds_mock::spawn(move |_: &str, _: Value| {
            let answer = answer.clone();
            Box::pin(async move { Ok(answer) })
        })
        .await;
        for tool in ["memory_list", "memory_forget"] {
            let args = json!({ "drawer_id": FACT_ID });
            let result =
                run_in_policy(daemon.socket(), &policy(), tool, args, Replaces::Refused).await;
            assert!(
                matches!(result, ToolResult::Error { .. }),
                "{tool} {reply}: {result:?}"
            );
        }
    }
}

/// Why: #14051 — the prompts room grows with every captured prompt. Once it
/// held 10,000 drawers the capped lookup failed every list and forget. With
/// 10,002 prompts, the two fixed ones sorting past the old cap, a list on both
/// paths still shows the own fact only, those prompts stay unforgettable, and
/// the own fact is still forgotten.
#[tokio::test]
async fn a_prompts_room_of_ten_thousand_drawers_still_lists_and_forgets() {
    let rows = rows();
    let bulk = (0..10_000u64).map(|n| {
        let id = format!("7b0c1f2e-0000-4000-9000-{n:012x}");
        let tags = vec!["prompt-capture".to_string()];
        (id, "prompts".to_string(), tags, format!("bulk {n}"))
    });
    rows.lock().expect("rows").splice(0..0, bulk);
    let calls = Arc::default();
    let daemon = daemon(Arc::clone(&rows), Arc::clone(&calls)).await;
    for args in [json!({}), json!({ "limit": 1 })] {
        let bound = run_in_policy(
            daemon.socket(),
            &policy(),
            "memory_list",
            args.clone(),
            Replaces::Refused,
        )
        .await;
        let ask = execute_in_palace(
            daemon.socket(),
            "assistant",
            PALACE,
            "memory_list",
            args.clone(),
        )
        .await;
        for (path, result) in [("bound", bound), ("ask", ask)] {
            let text = match result {
                ToolResult::Success(text) => text,
                ToolResult::Error { message, .. } => panic!("{path} {args}: {message}"),
            };
            assert_eq!(listed(&text), [FACT], "{path} {args}");
        }
    }
    for id in PROMPT_IDS {
        let args = json!({ "drawer_id": id });
        let bound = run_in_policy(
            daemon.socket(),
            &policy(),
            "memory_forget",
            args.clone(),
            Replaces::Refused,
        )
        .await;
        let ask =
            execute_in_palace(daemon.socket(), "assistant", PALACE, "memory_forget", args).await;
        for result in [bound, ask] {
            assert!(
                matches!(&result, ToolResult::Error { message, .. } if message.contains(NOT_IN_PALACE)),
                "{id}: {result:?}"
            );
        }
    }
    assert!(!methods(&calls).contains(&"memory_forget".to_string()));
    let forgot = run_in_policy(
        daemon.socket(),
        &policy(),
        "memory_forget",
        json!({ "drawer_id": FACT_ID }),
        Replaces::Refused,
    )
    .await;
    assert!(matches!(forgot, ToolResult::Success(_)), "{forgot:?}");
    assert_eq!(rows.lock().expect("rows").len(), 10_002);
}
