//! Update detection + the confirm-then-apply decision logic (#1316).
//!
//! Why: The added #1316 requirement is that `tctl` *never mutates installed
//! binaries without confirmation*. That safety property is a pure decision —
//! "given the candidates, whether we are on a TTY, and the `--yes` flag, do we
//! apply?" — and it must be unit-testable in isolation from any network or
//! process side effects. This module holds (a) the network listing of available
//! updates and (b) the pure [`decide_apply`] gate that the upgrade command and
//! the opt-in auto-update check both route through.
//!
//! What:
//! - [`UpdateCandidate`] — one member with an available newer version.
//! - [`gather_candidates`] — async; probes crates.io for each stable member's
//!   currently-installed version and returns those with a newer release.
//! - [`ApplyDecision`] / [`decide_apply`] — the pure confirm-then-apply gate.
//!
//! Test: `tests` exhaustively covers `decide_apply` (the load-bearing safety
//! gate) and the installed-version parsing; the network path is side-effecting
//! and validated manually / via `trusty_common::update` tests.

use std::process::Command;

use serde::Serialize;

use super::stable_set::StableMember;
use crate::download::installer_floor::{InstallPlace, InstallerFloor, INSTALLER};
use crate::download::version_guard::check_no_downgrade;

/// A stable-set member that has a newer version available.
///
/// Why: `tctl updates` lists these and `tctl upgrade` applies them; a typed
/// record keeps the installed→latest diff explicit and JSON-serialisable.
///
/// What: Carries the crate/binary names plus the installed and latest version
/// strings. `installed` is `None` when the binary is not present on PATH (a
/// candidate for install rather than upgrade).
///
/// Test: `tests::decide_*` build these; `gather_candidates` populates them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UpdateCandidate {
    /// crates.io package name.
    pub crate_name: String,
    /// Installed binary name.
    pub binary: String,
    /// Currently-installed version (`None` if the binary is absent).
    pub installed: Option<String>,
    /// The latest version available on crates.io.
    pub latest: String,
    /// Whether this member is a supervised daemon (drives restart-on-upgrade).
    pub daemon: bool,
    /// true when the binary is absent — install-candidate vs upgrade-candidate.
    pub is_install: bool,
}

/// The outcome of the confirm-then-apply gate.
///
/// Why: Separating the *decision* from the *action* lets the upgrade command be
/// tested without spawning `cargo install`; the command pattern-matches on this.
///
/// What: `Apply` — proceed (confirmed via `--yes` or an interactive yes);
/// `Decline` — the user said no at the prompt; `NothingToDo` — there were no
/// candidates; `NeedsConfirmation` — there are candidates but we are
/// non-interactive without `--yes`, so applying is forbidden (the default-safe
/// posture: never mutate without confirmation).
///
/// Test: `tests::decide_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyDecision {
    /// Confirmed — proceed to apply the upgrades.
    Apply,
    /// The user explicitly declined at the interactive prompt.
    Decline,
    /// No candidates — nothing to apply.
    NothingToDo,
    /// Candidates exist but no confirmation is possible (non-TTY, no `--yes`).
    /// Applying is refused; the caller must report the candidates and exit
    /// non-zero so automation does not silently skip an intended upgrade.
    NeedsConfirmation,
}

/// Inputs to the pure confirm-then-apply gate.
///
/// Why: Bundling the inputs keeps [`decide_apply`] a single-argument pure
/// function that is trivial to exhaustively test across the decision matrix.
///
/// What: `has_candidates` — are there any updates to apply; `yes` — the global
/// `--yes` flag (non-interactive auto-confirm); `is_tty` — whether we can prompt;
/// `interactive_consent` — the result of an interactive prompt (only consulted
/// when `yes` is false and `is_tty` is true).
///
/// Test: `tests::decide_*`.
#[derive(Clone, Copy, Debug)]
pub struct ApplyInputs {
    /// Whether any upgrade candidates exist.
    pub has_candidates: bool,
    /// The `--yes` flag (skip the prompt, auto-confirm).
    pub yes: bool,
    /// Whether stdin is an interactive terminal we can prompt on.
    pub is_tty: bool,
    /// The interactive prompt result (consulted only on the TTY, no-`--yes` path).
    pub interactive_consent: bool,
}

