//! Unit tests for the `install` module.
//!
//! Why: Keeping tests in a sibling file rather than inline in `install.rs` lets
//! the definition file stay under the 500-line production cap (CLAUDE.md /
//! `scripts/check_line_cap.sh`) while retaining full coverage — mirrors the
//! `cli.rs` / `cli_tests.rs` split.
//!
//! What: Covers the `InstallReport` JSON shaping and `all_ok` derivation
//! (including the #2560 verify-tail fold and the #3527 supervisor-bootstrap
//! gating predicate), the `--dry-run` preview report, and the unknown-member /
//! dry-run exit-code paths of `run`. The network / `cargo install` path and
//! the confirmation gate's TTY plumbing are side-effecting and covered
//! elsewhere (see `install.rs`'s module doc).
//!
//! Test: `cargo test -p trusty-installer` runs all tests in this file.

use super::*;
// Not re-exported by `install.rs` itself (only used internally by
// `install_report.rs`'s own `print_dry_run`), so pulled in directly here.
use super::install_member::{
    cargo_fallback_bin_path, existed_before_at_both, fallback_error, install_via_cargo,
};
use super::install_report::build_dry_run_report;
use crate::commands::stable_set::{
    select_members_transitive_on, stable_set, ManageStrategy, TransitiveSelection,
};

/// Build an `InstallOutcome` with the pre-#2566 default service state
/// (not attempted — `service_ok: true`, empty detail) and the pre-#3554
/// default shadow state (clear — `shadow_ok: true`, empty detail), so tests
/// that only care about the binary-install dimension don't have to repeat
/// those fields at every call site.
fn outcome(member: &str, ok: bool, detail: &str) -> InstallOutcome {
    InstallOutcome {
        member: member.to_owned(),
        ok,
        detail: detail.to_owned(),
        service_ok: true,
        service_detail: String::new(),
        shadow_ok: true,
        shadow_detail: String::new(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }
}

/// Like `outcome`, but marks the member OPTIONAL (graceful-degrade,
/// demo-critical fix) so tests can build a failed-but-non-fatal outcome.
fn optional_outcome(member: &str, ok: bool, detail: &str) -> InstallOutcome {
    InstallOutcome {
        required: false,
        ..outcome(member, ok, detail)
    }
}

/// Why: #5518 — the graceful-degrade rule says an OPTIONAL member's install
/// failure never fails the run. Applied to a checksum mismatch that would mean
/// `tctl install` sees a tampered artifact and still exits 0, which is the
/// original defect re-appearing one layer above `download::Outcome`.
/// What: An optional member that failed verification; asserts `all_ok` is false
/// and the exit code is 2, unlike the routine optional failure above.
/// Test: This is the test.
#[test]
fn report_all_ok_reflects_an_optional_members_checksum_mismatch() {
    let tampered = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            integrity_ok: false,
            ..optional_outcome("tga", false, "SECURITY: checksum mismatch for tga 2.18.0")
        },
    ]);
    assert!(
        !tampered.all_ok,
        "an optional member's failed checksum must still fail the run"
    );
    assert_eq!(tampered.exit_code(), 2);

    // The graceful degrade itself is unchanged: a routine optional failure
    // still exits 0, so this is not just "every optional failure now fails".
    let degraded = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        optional_outcome("tga", false, "no prebuilt for this platform"),
    ]);
    assert!(degraded.all_ok);
    assert_eq!(degraded.exit_code(), 0);
}

/// Why: `install_all` decides between "skipped (optional, no prebuilt for this
/// platform)" and a loud failure by asking this predicate. If it missed a
/// mismatch wrapped in caller context, the tamper signal would be rendered as a
/// routine skip (#5518).
/// What: Wraps a `ChecksumMismatch` in two layers of context; asserts it is
/// still recognised.
/// Test: This is the test.
#[test]
fn is_integrity_failure_spots_a_checksum_mismatch_through_context() {
    let mismatch = crate::download::ChecksumMismatch {
        crate_name: "tga".to_owned(),
        version: "2.18.0".to_owned(),
        archive: "tga-2.18.0.tar.gz".to_owned(),
        url: "https://example.invalid/tga.tar.gz".to_owned(),
        expected: "a".repeat(64),
        actual: "b".repeat(64),
    };
    let wrapped = anyhow::Error::new(mismatch).context("installing tga");
    assert!(is_integrity_failure(&wrapped));
}

/// Why: The predicate must not classify every failure as an integrity failure,
/// or the graceful degrade it guards disappears.
/// What: A plain error; asserts it is NOT an integrity failure.
/// Test: This is the test.
#[test]
fn is_integrity_failure_ignores_a_routine_failure() {
    let e = anyhow::anyhow!("no Rust toolchain found on PATH (cargo not available)");
    assert!(!is_integrity_failure(&e));
}

/// Why (#10584): an optional member's downgrade refusal must fail the run,
/// not render as "skipped (no prebuilt)" and exit 0.
/// What: wraps a `DowngradeRefusal` in context; asserts it is caught.
/// Test: This is the test.
#[test]
fn is_integrity_failure_spots_a_downgrade_refusal() {
    use crate::download::version_guard::DowngradeRefusal;
    let refusal = DowngradeRefusal::NewerInstalled {
        crate_name: "trusty-search".to_owned(),
        installed: "2.0.0".to_owned(),
        target: "1.0.0".to_owned(),
        path: std::path::PathBuf::from("/bin/trusty-search"),
    };
    let e = anyhow::Error::new(refusal).context("installing trusty-search");
    assert!(is_integrity_failure(&e));
}

/// Run the cargo-fallback guard against a loopback crates.io that answers 404
/// for trusty-summarizer (#12341), with `installed` as the build on disk.
async fn guard_against_unpublished_crate(
    installed: Option<&crate::download::version_guard::InstalledBuild>,
) -> Result<(), crate::download::version_guard::DowngradeRefusal> {
    use crate::download::test_fixture::{serve_fixture, Routes};
    let mut routes: Routes = std::collections::HashMap::new();
    routes.insert(
        "/api/v1/crates/trusty-summarizer".to_owned(),
        (
            404,
            br#"{"errors":[{"detail":"crate `trusty-summarizer` does not exist"}]}"#.to_vec(),
        ),
    );
    let api = format!("{}/api/v1/crates", serve_fixture(routes).await);
    let client = crate::download::http_client();
    let limit = std::time::Duration::from_secs(10);
    crate::download::version_guard::guard_cargo_fallback_at(
        &client,
        &api,
        "trusty-summarizer",
        installed,
        limit,
    )
    .await
}

/// Run the cargo-fallback guard for a member whose binary is installed while
/// crates.io answers 404, and classify the error as `install_all` does (#12341).
/// Returns the error `install_one` propagates and its `integrity_ok` flag.
async fn unpublished_installed_member_failure() -> (anyhow::Error, bool) {
    let installed = crate::download::version_guard::InstalledBuild {
        path: std::path::PathBuf::from("/bin/trusty-summarizer"),
        version: "0.2.0".to_owned(),
    };
    let refusal = guard_against_unpublished_crate(Some(&installed))
        .await
        .expect_err("an absent crate must stop the cargo fallback before it runs");
    let e = anyhow::Error::new(refusal);
    let integrity_ok = !is_integrity_failure(&e);
    (e, integrity_ok)
}

/// Why (#12341): an optional member with no release archive and no crates.io
/// crate failed the whole install (exit 2) when its binary was already on
/// disk — the guard read crates.io's 404 as a failed lookup.
/// What: a 404 crates.io fixture and an installed build; asserts the failure is
/// not an integrity failure and an optional outcome for it exits 0.
/// Test: This is the test.
#[tokio::test]
async fn optional_member_with_no_archive_or_crate_is_skipped_when_installed() {
    let (e, integrity_ok) = unpublished_installed_member_failure().await;
    assert!(
        integrity_ok,
        "an absent crate is not an integrity failure: {e:#}"
    );
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            integrity_ok,
            ..optional_outcome("trusty-summarizer", false, &e.to_string())
        },
    ]);
    assert!(report.all_ok, "{e:#}");
    assert_eq!(report.exit_code(), 0);
}

/// Why (#12341): on a fresh host the same missing-archive, absent-crate member
/// must keep skipping; the guard must not refuse when nothing is installed.
/// What: a 404 crates.io fixture and no installed build; asserts the guard
/// returns `Ok`, then that the `cargo install` failure that follows is a
/// routine failure and an optional outcome for it exits 0.
/// Test: This is the test.
#[tokio::test]
async fn optional_member_with_no_archive_or_crate_is_skipped_on_a_fresh_host() {
    let guard = guard_against_unpublished_crate(None).await;
    assert!(
        guard.is_ok(),
        "nothing installed, so nothing to refuse: {guard:?}"
    );
    // `install_one` then runs `cargo install`, which fails for an absent crate.
    let e = anyhow::anyhow!(
        "cargo install trusty-summarizer failed: \
         could not find `trusty-summarizer` in registry `crates-io`"
    );
    let integrity_ok = !is_integrity_failure(&e);
    assert!(integrity_ok, "a failed `cargo install` is routine: {e:#}");
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            integrity_ok,
            ..optional_outcome("trusty-summarizer", false, &e.to_string())
        },
    ]);
    assert!(report.all_ok, "{e:#}");
    assert_eq!(report.exit_code(), 0);
}

/// Why (#12341): the optional skip must not reach a REQUIRED member.
/// What: the same 404 state for a required member; asserts the run fails.
/// Test: This is the test.
#[tokio::test]
async fn required_member_with_no_archive_or_crate_still_fails() {
    let (e, integrity_ok) = unpublished_installed_member_failure().await;
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            integrity_ok,
            ..outcome("trusty-summarizer", false, &e.to_string())
        },
    ]);
    assert!(!report.all_ok, "{e:#}");
    assert_eq!(report.exit_code(), 2);
}

/// The archive a resolved trusty-summarizer 0.2.0 release lacks (#12278).
const MISSING_ARCHIVE: &str = "trusty-summarizer-0.2.0-aarch64-apple-darwin.tar.gz";

/// The error `install_one` returns when a resolved release has no archive for
/// this host and the cargo fallback then fails (#12278).
fn missing_archive_failure() -> anyhow::Error {
    let missing = crate::download::ArchiveUnavailable {
        crate_name: "trusty-summarizer".to_owned(),
        version: "0.2.0".to_owned(),
        archive: MISSING_ARCHIVE.to_owned(),
        url: format!("https://example.invalid/trusty-summarizer-v0.2.0/{MISSING_ARCHIVE}"),
        cause: "HTTP status client error (404 Not Found)".to_owned(),
    };
    anyhow::anyhow!(
        "cargo install trusty-summarizer failed: \
         could not find `trusty-summarizer` in registry `crates-io`"
    )
    .context(missing)
}

/// Why (#12278): a resolved trusty-summarizer release with no archive for the
/// host was skipped as "no prebuilt for this platform" and the install exited
/// 0, so a release shipped without its archive went unnoticed.
/// What: classifies that failure for an OPTIONAL member; asserts an error row
/// naming the archive, no skip line, and exit 2.
/// Test: This is the test.
#[test]
fn an_optional_member_missing_its_release_archive_fails_the_install() {
    let e = missing_archive_failure();
    let failed = InstallOutcome::failed("trusty-summarizer", false, false, &e);
    assert!(failed.is_hard_failure(), "{failed:?}");
    assert!(failed.detail.contains(MISSING_ARCHIVE), "{}", failed.detail);
    let report = InstallReport::build(vec![outcome("trusty-search", true, "installed"), failed]);
    assert!(!report.all_ok, "a missing archive must fail the run");
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains(MISSING_ARCHIVE)),
        "{lines:?}"
    );
    assert!(lines.skipped.is_empty(), "{lines:?}");
}

/// Why (#12341, #12278): with no release published there is no archive to
/// name, so the optional skip stays, and its line names the real cause.
/// What: classifies a plain `cargo install` failure for an OPTIONAL member;
/// asserts a skip line carrying that error and exit 0.
/// Test: This is the test.
#[test]
fn an_optional_member_with_no_release_skips_naming_the_cause() {
    let cause = "cargo install trusty-summarizer failed: crate not found";
    let failed = InstallOutcome::failed("trusty-summarizer", false, false, &anyhow::anyhow!(cause));
    assert!(!failed.is_hard_failure(), "{failed:?}");
    let report = InstallReport::build(vec![outcome("trusty-search", true, "installed"), failed]);
    assert_eq!(report.exit_code(), 0);
    let lines = install_report::summary_lines(&report);
    assert_eq!(
        lines.skipped,
        vec![format!("trusty-summarizer: skipped (optional: {cause})")]
    );
}

/// The cargo error `install_one` sees when trusty-summarizer is not on crates.io.
const CARGO_NOT_FOUND: &str = "cargo install trusty-summarizer failed: \
     could not find `trusty-summarizer` in registry `crates-io`";

/// Run the trusty-summarizer prebuilt pipeline against a loopback release
/// server serving `routes`, then classify the error `install_one` returns
/// when the cargo fallback fails (#12262).
async fn optional_summarizer_after_cargo_failure(
    routes: crate::download::test_fixture::Routes,
) -> InstallOutcome {
    use crate::download::{http_client, pinned::Endpoints, try_install_prebuilt_at};
    crate::download::platform::current_target().expect("this test needs a Tier-1 host");
    let base = crate::download::test_fixture::serve_fixture(routes).await;
    let (releases_url, download_base) = (format!("{base}/releases"), format!("{base}/dl"));
    let endpoints = Endpoints {
        releases_url: &releases_url,
        download_base: &download_base,
    };
    let dir = tempfile::tempdir().unwrap();
    let outcome = try_install_prebuilt_at(
        &http_client(),
        &endpoints,
        "trusty-summarizer",
        dir.path(),
        None,
    )
    .await;
    let e = fallback_error(&outcome, anyhow::anyhow!(CARGO_NOT_FOUND));
    InstallOutcome::failed("trusty-summarizer", false, false, &e)
}

/// A release list route answering `status` with `body`.
fn release_list_route(status: u16, body: &str) -> crate::download::test_fixture::Routes {
    [("/releases".to_owned(), (status, body.as_bytes().to_vec()))]
        .into_iter()
        .collect()
}

