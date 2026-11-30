//! Tests for the `launchd_addr_flag` row and repair (#12267).
//!
//! Every fixture is a temp directory; no test reads or writes the real
//! `~/Library/LaunchAgents`, and every restart is a recording fake — no test
//! reaches `launchctl`.

use std::path::PathBuf;

use super::*;

/// The daemon plist as an existing install has it: `--addr` and its value as
/// two `ProgramArguments` elements, beside keys the repair must not touch.
const OWNER_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.trusty.mpm</string>
    <!-- <key>ProgramArguments</key> quoted in a comment is not the key -->
    <key>ProgramArguments</key>
    <array>
        <string>/Users/someone/.cargo/bin/trusty-mpm</string>
        <string>daemon</string>
        <string>--addr</string>
        <string>127.0.0.1:7880</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>RUST_LOG</key>
        <string>info</string>
    </dict>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>
</dict>
</plist>
"#;

/// The two lines the repair removes from [`OWNER_PLIST`].
const ADDR_LINES: &str =
    "\n        <string>--addr</string>\n        <string>127.0.0.1:7880</string>";

/// [`OWNER_PLIST`] with exactly [`ADDR_LINES`] removed — every other byte kept.
fn migrated() -> String {
    assert!(OWNER_PLIST.contains(ADDR_LINES), "fixture drifted");
    OWNER_PLIST.replacen(ADDR_LINES, "", 1)
}

/// A LaunchAgents directory holding `body` as the daemon plist.
fn agents_with(body: &[u8]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(format!("{MPM}.plist")), body).expect("write plist");
    dir
}

fn plist(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join(format!("{MPM}.plist"))
}

fn row_for(dir: &tempfile::TempDir) -> DoctorCheck {
    check_launchd_addr_flag_in(&AgentsDir {
        path: dir.path().to_path_buf(),
        from_env: false,
    })
}

/// Run the repair with a fake restart that answers `reply`; return the steps
/// and every `(label, plist)` the restart was called with.
fn run(
    dir: &tempfile::TempDir,
    mode: RepairMode,
    reply: Result<&str, &str>,
) -> (Vec<RepairStep>, Vec<(String, PathBuf)>) {
    let mut calls = Vec::new();
    let mut fake = |label: &str, plist: &Path| -> Result<String, String> {
        calls.push((label.to_owned(), plist.to_path_buf()));
        reply.map(str::to_owned).map_err(str::to_owned)
    };
    let steps = repair_addr_flag_in(dir.path(), mode, &mut fake);
    (steps, calls)
}

#[test]
fn parse_reads_the_array_and_rejects_every_other_shape() {
    let parsed = parse_program_args(OWNER_PLIST).expect("the owner plist parses");
    assert_eq!(
        parsed.values(),
        vec![
            "/Users/someone/.cargo/bin/trusty-mpm",
            "daemon",
            "--addr",
            "127.0.0.1:7880"
        ]
    );
    let array =
        |items: &str| format!("<plist><dict><key>ProgramArguments</key>{items}</dict></plist>");
    for bad in [
        "<plist><dict></dict></plist>".to_owned(),
        array("<array/>"),
        array("<array></array>"),
        array("<string>tm</string>"),
        array("<array><string>tm</string><string/></array>"),
        array("<array><string>tm</string><!-- x --></array>"),
        array("<array><string>tm</string><integer>1</integer></array>"),
        array("<array><string>tm</string>"),
        array("<array><string>tm</array>"),
        format!(
            "{}<key>ProgramArguments</key><array><string>tm</string></array>",
            array("<array><string>tm</string></array>")
        ),
    ] {
        assert!(parse_program_args(&bad).is_err(), "must refuse {bad}");
    }
}

#[test]
fn strip_removes_only_the_flag_and_its_value() {
    let (out, removed) = strip_addr_flag(OWNER_PLIST)
        .expect("parses")
        .expect("the owner plist passes --addr");
    assert_eq!(removed, vec!["--addr", "127.0.0.1:7880"]);
    assert_eq!(out, migrated(), "every other byte is kept");
    assert_eq!(
        strip_addr_flag(&out),
        Ok(None),
        "a second strip finds nothing"
    );
}

