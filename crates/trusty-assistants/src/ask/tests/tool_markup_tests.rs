//! Call markup the model wrote as text never reaches the answer (#14169).
//!
//! Why: a local model with no server-side call parser wrote a Qwen-style
//! `<tool_call>` block as its reply text, and the engine printed it.
//! What: two scripted asks through [`AskEngine`] (prose then markup, markup
//! only), and the pure [`stripped`] rule on its own. The engine tests fail on
//! a build without the guard: the answer carries the markup verbatim.
//! Test: this module IS the test surface.

use std::sync::Arc;

use super::{Scripted, empty_servers, instance, text};
use crate::ask::tool_markup::{STEP_NOT_RUN, stripped};
use crate::ask::{AskEngine, AskOrigin, TurnLog};

/// The shape a local Qwen wrote in the first parity run: XML call, no JSON.
const QWEN_CALL: &str = "<tool_call>\n<function=delegate_to_agent>\n<parameter=agent_name>\n\
                         research\n</parameter>\n<parameter=task>\nlook it up\n</parameter>\n\
                         </function>\n</tool_call>";

/// Prose a reply may open with before the markup.
const PROSE: &str = "One name that fits a grey cat is Miso.";

/// One plain owner ask answered by `reply`; the answer and the logged answer.
async fn ask_with(reply: &str) -> (String, Option<String>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let answer = AskEngine::new(home.clone(), Arc::new(Scripted::new(vec![text(reply)])))
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("Suggest a name for a grey cat.")
        .await
        .expect("the ask answers");
    let logged = TurnLog::for_home(&home)
        .read()
        .expect("read the turn log")
        .last()
        .map(|t| t.answer.clone());
    (answer, logged)
}

/// Neither form of call markup is in `answer`.
fn assert_no_markup(answer: &str) {
    for tag in ["<tool_call>", "</tool_call>", "<function=", "<parameter="] {
        assert!(!answer.contains(tag), "{tag} reached the answer: {answer}");
    }
}

/// Why: #14169 findings section 4 — q07's answer was one line of prose and a
/// raw Qwen call. Fails before the guard: the markup is in the answer.
#[tokio::test]
async fn markup_after_prose_is_removed_and_the_step_named() {
    let (answer, logged) = ask_with(&format!("{PROSE}\n\n{QWEN_CALL}")).await;
    assert_no_markup(&answer);
    assert_eq!(answer, format!("{PROSE}\n\n{STEP_NOT_RUN}"));
    // #14169: the turn log replays the same clean answer to the next ask.
    assert_eq!(logged.as_deref(), Some(answer.as_str()));
}

/// Why: #14169 — a reply of markup alone must not become an empty or raw answer.
/// Fails before the guard: the answer is the markup itself.
#[tokio::test]
async fn an_answer_of_markup_only_becomes_the_not_run_line() {
    let (answer, _) = ask_with(QWEN_CALL).await;
    assert_no_markup(&answer);
    assert_eq!(answer, STEP_NOT_RUN);
}

/// Why: the guard must not touch an ordinary answer, byte for byte.
#[test]
fn an_answer_without_markup_is_unchanged() {
    for plain in [
        "Done: the reminder is set for 9:00.",
        "Use a <b>bold</b> tag, or a function = value pair.",
        "  leading and trailing space stays  ",
    ] {
        assert_eq!(stripped(plain), plain);
    }
}

/// Why: a JSON-bodied call, a bare `<function=` and any letter case are all
/// call markup; an unclosed block runs to the end of the answer.
#[test]
fn every_markup_form_is_removed() {
    let cases = [
        "<tool_call>{\"name\": \"okg_search\", \"arguments\": {}}</tool_call>".to_string(),
        "<function=okg_search>\n<parameter=query>\nx\n</parameter>\n</function>".to_string(),
        "<TOOL_CALL><Function=okg_search></Function></Tool_Call>".to_string(),
    ];
    for case in cases {
        let out = stripped(&format!("{PROSE}\n{case}\n\nAfter."));
        assert_no_markup(&out);
        assert_eq!(
            out,
            format!("{PROSE}\n\nAfter.\n\n{STEP_NOT_RUN}"),
            "{case}"
        );
    }
    let unclosed = format!("{PROSE}\n<tool_call>\n<function=okg_search>\n<parameter=query>\nx");
    assert_eq!(stripped(&unclosed), format!("{PROSE}\n\n{STEP_NOT_RUN}"));
}
