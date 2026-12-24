//! #12301: a cue the Python poller may have typed without a record is never
//! typed again by itself after a cutover, a refused cutover or a rollback.
//!
//! Why: the script saves its send records at the end of its pass, so a poller
//! stopped inside a pass leaves none for the cue it typed.
//! What: cutovers and rollbacks over a temp root. The stop plays the poller's
//! death: it writes the files the script has written by then. The live factory
//! step runs after it with a fake relay. One test waits for a real throwaway
//! child named like the poller. No tmux, launchd, real relay or poller is used.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod factory_live_support;
mod sched_support;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use cycle_support::TestResult;
use factory_live_support::{NOW, json_at, put_item, set_mode, step, tmux, world};
use serde_json::{Value, json};
use trusty_architect::SystemClock;
use trusty_architect::poller::steps::scripts::{ChildOutput, Subprocess};
use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::{
    Mode, Ops, Thresholds, cutover_within, read_mode, rollback,
};
use trusty_architect::sched::relay_wait::wait_for_poller_exit;

const FORCED: Thresholds = Thresholds {
    since_s: 7200,
    min_cycles: 120,
    min_match_pct: 95.0,
    force: true,
};
const SHORT: Duration = Duration::from_millis(300);
const STATE: &str = "inbox/factory-send.json";
const ITEM: &str = "local/owner-queue/items/T05.json";
/// The due time of [`put_item`].
const DUE: &str = "2026-11-29T10:00:00Z";

/// The script's `send_text` at `at`: the actions file, written before the relay.
fn attempt(root: &Path, session: &str, at: f64) -> TestResult {
    let path = root.join(format!("inbox/factory-actions/{session}.md"));
    fs::create_dir_all(path.parent().ok_or("dir")?)?;
    fs::write(&path, "# Standing factory actions\n")?;
    let file = fs::File::options().append(true).open(&path)?;
    file.set_modified(UNIX_EPOCH + Duration::from_secs_f64(at))?;
    Ok(())
}

type Act = Box<dyn Fn(&Path) -> TestResult + Send + Sync>;

/// Stops the poller by playing `death`; keeps the send state each start saw.
struct Poller {
    root: PathBuf,
    death: Act,
    relays_after: Vec<u32>,
    stopped: Mutex<bool>,
    starts: Mutex<Vec<Value>>,
}

