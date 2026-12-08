//! #12298: `il::hook` fails open, honours the Python lock, and reads its task mode from the config.
//!
//! Why: AC3 has a slow store make the hook print nothing inside its latency
//! budget; AC4 has no Rust writer take the ledger past the Python's `.lock`;
//! the Architect ruling (22:06Z) binds the ambient task mode to `[pm]
//! task_ref_mode` (#12897), the one source in the Rust tree.
//! What: the lock is held with `flock(LOCK_EX)` on a separately opened
//! `.lock`, the call `datg.Locked` makes (`fcntl.flock`); the Stop hook runs
//! on another thread and must answer within [`HOOK_LOCK_WAIT`] plus a margin,
//! having written nothing. The config test flips `task_ref_mode` and watches
//! the dispatch decision flip. The verb stays refused from the CLI
//! (Architect ruling (c)).
//! Test: `hook_reads_the_task_mode_from_the_config`,
//! `a_held_lock_fails_the_stop_hook_open_within_the_bound`,
//! `the_stop_hook_never_writes_under_a_held_python_lock`,
//! `malformed_input_prints_nothing`, `hook_is_still_refused_from_the_cli`.

mod il_support;

use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use il_support::{fixture, project_with, run_at};
use trusty_architect::FakeClock;
use trusty_architect::il::hook::{HOOK_LOCK_WAIT, HookEnv, HookFault, HookOut, run_hook};
use trusty_architect::il::{Env, IlError};
use trusty_architect::install_paths::config_dir;

type R = Result<(), Box<dyn std::error::Error>>;

const NOW: f64 = 1_796_256_000.0;
const STATE: &str = r#"{"code":"zq","v":3,"next":{},"goals":[{"id":"zq-G01","title":"g","status":"active","rank":1}],"items":[],"tasks":[{"id":"zq-T01","goal":"zq-G01","status":"open","title":"t","created":"2026-11-08T09:00Z"}]}"#;
const EDIT_TURN: &str = concat!(
    r#"{"type":"user","message":{"content":"go"}}"#,
    "\n",
    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{}}]}}"#,
    "\n"
);

/// A project at `<root>/proj` holding `state`, and its ledger directory.
fn project(root: &Path, state: &str) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let proj = root.join("proj");
    let dir = proj.join(".trusty-mpm/datg");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("state.json"), state)?;
    Ok((proj, dir))
}

/// `run_hook` with `CLAUDE_PROJECT_DIR=proj`, `HOME=home` plus `extra`, at [`NOW`].
fn hook(proj: &Path, home: &Path, extra: &[(&str, &str)], wait: Duration, stdin: &str) -> HookOut {
    let mut vars = vec![
        (
            "CLAUDE_PROJECT_DIR".to_owned(),
            proj.to_string_lossy().into_owned(),
        ),
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
    ];
    vars.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let env = move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let clock = FakeClock::new(NOW);
    let hx = HookEnv {
        env: &env,
        cwd: proj,
        checkout: home,
        clock: &clock,
        pane_session: &|_| None,
        owner_name: "Q",
        lock_wait: wait,
        on_task_miss: &|_, _, _| {},
    };
    run_hook(stdin, &hx)
}

/// tm's `config.toml` under `home` with `[pm] task_ref_mode = mode`.
fn set_mode(home: &Path, mode: &str) -> R {
    let config = config_dir(home, &|_: &str| None)?.path;
    let mpm = config.join(".trusty-mpm");
    fs::create_dir_all(&mpm)?;
    fs::write(
        mpm.join("config.toml"),
        format!("[pm]\ntask_ref_mode = \"{mode}\"\n"),
    )?;
    Ok(())
}

/// `flock(LOCK_EX | LOCK_NB)` on a fresh descriptor of `<dir>/.lock`, as `datg.Locked` takes it.
fn hold_python_lock(dir: &Path) -> Result<File, Box<dyn std::error::Error>> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))?;
    // SAFETY: the descriptor is open for the life of `f`; flock touches nothing else.
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    Ok(f)
}

/// The Stop hook on an edit turn, on its own thread; `None` when it outlives `bound`.
fn stop_within(proj: &Path, wait: Duration, bound: Duration) -> Option<(HookOut, Duration)> {
    let (tx, rx) = mpsc::channel();
    let proj = proj.to_path_buf();
    let stdin = format!(
        r#"{{"hook_event_name":"Stop","transcript_path":"{}"}}"#,
        proj.join("t.jsonl").display()
    );
    std::thread::spawn(move || {
        let start = Instant::now();
        let out = hook(&proj, &proj, &[], wait, &stdin);
        let _ = tx.send((out, start.elapsed()));
    });
    rx.recv_timeout(bound).ok()
}

