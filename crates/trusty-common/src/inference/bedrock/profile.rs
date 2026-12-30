//! The AWS profile a caller declares for its Bedrock calls (#14745).
//!
//! Why: an assistant's `[llm] aws_profile` must decide which credentials its
//! Bedrock calls sign with, and a name that is not defined must stop the
//! caller at start instead of falling back to the default chain. #11635 cut
//! the trusty-agents client builder that did this, with the harness it lived
//! in; the shared adapter never had it.
//! What: [`ensure_defined`] looks the name up in the parsed AWS config and
//! credentials files, with no network call; [`configure`] pins a config
//! loader to the profile, credentials included, so environment keys cannot
//! override it, and leaves the loader untouched when no profile is declared.
//! Test: `super::profile_tests::*`.

use std::borrow::Cow;

use aws_config::ConfigLoader;
use aws_config::profile::ProfileFileCredentialsProvider;
use aws_config::provider_config::ProviderConfig;
use aws_smithy_types::error::display::DisplayErrorContext;
use aws_types::os_shim_internal::{Env, Fs};
use aws_types::region::Region;
use futures_util::FutureExt;

use crate::inference::error::InferenceError;

/// The set of AWS config and credentials files a profile is read from.
///
/// aws-config 1.8 deprecates its alias in favour of `aws_runtime`'s type,
/// which this crate does not depend on; both name the same type.
#[allow(deprecated)]
pub(crate) type ProfileFiles = aws_config::profile::profile_file::ProfileFiles;

/// Which kind of file a [`ProfileFiles`] entry is (config or credentials).
#[cfg(test)]
#[allow(deprecated)]
pub(crate) type ProfileFileKind = aws_config::profile::profile_file::ProfileFileKind;

/// Refuse `name` unless the AWS profile files define it.
///
/// What: parses `files` (the SDK's default config and credentials files when
/// `None`) and returns `Ok` when a profile called `name` is in them. A file
/// that cannot be read or parsed, or a missing profile, is
/// [`InferenceError::MissingConfig`] naming the profile. Reads files only.
/// Test: `super::profile_tests::an_undefined_declared_profile_fails_at_start_naming_it`.
pub(crate) async fn ensure_defined(
    name: &str,
    files: Option<&ProfileFiles>,
) -> Result<(), InferenceError> {
    let defaults = ProfileFiles::default();
    let files = files.unwrap_or(&defaults);
    // `Some(name)` so an ambient `AWS_PROFILE` plays no part in the lookup.
    let selected = Some(Cow::Owned(name.to_owned()));
    let set = aws_config::profile::load(&Fs::real(), &Env::real(), files, selected)
        .await
        .map_err(|e| refusal(name, &DisplayErrorContext(&e).to_string()))?;
    match set.get_profile(name) {
        Some(_) => Ok(()),
        None => Err(refusal(
            name,
            "it is not defined in the AWS config or credentials files",
        )),
    }
}

/// [`ensure_defined`] for a caller with no async context.
///
/// Why: an assistant's engine is built synchronously at start, and that is
/// where an undefined profile must be refused.
/// What: polls [`ensure_defined`] once. The SDK reads profile files with
/// blocking `std::fs` calls and never waits, so one poll finishes it; a load
/// that did not finish is refused, never treated as defined.
/// Test: `super::profile_tests::an_undefined_declared_profile_fails_at_start_naming_it`.
pub(crate) fn ensure_defined_now(
    name: &str,
    files: Option<&ProfileFiles>,
) -> Result<(), InferenceError> {
    ensure_defined(name, files)
        .now_or_never()
        .unwrap_or_else(|| {
            Err(refusal(
                name,
                "the AWS profile files did not load in one pass",
            ))
        })
}

/// Pin `loader` to the declared profile `name`, or leave it as it is.
///
/// What: `files` replaces the SDK's default profile files when set (a test
/// seam). With no `name` that is the only change, so the SDK default chain
/// picks the credentials. With a `name`, the profile must be defined
/// ([`ensure_defined`]); the loader then reads its settings from that
/// profile and takes its credentials from a profile-file provider for it,
/// placed ahead of the default chain so `AWS_ACCESS_KEY_ID` and friends do
/// not override the declaration.
/// Test: `super::profile_tests::a_declared_profile_picks_its_own_credentials`,
/// `super::profile_tests::no_declared_profile_keeps_the_sdk_default_chain`.
pub(crate) async fn configure(
    mut loader: ConfigLoader,
    name: Option<&str>,
    files: Option<&ProfileFiles>,
    region: &str,
) -> Result<ConfigLoader, InferenceError> {
    if let Some(files) = files {
        loader = loader.profile_files(files.clone());
    }
    let Some(name) = name else {
        return Ok(loader);
    };
    ensure_defined(name, files).await?;
    // The region an assume-role or SSO profile signs its own STS/SSO calls in.
    let provider_config =
        ProviderConfig::default().with_region(Some(Region::new(region.to_owned())));
    let mut credentials = ProfileFileCredentialsProvider::builder()
        .configure(&provider_config)
        .profile_name(name);
    if let Some(files) = files {
        credentials = credentials.profile_files(files.clone());
    }
    Ok(loader
        .profile_name(name)
        .credentials_provider(credentials.build()))
}

/// The refusal for a declared profile that cannot be used, naming it.
fn refusal(name: &str, detail: &str) -> InferenceError {
    InferenceError::MissingConfig(format!(
        "AWS profile '{name}' cannot be used for Bedrock: {detail}. Define it in \
         the AWS config or credentials file, or remove the declared `aws_profile`; \
         no other AWS credentials are tried."
    ))
}