impl Poller {
    fn new(root: &Path, death: impl Fn(&Path) -> TestResult + Send + Sync + 'static) -> Self {
        Self {
            root: root.to_path_buf(),
            death: Box::new(death),
            relays_after: Vec::new(),
            stopped: Mutex::new(false),
            starts: Mutex::new(Vec::new()),
        }
    }
    fn stopped(&self) -> bool {
        self.stopped.lock().is_ok_and(|s| *s)
    }
    fn starts(&self) -> Vec<Value> {
        self.starts.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Ops for Poller {
    fn stop_supervisor(&self) -> Result<String, String> {
        (self.death)(&self.root).map_err(|e| e.to_string())?;
        *self.stopped.lock().map_err(|e| e.to_string())? = true;
        Ok("stopped".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        let seen = json_at(&self.root, STATE).unwrap_or(Value::Null);
        self.starts.lock().map_err(|e| e.to_string())?.push(seen);
        Ok("started".to_owned())
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        let after = self.stopped().then(|| self.relays_after.clone());
        Ok(after.unwrap_or_default())
    }
}

/// Records the session of each cue and answers `sent`.
#[derive(Default)]
struct Relay(RefCell<Vec<String>>);

impl Subprocess for Relay {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Err(io::Error::other("no detached child in this test"))
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Err(io::Error::other("only the relay runs in this test"))
    }
    fn output_in(&self, argv: &[String], _: &Path, _: Duration) -> io::Result<ChildOutput> {
        self.0.borrow_mut().push(argv[2].clone());
        Ok(ChildOutput {
            code: Some(0),
            stdout: format!("{} sent 08:00:01Z\n", argv[2]),
            stderr: String::new(),
        })
    }
}

/// Runs the live step over the next `cycles` minutes: the sessions that got a
/// cue and the details of the `factory_send_unknown` alerts.
fn live(root: &Path, cycles: u32) -> TestResult<(Vec<String>, Vec<String>)> {
    let (relay, mut unknown) = (Relay::default(), Vec::new());
    for n in 1..=cycles {
        let got = step(root, &relay, &tmux(), NOW + 60.0 * f64::from(n))?;
        assert!(!got.failed, "{got:?}");
        let found = got.alerts.into_iter();
        unknown.extend(found.filter(|a| a.0 == "factory_send_unknown").map(|a| a.2));
    }
    Ok((relay.0.into_inner(), unknown))
}

/// A root with the mode shadow and `pm-beta` and `pm-gamma` due.
fn two_due(root: &Path) -> TestResult<Layout> {
    world(root, "")?;
    put_item(root, "T06", "pm-gamma")?;
    set_mode(root, "shadow")?;
    sched_support::put_default_registry(root)?;
    Ok(Layout::new(root, root))
}

/// The script reads a record like this as `maxed_alert`: one alert, no send.
fn assert_held(rec: &Value) {
    assert_eq!(
        (&rec["sends"], &rec["alerted"], &rec["status"]),
        (&json!(2), &json!(false), &json!("unknown")),
        "{rec}"
    );
}

/// The poller dies while its relay types the cue of `pm-beta`: Rust does not
/// type it again, one alert and the operator's output name it, and the second
/// due cue, never begun, goes out.
#[test]
fn cutover_holds_a_cue_typed_without_a_record() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let l = two_due(root)?;
    let ops = Poller::new(root, |r| attempt(r, "pm-beta", NOW));
    let msg = cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT)?;
    assert_eq!(read_mode(&l)?, Mode::Live);
    let (sent, unknown) = live(root, 3)?;
    assert_eq!(sent, ["pm-gamma"], "pm-beta may have its cue already");
    assert_eq!(unknown.len(), 1, "a person learns of it once: {unknown:?}");
    assert!(unknown[0].starts_with("pm-beta: factory cue not confirmed"));
    let log = fs::read_to_string(l.cutover_log())?;
    for text in [&msg, &log] {
        assert!(text.contains("factory cue of pm-beta may have been typed"));
        assert!(!text.contains("pm-gamma"), "{text}");
    }
    Ok(())
}

/// An item of `pm-beta`: its last run, its due time.
fn item(root: &Path, last_run: Option<&str>, due: &str) -> TestResult {
    let doc = json!({"version": 1, "kind": "task", "status": "open", "title": "t",
        "factory": {"session": "pm-beta", "cadence": "daily",
            "last_run_at": last_run, "next_due": due}});
    Ok(fs::write(root.join(ITEM), doc.to_string())?)
}

/// Which attempts count as unrecorded, per record, due time and time of the
/// attempt. A cue that does not count keeps its record byte for byte.
#[test]
fn recorded_and_untouched_cues_stay_as_they_are() -> TestResult {
    let rec =
        |due: &str, sends: i64, last: f64| Some(json!({"due": due, "sends": sends, "last": last}));
    let ran = Some("2026-11-28T10:00:00Z");
    // 30 s after NOW, the time the cutover begins.
    let soon = "2026-11-30T08:00:30Z";
    let cases = [
        ("never begun", ran, DUE, None, None, false),
        (
            "waiting, never begun",
            ran,
            DUE,
            rec(DUE, 0, 0.0),
            None,
            false,
        ),
        ("typed, no record", ran, DUE, None, Some(NOW), true),
        (
            "typed, pass not saved",
            ran,
            DUE,
            rec(DUE, 0, 0.0),
            Some(NOW),
            true,
        ),
        (
            "recorded",
            ran,
            DUE,
            rec(DUE, 1, NOW - 90.0),
            Some(NOW),
            false,
        ),
        (
            "second one typed",
            ran,
            DUE,
            rec(DUE, 1, NOW - 3700.0),
            Some(NOW - 60.0),
            true,
        ),
        (
            "used up",
            ran,
            DUE,
            rec(DUE, 2, NOW - 9000.0),
            Some(NOW),
            false,
        ),
        (
            "earlier due time",
            ran,
            DUE,
            rec("x", 1, 0.0),
            Some(NOW - 90_000.0),
            false,
        ),
        (
            "nothing due",
            ran,
            "2026-12-01T08:00:00Z",
            None,
            Some(NOW),
            false,
        ),
        (
            "never ran",
            None,
            "2026-12-01T08:00:00Z",
            None,
            Some(NOW),
            true,
        ),
        ("falls due meanwhile", ran, soon, None, None, false),
        (
            "falls due and is typed",
            ran,
            soon,
            None,
            Some(NOW + 40.0),
            true,
        ),
    ];
    for (name, last_run, due, record, at, want) in cases {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        set_mode(root, "shadow")?;
        item(root, last_run, due)?;
        let before = record.map(|r| json!({"pm-beta": r}).to_string());
        if let Some(text) = &before {
            fs::write(root.join(STATE), text)?;
        }
        let ops = Poller::new(root, move |r| {
            at.map_or(Ok(()), |t| attempt(r, "pm-beta", t))
        });
        let l = Layout::new(root, root);
        let msg = cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT)?;
        assert_eq!(msg.contains("pm-beta"), want, "{name}: {msg}");
        if want {
            assert_held(&json_at(root, STATE)?["pm-beta"]);
        } else {
            assert_eq!(fs::read_to_string(root.join(STATE)).ok(), before, "{name}");
        }
    }
    Ok(())
}