/// Assert `failed` fails the install with an error line containing `needle`.
fn assert_fails_the_install_naming(failed: InstallOutcome, needle: &str) {
    assert!(failed.is_hard_failure(), "{failed:?}");
    assert!(failed.detail.contains(needle), "{}", failed.detail);
    let report = InstallReport::build(vec![outcome("trusty-search", true, "installed"), failed]);
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(lines.errors.iter().any(|l| l.contains(needle)), "{lines:?}");
    assert!(lines.skipped.is_empty(), "{lines:?}");
}

/// Why (#12262): a rate-limited release list read as "no release published",
/// so an optional member skipped with exit 0 naming only the cargo error.
/// What: the release list answers 403; asserts exit 2 and an error line
/// naming the 403.
/// Test: This is the test.
#[tokio::test]
async fn a_release_list_403_fails_the_install_naming_it() {
    let routes = release_list_route(403, r#"{"message":"API rate limit exceeded"}"#);
    let failed = optional_summarizer_after_cargo_failure(routes).await;
    assert_fails_the_install_naming(failed, "client error (403");
}

/// Why (#12262): a server fault is not "no release published" either.
/// What: the release list answers 500; asserts exit 2 and an error line
/// naming the 500.
/// Test: This is the test.
#[tokio::test]
async fn a_release_list_500_fails_the_install_naming_it() {
    let routes = release_list_route(500, "upstream fault");
    let failed = optional_summarizer_after_cargo_failure(routes).await;
    assert_fails_the_install_naming(failed, "server error (500");
}

/// Why (#12341, #12262): a release list that fetched fine and holds no
/// trusty-summarizer release keeps the optional skip, and the skip line names
/// that cause, not only the cargo error.
/// What: the release list answers `[]`; asserts exit 0 and a skip line naming
/// both the missing release and the cargo error.
/// Test: This is the test.
#[tokio::test]
async fn an_empty_release_list_skips_naming_the_missing_release() {
    let failed = optional_summarizer_after_cargo_failure(release_list_route(200, "[]")).await;
    assert!(!failed.is_hard_failure(), "{failed:?}");
    let report = InstallReport::build(vec![outcome("trusty-search", true, "installed"), failed]);
    assert_eq!(report.exit_code(), 0);
    let lines = install_report::summary_lines(&report);
    let [line] = lines.skipped.as_slice() else {
        panic!("one skip line expected: {lines:?}")
    };
    assert!(
        line.contains("no stable trusty-summarizer-v* release found"),
        "{line}"
    );
    assert!(line.contains(CARGO_NOT_FOUND), "{line}");
}

/// Why (#12278 critic MED): the archive fact reaches `install_all` only
/// through `install_one`'s context attachment, which no test drove.
/// What: the release list publishes trusty-summarizer 0.2.0 with no assets;
/// asserts the classified failure is an error naming the missing archive.
/// Test: This is the test.
#[tokio::test]
async fn install_one_attaches_the_missing_archive_to_the_cargo_failure() {
    let target = crate::download::platform::current_target().expect("a Tier-1 host");
    let body = r#"[{"tag_name":"trusty-summarizer-v0.2.0","prerelease":false}]"#;
    let failed = optional_summarizer_after_cargo_failure(release_list_route(200, body)).await;
    assert_fails_the_install_naming(failed, &format!("trusty-summarizer-0.2.0-{target}.tar.gz"));
}

/// Why (#12470 critic HIGH): an archive without the converter falls back to
/// `cargo install trusty-summarizer`, which builds the CLI alone (the
/// converter is `publish = false`). Once the crate is on crates.io that
/// fallback succeeds and the install reported success with no converter.
/// What: a CLI-only archive yields the fallback; a cargo step that "succeeds"
/// by placing a CLI stub (no converter) must still fail `install_via_cargo`,
/// and the classified failure is an error row naming the converter.
/// Test: This is the test.
#[tokio::test]
async fn a_cli_only_cargo_fallback_fails_the_install_naming_the_converter() {
    use crate::download::summarizer_release_tests::{cli_only_archive_fallback, summarizer_stub};
    let outcome = cli_only_archive_fallback().await;
    let cargo_bin = tempfile::tempdir().unwrap();
    let bin_path = cargo_bin.path().join("trusty-summarizer");
    let cargo_step = async {
        summarizer_stub(cargo_bin.path(), "0.2.0");
        Ok(())
    };
    let result = install_via_cargo("trusty-summarizer", bin_path, false, cargo_step).await;
    let Err(e) = result else {
        panic!("a CLI-only cargo fallback must not report success")
    };
    assert!(
        e.to_string().contains("trusty-summarizer-convert"),
        "the gate's own error must name the converter: {e:#}"
    );
    let failed = InstallOutcome::failed(
        "trusty-summarizer",
        false,
        false,
        &fallback_error(&outcome, e),
    );
    assert_fails_the_install_naming(failed, "trusty-summarizer-convert");
}

/// Why: The JSON envelope is a public contract; pin its shape.
/// What: Builds a report and asserts the serialised keys/values.
/// Test: This is the test.
#[test]
fn report_serialises() {
    let report = InstallReport::build(vec![outcome("trusty-search", true, "installed")]);
    let v = serde_json::to_value(&report).expect("serialises");
    assert_eq!(v["command"], "install");
    assert_eq!(v["all_ok"], true);
    assert_eq!(v["members"][0]["member"], "trusty-search");
    assert_eq!(v["members"][0]["service_ok"], true);
}

/// Why: `all_ok` must be false if any member's BINARY install failed.
/// What: Mixes an ok and a failed outcome; asserts `all_ok = false`.
/// Test: This is the test.
#[test]
fn report_all_ok() {
    let report = InstallReport::build(vec![outcome("a", true, ""), outcome("b", false, "boom")]);
    assert!(!report.all_ok);
}

/// Why (#10042, ADR-0065 decision 4): a producer's install pulls in the bus
/// as a SOFT member, and the bus failing must not fail the producer's run —
/// not even an OPTIONAL producer's, where the plain rule gates on every row.
/// What: with the soft bus failed, the trusty-mpm selection and the
/// trusty-analyze selection both stay `all_ok`, every other member reads
/// installed, the footer has no error line and lists the bus as skipped; the
/// bus named explicitly on its own still fails the run.
/// #10130: trusty-events is internal and never reaches the install loop, so
/// the soft row here is a synthetic `soft-bus` that failed for a real reason.
/// Test: This is the test.
#[test]
fn a_failed_soft_bus_install_leaves_the_run_all_ok() {
    let bus = || InstallOutcome {
        soft: true,
        ..optional_outcome("soft-bus", false, "no prebuilt for this platform")
    };
    let mpm = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        outcome("trusty-memory", true, "installed"),
        bus(),
        outcome("trusty-mpm", true, "installed"),
    ]);
    assert!(
        mpm.all_ok,
        "the soft bus must not fail `tctl install trusty-mpm`"
    );
    assert!(
        mpm.members
            .iter()
            .filter(|m| m.member != "soft-bus")
            .all(|m| m.ok),
        "every other member installed"
    );
    let lines = install_report::summary_lines(&mpm);
    assert!(lines.errors.is_empty(), "{lines:?}");
    assert!(
        lines.skipped.iter().any(|l| l.starts_with("soft-bus")),
        "{lines:?}"
    );

    let analyze = InstallReport::build(vec![
        optional_outcome("trusty-analyze", true, "installed"),
        bus(),
    ]);
    assert!(
        analyze.all_ok,
        "an OPTIONAL producer's soft bus must not gate either"
    );
    assert!(install_report::summary_lines(&analyze).errors.is_empty());

    let named = InstallReport::build(vec![optional_outcome(
        "soft-bus",
        false,
        "no prebuilt for this platform",
    )]);
    assert!(!named.all_ok, "the bus asked for by name still gates");
}

/// Why: THE demo-critical fix — an OPTIONAL member (e.g. `trusty-analyze` on
/// a platform with no prebuilt and no Rust toolchain) failing to install must
/// NOT fail the overall run; only a REQUIRED member's failure may.
/// What: a required-ok + optional-failed report is still `all_ok`/exit 0; a
/// required-failed + optional-ok report is not.
/// Test: This is the test.
#[test]
fn report_all_ok_ignores_optional_failure() {
    let degraded = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        optional_outcome(
            "trusty-analyze",
            false,
            "no prebuilt for aarch64-apple-darwin",
        ),
    ]);
    assert!(
        degraded.all_ok,
        "an optional member's failure must not fail the overall run"
    );
    assert_eq!(degraded.exit_code(), 0);

    let genuinely_failed = InstallReport::build(vec![
        outcome("trusty-search", false, "network error"),
        optional_outcome("trusty-analyze", true, "installed"),
    ]);
    assert!(
        !genuinely_failed.all_ok,
        "a required member's failure must still fail the overall run"
    );
    assert_eq!(genuinely_failed.exit_code(), 2);
}

/// Why: an install selecting ONLY optional members (e.g. `tctl install tga`)
/// must still be able to report success when that member installs fine —
/// `all_ok` over an empty required-subset must not vacuously fail.
/// What: a single optional, successful outcome yields `all_ok: true`.
/// Test: This is the test.
#[test]
fn report_all_ok_true_for_optional_only_success() {
    let report = InstallReport::build(vec![optional_outcome("tga", true, "installed")]);
    assert!(report.all_ok);
    assert_eq!(report.exit_code(), 0);
}

/// Why (#5806): the error arm the test above never covered, and a fail-open.
/// `filter(required).all(…)` over an empty iterator is vacuously `true`, so an
/// all-OPTIONAL selection whose install genuinely FAILED reported
/// `all_ok: true` and exit 0 — nothing installed, success reported, no signal
/// until much later. This has been reachable via `tctl install tga`,
/// `trusty-analyze`, and `trusty-console` all along; adding trusty-installer
/// as an OPTIONAL member would have opened a fourth door.
/// What: one optional, FAILED outcome must yield `all_ok: false` / exit 2, and
/// so must each of the two other failure dimensions (service, shadow) on the
/// same all-optional selection.
/// Test: This is the test.
#[test]
fn all_optional_selection_does_not_fail_open() {
    let failed = InstallReport::build(vec![optional_outcome("tga", false, "network error")]);
    assert!(
        !failed.all_ok,
        "an all-optional selection that FAILED must not report success"
    );
    assert_eq!(failed.exit_code(), 2);

    let mut service_failed = optional_outcome("tga", true, "installed");
    service_failed.service_ok = false;
    assert!(!InstallReport::build(vec![service_failed]).all_ok);

    let mut shadowed = optional_outcome("tga", true, "installed");
    shadowed.shadow_ok = false;
    assert!(!InstallReport::build(vec![shadowed]).all_ok);
}

/// Why (#5806): the acceptance case for the fail-open fix. `tctl install
/// trusty-installer` names exactly one member, and that member is OPTIONAL, so
/// a failed self-install hit the vacuous-truth path above and exited 0 — the
/// worst possible place for it, since "reported success, did nothing" on the
/// installer means the operator keeps running the stale binary believing it
/// was replaced.
/// What: a lone failed trusty-installer outcome exits 2; the same outcome
/// alongside a healthy REQUIRED member still degrades gracefully to exit 0,
/// which is the graceful-degrade property this fix must not break.
/// Test: This is the test.
#[test]
fn lone_optional_installer_failure_exits_nonzero() {
    let alone = InstallReport::build(vec![optional_outcome(
        "trusty-installer",
        false,
        "permission denied writing to bin dir",
    )]);
    assert!(!alone.all_ok);
    assert_eq!(alone.exit_code(), 2);

    let bulk = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        optional_outcome("trusty-installer", false, "no prebuilt for this platform"),
    ]);
    assert!(
        bulk.all_ok,
        "a bulk install runs from a working installer; failing to refresh it \
         must not fail the whole stack"
    );
    assert_eq!(bulk.exit_code(), 0);
}

/// Why (#5806): `build(vec![])` was vacuously `all_ok: true` — `.all()` over an
/// empty iterator, the same shape the required-filter fix removes one line up.
/// `run` returns early on an empty selection so nothing reaches it today, but
/// "installed nothing" is not evidence of a successful install, and leaving the
/// shape inside the function being fixed for it is how it comes back.
/// What: asserts an empty report is not `all_ok` and exits 2.
/// Test: This is the test.
#[test]
fn empty_report_is_not_all_ok() {
    let empty = InstallReport::build(Vec::new());
    assert!(
        !empty.all_ok,
        "a report over zero members must not claim every member installed"
    );
    assert_eq!(empty.exit_code(), 2);
}

/// Why (#5806): the machine verdict was fixed and the human one was not. For an
/// all-optional selection that failed, the footer printed `installed 0/0
/// required component(s)`, an INFO-level "skipped", and then a green VERIFIED —
/// while `build` exited 2. One run, two channels, opposite stories.
/// What: asserts a lone failed OPTIONAL member produces a `0/1 selected`
/// headline, an ERROR line naming the failure, and NO informational "skipped"
/// line — and that the summary agrees with `all_ok` in every case.
/// Test: This is the test.
#[test]
fn all_optional_failure_summary_does_not_read_as_success() {
    let report = InstallReport::build(vec![optional_outcome("tga", false, "network error")]);
    let lines = install_report::summary_lines(&report);

    assert_eq!(lines.headline, "installed 0/1 selected component(s)");
    assert_eq!(lines.errors, vec!["tga: network error".to_owned()]);
    assert!(
        lines.skipped.is_empty(),
        "a failure the exit code gates on must not be downgraded to `skipped`: {:?}",
        lines.skipped
    );
    assert!(!report.all_ok);
    assert_eq!(
        lines.errors.is_empty(),
        report.all_ok,
        "the human summary and `all_ok` must not disagree"
    );
}

/// Why (#5806): the graceful-degrade wording this fix must NOT break. With a
/// REQUIRED member present, an OPTIONAL member's failure still reads as an
/// informational skip rather than a scary error, and the headline still counts
/// the required subset.
/// What: asserts a healthy REQUIRED member beside a failed OPTIONAL one yields
/// `1/1 required`, no errors, and one `skipped` line.
/// Test: This is the test.
#[test]
fn summary_lines_match_the_gating_set() {
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        optional_outcome("tga", false, "no prebuilt for this platform"),
    ]);
    let lines = install_report::summary_lines(&report);

    assert_eq!(lines.headline, "installed 1/1 required component(s)");
    assert!(lines.errors.is_empty(), "{:?}", lines.errors);
    assert_eq!(lines.skipped.len(), 1);
    assert!(lines.skipped[0].starts_with("tga: skipped"));
    assert!(report.all_ok);
}

