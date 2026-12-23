//! #12290 W3b-1: hydrate names every read that failed (the departures in `crate::bootstrap`).
//!
//! Each test builds a small world (one PM session `tm-a` on `<W>/pa`, the
//! Architect IL, shell stand-ins for datg, dashboard-db and architect-mcp,
//! a tmux stand-in) and breaks one read. The script would print a clean
//! report for each; the port prints the failure.

use std::path::{Path, PathBuf};

use trusty_architect::FakeClock;
use trusty_architect::bootstrap::hydrate::cli::{Deps, run};

const DATG: &str = "sd=\"$4\"; verb=\"$5\"\n[ -f \"$sd/$verb.out\" ] && cat \"$sd/$verb.out\"\n[ -f \"$sd/$verb.code\" ] && exit \"$(cat \"$sd/$verb.code\")\"\nexit 0\n";
const TMUX: &str = "#!/bin/sh\ncase \"$1\" in\n  list-sessions) cat <W>/tmux/sessions;;\n  display) cat <W>/tmux/pane;;\n  *) exit 2;;\nesac\n";
const NOW: f64 = 1_792_216_800.0;
const SINCE: [&str; 2] = ["--since", "2026-10-17T05:00Z"];

/// One world at a time: concurrent stub execs on a loaded host can overrun
/// hydrate's 5 s tmux bound, which these tests do not exercise.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct World {
    _serial: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new() -> Self {
        let serial = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let w = root.to_string_lossy().into_owned();
        let one = |n: &str| {
            format!(
                "[ -f {w}/{n}.out ] && cat {w}/{n}.out\n[ -f {w}/{n}.code ] && exit \"$(cat {w}/{n}.code)\"\nexit 0\n"
            )
        };
        let state = "{\"tasks\": [], \"session\": {}}\n";
        let files = [
            ("datg.sh", DATG.to_owned()),
            ("dash.sh", one("dash")),
            ("mcp.sh", one("mcp")),
            ("dash.out", "[]\n".to_owned()),
            ("bin/tmux", TMUX.replace("<W>", &w)),
            ("tmux/sessions", "tm-a\n".to_owned()),
            ("tmux/pane", format!("{w}/pa\n")),
            ("pa/.trusty-mpm/datg/state.json", state.to_owned()),
            ("local/il/.trusty-mpm/datg/state.json", state.to_owned()),
        ];
        let wd = World {
            _serial: serial,
            _dir: dir,
            root: root.clone(),
            env: vec![
                ("PATH".to_owned(), format!("{w}/bin:/usr/bin:/bin")),
                ("HOME".to_owned(), format!("{w}/home")),
                ("DATG_CMD".to_owned(), format!("/bin/sh {w}/datg.sh")),
                (
                    "DASHBOARD_DB_CMD".to_owned(),
                    format!("/bin/sh {w}/dash.sh"),
                ),
                (
                    "ARCHITECT_MCP_CMD".to_owned(),
                    format!("/bin/sh {w}/mcp.sh"),
                ),
            ],
        };
        for (rel, text) in files {
            wd.write(rel, &text);
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            root.join("bin/tmux"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        // #12290: the first exec of a new file can wait on the macOS executable
        // scan; take that wait here, outside hydrate's 5 s tmux bound.
        let _ = std::process::Command::new(root.join("bin/tmux"))
            .arg("warm")
            .output();
        wd
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, text).expect("write");
    }

    fn set_env(&mut self, key: &str, value: Option<&str>) {
        self.env.retain(|(k, _)| k != key);
        if let Some(v) = value {
            self.env.push((key.to_owned(), v.to_owned()));
        }
    }

    fn run_in(
        &self,
        args: &[&str],
        checkout: Option<&Path>,
    ) -> trusty_architect::spec_drift::Outcome {
        let clock = FakeClock::new(NOW);
        let lookup = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        let deps = Deps {
            clock: &clock,
            env: &lookup,
            environ: &self.env,
            checkout,
            datg: Vec::new(),
            dashboard: Vec::new(),
        };
        let argv: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        run(&argv, &deps)
    }

    fn run(&self, args: &[&str]) -> trusty_architect::spec_drift::Outcome {
        self.run_in(args, Some(&self.root))
    }
}