/// A cutover that stops the poller and then refuses starts it again only with
/// the cue marked, so the script does not type it either.
#[test]
fn refused_cutover_hands_the_held_cue_back_to_python() -> TestResult {
    for relay_outlives in [true, false] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let l = two_due(root)?;
        let mut ops = Poller::new(root, |r| attempt(r, "pm-beta", NOW));
        if relay_outlives {
            ops.relays_after = vec![4243];
        } else {
            fs::create_dir_all(l.cutover().with_extension("json.tmp"))?;
        }
        let got = cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT);
        let e = got.err().ok_or("cutover passed")?.to_string();
        assert!(e.contains("supervisor restart: started"), "{e}");
        assert!(e.contains("factory cue of pm-beta may have"), "{e}");
        assert_eq!(read_mode(&l)?, Mode::Shadow);
        let starts = ops.starts();
        assert_eq!(starts.len(), 1);
        assert_held(&starts[0]["pm-beta"]);
        assert!(starts[0].get("pm-gamma").is_none(), "still due");
    }
    Ok(())
}

/// What cannot be read before the stop refuses, with --force too: the poller
/// runs on and no file changes.
#[test]
fn cutover_refuses_unreadable_records_or_store_and_changes_nothing() -> TestResult {
    for (path, text) in [
        (STATE, "{broken"),
        (STATE, ""),
        (STATE, "[]"),
        (
            STATE,
            r#"{"pm-beta": {"due": "2026-11-29T10:00:00Z", "sends": "x", "last": 0}}"#,
        ),
        (ITEM, "not json"),
        ("inbox/factory-actions", "a file"),
    ] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let l = two_due(root)?;
        fs::write(root.join(path), text)?;
        let ops = Poller::new(root, |_| Ok(()));
        let got = cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT);
        let e = got
            .err()
            .ok_or(format!("{path} {text}: passed"))?
            .to_string();
        assert!(
            e.contains("cannot be judged") && e.contains("nothing changed"),
            "{e}"
        );
        assert!(!ops.stopped() && ops.starts().is_empty(), "{path} {text}");
        assert_eq!(read_mode(&l)?, Mode::Shadow);
        assert!(!l.cutover_log().exists());
        assert_eq!(fs::read_to_string(root.join(path))?, text);
    }
    Ok(())
}

/// The kill falls into the script's own save, which empties the file first:
/// the records read before the stop stand in.
#[test]
fn cutover_survives_a_poller_killed_in_its_save() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let l = two_due(root)?;
    attempt(root, "pm-beta", NOW - 80.0)?;
    let beta = json!({"due": DUE, "sends": 1, "last": NOW - 90.0});
    fs::write(root.join(STATE), json!({"pm-beta": beta}).to_string())?;
    let ops = Poller::new(root, |r| {
        attempt(r, "pm-gamma", NOW)?;
        Ok(fs::write(r.join(STATE), "")?)
    });
    cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT)?;
    let state = json_at(root, STATE)?;
    assert_eq!(state["pm-beta"], beta, "its one recorded send still counts");
    assert_held(&state["pm-gamma"]);
    Ok(())
}