/// Why: #5518 — `summary_lines` degrades every non-gating failure to
/// `skipped (no prebuilt for this platform)`, which is the exact sentence a
/// tamper signal must never wear. Left alone it would have re-hidden an
/// optional member's mismatch on the human path while `all_ok` failed the run,
/// putting the two channels back into the disagreement #5806 closed.
/// What: an optional member with `integrity_ok: false` beside a healthy
/// required one; asserts the footer carries an error naming it and no `skipped`
/// line, and that the routine optional failure still reads as a skip.
/// Test: This is the test.
#[test]
fn an_optional_members_checksum_mismatch_is_never_summarised_as_skipped() {
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            integrity_ok: false,
            ..optional_outcome("tga", false, "SECURITY: checksum mismatch for tga 2.18.0")
        },
    ]);
    let lines = install_report::summary_lines(&report);

    assert!(
        lines.skipped.is_empty(),
        "a tampered artifact must never be summarised as a skip: {:?}",
        lines.skipped
    );
    assert_eq!(lines.errors.len(), 1, "{:?}", lines.errors);
    assert!(
        lines.errors[0].contains("tga") && lines.errors[0].contains("checksum mismatch"),
        "the error line must name the member and the mismatch: {:?}",
        lines.errors
    );
    assert!(!report.all_ok);

    // The graceful degrade it sits beside is unchanged.
    let degraded = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        optional_outcome("tga", false, "no prebuilt for this platform"),
    ]);
    let degraded_lines = install_report::summary_lines(&degraded);
    assert!(degraded_lines.errors.is_empty());
    assert_eq!(degraded_lines.skipped.len(), 1);
}

/// Why (#5806): `summary_lines_match_the_gating_set` pins ONE selection shape,
/// so the agreement between the footer and `all_ok` held there by construction
/// rather than by rule. The defect this change closes was the two channels
/// deriving the gating partition separately — pin the agreement across every
/// shape the partition can take, so re-deriving it anywhere fails a test rather
/// than shipping.
/// What: over eight selections — all-required, all-optional and mixed, each
/// healthy and each failing, plus the service-failure dimension — asserts
/// `summary_lines(&r).errors.is_empty() == r.all_ok`, and that the table
/// exercises both verdicts rather than passing vacuously.
///
/// The empty selection is excluded deliberately: `build(vec![])` is `all_ok:
/// false` with no member able to fail, which `empty_report_is_not_all_ok`
/// covers and `summary_lines`'s postcondition documents as the one exception.
/// Test: This is the test.
#[test]
fn summary_errors_agree_with_all_ok_across_selection_shapes() {
    let service_failed = |member: &str, required: bool| {
        let mut o = if required {
            outcome(member, true, "installed")
        } else {
            optional_outcome(member, true, "installed")
        };
        o.service_ok = false;
        o.service_detail = "launchd bootstrap failed".to_owned();
        o
    };

    // #5812: a member that installed and bootstrapped cleanly but is shadowed
    // on $PATH by an earlier, different copy of the same name.
    let shadowed = |member: &str, required: bool| {
        let mut o = if required {
            outcome(member, true, "installed")
        } else {
            optional_outcome(member, true, "installed")
        };
        o.shadow_ok = false;
        o.shadow_detail = format!("`{member}` on PATH resolves to a different copy");
        o
    };

    let cases: Vec<(&str, Vec<InstallOutcome>)> = vec![
        (
            "all required, healthy",
            vec![outcome("a", true, "installed"), outcome("b", true, "ok")],
        ),
        (
            "all required, one binary failure",
            vec![outcome("a", true, "installed"), outcome("b", false, "boom")],
        ),
        (
            "all required, one service failure",
            vec![outcome("a", true, "installed"), service_failed("b", true)],
        ),
        // #5812: `ok && service_ok && !shadow_ok` — the one `all_ok` input the
        // footer used to leave out, so it printed `installed 1/1 required
        // component(s)` with no error line while `build` exited 2.
        (
            "all required, one shadowed member",
            vec![outcome("a", true, "installed"), shadowed("b", true)],
        ),
        (
            "mixed, required member shadowed",
            vec![
                shadowed("a", true),
                optional_outcome("b", true, "installed"),
            ],
        ),
        (
            "all optional, healthy",
            vec![
                optional_outcome("a", true, "installed"),
                optional_outcome("b", true, "installed"),
            ],
        ),
        (
            "all optional, one binary failure",
            vec![
                optional_outcome("a", true, "installed"),
                optional_outcome("b", false, "boom"),
            ],
        ),
        (
            "all optional, lone service failure",
            vec![service_failed("a", false)],
        ),
        (
            "mixed, optional failure degrades gracefully",
            vec![
                outcome("a", true, "installed"),
                optional_outcome("b", false, "no prebuilt for this platform"),
            ],
        ),
        (
            "mixed, required failure gates",
            vec![
                outcome("a", false, "boom"),
                optional_outcome("b", true, "installed"),
            ],
        ),
        // #5518: the one shape where a NON-gating member decides the verdict.
        // `build` fails the run for it, so the footer must carry an error line
        // or the two channels disagree again.
        (
            "mixed, optional member's checksum mismatch",
            vec![
                outcome("a", true, "installed"),
                InstallOutcome {
                    integrity_ok: false,
                    ..optional_outcome("b", false, "SECURITY: checksum mismatch for b 1.0.0")
                },
            ],
        ),
        // #13675: a non-gating member's failed service step fails the run.
        (
            "mixed, optional member's service failure",
            vec![outcome("a", true, "installed"), service_failed("b", false)],
        ),
    ];

    let (mut verdicts_ok, mut verdicts_failed) = (0, 0);
    for (shape, members) in cases {
        let report = InstallReport::build(members);
        let lines = install_report::summary_lines(&report);
        assert_eq!(
            lines.errors.is_empty(),
            report.all_ok,
            "{shape}: the human footer and `all_ok` disagree — errors {:?}, all_ok {}",
            lines.errors,
            report.all_ok
        );
        if report.all_ok {
            verdicts_ok += 1;
        } else {
            verdicts_failed += 1;
        }
    }
    assert!(
        verdicts_ok > 0 && verdicts_failed > 0,
        "the table must exercise both verdicts, not pass vacuously: \
         {verdicts_ok} ok / {verdicts_failed} failed"
    );
}

/// Why (#13675, fail-open guard): trusty-browser is optional, so its
/// `service_ok: false` (the broker NOT restarted, still on the old binary)
/// fell outside the gating split: bare `tctl install` exited 0 with
/// `all_ok: true` while `tctl upgrade` exited 2 for the same state.
/// What: a required clean row plus a browser row with `ok: true, service_ok:
/// false` is not clean, exits 2, and the footer error names the browser's
/// service line; a soft member's failed service step still never gates.
/// Test: This is the test.
#[test]
fn an_optional_browser_left_on_the_old_binary_fails_the_install_13675() {
    let line = "trusty-browser: the com.trusty.browser broker was NOT restarted and still \
                runs the previous binary";
    let browser = InstallOutcome {
        service_ok: false,
        service_detail: line.to_owned(),
        ..optional_outcome("trusty-browser", true, "installed")
    };
    let report = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        browser.clone(),
    ]);
    assert!(!report.all_ok, "a broker on the old binary is not clean");
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains("NOT restarted")),
        "{lines:?}"
    );
    assert!(lines.skipped.is_empty(), "{lines:?}");

    let soft = InstallReport::build(vec![
        outcome("trusty-search", true, "installed"),
        InstallOutcome {
            soft: true,
            ..browser
        },
    ]);
    assert!(soft.all_ok, "#10042: a soft member never gates the run");
}

