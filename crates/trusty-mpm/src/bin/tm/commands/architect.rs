//! `tm architect <verb>`: the Architect's deterministic commands (#9822).
//!
//! Why: the Architect's poller and skills ran five Python scripts; #9171 A4
//! swaps them for this binary with the same arguments, stdout and exit codes.
//! What: [`run`] resolves the Architect directory (`ARCHITECT_PROJECT_DIR`,
//! else the current directory; for `quiet`, else the recorded Architect,
//! #10861), the home directory and the tmux server
//! (`TMUX_SOCKET`), calls `trusty_architect::verbs`, prints the verb's stdout
//! as-is, and on an error prints `tm architect: <reason>` to stderr and
//! returns the exit code: 2 for a bad argument, 1 for input it cannot read,
//! a tmux it cannot reach, or state it cannot parse. #9167: `poll` records
//! each wake it submits on the trusty-events bus
//! (`super::architect_messages`).
//! Test: `cli_parses_architect_verbs`; the binary in
//! `tests/tm_architect_verbs.rs`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use trusty_architect::SystemTmux;
use trusty_architect::verbs::{self, InputTarget, Output, PollArgs, ServeArgs, VerbError};

use crate::cli::ArchitectAction;

/// Runs [`run_any`] and exits the process with its code; `main`'s dispatch arm.
pub(crate) async fn exit_any(action: Option<ArchitectAction>) -> ! {
    std::process::exit(run_any(action).await)
}

/// `tm architect [verb]`: no verb is `up` plus attach (#11364); returns the exit code.
pub(crate) async fn run_any(action: Option<ArchitectAction>) -> i32 {
    match action {
        None => super::architect_up::up(crate::cli::UpArgs::default()).await,
        Some(ArchitectAction::Up(args)) => super::architect_up::up(args).await,
        Some(ArchitectAction::Attach) => super::architect_up::attach(),
        // #11773: the read-only drift report.
        Some(ArchitectAction::Drift { json, dir }) => super::architect_drift::run(json, dir),
        // #11368: put the previous release's kept copy back.
        Some(ArchitectAction::Restore { version, dir }) => {
            super::architect_restore::run(version.as_deref(), dir.as_deref())
        }
        Some(ArchitectAction::Restart {
            wait,
            dir,
            no_checkpoint,
        }) => {
            // See G0b architect restart
            let gate = super::fleet::restart::Gate {
                request: !no_checkpoint,
            };
            super::architect_up::restart(wait, dir, gate).await
        }
        // #9171: the scheduler binary resolved through `require()`.
        Some(ArchitectAction::Sched { args }) => super::architect_sched::run(&args),
        Some(other) => run(other),
    }
}

/// Runs `action` against this process's environment; returns the exit code.
pub(crate) fn run(action: ArchitectAction) -> i32 {
    // #10063: the dashboard verbs keep the store's exit classes (1, 2, 3).
    if let ArchitectAction::Dashboard(args) = action {
        return super::architect_dashboard::run(args);
    }
    let get = |name: &str| std::env::var(name).ok();
    let out = execute(action, &get, &mut io::stdin().lock());
    let mut stdout = io::stdout().lock();
    if let Err(e) = stdout
        .write_all(out.stdout.as_bytes())
        .and_then(|()| stdout.flush())
    {
        eprintln!("tm architect: cannot write stdout: {e}");
        return 1;
    }
    match out.error {
        None => 0,
        Some(e) => {
            eprintln!("tm architect: {e}");
            e.exit_code()
        }
    }
}

