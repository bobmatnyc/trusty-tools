//! Tests for #13083: the gh shim's per-login GraphQL cooldown stamp and its
//! call log. Every shim runs against a fake gh in a tempdir; the state root is
//! that tempdir, so no test touches the host's state dirs or `/tmp` directly.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{
    GH_LIMIT_LINE, GRAPHQL_REFUSAL, RATE_LIMIT_SHORT_WINDOW_MARKER, SENTINEL, rate_limit_answer,
    run_shim_args, write_script,
};
use crate::core::gh_login_verify::VerifiedLogin;
use crate::core::gh_session_shim::write_gh_shim;

/// The opening every cooldown refusal line shares (#13083), pinned as a
/// literal so the test reads the line a user and `tm wait` see.
const COOLDOWN_OPEN: &str = "tm: GraphQL gh calls are paused by a shared cooldown";

/// The cooldown length the issue fixes.
const COOLDOWN_SECS: u64 = 600;

/// Seconds since the epoch, now.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs()
}

/// `<root>/gh-shim/<login>.graphql-cooldown` (Architect ruling Q1).
fn stamp(root: &Path) -> PathBuf {
    root.join("gh-shim").join("octo.graphql-cooldown")
}

/// Every `calls-octo.log.<date>` file under `root`'s shim root, sorted.
pub(super) fn call_logs(root: &Path) -> Vec<PathBuf> {
    let mut logs: Vec<PathBuf> = std::fs::read_dir(root.join("gh-shim"))
        .expect("shim root")
        .map(|e| e.expect("entry").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("calls-octo.log."))
        })
        .collect();
    logs.sort();
    logs
}

/// One shim for `octo` under `root`, its config dir named `config`: a fake gh
/// whose `auth token` prints [`SENTINEL`], whose `api rate_limit` runs
/// `lookup` and whose every other call appends `ran <args>` to `<root>/ran`
/// and runs `call`.
pub(super) fn session(root: &Path, config: &str, lookup: &str, call: &str) -> PathBuf {
    let real = root.join(format!("bin-{config}")).join("gh");
    let ran = root.join("ran");
    let body = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = auth ] && [ \"$2\" = token ]; then echo {SENTINEL}; exit 0; fi\n\
         if [ \"$1\" = api ] && [ \"$2\" = rate_limit ]; then {lookup}; fi\n\
         echo \"ran $*\" >> '{}'\n\
         {call}\n",
        ran.display()
    );
    write_script(&real, &body);
    let verified = VerifiedLogin {
        login: "octo".into(),
        host: "github.com".into(),
        config_dir: root.join(config),
    };
    write_gh_shim(root, &verified, &real, 5).expect("written")
}

/// The calls the fake gh actually ran, one per line.
fn ran(root: &Path) -> String {
    std::fs::read_to_string(root.join("ran")).unwrap_or_default()
}

/// The `(epoch N)` value in `line`.
fn epoch_in(line: &str) -> u64 {
    let rest = line.split("(epoch ").nth(1).expect("an (epoch N) marker");
    rest.split(')')
        .next()
        .expect("closed")
        .parse()
        .expect("digits")
}

/// Set `path`'s modification time to `secs_ago` seconds in the past.
fn age(path: &Path, secs_ago: u64) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open");
    let then = SystemTime::now() - Duration::from_secs(secs_ago);
    file.set_modified(then).expect("set mtime");
}

