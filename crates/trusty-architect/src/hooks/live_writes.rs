//! Where the routed hooks write, and the Python they still call (#12599 PR 5
//! Stage 2).
//!
//! Why: the cut-over moves the Architect's PostToolUse, UserPromptSubmit and
//! Stop entries to the router, so the router must write the files the Python
//! entries write, at their paths: `inbox/pending-hook-state.json`,
//! `inbox/pm-escalation.json`, `local/ilio/*`, `local/model-compare/*`, the
//! owner signal in `local/owner-queue/meta/settings`, the reminder ack in the
//! ledger and the dashboard summary item. A test or a parity run still needs
//! the old shadow, so a run that must not touch live files can ask for it.
//! What: [`Writes`] is the mode. The named verbs always write the shadow
//! (`<checkout>/local/shadow/hooks`). The router (no verb) writes live unless
//! `ARCHITECT_HOOKS_WRITES=shadow` ([`router_writes`]); any other value but
//! `live` is a stderr warning and the shadow, so a typo never writes live.
//! [`Effects`] is what the hooks start outside this process, as the Python
//! does: the ledger apply of an IL block (`ilio.apply_block`, run in
//! `python3`, because the dashboard store, the steering log and
//! `last-apply.json` stay in Python by ruling), the detached `model_cases.py
//! run-tick` job, and `dashboard-db.py` for the escalation summary item.
//! [`SystemEffects`] runs them; tests pass a fake.
//! Test: `the_router_writes_live_and_the_verbs_write_the_shadow` (tests/hooks_live_writes.rs),
//! `a_bad_writes_value_keeps_the_shadow_with_a_warning`,
//! `the_system_apply_runs_ilio_apply_block_in_python`,
//! `the_system_tick_starts_run_tick_in_its_own_session`,
//! `every_hook_entry_keeps_its_output_through_its_rule` (tests/hooks_route_parity.rs).

use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::process::{RunFailure, run_bounded_input};
use crate::profiles::{Runner, SystemRunner};

/// The variable that selects the router's write mode.
pub const WRITES_KNOB: &str = "ARCHITECT_HOOKS_WRITES";

/// The interpreter the Python entries run under (`exec python3` in the `.sh` wrappers).
pub const PYTHON: &str = "python3";

/// How long the IL block apply may run: inside the Stop entry's 10 s timeout.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(8);

/// Where a hook writes its own files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writes {
    /// `<checkout>/local/shadow/hooks`; the ledger apply, the model-case tick
    /// and the dashboard sync do nothing.
    Shadow,
    /// The paths the Python entries write.
    Live,
}

/// Why: the mode of the no-verb router (module doc).
/// What: unset, empty or `live` is [`Writes::Live`]; `shadow` is
/// [`Writes::Shadow`]; any other value is [`Writes::Shadow`] plus the warning
/// line for stderr.
/// Test: `a_bad_writes_value_keeps_the_shadow_with_a_warning`.
pub fn router_writes(env: &dyn Fn(&str) -> Option<String>) -> (Writes, Option<String>) {
    match env(WRITES_KNOB).as_deref() {
        None | Some("" | "live") => (Writes::Live, None),
        Some("shadow") => (Writes::Shadow, None),
        Some(v) => (
            Writes::Shadow,
            Some(format!(
                "hooks: {WRITES_KNOB}={v}: use live or shadow; shadow used"
            )),
        ),
    }
}

/// What the live hooks start outside this process.
pub trait Effects: Sync {
    /// `ilio.apply_block(text)` against the checkout's ledger. `Err` is
    /// `str(e)` of what it raised, or why `python3` could not run it. Its
    /// other stderr notes are dropped, as `ilio-stop.sh`'s `2>/dev/null`
    /// drops them.
    ///
    /// # Errors
    /// The apply raised, or `python3` could not run it.
    fn apply_block(&self, checkout: &Path, text: &str) -> Result<(), String>;
    /// `model_cases._spawn()`: the detached `model_cases.py run-tick`, its
    /// stdout and stderr appended to `log`.
    ///
    /// # Errors
    /// The child could not be started.
    fn spawn_tick(&self, checkout: &Path, log: File) -> io::Result<()>;
    /// The runner `dashboard-db.py` goes through (`pm_cursor._run_db`).
    fn runner(&self) -> &dyn Runner;
}

/// The apply the Python Stop hook makes in process, as one `python3 -c` run:
/// `str(e)` on stdout and exit 1 when it raises.
// #12599: the dashboard store, steering log and last-apply.json stay in Python (il/ilio/apply.rs).
const APPLY_PY: &str = "import sys\nsys.path.insert(0, sys.argv[1])\ntry:\n    import ilio\n    ilio.apply_block(sys.stdin.read())\nexcept Exception as e:\n    sys.stdout.write(str(e))\n    sys.exit(1)\n";

