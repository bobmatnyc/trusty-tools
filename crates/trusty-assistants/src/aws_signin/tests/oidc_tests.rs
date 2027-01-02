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

// Red first: at 52b62e9bd1 a coded 5xx fell through to the `other` arm
// (oidc.rs:226) and came back `Refused`.
#[test]
fn a_server_error_is_transport_whatever_its_code() {
    for (status, header, body) in [
        (500, Some("InternalServerException"), json!(null)),
        (503, None, json!({"error": "service_unavailable"})),
        (429, Some("ThrottlingException:x"), json!(null)),
    ] {
        let class = classify(status, header, &body);
        assert!(
            matches!(class, OidcError::Transport(_)),
            "{status}: {class:?}"
        );
        assert!(!class.ends_session());
    }
    assert!(!OidcError::Refused("invalid_client".into()).ends_session());
    assert!(OidcError::ExpiredToken.ends_session());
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