/// The store breaks between the first reading and the stop: no poller starts,
/// because Python could type the cue again; the error and the log say so.
#[test]
fn cutover_starts_no_poller_when_the_cues_cannot_be_judged() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let l = two_due(root)?;
    let ops = Poller::new(root, |r| {
        attempt(r, "pm-beta", NOW)?;
        Ok(fs::write(r.join(ITEM), "not json")?)
    });
    let got = cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT);
    let e = got.err().ok_or("cutover passed")?.to_string();
    assert!(e.contains("no poller was started"), "{e}");
    assert!(ops.stopped() && ops.starts().is_empty());
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert!(fs::read_to_string(l.cutover_log())?.contains("no poller was started"));
    // Repaired, the rollback brings the poller back with the cue held.
    item(root, Some("2026-11-28T10:00:00Z"), DUE)?;
    rollback(&l, &ops, NOW as i64 + 60, &l.registry(), &SystemClock)?;
    assert_held(&ops.starts()[0]["pm-beta"]);
    Ok(())
}

/// A cutover that died after its stop left the attempt, no record and no
/// marker. The rollback marks the cue before it starts Python; the cutover run
/// again marks it before it goes live.
#[test]
fn rollback_after_a_crashed_cutover_holds_the_cue() -> TestResult {
    for again in [true, false] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let l = two_due(root)?;
        attempt(root, "pm-beta", NOW)?;
        let ops = Poller::new(root, |_| Ok(()));
        if again {
            cutover_within(&l, &ops, &FORCED, NOW as i64 + 30, SHORT)?;
            assert_eq!(live(root, 3)?.0, ["pm-gamma"]);
        } else {
            let msg = rollback(&l, &ops, NOW as i64 + 30, &l.registry(), &SystemClock)?;
            assert!(msg.contains("factory cue of pm-beta may have"), "{msg}");
            assert_held(&ops.starts()[0]["pm-beta"]);
        }
    }
    Ok(())
}

/// A cutover and a rollback, with and without a live cycle between them: the
/// held cue stays used up for Python, and the cue Rust recorded keeps its
/// one send.
#[test]
fn rollback_after_a_cutover_keeps_the_held_cue() -> TestResult {
    for cycles in [0, 3] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let l = two_due(root)?;
        let ops = Poller::new(root, |r| attempt(r, "pm-beta", NOW));
        cutover_within(&l, &ops, &FORCED, NOW as i64, SHORT)?;
        live(root, cycles)?;
        if cycles > 0 {
            // The step ran on a fake clock; its file has the real one.
            attempt(root, "pm-gamma", NOW + 130.0)?;
        }
        let msg = rollback(&l, &ops, NOW as i64 + 300, &l.registry(), &SystemClock)?;
        assert!(!msg.contains("factory cue"), "nothing new to hold: {msg}");
        let state = &ops.starts()[0];
        assert_eq!(state["pm-beta"]["sends"], 2, "{state}");
        assert_eq!(
            state["pm-beta"]["alerted"],
            cycles > 0,
            "told once: {state}"
        );
        let gamma = state.get("pm-gamma").map(|r| r["sends"].clone());
        assert_eq!(gamma, (cycles > 0).then(|| json!(1)), "{state}");
    }
    Ok(())
}

/// Ends the child if the test stops early.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real `ps` reading: a child named like the poller of this root holds
/// the wait, and its end ends it. The bash loop is bounded.
#[test]
fn poller_wait_ends_with_the_poller() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir_all(root.join("scripts"))?;
    let script = root.join("scripts/fleet-poll.py");
    let body = "echo > started; i=0\nwhile [ ! -e release ] && [ $i -lt 900 ]; do sleep 0.05; i=$((i + 1)); done\n";
    fs::write(&script, body)?;
    let child = Command::new("bash")
        .arg0("python3")
        .arg(&script)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut child = Guard(child);
    let start = Instant::now();
    while !root.join("started").exists() {
        assert!(start.elapsed() < Duration::from_secs(30), "no child");
        std::thread::sleep(Duration::from_millis(20));
    }
    let e = wait_for_poller_exit(root, SHORT).err().ok_or("no wait")?;
    assert!(e.contains(&format!("pid {}", child.0.id())), "{e}");
    fs::write(root.join("release"), "")?;
    child.0.wait()?;
    wait_for_poller_exit(root, Duration::from_secs(20))?;
    Ok(())
}