/// Why: #2566 review — a binary can install cleanly (`ok: true`) while its
/// SERVICE bootstrap genuinely fails; the report must not claim
/// `all_ok: true` in that case (the exact failure class #2557 existed
/// because of: a "successfully installed" daemon that never actually
/// works). A `Skipped` service outcome (opt-out, non-service member, or
/// plist already present) must NOT be treated as a failure.
/// What: one member with `ok: true, service_ok: false` → `all_ok == false`;
/// a second report with `ok: true, service_ok: true` (skip case) →
/// `all_ok == true`.
/// Test: this is the test.
#[test]
fn report_all_ok_reflects_service_failure() {
    let failed = InstallReport::build(vec![InstallOutcome {
        member: "trusty-search".to_owned(),
        ok: true,
        detail: "installed".to_owned(),
        service_ok: false,
        service_detail: "service bootstrap failed (non-fatal): boom".to_owned(),
        shadow_ok: true,
        shadow_detail: String::new(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }]);
    assert!(
        !failed.all_ok,
        "a genuine service bootstrap failure must flip all_ok to false"
    );
    assert_eq!(failed.exit_code(), 2);

    let skipped = InstallReport::build(vec![InstallOutcome {
        member: "trusty-search".to_owned(),
        ok: true,
        detail: "installed".to_owned(),
        service_ok: true,
        service_detail: "launchd plist already present — left untouched".to_owned(),
        shadow_ok: true,
        shadow_detail: String::new(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }]);
    assert!(
        skipped.all_ok,
        "a skipped (not failed) service bootstrap must not flip all_ok"
    );
    assert_eq!(skipped.exit_code(), 0);
}

/// Why: #3554 — a just-installed binary that is provably PATH-shadowed by a
/// stale copy is a genuine "looks installed, actually not live" failure; the
/// report must not claim `all_ok: true` in that case, mirroring the
/// service-bootstrap-failure precedent above.
/// What: one member with `ok: true, shadow_ok: false` → `all_ok == false`
/// and exit code 2; a `shadow_ok: true` (clear) member → `all_ok == true`.
/// Test: this is the test.
#[test]
fn report_all_ok_reflects_shadow_failure() {
    let shadowed = InstallReport::build(vec![InstallOutcome {
        member: "trusty-mpm".to_owned(),
        ok: true,
        detail: "installed".to_owned(),
        service_ok: true,
        service_detail: String::new(),
        shadow_ok: false,
        shadow_detail: "PATH SHADOWED: installed trusty-mpm 0.19.29 to /x/.local/bin/tm, but \
                         the shell resolves `tm` to /x/.cargo/bin/tm (0.19.26)"
            .to_owned(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }]);
    assert!(
        !shadowed.all_ok,
        "a genuine PATH-shadow condition must flip all_ok to false"
    );
    assert_eq!(shadowed.exit_code(), 2);

    let clear = InstallReport::build(vec![outcome("trusty-mpm", true, "installed")]);
    assert!(
        clear.all_ok,
        "a clear (non-shadowed) install must not flip all_ok"
    );
    assert_eq!(clear.exit_code(), 0);
}

/// Why: #3527 — trusty-mpm's supervisor bootstrap must respect the SAME
/// `--no-service` / `TCTL_NO_SERVICE_BOOTSTRAP` opt-out as every other
/// daemon, even though its `ManageStrategy::OwnVerb` makes
/// `plans_service_bootstrap` always `false` for it.
/// What: asserts the predicate is `true` only when `service_enabled` AND
/// the member is trusty-mpm; `false` for a disabled flag or a different
/// member.
/// Test: This is the test.
#[test]
fn plans_mpm_supervisor_bootstrap_respects_flag() {
    let mpm = stable_member_for_test("trusty-mpm", "trusty-mpm", ManageStrategy::OwnVerb);
    let search = stable_member_for_test("trusty-search", "trusty-search", ManageStrategy::Launchd);

    assert!(plans_mpm_supervisor_bootstrap(&mpm, true));
    assert!(
        !plans_mpm_supervisor_bootstrap(&mpm, false),
        "--no-service / TCTL_NO_SERVICE_BOOTSTRAP must disable the supervisor bootstrap too"
    );
    assert!(
        !plans_mpm_supervisor_bootstrap(&search, true),
        "the predicate must only ever apply to trusty-mpm"
    );
}

/// Why: #2560 — the folded report's `all_ok` (and hence exit code) must
/// reflect a verify-tail failure even though the binary + service install
/// itself succeeded — never silently report success over a down daemon.
/// What: an all-ok binary install report folded with a `verified: false`
/// verify tail flips to `all_ok == false`; folded with `verified: true` it
/// stays `true`.
/// Test: This is the test.
#[test]
fn with_verify_failure_flips_all_ok() {
    let base = InstallReport::build(vec![outcome("trusty-search", true, "installed")]);
    assert!(base.all_ok);

    let verify_failed = crate::commands::verify_tail::VerifyTailReport {
        command: "install.verify",
        ensure_ok: true,
        ensure_skipped: Vec::new(),
        members: Vec::new(),
        verified: false,
        services_skipped: None,
    };
    let folded = base.clone().with_verify(verify_failed);
    assert!(
        !folded.all_ok,
        "a verify-tail failure must flip all_ok to false"
    );
    assert_eq!(folded.exit_code(), 2);
}

/// Why: the converse of the above — a verified success must NOT disturb an
/// already-ok report.
/// What: folding a `verified: true` verify tail leaves `all_ok == true`.
/// Test: This is the test.
#[test]
fn with_verify_success_preserves_all_ok() {
    let base = InstallReport::build(vec![outcome("trusty-search", true, "installed")]);
    let verify_ok = crate::commands::verify_tail::VerifyTailReport {
        command: "install.verify",
        ensure_ok: true,
        ensure_skipped: Vec::new(),
        members: Vec::new(),
        verified: true,
        services_skipped: None,
    };
    let folded = base.with_verify(verify_ok);
    assert!(folded.all_ok);
    assert_eq!(folded.exit_code(), 0);
}

/// Why (#12485): the `--no-service` opt-out must never mask a broken install.
/// What: its verify report folded into a report with a failed member still
/// exits 2; with every member installed it exits 0.
/// Test: This is the test.
#[test]
fn no_service_verify_keeps_a_failed_install_non_zero_12485() {
    let daemons = crate::commands::stable_set::daemon_members();
    let skipped = crate::commands::verify_tail::VerifyTailReport::services_skipped(&daemons);
    let passed = InstallReport::build(vec![outcome("trusty-search", true, "installed")])
        .with_verify(skipped.clone());
    assert_eq!(passed.exit_code(), 0);
    let failed =
        InstallReport::build(vec![outcome("trusty-search", false, "boom")]).with_verify(skipped);
    assert_eq!(
        failed.exit_code(),
        2,
        "--no-service masked a failed install"
    );
}

/// Why: The exit code must track the verdict for automation.
/// What: Asserts 0 for all-ok and 2 for a failure.
/// Test: This is the test.
#[test]
fn exit_code_reflects_all_ok() {
    let ok = InstallReport::build(vec![outcome("a", true, "")]);
    assert_eq!(ok.exit_code(), 0);
    let bad = InstallReport::build(vec![outcome("a", false, "x")]);
    assert_eq!(bad.exit_code(), 2);
}

// #4964: `cargo_bin_dir_from_env`'s two tests moved to `trusty-common` as
// `bin_resolve::tests::canonical_bin_dir_from_*` — the local copy of the rule
// they covered was one of five, and is now the shared
// `trusty_common::bin_resolve::canonical_bin_dir`. The coverage is unchanged
// (same three cases, plus a fourth for the no-home case); it just lives beside
// the one implementation.

/// Why (#4964): `binary_size` used to join a bare binary NAME onto the cargo
/// bin dir while `install_one` writes to `install_dir` — so on the prebuilt
/// branch it stat'ed a stale copy, or nothing at all, and the component
/// table's size column described a file this run never touched. Taking the
/// concrete path removes the second directory entirely.
/// What: the reported size is the byte length of the file AT THE GIVEN PATH,
/// in a directory that is provably not any cargo bin dir.
/// Test: This is the test.
#[test]
fn binary_size_reads_the_concrete_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("trusty-search");
    std::fs::write(&path, b"0123456789").expect("write");
    assert_eq!(binary_size(&path), 10);
}

/// Why: the size column must still render for a binary that cannot be stat'ed
/// (a permissions failure, a race with an external mover) rather than aborting
/// the install report.
/// What: a missing path reports 0.
/// Test: This is the test.
#[test]
fn binary_size_is_zero_for_a_missing_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(binary_size(&dir.path().join("absent-4964")), 0);
}

// ── select_prebuilt_bin_path / cargo_fallback_bin_path (#3554 review — MEDIUM) ──
//
// These pin the exact glue that two of the three original #3554 bugs lived
// in: picking the CONCRETE just-installed path rather than re-deriving it by
// name. Extracted as pure functions specifically because `install_one` can't
// be exercised in a unit test without a live network round-trip
// (`download::try_install_prebuilt` hits GitHub Releases).

/// Why: the common case — `paths` (as `download::try_install_prebuilt`
/// actually returns them) already live under `install_dir`; the selector
/// must pick the entry matching `binary` by exact file-name equality.
/// What: three siblings under one dir; selecting `"tm"` returns exactly
/// `install_dir.join("tm")`.
/// Test: This is the test.
#[test]
fn select_prebuilt_bin_path_matches_by_filename() {
    let install_dir = std::path::PathBuf::from("/home/x/.local/bin");
    let paths = vec![
        install_dir.join("trusty-search"),
        install_dir.join("tm"),
        install_dir.join("trusty-mpm"),
    ];
    assert_eq!(
        select_prebuilt_bin_path(&paths, "tm", &install_dir),
        install_dir.join("tm")
    );
}

/// Why: `paths` not containing the requested binary at all must not panic —
/// the defensive fallback must still resolve to a path INSIDE `install_dir`
/// (never `None`, never a path elsewhere).
/// What: `paths` has no entry named `tm`; selecting `tm` falls back to
/// `install_dir.join("tm")`.
/// Test: This is the test.
#[test]
fn select_prebuilt_bin_path_falls_back_when_no_match() {
    let install_dir = std::path::PathBuf::from("/home/x/.local/bin");
    let paths = vec![install_dir.join("trusty-search")];
    assert_eq!(
        select_prebuilt_bin_path(&paths, "tm", &install_dir),
        install_dir.join("tm"),
        "defensive fallback must still point inside install_dir"
    );
}

/// Why: the selector matches by exact file-name EQUALITY, never substring —
/// `tm` must not accidentally match `trusty-mpm` (a real sibling in the same
/// tarball placement) just because one contains a similar sequence.
/// What: `paths` contains only `trusty-mpm`; selecting `tm` must NOT return
/// it — it falls back to `install_dir.join("tm")` instead.
/// Test: This is the test.
#[test]
fn select_prebuilt_bin_path_does_not_substring_match() {
    let install_dir = std::path::PathBuf::from("/home/x/.local/bin");
    let paths = vec![install_dir.join("trusty-mpm")];
    assert_eq!(
        select_prebuilt_bin_path(&paths, "tm", &install_dir),
        install_dir.join("tm"),
        "must not substring-match trusty-mpm for binary name tm"
    );
}

/// Why: the cargo-install fallback path must resolve to a concrete path
/// ending in the requested binary name, regardless of which directory
/// `cargo_bin_dir()` (or the `install_dir` fallback) resolves to on the test
/// host.
/// What: the returned path's file name is exactly `binary`.
/// Test: This is the test.
#[test]
fn cargo_fallback_bin_path_joins_binary_onto_cargo_bin_dir() {
    let install_dir = std::path::PathBuf::from("/home/x/.local/bin");
    let p = cargo_fallback_bin_path("tm", &install_dir);
    assert_eq!(p.file_name().and_then(|f| f.to_str()), Some("tm"));
}

/// Why (#3846 code-critic MEDIUM): the pre-fix "existed_before" check
/// resolved a SINGLE fixed directory (`install_dir`, where the prebuilt path
/// writes) before `install_one` knew which `Outcome` branch would fire. That
/// silently produced the WRONG "fresh install" verdict whenever the
/// `cargo install` fallback branch actually landed the binary in a
/// DIFFERENT directory (the cargo bin dir) — e.g. a REINSTALL where a prior
/// `cargo install` run already placed the binary there, but nothing ever
/// sat at the preferred dir.
/// What: Simulates exactly that scenario with two tempdirs standing in for
/// the preferred dir and the cargo bin dir: a file exists ONLY at the cargo
/// bin path. Asserts `existed_before_at_both` reports `false` for the
/// preferred path and `true` for the cargo bin path — i.e. the fallback
/// branch's guidance would correctly select the reinstall variant instead
/// of wrongly reporting a fresh install.
/// Test: This is the test.
#[test]
fn existed_before_at_both_distinguishes_preferred_from_cargo_bin_dir() {
    let preferred_dir = tempfile::tempdir().expect("tempdir");
    let cargo_dir = tempfile::tempdir().expect("tempdir");
    let binary = "trusty-search";

    // Nothing was ever placed at the preferred dir; a prior `cargo install`
    // already placed the binary at the cargo bin dir.
    std::fs::write(cargo_dir.path().join(binary), b"stub").expect("write stub binary");

    let (existed_preferred, existed_cargo) = existed_before_at_both(
        &preferred_dir.path().join(binary),
        &cargo_dir.path().join(binary),
    );
    assert!(
        !existed_preferred,
        "nothing was ever placed in the preferred dir"
    );
    assert!(
        existed_cargo,
        "a binary already sat at the cargo bin dir before this run"
    );
}

/// Why: An unknown member must be a clean error (exit 3), not a silent skip.
/// What: Calls `run` with a bogus member in `--json` mode; asserts exit 3.
/// Test: This is the test.
#[test]
fn run_unknown_member_is_error() {
    let code = run(
        &["not-a-real-tool".to_owned()],
        true,
        true,
        false,
        false,
        false,
        true,
    );
    assert_eq!(code, 3);
}

/// Why: #2112 — `--dry-run` must preview and exit 0 WITHOUT installing,
/// regardless of `--yes`. A `--json` invocation keeps the test hermetic
/// (no interactive picker, no TTY-dependent branch).
/// What: Calls `run` with `dry_run: true`, `yes: false`; asserts exit 0.
/// Test: This is the test.
#[test]
fn run_dry_run_exits_zero() {
    let code = run(&["tga".to_owned()], false, true, false, true, false, true);
    assert_eq!(code, 0);
}

// #2112 review (HIGH): a `run_non_tty_no_yes_refuses` test previously
// called the real `run()` relying on the test harness's ambient stdin not
// being a TTY. That is unsound: on a developer's interactive terminal
// `is_tty()` returns true → `InstallGate::NeedsPrompt` → `prompt_yes_no`
// blocks forever on `stdin().read_line()`, hanging the test suite. The
// #2112 regression this was meant to guard — non-TTY + no `--yes` must
// REFUSE — is already exhaustively covered, TTY-independent, by
// `super::install_gate::tests::decide_non_tty_refuses` (mirrors the
// established `upgrade.rs`/`update_engine.rs` split: `resolve_and_apply`
// is side-effecting and validated manually, `decide_apply` is the unit-
// tested pure gate). No `run()`-level replacement is added here.

/// Why: The `--dry-run` JSON envelope is a public contract; pin its shape
/// and the `service_bootstrap` derivation (enabled AND launchd-managed).
/// What: Builds a report over a launchd daemon + a non-daemon with service
/// bootstrap enabled; asserts per-member `service_bootstrap` values.
/// Test: This is the test.
#[test]
fn dry_run_report_shape() {
    let members = vec![
        stable_member_for_test("trusty-search", "trusty-search", ManageStrategy::Launchd),
        stable_member_for_test("tga", "tga", ManageStrategy::None),
    ];
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    let report = build_dry_run_report(&members, true, dir);
    assert_eq!(report.command, "install");
    assert!(report.dry_run);
    assert!(report.service_bootstrap_enabled);
    assert_eq!(report.members.len(), 2);
    assert!(
        report.members[0].service_bootstrap,
        "launchd member should plan a service bootstrap"
    );
    assert!(
        !report.members[1].service_bootstrap,
        "non-daemon member must not plan a service bootstrap"
    );

    let disabled = build_dry_run_report(&members, false, dir);
    assert!(
        !disabled.members[0].service_bootstrap,
        "disabled service bootstrap must suppress every member"
    );
}

/// Why: #2112 review (MEDIUM) — `--dry-run` always bypasses the
/// interactive picker (`run`'s picker gate requires `!dry_run`), so a
/// no-members `--dry-run` must preview the FULL stable set, not whatever
/// subset a TTY-driven picker might otherwise offer. `run()`'s exit code
/// can't be inspected for the resolved set without capturing stdout, so
/// this pins the composition `run()` itself uses:
/// `select_members_transitive(&[])` (what an empty `members` slice
/// resolves to) fed into `build_dry_run_report`.
/// What: Resolving `&[]` yields every [`stable_set`] member tctl can
/// install (#10130: internal members excluded), in order, and the dry-run
/// report carries them all. #13770: on a host holding every binary, so the
/// opt-in member is in the bare scope too.
/// Test: This is the test.
#[test]
fn dry_run_full_set_when_no_members_named() {
    let resolved = select_members_transitive_on(&[], |_| true);
    let all: Vec<StableMember> = stable_set().into_iter().filter(|m| !m.internal).collect();
    assert_eq!(
        resolved.members.len(),
        all.len(),
        "empty members must resolve to the full stable set"
    );

    let report = build_dry_run_report(
        &resolved.members,
        true,
        std::path::Path::new("/tmp/tctl-test-bin"),
    );
    let names: Vec<&str> = report.members.iter().map(|m| m.member.as_str()).collect();
    let expected: Vec<&str> = all.iter().map(|m| m.crate_name.as_str()).collect();
    assert_eq!(
        names, expected,
        "dry-run preview must list every stable-set member, in order, when none are named"
    );
}

/// Why (#5805): THE acceptance case. `tctl install trusty-installer
/// --dry-run` returned `{"error": "unknown member(s): trusty-installer"}` and
/// exit 3; it must now resolve, preview, and exit 0. `run` is called with
/// `--json` so the interactive picker and the TTY-dependent confirmation gate
/// are both bypassed — `--dry-run` returns before any install side effect, so
/// this test writes nothing to disk.
/// What: asserts exit 0 for both spellings the crate answers to,
/// `trusty-installer` and the `tctl` alias binary.
/// Test: This is the test.
#[test]
fn run_dry_run_accepts_the_installer_itself() {
    for name in ["trusty-installer", "tctl"] {
        let code = run(&[name.to_owned()], false, true, false, true, false, true);
        assert_eq!(
            code, 0,
            "`tctl install {name} --dry-run` must succeed, not report an unknown member"
        );
    }
}

/// Why (#5805): the second half of the acceptance case — the preview must name
/// the destination #5777 canonicalised. Before this change the report had no
/// `install_dir` field at all, so an operator could not tell from a dry run
/// whether the install would land in `$CARGO_HOME/bin` or somewhere a stale
/// copy earlier on PATH would keep shadowing.
/// What: asserts the reported directory is exactly what
/// `download::install_dir_or_fallback()` resolves — the same call
/// `install_one` makes, so the preview cannot name a directory the install
/// would not use — and that it ends in `/bin`.
/// Test: This is the test.
#[test]
fn dry_run_names_the_canonical_install_dir() {
    let members = select_members_transitive(&["trusty-installer".to_owned()]).members;
    let expected = crate::download::install_dir_or_fallback();
    let report = build_dry_run_report(&members, true, &expected);
    assert_eq!(report.install_dir, expected.display().to_string());
    assert!(
        report.install_dir.ends_with("/bin"),
        "the canonical destination is a bin dir: {}",
        report.install_dir
    );
}

/// Why (#5805): the crate ships TWO binaries and the preview listed one. An
/// operator reading `trusty-installer -> trusty-installer` would not learn
/// that `tctl` — the name they actually type — is also about to be replaced.
/// What: asserts the installer's preview row lists both binaries, and that no
/// member's row is empty (the shared table falls back to `[crate_name]`).
/// Test: This is the test.
#[test]
fn dry_run_lists_both_installer_binaries() {
    let all = select_members_transitive(&[]).members;
    let report = build_dry_run_report(&all, true, std::path::Path::new("/tmp/tctl-test-bin"));
    let installer = report
        .members
        .iter()
        .find(|m| m.member == "trusty-installer")
        .expect("the installer previews as a member");
    assert!(installer.binaries.contains(&"trusty-installer".to_owned()));
    assert!(
        installer.binaries.contains(&"tctl".to_owned()),
        "the preview must name the `tctl` alias it also replaces: {:?}",
        installer.binaries
    );
    for m in &report.members {
        assert!(!m.binaries.is_empty(), "{} previewed no binary", m.member);
    }
}

/// Why (#5805): membership pulls a member into the daemon-shaped subcommands,
/// and `tctl start trusty-installer` must not try to bootstrap a launchd job
/// for a CLI. `plans_service_bootstrap` is the shared predicate the preview
/// and the real install loop both read, so pinning it here pins both.
/// What: asserts the installer plans no service bootstrap even with service
/// bootstrapping fully enabled.
/// Test: This is the test.
#[test]
fn installer_never_plans_a_service_bootstrap() {
    let members = select_members_transitive(&["trusty-installer".to_owned()]).members;
    let report = build_dry_run_report(&members, true, std::path::Path::new("/tmp/tctl-test-bin"));
    assert!(report.service_bootstrap_enabled);
    assert!(
        !report.members[0].service_bootstrap,
        "a non-daemon must never plan a launchd service bootstrap"
    );
}

/// Test-only `StableMember` builder — its fields are public for reads but
/// `stable_set` only constructs instances via its own invariant-deriving
/// constructor; this builds one directly for the dry-run shaping test.
fn stable_member_for_test(crate_name: &str, binary: &str, manage: ManageStrategy) -> StableMember {
    StableMember {
        crate_name: crate_name.to_owned(),
        binary: binary.to_owned(),
        daemon: manage == ManageStrategy::Launchd,
        manage,
        required: true,
        soft: false,
        internal: false,
        no_contract_verbs: false,
    }
}

/// Why: The live checklist row must stay a single line; a long or multi-line
/// `anyhow` error chain (e.g. the #3554 health-gate mismatch message, which
/// embeds a raw `--version` output) must never wrap the block.
/// What: Asserts a multi-line error keeps only its first line, and a long
/// first line is truncated to 80 chars with a trailing `…`.
/// Test: This is the test.
#[test]
fn short_reason_truncates_long_and_multiline_errors() {
    let multiline = anyhow::anyhow!("first line\nsecond line\nthird line");
    assert_eq!(short_reason(&multiline), "first line");

    let long = anyhow::anyhow!("x".repeat(120));
    let got = short_reason(&long);
    assert_eq!(got.chars().count(), 81); // 80 chars + the `…` marker
    assert!(got.ends_with('…'));

    let short = anyhow::anyhow!("network timeout");
    assert_eq!(short_reason(&short), "network timeout");
}

/// Why (#4470 HIGH-1, the end-to-end proof): the defect was invisible at the
/// `bootstrap_one` layer — every port-guard test passed while `tctl install`
/// still exited 0 reporting `all_ok: true`, because the call site classified
/// failure with an inline `matches!(action, Failed(_))` that never learned
/// about `RefusedForeignPort`. A guard that detects an orphan and then reports
/// success to automation is worse than no guard. This test crosses the layer
/// boundary that hid it, composing the REAL action→`service_ok` mapping with
/// the REAL report builder and exit-code derivation.
///
/// It fails if `RefusedForeignPort` is dropped from `BootstrapAction::
/// is_failure`: `service_ok` flips to `true`, `all_ok` to `true`, exit code
/// to 0.
///
/// What: a REQUIRED member whose service bootstrap was refused must yield
/// `all_ok == false` and a non-zero exit code.
/// Test: This is the test.
#[test]
fn refused_foreign_port_drives_all_ok_false_and_a_nonzero_exit_code() {
    let action = crate::commands::service_bootstrap::BootstrapAction::RefusedForeignPort(
        "port 7878 is held by pid 9931, which launchd does not supervise".to_owned(),
    );
    // The exact mapping `install_all` performs at its call site.
    let service_ok = !action.is_failure();
    assert!(
        !service_ok,
        "precondition: a refusal must classify as a service-bootstrap failure"
    );

    let report = InstallReport::build(vec![InstallOutcome {
        member: "trusty-search".to_owned(),
        ok: true,
        detail: "installed".to_owned(),
        service_ok,
        service_detail: action.note("trusty-search"),
        shadow_ok: true,
        shadow_detail: String::new(),
        required: true,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }]);

    assert!(
        !report.all_ok,
        "a refused bootstrap must never report all_ok: true — the daemon is not running"
    );
    assert_ne!(
        report.exit_code(),
        0,
        "`tctl install` must exit non-zero when the #4470 port guard refused"
    );
}

/// REGRESSION (#6290): the install pass VISITS a member whose service is
/// retired, so its stale unit actually gets evicted.
///
/// Why: `plans_service_bootstrap` gated on `manage == Launchd`, and
/// `manage_strategy_for` gives a retired member `ManageStrategy::None`. Those
/// two correct-in-isolation rules composed into a member the install loop
/// skipped entirely, so `bootstrap_one`'s eviction branch — its only production
/// caller being this predicate's call site — never ran on any host. The
/// pre-existing `retired_review_has_no_service_install` passed only because it
/// calls `bootstrap_one` directly, bypassing the gate that strands it.
///
/// This drives the shared predicate through `build_dry_run_report`, the same
/// function the real install loop consults, using the manage strategy
/// PRODUCTION derives rather than a hand-picked one.
#[test]
fn plans_service_bootstrap_visits_a_retired_member() {
    let manage = crate::commands::stable_set::manage_strategy_for("trusty-review", true);
    assert_eq!(
        manage,
        ManageStrategy::None,
        "a retired member has no lifecycle to control — that part is correct"
    );

    let members = vec![stable_member_for_test(
        "trusty-review",
        "trusty-review",
        manage,
    )];
    let report = build_dry_run_report(&members, true, std::path::Path::new("/tmp/tctl-test-bin"));

    assert!(
        report.members[0].service_bootstrap,
        "a retired member must still be visited, to EVICT its unit — otherwise \
         com.trusty.review stays loaded and respawning on every host forever"
    );

    let disabled =
        build_dry_run_report(&members, false, std::path::Path::new("/tmp/tctl-test-bin"));
    assert!(
        !disabled.members[0].service_bootstrap,
        "--no-service must still suppress the visit"
    );
}

// ── Bundle keywords (#4714) ──────────────────────────────────────────────────
// These exercise the composition `run` itself performs — `expand_bundles`
// feeding `select_members_transitive` — rather than re-deriving the sets, so a
// regression in either half surfaces here.

/// Why (#4714): `tctl install core` must resolve to exactly the always-on
/// substrate `tctl up` boots as STAGE 1, in stable-set (topological) order.
/// What: Expands the keyword and resolves it the way `run` does; asserts the
/// resolved crate names and that nothing was reported unknown.
/// Test: This is the test.
#[test]
fn bundle_core_resolves_to_the_two_core_daemons() {
    let resolved = select_members_transitive(&expand_bundles(&["core".to_owned()]));
    assert!(
        resolved.unknown.is_empty(),
        "core must resolve cleanly, got unknown: {:?}",
        resolved.unknown
    );
    let names: Vec<&str> = resolved
        .members
        .iter()
        .map(|m| m.crate_name.as_str())
        .collect();
    assert_eq!(names, ["trusty-search", "trusty-memory"]);
}

/// Why (#4714): `tctl install agents` must resolve to the members a verified
/// from-scratch install has to bring up, CLOSED over the runtime-dependency
/// graph — trusty-review pulls trusty-analyze in, so the closure is strictly
/// larger than the four `required` members.
/// What: Asserts the resolved order and that trusty-analyze arrives as a
/// transitively-added member rather than an explicit one.
/// Test: This is the test.
#[test]
fn bundle_agents_resolves_transitively_in_topological_order() {
    let resolved = select_members_transitive(&expand_bundles(&["agents".to_owned()]));
    assert!(
        resolved.unknown.is_empty(),
        "agents must resolve cleanly, got unknown: {:?}",
        resolved.unknown
    );
    let names: Vec<&str> = resolved
        .members
        .iter()
        .map(|m| m.crate_name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "trusty-search",
            "trusty-memory",
            "trusty-analyze",
            "trusty-review",
            "trusty-mpm",
        ]
    );
    // #10130: mpm and analyze softly use the bus, which is internal.
    assert_eq!(
        resolved.internal_skipped,
        vec!["trusty-events".to_owned()],
        "the agents bundle skips the internal bus"
    );
    assert!(
        resolved
            .added
            .iter()
            .any(|a| a.crate_name == "trusty-analyze"),
        "trusty-analyze must be reported as pulled in by trusty-review"
    );
}

