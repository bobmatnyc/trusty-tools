//! Tests for `core::architect_bin` (#12266).

use std::path::{Path, PathBuf};

use super::*;

/// A resolver that looks only in `dir`, standing in for a temp `PATH`/`HOME`.
fn in_dir(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
    move |name| {
        let p = dir.join(name);
        p.is_file().then_some(p)
    }
}

/// Install `body` as an executable stub with no open write fd (#10248).
#[cfg(unix)]
fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    trusty_common::exec_stub::write_executable(&path, body).expect("install the stub");
    path
}

#[test]
fn require_with_names_the_binary_and_the_install_command() {
    let empty = tempfile::tempdir().expect("tempdir");
    let err = require_with(SCHED_BIN, &in_dir(empty.path())).expect_err("absent");
    let msg = err.to_string();
    assert!(
        msg.contains("`trusty-architect-sched` is not installed"),
        "{msg}"
    );
    assert!(msg.contains(INSTALL_COMMAND), "{msg}");
}

#[cfg(unix)]
#[test]
fn require_with_returns_the_resolved_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = stub(dir.path(), SCHED_BIN, "#!/bin/sh\nexit 0\n");
    assert_eq!(require_with(SCHED_BIN, &in_dir(dir.path())), Ok(path));
}

/// A resolver that finds a bare name nowhere and an absolute path when it is a file.
fn only_absolute(name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(name);
    (p.is_absolute() && p.is_file()).then_some(p)
}

#[test]
fn resolve_falls_back_to_the_cargo_home_bin_dir() {
    let cargo_bin = tempfile::tempdir().expect("tempdir");
    let installed = cargo_bin.path().join(SCHED_BIN);
    std::fs::write(&installed, "").expect("write");
    let got = resolve_with(SCHED_BIN, &only_absolute, Some(cargo_bin.path().to_owned()));
    assert_eq!(got, Some(installed));
    // No cargo dir, or one without the binary, is a miss.
    assert_eq!(resolve_with(SCHED_BIN, &only_absolute, None), None);
    let empty = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        resolve_with(SCHED_BIN, &only_absolute, Some(empty.path().to_owned())),
        None
    );
}

#[test]
fn resolve_prefers_the_shared_resolver() {
    let cargo_bin = tempfile::tempdir().expect("tempdir");
    std::fs::write(cargo_bin.path().join(SCHED_BIN), "").expect("write");
    let on_path = PathBuf::from("/usr/local/bin").join(SCHED_BIN);
    let found = on_path.clone();
    let base = move |name: &str| (name == SCHED_BIN).then(|| found.clone());
    let got = resolve_with(SCHED_BIN, &base, Some(cargo_bin.path().to_owned()));
    assert_eq!(got, Some(on_path));
}

#[test]
fn parse_version_takes_the_last_word_of_the_first_line() {
    let cases = [
        ("trusty-architect-sched 0.4.7\n", Some("0.4.7")),
        ("trusty-architect-sched v1.2.3\nmore\n", Some("1.2.3")),
        ("0.5.0", Some("0.5.0")),
        ("usage: trusty-architect-sched <verb>\n", None),
        ("", None),
    ];
    for (input, want) in cases {
        assert_eq!(parse_version(input).as_deref(), want, "{input:?}");
    }
}

#[cfg(unix)]
#[test]
fn probe_version_reads_a_stub_that_prints_its_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!("#!/bin/sh\necho \"trusty-architect-sched {EXPECTED_VERSION}\"\n");
    let path = stub(dir.path(), SCHED_BIN, &body);
    assert_eq!(
        probe_version(&path),
        BinVersion::Reported(EXPECTED_VERSION.to_owned())
    );
}

/// A scheduler that answers `--version` with a usage error exits 2 and has no version.
#[cfg(unix)]
#[test]
fn probe_version_is_unknown_when_the_stub_rejects_the_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "#!/bin/sh\necho 'unknown verb --version' >&2\nexit 2\n";
    let path = stub(dir.path(), SCHED_BIN, body);
    assert!(matches!(probe_version(&path), BinVersion::Unknown(_)));
}

#[test]
fn sched_command_passes_args_and_names_the_exe_for_plist() {
    let sched = Path::new("/opt/bin/trusty-architect-sched");
    let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let argv = |cmd: &Command| {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };

    let status = sched_command(sched, &args(&["status", "--json"]));
    assert_eq!(status.get_program(), sched.as_os_str());
    assert_eq!(argv(&status), ["status", "--json"]);

    let plist = sched_command(sched, &args(&["plist"]));
    assert_eq!(
        argv(&plist),
        ["plist", "--exe", "/opt/bin/trusty-architect-sched"]
    );

    let own = sched_command(sched, &args(&["plist", "--exe", "/x"]));
    assert_eq!(argv(&own), ["plist", "--exe", "/x"]);
}
