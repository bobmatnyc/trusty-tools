//! #14745: a declared AWS profile picks the credentials the Bedrock client
//! signs with; no declaration keeps the SDK default chain; an undefined one is
//! refused at start, naming it. Offline: the profiles sit in a temporary
//! credentials file with fake keys, handed to the adapter through the SDK's
//! profile-file builder, so no process environment is read or written for them
//! and no network call is made.

use std::path::Path;

use aws_credential_types::provider::ProvideCredentials;

use super::BedrockAdapter;
use super::profile::{ProfileFileKind, ProfileFiles};
use crate::inference::error::InferenceError;

/// The fake access key id of profiles `default` and `alpha`.
const ALPHA_KEY: &str = "AKIAFAKEALPHA0014745";
/// The fake access key id of profile `beta`.
const BETA_KEY: &str = "AKIAFAKEBETA00014745";

/// A temporary credentials file holding `default`, `alpha` and `beta`.
///
/// `default` carries alpha's key, so a client that ignores a declared `beta`
/// resolves alpha's key (or ambient keys), never beta's.
fn two_profiles(dir: &Path) -> ProfileFiles {
    let path = dir.join("credentials");
    let body = format!(
        "[default]\naws_access_key_id = {ALPHA_KEY}\naws_secret_access_key = fake-alpha-secret\n\n\
         [alpha]\naws_access_key_id = {ALPHA_KEY}\naws_secret_access_key = fake-alpha-secret\n\n\
         [beta]\naws_access_key_id = {BETA_KEY}\naws_secret_access_key = fake-beta-secret\n"
    );
    std::fs::write(&path, body).expect("write the temporary credentials file");
    ProfileFiles::builder()
        .with_file(ProfileFileKind::Credentials, path)
        .build()
}

/// Why: criterion 1 of #14745 — the declared profile is the one the Bedrock
/// calls use. Fails on the pre-fix code, which built the client from the
/// default chain whatever was declared.
/// Test: itself.
#[tokio::test]
async fn a_declared_profile_picks_its_own_credentials() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let adapter = BedrockAdapter::new(Some("us-east-1"))
        .with_profile(Some("beta"))
        .with_profile_files(two_profiles(dir.path()));
    assert_eq!(adapter.profile(), Some("beta"));

    let config = adapter.sdk_config().await.expect("a defined profile loads");
    let provider = config
        .credentials_provider()
        .expect("the client has a credentials provider");
    let credentials = provider
        .provide_credentials()
        .await
        .expect("the fake static keys resolve offline");
    assert_eq!(
        credentials.access_key_id(),
        BETA_KEY,
        "the declared profile `beta` must sign the Bedrock calls"
    );
}

/// Why: criterion 2 of #14745 — with nothing declared the SDK default chain
/// still picks the credentials, as before the fix.
/// Test: itself.
#[tokio::test]
async fn no_declared_profile_keeps_the_sdk_default_chain() {
    for declared in [None, Some(""), Some("  ")] {
        let adapter = BedrockAdapter::new(None).with_profile(declared);
        assert_eq!(adapter.profile(), None, "{declared:?} declares no profile");
        adapter
            .check_profile()
            .expect("no declared profile is never refused");
    }

    let dir = tempfile::tempdir().expect("temporary directory");
    let adapter = BedrockAdapter::new(Some("us-east-1"))
        .with_profile(None)
        .with_profile_files(two_profiles(dir.path()));
    let config = adapter
        .sdk_config()
        .await
        .expect("no declared profile always loads");
    let provider = config
        .credentials_provider()
        .expect("the client has a credentials provider");
    let shown = format!("{provider:?}");
    let head: String = shown.chars().take(60).collect();
    assert!(
        shown.starts_with("SharedCredentialsProvider(DefaultCredentialsChain"),
        "with no declared profile the provider must be the SDK default chain, got {head}..."
    );
}

/// Why: criterion 3 of #14745 — an undefined declared profile fails at start
/// with an error naming it, and is never replaced by another credential
/// source.
/// Test: itself.
#[tokio::test]
async fn an_undefined_declared_profile_fails_at_start_naming_it() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let adapter = BedrockAdapter::new(Some("us-east-1"))
        .with_profile(Some("gamma"))
        .with_profile_files(two_profiles(dir.path()));

    let at_start = adapter
        .check_profile()
        .expect_err("an undefined profile is refused at start");
    let Err(at_build) = adapter.client().await else {
        panic!("a client was built for the undefined profile `gamma`");
    };
    for err in [at_start, at_build] {
        assert!(matches!(err, InferenceError::MissingConfig(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("'gamma'"),
            "the error must name the profile: {msg}"
        );
        assert!(
            msg.contains("no other AWS credentials are tried"),
            "the error must say nothing else is tried: {msg}"
        );
    }

    BedrockAdapter::new(None)
        .with_profile(Some("alpha"))
        .with_profile_files(two_profiles(dir.path()))
        .check_profile()
        .expect("a defined profile passes the same check");
}
