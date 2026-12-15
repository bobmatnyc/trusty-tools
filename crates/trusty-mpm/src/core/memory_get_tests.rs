//! Tests for `core::memory_get` (#13438).
//!
//! Why: only a boolean `found: false` from a daemon that answered may become
//! the not-found exit; any other shape is an error (Fail-Open).
//! Test: this file IS the test module.

use serde_json::json;

use super::drawer_found;

/// Why (#13438 criteria 4, 5): `found: true`/`false` are the two answers;
/// a body with no `found`, or a non-boolean one, is an error and never a miss.
/// Test: itself. Fails against the stub, which errors on every body.
#[test]
fn drawer_found_reads_only_a_boolean_found() {
    assert_eq!(
        drawer_found(&json!({"found": true, "drawer": {}})),
        Ok(true)
    );
    assert_eq!(
        drawer_found(&json!({"found": false, "drawer": null})),
        Ok(false)
    );
    for body in [
        json!({}),
        json!({"found": null}),
        json!({"found": "false"}),
        json!({"status": "not_found"}),
        json!(null),
    ] {
        assert!(drawer_found(&body).is_err(), "{body} must be an error");
    }
}

/// Why (#13438): `found: true` with no drawer object would print an empty
/// drawer and exit 0; it must be an error, never success.
/// Test: itself. Fails against 201ad8ae79, which returns `Ok(true)` here.
#[test]
fn drawer_found_refuses_a_found_answer_without_a_drawer_object() {
    for body in [
        json!({"found": true}),
        json!({"found": true, "drawer": null}),
        json!({"found": true, "drawer": "d1"}),
    ] {
        let err = drawer_found(&body).expect_err("a found reply needs a drawer object");
        assert!(err.contains("drawer"), "{body}: {err}");
    }
}

/// Why (#13438): a get can meet the daemon's cold palace open (#10648) like
/// any read, so it must be on the retry-once allowlist; leaving it off makes
/// the first get after an idle evict a timeout error.
/// Test: itself.
#[test]
fn get_is_a_retryable_read() {
    assert!(crate::core::memory_first_call::is_retryable_read(
        super::GET_METHOD
    ));
}
