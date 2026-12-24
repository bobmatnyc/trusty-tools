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
//! `malformed_input_prints_nothing`, `hook_is_still_refused_from_the_cli`,
//! `a_slow_state_read_fails_the_stop_hook_open_and_writes_nothing`,
//! `a_slow_read_under_the_lock_fails_open_and_writes_nothing`,
//! `every_stop_skip_is_logged_and_writes_nothing`,
//! `a_bounded_stop_on_a_quick_store_writes_as_run_hook_does`,
//! `a_slow_tmux_lookup_fails_the_stop_hook_open_within_the_budget`,
//! `a_blocked_write_reports_writing_within_the_budget`.
//! The slow store is a FIFO at `state.json` or `stamp.json`: its read blocks
//! until the test writes into it, so the delay is the test's to choose (#12298 AC3).

mod il_support;

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use il_support::{fixture, project_with, run_at};
use trusty_architect::FakeClock;
use trusty_architect::il::hook::{HOOK_LOCK_WAIT, HookEnv, HookFault, HookOut, run_hook};
use trusty_architect::il::hook_stop::{
    BoundedRun, HOOK_BUDGET, PaneLookup, StopAnswer, run_hook_bounded,
};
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
    with_env(proj, home, extra, wait, |hx| run_hook(stdin, hx))
}

