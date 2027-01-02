//! The token cache file and the local notice file are owner-only, in the
//! SDK's format, and never print a secret (Db3).

use std::os::unix::fs::PermissionsExt as _;

use chrono::Duration;

use super::{grant, mode_of, private_dir, t0, token};
use crate::aws_signin::SignInError;
use crate::aws_signin::channel::{LocalNotices, Notice, OwnerChannel};
use crate::aws_signin::isolation::cache_file_in;
use crate::aws_signin::oidc::OidcError;
use crate::aws_signin::token_cache::{MAX_EXPIRES_IN_SECS, expiry_after, read, write};

#[test]
fn the_cache_file_is_named_as_the_sdk_names_it() {
    // aws-config's own test: session "test" is this file.
    let path = cache_file_in(std::path::Path::new("/c"), "test");
    assert_eq!(
        path,
        std::path::PathBuf::from("/c/a94a8fe5ccb19ba61c4c0873d391e987982fbbd3.json")
    );
}

#[test]
fn a_written_token_reads_back_and_is_0600() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("cache").join("t.json");
    let seeded = token(t0() + Duration::hours(1), true);

    write(&path, &seeded).expect("write");

    assert_eq!(mode_of(&path), 0o600);
    assert_eq!(mode_of(path.parent().expect("dir")), 0o700);
    assert_eq!(read(&path).expect("read"), Some(seeded.clone()));
    let text = std::fs::read_to_string(&path).expect("text");
    assert!(
        text.contains("\"expiresAt\": \"2030-01-01T13:00:00Z\""),
        "{text}"
    );
    assert!(text.contains("\"refreshToken\""), "{text}");
    let shown = format!("{seeded:?}");
    assert!(!shown.contains("not-shown"), "{shown}");
}

#[test]
fn the_sdk_format_reads() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = private_dir(&root.path().join("cache"));
    let path = dir.join("t.json");
    std::fs::write(
        &path,
        r#"{ "startUrl": "https://portal.example.invalid/start", "region": "us-west-2",
             "accessToken": "cachedtoken", "expiresAt": "2021-12-25T13:00:00.123Z",
             "clientId": "clientid", "clientSecret": "YSBzZWNyZXQ=",
             "registrationExpiresAt": "2022-12-25T13:30:00Z",
             "refreshToken": "cachedrefreshtoken" }"#,
    )
    .expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cached = read(&path).expect("read").expect("a token");

    assert_eq!(cached.access_token, "cachedtoken");
    assert_eq!(cached.region.as_deref(), Some("us-west-2"));
    assert!(cached.refresh_token.is_some());
}

#[test]
fn a_group_readable_cache_file_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("c").join("t.json");
    write(&path, &token(t0(), true)).expect("write");
    for mode in [0o640, 0o604, 0o660] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        let result = read(&path);
        assert!(
            matches!(result, Err(SignInError::InsecurePermissions { mode: m, .. }) if m == mode),
            "{mode:o}: {result:?}"
        );
    }
}

#[test]
fn a_corrupt_cache_file_is_an_error_without_its_content() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = private_dir(&root.path().join("c"));
    let path = dir.join("t.json");
    std::fs::write(&path, r#"{"accessToken": "SECRET-VALUE", "expiresAt": 7}"#).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let err = read(&path).expect_err("not a token");

    assert!(matches!(err, SignInError::Cache { .. }), "{err:?}");
    assert!(!err.to_string().contains("SECRET-VALUE"), "{err}");
}

#[tokio::test]
async fn local_notices_are_owner_only_lines() {
    let root = tempfile::tempdir().expect("tempdir");
    let notices = LocalNotices::in_dir(&root.path().join("aws-signin"));
    let notice = Notice::SignInNeeded {
        session: "assistants".into(),
        reason: "test".into(),
    };

    notices.send(&notice).await.expect("send");
    notices.send(&notice).await.expect("send");

    assert_eq!(mode_of(notices.path()), 0o600);
    assert_eq!(mode_of(notices.path().parent().expect("dir")), 0o700);
    let lines = notices.read_all().expect("read");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].notice, notice);
}

/// #14805: an `expires_in` out of range is an error, never a panic.
#[test]
fn an_out_of_range_expiry_is_refused_without_a_panic() {
    let malformed = |r: Result<_, SignInError>| {
        assert!(
            matches!(r, Err(SignInError::Oidc(OidcError::Malformed))),
            "{r:?}"
        );
    };
    for secs in [i64::MAX, i64::MIN, -1, MAX_EXPIRES_IN_SECS + 1] {
        malformed(expiry_after(t0(), secs));
    }
    assert_eq!(
        expiry_after(t0(), 3600).expect("in range"),
        t0() + Duration::hours(1)
    );
    let mut huge = grant("new-access", None);
    huge.expires_in = i64::MAX;
    malformed(
        token(t0(), true)
            .refreshed(huge, t0())
            .map(|t| t.expires_at),
    );
}

/// Assert `r` is an isolation refusal.
fn isolation<T: std::fmt::Debug>(r: Result<T, SignInError>) {
    assert!(matches!(r, Err(SignInError::Isolation(_))), "{r:?}");
}

/// #14805: a link at the cache file or its directory is refused on read and
/// write, and the link's target is never written.
#[test]
fn a_linked_cache_file_or_directory_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let elsewhere = private_dir(&root.path().join("elsewhere"));
    let target = elsewhere.join("t.json");
    write(&target, &token(t0(), true)).expect("a real token elsewhere");
    let before = std::fs::read(&target).expect("bytes");

    let dir = private_dir(&root.path().join("cache"));
    let linked_file = dir.join("t.json");
    std::os::unix::fs::symlink(&target, &linked_file).expect("file link");
    isolation(read(&linked_file));
    isolation(write(&linked_file, &token(t0() + Duration::hours(1), true)));

    let linked_dir = root.path().join("linked-cache");
    std::os::unix::fs::symlink(&elsewhere, &linked_dir).expect("dir link");
    isolation(read(&linked_dir.join("t.json")));
    isolation(write(&linked_dir.join("t.json"), &token(t0(), false)));

    assert_eq!(std::fs::read(&target).expect("bytes"), before, "untouched");
}