/// `path`'s modification time, as epoch seconds.
fn mtime(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .expect("mtime")
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

/// Set `dir`'s mode; the guard restores 0700 so the tempdir can be removed.
#[cfg(unix)]
struct ReadOnlyDir(PathBuf);

#[cfg(unix)]
impl ReadOnlyDir {
    fn new(dir: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        Self(dir.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyDir {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// 🔴 #13083: a short-window or secondary refusal writes the login's stamp,
/// set to now + 600 s, holding one epoch and nothing else.
#[cfg(unix)]
#[test]
fn a_secondary_limit_refusal_stamps_a_600_second_login_cooldown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(
        tmp.path(),
        "a",
        &rate_limit_answer(4186, 1),
        GRAPHQL_REFUSAL,
    );
    let before = now();
    let out = run_shim_args(&dir, &["project", "item-list", "45"]);
    let after = now();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with(RATE_LIMIT_SHORT_WINDOW_MARKER),
        "{stderr}"
    );
    let text = std::fs::read_to_string(stamp(tmp.path())).expect("the stamp exists");
    let until: u64 = text.trim().parse().expect("one epoch");
    assert!(
        (before + COOLDOWN_SECS..=after + COOLDOWN_SECS).contains(&until),
        "{until} not now + 600 ({before}..{after})"
    );
}

/// 🔴 #13083 (ruling Q4): the unknown-kind and primary refusals write no
/// stamp; only the short-window branch starts the cooldown.
#[cfg(unix)]
#[test]
fn the_unknown_kind_and_primary_refusals_start_no_cooldown() {
    for (name, lookup) in [
        ("unknown kind", "exit 1".to_string()),
        ("primary", rate_limit_answer(0, 1_767_225_600)),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = session(tmp.path(), "a", &lookup, GRAPHQL_REFUSAL);
        let out = run_shim_args(&dir, &["pr", "list"]);
        assert_eq!(out.status.code(), Some(1), "{name}: {out:?}");
        assert!(!stamp(tmp.path()).exists(), "{name}: a stamp was written");
    }
}

/// 🔴 #13083: two sessions under one login — two shim dirs, one state root —
/// share the cooldown. After session A's refusal, session B's GraphQL calls
/// (`pr`, `issue`, `project`, `api graphql`), issued concurrently, are refused
/// with one line naming the time and the stamp's epoch, and never reach gh.
#[cfg(unix)]
#[test]
fn two_sessions_under_one_login_share_the_cooldown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let a = session(root, "a", &rate_limit_answer(4186, 1), GRAPHQL_REFUSAL);
    let b = session(root, "b", "exit 1", "echo fine; exit 0");
    assert_ne!(a, b, "two sessions need two shim dirs");
    let out = run_shim_args(&a, &["pr", "list"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let until: u64 = std::fs::read_to_string(stamp(root))
        .expect("stamp")
        .trim()
        .parse()
        .expect("epoch");
    std::fs::remove_file(root.join("ran")).expect("reset the ran log");
    let calls: [&[&str]; 4] = [
        &["pr", "view", "7"],
        &["issue", "list"],
        &["project", "item-list", "45"],
        &["api", "graphql", "-f", "query=x"],
    ];
    let outs: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = calls
            .iter()
            .map(|args| s.spawn(|| run_shim_args(&b, args)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("joined"))
            .collect()
    });
    for (args, out) in calls.iter().zip(outs) {
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
        assert!(stderr.starts_with(COOLDOWN_OPEN), "{args:?}: {stderr}");
        assert!(stderr.contains(" UTC"), "{args:?}: no time named: {stderr}");
        assert_eq!(epoch_in(&stderr), until, "{args:?}: {stderr}");
    }
    assert_eq!(ran(root), "", "a cooled-down GraphQL call reached gh");
}

/// 🔴 #13083: REST subcommands still run while the cooldown is active.
#[cfg(unix)]
#[test]
fn rest_calls_still_run_during_the_cooldown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(tmp.path(), "a", "exit 1", "echo rest-ok; exit 0");
    std::fs::write(stamp(tmp.path()), format!("{}\n", now() + 300)).expect("stamp");
    for args in [
        &["api", "repos/o/r"][..],
        &["run", "list"][..],
        &["auth", "status"][..],
    ] {
        let out = run_shim_args(&dir, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        assert_eq!(out.stdout, b"rest-ok\n", "{args:?}: {out:?}");
    }
    assert_eq!(ran(tmp.path()).lines().count(), 3);
}

/// 🔴 #13083: once the stamp's epoch has passed, GraphQL calls resume.
#[cfg(unix)]
#[test]
fn graphql_calls_resume_after_the_cooldown_expires() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(tmp.path(), "a", "exit 1", "echo resumed; exit 0");
    std::fs::write(stamp(tmp.path()), format!("{}\n", now() + 300)).expect("stamp");
    let held = run_shim_args(&dir, &["pr", "list"]);
    assert_eq!(held.status.code(), Some(1), "{held:?}");
    std::fs::write(stamp(tmp.path()), format!("{}\n", now() - 1)).expect("stamp");
    let out = run_shim_args(&dir, &["pr", "list"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"resumed\n", "{out:?}");
}

/// 🔴 #13083 (ruling Q3): a corrupt, unreadable or out-of-range stamp fails
/// closed — GraphQL is refused until 600 s after the file's mtime, the line
/// names the stamp — and an old enough corrupt stamp no longer holds calls.
#[cfg(unix)]
#[test]
fn a_corrupt_stamp_fails_closed_for_600_seconds_from_its_mtime() {
    use std::os::unix::fs::PermissionsExt;
    let far = (now() + 100_000).to_string();
    for (name, text, mode) in [
        ("garbage", "not-an-epoch", 0o600),
        ("empty", "", 0o600),
        ("past the 600 s bound", far.as_str(), 0o600),
        // #13083 critic: 20 digits overflow `-gt`/`-lt`; it must not allow GraphQL.
        ("overflow", "99999999999999999999", 0o600),
        ("unreadable", "1", 0o000),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = session(tmp.path(), "a", "exit 1", "echo ran-anyway; exit 0");
        let path = stamp(tmp.path());
        std::fs::write(&path, text).expect("stamp");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        let out = run_shim_args(&dir, &["issue", "list"]);
        assert_eq!(out.status.code(), Some(1), "{name}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
        assert!(stderr.starts_with(COOLDOWN_OPEN), "{name}: {stderr}");
        assert!(
            stderr.contains(&path.display().to_string()),
            "{name}: {stderr}"
        );
        assert_eq!(epoch_in(&stderr), mtime(&path) + COOLDOWN_SECS, "{name}");
        assert_eq!(ran(tmp.path()), "", "{name}: the call reached gh");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        age(&path, COOLDOWN_SECS + 5);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        let out = run_shim_args(&dir, &["issue", "list"]);
        assert_eq!(out.status.code(), Some(0), "{name} (aged): {out:?}");
        assert_eq!(out.stdout, b"ran-anyway\n", "{name} (aged): {out:?}");
    }
}

/// 🔴 #13083 (ruling Q3): when the stamp cannot be written after a secondary
/// refusal, the call is refused with a line naming the stamp's path.
#[cfg(unix)]
#[test]
fn an_unwritable_stamp_refuses_the_call_and_names_the_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(
        tmp.path(),
        "a",
        &rate_limit_answer(4186, 1),
        GRAPHQL_REFUSAL,
    );
    let _ro = ReadOnlyDir::new(&tmp.path().join("gh-shim"));
    let out = run_shim_args(&dir, &["pr", "list"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(GH_LIMIT_LINE), "{stderr}");
    let named = stderr.lines().any(|l| {
        l.contains("cooldown stamp") && l.contains(&stamp(tmp.path()).display().to_string())
    });
    assert!(named, "no line names the stamp path: {stderr}");
    assert!(!stamp(tmp.path()).exists());
}

/// 🔴 #13083: each call appends one tab-separated line — epoch, login,
/// `rest` or `graphql`, exit code — and the lines count per hour. No token and
/// no argument reaches the log or the stamp.
#[cfg(unix)]
#[test]
fn each_call_appends_one_log_line_and_the_lines_count_per_hour() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let call = "case \"$*\" in *fail*) exit 3 ;; esac; echo ok; exit 0";
    let dir = session(tmp.path(), "a", "exit 1", call);
    let secret = format!("query={SENTINEL}");
    let calls: [(&[&str], &str, &str); 5] = [
        (&["api", "repos/o/r"], "rest", "0"),
        (&["run", "list", "fail"], "rest", "3"),
        (&["pr", "list"], "graphql", "0"),
        (&["api", "graphql", "-f", &secret], "graphql", "0"),
        (&["issue", "view", "fail"], "graphql", "3"),
    ];
    let start = now();
    for (args, _, code) in &calls {
        let out = run_shim_args(&dir, args);
        assert_eq!(
            out.status.code().map(|c| c.to_string()).as_deref(),
            Some(*code)
        );
    }
    let logs = call_logs(tmp.path());
    assert_eq!(logs.len(), 1, "one daily file: {logs:?}");
    let text = std::fs::read_to_string(&logs[0]).expect("log");
    let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(lines.len(), calls.len(), "{text}");
    let mut per_hour = std::collections::BTreeMap::<u64, usize>::new();
    for (fields, (args, class, code)) in lines.iter().zip(&calls) {
        assert_eq!(fields.len(), 4, "{args:?}: {fields:?}");
        let epoch: u64 = fields[0].parse().expect("epoch");
        assert!((start..=now()).contains(&epoch), "{args:?}: {epoch}");
        assert_eq!(&fields[1..], &["octo", class, code], "{args:?}");
        *per_hour.entry(epoch / 3600).or_default() += 1;
    }
    assert_eq!(per_hour.values().sum::<usize>(), calls.len());
    for leaked in [SENTINEL, "query", "repos/o/r", "fail"] {
        assert!(!text.contains(leaked), "{leaked} in the call log: {text}");
    }
}

/// 🔴 #13083: the stamp carries no token or argument, only the epoch.
#[cfg(unix)]
#[test]
fn the_stamp_holds_only_an_epoch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(
        tmp.path(),
        "a",
        &rate_limit_answer(4186, 1),
        GRAPHQL_REFUSAL,
    );
    let secret = format!("query={SENTINEL}");
    let out = run_shim_args(&dir, &["api", "graphql", "-f", &secret]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = std::fs::read_to_string(stamp(tmp.path())).expect("stamp");
    assert!(text.trim().bytes().all(|b| b.is_ascii_digit()), "{text:?}");
    assert!(!text.contains(SENTINEL));
}

/// 🔴 #13083 (ruling Q2): an unwritable call log warns on stderr, names the
/// log, and the call still runs with its output and status intact.
#[cfg(unix)]
#[test]
fn an_unwritable_call_log_warns_and_still_runs_the_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(tmp.path(), "a", "exit 1", "echo body; exit 0");
    let _ro = ReadOnlyDir::new(&tmp.path().join("gh-shim"));
    let out = run_shim_args(&dir, &["api", "repos/o/r"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"body\n", "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("call log"), "{stderr}");
    assert!(stderr.contains("calls-octo.log."), "{stderr}");
    assert_eq!(ran(tmp.path()).lines().count(), 1);
}

/// 🔴 #13083 (ruling Q2): daily files, keep 7 — starting a new day's file
/// removes the oldest so seven remain.
#[cfg(unix)]
#[test]
fn the_call_log_keeps_seven_daily_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = session(tmp.path(), "a", "exit 1", "exit 0");
    let shim_root = tmp.path().join("gh-shim");
    for day in 1..=9 {
        let old = shim_root.join(format!("calls-octo.log.2020-01-0{day}"));
        std::fs::write(old, "1\tocto\trest\t0\n").expect("old log");
    }
    let out = run_shim_args(&dir, &["api", "user"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let logs = call_logs(tmp.path());
    assert_eq!(logs.len(), 7, "{logs:?}");
    let first = logs[0].file_name().and_then(|n| n.to_str()).expect("name");
    assert_eq!(first, "calls-octo.log.2020-01-04", "{logs:?}");
}