/// The verb's stdout and error; see the module doc.
fn execute(
    action: ArchitectAction,
    get: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn Read,
) -> Output {
    let result = match action {
        ArchitectAction::Poll {
            once,
            interval,
            dry_run,
            shadow,
        } => config(get).and_then(|config| {
            let interval = poll_interval(interval, &config.root, get)?;
            let args = PollArgs {
                once,
                interval,
                dry_run,
                shadow,
            };
            // #9167: each submitted wake becomes a `poll_wake` message event.
            let messages = super::architect_messages::poll_sink(&config.poll_session);
            verbs::poll(&args, &config, messages.as_ref()).map(|()| String::new())
        }),
        // #9779: the same cycle and wake sink as `poll`, run on events.
        ArchitectAction::Serve { shadow, once } => config(get).and_then(|config| {
            let messages = super::architect_messages::poll_sink(&config.poll_session);
            let args = ServeArgs { shadow, once };
            verbs::serve(&args, &config, messages.as_ref()).map(|()| String::new())
        }),
        ArchitectAction::Classify { file } => {
            read_capture(file.as_deref(), stdin).and_then(|bytes| verbs::classify(&bytes))
        }
        ArchitectAction::InputState { targets } => return input_state(&targets, get),
        ArchitectAction::Quiet { file } => {
            let path = match file {
                Some(file) => Ok(file),
                // #10861: the Architect's list, never `<cwd>/local/...`.
                None => architect_config(get).map(|c| c.quiet_sessions),
            };
            path.and_then(|p| verbs::quiet(&p))
        }
        ArchitectAction::SelfCtx { dir } => {
            let dir = match dir {
                Some(dir) => Ok(dir),
                None => config(get).map(|c| c.self_ctx_dir),
            };
            dir.and_then(|d| verbs::self_ctx(&d))
        }
        ArchitectAction::Dashboard(_)
        | ArchitectAction::Up(_)
        | ArchitectAction::Attach
        | ArchitectAction::Drift { .. }
        | ArchitectAction::Restore { .. }
        | ArchitectAction::Restart { .. }
        | ArchitectAction::Sched { .. } => Err(VerbError::Usage(
            "dashboard, up, attach, drift, restore, restart and sched run through `run_any`, \
             never `execute`"
                .to_owned(),
        )),
    };
    match result {
        Ok(stdout) => Output {
            stdout,
            error: None,
        },
        Err(e) => Output {
            stdout: String::new(),
            error: Some(e),
        },
    }
}

