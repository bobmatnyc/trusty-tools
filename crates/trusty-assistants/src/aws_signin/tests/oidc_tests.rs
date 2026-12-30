//! SSO-OIDC answers map to their class, and nothing prints a secret (Db3).

use serde_json::json;

use super::{device_start, grant};
use crate::aws_signin::oidc::{OidcError, classify, endpoint_for};

#[test]
fn error_answers_map_to_their_class() {
    let cases = [
        (
            400,
            None,
            json!({"error": "authorization_pending"}),
            OidcError::AuthorizationPending,
        ),
        (
            400,
            None,
            json!({"error": "slow_down"}),
            OidcError::SlowDown,
        ),
        (
            400,
            None,
            json!({"error": "access_denied"}),
            OidcError::AccessDenied,
        ),
        (
            400,
            None,
            json!({"error": "expired_token"}),
            OidcError::ExpiredToken,
        ),
        (
            400,
            None,
            json!({"error": "invalid_grant"}),
            OidcError::InvalidGrant,
        ),
        (
            400,
            Some("AccessDeniedException:http://internal.amazon.com/"),
            json!(null),
            OidcError::AccessDenied,
        ),
        (
            503,
            None,
            json!(null),
            OidcError::Transport("HTTP 503".into()),
        ),
        (
            400,
            None,
            json!(null),
            OidcError::Refused("HTTP 400".into()),
        ),
        (
            400,
            None,
            json!({"error": "invalid_client", "error_description": "secret detail"}),
            OidcError::Refused("invalid_client".into()),
        ),
    ];
    for (status, header, body, want) in cases {
        assert_eq!(
            classify(status, header, &body),
            want,
            "{status} {header:?} {body}"
        );
    }
    assert!(OidcError::InvalidGrant.ends_session());
    assert!(!OidcError::Transport("x".into()).ends_session());
}

#[test]
fn the_endpoint_is_the_regional_oidc_host() {
    assert_eq!(
        endpoint_for("eu-west-1"),
        "https://oidc.eu-west-1.amazonaws.com"
    );
}

#[test]
fn debug_prints_no_secret() {
    let shown = format!(
        "{:?} {:?}",
        device_start(600),
        grant("access-secret", Some("refresh-secret"))
    );
    assert!(!shown.contains("device-code-not-shown"), "{shown}");
    assert!(!shown.contains("ABCD-EFGH"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
}