/// Why: a PM whose acts could not be read must not read as "no change" (#12290).
/// What: datg `acts` exits 5 for the PM and the Architect; both are flagged.
/// Test: this test.
#[test]
fn hydrate_shows_a_failed_acts_read() {
    let wd = World::new();
    wd.write("pa/.trusty-mpm/datg/acts.code", "5\n");
    wd.write("local/il/.trusty-mpm/datg/acts.code", "5\n");
    let out = wd.run(&SINCE);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout
            .contains("\n!! tm-a: acts read failed (exit 5)\n"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("\n- Architect IL: acts read failed (exit 5)\n"),
        "{}",
        out.stdout
    );
}

/// Why: a freshness check that gave no answer must not read as fresh (#12290).
/// What: datg `fresh` exits 7; the PM is flagged.
/// Test: this test.
#[test]
fn hydrate_shows_a_fresh_check_with_no_answer() {
    let wd = World::new();
    wd.write("pa/.trusty-mpm/datg/fresh.code", "7\n");
    let out = wd.run(&SINCE);
    assert!(
        out.stdout
            .contains("\n!! tm-a: IL fresh check failed (datg fresh gave no answer)\n"),
        "{}",
        out.stdout
    );
}

/// Why: a `log.jsonl` that exists but cannot be read must not read as an empty window (#12290).
/// What: the PM's log path is a directory, so the read fails (EISDIR) for any
/// user, root included; the report and `--json` carry the note.
/// Test: this test.
#[test]
fn hydrate_names_an_unreadable_log() {
    let wd = World::new();
    let log = wd.root.join("pa/.trusty-mpm/datg/log.jsonl");
    std::fs::create_dir(&log).expect("mkdir log.jsonl");
    let out = wd.run(&SINCE);
    let want = format!(
        "\n!! tm-a: log.jsonl unreadable ([Errno 21] Is a directory: '{}')\n",
        log.display()
    );
    assert!(out.stdout.contains(&want), "{}", out.stdout);
    let json = wd.run(&["--since", "2026-10-17T05:00Z", "--json"]);
    assert!(
        json.stdout
            .contains("\"note\": \"log.jsonl unreadable ([Errno 21] Is a directory: "),
        "{}",
        json.stdout
    );
}

/// Why: a dashboard read that failed must not read as "no open D/B" (#12290).
/// What: `dashboard-db list items` prints `[]` and exits 4; the header names the exit.
/// Test: this test.
#[test]
fn hydrate_refuses_a_failed_dashboard_read() {
    let wd = World::new();
    wd.write("dash.code", "4\n");
    let out = wd.run(&SINCE);
    assert!(
        out.stdout
            .contains("\n## Open D/B (0)  [dashboard read failed (exit 4)]\n"),
        "{}",
        out.stdout
    );
}

/// Why: a tmux that cannot run must not read as "0 live sessions" (#12290).
/// What: PATH has no tmux; the PM header and `pms_error` name the failure.
/// Test: this test.
#[test]
fn hydrate_names_a_tmux_that_cannot_run() {
    let mut wd = World::new();
    let nobin = format!("{}/nobin", wd.root.display());
    wd.set_env("PATH", Some(&nobin));
    let out = wd.run(&SINCE);
    assert!(
        out.stdout.contains("\n## PM sessions (0 live, 0 changed)  [tmux list-sessions failed (FileNotFoundError)]\n"),
        "{}",
        out.stdout
    );
    let json = wd.run(&["--since", "2026-10-17T05:00Z", "--json"]);
    assert!(
        json.stdout
            .contains("\"pms_error\": \"tmux list-sessions failed (FileNotFoundError)\""),
        "{}",
        json.stdout
    );
}

