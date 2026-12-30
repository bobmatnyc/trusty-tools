//! `memory_recall_all` when no palace could be searched (#14232).
//!
//! Why: the answer has no hit then. Without a report the caller takes that for
//! "no memory holds it".
//! What: the switch is set in the process environment, as an operator sets it,
//! because no opened palace is left to ask. So this test has its own binary.
//! Test: this IS the test module.

mod recall_support;

use recall_support::{remember, state_with};
use serde_json::{Value, json};
use trusty_memory::AppState;
use trusty_memory::engine::palace::PalaceId;
use trusty_memory::engine::retrieval::EXACT_LOOKUP_ENV;
use trusty_memory::tools::dispatch_tool;

const PALACE: &str = "project-a";

async fn recall_all(state: &AppState, args: Value) -> Value {
    let out = dispatch_tool(state, "memory_recall_all", args).await;
    out.expect("memory_recall_all")
}

#[tokio::test]
async fn a_recall_that_searched_no_palace_says_so_with_the_switch_on() {
    // SAFETY: the only test of this binary; no other thread reads the
    // environment while it is written.
    unsafe { std::env::set_var(EXACT_LOOKUP_ENV, "on") };
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    let text = "the garden team closes #5290 at the end of this season";
    remember(&state, PALACE, text, &[], None).await;
    state.registry.remove(&PalaceId::new(PALACE));

    for query in ["#5290", "what did the garden team decide about #5290"] {
        let out = recall_all(&state, json!({ "q": query })).await;
        assert_eq!(out["results"], json!([]), "{out:#}");
        let report = &out["text_search"];
        assert_eq!(report["state"], "failed", "{out:#}");
        assert_eq!(report["reasons"], json!(["palace_not_searched"]));
        assert_eq!(report["exact"][0]["literal"], "#5290", "{out:#}");
        assert!(report["exact"][0]["found"].is_null(), "never a zero");
        assert_eq!(
            report["note"],
            "The search for exact matches did not finish."
        );
    }

    // SAFETY: as above.
    unsafe { std::env::set_var(EXACT_LOOKUP_ENV, "off") };
    let out = recall_all(&state, json!({ "q": "#5290" })).await;
    assert!(out.get("text_search").is_none(), "off is off: {out:#}");
}
