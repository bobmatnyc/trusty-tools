//! #13749: `init` lifts the PM guard only on the owner's opt-in (ruling Dca A: default off).
//!
//! The opt-in is `--guard-lift` or `ARCHITECT_GUARD_LIFT=1`, as in the bundled
//! `init.sh` at e67be70476. Without it `init` neither adds nor changes
//! `env.TRUSTY_MPM_PM_UNRESTRICTED`, and `doctor` reports the lift as an INFO
//! line whose state never changes its exit code.

use std::path::PathBuf;

use trusty_architect::bootstrap::{Deps, doctor, init};

// #12630: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;

const SETTINGS: &str = ".claude/settings.json";
const KEY: &str = "TRUSTY_MPM_PM_UNRESTRICTED";
const LIFTED: &str = "INFO     guard lift: lifted (owner choice; scripts/init.sh --guard-lift)\n";
const OFF: &str = "INFO     guard lift: off\n";

/// Extra environment variables for one case, as `(name, value)` pairs.
type Env<'a> = &'a [(&'a str, &'a str)];

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    /// A checkout with the templates `init` copies and no tmux or datg on `PATH`.
    fn new(extra_env: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let w = root.to_string_lossy().into_owned();
        let mut env = vec![
            ("PATH".to_owned(), format!("{w}/bin")),
            ("HOME".to_owned(), format!("{w}/home")),
            ("DATG_CMD".to_owned(), "/usr/bin/true".to_owned()),
        ];
        env.extend(
            extra_env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        let wd = World {
            _dir: dir,
            root,
            env,
        };
        std::fs::create_dir_all(wd.root.join("bin")).expect("mkdir bin");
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

    fn settings(&self) -> String {
        std::fs::read_to_string(self.root.join(SETTINGS)).expect("settings")
    }

    fn init(&self, args: &[&str]) -> trusty_architect::spec_drift::Outcome {
        let lookup = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        init::run(&args, &self.deps(&lookup))
    }

    fn doctor(&self) -> trusty_architect::spec_drift::Outcome {
        let lookup = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        doctor::run(&["--no-host".to_owned()], &self.deps(&lookup))
    }

    fn deps<'a>(&'a self, lookup: &'a dyn Fn(&str) -> Option<String>) -> Deps<'a> {
        Deps {
            env: lookup,
            environ: &self.env,
            checkout: Some(&self.root),
            datg: Vec::new(),
        }
    }
}

/// The settings file the port wrote for a fresh checkout before #13749 (lifted by default).
fn lifted_fresh(root: &str) -> String {
    format!(
        "{{\n  \"env\": {{\n    \"{KEY}\": \"1\"\n  }},\n  \"statusLine\": {{\n    \"type\": \"command\",\n    \"command\": \"{root}/scripts/statusline-tee.sh\",\n    \"padding\": 0\n  }}\n}}\n"
    )
}

/// Why: Dca A, the lift is the owner's choice and never the default (#13749).
/// What: a fresh `init` with no opt-in, and with `ARCHITECT_GUARD_LIFT` set to
/// anything but exactly `1` (empty, `0`, `true`, `yes`), writes the statusLine
/// only: no `env`, no key; doctor says off. An opt-in read as "any non-empty
/// value" fails on `0`, `true` and `yes`.
/// Test: this test.
#[test]
fn init_without_the_opt_in_writes_no_guard_lift() {
    for env in [
        &[][..],
        &[("ARCHITECT_GUARD_LIFT", "")][..],
        &[("ARCHITECT_GUARD_LIFT", "0")][..],
        &[("ARCHITECT_GUARD_LIFT", "true")][..],
        &[("ARCHITECT_GUARD_LIFT", "yes")][..],
    ] {
        let wd = World::new(env);
        let out = wd.init(&[]);
        assert_eq!(out.code, 0, "{env:?}: {}", out.stderr);
        let text = wd.settings();
        assert!(!text.contains(KEY), "{env:?}: {text}");
        assert!(!text.contains("\"env\""), "{env:?}: {text}");
        assert!(
            out.stdout
                .contains("updated  .claude/settings.json (statusLine)\n"),
            "{env:?}: {}",
            out.stdout
        );
        assert!(out.stdout.contains(OFF), "{env:?}: {}", out.stdout);
    }
}

/// Why: the owner's opt-in still lifts the guard as the port did before (#13749).
/// What: `--guard-lift` (first, or after another argument) and
/// `ARCHITECT_GUARD_LIFT=1` each write the settings the port wrote before, with
/// the bundled script's changed-line wording; doctor says lifted.
/// Test: this test.
#[test]
fn init_lifts_the_guard_on_the_opt_in() {
    let runs: [(&[&str], Env); 3] = [
        (&["--guard-lift"], &[]),
        (&["--other", "--guard-lift"], &[]),
        (&[], &[("ARCHITECT_GUARD_LIFT", "1")]),
    ];
    for (args, env) in runs {
        let wd = World::new(env);
        let out = wd.init(args);
        assert_eq!(out.code, 0, "{args:?} {env:?}: {}", out.stderr);
        assert_eq!(wd.settings(), lifted_fresh(&wd.root.to_string_lossy()));
        assert!(
            out.stdout.contains(
                "updated  .claude/settings.json (TRUSTY_MPM_PM_UNRESTRICTED=1 (guard lift, owner's choice), statusLine)\n"
            ),
            "{args:?} {env:?}: {}",
            out.stdout
        );
        assert!(out.stdout.contains(LIFTED), "{}", out.stdout);
        assert!(!out.stdout.contains("settings env."), "{}", out.stdout);
    }
}

/// Why: without the opt-in, init must never undo or rewrite an owner's earlier choice (#13749).
/// What: a key already `"1"`, already `"0"` and already the number `1`, with the
/// statusLine set (file untouched) or absent (file rewritten): the `env` entry is
/// the same value after `init`.
/// Test: this test.
#[test]
fn init_without_the_opt_in_keeps_an_existing_key() {
    for value in ["\"1\"", "\"0\"", "1"] {
        for with_status in [true, false] {
            let wd = World::new(&[]);
            let tee = wd.root.join("scripts/statusline-tee.sh");
            let status = format!(
                "\"statusLine\": {{\"type\": \"command\", \"command\": \"{}\", \"padding\": 0}}, ",
                tee.to_string_lossy()
            );
            let start = format!(
                "{{{}\"env\": {{\"{KEY}\": {value}, \"OTHER\": \"y\"}}}}\n",
                if with_status { status.as_str() } else { "" }
            );
            wd.write(SETTINGS, &start);
            let out = wd.init(&[]);
            assert_eq!(out.code, 0, "{start}: {}", out.stderr);
            let after: serde_json::Value = serde_json::from_str(&wd.settings()).expect("json");
            let want: serde_json::Value = serde_json::from_str(value).expect("value");
            assert_eq!(after["env"][KEY], want, "{start} -> {}", wd.settings());
            assert_eq!(after["env"]["OTHER"], "y");
            if with_status {
                assert_eq!(
                    wd.settings(),
                    start,
                    "a file with nothing to add is not rewritten"
                );
                assert!(
                    out.stdout.contains("kept     .claude/settings.json\n"),
                    "{}",
                    out.stdout
                );
            }
            let info = if value == "\"1\"" { LIFTED } else { OFF };
            assert!(out.stdout.contains(info), "{start}: {}", out.stdout);
        }
    }
}

/// Why: the lift is the owner's choice, so doctor reports it and never fails on it (#13749).
/// What: a complete checkout passes `doctor --no-host` (exit 0) with the key
/// `"1"`, with it `"0"` and with no `env`; the report has the INFO line after the
/// statusLine check and no `settings env.` check.
/// Test: this test.
#[test]
fn doctor_reports_the_guard_lift_as_info() {
    let tee = "\"statusLine\": {\"type\": \"command\", \"command\": \"x/statusline-tee.sh\"}";
    let cases = [
        (format!("{{{tee}, \"env\": {{\"{KEY}\": \"1\"}}}}"), LIFTED),
        (format!("{{{tee}, \"env\": {{\"{KEY}\": \"0\"}}}}"), OFF),
        (format!("{{{tee}}}"), OFF),
    ];
    for (settings, info) in cases {
        let wd = World::new(&[]);
        for f in [
            "local/goals.md",
            "local/user.md",
            "local/improvements/ledger.jsonl",
            "local/improvements/rules.jsonl",
            "local/usage/ledger.jsonl",
            "local/.gitignore",
            "owner/README.md",
            "ARCHITECT.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".claude/agents/architect.md",
            ".claude/agents/improvement-curator.md",
            ".claude/agents/token-optimizer.md",
            ".claude/skills/architect-improvements/SKILL.md",
            ".claude/skills/architect/references/architect-token-optimizer.md",
        ] {
            wd.write(f, "x\n");
        }
        wd.write(SETTINGS, &settings);
        let out = wd.doctor();
        assert_eq!(out.code, 0, "{settings}: {}", out.stdout);
        assert!(
            out.stdout.contains(&format!(
                "OK       settings statusLine -> statusline-tee.sh\n{info}"
            )),
            "{settings}: {}",
            out.stdout
        );
        assert!(!out.stdout.contains("settings env."), "{}", out.stdout);
        assert!(!out.stdout.contains("FAIL"), "{}", out.stdout);
    }
}

/// Why: init takes two flags in any order and ignores other arguments, so
/// `--start` starts wherever it stands (#13749, departure in `crate::bootstrap`).
/// What: with tmux and poller stand-ins, `init <unknown> --start` starts without
/// lifting; `init --guard-lift --start` and `init --start --guard-lift` both lift
/// and start; exit 0 each. An init that honours `--start` only as the first
/// argument fails the first two.
/// Test: this test.
#[test]
fn init_starts_after_the_guard_lift_flag() {
    let runs: [(&[&str], bool); 3] = [
        (&["--other", "--start"], false),
        (&["--guard-lift", "--start"], true),
        (&["--start", "--guard-lift"], true),
    ];
    for (args, lifts) in runs {
        let wd = World::new(&[]);
        for (rel, text) in [
            (
                "bin/tmux",
                "#!/bin/sh\n[ \"$1\" = has-session ] && exit 0\nexit 1\n",
            ),
            (
                "scripts/start-fleet-poll.sh",
                "#!/bin/sh\necho poll-started\nexit 0\n",
            ),
        ] {
            let p = wd.root.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            exec_stub::write_executable(&p, text).expect("write stub");
        }
        let out = wd.init(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.stderr);
        assert!(
            out.stdout.contains("poll-started\n"),
            "{args:?} did not start: {}",
            out.stdout
        );
        let text = wd.settings();
        if lifts {
            assert_eq!(text, lifted_fresh(&wd.root.to_string_lossy()), "{args:?}");
            assert!(out.stdout.contains(LIFTED), "{args:?}: {}", out.stdout);
        } else {
            assert!(!text.contains(KEY), "{args:?}: {text}");
            assert!(out.stdout.contains(OFF), "{args:?}: {}", out.stdout);
        }
    }
}