#[test]
fn strip_removes_the_equals_form() {
    let xml = "<dict><key>ProgramArguments</key><array>\n<string>tm</string>\n\
               <string>daemon</string>\n<string>--addr=127.0.0.1:7880</string>\n\
               <string>--sandbox</string>\n</array></dict>";
    let (out, removed) = strip_addr_flag(xml).expect("parses").expect("passes it");
    assert_eq!(removed, vec!["--addr=127.0.0.1:7880"]);
    assert_eq!(
        parse_program_args(&out).expect("parses").values(),
        vec!["tm", "daemon", "--sandbox"]
    );
}

#[test]
fn reading_classifies_every_plist_shape() {
    let missing = tempfile::tempdir().expect("tempdir");
    assert_eq!(read_addr_flag(&plist(&missing)), AddrReading::NotInstalled);
    assert_eq!(row_for(&missing).status, CheckStatus::Ok);

    let clean = agents_with(migrated().as_bytes());
    assert_eq!(read_addr_flag(&plist(&clean)), AddrReading::Clean);
    assert_eq!(row_for(&clean).status, CheckStatus::Ok);

    let binary = agents_with(b"bplist00\x00\x01");
    assert!(matches!(
        read_addr_flag(&plist(&binary)),
        AddrReading::Unjudged(_)
    ));
    assert_eq!(row_for(&binary).status, CheckStatus::Unknown);

    let other = agents_with(
        OWNER_PLIST
            .replace("trusty-mpm</string>", "other</string>")
            .as_bytes(),
    );
    assert_eq!(read_addr_flag(&plist(&other)), AddrReading::NotTmDaemon);
    assert_eq!(row_for(&other).status, CheckStatus::Unknown);
}

/// REGRESSION (#12267): the row is red for a plist passing `--addr`, names
/// what the fix would remove (the dry run `tm doctor` lists), and is green
/// after `--fix --yes`, with every other key byte-identical and one restart.
#[test]
fn the_row_is_red_before_the_fix_and_green_after() {
    let dir = agents_with(OWNER_PLIST.as_bytes());
    let before = row_for(&dir);
    assert_eq!(before.name, CHECK_NAME);
    assert_eq!(before.status, CheckStatus::Fail, "{}", before.message);
    assert!(
        before.message.contains("--addr 127.0.0.1:7880")
            && before.message.contains("tm doctor --fix --yes"),
        "the row lists the planned change: {}",
        before.message
    );

    let (steps, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0].status, StepStatus::Applied { backup: None });
    assert_eq!(calls, vec![(MPM.to_owned(), plist(&dir))], "one restart");
    assert_eq!(
        std::fs::read_to_string(plist(&dir)).expect("read"),
        migrated(),
        "only the --addr elements may change"
    );
    let after = row_for(&dir);
    assert_eq!(after.status, CheckStatus::Ok, "{}", after.message);

    let (again, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
    assert!(
        again.is_empty() && calls.is_empty(),
        "a second run is silent"
    );
}

#[test]
fn a_dry_run_writes_nothing_and_restarts_nothing() {
    let dir = agents_with(OWNER_PLIST.as_bytes());
    let (steps, calls) = run(&dir, RepairMode::DryRun, Ok("restarted (fake)"));
    assert!(
        matches!(&steps[..], [s] if s.status == StepStatus::Planned),
        "{steps:?}"
    );
    assert!(steps[0].what.contains("--addr 127.0.0.1:7880"), "{steps:?}");
    assert!(calls.is_empty(), "a dry run never restarts");
    assert_eq!(
        std::fs::read_to_string(plist(&dir)).expect("read"),
        OWNER_PLIST
    );
}

