//! Doctor row: what the running daemon's recall works with (#14232).
//!
//! Why: recall answers from a loaded model, and from memories that could be
//! read. Doctor is another process, so only the daemon can say which model it
//! loaded; the configured one may differ. A palace with unreadable memories
//! was reported by `memory.health` and shown by nobody.
//! What: [`recall_state_verdict`] reads `embedder`, `text_index` and
//! `drawer_degraded_palaces` from one `memory.health` answer.
//! Test: the tests of this file, and `one_health_answer_gives_both_rows`.

use serde_json::Value;

use super::CheckResult;

const LABEL: &str = "recall state";

/// One row from the health answer `body`.
///
/// What: names the loaded model with its precision, and the state of the text
/// index. `Warn` when an open palace has memories that could not be read, when
/// the text index is not off or ready, or when the daemon does not report these
/// values: "not reported" is never shown as "none loaded".
/// Test: `the_loaded_model_and_the_index_are_named`,
/// `unreadable_memories_are_a_warning`, `a_missing_field_is_a_warning`.
pub(super) fn recall_state_verdict(body: &Value) -> CheckResult {
    let mut warn = false;
    let mut parts = Vec::new();

    let text = |value: &Value| value.as_str().unwrap_or("not named").to_string();
    parts.push(match body.get("embedder") {
        Some(Value::Null) => "no embedding model is loaded yet".to_string(),
        Some(loaded @ Value::Object(_)) => format!(
            "loaded model {}, precision {}",
            text(&loaded["model"]),
            text(&loaded["precision"])
        ),
        _ => {
            warn = true;
            "the daemon does not report its loaded model".to_string()
        }
    });

    parts.push(match body["text_index"]["state"].as_str() {
        Some(state) => {
            warn |= !matches!(state, "off" | "ready");
            format!("text index {state}")
        }
        None => {
            warn = true;
            "the daemon does not report its text index".to_string()
        }
    });

    // The daemon leaves the field out when every open palace is complete.
    if let Some(palaces) = body.get("drawer_degraded_palaces") {
        warn = true;
        let ids: Vec<&str> = palaces
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let named = match ids.is_empty() {
            true => "some palaces".to_string(),
            false => ids.join(", "),
        };
        parts.push(format!(
            "some memories could not be read in {named}, so recall can miss them"
        ));
    }

    let detail = parts.join("; ");
    match warn {
        true => CheckResult::warn(LABEL, detail),
        false => CheckResult::pass(LABEL, detail),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::CheckStatus;
    use super::recall_state_verdict;

    fn body() -> Value {
        json!({
            "status": "ok",
            "embedder": { "model": "model-a", "precision": "int8", "dimension": 384 },
            "text_index": { "state": "off", "missing": 0 },
        })
    }

    /// The status and the text of the row for `body`.
    fn row(body: &Value) -> (CheckStatus, String) {
        let verdict = recall_state_verdict(body);
        (verdict.status, verdict.detail.unwrap_or_default())
    }

    #[test]
    fn the_loaded_model_and_the_index_are_named() {
        let (status, detail) = row(&body());
        assert_eq!(status, CheckStatus::Pass, "{detail}");
        assert_eq!(
            detail,
            "loaded model model-a, precision int8; text index off"
        );

        let mut cold = body();
        cold["embedder"] = Value::Null;
        let (status, detail) = row(&cold);
        assert_eq!(status, CheckStatus::Pass, "{detail}");
        assert!(detail.contains("no embedding model is loaded"), "{detail}");
    }

    #[test]
    fn unreadable_memories_are_a_warning() {
        let mut partial = body();
        partial["drawer_degraded_palaces"] = json!(["project-a", "project-b"]);
        let (status, detail) = row(&partial);
        assert_eq!(status, CheckStatus::Warn, "{detail}");
        assert!(detail.contains("project-a, project-b"), "{detail}");
    }

    #[test]
    fn a_missing_field_is_a_warning() {
        for field in ["embedder", "text_index"] {
            let mut older = body();
            older.as_object_mut().expect("an object").remove(field);
            let (status, detail) = row(&older);
            assert_eq!(status, CheckStatus::Warn, "{field}: {detail}");
            assert!(detail.contains("does not report"), "{field}: {detail}");
            assert!(!detail.contains("is loaded yet"), "{field}: {detail}");
        }
    }
}
