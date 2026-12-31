//! Old-code form of the liveness rule for a shared session name (#14104).
//!
//! Why: `the_lower_of_displayed_and_persisted_state_decides_14104` tests
//! `Liveness`, which the code before the fix does not have, so it cannot show a
//! failure there. This file uses only names that code has.
//! Test: this file IS the test module.

use crate::client::http_client::ManagedSessionSummary;
use crate::client::resolver::resolve_target;

/// A record that is not live by its displayed or its persisted state, listed
/// first, does not take the name from the live one.
#[test]
fn a_record_not_live_by_either_state_loses_to_the_live_one_14104() {
    for (state, persisted) in [
        ("stopped", "active"),
        ("active", "stopped"),
        ("errored", "errored"),
        ("active", "decommissioned"),
    ] {
        let rows: Vec<ManagedSessionSummary> = serde_json::from_value(serde_json::json!([
            {"id": "other", "name": "api", "state": state, "persisted_state": persisted},
            {"id": "live", "name": "api", "state": "active", "persisted_state": "active"},
        ]))
        .expect("managed rows");
        assert_eq!(
            resolve_target(&rows, "api").map(|s| s.id.as_str()),
            Some("live"),
            "{state}/{persisted}"
        );
    }
}
