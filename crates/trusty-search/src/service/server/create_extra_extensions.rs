//! `extra_extensions` is a registration-time setting (#12936).
//!
//! Why: the list is set when an index is registered. A re-registration of an
//! existing id returns early, and `PATCH /indexes/:id/config` does not carry
//! it, so either one used to answer success while the requested list was
//! dropped.
//! What: [`report_unapplied`] marks a `created: false` body with
//! `extra_extensions_applied: false` when the request names a different list
//! than the index holds, as `create_size_caps::report_unapplied` does for the
//! size caps. [`reject_patch`] refuses a config PATCH that names the field.
//! Test: `a_re_registration_with_other_extra_extensions_reports_them_not_applied`,
//! `a_config_patch_naming_extra_extensions_is_refused`.

use axum::http::StatusCode;

use super::router::CreateIndexRequest;
use crate::core::registry::IndexHandle;

/// The ways to set `extra_extensions`, named in every refusal and warning.
const REMEDY: &str = "extra_extensions is set when an index is registered: pass it to \
     POST /indexes (search.index.create, or the MCP create_index tool), list it in \
     trusty-search.yaml, or edit the index's indexes.toml entry and restart the daemon. \
     To change it on an existing index, delete the index and re-index.";

/// The list as the walker compares it: no leading dot, lowercase, sorted, unique.
fn normalised(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = list
        .iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Mark a `created: false` body when the request's `extra_extensions` differ
/// from the index's.
///
/// What: an absent list, or one equal to the registered list after
/// normalisation, is not a difference. On a difference the body gains
/// `extra_extensions_applied: false`, `registered_extra_extensions`,
/// `requested_extra_extensions`, and the remedy in `message` (appended when
/// the size caps already set one); the same line is logged at warning level.
/// Test: `a_re_registration_with_other_extra_extensions_reports_them_not_applied`.
pub(super) fn report_unapplied(
    req: &CreateIndexRequest,
    registered: &IndexHandle,
    body: &mut serde_json::Value,
) {
    let Some(requested) = req.extra_extensions.as_deref() else {
        return;
    };
    if normalised(requested) == normalised(&registered.extra_extensions) {
        return;
    }
    let message = format!(
        "index '{}' is already registered; its extra_extensions were not changed. {REMEDY}",
        req.id
    );
    tracing::warn!("create_index: {message} (#12936)");
    let Some(map) = body.as_object_mut() else {
        return;
    };
    map.insert("extra_extensions_applied".into(), serde_json::json!(false));
    map.insert(
        "registered_extra_extensions".into(),
        serde_json::json!(registered.extra_extensions),
    );
    map.insert(
        "requested_extra_extensions".into(),
        serde_json::json!(requested),
    );
    let combined = match map.get("message").and_then(|m| m.as_str()) {
        Some(prior) => format!("{prior} {message}"),
        None => message,
    };
    map.insert("message".into(), serde_json::json!(combined));
}

/// `400 extra_extensions_not_patchable` for a config PATCH naming the field.
///
/// Why: the PATCH body ignored unknown fields, so `extra_extensions` there
/// answered success and changed nothing.
/// What: refuses any non-null value before the PATCH touches anything; the
/// body names the supported ways to set the list.
/// Test: `a_config_patch_naming_extra_extensions_is_refused`.
pub(super) fn reject_patch(
    requested: Option<&serde_json::Value>,
) -> Result<(), (StatusCode, serde_json::Value)> {
    match requested {
        None => Ok(()),
        Some(_) => Err((
            StatusCode::BAD_REQUEST,
            serde_json::json!({
                "error": "extra_extensions_not_patchable",
                "message": REMEDY,
            }),
        )),
    }
}
