//! #12290 W3b-1: architect-start and init fail closed (the departures in `crate::bootstrap`).
//!
//! The script exits 0 when the RC restore fails; the port exits 1 after the
//! rest of its output. A poller that does not start stops both (#12433: the
//! bundled script does too), and `init --start` stops there. With no
//! checkout every verb refuses. #12433 adds the bundled script's cadence,
//! session, socket and config-refusal behaviour.

use std::path::{Path, PathBuf};

use trusty_architect::bootstrap::{Deps, doctor, init, start};

// #12630: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;

const TMUX: &str = "#!/bin/sh\n[ \"$1\" = has-session ] && exit 0\nexit 1\n";

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let w = root.to_string_lossy().into_owned();
        let wd = World {
            _dir: dir,
            root,
            env: vec![
                ("PATH".to_owned(), format!("{w}/bin:/usr/bin:/bin")),
                ("HOME".to_owned(), format!("{w}/home")),
                ("DATG_CMD".to_owned(), "/usr/bin/true".to_owned()),
            ],
        };
        wd.script("bin/tmux", TMUX);
        wd.script(
            "scripts/start-fleet-poll.sh",
            "#!/bin/sh\necho poll $*\nexit 0\n",
        );
        wd.script("scripts/rc-restore.sh", "#!/bin/sh\necho rc $*\nexit 0\n");
        for t in [
            "state.md",
            "actions.md",
            "goals.md",
            "user.md",
            "projects/_template.md",
            "owner/README.md",
        ] {
            wd.write(&format!("templates/{t}"), "t\n");
        }
        wd
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, text).expect("write");
    }

    fn script(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        // #12630: a plain fs::write fd leaks into a sibling test's fork; the exec fails ETXTBSY.
        exec_stub::write_executable(&p, text).expect("write stub");
    }

    fn deps<'a>(
        &'a self,
        lookup: &'a dyn Fn(&str) -> Option<String>,
        checkout: Option<&'a Path>,
    ) -> Deps<'a> {
        Deps {
            env: lookup,
            environ: &self.env,
            checkout,
            datg: Vec::new(),
        }
    }
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|x| (*x).to_owned()).collect()
}

/// Why: a poller that did not start leaves the install half-deployed (#12290).
/// What: `start-fleet-poll.sh` exits 3: #12433: the run stops with the
/// bundled script's `not started` line, before the interval line, exit 1.
/// Test: this test.
#[test]
fn start_fails_when_the_poller_does_not_start() {
    let wd = World::new();
    wd.script(
        "scripts/start-fleet-poll.sh",
        "#!/bin/sh\necho poll down >&2\nexit 3\n",
    );
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        "poll down\nnot started: start-fleet-poll.sh failed (see above)\n"
    );
    assert_eq!(out.code, 1);
}

/// Why: Remote Control left off is a half-deployed install (#12290).
/// What: `rc-restore.sh` exits 2 under `--rc`: exit 1.
/// Test: this test.
#[test]
fn start_fails_when_rc_restore_fails() {
    let wd = World::new();
    wd.script("scripts/rc-restore.sh", "#!/bin/sh\nexit 2\n");
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&args(&["--rc"]), &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(
        out.stdout,
        "poll\npoll interval: 60s (poll_interval_s)\nrunning: tm-architect\n"
    );
    assert_eq!(out.code, 1);
}

/// Why: a poller script that is not there cannot start the poller (#12290).
/// What: no `start-fleet-poll.sh`: stderr names it, exit 1.
/// Test: this test.
#[test]
fn start_fails_when_the_poller_script_is_missing() {
    let wd = World::new();
    std::fs::remove_file(wd.root.join("scripts/start-fleet-poll.sh")).expect("rm");
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    assert!(out.stderr.contains("start-fleet-poll.sh"), "{}", out.stderr);
    assert_eq!(out.code, 1);
}