/// The pure confirm-then-apply gate (#1316 default-safe posture).
///
/// Why: This is THE safety property of #1316: tctl must never apply an upgrade
/// without confirmation. Encoding the rule as one pure function makes it
/// auditable and exhaustively testable, decoupled from prompts and processes.
///
/// What:
/// 1. No candidates → [`ApplyDecision::NothingToDo`].
/// 2. `--yes` → [`ApplyDecision::Apply`] (explicit non-interactive consent).
/// 3. Not a TTY (and not `--yes`) → [`ApplyDecision::NeedsConfirmation`]
///    (refuse to mutate; cannot obtain consent).
/// 4. TTY → reflect `interactive_consent`: yes → `Apply`, no → `Decline`.
///
/// Test: `tests::decide_nothing_to_do`, `decide_yes_applies`,
/// `decide_non_tty_needs_confirmation`, `decide_tty_yes_applies`,
/// `decide_tty_no_declines`.
pub fn decide_apply(inputs: ApplyInputs) -> ApplyDecision {
    if !inputs.has_candidates {
        return ApplyDecision::NothingToDo;
    }
    if inputs.yes {
        return ApplyDecision::Apply;
    }
    if !inputs.is_tty {
        return ApplyDecision::NeedsConfirmation;
    }
    if inputs.interactive_consent {
        ApplyDecision::Apply
    } else {
        ApplyDecision::Decline
    }
}

/// Probe the installed version of a binary via `<binary> --version`.
///
/// Why: To compute the installed→latest diff we need the version of the
/// currently-installed binary; the trusty-* CLIs (and most cargo binaries) print
/// it via `--version`.
///
/// What: Spawns `<binary> --version`, returns the first whitespace-delimited
/// token that looks like a version (the first token containing a leading digit
/// and a dot), or `None` if the binary is absent / does not respond.
///
/// Test: `tests::extract_version_from_line` covers the parsing; the spawn is
/// side-effect-only.
pub fn installed_version(binary: &str) -> Option<String> {
    let out = Command::new(binary).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    extract_version_from_line(&line)
}

/// Extract a `MAJOR.MINOR…` version token from a `--version` output line.
///
/// Why: `--version` output varies (`tctl 0.1.0`, `trusty-search 0.20.0 (abc)`);
/// isolating the token extraction makes it unit-testable without a subprocess.
///
/// What: Returns the first whitespace-delimited token that contains a `.` and a
/// leading digit, stripping a leading `v` and any trailing non-alphanumeric
/// punctuation (e.g. a trailing comma or period). Returns `None` when no token
/// matches.
///
/// Test: `tests::extract_version_from_line`.
pub fn extract_version_from_line(line: &str) -> Option<String> {
    line.split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        // Strip trailing non-alphanumeric punctuation so `tctl 1.2.3,` and
        // `tctl 1.2.3.` both yield `1.2.3`. A pre-release token like `1.2.3-rc1`
        // ends in an alphanumeric, so nothing is trimmed from it.
        .map(|t| t.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|t| t.contains('.') && t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|t| t.to_owned())
}

