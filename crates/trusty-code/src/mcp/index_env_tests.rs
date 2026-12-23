//! Unit tests for [`super::with_index_env`] (#12813).
//!
//! Test: this file.

use std::collections::BTreeMap;

use trusty_mcp::config::{McpServerConfig, McpTransport};

use super::with_index_env;

/// A stdio server whose child environment is `env`.
fn stdio_with(env: &[(&str, &str)]) -> McpServerConfig {
    McpServerConfig::new(
        "s",
        McpTransport::Stdio {
            command: "true".to_string(),
            args: Vec::new(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        },
    )
}

/// The child environment of a stdio server.
fn env_of(server: &McpServerConfig) -> BTreeMap<String, String> {
    match &server.transport {
        McpTransport::Stdio { env, .. } => env.clone(),
        _ => BTreeMap::new(),
    }
}

/// Why: the export names the project's index, but a value the operator set for
/// one server is deliberate, and no confirmed id means nothing is exported.
/// Test: itself.
#[test]
fn a_configured_value_wins_and_absence_adds_nothing() {
    let added = with_index_env(&stdio_with(&[("A", "1")]), Some("proj-1"));
    assert_eq!(
        env_of(&added).get("TRUSTY_INDEX").map(String::as_str),
        Some("proj-1")
    );
    assert_eq!(env_of(&added).get("A").map(String::as_str), Some("1"));

    let kept = with_index_env(&stdio_with(&[("TRUSTY_INDEX", "mine")]), Some("proj-1"));
    assert_eq!(
        env_of(&kept).get("TRUSTY_INDEX").map(String::as_str),
        Some("mine")
    );

    let none = with_index_env(&stdio_with(&[]), None);
    assert!(env_of(&none).is_empty(), "no confirmed id, no variable");

    let remote = McpServerConfig::new(
        "r",
        McpTransport::Http {
            url: "https://example.invalid/mcp".to_string(),
            headers: BTreeMap::new(),
        },
    );
    assert_eq!(with_index_env(&remote, Some("proj-1")), remote);
}