/// `f` on a [`HookEnv`] with `CLAUDE_PROJECT_DIR=proj`, `HOME=home` plus `extra`, at [`NOW`].
fn with_env<T>(
    proj: &Path,
    home: &Path,
    extra: &[(&str, &str)],
    wait: Duration,
    f: impl FnOnce(&HookEnv<'_>) -> T,
) -> T {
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
    f(&hx)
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
/// `$TASK_TAG_MODE` is named on stderr and ignored. #13308: with no key the
/// dispatch is denied; only an explicit `warn` lets it through.
#[test]
fn hook_reads_the_task_mode_from_the_config() -> R {
    let t = tempfile::tempdir()?;
    let (proj, _) = project(t.path(), STATE)?;
    let home = t.path().join("home");
    let stdin = r#"{"hook_event_name":"PreToolUse","tool_name":"Agent","tool_input":{"prompt":"Goal: zq-G01 do it"}}"#;
    let unset = hook(&proj, &home, &[], HOOK_LOCK_WAIT, stdin);
    // #13308: no config, no key: the refuse default denies.
    assert!(
        unset.stdout.contains(r#""permissionDecision":"deny""#)
            && unset.stdout.contains("DATG: dispatch names no task id."),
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

/// The Stop payload on `<proj>/t.jsonl`.
fn stop_payload(proj: &Path) -> String {
    format!(
        r#"{{"hook_event_name":"Stop","transcript_path":"{}"}}"#,
        proj.join("t.jsonl").display()
    )
}

/// [`run_hook_bounded`] with `budget` on its own thread; `None` when it outlives `bound`.
fn bounded_within(
    proj: &Path,
    stdin: String,
    wait: Duration,
    budget: Duration,
    bound: Duration,
) -> Option<(BoundedRun, Duration)> {
    bounded_with(
        proj,
        stdin,
        &[],
        Arc::new(|_: &str| -> Option<String> { None }),
        wait,
        budget,
        bound,
    )
}

/// [`bounded_within`] with `extra` variables and the worker's tmux lookup.
fn bounded_with(
    proj: &Path,
    stdin: String,
    extra: &[(&str, &str)],
    pane: PaneLookup,
    wait: Duration,
    budget: Duration,
    bound: Duration,
) -> Option<(BoundedRun, Duration)> {
    let (tx, rx) = mpsc::channel();
    let proj = proj.to_path_buf();
    let extra: Vec<(String, String)> = extra
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    std::thread::spawn(move || {
        let start = Instant::now();
        let vars: Vec<(&str, &str)> = extra
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let run = with_env(&proj, &proj, &vars, wait, |hx| {
            run_hook_bounded(&stdin, hx, pane, budget)
        });
        let _ = tx.send((run, start.elapsed()));
    });
    rx.recv_timeout(bound).ok()
}

/// A FIFO at `path`: every open for reading blocks until a writer comes.
fn mkfifo(path: &Path) -> R {
    let c = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `c` is a NUL-terminated path that lives across the call.
    let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    Ok(())
}

/// The FIFO's write end once a reader has it open; `None` when none comes within `bound`.
fn writer(path: &Path, bound: Duration) -> Option<File> {
    let end = Instant::now() + bound;
    while Instant::now() < end {
        // O_NONBLOCK: the open fails with ENXIO, not blocks, while nobody reads.
        if let Ok(f) = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            return Some(f);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// The late worker's answer once it finishes; `None` when it outlives `bound`.
fn join_within(h: std::thread::JoinHandle<StopAnswer>, bound: Duration) -> Option<StopAnswer> {
    let end = Instant::now() + bound;
    while !h.is_finished() {
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    h.join().ok()
}

/// The ledger directory's entries other than `.lock`, with their bytes (a FIFO reads as `fifo`).
fn snapshot(dir: &Path) -> Vec<(String, String)> {
    use std::os::unix::fs::FileTypeExt;
    let mut out: Vec<(String, String)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name() != ".lock")
        .map(|e| {
            let fifo = e.file_type().is_ok_and(|t| t.is_fifo());
            let body = if fifo {
                "fifo".to_owned()
            } else {
                fs::read_to_string(e.path()).unwrap_or_default()
            };
            (e.file_name().to_string_lossy().into_owned(), body)
        })
        .collect();
    out.sort();
    out
}

/// A slow store read: `state.json` (`run_hook`'s load, before the lock) or
/// `stamp.json` (under the lock, the last read before the writes) is a FIFO
/// that answers only after the hook gave up.
fn slow_read_case(slow_stamp: bool) -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    let slow = dir.join(if slow_stamp {
        "stamp.json"
    } else {
        "state.json"
    });
    let _ = fs::remove_file(&slow);
    mkfifo(&slow)?;
    let budget = Duration::from_millis(300);
    let bound = budget + Duration::from_secs(5);
    let (run, took) = bounded_within(&proj, stop_payload(&proj), HOOK_LOCK_WAIT, budget, bound)
        .ok_or("the bounded hook outlived its bound")?;
    // #12298 AC3: inside the budget plus scheduling slack; `bound` is only the hang guard.
    assert!(took < budget + Duration::from_millis(1000), "{took:?}");
    assert_eq!(run.out.stdout, "");
    assert!(
        matches!(run.out.skipped, Some(HookFault::Budget(b)) if b == budget),
        "{:?}",
        run.out.skipped
    );
    assert_eq!(
        run.out.stderr,
        "datg hook: Stop skipped: no answer from the ledger store within 300ms; nothing written\n"
    );
    // The late worker gets its read now; every later read of the file is a plain one.
    let mut w = writer(&slow, Duration::from_secs(10)).ok_or("the worker never read")?;
    let body = if slow_stamp { "{}" } else { STATE };
    if !slow_stamp {
        fs::write(dir.join("state.json.new"), STATE)?;
        fs::rename(dir.join("state.json.new"), &slow)?;
    }
    w.write_all(body.as_bytes())?;
    drop(w);
    let straggler = run.straggler.ok_or("no straggler")?;
    let (late, _) = join_within(straggler, Duration::from_secs(10)).ok_or("the worker hung")?;
    assert!(matches!(late, Err(HookFault::Abandoned)), "{late:?}");
    let want = if slow_stamp {
        vec![
            ("stamp.json".to_owned(), "fifo".to_owned()),
            ("state.json".to_owned(), STATE.to_owned()),
        ]
    } else {
        vec![("state.json".to_owned(), STATE.to_owned())]
    };
    assert_eq!(
        snapshot(&dir),
        want,
        "a write landed after the hook gave up"
    );
    Ok(())
}

/// #12298 AC3: `state.json` answers only after the budget; the Stop hook
/// returns inside it with nothing on stdout, a named skip on stderr, and the
/// late worker writes neither `stamp.json` nor `log.jsonl`.
#[test]
fn a_slow_state_read_fails_the_stop_hook_open_and_writes_nothing() -> R {
    slow_read_case(false)
}

/// #12298 AC3: the same with the slow read under the ledger lock (`stamp.json`),
/// the step right before the writes.
#[test]
fn a_slow_read_under_the_lock_fails_open_and_writes_nothing() -> R {
    slow_read_case(true)
}

/// #12298: every Stop skip prints one `datg hook: ... skipped: <reason>` line
/// on stderr and nothing on stdout, and leaves the ledger files as they were.
#[test]
fn every_stop_skip_is_logged_and_writes_nothing() -> R {
    let stamp = "{\"v\":3,\"stale_turns\":2,\"changed_epoch\":100}\n";
    let stop = |proj: &Path| stop_payload(proj);
    let list_path = |_: &Path| r#"{"hook_event_name":"Stop","transcript_path":[1]}"#.to_owned();
    let agent = |_: &Path| r#"{"hook_event_name":"Stop","agent_id":"a1"}"#.to_owned();
    let not_object = |_: &Path| "[1]".to_owned();
    type Payload = fn(&Path) -> String;
    let cases: [(&str, &str, bool, Payload, &str); 5] = [
        ("locked", STATE, true, stop, "datg hook: Stop skipped: "),
        (
            "malformed-state",
            r#"{"code":"zq","#,
            false,
            stop,
            "datg hook: Stop skipped: state.json",
        ),
        (
            "transcript-path-list",
            STATE,
            false,
            list_path,
            "datg hook: Stop skipped: TypeError",
        ),
        (
            "subagent",
            STATE,
            false,
            agent,
            "datg hook: Stop skipped: subagent payload (agent_id)",
        ),
        (
            "not-an-object",
            STATE,
            false,
            not_object,
            "datg hook: hook skipped: payload",
        ),
    ];
    for (name, state, held, payload, want) in cases {
        let t = tempfile::tempdir()?;
        let (proj, dir) = project(t.path(), state)?;
        fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
        fs::write(dir.join("stamp.json"), stamp)?;
        let before = snapshot(&dir);
        let lock = if held {
            Some(hold_python_lock(&dir)?)
        } else {
            None
        };
        let (run, _) = bounded_within(
            &proj,
            payload(&proj),
            Duration::from_millis(50),
            HOOK_BUDGET,
            HOOK_BUDGET + Duration::from_secs(5),
        )
        .ok_or("the bounded hook outlived its bound")?;
        drop(lock);
        assert_eq!(run.out.stdout, "", "{name}");
        assert!(
            run.out.stderr.starts_with(want) && run.out.stderr.lines().count() == 1,
            "{name}: {:?}",
            run.out.stderr
        );
        assert!(run.straggler.is_none(), "{name}");
        assert_eq!(snapshot(&dir), before, "{name}: the skip wrote the ledger");
    }
    Ok(())
}

/// #12298: on a quick store the bounded Stop hook writes what `run_hook` writes, and logs no skip.
#[test]
fn a_bounded_stop_on_a_quick_store_writes_as_run_hook_does() -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    let (run, _) = bounded_within(
        &proj,
        stop_payload(&proj),
        HOOK_LOCK_WAIT,
        HOOK_BUDGET,
        HOOK_BUDGET + Duration::from_secs(5),
    )
    .ok_or("the bounded hook outlived its bound")?;
    assert!(run.out.skipped.is_none(), "{:?}", run.out.skipped);
    assert_eq!((run.out.stdout.as_str(), run.out.stderr.as_str()), ("", ""));
    assert_eq!(
        fs::read_to_string(dir.join("stamp.json"))?,
        "{\"v\":3,\"stale_turns\":1,\"changed_epoch\":1796256000}\n"
    );
    assert!(fs::read_to_string(dir.join("log.jsonl"))?.contains("\"kind\":\"stale_il\""));
    Ok(())
}

/// #12298: the ledger resolution runs inside the budget: a tmux lookup that
/// hangs (here 3 s) still has the Stop hook back within budget + 1 s, with
/// nothing written. The lookup runs only for a `$TMUX_PANE` and a per-PM
/// subdirectory holding a `state.json`.
#[test]
fn a_slow_tmux_lookup_fails_the_stop_hook_open_within_the_budget() -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    fs::create_dir_all(dir.join("pm-a"))?;
    fs::write(dir.join("pm-a/state.json"), STATE)?;
    let before = snapshot(&dir);
    let slow: PaneLookup = Arc::new(|_: &str| -> Option<String> {
        std::thread::sleep(Duration::from_secs(3));
        None
    });
    let budget = Duration::from_millis(300);
    let (run, took) = bounded_with(
        &proj,
        stop_payload(&proj),
        &[("TMUX_PANE", "%1")],
        slow,
        HOOK_LOCK_WAIT,
        budget,
        Duration::from_secs(10),
    )
    .ok_or("the bounded hook outlived its bound")?;
    assert!(took < budget + Duration::from_millis(1000), "{took:?}");
    assert_eq!(run.out.stdout, "");
    assert!(
        matches!(run.out.skipped, Some(HookFault::Budget(_))),
        "{:?}",
        run.out.skipped
    );
    let late = join_within(
        run.straggler.ok_or("no straggler")?,
        Duration::from_secs(10),
    )
    .ok_or("the worker hung")?;
    assert!(matches!(late.0, Err(HookFault::Abandoned)), "{:?}", late.0);
    assert_eq!(
        snapshot(&dir),
        before,
        "a write landed after the hook gave up"
    );
    Ok(())
}

/// #12298: a write that started before the budget ran out and then blocks
/// (the `stamp.json` temp file is a FIFO nobody reads) is reported at once as
/// still writing, one skip line, nothing on stdout; once the FIFO is read the
/// worker finishes past the gate (the `stale_il` line is in the log).
#[test]
fn a_blocked_write_reports_writing_within_the_budget() -> R {
    let t = tempfile::tempdir()?;
    let (proj, dir) = project(t.path(), STATE)?;
    fs::write(proj.join("t.jsonl"), EDIT_TURN)?;
    // `atomic_write` writes `<path>.tmp.<pid>`; the worker runs in this process.
    let tmp = dir.join(format!("stamp.json.tmp.{}", std::process::id()));
    mkfifo(&tmp)?;
    // 1 s, not 300 ms: the worker must pass the gate before the budget ends, even on a loaded host.
    let budget = Duration::from_secs(1);
    let (run, took) = bounded_within(
        &proj,
        stop_payload(&proj),
        HOOK_LOCK_WAIT,
        budget,
        Duration::from_secs(10),
    )
    .ok_or("the bounded hook outlived its bound")?;
    assert!(took < budget + Duration::from_millis(1000), "{took:?}");
    assert_eq!(run.out.stdout, "");
    assert!(
        matches!(run.out.skipped, Some(HookFault::Writing(b)) if b == budget),
        "{:?}",
        run.out.skipped
    );
    assert_eq!(
        run.out.stderr,
        "datg hook: Stop skipped: the ledger write was still running after 1s\n"
    );
    // Release the write: read the FIFO to its end on a bounded thread.
    let (tx, rx) = mpsc::channel();
    let fifo = tmp.clone();
    std::thread::spawn(move || {
        let _ = tx.send(fs::read_to_string(&fifo));
    });
    let got = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "the write never came")??;
    assert_eq!(
        got,
        "{\"v\":3,\"stale_turns\":1,\"changed_epoch\":1796256000}\n"
    );
    let late = join_within(
        run.straggler.ok_or("no straggler")?,
        Duration::from_secs(10),
    )
    .ok_or("the worker hung")?;
    // Past the gate: never `Abandoned`. The temp FIFO may refuse the fsync, so the result is reported, not fixed.
    assert!(!matches!(late.0, Err(HookFault::Abandoned)), "{:?}", late.0);
    assert!(fs::read_to_string(dir.join("log.jsonl"))?.contains("\"kind\":\"stale_il\""));
    Ok(())
}
