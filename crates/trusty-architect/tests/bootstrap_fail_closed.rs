//! #12290 W3b-1: architect-start and init fail closed (the departures in `crate::bootstrap`).
//!
//! The script exits 0 when the RC restore fails; the port exits 1 after the
//! rest of its output. A poller that does not start stops both (#12433: the
//! bundled script does too), and `init --start` stops there. With no
//! checkout every verb refuses. #12433 adds the bundled script's cadence,
//! session, socket and config-refusal behaviour.

use std::path::{Path, PathBuf};

use trusty_architect::bootstrap::{Deps, doctor, init, start};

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
        use std::os::unix::fs::PermissionsExt;
        self.write(rel, text);
        std::fs::set_permissions(self.root.join(rel), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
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