/// Probe crates.io for newer versions of each stable-set member (async).
///
/// Why: `tctl updates` and `tctl upgrade` both need the current set of upgrade
/// candidates; centralising the probe keeps them consistent and reuses the
/// shared `trusty_common::update::check_crates_io` primitive.
///
/// What: For each member, reads the installed version via [`installed_version`]
/// then calls `check_crates_io`. A member with no installed binary uses a `0.0.0`
/// baseline so any published version registers as an available update (install
/// candidate). Returns the members that have a strictly-newer release.
///
/// #14085: never an installer below its floor — see [`drop_older_installer`].
///
/// #10130: an internal member is never looked up — see [`lookup_targets`].
///
/// Test: Side-effecting (network + subprocess); the pure pieces it composes
/// (`decide_apply`, `extract_version_from_line`, `check_crates_io`,
/// `lookup_targets`) are tested independently.
pub async fn gather_candidates(members: &[StableMember]) -> Vec<UpdateCandidate> {
    let mut candidates = Vec::new();
    for m in lookup_targets(members) {
        let installed = installed_version(&m.binary);
        let baseline = installed.clone().unwrap_or_else(|| "0.0.0".to_owned());
        if let Some(info) = trusty_common::update::check_crates_io(&m.crate_name, &baseline).await {
            candidates.push(UpdateCandidate {
                crate_name: m.crate_name.clone(),
                binary: m.binary.clone(),
                is_install: installed.is_none(),
                installed,
                latest: info.latest,
                daemon: m.daemon,
            });
        }
    }
    let install_dir = crate::download::install_dir_or_fallback();
    let place = InstallPlace::production(&install_dir, &install_dir);
    if let Some(why) = drop_older_installer(&mut candidates, &place).await {
        tracing::info!("{why}");
    }
    candidates
}

/// A stable-set member whose crates.io lookup failed (#12474).
///
/// Why: a failed lookup is not "no newer release"; `tctl upgrade --check` must
/// name the member it could not check.
/// What: the crate name and the lookup error, rendered for humans and JSON.
/// Test: `tests::check_reports_every_failed_lookup`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LookupFailure {
    /// crates.io package name.
    pub crate_name: String,
    /// Why the lookup produced no usable version.
    pub reason: String,
}

/// Exit code of `tctl upgrade` and `tctl updates` when a member was skipped
/// because crates.io has no release of it, and nothing else failed (#12846).
///
/// Why: a skip must never read as success (0); 1 is "could not check", 2
/// "applied with failures", 3 "needs confirmation / unknown member", 4
/// "declined".
/// Test: `an_upgrade_with_a_skip_warns_once_and_exits_five_12846`.
pub const EXIT_SKIPPED_UNPUBLISHED: i32 = 5;

/// The reason a skipped member carries (#12846).
pub const UNPUBLISHED_REASON: &str = "no release on crates.io (crates.io answered 404)";

/// What a read-only update check found (#12474).
///
/// Why: [`gather_candidates`] folds a failed lookup into "no update"; the
/// check keeps the two apart.
/// What: members with a newer release, members that could not be checked,
/// and members crates.io has no release of (#12846).
/// Test: `tests::check_reports_every_failed_lookup`,
/// `tests::check_splits_successes_from_failures`,
/// `a_crates_io_404_skips_the_member_and_upgrades_the_rest_12846`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckOutcome {
    /// Members with a strictly newer release on crates.io.
    pub candidates: Vec<UpdateCandidate>,
    /// Members whose lookup failed.
    pub failures: Vec<LookupFailure>,
    /// #12846: members crates.io answered 404 for — skipped, not failed.
    pub skipped: Vec<LookupFailure>,
}

/// Probe crates.io for each member, keeping failed lookups (#12474).
///
/// Why: `tctl upgrade --check` read every failed lookup as "up to date" and
/// exited 0 with the network blocked.
/// What: [`check_candidates_with`] over [`installed_version`] and
/// `version_guard::crates_io_latest`, which returns `Err` on any failure.
/// Test: `tests::check_reports_every_failed_lookup` through the seam; the
/// binary path by `check_with_unreachable_crates_io_exits_nonzero_and_names_members`
/// (tests/upgrade_check_fail_closed.rs).
pub async fn check_candidates(members: &[StableMember]) -> CheckOutcome {
    let install_dir = crate::download::install_dir_or_fallback();
    let place = InstallPlace::production(&install_dir, &install_dir);
    check_candidates_in(members, &place, installed_version, |name| async move {
        crate::download::version_guard::crates_io_latest(&name).await
    })
    .await
}