/// Why: `--since auto` must not silently skip the transcripts when it cannot find them (#12290).
/// What: neither `INSTRUCTIONS_TRANSCRIPTS` nor `HOME` is set: exit 2, nothing on stdout.
/// Test: this test.
#[test]
fn hydrate_auto_without_home_refuses() {
    let mut wd = World::new();
    wd.set_env("HOME", None);
    let out = wd.run(&[]);
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr
            .contains("needs INSTRUCTIONS_TRANSCRIPTS or HOME"),
        "{}",
        out.stderr
    );
}

/// Why: with no checkout the report would read the wrong ILs (#12290).
/// What: no checkout: exit 1, nothing on stdout.
/// Test: this test.
#[test]
fn hydrate_without_a_checkout_refuses() {
    let wd = World::new();
    let out = wd.run_in(&SINCE, None);
    assert_eq!(out.code, 1);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.starts_with("hydrate: no Architect checkout"),
        "{}",
        out.stderr
    );
}

/// Why: an exception the script does not catch stops the run in one line (#12290).
/// What: an Architect act that is not an object: exit 1, the class and text on stderr.
/// Test: this test.
#[test]
fn hydrate_reports_an_uncaught_error_in_one_line() {
    let wd = World::new();
    wd.write("local/il/.trusty-mpm/datg/acts.out", "[1]\n");
    let out = wd.run(&SINCE);
    assert_eq!(out.code, 1);
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        "hydrate: error: AttributeError: 'list' object has no attribute 'get'\n"
    );
}

/// Why: #12290: a reader that cannot start must be named, never read as "nothing new".
/// What: `DATG_CMD`, `DASHBOARD_DB_CMD` and `ARCHITECT_MCP_CMD` name a binary
/// that does not exist: the PM and the Architect IL show `acts read failed
/// (exit 3)`, and the D/B and MCP headers name `FileNotFoundError`; exit 0.
/// Test: this test.
#[test]
fn hydrate_names_readers_that_cannot_start() {
    let mut wd = World::new();
    let missing = format!("{}/no-such-binary", wd.root.display());
    for var in ["DATG_CMD", "DASHBOARD_DB_CMD", "ARCHITECT_MCP_CMD"] {
        wd.set_env(var, Some(&missing));
    }
    let out = wd.run(&SINCE);
    assert_eq!(out.code, 0, "{}", out.stderr);
    for want in [
        "\n!! tm-a: acts read failed (exit 3)\n",
        "\n- Architect IL: acts read failed (exit 3)\n",
        "\n## Open D/B (0)  [dashboard read failed (FileNotFoundError)]\n",
        "\n## Unread MCP: 0  [mcp list failed (FileNotFoundError)]\n",
    ] {
        assert!(out.stdout.contains(want), "{want}: {}", out.stdout);
    }
}

/// Why: #12290: a command variable that does not split must stop the report, not run something else.
/// What: each of the three command variables set to `'a` in turn: one
/// `hydrate: <VAR>: No closing quotation` line, exit 1, nothing on stdout.
/// Test: this test.
#[test]
fn hydrate_refuses_an_unsplittable_command_var() {
    let mut wd = World::new();
    for var in ["DATG_CMD", "DASHBOARD_DB_CMD", "ARCHITECT_MCP_CMD"] {
        let kept = wd
            .env
            .iter()
            .find(|(k, _)| k == var)
            .map(|(_, v)| v.clone());
        wd.set_env(var, Some("'a"));
        let out = wd.run(&SINCE);
        assert_eq!((out.stdout.as_str(), out.code), ("", 1), "{var}");
        assert_eq!(
            out.stderr,
            format!("hydrate: {var}: No closing quotation\n")
        );
        wd.set_env(var, kept.as_deref());
    }
}