/// Why (#4714): `--dry-run` with a bundle keyword must preview and exit 0. On
/// the pre-#4714 code `core` is an unknown member and this returns 3.
/// What: Calls `run` in `--json --dry-run` mode with each keyword.
/// Test: This is the test.
#[test]
fn run_dry_run_accepts_bundle_keywords() {
    for keyword in ["core", "agents"] {
        let code = run(&[keyword.to_owned()], false, true, false, true, false, true);
        assert_eq!(code, 0, "--dry-run {keyword} must exit 0");
    }
}

/// Why (#4714): a typo must still be a clean exit-3 error, and the message must
/// now name the keywords so the operator can recover from `cores` → `core`.
/// What: Pins the message text and re-asserts the unchanged exit code.
/// Test: This is the test.
#[test]
fn unknown_members_message_names_bundle_keywords() {
    let msg = install_report::unknown_members_message(&["cores".to_owned()]);
    assert!(
        msg.starts_with("unknown member(s): cores"),
        "the pre-#4714 prefix must be unchanged: {msg}"
    );
    for keyword in crate::commands::bundles::BUNDLE_KEYWORDS {
        assert!(msg.contains(keyword), "message must name {keyword}: {msg}");
    }

    let code = run(&["cores".to_owned()], true, true, false, false, false, true);
    assert_eq!(code, 3, "an unknown keyword must still exit 3");
}

/// REGRESSION (#8415, fail-open): a supervisor plist that failed to write or
/// reload must fail the trusty-mpm member and the install's exit code; a
/// refusal or a platform skip must not.
/// What: builds the report from each verdict's `service_outcome`, exactly as
/// `install_all` does.
/// Test: This is the test.
#[test]
fn failed_supervisor_bootstrap_fails_the_install_report() {
    use super::super::plist_bootstrap::SupervisorBootstrapVerdict as V;
    let report_for = |verdict: V| {
        let (service_ok, service_detail) = verdict.service_outcome();
        InstallReport::build(vec![InstallOutcome {
            member: "trusty-mpm".to_owned(),
            ok: true,
            detail: "installed".to_owned(),
            service_ok,
            service_detail,
            shadow_ok: true,
            shadow_detail: String::new(),
            required: true,
            soft: false,
            integrity_ok: true,
            release_ok: true,
        }])
    };

    let failed = report_for(V::Failed("Load failed: 5: Input/output error".to_owned()));
    assert!(!failed.all_ok, "a failed reload must flip all_ok");
    assert_eq!(failed.exit_code(), 2);
    assert!(failed.members[0]
        .service_detail
        .contains("Input/output error"));

    for ok in [
        V::Installed,
        V::Refused("registered version is newer".to_owned()),
        V::Skipped("launchd is macOS-only".to_owned()),
    ] {
        let report = report_for(ok.clone());
        assert!(report.all_ok, "{ok:?} must not fail the install");
    }
}

/// #9396: once trusty-mpm lands, the install runs the just-placed `tm
/// content update` once — by its concrete path, after every member.
#[test]
fn install_runs_content_update_after_tm_lands() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::succeeding();
    let outcomes = vec![
        outcome("trusty-search", true, "installed"),
        outcome("trusty-mpm", true, "installed"),
    ];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    );
    // #12488: `tm install` follows; its own test is
    // `install_deploys_agents_and_skills_after_tm_lands_12488`.
    assert_eq!(
        runner.calls().first(),
        Some(&(
            dir.path().join("tm"),
            vec!["content".to_owned(), "update".to_owned()]
        ))
    );
    let content = report.content.as_ref().expect("the content step ran");
    assert!(content.ok, "{content:?}");
    assert!(
        content.detail.contains("pinned content-v0.3.0"),
        "{content:?}"
    );
    assert!(report.all_ok);
    assert_eq!(report.exit_code(), 0);
}

/// #9396 Fail-Open Check: a failed `tm content update` leaves a working
/// install — every member's outcome stands, nothing is rolled back — but the
/// run exits non-zero and the footer names `tm content update`.
#[test]
fn a_failed_content_update_keeps_the_install_and_exits_non_zero() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::failing();
    let outcomes = vec![
        outcome("trusty-search", true, "installed"),
        outcome("trusty-mpm", true, "installed"),
    ];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    );
    assert_eq!(runner.calls().len(), 1, "the step ran once, after the loop");
    assert!(
        report
            .members
            .iter()
            .all(|m| m.ok && m.service_ok && m.detail == "installed"),
        "every member's own outcome stands: {:?}",
        report.members
    );
    let content = report.content.as_ref().expect("the content step ran");
    assert!(!content.ok);
    assert!(content.detail.contains("tm content update"), "{content:?}");
    assert!(content.detail.contains("could not reach"), "{content:?}");
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains("tm content update")),
        "{lines:?}"
    );
}

/// #10588 Fail-Open Check: a placed trusty-review newer than the content `tm
/// content update` pinned fails the install, naming the missing file; the
/// check runs the placed binary, after the update.
#[test]
fn install_fails_when_content_is_older_than_a_placed_binary() {
    use crate::commands::content_step::tests::{
        placed_with_mpm_and_review, FakeRunner, PRINCIPLES,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::review_newer_than_content();
    let outcomes = vec![
        outcome("trusty-mpm", true, "installed"),
        outcome("trusty-review", true, "installed"),
    ];
    let placed = placed_with_mpm_and_review(dir.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()));
    let args = |a: &str, b: &str| vec![a.to_owned(), b.to_owned()];
    assert_eq!(
        runner.calls(),
        vec![
            (dir.path().join("tm"), args("content", "update")),
            (dir.path().join("trusty-review"), args("content", "check")),
        ]
    );
    let content = report.content.as_ref().expect("the content step ran");
    assert!(!content.ok, "{content:?}");
    assert!(content.detail.contains(PRINCIPLES), "{content:?}");
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains(PRINCIPLES)),
        "{lines:?}"
    );
}