/// Drop the installer from a listing whose release is older than its floor.
///
/// Why (#14085): the listing reads only `trusty-installer` on PATH, so a build
/// at `tctl` was offered an older release.
/// What: removes the installer's row when its `latest` is below the
/// [`InstallerFloor`] at `place`; every other row stays as it is. An unreadable
/// build keeps the row, and `upgrade_one_in` then refuses it naming the file.
/// Returns why the row was removed, for the caller to report.
/// Test: `an_older_release_is_not_offered_over_the_installer_at_tctl`,
/// `a_final_release_is_offered_when_the_rc_is_only_at_tctl`.
async fn drop_older_installer(
    candidates: &mut Vec<UpdateCandidate>,
    place: &InstallPlace<'_>,
) -> Option<String> {
    let at = candidates.iter().position(|c| c.crate_name == INSTALLER)?;
    match InstallerFloor::read(place).await {
        Ok(floor) => {
            let refusal =
                check_no_downgrade(INSTALLER, &floor.build, &candidates[at].latest).err()?;
            candidates.remove(at);
            let kept = floor.kept_message(&refusal);
            Some(kept.unwrap_or_else(|| floor.explain(refusal).to_string()))
        }
        Err(e) => {
            tracing::warn!(error = %e, "the installed {INSTALLER} could not be read");
            None
        }
    }
}

/// [`check_candidates_with`] for a run that would write to `place` (#14085).
///
/// What: its result after [`drop_older_installer`], whose reason is a warning,
/// so a user reads it at the default log level.
/// Test: `an_older_release_is_not_offered_over_the_installer_at_tctl`,
/// `an_older_release_into_an_empty_destination_is_refused_and_said`.
pub(super) async fn check_candidates_in<I, L, F>(
    members: &[StableMember],
    place: &InstallPlace<'_>,
    installed: I,
    lookup: L,
) -> CheckOutcome
where
    I: Fn(&str) -> Option<String>,
    L: Fn(String) -> F,
    F: std::future::Future<Output = anyhow::Result<Option<String>>>,
{
    let mut out = check_candidates_with(members, installed, lookup).await;
    if let Some(why) = drop_older_installer(&mut out.candidates, place).await {
        tracing::warn!("{why}");
    }
    out
}

/// [`check_candidates`] with the installed-version probe and the crates.io
/// lookup injected (test seam). `lookup` returns the newest stable version,
/// `Ok(None)` when crates.io has no such crate.
/// Test: `tests::check_splits_successes_from_failures`,
/// `a_crates_io_404_skips_the_member_and_upgrades_the_rest_12846`.
pub(super) async fn check_candidates_with<I, L, F>(
    members: &[StableMember],
    installed: I,
    lookup: L,
) -> CheckOutcome
where
    I: Fn(&str) -> Option<String>,
    L: Fn(String) -> F,
    F: std::future::Future<Output = anyhow::Result<Option<String>>>,
{
    let mut out = CheckOutcome::default();
    for m in lookup_targets(members) {
        let installed = installed(&m.binary);
        let latest = match lookup(m.crate_name.clone()).await {
            Ok(Some(v)) => Ok(v),
            // #12846: `Ok(None)` is the typed crates.io 404 (no such crate):
            // skip this member; every other lookup error stays a failure.
            Ok(None) => {
                out.skipped.push(LookupFailure {
                    crate_name: m.crate_name.clone(),
                    reason: UNPUBLISHED_REASON.to_owned(),
                });
                continue;
            }
            Err(e) => Err(e),
        };
        match classify(m, installed, latest) {
            Ok(Some(c)) => out.candidates.push(c),
            Ok(None) => {}
            Err(f) => out.failures.push(f),
        }
    }
    out
}