/// The real [`Effects`]: `python3` from `PATH`, as the `.sh` wrappers find it.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEffects;

impl Effects for SystemEffects {
    fn apply_block(&self, checkout: &Path, text: &str) -> Result<(), String> {
        let mut cmd = Command::new(PYTHON);
        cmd.arg("-c").arg(APPLY_PY).arg(checkout.join("scripts"));
        match run_bounded_input(cmd, Some(text.as_bytes().to_vec()), APPLY_TIMEOUT) {
            Ok(f) if f.status.success() => Ok(()),
            Ok(f) if f.status.code() == Some(1) => {
                Err(String::from_utf8_lossy(&f.stdout).into_owned())
            }
            Ok(f) => Err(format!(
                "{PYTHON} {}: {}",
                f.status,
                String::from_utf8_lossy(&f.stderr).trim_end()
            )),
            Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => Err(format!("{PYTHON}: {e}")),
            Err(RunFailure::Timeout) => {
                Err(format!("timed out after {} s", APPLY_TIMEOUT.as_secs()))
            }
        }
    }

    fn spawn_tick(&self, checkout: &Path, log: File) -> io::Result<()> {
        use std::os::unix::process::CommandExt;
        let script = checkout.join("scripts").join("model_cases.py");
        let mut cmd = Command::new(PYTHON);
        cmd.arg(script)
            .arg("run-tick")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        // SAFETY: setsid is async-signal-safe and touches no parent memory
        // (`start_new_session=True`, as poller/steps/usage.rs does).
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // Not waited on, as the Python Popen is not; the child is reparented
        // when this process exits.
        cmd.spawn().map(drop)
    }

    fn runner(&self) -> &dyn Runner {
        &SystemRunner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_writes_value_keeps_the_shadow_with_a_warning() {
        let with = |v: Option<&'static str>| {
            move |k: &str| (k == WRITES_KNOB).then(|| v.map(str::to_owned)).flatten()
        };
        assert_eq!(router_writes(&with(None)), (Writes::Live, None));
        assert_eq!(router_writes(&with(Some(""))), (Writes::Live, None));
        assert_eq!(router_writes(&with(Some("live"))), (Writes::Live, None));
        assert_eq!(router_writes(&with(Some("shadow"))), (Writes::Shadow, None));
        let (w, warn) = router_writes(&with(Some("Live ")));
        assert_eq!(w, Writes::Shadow);
        assert_eq!(
            warn.as_deref(),
            Some("hooks: ARCHITECT_HOOKS_WRITES=Live : use live or shadow; shadow used")
        );
    }

    /// A checkout whose `scripts/<name>` is `body`.
    fn scripts(name: &str, body: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(d.path().join("scripts")).expect("scripts");
        std::fs::write(d.path().join("scripts").join(name), body).expect("script");
        d
    }

    #[test]
    fn the_system_apply_runs_ilio_apply_block_in_python() {
        let d = scripts(
            "ilio.py",
            "import os\n\ndef apply_block(text):\n    if 'bad' in text:\n        raise ValueError('refused: ' + text)\n    open(os.path.join(os.path.dirname(__file__), 'applied'), 'w').write(text)\n",
        );
        assert_eq!(SystemEffects.apply_block(d.path(), "task: QQQ"), Ok(()));
        let applied = std::fs::read_to_string(d.path().join("scripts/applied")).expect("applied");
        assert_eq!(applied, "task: QQQ");
        assert_eq!(
            SystemEffects.apply_block(d.path(), "bad block"),
            Err("refused: bad block".to_owned())
        );
        // No ilio module: the import raises, as an in-process import would.
        let none = tempfile::tempdir().expect("tmp");
        let err = SystemEffects
            .apply_block(none.path(), "x")
            .expect_err("no ilio");
        assert!(err.contains("ilio"), "{err}");
    }

    #[test]
    fn the_system_tick_starts_run_tick_in_its_own_session() {
        let d = scripts(
            "model_cases.py",
            "import os, sys\nprint(sys.argv[1], os.getsid(0) == os.getpid(), flush=True)\n",
        );
        let log = d.path().join("tick.log");
        let f = File::create(&log).expect("log");
        SystemEffects.spawn_tick(d.path(), f).expect("spawned");
        // The child is not waited on; poll its log for up to 10 s.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.ends_with('\n') {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(text, "run-tick True\n");
    }
}
