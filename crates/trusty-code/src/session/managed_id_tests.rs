//! Tests for `session::managed_id` (#12518).

use super::*;

/// The parse rule trims, lower-cases and hyphenates; a non-UUID is refused.
/// Test: this test.
#[test]
fn parse_normalises_and_rejects() {
    let canonical = "6f1c2e4a-8b3d-4c5e-9f7a-1b2c3d4e5f60";
    assert_eq!(
        parse_managed_session_id("  6F1C2E4A-8B3D-4C5E-9F7A-1B2C3D4E5F60\n"),
        Ok(canonical.to_string())
    );
    assert_eq!(
        parse_managed_session_id("6f1c2e4a8b3d4c5e9f7a1b2c3d4e5f60"),
        Ok(canonical.to_string())
    );
    for bad in [
        "",
        "session-42",
        "tcsess:6f1c2e4a-8b3d-4c5e-9f7a-1b2c3d4e5f60",
    ] {
        assert!(
            matches!(
                parse_managed_session_id(bad),
                Err(ManagedSessionIdError::NotUuid { .. })
            ),
            "`{bad}` must be refused"
        );
    }
}

/// `session.create` `delegate: true` on a solo session is refused; an
/// unstated shape adopts whatever the session has.
/// Test: this test.
#[test]
fn adopt_refuses_delegate_on_a_solo_session() {
    let registry = super::super::SessionRegistry::new();
    let solo = registry.create_with_delegation("t".to_string(), None, ProjectBinding::None, true);
    let err = check_adopt_guards(
        "session.create",
        &solo,
        None,
        None,
        ShapeRequest::Delegating,
    )
    .expect_err("delegate: true must not adopt a solo session");
    assert_eq!(err.code, -32003);
    assert!(
        check_adopt_guards("session.create", &solo, None, None, ShapeRequest::Unstated).is_ok()
    );
}