/// One member's lookup result: a candidate, current (`Ok(None)`), or a failure.
///
/// Why (#12474): the one place a lookup result becomes a verdict, so a failure
/// can never become "current".
/// What: an `Err` lookup or an unparseable version is a [`LookupFailure`].
/// Otherwise compares `MAJOR.MINOR.PATCH` (pre-release stripped, as
/// `trusty_common::update` does) against the installed version, or `0.0.0`
/// when absent. A crates.io 404 never reaches here (#12846).
/// Test: `tests::check_splits_successes_from_failures`,
/// `tests::check_reports_every_failed_lookup`.
fn classify(
    m: &StableMember,
    installed: Option<String>,
    lookup: anyhow::Result<String>,
) -> Result<Option<UpdateCandidate>, LookupFailure> {
    let fail = |reason: String| LookupFailure {
        crate_name: m.crate_name.clone(),
        reason,
    };
    // #12474: a failed lookup is a failure, never "up to date".
    let latest = match lookup {
        Ok(v) => v,
        Err(e) => return Err(fail(format!("{e:#}"))),
    };
    let baseline = installed.as_deref().unwrap_or("0.0.0");
    let core = |v: &str| semver::Version::parse(v).map(|p| (p.major, p.minor, p.patch));
    let newer = match (core(&latest), core(baseline)) {
        (Ok(l), Ok(b)) => l > b,
        _ => {
            return Err(fail(format!(
                "cannot compare installed {baseline} with crates.io {latest}"
            )));
        }
    };
    if !newer {
        return Ok(None);
    }
    Ok(Some(UpdateCandidate {
        crate_name: m.crate_name.clone(),
        binary: m.binary.clone(),
        is_install: installed.is_none(),
        installed,
        latest,
        daemon: m.daemon,
    }))
}