/// Why: a tmux that cannot run must not read as "not running" with exit 0 (#12290).
/// What: no `tmux` on PATH: one stderr line, exit 1, and neither the poller nor RC runs.
/// Test: this test.
#[test]
fn start_fails_when_tmux_cannot_run() {
    let mut wd = World::new();
    let nobin = format!("{}/nobin", wd.root.display());
    wd.env.retain(|(k, _)| k != "PATH");
    wd.env.push(("PATH".to_owned(), nobin));
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&args(&["--rc"]), &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(out.stderr, "architect-start: tmux cannot run\n");
    assert_eq!(out.stdout, "", "the poller or RC step ran");
    assert_eq!(out.code, 1);
}

/// Why: `init --start` must not print "Next" over a poller that did not start (#12290).
/// What: the poller exits 3: init stops after the start step with exit 1.
/// Test: this test.
#[test]
fn init_start_stops_when_the_poller_does_not_start() {
    let wd = World::new();
    wd.script("scripts/start-fleet-poll.sh", "#!/bin/sh\nexit 3\n");
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = init::run(&args(&["--start"]), &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(
        out.stderr
            .ends_with("not started: start-fleet-poll.sh failed (see above)\n"),
        "{}",
        out.stderr
    );
    assert!(
        !out.stdout.contains("Next (full checklist"),
        "{}",
        out.stdout
    );
}

/// Why: with no checkout the verbs would write into, or check, the wrong directory (#12290).
/// What: init, doctor and architect-start with no checkout: exit 1, nothing written.
/// Test: this test.
#[test]
fn bootstrap_verbs_without_a_checkout_refuse() {
    let wd = World::new();
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let d = wd.deps(&lookup, None);
    for (verb, out) in [
        ("init", init::run(&[], &d)),
        ("doctor", doctor::run(&[], &d)),
        ("architect-start", start::run(&[], &d)),
    ] {
        assert_eq!(out.code, 1, "{verb}");
        assert_eq!(out.stdout, "", "{verb}");
        assert!(
            out.stderr
                .starts_with(&format!("{verb}: no Architect checkout")),
            "{verb}: {}",
            out.stderr
        );
    }
    assert!(!wd.root.join("local").exists());
}

/// Why: #12433 (bundled #11369): the cadence has one source, `poll_interval_s`;
/// the frozen port passed `--interval 600` and ignored it.
/// What: `poll_interval_s` 45: the poller gets no `--interval` and the report
/// prints `poll interval: 45s (poll_interval_s)`.
/// Test: this test.
#[test]
fn start_reads_the_poll_interval_from_the_config() {
    let wd = World::new();
    wd.write("local/architect.json", "{\"poll_interval_s\": 45}\n");
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(
        out.stdout,
        "poll\npoll interval: 45s (poll_interval_s)\nrunning: tm-architect\n"
    );
    assert_eq!((out.stderr.as_str(), out.code), ("", 0));
}

/// Why: #12433: a config that does not load must not start a poller at a cadence nobody configured.
/// What: `poll_interval_s` 0: the config error and `not started` on stderr,
/// exit 1, and neither the poller nor RC ran (their stubs leave a marker).
/// Test: this test.
#[test]
fn start_stops_before_anything_when_the_config_does_not_load() {
    let wd = World::new();
    let ran = wd.root.join("ran");
    let marker = format!("#!/bin/sh\ntouch {}\n", ran.display());
    wd.script("scripts/start-fleet-poll.sh", &marker);
    wd.script("scripts/rc-restore.sh", &marker);
    wd.write("local/architect.json", "{\"poll_interval_s\": 0}\n");
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&args(&["--rc"]), &wd.deps(&lookup, Some(&wd.root)));
    let file = wd.root.join("local/architect.json");
    assert_eq!(
        out.stderr,
        format!(
            "architect_config: {}: poll_interval_s: must be a whole number of seconds, at least 1\nnot started: local/architect.json does not load (see above)\n",
            file.display()
        )
    );
    assert_eq!((out.stdout.as_str(), out.code), ("", 1));
    assert!(!ran.exists(), "the poller or RC step ran");
}

