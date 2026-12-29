//! Members whose CLI needs a companion binary beside it (#12470).
//!
//! Why: trusty-summarizer converts PDF and Office files only through
//! `trusty-summarizer-convert`. The archive refuses a partial set, but the
//! cargo fallback builds the CLI alone (the converter is its own crate,
//! `trusty-summarizer-convert`, which `cargo install trusty-summarizer` does
//! not build),
//! and the health gate probed only the CLI, so a CLI-only install reported
//! success.
//! What: [`REQUIRED_COMPANIONS`] names each such member and the probe its CLI
//! answers; [`missing_required_binaries`] gates the archive and
//! [`verify_companions`] gates every placed CLI, whatever placed it.
//! Test: `tests` below, `summarizer_release_tests`, and the install and
//! upgrade `a_cli_only_cargo_fallback_*` tests.

use std::path::Path;
use std::time::Duration;

/// `(crate, probe argv)`: the member needs every `installed_binaries` entry,
/// and its CLI run with the probe argv prints one JSON line with
/// `"status": "ok"` and the companion's path in `"worker"`.
const REQUIRED_COMPANIONS: &[(&str, &[&str])] = &[("trusty-summarizer", &["worker"])];

/// How long the companion probe gets; the summarizer starts the worker and
/// reads its hello.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// The probe argv for `crate_name`, when it is in [`REQUIRED_COMPANIONS`].
fn probe_args(crate_name: &str) -> Option<&'static [&'static str]> {
    REQUIRED_COMPANIONS
        .iter()
        .find(|(c, _)| *c == crate_name)
        .map(|(_, args)| *args)
}

/// The table binaries of `crate_name` missing from `kept`, when the crate is
/// in [`REQUIRED_COMPANIONS`]; empty otherwise.
///
/// Test: `summarizer_release_tests::an_archive_without_the_converter_falls_back_naming_it`,
/// `summarizer_release_tests::an_archive_with_the_converter_places_both_binaries`.
pub(super) fn missing_required_binaries(crate_name: &str, kept: &[String]) -> Vec<String> {
    if probe_args(crate_name).is_none() {
        return Vec::new();
    }
    trusty_common::bin_resolve::installed_binaries(crate_name)
        .into_iter()
        .filter(|b| !kept.contains(b))
        .collect()
}

/// Refuse a placed CLI whose companion binaries are absent or do not answer.
///
/// Why: see the module header; install and upgrade, archive and cargo, all
/// call this after their `--version` gate, so none reports success without
/// the converter.
/// What: `Ok` at once for a member not in [`REQUIRED_COMPANIONS`]. Otherwise
/// every other table binary must be a file beside `cli`, then `cli <probe>`
/// (`TRUSTY_SUMMARIZER_CONVERT` removed, bounded by [`PROBE_TIMEOUT`],
/// ETXTBSY retried) must print `"status": "ok"` naming the companion beside
/// `cli`. Any other result is `Err` naming the companion.
/// Test: `tests::a_cli_with_a_working_converter_passes`,
/// `tests::a_converter_that_fails_the_probe_is_refused`,
/// `tests::a_probe_naming_another_converter_is_refused`.
pub(crate) async fn verify_companions(crate_name: &str, cli: &Path) -> anyhow::Result<()> {
    let Some(args) = probe_args(crate_name) else {
        return Ok(());
    };
    let cli_name = cli.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let companions: Vec<String> = trusty_common::bin_resolve::installed_binaries(crate_name)
        .into_iter()
        .filter(|b| b != cli_name)
        .collect();
    let missing: Vec<&String> = companions
        .iter()
        .filter(|b| !cli.with_file_name(b).is_file())
        .collect();
    if !missing.is_empty() {
        anyhow::bail!(
            "{crate_name} at {} has no {missing:?} beside it, and it cannot convert PDF or \
             Office files without it; `cargo install {crate_name}` builds the CLI only, so \
             install from the release archive — refusing to report success",
            cli.display()
        );
    }
    let out = run_probe(cli, args).await.map_err(|e| {
        anyhow::anyhow!(
            "{crate_name} at {}: `{}` did not answer: {e} — {companions:?} not verified",
            cli.display(),
            args.join(" ")
        )
    })?;
    let line = String::from_utf8_lossy(&out.stdout);
    let probe: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_default();
    let worker = probe["worker"].as_str().map(Path::new);
    let expected = companions.first().map(|b| cli.with_file_name(b));
    // Both paths must resolve; two failed resolutions are not a match.
    let same = match (worker, &expected) {
        (Some(w), Some(e)) => matches!(
            (w.canonicalize(), e.canonicalize()),
            (Ok(w), Ok(e)) if w == e
        ),
        _ => false,
    };
    if probe["status"] != "ok" || !same {
        anyhow::bail!(
            "{crate_name} at {}: `{}` did not report a working {companions:?} beside it \
             (exit {:?}, output {:?}) — refusing to report success",
            cli.display(),
            args.join(" "),
            out.status.code(),
            line.trim()
        );
    }
    Ok(())
}

