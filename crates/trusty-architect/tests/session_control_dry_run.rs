//! #12289 AC1 (W3a-2): the control verbs stay dry until the Architect clears
//! a live sender and fleet control.
//!
//! With `DryRunSender` and `DryRunFleet` each verb runs its gates, makes only
//! reads, writes no brief, takes no lock, kills nothing, and prints the keys
//! it would send. The fakes here record; none starts a process.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use trusty_architect::Clock;
use trusty_architect::session::control::{ControlDeps, config_owner, relaunch_owner, run};
use trusty_architect::session::host::Host;
use trusty_architect::session::{DryRunFleet, DryRunSender, SessionError, SessionTmux};

const RULE: &str = "────────────────────────────────────────";

/// An idle Claude pane and a two-session server; every read is recorded.
struct Reads {
    seen: RefCell<Vec<String>>,
    list: &'static str,
}

impl SessionTmux for Reads {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        self.seen.borrow_mut().push(args.join(" "));
        let out = if args.contains(&"list-sessions") {
            self.list.to_owned()
        } else if args.contains(&"#{pane_current_command}") {
            "claude\n".to_owned()
        } else {
            format!("Done.\n{RULE}\n❯ \n{RULE}\n  ? for shortcuts\n")
        };
        Ok((0, out.into_bytes()))
    }
}

/// A fresh ledger with a SESSION block; every call is recorded.
#[derive(Default)]
struct Calls(RefCell<Vec<String>>);

impl Host for Calls {
    fn pid(&self) -> u32 {
        1
    }
    fn alive(&self, _pid: &str) -> bool {
        false
    }
    fn python(&self, script: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
        let name = script.file_name().unwrap().to_string_lossy();
        self.0
            .borrow_mut()
            .push(format!("py {name} {}", args.join(" ")));
        Ok((0, "Resume text".to_owned(), String::new()))
    }
    fn datg(&self, args: &[&str]) -> (i32, String) {
        self.0.borrow_mut().push(format!("datg {}", args.join(" ")));
        (0, "IL DIGEST\nSESSION\n  task: t\n".to_owned())
    }
    fn architect_idle(&self) -> i32 {
        0
    }
    fn turn_active(&self, _capture: &str) -> i32 {
        10
    }
    fn ps_pri(&self, _pid: &str) -> String {
        String::new()
    }
    fn pgrep_first(&self, _pattern: &str) -> String {
        String::new()
    }
    fn uid(&self) -> u32 {
        501
    }
}

struct Still;

impl Clock for Still {
    fn now_unix(&self) -> f64 {
        1_791_694_800.0
    }

    fn sleep(&self, _: Duration) {
        panic!("a dry run stops before any wait");
    }
}

type Ran = (String, String, i32, Vec<String>, Vec<String>);

fn dry(argv: &[&str], root: &Path, list: &'static str) -> Ran {
    dry_owner(argv, root, list, &|| Ok("Synth".to_owned()))
}

/// [`dry`] with the owner lookup `owner`.
fn dry_owner(
    argv: &[&str],
    root: &Path,
    list: &'static str,
    owner: &dyn Fn() -> Result<String, String>,
) -> Ran {
    let reads = Reads {
        seen: RefCell::default(),
        list,
    };
    let host = Calls::default();
    let vars = [("TMUX_SOCKET", "/tmp/dry-fixture.sock")];
    let env = |k: &str| {
        vars.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    };
    let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    let out = run(
        &argv,
        &ControlDeps {
            tmux: &reads,
            sender: &DryRunSender,
            fleet: &DryRunFleet,
            host: &host,
            clock: &Still,
            env: &env,
            checkout: Some(root),
            owner,
        },
    );
    let seen = reads.seen.borrow().clone();
    let calls = host.0.borrow().clone();
    (out.stdout, out.stderr, out.code, seen, calls)
}

/// Why: AC1: `session-relaunch` never types `/exit` from the binary.
/// What: an idle pane passes the input gate; the verb reads the pane's
/// command and box only, prints the keys it would send, writes no brief
/// (`--il`), and exits 1.
/// Test: this test.
#[test]
fn relaunch_dry_run_stops_before_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("proj/.trusty-mpm/datg")).unwrap();
    std::fs::write(root.join("proj/.trusty-mpm/datg/state.json"), "{}").unwrap();
    let il = root.join("proj").to_string_lossy().into_owned();
    let (out, err, code, seen, calls) =
        dry(&["session-relaunch", "--il", &il, "tm-x-01"], root, "");
    assert_eq!(
        (out.as_str(), code),
        ("tm-x-01 SKIP dry run: no keys sent\n", 1)
    );
    assert!(err.contains("relaunch_brief.py sync "), "{err}");
    assert!(
        err.contains("would send: tmux send-keys -t =tm-x-01: -l /exit\n"),
        "{err}"
    );
    assert!(
        err.contains("would send: tmux send-keys -t =tm-x-01: -l [Synth Architect HH:MMZ] Architect answer: Resume text\n"),
        "{err}"
    );
    assert_eq!(
        seen,
        [
            "display -p -t =tm-x-01: #{pane_current_command}",
            "-S /tmp/dry-fixture.sock capture-pane -t =tm-x-01: -p -e",
        ]
    );
    assert_eq!(calls.len(), 1, "render only, no sync: {calls:?}");
    assert!(calls[0].starts_with("py relaunch_brief.py render datg "));
    assert!(!root.join("local/briefs").exists());
}