/// The error arm: a plist the repair cannot parse is refused, left
/// byte-identical, and never restarted.
#[test]
fn an_unparseable_plist_is_refused_and_left_unchanged() {
    let duplicated = OWNER_PLIST.replace(
        "<key>KeepAlive</key>",
        "<key>ProgramArguments</key>\n    <array><string>tm</string></array>\n    <key>KeepAlive</key>",
    );
    let unclosed = OWNER_PLIST.replace("<string>daemon</string>", "<string>daemon");
    let commented = OWNER_PLIST.replace(
        "<string>daemon</string>",
        "<string>daemon</string><!-- x -->",
    );
    let cases: [&[u8]; 4] = [
        b"bplist00\x00\x01--addr",
        duplicated.as_bytes(),
        unclosed.as_bytes(),
        commented.as_bytes(),
    ];
    for body in cases {
        let dir = agents_with(body);
        let (steps, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
        assert!(
            matches!(&steps[..], [s] if matches!(s.status, StepStatus::Refused(_))),
            "{steps:?}"
        );
        assert!(calls.is_empty(), "a refused plist is never restarted");
        assert_eq!(
            std::fs::read(plist(&dir)).expect("read"),
            body,
            "left unchanged"
        );
        assert_eq!(row_for(&dir).status, CheckStatus::Unknown);
    }
}

#[test]
fn a_plist_that_runs_something_else_is_never_touched() {
    let other = OWNER_PLIST.replace("trusty-mpm</string>", "other-daemon</string>");
    let dir = agents_with(other.as_bytes());
    let (steps, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
    assert!(
        matches!(&steps[..], [s] if matches!(s.status, StepStatus::Refused(_))),
        "{steps:?}"
    );
    assert!(calls.is_empty());
    assert_eq!(std::fs::read_to_string(plist(&dir)).expect("read"), other);
}

#[test]
fn a_symlinked_plist_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("real.plist");
    std::fs::write(&target, OWNER_PLIST).expect("write");
    std::os::unix::fs::symlink(&target, plist(&dir)).expect("symlink");
    let (steps, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
    assert!(
        matches!(&steps[..], [s] if matches!(s.status, StepStatus::Refused(_))),
        "{steps:?}"
    );
    assert!(calls.is_empty());
    assert_eq!(std::fs::read_to_string(&target).expect("read"), OWNER_PLIST);
}

/// Fail-Open Check: a restart that fails after the write is reported as
/// `Failed`, naming the rewritten plist, never as `Applied`.
#[test]
fn a_failed_restart_is_reported_as_failed_not_applied() {
    let dir = agents_with(OWNER_PLIST.as_bytes());
    let (steps, calls) = run(&dir, RepairMode::Apply, Err("bootstrap refused"));
    assert_eq!(calls.len(), 1);
    match &steps[..] {
        [s] => match &s.status {
            StepStatus::Failed(why) => {
                assert!(why.contains("WAS rewritten"), "{why}");
                assert!(why.contains("bootstrap refused"), "{why}");
            }
            other => panic!("a failed restart must not read as success: {other:?}"),
        },
        other => panic!("one step expected: {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(plist(&dir)).expect("read"),
        migrated()
    );
}

/// Fail-Open Check: a failed write leaves the plist unchanged and never
/// restarts the job.
#[test]
fn a_failed_write_leaves_the_plist_and_skips_the_restart() {
    use std::os::unix::fs::PermissionsExt;
    let dir = agents_with(OWNER_PLIST.as_bytes());
    let set_mode = |mode| {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    set_mode(0o555);
    let (steps, calls) = run(&dir, RepairMode::Apply, Ok("restarted (fake)"));
    set_mode(0o755);
    assert!(
        matches!(&steps[..], [s] if matches!(s.status, StepStatus::Failed(_))),
        "{steps:?}"
    );
    assert!(calls.is_empty(), "no restart after a failed write");
    assert_eq!(
        std::fs::read_to_string(plist(&dir)).expect("read"),
        OWNER_PLIST
    );
}