/// The poller configuration for the Architect this process serves.
fn config(
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<trusty_architect::poller::Config, VerbError> {
    let cwd = std::env::current_dir()
        .map_err(|e| VerbError::Failed(format!("cannot read the current directory: {e}")))?;
    let home = home_dir()?;
    let root = verbs::project_root(get, &cwd);
    verbs::poll_config(&root, &home, get)
}

/// The poller configuration rooted at the Architect directory, whatever the
/// current directory is.
///
/// Why: #10861 — `tm architect quiet` run outside the Architect directory
/// read `<cwd>/local/quiet-sessions.txt`, a file the pollers never read.
/// What: the root is `ARCHITECT_PROJECT_DIR` when set and not empty, else the
/// Architect `tm fleet init` recorded, else `~/trusty-mpm-projects/architect`
/// (`fleet::resolve_dir`). More than one recorded Architect is a usage error.
/// Test: `quiet_reads_the_architect_list_from_any_cwd`,
/// `quiet_missing_list_names_the_architect_path_not_the_cwd`.
fn architect_config(
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<trusty_architect::poller::Config, VerbError> {
    let home = home_dir()?;
    let root = match get("ARCHITECT_PROJECT_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        // #10861: the fleet config's Architect, not the cwd.
        None => super::fleet::resolve_dir(None, &home).map_err(|e| {
            VerbError::Usage(format!(
                "{e:#}; or set ARCHITECT_PROJECT_DIR, or pass --file"
            ))
        })?,
    };
    verbs::poll_config(&root, &home, get)
}

/// `--interval` as typed, else the cadence in `local/architect.json`.
///
/// Why: #11369 — a clap default of 60 disagreed with the seeded scripts.
/// Test: `the_poll_start_paths_agree_on_the_interval`.
fn poll_interval(
    explicit: Option<String>,
    root: &Path,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<String, VerbError> {
    explicit.map_or_else(|| verbs::configured_interval(root, get), Ok)
}

/// The home directory, or the verb error a caller reports.
fn home_dir() -> Result<PathBuf, VerbError> {
    dirs::home_dir().ok_or_else(|| VerbError::Failed("cannot find the home directory".to_owned()))
}

/// `input-state.py <targets>`: every target is checked before any capture.
fn input_state(targets: &[String], get: &dyn Fn(&str) -> Option<String>) -> Output {
    let parsed: Result<Vec<InputTarget>, VerbError> =
        targets.iter().map(|t| InputTarget::parse(t)).collect();
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(e) => {
            return Output {
                stdout: String::new(),
                error: Some(e),
            };
        }
    };
    // `input-state.py` reads TMUX_SOCKET the same way: empty means the default.
    let tmux = get("TMUX_SOCKET")
        .filter(|s| !s.is_empty())
        .map_or_else(SystemTmux::new, SystemTmux::with_socket);
    verbs::input_state(&tmux, &parsed)
}

/// The capture bytes from `file`, or from `stdin` when it is absent or `-`.
fn read_capture(file: Option<&Path>, stdin: &mut dyn Read) -> Result<Vec<u8>, VerbError> {
    let mut bytes = Vec::new();
    match file {
        None => stdin.read_to_end(&mut bytes).map(drop),
        Some(path) if path == Path::new("-") => stdin.read_to_end(&mut bytes).map(drop),
        Some(path) => std::fs::read(path).map(|b| bytes = b),
    }
    .map_err(|e| {
        let from = file.map_or_else(|| PathBuf::from("stdin"), Path::to_path_buf);
        VerbError::Failed(format!("cannot read {}: {e}", from.display()))
    })?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command};

    fn parse(args: &[&str]) -> ArchitectAction {
        let mut argv = vec!["tm", "architect"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).map(|c| c.command) {
            Ok(Some(Command::Architect {
                action: Some(action),
            })) => action,
            other => panic!("expected tm architect, got {other:?}"),
        }
    }

    /// Each verb takes its script's arguments; argparse's refusals are
    /// clap's exit-2 refusals.
    #[test]
    fn cli_parses_architect_verbs() {
        assert!(matches!(
            parse(&["poll"]),
            ArchitectAction::Poll {
                once: false,
                interval: None,
                dry_run: false,
                shadow: false
            }
        ));
        assert!(matches!(
            parse(&["poll", "--shadow"]),
            ArchitectAction::Poll {
                shadow: true,
                dry_run: false,
                ..
            }
        ));
        assert!(matches!(
            parse(&["poll", "--once", "--interval", "30", "--dry-run"]),
            ArchitectAction::Poll { once: true, ref interval, dry_run: true, .. } if interval.as_deref() == Some("30")
        ));
        assert!(matches!(
            parse(&["serve"]),
            ArchitectAction::Serve {
                shadow: false,
                once: false
            }
        ));
        assert!(matches!(
            parse(&["serve", "--shadow", "--once"]),
            ArchitectAction::Serve {
                shadow: true,
                once: true
            }
        ));
        assert!(matches!(
            parse(&["poll", "--interval=45"]),
            ArchitectAction::Poll { ref interval, .. } if interval.as_deref() == Some("45")
        ));
        assert!(matches!(
            parse(&["input-state", "%1", "=tm-a:"]),
            ArchitectAction::InputState { ref targets } if targets == &["%1", "=tm-a:"]
        ));
        assert!(matches!(
            parse(&["classify", "-"]),
            ArchitectAction::Classify { file: Some(_) }
        ));
        assert!(matches!(
            parse(&["quiet"]),
            ArchitectAction::Quiet { file: None }
        ));
        assert!(matches!(
            parse(&["self-ctx", "/d"]),
            ArchitectAction::SelfCtx { dir: Some(_) }
        ));
        for bad in [
            &["architect", "poll", "--bogus"][..],
            &["architect", "poll", "--interval"],
            &["architect", "poll", "--once", "extra"],
            &["architect", "input-state"],
        ] {
            let mut argv = vec!["tm"];
            argv.extend_from_slice(bad);
            let err = Cli::try_parse_from(argv).expect_err("refused");
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
    }

    /// #10063: every `dashboard` verb parses with the prototype's
    /// arguments; a missing argument is clap's exit-2 refusal.
    /// #12406: `up --replace-edited` parses, and refuses beside `--strict`.
    #[test]
    fn cli_parses_up_replace_edited_12406() {
        let ArchitectAction::Up(args) = parse(&["up", "--replace-edited", "--dry-run"]) else {
            panic!("expected up");
        };
        assert!(args.replace_edited && args.dry_run && !args.strict);
        let ArchitectAction::Up(args) = parse(&["up"]) else {
            panic!("expected up");
        };
        assert!(!args.replace_edited);
        let argv = ["tm", "architect", "up", "--replace-edited", "--strict"];
        assert!(Cli::try_parse_from(argv).is_err());
    }

    #[test]
    fn cli_parses_architect_dashboard_verbs() {
        let ok: &[&[&str]] = &[
            &["dashboard", "get", "items", "D01"],
            &["dashboard", "list", "items", "--status", "open"],
            &[
                "dashboard",
                "set",
                "items",
                "D01",
                "--json",
                "{}",
                "--if-version",
                "0",
            ],
            &["dashboard", "update", "items", "D01", "--json", "-"],
            &["dashboard", "delete", "items", "D01", "--if-version", "2"],
            &["dashboard", "batch", "ops.json"],
            &[
                "dashboard",
                "pruned",
                "--id",
                "D01",
                "--collection",
                "items",
            ],
            &["dashboard", "validate", "--schemas", "/s"],
            &["dashboard", "fsck"],
            &["dashboard", "tally", "--json"],
            &["dashboard", "footer", "--tailnet", "https://t/"],
            &["dashboard", "ids", "D"],
            &[
                "dashboard",
                "--root",
                "/r",
                "--format",
                "jsonl",
                "--actor",
                "a",
                "fsck",
            ],
        ];
        for args in ok {
            let mut argv = vec!["tm", "architect"];
            argv.extend_from_slice(args);
            assert!(Cli::try_parse_from(&argv).is_ok(), "{args:?}");
        }
        for bad in [
            &["dashboard", "get", "items"][..],
            &["dashboard", "set", "items", "D01"],
        ] {
            let mut argv = vec!["tm", "architect"];
            argv.extend_from_slice(bad);
            let err = Cli::try_parse_from(argv).expect_err("refused");
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
    }

    #[test]
    fn classify_reads_stdin_and_fails_closed_on_an_empty_capture() {
        let get = |_: &str| None;
        let out = execute(
            ArchitectAction::Classify { file: None },
            &get,
            &mut &b""[..],
        );
        assert_eq!(out.stdout, "");
        assert_eq!(out.error.map(|e| e.exit_code()), Some(1));
        let out = execute(
            ArchitectAction::Classify {
                file: Some(PathBuf::from("/nonexistent/capture.ansi")),
            },
            &get,
            &mut &b""[..],
        );
        assert_eq!(out.error.map(|e| e.exit_code()), Some(1));
    }

    /// The interval `fleet-poll.py` resolves for an Architect `root`, read
    /// through the shipped `architect_config.py` with no environment.
    fn python_interval(root: &Path) -> String {
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/assets/architect/scripts");
        let code = "import importlib.util, sys\n\
            spec = importlib.util.spec_from_file_location('ac', sys.argv[1])\n\
            m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)\n\
            print(m.load(root=sys.argv[2], environ={}).poll_interval_s)";
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(code)
            .arg(scripts.join("architect_config.py"))
            .arg(root)
            .output()
            .expect("python3 runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// #11369: `start-fleet-poll.sh` (via `fleet-poll.py`) and `tm architect
    /// poll` read one cadence; this fails when the two start paths disagree.
    #[test]
    fn the_poll_start_paths_agree_on_the_interval() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let none = |_: &str| None;
        let rust = || poll_interval(None, root, &none).expect("interval");
        assert_eq!((rust(), python_interval(root)), ("60".into(), "60".into()));
        std::fs::create_dir_all(root.join("local")).expect("local dir");
        for value in ["600", "45"] {
            std::fs::write(
                root.join("local/architect.json"),
                format!(r#"{{"poll_interval_s": {value}}}"#),
            )
            .expect("write config");
            assert_eq!(rust(), value, "tm architect poll");
            assert_eq!(python_interval(root), value, "fleet-poll.py");
        }
        // `--interval` still overrides the file for one run.
        let explicit = poll_interval(Some("30".into()), root, &none).expect("explicit");
        assert_eq!(explicit, "30");
    }
}