/// Why: AC1: `fleet-restart` never kills the server from the binary, and
/// the unlisted-session guard still refuses first.
/// What: a server holding an unlisted session is refused (logged, exit 1);
/// with every session listed the verb reads `list-sessions` once, prints
/// what it would run, logs no `start` line, and exits 1.
/// Test: this test.
#[test]
fn fleet_dry_run_stops_before_the_kill() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, _, code, seen, _) = dry(&["fleet-restart", "tm-a"], root, "tm-a\ntm-b\n");
    assert_eq!(code, 1);
    assert_eq!(seen.len(), 1);
    let log = std::fs::read_to_string(root.join("inbox/restart.log")).unwrap();
    assert!(
        log.contains("REFUSED: live sessions not in the list: tm-b"),
        "{log}"
    );
    let (out, err, code, seen, calls) =
        dry(&["fleet-restart", "tm-a", "tm-b"], root, "tm-a\ntm-b\n");
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "fleet-restart SKIP dry run: no server killed, no session resumed\n"
    );
    assert!(
        err.starts_with("would run: tmux -S /tmp/dry-fixture.sock kill-server\n"),
        "{err}"
    );
    assert_eq!(
        seen,
        ["-S /tmp/dry-fixture.sock list-sessions -F #{session_name}"]
    );
    assert!(calls.is_empty(), "{calls:?}");
    let log = std::fs::read_to_string(root.join("inbox/restart.log")).unwrap();
    assert!(!log.contains("start;"), "{log}");
}

/// Why: AC1: `self-clear --live` from the binary takes no lock, sets no
/// wake-suppress marker, and sends nothing.
/// What: a fresh ledger passes the gate; the verb makes no tmux read,
/// prints the four keys it would send, and exits 1 with no lock left.
/// Test: this test.
#[test]
fn self_clear_dry_run_takes_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("inbox")).unwrap();
    let (out, err, code, seen, calls) = dry(&["self-clear", "--live"], root, "");
    assert_eq!(
        (out.as_str(), code),
        ("tm-architect SKIP dry run: no keys sent\n", 1)
    );
    assert!(
        err.starts_with("would send: tmux send-keys -t =tm-architect: -l /clear\n"),
        "{err}"
    );
    assert!(seen.is_empty(), "{seen:?}");
    assert_eq!(calls.len(), 2, "fresh then digest: {calls:?}");
    assert!(!root.join("inbox/self-clear.lock").exists());
    assert!(!root.join("inbox/wake-suppress").exists());
}

/// Why: #12433 (bundled #10571 S2): `session-relaunch.sh --il` reads
/// `owner_name` through `architect_config.py owner-name` after the brief and
/// before `/exit`, and drops the name when none is set.
/// What: a config that does not load logs the loader's error and
/// `IL-CONFIG local/architect.json`, reads no pane and exits 1; no
/// `owner_name` gives `[Architect HH:MMZ]`, a name `[<name> Architect HH:MMZ]`.
/// `config_owner` (ctx-cycle) still refuses an unset name. `fleet-restart`,
/// `self-clear` and a relaunch without `--il` never ask for the owner.
/// Test: this test.
#[test]
fn relaunch_il_reads_the_owner_like_the_bundled_script() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("proj/.trusty-mpm/datg")).unwrap();
    std::fs::write(root.join("proj/.trusty-mpm/datg/state.json"), "{}").unwrap();
    std::fs::create_dir_all(root.join("local")).unwrap();
    let il = root.join("proj").to_string_lossy().into_owned();
    let home = root.to_string_lossy().into_owned();
    let env = |k: &str| (k == "HOME").then(|| home.clone());
    let owner = || relaunch_owner(Some(root), &env);
    let argv = ["session-relaunch", "--il", &il, "tm-x-01"];
    let config = root.join("local/architect.json");
    let log = root.join("inbox/relaunch.log");
    std::fs::write(&config, r#"{"dashboard_port": 0}"#).unwrap();
    let (out, err, code, seen, _) = dry_owner(&argv, root, "", &owner);
    assert_eq!((out.as_str(), code), ("", 1));
    assert!(!err.contains("would send"), "{err}");
    assert!(seen.is_empty(), "no pane read: {seen:?}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.starts_with(&format!(
            "architect_config: {}: dashboard_port: must be",
            config.display()
        )) && logged.ends_with(" tm-x-01 IL-CONFIG local/architect.json\n"),
        "{logged}"
    );
    for (body, mark) in [
        (r#"{"dashboard_port": 7890}"#, "[Architect HH:MMZ]"),
        (r#"{"owner_name": "Synth"}"#, "[Synth Architect HH:MMZ]"),
    ] {
        std::fs::write(&config, body).unwrap();
        let (_, err, code, _, _) = dry_owner(&argv, root, "", &owner);
        assert_eq!(code, 1, "{body}");
        let want = format!("-l {mark} Architect answer: Resume text\n");
        assert!(err.contains(&want), "{body}: {err}");
    }
    std::fs::write(&config, r#"{"dashboard_port": 7890}"#).unwrap();
    let unset = config_owner(Some(root), &env).expect_err("ctx-cycle needs a name");
    assert!(unset.contains("owner_name is unset"), "{unset}");
    let never = || -> Result<String, String> { panic!("only --il reads the owner") };
    std::fs::remove_file(&config).unwrap();
    for argv in [
        &["fleet-restart", "tm-a"][..],
        &["self-clear", "--live"],
        &["session-relaunch", "tm-x-01"],
    ] {
        // A lookup here panics; reaching the end is the assertion.
        let _ = dry_owner(argv, root, "tm-a\n", &never);
    }
}