/// #10588: content that serves every placed binary keeps the install green,
/// and the report still shows what `tm content update` pinned.
#[test]
fn install_passes_when_content_serves_every_placed_binary() {
    use crate::commands::content_step::tests::{placed_with_mpm_and_review, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::review_served();
    let outcomes = vec![
        outcome("trusty-mpm", true, "installed"),
        outcome("trusty-review", true, "installed"),
    ];
    let placed = placed_with_mpm_and_review(dir.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()));
    // #12488: then `tm install`, then `tm validate`.
    assert_eq!(
        runner.calls().len(),
        4,
        "update, the check, the deploy, then tm's deployment check"
    );
    let content = report.content.as_ref().expect("the content step ran");
    assert!(content.ok, "{content:?}");
    assert!(
        content.detail.contains("pinned content-v2.3.0"),
        "{content:?}"
    );
    assert_eq!(report.exit_code(), 0);
}

/// #10588: a failed `tm content update` is the reported failure; the check
/// does not run against content the update could not fetch.
#[test]
fn a_failed_content_update_skips_the_content_check() {
    use crate::commands::content_step::tests::{placed_with_mpm_and_review, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::failing();
    let outcomes = vec![outcome("trusty-review", true, "installed")];
    let placed = placed_with_mpm_and_review(dir.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()));
    assert_eq!(runner.calls().len(), 1, "only the update ran");
    let content = report.content.as_ref().expect("the content step ran");
    assert!(content.detail.contains("could not reach"), "{content:?}");
    assert_eq!(report.exit_code(), 2);
}

/// #10588: trusty-review placed without trusty-mpm still checks the content
/// already installed, and fails when that content is too old.
#[test]
fn a_placed_trusty_review_alone_checks_the_installed_content() {
    use crate::commands::content_step::tests::{FakeRunner, PRINCIPLES};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::review_newer_than_content();
    let placed = vec![("trusty-review".to_owned(), dir.path().join("trusty-review"))];
    let outcomes = vec![outcome("trusty-review", true, "installed")];
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()));
    assert_eq!(runner.calls().len(), 1, "only the check ran");
    let content = report.content.as_ref().expect("the check ran");
    assert!(content.detail.contains(PRINCIPLES), "{content:?}");
    assert_eq!(report.exit_code(), 2);
}

/// #12488: after `tm content update` lands, the install runs the just-placed
/// `tm install` — tm's own agent and skill deploy — by its concrete path, and
/// the `--json` report carries the step.
#[test]
fn install_deploys_agents_and_skills_after_tm_lands_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::succeeding();
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    );
    let tm = dir.path().join("tm");
    assert_eq!(
        runner.calls(),
        vec![
            (tm.clone(), vec!["content".to_owned(), "update".to_owned()]),
            (tm.clone(), vec!["install".to_owned()]),
            // #12488: then tm's own deployment check.
            (tm, vec!["validate".to_owned()]),
        ],
        "content first, then the deploy that reads it, then its check"
    );
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["agents_skills"]["ok"], true, "{json}");
    assert_eq!(report.exit_code(), 0);
}

/// #12488 Fail-Open Check: a failed `tm install` keeps every member's outcome
/// but exits non-zero, and the footer names `tm install`.
#[test]
fn a_failed_agent_skill_deploy_keeps_the_install_and_exits_non_zero_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    use crate::commands::content_step::RunOutput;
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::by_program(|_, args| {
        let deploy = args == ["install"];
        Ok(RunOutput {
            success: !deploy,
            code: Some(if deploy { 1 } else { 0 }),
            stdout: "pinned content-v0.3.0\n".to_owned(),
            stderr: if deploy {
                "Error: agent roster missing\n".to_owned()
            } else {
                String::new()
            },
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    );
    assert!(report.members.iter().all(|m| m.ok), "{:?}", report.members);
    assert!(report.content.as_ref().is_some_and(|c| c.ok));
    let deploy = report.agents_skills.as_ref().expect("the deploy ran");
    assert!(!deploy.ok);
    assert!(deploy.detail.contains("agent roster missing"), "{deploy:?}");
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains("run `tm install`")),
        "{lines:?}"
    );
}

/// #12488: a failed content step skips `tm install` (it reads that content)
/// and still reports the deploy as failed, naming the next command.
#[test]
fn a_failed_content_step_skips_the_deploy_and_names_tm_install_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::failing();
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    );
    assert_eq!(runner.calls().len(), 1, "only `tm content update` ran");
    let deploy = report.agents_skills.as_ref().expect("the step reported");
    assert!(!deploy.ok);
    assert!(deploy.detail.contains("not run"), "{deploy:?}");
    assert!(deploy.detail.contains("run `tm install`"), "{deploy:?}");
    assert_eq!(report.exit_code(), 2);
}

/// #12488: a real gap — a launched project whose launch record has no
/// `outputStyle`.
const REAL_GAP: &str = "no outputStyle on the launch-settings record or in settings.json";

/// What `tm validate` prints for a launched project missing its style (#12488).
fn real_gap_validate() -> crate::commands::content_step::RunOutput {
    crate::commands::content_step::RunOutput {
        success: false,
        code: Some(1),
        stdout: format!("tm validate: /tmp/launched\n  - {REAL_GAP}\n"),
        stderr: "deployment is INCOMPLETE — run `tm validate --path /tmp/launched --repair` \
                 to auto-repair\n"
            .to_owned(),
    }
}

/// What `tm validate` prints in a fresh HOME after `tm install` (#12488): no
/// launch record yet is an info line, and it exits 0.
fn fresh_home_validate() -> crate::commands::content_step::RunOutput {
    crate::commands::content_step::RunOutput {
        success: true,
        code: Some(0),
        stdout: "tm validate: /tmp/fresh-home\n  info: output style is set at first launch \
                 (no launch-settings record yet)\n  no gaps found\ndeployment is complete\n"
            .to_owned(),
        stderr: String::new(),
    }
}

/// A `tm` run that succeeds, for every verb but the one a test scripts.
fn tm_ok() -> crate::commands::content_step::RunOutput {
    crate::commands::content_step::RunOutput {
        success: true,
        code: Some(0),
        stdout: "Framework installed.\n".to_owned(),
        stderr: String::new(),
    }
}

/// tctl's binary audit answering clean, as it did on the dogfood run (#12488).
fn clean_binaries(
    _: &[crate::commands::deployment_record::Placement],
    _: bool,
) -> Option<crate::commands::deployment_record::DeploymentAudit> {
    Some(crate::commands::deployment_record::DeploymentAudit {
        state: "clean",
        findings: Vec::new(),
    })
}

/// Why: #12488 — the install tail printed `deployment: clean` and exit 0 while
/// `tm doctor`'s `deployment` row failed naming `tm validate --repair`.
/// What: a `tm` whose `validate` answers a real gap, and a clean binary audit;
/// the install's deployment verdict is not `clean`, names the gap and `tm
/// validate --repair`, the footer names the repair, and the run exits 2.
/// #12893: the install now runs the repair, which this `tm` answers with exit
/// 0 while its `validate` still reports the gap, so the gap stays unrepaired.
/// Test: This is the test.
#[test]
fn a_real_tm_deployment_gap_is_never_reported_clean_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::by_program(|_, args| {
        Ok(if args == ["validate"] {
            real_gap_validate()
        } else {
            tm_ok()
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    )
    .finish_deployment(&[], false, &clean_binaries);
    let audit = report.deployment.as_ref().expect("the audit ran");
    assert_ne!(audit.state, "clean", "{audit:?}");
    assert!(
        audit
            .findings
            .iter()
            .any(|f| f.detail.contains(REAL_GAP)
                && f.detail.contains("run `tm validate --repair`")),
        "{audit:?}"
    );
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines
            .errors
            .iter()
            .any(|l| l.contains("run `tm validate --repair`")),
        "{lines:?}"
    );
}

/// The launch-settings record the fake `tm validate --repair` writes (#12893).
const REPAIRED_RECORD: &str = r#"{"issue":12127,"settings":{"outputStyle":"trusty-mpm"}}"#;

/// Why (#12893): the owner ruled that the installer runs `tm validate
/// --repair` itself and prints what it wrote.
/// What: a fake `tm` whose `validate` reports the gap until `validate --path
/// <dir> --repair` writes a launch-settings record inside the temp dir; the
/// record holds what was written, the repair ran exactly once with the placed
/// `tm` and the check's directory, the report names the record's path and its
/// `outputStyle` value, and the install is clean with exit 0.
/// Test: This is the test.
#[test]
fn a_deployment_gap_runs_the_repair_once_and_names_what_it_wrote_12893() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir
        .path()
        .join(".trusty-mpm")
        .join("launch-settings")
        .join("0123abcd.json");
    let target = record.clone();
    let runner = FakeRunner::by_program(move |_, args| {
        Ok(match args {
            ["validate", "--path", _, "--repair"] => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, REPAIRED_RECORD)?;
                tm_ok()
            }
            ["validate"] if !target.is_file() => real_gap_validate(),
            _ => tm_ok(),
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let placed = placed_with_mpm(dir.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()))
        .finish_deployment(&[], false, &clean_binaries);
    let tm = dir.path().join("tm");
    let path = dir.path().to_str().expect("a UTF-8 temp dir").to_owned();
    let calls = runner.calls();
    let repairs: Vec<_> = calls
        .iter()
        .filter(|(_, a)| a.iter().any(|arg| arg == "--repair"))
        .collect();
    let expected: Vec<String> = ["validate", "--path", path.as_str(), "--repair"]
        .map(str::to_owned)
        .to_vec();
    assert_eq!(
        repairs,
        vec![&(tm.clone(), expected)],
        "the repair ran exactly once: {calls:?}"
    );
    assert_eq!(
        calls.last(),
        Some(&(tm, vec!["validate".to_owned()])),
        "the re-check ran last"
    );
    let written = std::fs::read_to_string(&record).expect("the repair wrote the record");
    assert_eq!(written, REPAIRED_RECORD);
    assert_eq!(
        report.tm_repair,
        vec![format!(
            "tm validate --repair wrote outputStyle \"trusty-mpm\" to {}",
            record.display()
        )]
    );
    assert_eq!(report.tm_repair_not_read_back, None);
    assert!(report.tm_deployment.is_none(), "{:?}", report.tm_deployment);
    assert_eq!(report.deployment.as_ref().map(|a| a.state), Some("clean"));
    assert_eq!(report.exit_code(), 0);
}

/// Why (#12893): inside a git checkout tm writes its launch-settings record
/// under the repository top level, which the read-back does not check. The
/// Architect ruled that repair exit 0 plus re-check exit 0 is a clean install.
/// What: the check runs in a subdirectory of the temp dir, and the fake repair
/// writes its record at the temp dir's top, outside the three checked
/// locations; the re-check then passes. The repair ran once, the install is
/// clean with exit 0, `tm_repair` claims no write, and the statement says the
/// file is outside the checked locations, names them, and names no record.
/// Test: This is the test.
#[test]
fn a_repair_written_outside_the_checked_locations_is_a_clean_install_12893() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let top = tempfile::tempdir().expect("tempdir");
    let checkout = top.path().join("sub");
    std::fs::create_dir_all(&checkout).expect("the checkout dir");
    let record = top
        .path()
        .join(".trusty-mpm")
        .join("launch-settings")
        .join("0123abcd.json");
    let target = record.clone();
    let runner = FakeRunner::by_program(move |_, args| {
        Ok(match args {
            [.., "--repair"] => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, REPAIRED_RECORD)?;
                tm_ok()
            }
            ["validate"] if !target.is_file() => real_gap_validate(),
            _ => tm_ok(),
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let placed = placed_with_mpm(top.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(checkout.as_path()))
        .finish_deployment(&[], false, &clean_binaries);
    let calls = runner.calls();
    let repairs = calls
        .iter()
        .filter(|(_, a)| a.last().is_some_and(|arg| arg == "--repair"))
        .count();
    assert_eq!(repairs, 1, "the repair ran exactly once: {calls:?}");
    let written = std::fs::read_to_string(&record).expect("the repair wrote the record");
    assert_eq!(written, REPAIRED_RECORD);
    assert!(report.tm_repair.is_empty(), "{:?}", report.tm_repair);
    let said = report
        .tm_repair_not_read_back
        .as_deref()
        .expect("the not-read-back statement");
    let settings = checkout
        .join(".claude")
        .join("settings.json")
        .display()
        .to_string();
    let launch = checkout
        .join(".trusty-mpm")
        .join("launch-settings")
        .display()
        .to_string();
    for part in [
        "succeeded",
        "now passes",
        "outside the checked locations",
        "so it is not named",
        settings.as_str(),
        launch.as_str(),
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("wrote outputStyle"), "{said}");
    assert!(!said.contains(&record.display().to_string()), "{said}");
    assert!(report.tm_deployment.is_none(), "{:?}", report.tm_deployment);
    assert_eq!(report.deployment.as_ref().map(|a| a.state), Some("clean"));
    assert_eq!(report.exit_code(), 0);
}

/// Why (#12893) Fail-Open Check: a write the read-back found does not make the
/// install clean while the re-check still reports the gap.
/// What: the fake repair writes a launch-settings record inside the checked
/// locations and exits 0, but `tm validate` keeps reporting the gap. The
/// repair ran once, `tm_repair` claims no write, the finding names the
/// re-check's gap, the file the read-back found and the exact repair command,
/// and the install exits 2.
/// Test: This is the test.
#[test]
fn a_repair_whose_write_leaves_the_gap_is_never_reported_clean_12893() {
    use crate::commands::agent_skill_step::repair_command;
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir
        .path()
        .join(".trusty-mpm")
        .join("launch-settings")
        .join("0123abcd.json");
    let target = record.clone();
    let runner = FakeRunner::by_program(move |_, args| {
        Ok(match args {
            [.., "--repair"] => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, REPAIRED_RECORD)?;
                tm_ok()
            }
            ["validate"] => real_gap_validate(),
            _ => tm_ok(),
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let placed = placed_with_mpm(dir.path());
    let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()))
        .finish_deployment(&[], false, &clean_binaries);
    let calls = runner.calls();
    let repairs = calls
        .iter()
        .filter(|(_, a)| a.last().is_some_and(|arg| arg == "--repair"))
        .count();
    assert_eq!(repairs, 1, "{calls:?}");
    assert!(record.is_file(), "the repair wrote the record");
    assert!(report.tm_repair.is_empty(), "{:?}", report.tm_repair);
    assert_eq!(report.tm_repair_not_read_back, None);
    let quoted = format!("`{}`", repair_command(&dir.path().join("tm"), dir.path()));
    let path = record.display().to_string();
    let finding = report.tm_deployment.as_ref().expect("a finding");
    for part in [
        REAL_GAP,
        "still reports: ",
        "the read-back found: ",
        path.as_str(),
        quoted.as_str(),
    ] {
        assert!(finding.detail.contains(part), "{part}: {finding:?}");
    }
    assert_ne!(report.deployment.as_ref().map(|a| a.state), Some("clean"));
    assert_eq!(report.exit_code(), 2);
}

/// Why (#12893) Fail-Open Check: a repair that did not run, failed, or left
/// the gap is never a clean install and never claims a write.
/// What: the repair cannot start; exits non-zero; or exits 0 and writes
/// nothing, but the re-check `tm validate` still reports the gap, so the
/// re-check is what fails it. In each, the repair ran once, no write is claimed
/// and no not-read-back statement is set, the finding names the first check's
/// gap, what the repair left and the exact repair command, the footer names
/// that command, and the install exits 2.
/// Test: This is the test.
#[test]
fn a_repair_that_fails_or_leaves_the_gap_is_never_reported_clean_12893() {
    use crate::commands::agent_skill_step::repair_command;
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    use crate::commands::content_step::RunOutput;
    type Repair = fn() -> std::io::Result<RunOutput>;
    let cannot_start: Repair = || {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ))
    };
    let exits_non_zero: Repair = || {
        Ok(RunOutput {
            success: false,
            code: Some(1),
            stdout: format!("auto-repair ran (1 gap(s) found before repair)\n  - {REAL_GAP}\n"),
            stderr: "auto-repair did NOT restore the workspace\n".to_owned(),
        })
    };
    let exits_zero: Repair = || Ok(tm_ok());
    for (case, repair, left) in [
        ("cannot start", cannot_start, "could not run `"),
        (
            "exits non-zero",
            exits_non_zero,
            "exited with code 1 and left: ",
        ),
        // The re-check fails this case: it still reports the gap.
        (
            "exits 0, re-check still fails",
            exits_zero,
            "still reports: ",
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = FakeRunner::by_program(move |_, args| match args {
            [.., "--repair"] => repair(),
            ["validate"] => Ok(real_gap_validate()),
            _ => Ok(tm_ok()),
        });
        let outcomes = vec![outcome("trusty-mpm", true, "installed")];
        let placed = placed_with_mpm(dir.path());
        let report = report_with_content(outcomes, &placed, &runner, true, Some(dir.path()))
            .finish_deployment(&[], false, &clean_binaries);
        let calls = runner.calls();
        let repairs = calls
            .iter()
            .filter(|(_, a)| a.last().is_some_and(|arg| arg == "--repair"))
            .count();
        assert_eq!(repairs, 1, "{case}: {calls:?}");
        assert!(
            report.tm_repair.is_empty(),
            "{case}: {:?}",
            report.tm_repair
        );
        assert_eq!(report.tm_repair_not_read_back, None, "{case}");
        let exact = repair_command(&dir.path().join("tm"), dir.path());
        let quoted = format!("`{exact}`");
        let finding = report.tm_deployment.as_ref().expect("a finding");
        for part in [
            REAL_GAP,
            left,
            "no write was found",
            "run `tm validate --repair`",
            quoted.as_str(),
        ] {
            assert!(finding.detail.contains(part), "{case}: {part}: {finding:?}");
        }
        assert!(!finding.detail.contains("wrote outputStyle"), "{case}");
        let lines = install_report::summary_lines(&report);
        assert!(
            lines.errors.iter().any(|l| l.contains(&exact)),
            "{case}: {lines:?}"
        );
        assert_ne!(report.deployment.as_ref().map(|a| a.state), Some("clean"));
        assert_eq!(report.exit_code(), 2, "{case}");
    }
}

/// #12893: the printed repair keeps a path with a space and a quote one word.
#[test]
fn the_printed_repair_quotes_a_path_with_a_space_and_a_quote_12893() {
    use crate::commands::agent_skill_step::repair_command;
    assert_eq!(
        repair_command(
            std::path::Path::new("/opt/my bin/tm"),
            std::path::Path::new("/home/alice/a'b dir")
        ),
        r"'/opt/my bin/tm' validate --path '/home/alice/a'\''b dir' --repair"
    );
}

/// Why: #12488 Fail-Open Check — `clean` must mean tm's deployment check ran
/// and passed, never that it was skipped or could not answer.
/// What: a `tm validate` that cannot run, then a `tm install` that failed so
/// the check never ran; neither verdict is `clean`, and both exit 2.
/// Test: This is the test.
#[test]
fn an_unchecked_tm_deployment_is_never_reported_clean_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    use crate::commands::content_step::RunOutput;
    let unrunnable = FakeRunner::by_program(|_, args| {
        if args == ["validate"] {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "did not exit within 300s and was killed",
            ))
        } else {
            Ok(tm_ok())
        }
    });
    let failed_deploy = FakeRunner::by_program(|_, args| {
        Ok(if args == ["install"] {
            RunOutput {
                success: false,
                code: Some(1),
                stdout: String::new(),
                stderr: "Error: agent roster missing\n".to_owned(),
            }
        } else {
            tm_ok()
        })
    });
    for (case, runner) in [("unrunnable", unrunnable), ("failed deploy", failed_deploy)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcomes = vec![outcome("trusty-mpm", true, "installed")];
        let report = report_with_content(
            outcomes,
            &placed_with_mpm(dir.path()),
            &runner,
            true,
            Some(dir.path()),
        )
        .finish_deployment(&[], false, &clean_binaries);
        let audit = report.deployment.as_ref().expect("the audit ran");
        assert_ne!(audit.state, "clean", "{case}: {audit:?}");
        assert_eq!(report.exit_code(), 2, "{case}");
    }
}