/// Why: #12433: the bundled script names the Architect session from
/// `ARCHITECT_SESSION` and reaches tmux through `TMUX_SOCKET`.
/// What: a tmux stub logs its argv: the probe is `-S <socket> has-session -t
/// =tm-other`, the report and the RC restore name `tm-other`.
/// Test: this test.
#[test]
fn start_follows_architect_session_and_tmux_socket() {
    let mut wd = World::new();
    let log = wd.root.join("tmux.log");
    wd.script(
        "bin/tmux",
        &format!("#!/bin/sh\necho \"$*\" >> {}\nexit 0\n", log.display()),
    );
    wd.env
        .push(("ARCHITECT_SESSION".to_owned(), "tm-other".to_owned()));
    wd.env
        .push(("TMUX_SOCKET".to_owned(), "/tmp/sock".to_owned()));
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&args(&["--rc"]), &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(
        out.stdout,
        "poll\npoll interval: 60s (poll_interval_s)\nrunning: tm-other\nrc tm-other\n"
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        std::fs::read_to_string(&log).expect("log"),
        "-S /tmp/sock has-session -t =tm-other\n"
    );
}

/// Why: #13643: tmux 3.7 keeps a `.` in a session name and reads `=tm-x.y`
/// as pane `y` of `tm-x`; only `=tm-x.y:` reaches the session.
/// What: the tmux stub answers `has-session` only for `=tm-x.y:` and logs
/// its argv: a dotted `ARCHITECT_SESSION` reads as running.
/// Test: this test.
#[test]
fn start_probes_a_dotted_architect_session_exactly_13643() {
    let wd = World::new();
    let log = wd.root.join("tmux.log");
    wd.script(
        "bin/tmux",
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\n[ \"$3\" = '=tm-x.y:' ] && exit 0\nexit 1\n",
            log.display()
        ),
    );
    let mut env = wd.env.clone();
    env.push(("ARCHITECT_SESSION".to_owned(), "tm-x.y".to_owned()));
    let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = start::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    assert_eq!(
        out.stdout,
        "poll\npoll interval: 60s (poll_interval_s)\nrunning: tm-x.y\n"
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        std::fs::read_to_string(&log).expect("log"),
        "has-session -t =tm-x.y:\n"
    );
}

/// Why: #13643: init lists a watch-set session's pane through the same
/// exact target, so a dotted name must reach its own session.
/// What: the stub answers `list-panes` only for `=tm-x.y:` (a project with
/// `.claude/`); init then reaches the missing notify-hook script (exit 127)
/// instead of skipping the session.
/// Test: this test.
#[test]
fn init_lists_a_dotted_watch_set_session_exactly_13643() {
    let wd = World::new();
    let proj = wd.root.join("proj");
    std::fs::create_dir_all(proj.join(".claude")).expect("mkdir proj/.claude");
    wd.script(
        "bin/tmux",
        &format!(
            "#!/bin/sh\n[ \"$1\" = list-panes ] && [ \"$3\" = '=tm-x.y:' ] && {{ echo {}; exit 0; }}\nexit 1\n",
            proj.display()
        ),
    );
    wd.write(
        "local/state.md",
        "# State\n\n## Watch set\n- tm-x.y  project\n",
    );
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = init::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    assert!(
        !out.stdout.contains("skipped  hook for tm-x.y"),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.contains("scripts/install-notify-hook.sh"),
        "{}",
        out.stderr
    );
    assert_eq!(out.code, 127);
}

/// Why: #12290: an IL reader that cannot start must read as a failed check, not as readable.
/// What: `DATG_CMD` names a binary that does not exist: the acts line is
/// `FAIL` (it is `OK` with `/usr/bin/true`) and doctor exits 1.
/// Test: this test.
#[test]
fn doctor_fails_a_datg_that_cannot_run() {
    const ACTS: &str = "IL acts readable (datg.py acts)\n";
    let mut wd = World::new();
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let good = doctor::run(&args(&["--no-host"]), &wd.deps(&lookup, Some(&wd.root)));
    assert!(
        good.stdout.contains(&format!("OK       {ACTS}")),
        "{}",
        good.stdout
    );
    let missing = format!("{}/no-such-datg", wd.root.display());
    wd.env.retain(|(k, _)| k != "DATG_CMD");
    wd.env.push(("DATG_CMD".to_owned(), missing));
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = doctor::run(&args(&["--no-host"]), &wd.deps(&lookup, Some(&wd.root)));
    assert!(
        out.stdout.contains(&format!("FAIL     {ACTS}")),
        "{}",
        out.stdout
    );
    assert_eq!(out.code, 1);
}

