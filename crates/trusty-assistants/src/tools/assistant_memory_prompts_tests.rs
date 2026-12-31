//! #14051: the bound memory tools never list or forget the `prompts` room.
//!
//! Why: tm's prompt capture writes palace `owner-profile`, room `prompts`; an
//! assistant bound to that palace got tm's prompts from `memory_list` and could
//! forget them, since trusty-memory leaves the room out of recall only.
//! What: a `uds_mock` daemon holding one own fact and two captured prompts,
//! whose `memory_list` honours `room`, `tag` and `limit` as the daemon does and
//! cuts its reply at the daemon's byte ceiling ([`uds_mock::byte_capped`]),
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

/// The `(method, params)` calls a mock daemon received.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A daemon over `rows` that records each `(method, params)` it receives.
async fn daemon(rows: Rows, calls: Calls) -> uds_mock::MockMemoryDaemon {
    daemon_honouring_full(rows, calls, |_| true).await
}

/// [`daemon`], ignoring `full` in a list whose arguments `honours` rejects.
async fn daemon_honouring_full(
    rows: Rows,
    calls: Calls,
    honours: fn(&Value) -> bool,
) -> uds_mock::MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, params: Value| {
        let (rows, calls, method) = (rows.clone(), calls.clone(), method.to_string());
        Box::pin(async move {
            // #13892: asked before each call; the counts below are of the calls.
            if method == "palace_list" {
                return Ok(json!({ "palaces": [PALACE] }));
            }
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
                    let mut asked = params.clone();
                    if !honours(&params) {
                        asked["full"] = json!(false);
                    }
                    // #14051: the real daemon cuts the reply here.
                    Ok(uds_mock::byte_capped(&asked, out))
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
fn methods(calls: &Calls) -> Vec<String> {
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
        let mut answer = reply.clone();
        // #13892: the palace is there; only the lookup is unreadable.
        answer["palaces"] = json!([PALACE]);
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

/// `prompts` captured prompts, then `facts` own facts of `width` characters.
/// The last prompt's id is [`prompt_id`]`(prompts - 1)`.
fn crowded(prompts: u64, facts: u64, width: usize) -> Rows {
    let tags = || vec!["prompt-capture".to_string()];
    let captured = (0..prompts).map(|n| {
        let text = format!("tm prompt {n}");
        (prompt_id(n), "prompts".to_string(), tags(), text)
    });
    let own = (0..facts).map(|n| {
        let id = format!("7b0c1f2e-0000-4000-a000-{n:012x}");
        let text = format!("{FACT} {n:0width$}");
        (id, "general".to_string(), tags(), text)
    });
    Arc::new(Mutex::new(captured.chain(own).collect()))
}

/// The drawer id of [`crowded`]'s prompt `n`.
fn prompt_id(n: u64) -> String {
    format!("7b0c1f2e-0000-4000-9000-{n:012x}")
}

/// `tool` with `args` on the ta tool path and on the ask's own-palace tools.
async fn on_both_paths(socket: &Path, tool: &str, args: &Value) -> [(&'static str, ToolResult); 2] {
    let bound = run_in_policy(socket, &policy(), tool, args.clone(), Replaces::Refused).await;
    let ask = execute_in_palace(socket, "assistant", PALACE, tool, args.clone()).await;
    [("bound", bound), ("ask", ask)]
}

/// The error message of `result`; a success is a test failure.
fn refusal(path: &str, result: ToolResult) -> String {
    match result {
        ToolResult::Error { message, .. } => message,
        ToolResult::Success(text) => {
            let head: String = text.chars().take(200).collect();
            panic!("{path}: expected an error, got {head}")
        }
    }
}

/// Why: #14051 — the room tests hold only while the mock cuts a reply as the
/// daemon does: under 48 KiB, flagged, and whole only for `full: true`.
#[test]
fn the_mock_cuts_a_reply_at_the_daemons_ceiling() {
    let drawers: Vec<Value> = (0..7_000)
        .map(|n| json!({ "drawer_id": prompt_id(n) }))
        .collect();
    let reply = json!({ "drawers": drawers });
    let cut = uds_mock::byte_capped(&json!({}), reply.clone());
    let kept = cut["drawers"].as_array().map_or(0, Vec::len);
    assert!(kept > 1 && kept < 7_000, "{kept}");
    assert!(cut.to_string().len() <= 49_152);
    assert_eq!(cut["truncated"], json!(true));
    assert_eq!(cut["withheld"], json!(7_000 - kept));
    let whole = uds_mock::byte_capped(&json!({ "full": true }), reply);
    assert_eq!(whole["drawers"].as_array().map(Vec::len), Some(7_000));
    assert_eq!(whole["truncated"], json!(false));
}

/// Why: #14051 — with 7,000 prompts the lookup without `full` read a few
/// hundred, so the list hid every own drawer. All fifteen are listed, and no
/// prompt.
#[tokio::test]
async fn a_list_past_the_reply_ceiling_shows_every_own_drawer_and_no_prompt() {
    let daemon = daemon(crowded(7_000, 15, 2), Arc::default()).await;
    for (path, result) in on_both_paths(daemon.socket(), "memory_list", &json!({})).await {
        let text = match result {
            ToolResult::Success(text) => text,
            ToolResult::Error { message, .. } => panic!("{path}: {message}"),
        };
        let listed = listed(&text);
        assert_eq!(listed.len(), 15, "{path}: {listed:?}");
        assert!(listed.iter().all(|t| t.starts_with(FACT)), "{path}");
    }
}

/// Why: #14051 — a prompt the cut lookup withheld was forgettable. The last of
/// 7,000 is refused on both paths, nothing is sent, and it stays.
#[tokio::test]
async fn a_forget_of_a_prompt_past_the_reply_ceiling_is_refused() {
    let (rows, calls) = (crowded(7_000, 1, 2), Arc::default());
    let daemon = daemon(Arc::clone(&rows), Arc::clone(&calls)).await;
    let args = json!({ "drawer_id": prompt_id(6_999) });
    for (path, result) in on_both_paths(daemon.socket(), "memory_forget", &args).await {
        let message = refusal(path, result);
        assert!(message.contains(NOT_IN_PALACE), "{path}: {message}");
    }
    assert!(!methods(&calls).contains(&"memory_forget".to_string()));
    assert_eq!(rows.lock().expect("rows").len(), 7_001);
}

/// Why: #14051 — a prompts lookup the daemon cut even so is no exclusion set:
/// the list is an error that says so, never an empty or partial page, and the
/// list itself is not sent.
#[tokio::test]
async fn a_list_on_a_cut_prompts_lookup_is_a_clear_error() {
    let calls = Arc::default();
    let daemon = daemon_honouring_full(crowded(7_000, 15, 2), Arc::clone(&calls), |_| false).await;
    for (path, result) in on_both_paths(daemon.socket(), "memory_list", &json!({})).await {
        let message = refusal(path, result);
        assert!(message.contains("cut short"), "{path}: {message}");
    }
    assert_eq!(methods(&calls), ["memory_list", "memory_list"]);
}

/// Why: #14051 — on a cut prompts lookup a forget cannot tell a prompt from an
/// own drawer, so neither is forgotten and the error says why.
#[tokio::test]
async fn a_forget_on_a_cut_prompts_lookup_deletes_nothing() {
    let (rows, calls) = (crowded(7_000, 1, 2), Arc::default());
    let daemon = daemon_honouring_full(Arc::clone(&rows), Arc::clone(&calls), |_| false).await;
    let own = "7b0c1f2e-0000-4000-a000-000000000000".to_string();
    for id in [prompt_id(6_999), own] {
        let args = json!({ "drawer_id": id });
        for (path, result) in on_both_paths(daemon.socket(), "memory_forget", &args).await {
            let message = refusal(path, result);
            assert!(message.contains("cut short"), "{path} {id}: {message}");
        }
    }
    assert!(!methods(&calls).contains(&"memory_forget".to_string()));
    assert_eq!(rows.lock().expect("rows").len(), 7_001);
}

/// Why: #14051 — a whole lookup but a cut list: the page can be all prompts,
/// so dropping them would read as "nothing saved". It is an error instead.
#[tokio::test]
async fn a_cut_list_page_is_a_clear_error() {
    let rows = crowded(2, 100, 2_000);
    let honours = |params: &Value| params["room"] == json!("prompts");
    let daemon = daemon_honouring_full(rows, Arc::default(), honours).await;
    for (path, result) in on_both_paths(daemon.socket(), "memory_list", &json!({})).await {
        let message = refusal(path, result);
        assert!(message.contains("cut short"), "{path}: {message}");
    }
}

/// Why: #14051 — reading the list whole must not send the model an unbounded
/// page: own drawers over the daemon's 48 KiB are cut here, and the counts are
/// of own drawers only.
#[tokio::test]
async fn a_long_own_page_is_cut_to_the_ceiling_and_says_how_much_is_missing() {
    let daemon = daemon(crowded(2, 100, 2_000), Arc::default()).await;
    let args = json!({ "limit": 100 });
    for (path, result) in on_both_paths(daemon.socket(), "memory_list", &args).await {
        let text = match result {
            ToolResult::Success(text) => text,
            ToolResult::Error { message, .. } => panic!("{path}: {message}"),
        };
        let reply: Value = serde_json::from_str(&text).expect("json");
        let page = &reply["result"];
        let shown = listed(&text).len();
        assert!(shown > 0 && shown < 100, "{path}: {shown}");
        assert!(page.to_string().len() <= 49_152, "{path}");
        assert_eq!(page["truncated"], json!(true), "{path}");
        assert_eq!(page["returned"], json!(shown), "{path}");
        assert_eq!(page["withheld"], json!(100 - shown), "{path}");
    }
}
