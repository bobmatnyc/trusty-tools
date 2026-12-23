//! The mark a `tm prompt` run carries so the daemon records it as a finished
//! session (#9879).
//!
//! Why: a headless run is recorded like any session, but it must leave no
//! live session, and its id must never be linked to a `tm launch` record in
//! the same checkout, whose later `SessionEnd` would then mark that record
//! Stopped.
//! What: `tm prompt` sets [`HEADLESS_PROMPT_ENV`] on its child; every hook the
//! child runs inherits it, and the hook forwarder adds [`HEADLESS_PAYLOAD_KEY`]
//! to the payload it posts ([`mark_payload`]). The daemon reads the key with
//! [`payload_is_headless`]: it registers the session and ingests every event
//! as usual, skips the cwd correlation and the managed `SessionEnd`, and marks
//! the run's own record Stopped on its `SessionEnd`.
//! Test: `mark_payload_sets_the_key_only_for_the_headless_value`,
//! `payload_is_headless_reads_only_a_true_flag`; daemon side
//! `a_headless_run_is_recorded_and_ends_stopped_9879`.

use serde_json::Value;

/// Set to [`HEADLESS_PROMPT_VALUE`] on a `tm prompt` child.
pub const HEADLESS_PROMPT_ENV: &str = "TM_HEADLESS_PROMPT";

/// The only value of [`HEADLESS_PROMPT_ENV`] that marks a run headless.
pub const HEADLESS_PROMPT_VALUE: &str = "1";

/// The hook-payload key the daemon reads.
pub const HEADLESS_PAYLOAD_KEY: &str = "tm_headless_prompt";

/// Add `"tm_headless_prompt": true` to an object `payload` when `env_value`
/// is [`HEADLESS_PROMPT_VALUE`]; otherwise leave it unchanged.
pub fn mark_payload(payload: &mut Value, env_value: Option<&str>) {
    if env_value == Some(HEADLESS_PROMPT_VALUE)
        && let Some(map) = payload.as_object_mut()
    {
        map.insert(HEADLESS_PAYLOAD_KEY.to_owned(), Value::Bool(true));
    }
}

/// [`mark_payload`] with this process's [`HEADLESS_PROMPT_ENV`].
pub fn mark_payload_from_env(payload: &mut Value) {
    let value = std::env::var(HEADLESS_PROMPT_ENV).ok();
    mark_payload(payload, value.as_deref());
}

/// Whether a hook payload came from a `tm prompt` run.
pub fn payload_is_headless(payload: &Value) -> bool {
    payload.get(HEADLESS_PAYLOAD_KEY).and_then(Value::as_bool) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_payload_sets_the_key_only_for_the_headless_value() {
        let mut p = serde_json::json!({"cwd": "/x"});
        mark_payload(&mut p, None);
        mark_payload(&mut p, Some("0"));
        assert!(!payload_is_headless(&p));
        mark_payload(&mut p, Some("1"));
        assert!(payload_is_headless(&p));
        assert_eq!(p["cwd"], "/x");
    }

    #[test]
    fn payload_is_headless_reads_only_a_true_flag() {
        assert!(!payload_is_headless(&serde_json::json!({})));
        assert!(!payload_is_headless(
            &serde_json::json!({HEADLESS_PAYLOAD_KEY: "true"})
        ));
        assert!(!payload_is_headless(&serde_json::json!(null)));
        assert!(payload_is_headless(
            &serde_json::json!({HEADLESS_PAYLOAD_KEY: true})
        ));
    }
}
