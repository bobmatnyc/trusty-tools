//! Find the installed `trusty-architect-sched` binary and read its version (#12266).
//!
//! Why: `tm` must start and check the scheduler the cutover needs, and it
//! never named the binary. A bare name would run whatever `PATH` holds and a
//! missing binary would fail with a raw spawn error.
//! What: [`resolve`] is the one binary reader: the shared
//! [`trusty_common::bin_resolve::resolve_binary`] (`PATH`, then the well-known
//! bin dirs including `~/.cargo/bin`), then `$CARGO_HOME/bin` through
//! [`trusty_common::bin_resolve::canonical_bin_dir`], where the release
//! installs it. [`require`] turns a miss into [`ArchitectBinError::Missing`],
//! which names the binary and [`INSTALL_COMMAND`]. [`probe_version`] reads
//! `--version` under a bound; [`sched_command`] builds the scheduler command.
//! The doctor row uses [`resolve`]; `tm architect sched` runs the scheduler
//! through [`require`] and [`sched_command`] (#9171). The poller and the IL run in-process
//! through the `trusty_architect` library, so the scheduler is the only binary
//! `tm` execs.
//! Test: `core::architect_bin::tests` (`architect_bin_tests.rs`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The scheduler binary's name.
pub const SCHED_BIN: &str = "trusty-architect-sched";

/// How to install the trusty-architect binaries, named by every miss.
pub const INSTALL_COMMAND: &str = "`tctl install` (or `cargo install trusty-architect`)";

/// The version an installed scheduler from this `tm`'s release prints.
pub const EXPECTED_VERSION: &str = trusty_architect::VERSION;

/// How long `--version` gets before the version reads as unknown.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// A trusty-architect binary `tm` needs and could not find.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchitectBinError {
    /// No executable of this name on `PATH` or in the cargo bin directories.
    #[error(
        "`{name}` is not installed: it is not on PATH or in the cargo bin directory; \
         install it with {INSTALL_COMMAND}"
    )]
    Missing {
        /// The binary's name.
        name: String,
    },
}

/// What `<binary> --version` told us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinVersion {
    /// The version token it printed.
    Reported(String),
    /// No version: why (it did not run, exited non-zero, or printed no version).
    Unknown(String),
}

/// Resolve `name` from the installed location; `None` when it is not installed.
///
/// Why: one reader for every trusty-architect binary path (#11821's rule).
/// What: [`trusty_common::bin_resolve::resolve_binary`], then
/// `<canonical_bin_dir>/<name>`. `resolve_binary`'s well-known dirs hold only
/// `~/.cargo/bin`, so the second step is what finds a binary installed under a
/// `CARGO_HOME` that `PATH` does not list.
/// Test: `resolve_falls_back_to_the_cargo_home_bin_dir`.
pub fn resolve(name: &str) -> Option<PathBuf> {
    resolve_with(
        name,
        &trusty_common::bin_resolve::resolve_binary,
        trusty_common::bin_resolve::canonical_bin_dir(),
    )
}

/// [`resolve`] with the shared resolver and the cargo bin dir supplied.
///
/// Test: `resolve_falls_back_to_the_cargo_home_bin_dir`,
/// `resolve_prefers_the_shared_resolver`.
fn resolve_with(
    name: &str,
    base: &dyn Fn(&str) -> Option<PathBuf>,
    cargo_bin: Option<PathBuf>,
) -> Option<PathBuf> {
    base(name).or_else(|| base(cargo_bin?.join(name).to_str()?))
}

/// [`resolve`], with a miss as an error naming the binary and the install command.
pub fn require(name: &str) -> Result<PathBuf, ArchitectBinError> {
    require_with(name, &resolve)
}

/// [`require`] with the resolver supplied, so tests need no real install.
///
/// Test: `require_with_names_the_binary_and_the_install_command`,
/// `require_with_returns_the_resolved_path`.
pub fn require_with(
    name: &str,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<PathBuf, ArchitectBinError> {
    resolve(name).ok_or_else(|| ArchitectBinError::Missing {
        name: name.to_owned(),
    })
}

/// Run `<path> --version` under [`VERSION_TIMEOUT`] and read the version.
///
/// What: [`BinVersion::Reported`] when it exits 0 and [`parse_version`] finds
/// a token; otherwise [`BinVersion::Unknown`] with the reason. Never panics.
/// Test: `probe_version_reads_a_stub_that_prints_its_version`,
/// `probe_version_is_unknown_when_the_stub_rejects_the_flag`.
pub fn probe_version(path: &Path) -> BinVersion {
    let mut cmd = Command::new(path);
    cmd.arg("--version");
    match crate::core::bounded_proc::run_bounded(cmd, VERSION_TIMEOUT) {
        Err(e) => BinVersion::Unknown(format!("`--version` did not run: {e}")),
        Ok(out) if !out.status.success() => {
            BinVersion::Unknown(format!("`--version` failed ({})", out.status))
        }
        Ok(out) => match parse_version(&out.stdout) {
            Some(v) => BinVersion::Reported(v),
            None => BinVersion::Unknown("`--version` printed no version".to_owned()),
        },
    }
}

/// The version token of a `<name> <version>` first line, if it looks like one.
///
/// What: the last word of the first line, a leading `v` dropped, kept only
/// when it starts with a digit and holds a `.`.
/// Test: `parse_version_takes_the_last_word_of_the_first_line`.
pub fn parse_version(stdout: &str) -> Option<String> {
    let word = stdout.lines().next()?.split_whitespace().last()?;
    let word = word.strip_prefix('v').unwrap_or(word);
    let looks = word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.');
    looks.then(|| word.to_owned())
}

/// The command that runs the resolved scheduler `sched` with `args`.
///
/// Why: the start path must run the installed binary it resolved, and a plist
/// it renders must name that binary rather than the `~/.cargo/bin` default.
/// What: `sched args…`; a `plist` verb without `--exe` gains `--exe <sched>`.
/// Test: `sched_command_passes_args_and_names_the_exe_for_plist`.
pub fn sched_command(sched: &Path, args: &[String]) -> Command {
    let mut argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    let plist = args.first().is_some_and(|a| a == "plist");
    if plist && !args.iter().any(|a| a == "--exe") {
        argv.push("--exe".into());
        argv.push(sched.as_os_str().to_owned());
    }
    let mut cmd = Command::new(sched);
    cmd.args(argv);
    cmd
}

#[cfg(test)]
#[path = "architect_bin_tests.rs"]
mod tests;