/// The members [`gather_candidates`] asks crates.io about.
///
/// Why (#10130): an internal member is not published, so a lookup can only
/// fail; `tctl upgrade` must make no request for it.
/// What: `members` without its `internal` ones, in order.
/// Test: `tests::gather_candidates_skips_internal_members`.
fn lookup_targets(members: &[StableMember]) -> impl Iterator<Item = &StableMember> {
    members.iter().filter(|m| !m.internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why (#10130): `tctl upgrade` looked trusty-events up on crates.io,
    /// a request that can only fail for an unpublished crate.
    /// What: over the full stable set, the lookup list holds every member
    /// except trusty-events — zero lookups for the internal one.
    /// Test: This is the test.
    #[test]
    fn gather_candidates_skips_internal_members() {
        let set = super::super::stable_set::stable_set();
        let looked_up: Vec<&str> = lookup_targets(&set)
            .map(|m| m.crate_name.as_str())
            .collect();
        assert!(!looked_up.contains(&"trusty-events"), "{looked_up:?}");
        assert_eq!(looked_up.len(), set.len() - 1);
        let internal_only: Vec<StableMember> = set.into_iter().filter(|m| m.internal).collect();
        assert_eq!(lookup_targets(&internal_only).count(), 0);
    }

    /// The first three looked-up stable-set members, for the #12474 seam tests.
    fn three_members() -> Vec<StableMember> {
        let set = super::super::stable_set::stable_set();
        lookup_targets(&set).take(3).cloned().collect()
    }

    /// Why (#12474): with crates.io unreachable, every member read as current.
    /// What: every lookup errors; the check holds no candidate and one failure
    /// per member, each naming its crate and the error.
    /// Test: This is the test.
    #[tokio::test]
    async fn check_reports_every_failed_lookup() {
        let members = three_members();
        let out = check_candidates_with(
            &members,
            |_| Some("1.0.0".to_owned()),
            |_| async { Err(anyhow::anyhow!("connection refused")) },
        )
        .await;
        assert!(out.candidates.is_empty(), "{out:?}");
        let failed: Vec<&str> = out.failures.iter().map(|f| f.crate_name.as_str()).collect();
        let expected: Vec<&str> = members.iter().map(|m| m.crate_name.as_str()).collect();
        assert_eq!(failed, expected);
        assert!(out
            .failures
            .iter()
            .all(|f| f.reason.contains("connection refused")));
    }

    /// Why (#12474): a partial outage must report the members that answered
    /// and name the ones that did not.
    /// What: one lookup errors, one is current (pre-release stripped), one is
    /// newer; the check holds exactly one candidate and one failure.
    /// Test: This is the test.
    #[tokio::test]
    async fn check_splits_successes_from_failures() {
        let members = three_members();
        let (failing, current, newer) = (
            members[0].crate_name.clone(),
            members[1].crate_name.clone(),
            members[2].crate_name.clone(),
        );
        let (cur, new) = (current.clone(), newer.clone());
        let out = check_candidates_with(
            &members,
            |_| Some("1.0.0-dev".to_owned()),
            move |name| {
                let v = if name == cur {
                    Ok(Some("1.0.0".to_owned()))
                } else if name == new {
                    Ok(Some("1.1.0".to_owned()))
                } else {
                    Err(anyhow::anyhow!("timed out"))
                };
                async move { v }
            },
        )
        .await;
        assert_eq!(out.failures.len(), 1, "{out:?}");
        assert_eq!(out.failures[0].crate_name, failing);
        assert_eq!(out.candidates.len(), 1, "{out:?}");
        assert_eq!(out.candidates[0].crate_name, newer);
        assert_eq!(out.candidates[0].latest, "1.1.0");
        assert!(!out.candidates[0].is_install);
    }

    /// Why: No candidates must never be reported as "apply".
    /// What: Asserts `NothingToDo` when `has_candidates = false`, regardless of flags.
    /// Test: This is the test.
    #[test]
    fn decide_nothing_to_do() {
        let d = decide_apply(ApplyInputs {
            has_candidates: false,
            yes: true,
            is_tty: true,
            interactive_consent: true,
        });
        assert_eq!(d, ApplyDecision::NothingToDo);
    }

    /// Why: `--yes` is the sanctioned non-interactive auto-confirm.
    /// What: Asserts `Apply` when candidates exist and `yes = true`.
    /// Test: This is the test.
    #[test]
    fn decide_yes_applies() {
        let d = decide_apply(ApplyInputs {
            has_candidates: true,
            yes: true,
            is_tty: false,
            interactive_consent: false,
        });
        assert_eq!(d, ApplyDecision::Apply);
    }

    /// Why: THE safety property — never mutate without confirmation when we
    /// cannot prompt and `--yes` was not given.
    /// What: Asserts `NeedsConfirmation` on a non-TTY without `--yes`.
    /// Test: This is the test.
    #[test]
    fn decide_non_tty_needs_confirmation() {
        let d = decide_apply(ApplyInputs {
            has_candidates: true,
            yes: false,
            is_tty: false,
            interactive_consent: true, // ignored — cannot actually prompt
        });
        assert_eq!(d, ApplyDecision::NeedsConfirmation);
    }

    /// Why: An interactive yes is confirmation.
    /// What: Asserts `Apply` when TTY + consent.
    /// Test: This is the test.
    #[test]
    fn decide_tty_yes_applies() {
        let d = decide_apply(ApplyInputs {
            has_candidates: true,
            yes: false,
            is_tty: true,
            interactive_consent: true,
        });
        assert_eq!(d, ApplyDecision::Apply);
    }

    /// Why: An interactive no must abort the mutation.
    /// What: Asserts `Decline` when TTY + refusal.
    /// Test: This is the test.
    #[test]
    fn decide_tty_no_declines() {
        let d = decide_apply(ApplyInputs {
            has_candidates: true,
            yes: false,
            is_tty: true,
            interactive_consent: false,
        });
        assert_eq!(d, ApplyDecision::Decline);
    }

    /// Why: The version extractor must cope with the varied `--version` shapes.
    /// What: Covers `tctl 0.1.0`, a trailing-paren shape, a leading `v`, and a
    /// line with no version.
    /// Test: This is the test.
    #[test]
    fn extract_version_from_line() {
        assert_eq!(
            super::extract_version_from_line("tctl 0.1.0"),
            Some("0.1.0".to_owned())
        );
        assert_eq!(
            super::extract_version_from_line("trusty-search 0.20.0 (abcdef)"),
            Some("0.20.0".to_owned())
        );
        assert_eq!(
            super::extract_version_from_line("mytool v2.8.0"),
            Some("2.8.0".to_owned())
        );
        // Trailing punctuation (comma, period) is stripped.
        assert_eq!(
            super::extract_version_from_line("tctl 1.2.3,"),
            Some("1.2.3".to_owned())
        );
        assert_eq!(
            super::extract_version_from_line("tctl 1.2.3."),
            Some("1.2.3".to_owned())
        );
        assert_eq!(super::extract_version_from_line("no version here"), None);
    }
}