/// Run `cli args` once, bounded and ETXTBSY-retried, returning its output.
async fn run_probe(cli: &Path, args: &[&str]) -> anyhow::Result<std::process::Output> {
    let spawn = || async move {
        tokio::process::Command::new(cli)
            .args(args)
            .env_remove("TRUSTY_SUMMARIZER_CONVERT")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
    };
    let out = tokio::time::timeout(PROBE_TIMEOUT, super::fresh_exec::retry_on_etxtbsy(spawn))
        .await
        .map_err(|_| anyhow::anyhow!("timed out after {PROBE_TIMEOUT:?}"))??;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::summarizer_release_tests::summarizer_stub;

    const CONVERTER: &str = "trusty-summarizer-convert";

    /// Why: the gate must pass the complete pair, or every good install fails.
    /// What: a CLI stub with an executable converter beside it; `Ok`.
    /// Test: This is the test.
    #[tokio::test]
    async fn a_cli_with_a_working_converter_passes() {
        let dir = tempfile::tempdir().unwrap();
        let cli = summarizer_stub(dir.path(), "0.2.0");
        trusty_common::exec_stub::write_executable(&dir.path().join(CONVERTER), "#!/bin/sh\n")
            .unwrap();
        verify_companions("trusty-summarizer", &cli)
            .await
            .expect("a complete pair passes");
    }

    /// Why (Fail-Open Check): a converter file that is present but broken must
    /// not pass on presence alone.
    /// What: a converter beside a CLI whose probe answers an error; `Err`
    /// naming the converter.
    /// Test: This is the test.
    #[tokio::test]
    async fn a_converter_that_fails_the_probe_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("trusty-summarizer");
        let body = "#!/bin/sh\necho '{\"status\":\"error\",\"error\":{\"kind\":\"worker_protocol\"}}'; exit 2\n";
        trusty_common::exec_stub::write_executable(&cli, body).unwrap();
        trusty_common::exec_stub::write_executable(&dir.path().join(CONVERTER), "#!/bin/sh\n")
            .unwrap();
        let e = verify_companions("trusty-summarizer", &cli)
            .await
            .expect_err("a failing probe is refused");
        assert!(e.to_string().contains(CONVERTER), "{e:#}");
    }

    /// Why (Fail-Open Check): a probe that found a converter elsewhere (on
    /// PATH) proves nothing about the one this install placed.
    /// What: the probe answers `ok` naming another path; `Err`.
    /// Test: This is the test.
    #[tokio::test]
    async fn a_probe_naming_another_converter_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("trusty-summarizer");
        let body = "#!/bin/sh\necho '{\"status\":\"ok\",\"worker\":\"/usr/bin/true\"}'\n";
        trusty_common::exec_stub::write_executable(&cli, body).unwrap();
        trusty_common::exec_stub::write_executable(&dir.path().join(CONVERTER), "#!/bin/sh\n")
            .unwrap();
        let e = verify_companions("trusty-summarizer", &cli)
            .await
            .expect_err("another converter is not this install's");
        assert!(e.to_string().contains(CONVERTER), "{e:#}");
    }
}