/// Why: #12488 — a fresh install, which tm's check passes with only the
/// first-launch info line, ends clean and agrees with `tm doctor`.
/// What: `tm validate` answers the fresh-HOME output (exit 0, info line); the
/// last call is `<tm> validate`, the verdict stays `clean`, and the run exits 0.
/// Test: This is the test.
#[test]
fn a_fresh_home_tm_deployment_keeps_the_install_clean_12488() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::by_program(|_, args| {
        Ok(if args == ["validate"] {
            fresh_home_validate()
        } else {
            tm_ok()
        })
    });
    let outcomes = vec![outcome("trusty-mpm", true, "installed")];
    let report = report_with_content(
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        Some(dir.path()),
    )
    .finish_deployment(&[], false, &clean_binaries);
    assert_eq!(
        runner.calls().last(),
        Some(&(dir.path().join("tm"), vec!["validate".to_owned()])),
        "tm's own deployment check ran last"
    );
    assert_eq!(report.deployment.as_ref().map(|a| a.state), Some("clean"));
    assert_eq!(report.exit_code(), 0);
}

/// #12488: `--dry-run` names the deploy when trusty-mpm is selected.
#[test]
fn dry_run_reports_the_agent_skill_deploy_without_running_it_12488() {
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    let with_mpm = vec![stable_member_for_test(
        "trusty-mpm",
        "trusty-mpm",
        ManageStrategy::OwnVerb,
    )];
    assert_eq!(
        build_dry_run_report(&with_mpm, true, dir)
            .agents_skills_deploy
            .as_deref(),
        Some("TM_SKIP_MCP_AUTO_SETUP=1 /tmp/tctl-test-bin/tm install")
    );
    let without = vec![stable_member_for_test("tga", "tga", ManageStrategy::None)];
    assert_eq!(
        build_dry_run_report(&without, true, dir).agents_skills_deploy,
        None
    );
}

/// #9396: `--dry-run` reports the content step when trusty-mpm is selected,
/// and runs nothing — the preview takes no runner at all.
#[test]
fn dry_run_reports_the_content_step_without_running_it() {
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    let with_mpm = vec![
        stable_member_for_test("trusty-search", "trusty-search", ManageStrategy::Launchd),
        stable_member_for_test("trusty-mpm", "trusty-mpm", ManageStrategy::OwnVerb),
    ];
    let report = build_dry_run_report(&with_mpm, true, dir);
    assert_eq!(
        report.content_update.as_deref(),
        Some("/tmp/tctl-test-bin/tm content update")
    );
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(
        json["content_update"],
        "/tmp/tctl-test-bin/tm content update"
    );

    let without = vec![stable_member_for_test("tga", "tga", ManageStrategy::None)];
    assert_eq!(
        build_dry_run_report(&without, true, dir).content_update,
        None
    );
}

/// Resolve a picker selection the way `install::run` does: the picker's
/// expansion (`select_members_transitive` over the chosen names), flattened by
/// `picker::override_names`, resolved again.
fn picker_round_trip(chosen: &[&str]) -> TransitiveSelection {
    let names: Vec<String> = chosen.iter().map(|n| (*n).to_owned()).collect();
    let expanded = select_members_transitive(&names).members;
    let override_names = crate::commands::picker::override_names(&expanded);
    select_members_transitive(&override_names)
}

/// Why (#10042, #10130): `install::run` flattens the picker's expanded list
/// to names and resolves it again. Had the internal bus survived the first
/// pass, the second would name it explicitly and exit 3 for a member the
/// operator never picked.
/// What: the round trip from `[trusty-analyze]` resolves cleanly, selects no
/// bus, and still reports it once as an internal skip.
/// Test: This is the test.
#[test]
fn the_picker_round_trip_never_names_the_internal_bus() {
    let sel = picker_round_trip(&["trusty-analyze"]);
    assert!(sel.unavailable.is_empty(), "{sel:?}");
    assert!(sel.unknown.is_empty(), "{sel:?}");
    assert!(
        sel.members.iter().all(|m| m.crate_name != "trusty-events"),
        "{sel:?}"
    );
    assert_eq!(sel.internal_skipped, vec!["trusty-events".to_owned()]);
}

/// Why (#10042): `override_names` must hand a soft member back to the
/// resolver as an implicit pull, not a name. Named, the bus would turn
/// `soft: false` and gate an optional producer's run.
/// What: with the bus published, the round trip from `[trusty-mpm]` keeps
/// trusty-events soft and not required, and `override_names` omits it while
/// keeping a member that is not soft.
/// Test: This is the test.
#[test]
fn the_picker_round_trip_keeps_a_soft_member_soft() {
    let first = crate::commands::stable_set::select_members_transitive_in(
        crate::commands::stable_set::stable_set_with_published_bus(),
        &["trusty-mpm".to_owned()],
    );
    let names = crate::commands::picker::override_names(&first.members);
    assert!(!names.contains(&"trusty-events".to_owned()), "{names:?}");
    assert!(names.contains(&"trusty-mpm".to_owned()), "{names:?}");
    let second = crate::commands::stable_set::select_members_transitive_in(
        crate::commands::stable_set::stable_set_with_published_bus(),
        &names,
    );
    let bus = second
        .members
        .iter()
        .find(|m| m.crate_name == "trusty-events")
        .expect("the bus is pulled in again");
    assert!(
        bus.soft && !bus.required,
        "promoted to a named member: {bus:?}"
    );
}

/// Why (#10130): a producer's install fetched the internal bus from the
/// registry and printed "skipped (optional, no prebuilt for this platform)".
/// `install_all` attempts exactly the members `run` hands it, so the bus must
/// be out of that list before the loop.
/// What: for each producer, the attempted set has no bus, no `adding
/// trusty-events` line, and exactly one info line naming it internal; the
/// resolution is not an error.
/// Test: This is the test.
#[test]
fn install_of_a_producer_attempts_no_fetch_for_internal_bus() {
    for producer in ["trusty-mpm", "trusty-analyze"] {
        let sel = select_members_transitive(&[producer.to_owned()]);
        assert_eq!(selection_error(&sel), None);
        assert!(
            sel.members.iter().all(|m| m.crate_name != "trusty-events"),
            "{producer}: the bus must never reach install_all: {sel:?}"
        );
        let notes = selection_notes(&sel);
        let bus_lines: Vec<&String> = notes
            .iter()
            .filter(|l| l.contains("trusty-events"))
            .collect();
        assert_eq!(
            bus_lines,
            vec!["trusty-events: internal (not published), not installed"],
            "{producer}: {notes:?}"
        );
    }
}

/// Why (#10130): `tctl install trusty-events` must not be a silent no-op
/// under exit 0, and must not reach the network.
/// What: `--dry-run --json` exits 3 (the unknown-member code) where it used
/// to exit 0, and the refusal names the member and says why.
/// Test: This is the test.
#[test]
fn explicit_install_of_internal_member_exits_3_with_reason() {
    let code = run(
        &["trusty-events".to_owned()],
        false,
        true,
        false,
        true,
        false,
        true,
    );
    assert_eq!(code, 3, "naming the internal bus must exit 3");
    let msg = selection_error(&select_members_transitive(&["trusty-events".to_owned()]))
        .expect("an explicit internal member is a selection error");
    assert!(
        msg.starts_with("trusty-events is internal and not published to crates.io"),
        "{msg}"
    );
    assert!(msg.contains("Build it from a checkout"), "{msg}");
}

/// Why (#10130): the dry-run preview must list what a real install would
/// attempt, and that no longer includes the internal bus.
/// What: neither a producer's preview nor the full-set preview lists
/// trusty-events; the full set still lists every other member.
/// Test: This is the test.
#[test]
fn install_dry_run_omits_internal_bus() {
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    for names in [vec!["trusty-mpm".to_owned()], Vec::new()] {
        let sel = select_members_transitive(&names);
        let report = build_dry_run_report(&sel.members, true, dir);
        assert!(
            report.members.iter().all(|m| m.member != "trusty-events"),
            "{names:?}: {:?}",
            report.members
        );
    }
    // #13770: every binary present, so only the internal bus is left out.
    let full = build_dry_run_report(
        &select_members_transitive_on(&[], |_| true).members,
        true,
        dir,
    );
    assert_eq!(full.members.len(), stable_set().len() - 1);
}