/// #12298 #12897: `[pm] task_ref_mode` decides a dispatch with no task token;
/// `$TASK_TAG_MODE` is named on stderr and ignored.
#[test]
fn hook_reads_the_task_mode_from_the_config() -> R {
    let t = tempfile::tempdir()?;
    let (proj, _) = project(t.path(), STATE)?;
    let home = t.path().join("home");
    let stdin = r#"{"hook_event_name":"PreToolUse","tool_name":"Agent","tool_input":{"prompt":"Goal: zq-G01 do it"}}"#;
    let unset = hook(&proj, &home, &[], HOOK_LOCK_WAIT, stdin);
    assert!(
        unset
            .stdout
            .contains(r#""additionalContext":"DATG: dispatch names no task id."#),
        "{}",
        unset.stdout
    );
    set_mode(&home, "refuse")?;
    let refuse = hook(&proj, &home, &[], HOOK_LOCK_WAIT, stdin);
    assert!(
        refuse.stdout.contains(r#""permissionDecision":"deny""#),
        "{}",
        refuse.stdout
    );
    set_mode(&home, "warn")?;
    let warn = hook(
        &proj,
        &home,
        &[("TASK_TAG_MODE", "refuse")],
        HOOK_LOCK_WAIT,
        stdin,
    );
    assert!(warn.stdout.contains("(warn mode)"), "{}", warn.stdout);
    assert_eq!(
        warn.stderr,
        "task_tag: TASK_TAG_MODE is removed and ignored; set [pm] task_ref_mode in tm's config.toml\n"
    );
    Ok(())
}

/// #12298 AC3: a held lock makes the Stop hook print nothing and return
/// within its lock wait; the Python's `flock` would wait forever.
#[test]
fn a_held_lock_fails_the_stop_hook_open_within_the_bound() -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    let held = hold_python_lock(&dir)?;
    let bound = HOOK_LOCK_WAIT + Duration::from_secs(5);
    let (out, took) =
        stop_within(&proj, HOOK_LOCK_WAIT, bound).ok_or("the hook outlived its bound")?;
    drop(held);
    assert_eq!((out.stdout.as_str(), out.stderr.as_str()), ("", ""));
    assert!(
        matches!(out.skipped, Some(HookFault::Ledger(IlError::Locked(_)))),
        "{:?}",
        out.skipped
    );
    assert!(took < bound, "{took:?}");
    Ok(())
}

/// #12298 AC4: under a lock held through the Python's protocol the Stop hook
/// writes neither `stamp.json` nor `log.jsonl`; with the lock free it writes both.
#[test]
fn the_stop_hook_never_writes_under_a_held_python_lock() -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    let held = hold_python_lock(&dir)?;
    let wait = Duration::from_millis(50);
    let bound = Duration::from_secs(10);
    let (out, _) = stop_within(&proj, wait, bound).ok_or("held: no answer")?;
    assert!(out.skipped.is_some());
    assert!(
        !dir.join("stamp.json").exists(),
        "stamp written under a held lock"
    );
    assert!(
        !dir.join("log.jsonl").exists(),
        "log written under a held lock"
    );
    drop(held);
    let (out, _) = stop_within(&proj, wait, bound).ok_or("free: no answer")?;
    assert!(out.skipped.is_none(), "{:?}", out.skipped);
    assert_eq!(
        fs::read_to_string(dir.join("stamp.json"))?,
        "{\"v\":3,\"stale_turns\":1,\"changed_epoch\":1796256000}\n"
    );
    assert!(fs::read_to_string(dir.join("log.jsonl"))?.contains("\"kind\":\"stale_il\""));
    Ok(())
}

/// #12298: a missing or malformed `state.json`, or a payload that is not a JSON
/// object, prints nothing and names the fault.
#[test]
fn malformed_input_prints_nothing() -> R {
    let t = tempfile::tempdir()?;
    let ss = r#"{"hook_event_name":"SessionStart"}"#;
    let missing = t.path().join("missing");
    fs::create_dir_all(&missing)?;
    let (bad, _) = project(&t.path().join("bad"), r#"{"code":"zq","#)?;
    let (good, _) = project(&t.path().join("good"), STATE)?;
    let cases: [(&Path, &str); 4] = [
        (&missing, ss),
        (&bad, ss),
        (&good, r#"{"hook_event_name": "#),
        (&good, "[1]"),
    ];
    for (proj, stdin) in cases {
        let out = hook(proj, proj, &[], HOOK_LOCK_WAIT, stdin);
        assert_eq!(out.stdout, "", "{stdin}");
        assert!(out.skipped.is_some(), "{stdin}");
    }
    let ok = hook(&good, &good, &[], HOOK_LOCK_WAIT, ss);
    assert!(
        ok.stdout
            .starts_with(r#"{"hookSpecificOutput":{"hookEventName":"SessionStart""#)
    );
    Ok(())
}

/// #12298: ruling (c) keeps the verb unwired; the CLI still refuses `hook` with exit 2 and no stdout.
#[test]
fn hook_is_still_refused_from_the_cli() -> R {
    let tmp = tempfile::tempdir()?;
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().ok_or("path")?;
    let out = run_at(
        &["datg", "--project", p, "hook"],
        r#"{"hook_event_name":"SessionStart"}"#,
        &Env::bare(tmp.path()),
        1_795_900_000,
    );
    assert_eq!((out.code, out.stdout.as_str()), (2, ""));
    assert!(
        out.stderr
            .contains("hook is not ported to trusty-architect-il"),
        "{}",
        out.stderr
    );
    Ok(())
}