/// Why: #12290: a `DATG_CMD` that does not split must stop the verb, not run something else.
/// What: `DATG_CMD='unterminated`: doctor and init print one line naming the
/// variable, exit 1, write nothing to stdout, and init creates no `local/`.
/// Test: this test.
#[test]
fn doctor_and_init_refuse_an_unsplittable_datg_cmd() {
    let mut wd = World::new();
    wd.env.retain(|(k, _)| k != "DATG_CMD");
    wd.env
        .push(("DATG_CMD".to_owned(), "'unterminated".to_owned()));
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let d = wd.deps(&lookup, Some(&wd.root));
    for (verb, out) in [
        ("doctor", doctor::run(&[], &d)),
        ("init", init::run(&[], &d)),
    ] {
        assert_eq!(
            (out.stdout.as_str(), out.code),
            ("", 1),
            "{verb}: {}",
            out.stderr
        );
        assert_eq!(
            out.stderr,
            format!("{verb}: DATG_CMD: No closing quotation\n"),
            "{verb}"
        );
    }
    assert!(!wd.root.join("local").exists(), "init wrote the checkout");
}

/// Why: #12290 (PR #12428 note: untimed tmux and datg): a hung tmux server or
/// IL reader froze doctor, and `init` through it, with no output.
/// What: a tmux stub and a datg stub that each sleep 60 s: doctor returns
/// within both bounds (8 s datg, 10 s tmux, plus slack), both lines `FAIL`.
/// Test: this test.
#[test]
fn doctor_bounds_a_hung_tmux_and_datg() {
    let mut wd = World::new();
    wd.script("bin/tmux", "#!/bin/sh\nexec sleep 60\n");
    wd.env.retain(|(k, _)| k != "DATG_CMD");
    wd.env.push((
        "DATG_CMD".to_owned(),
        "/bin/sh -c 'exec sleep 60'".to_owned(),
    ));
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let start = std::time::Instant::now();
    let out = doctor::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(40),
        "doctor waited {elapsed:?} on hung children"
    );
    for line in [
        "FAIL     IL acts readable (datg.py acts)\n",
        "FAIL     tmux session tm-architect-poll\n",
    ] {
        assert!(out.stdout.contains(line), "{line}: {}", out.stdout);
    }
    assert_eq!(out.code, 1);
}

/// Why: #12290: a notify-hook script that is not there must stop init, not be skipped.
/// What: the watch set names `tm-x`, whose pane is a project with `.claude/`,
/// and `scripts/install-notify-hook.sh` is absent: stderr names the script
/// with Python's errno text, exit 127, and no "Next" checklist.
/// Test: this test.
#[test]
fn init_stops_when_the_notify_hook_script_is_missing() {
    let wd = World::new();
    let proj = wd.root.join("proj");
    std::fs::create_dir_all(proj.join(".claude")).expect("mkdir proj/.claude");
    wd.script(
        "bin/tmux",
        &format!(
            "#!/bin/sh\n[ \"$1\" = list-panes ] && {{ echo {}; exit 0; }}\nexit 1\n",
            proj.display()
        ),
    );
    wd.write(
        "local/state.md",
        "# State\n\n## Watch set\n- tm-x  project\n",
    );
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let out = init::run(&[], &wd.deps(&lookup, Some(&wd.root)));
    let script = wd.root.join("scripts/install-notify-hook.sh");
    assert_eq!(
        out.stderr,
        format!(
            "init: scripts/install-notify-hook.sh: [Errno 2] No such file or directory: '{}'\n",
            script.display()
        )
    );
    assert_eq!(out.code, 127);
    assert!(
        !out.stdout.contains("Next (full checklist"),
        "{}",
        out.stdout
    );
}