/// Why (#13770): trusty-review is on request now, but `tctl install
/// trusty-review` must still fail when the review install fails. Marking it
/// `required: false` would have let that run exit 0.
/// What: builds the report a named review install produces when every
/// member installs except trusty-review: not `all_ok`, exit 2. The required
/// and soft flags come from the selection itself.
/// Test: This is the test.
#[test]
fn a_failed_named_review_install_exits_nonzero_13770() {
    let sel = select_members_transitive_on(&["trusty-review".to_owned()], |_| false);
    assert!(sel.unknown.is_empty(), "{sel:?}");
    let boom = anyhow::anyhow!("no prebuilt and no cargo");
    let outcomes: Vec<InstallOutcome> = sel
        .members
        .iter()
        .map(|m| {
            if m.crate_name == "trusty-review" {
                InstallOutcome::failed(&m.crate_name, m.required, m.soft, &boom)
            } else {
                InstallOutcome {
                    required: m.required,
                    soft: m.soft,
                    ..outcome(&m.crate_name, true, "installed")
                }
            }
        })
        .collect();
    let report = InstallReport::build(outcomes);
    assert!(!report.all_ok, "{report:?}");
    assert_eq!(report.exit_code(), 2);
}

/// Why (#13770): a bare `tctl install --dry-run` previewed trusty-review on a
/// host without it.
/// What: the bare preview with review's binary absent lists every installable
/// member but trusty-review; `tctl install trusty-review --dry-run` lists
/// search, analyze and review.
/// Test: This is the test.
#[test]
fn bare_dry_run_omits_an_absent_review_13770() {
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    let bare = build_dry_run_report(
        &select_members_transitive_on(&[], |_| false).members,
        true,
        dir,
    );
    let names: Vec<&str> = bare.members.iter().map(|m| m.member.as_str()).collect();
    assert!(!names.contains(&"trusty-review"), "{names:?}");
    assert_eq!(names.len(), stable_set().len() - 2, "{names:?}");
    let named = select_members_transitive_on(&["trusty-review".to_owned()], |_| false);
    let preview = build_dry_run_report(&named.members, true, dir);
    let names: Vec<&str> = preview.members.iter().map(|m| m.member.as_str()).collect();
    assert_eq!(names, ["trusty-search", "trusty-analyze", "trusty-review"]);
}

/// Why (#10130): the skip must read only the static flag. A crates.io probe
/// answers `None` for a network error and a 404 alike, so a filter that read
/// a probe or an install `Outcome` would drop a PUBLISHED member on a flaky
/// network.
/// What: no lookup runs. It pins the filter's signature to take nothing but
/// the members, then feeds connect-error rows through the report: a failed
/// required member (trusty-search) is an error, a failed optional one
/// (trusty-analyze) is a skip naming the connect error, never an internal skip.
/// Test: This is the test; the subset property is
/// `stable_set::tests::only_the_internal_flag_removes_a_member_from_any_selection`.
#[test]
fn network_failure_never_skips_a_published_member() {
    // Pinned signature: no probe, no Outcome, no I/O argument.
    type Split = (Vec<StableMember>, Vec<String>);
    let filter: fn(Vec<StableMember>) -> Split = crate::commands::stable_set::split_internal;
    let (kept, skipped) = filter(stable_set());
    assert_eq!(skipped, vec!["trusty-events".to_owned()]);
    assert_eq!(kept.len(), stable_set().len() - 1);

    let sel = select_members_transitive(&["trusty-mpm".to_owned(), "trusty-analyze".to_owned()]);
    for published in ["trusty-search", "trusty-analyze"] {
        assert!(
            sel.members.iter().any(|m| m.crate_name == published),
            "{published} must still be attempted: {sel:?}"
        );
    }
    assert_eq!(sel.internal_skipped, vec!["trusty-events".to_owned()]);

    let connect_error = "error sending request: tcp connect error: Connection refused";
    let report = InstallReport::build(
        sel.members
            .iter()
            .map(|m| InstallOutcome {
                required: m.required,
                soft: m.soft,
                ..outcome(
                    &m.crate_name,
                    !matches!(m.crate_name.as_str(), "trusty-search" | "trusty-analyze"),
                    connect_error,
                )
            })
            .collect(),
    );
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains("trusty-search")),
        "{lines:?}"
    );
    assert!(
        lines
            .skipped
            .iter()
            // #12278: the skip names its real cause, here the connect error.
            .any(|l| l == &format!("trusty-analyze: skipped (optional: {connect_error})")),
        "{lines:?}"
    );
    assert!(
        !report.all_ok,
        "a failed REQUIRED member still fails the run"
    );
}

/// Why: #10607 — an install must not exit 0 over a deployed set it left mixed,
/// yet #10588 lets a trusty-review older than the check verb pass as not checked.
/// What: a drift finding flips `all_ok` and the exit code; an uncheckable-content
/// finding and an absent audit leave them alone.
/// Test: This is the test.
#[test]
fn a_deployment_drift_flips_all_ok() {
    use crate::commands::deployment_record::{DeploymentAudit, DriftFinding, DriftKind};
    let audit_of = |state, kind| DeploymentAudit {
        state,
        findings: vec![DriftFinding {
            member: "trusty-search".to_owned(),
            kind,
            detail: String::new(),
        }],
    };
    let report = || InstallReport::build(vec![outcome("trusty-search", true, "installed")]);
    assert!(report().all_ok);

    let drifted = report().with_deployment(Some(audit_of("drifted", DriftKind::WrongVersion)));
    assert!(!drifted.all_ok);
    assert_eq!(drifted.exit_code(), 2);

    let unverified =
        report().with_deployment(Some(audit_of("undetermined", DriftKind::Unverified)));
    assert_eq!(
        unverified.exit_code(),
        2,
        "a check that cannot run is not a pass"
    );

    let older = report().with_deployment(Some(audit_of(
        "undetermined",
        DriftKind::ContentUncheckable,
    )));
    assert_eq!(older.exit_code(), 0);
    assert_eq!(report().with_deployment(None).exit_code(), 0);
}

/// Why: #10607 review — removing the install's record-and-audit call left every
/// test green.
/// What: `finish_deployment` hands `finish` the placements with the audit on,
/// or off under `--no-verify`, and folds what it returns into the exit code.
/// Test: This is the test.
#[test]
fn install_records_and_audits_what_it_placed_10607() {
    use crate::commands::deployment_record::{DeploymentAudit, DriftFinding, DriftKind, Placement};
    let seen = std::cell::RefCell::new(Vec::new());
    let finish = |placements: &[Placement], verify: bool| {
        seen.borrow_mut().push((placements.len(), verify));
        Some(DeploymentAudit {
            state: "drifted",
            findings: vec![DriftFinding {
                member: "trusty-search".to_owned(),
                kind: DriftKind::WrongVersion,
                detail: String::new(),
            }],
        })
    };
    let placements = [Placement::new(
        "trusty-search",
        std::path::Path::new("/b/trusty-search"),
        "1.2.3",
    )];
    let report = || InstallReport::build(vec![outcome("trusty-search", true, "installed")]);
    let audited = report().finish_deployment(&placements, false, &finish);
    assert_eq!(
        audited.deployment.as_ref().map(|a| a.state),
        Some("drifted")
    );
    assert_eq!(audited.exit_code(), 2);
    let _ = report().finish_deployment(&placements, true, &finish);
    assert_eq!(*seen.borrow(), [(1, true), (1, false)]);
}

/// Why (#11587): the install contract for the sign step. A binary that fails
/// to sign while an identity is configured must fail the run, and the footer
/// must name it; a host with no identity is a supported install and only warns.
/// What: folds one `Failed`, then one `NoIdentity`, outcome into an all-ok
/// report; asserts exit 2 with a `signing:` footer line for the first and
/// exit 0 for the second; JSON omits `signing` when it is empty.
/// Test: This is the test.
#[test]
fn a_failed_signing_flips_all_ok_but_no_identity_does_not() {
    use crate::commands::macos_signing::install_step::{BinarySigning, SignStatus};
    let signing = |status, detail: &str| {
        vec![BinarySigning {
            binary: "trusty-secrets".to_owned(),
            path: std::path::PathBuf::from("/bin/trusty-secrets"),
            status,
            detail: detail.to_owned(),
        }]
    };
    let report = || InstallReport::build(vec![outcome("trusty-mpm", true, "installed")]);
    let empty = serde_json::to_value(report()).expect("serialize");
    assert!(empty.get("signing").is_none(), "{empty}");

    let failed = report().with_signing(signing(SignStatus::Failed, "wrong Team ID"));
    assert!(!failed.all_ok);
    assert_eq!(failed.exit_code(), 2);
    let lines = install_report::summary_lines(&failed);
    assert!(
        lines
            .errors
            .iter()
            .any(|l| l.contains("signing: trusty-secrets: wrong Team ID")),
        "{lines:?}"
    );

    let warned = report().with_signing(signing(SignStatus::NoIdentity, ""));
    assert!(warned.all_ok);
    assert_eq!(warned.exit_code(), 0);
    let json = serde_json::to_value(&warned).expect("serialize");
    assert_eq!(json["signing"][0]["status"], "no_identity", "{json}");
}

/// #12443 AC3: a failed Architect setup keeps every member's outcome, exits
/// non-zero, and the footer names the one retry command.
#[test]
fn a_failed_architect_setup_keeps_the_install_and_exits_non_zero() {
    use crate::commands::fleet_init_step::{
        ArchitectSetupOutcome, SetupLine, SetupStatus, RETRY_FROM_FLEET,
    };
    let setup = ArchitectSetupOutcome {
        ok: false,
        lines: vec![SetupLine {
            command: "/b/tm fleet init --no-launch".to_owned(),
            status: SetupStatus::Failed,
            line: format!("architect setup: failed; retry with `{RETRY_FROM_FLEET}`"),
        }],
        retry: Some(RETRY_FROM_FLEET.to_owned()),
    };
    let report = InstallReport::build(vec![outcome("trusty-mpm", true, "installed")])
        .with_architect_setup(Some(setup));
    assert!(report.members.iter().all(|m| m.ok), "{:?}", report.members);
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines.errors.iter().any(|l| l.contains(RETRY_FROM_FLEET)),
        "{lines:?}"
    );
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["architect_setup"]["retry"], RETRY_FROM_FLEET);
}

/// #12443: a WARN (an Architect recorded elsewhere) never fails the install.
#[test]
fn an_architect_setup_warn_does_not_fail_the_install() {
    use crate::commands::fleet_init_step::{ArchitectSetupOutcome, SetupLine, SetupStatus};
    let setup = ArchitectSetupOutcome {
        ok: true,
        lines: vec![SetupLine {
            command: "/b/tm fleet init --no-launch".to_owned(),
            status: SetupStatus::Warn,
            line: "architect setup: WARN an Architect is already set up at /srv".to_owned(),
        }],
        retry: None,
    };
    let report = InstallReport::build(vec![outcome("trusty-mpm", true, "installed")])
        .with_architect_setup(Some(setup));
    assert!(report.all_ok);
    assert_eq!(report.exit_code(), 0);
    assert!(report.architect_setup.is_some(), "the outcome is attached");
    // The footer names the WARN as a non-gating gap, never as an error.
    let lines = install_report::summary_lines(&report);
    assert!(lines.errors.is_empty(), "{lines:?}");
    assert!(
        lines
            .skipped
            .iter()
            .any(|l| l.contains("already set up at /srv")),
        "{lines:?}"
    );
}

/// #12443 ruling 05:00Z: `tm install` builds trusty-browser and the sign
/// fails; `tm fleet init` then finds the browser present and does not sign it
/// again. The sign failure stays in the report and fails the install.
#[test]
fn an_unsigned_browser_that_fleet_init_found_present_fails_the_install() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    use crate::commands::content_step::{ContentStepOutcome, RunOutput};
    use crate::commands::fleet_init_step::{run_if_mpm_placed, RETRY_BROWSER_SIGN};
    let fake = FakeRunner::by_program(|_, args| {
        Ok(match args.first() {
            Some(&"install") => RunOutput {
                success: false,
                code: Some(1),
                stdout: "  trusty-browser-mcp: installed now; registered\n  trusty-browser: NOT \
                         signed: `tctl sign trusty-browser` failed (exit status: 1); then run \
                         `tctl sign trusty-browser`\n"
                    .to_owned(),
                stderr: "Error: install incomplete\n\nCaused by:\n    trusty-browser was \
                         installed but not signed; run `tctl sign trusty-browser`\n"
                    .to_owned(),
            },
            _ => RunOutput {
                success: true,
                code: Some(0),
                stdout: "  done       created project directory /p\nArchitect set up.\n\
                         Setting up trusty-browser and trusty-computer MCP servers\n  \
                         trusty-browser-mcp: installed; already registered\n"
                    .to_owned(),
                stderr: String::new(),
            },
        })
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let content = ContentStepOutcome {
        ok: true,
        command: "tm content update".to_owned(),
        detail: "pinned".to_owned(),
    };
    let setup = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content),
        &fake,
        true,
        true,
    );
    let report = InstallReport::build(vec![outcome("trusty-mpm", true, "installed")])
        .with_architect_setup(setup);
    let lines = install_report::summary_lines(&report);
    assert!(
        lines
            .errors
            .iter()
            .any(|l| l.contains("not signed") && l.contains(&format!("`{RETRY_BROWSER_SIGN}`"))),
        "{lines:?}"
    );
    assert!(!report.all_ok, "{:?}", report.architect_setup);
    assert_eq!(report.exit_code(), 2);
}

/// #12443: `--dry-run` names the Architect setup when trusty-mpm is selected.
#[test]
fn dry_run_reports_the_architect_setup_without_running_it() {
    let dir = std::path::Path::new("/tmp/tctl-test-bin");
    let with_mpm = vec![stable_member_for_test(
        "trusty-mpm",
        "trusty-mpm",
        ManageStrategy::OwnVerb,
    )];
    assert_eq!(
        build_dry_run_report(&with_mpm, true, dir)
            .architect_setup
            .as_deref(),
        Some("/tmp/tctl-test-bin/tm install && /tmp/tctl-test-bin/tm fleet init --no-launch")
    );
    let without = vec![stable_member_for_test("tga", "tga", ManageStrategy::None)];
    assert_eq!(
        build_dry_run_report(&without, true, dir).architect_setup,
        None
    );
    // #12443: `--no-service` skips the setup, so the preview names none.
    assert_eq!(
        build_dry_run_report(&with_mpm, false, dir).architect_setup,
        None
    );
}
