//! One synthetic secret per `trusty_common::credentials::shape_redact` detector (#12739).
//!
//! Shared by `body_tests.rs` and `run_tests.rs`. Every value is fake; each has
//! the shape its detector matches (the same shapes
//! `trusty-delegation-guard/tests/redaction.rs` pins). The second element is
//! the substring that must never reach an uploaded byte.

/// `(detector, text placed in a record, substring that must not survive)`.
pub(crate) const SEEDED: &[(&str, &str, &str)] = &[
    (
        "private_key",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIBsyntheticKEYBODY\n-----END RSA PRIVATE KEY-----",
        "MIIBsyntheticKEYBODY",
    ),
    (
        "aws_access_key",
        // Split so no secret scanner matches the source literal.
        concat!("AKIA", "ABCDEFGHIJKLMNOP"),
        concat!("AKIA", "ABCDEFGHIJKLMNOP"),
    ),
    (
        "github_token",
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    ),
    (
        "github_pat",
        "github_pat_11ABCDEFG0123456789_abcdefghij",
        "github_pat_11ABCDEFG0123456789_abcdefghij",
    ),
    (
        "anthropic_key",
        "sk-ant-api03-abcdefghijklmnopqrstuv",
        "sk-ant-api03-abcdefghijklmnopqrstuv",
    ),
    (
        "sk_key",
        "sk-or-v1-abcdefghijklmnopqrstuvwxyz",
        "sk-or-v1-abcdefghijklmnopqrstuvwxyz",
    ),
    (
        "slack_token",
        "xoxb-1234567890-abcdefghij",
        "xoxb-1234567890-abcdefghij",
    ),
    (
        "jwt",
        "eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.SflKxwRJSMeKKF2QT4",
        "eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.SflKxwRJSMeKKF2QT4",
    ),
    (
        "bearer",
        "Bearer abcdefghijklmnopqrstuvwx",
        "abcdefghijklmnopqrstuvwx",
    ),
    (
        "assignment",
        "password=\"hunter2hunter2\"",
        "hunter2hunter2",
    ),
];

/// A transcript holding every seeded secret twice: in a user prompt and in
/// assistant text.
pub(crate) fn transcript_with_secrets() -> String {
    let mut out = String::new();
    for (i, (kind, text, _)) in SEEDED.iter().enumerate() {
        let user = serde_json::json!({
            "type": "user", "uuid": format!("u-{i}"), "sessionId": "s-sec",
            "timestamp": "2026-12-03T10:00:00.000Z",
            "message": {"role": "user", "content": format!("{kind}: {text} end")},
        });
        let assistant = serde_json::json!({
            "type": "assistant", "uuid": format!("a-{i}"), "sessionId": "s-sec",
            "timestamp": "2026-12-03T10:00:01.000Z",
            "message": {"role": "assistant", "model": "m", "content": [
                {"type": "text", "text": format!("I saw {text} in the log")}
            ]},
        });
        out.push_str(&format!("{user}\n{assistant}\n"));
    }
    out
}

/// A prompt-log file holding every seeded secret in a nested string field.
pub(crate) fn prompt_log_with_secrets() -> String {
    SEEDED
        .iter()
        .map(|(kind, text, _)| {
            let line = serde_json::json!({
                "timestamp": "2026-12-03T10:00:00Z",
                "trigger_prompt": format!("{kind} {text}"),
                "injection": {"facts": [format!("fact {text}")]},
            });
            format!("{line}\n")
        })
        .collect()
}
