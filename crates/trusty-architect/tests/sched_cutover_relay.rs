//! #12301: a cutover never starts the Rust sender next to a Python relay.
//!
//! Why: the Python poller saves its send record after its factory pass, so a
//! poller stopped inside a send leaves no record and the cue could go twice.
//! What: cutovers over a temp layout. One waits for a real throwaway child,
//! `bash <tempdir>/scripts/relay.sh`, found by the real `ps` reading; the
//! refusals use scripted readings. No tmux, launchd, real relay or real
//! poller is used.
//! Test: this file.
#![cfg(unix)]

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::{Mode, Ops, Thresholds, cutover_within, read_mode};
use trusty_architect::sched::relay_wait::running_relays;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Reading = Result<Vec<u32>, String>;

const NOW: i64 = 1_796_025_600;
const FORCED: Thresholds = Thresholds {
    since_s: 7200,
    min_cycles: 120,
    min_match_pct: 95.0,
    force: true,
};
const SHORT: Duration = Duration::from_millis(600);

/// Scripted readings; the last one repeats.
struct Scripted {
    readings: Mutex<VecDeque<Reading>>,
    /// Readings that begin once the poller is stopped.
    after_stop: Mutex<Option<Vec<Reading>>>,
    calls: Mutex<Vec<&'static str>>,
}

impl Scripted {
    fn new(before: Reading, after_stop: Option<Reading>) -> Self {
        Self {
            readings: Mutex::new(VecDeque::from([before])),
            after_stop: Mutex::new(after_stop.map(|r| vec![r])),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

impl Ops for Scripted {
    fn stop_supervisor(&self) -> Result<String, String> {
        self.calls.lock().map_err(|e| e.to_string())?.push("stop");
        if let Some(next) = self.after_stop.lock().map_err(|e| e.to_string())?.take() {
            *self.readings.lock().map_err(|e| e.to_string())? = next.into();
        }
        Ok("stopped".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        self.calls.lock().map_err(|e| e.to_string())?.push("start");
        Ok("started".to_owned())
    }
    fn running_relays(&self) -> Reading {
        let mut r = self.readings.lock().map_err(|e| e.to_string())?;
        if r.len() > 1 {
            return r.pop_front().ok_or("no reading")?;
        }
        r.front().cloned().ok_or("no reading")?
    }
}

/// Nothing a cutover writes exists, and the mode is shadow.
fn assert_untouched(l: &Layout, name: &str) -> TestResult {
    assert_eq!(read_mode(l)?, Mode::Shadow, "{name}");
    assert!(!l.cutover().exists(), "{name}: no marker");
    assert!(!l.cutover_log().exists(), "{name}: a refusal logs nothing");
    Ok(())
}

/// The bound passes with a relay still running: the poller is not stopped,
/// nothing is written and the reason names the pid.
#[test]
fn cutover_refuses_when_a_relay_outlasts_the_bound() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = Layout::new(dir.path(), dir.path());
    let ops = Scripted::new(Ok(vec![4242]), None);
    let start = Instant::now();
    let got = cutover_within(&l, &ops, &FORCED, NOW, SHORT);
    let e = got.err().ok_or("cutover passed")?.to_string();
    assert!(start.elapsed() >= SHORT, "it waits the bound");
    assert!(e.contains("a Python relay still runs"), "{e}");
    assert!(
        e.contains("pid 4242") && e.contains("nothing changed"),
        "{e}"
    );
    assert!(ops.calls().is_empty(), "{:?}", ops.calls());
    assert_untouched(&l, "bound")
}

/// Relays that cannot be read are never "none", before or after the stop.
#[test]
fn cutover_refuses_when_the_relays_cannot_be_read() -> TestResult {
    let unread = || Err("ps failed".to_owned());
    for (name, ops, calls) in [
        ("before", Scripted::new(unread(), None), vec![]),
        (
            "after",
            Scripted::new(Ok(vec![]), Some(unread())),
            vec!["stop", "start"],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let l = Layout::new(dir.path(), dir.path());
        let got = cutover_within(&l, &ops, &FORCED, NOW, SHORT);
        let e = got.err().ok_or("cutover passed")?.to_string();
        assert!(e.contains("cannot tell whether a Python relay runs"), "{e}");
        assert!(e.contains("ps failed"), "{e}");
        assert_eq!(ops.calls(), calls, "{name}");
        assert_untouched(&l, name)?;
    }
    Ok(())
}

/// A relay that outlives its stopped poller: the poller is brought back.
#[test]
fn cutover_restores_the_poller_when_a_relay_outlives_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = Layout::new(dir.path(), dir.path());
    let ops = Scripted::new(Ok(vec![]), Some(Ok(vec![4243])));
    let got = cutover_within(&l, &ops, &FORCED, NOW, SHORT);
    let e = got.err().ok_or("cutover passed")?.to_string();
    assert!(e.contains("pid 4243"), "{e}");
    assert!(e.contains("supervisor restart: started"), "{e}");
    assert_eq!(ops.calls(), ["stop", "start"]);
    assert_untouched(&l, "after the stop")
}

/// Ends the child if the test stops early.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real `ps` reading, cut to the test's own child, and what the stop saw.
struct Real {
    pid: u32,
    done: PathBuf,
    stops: Mutex<Vec<bool>>,
}

impl Ops for Real {
    fn stop_supervisor(&self) -> Result<String, String> {
        let done = self.done.exists();
        self.stops.lock().map_err(|e| e.to_string())?.push(done);
        Ok("stopped".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        Err("nothing to bring back".to_owned())
    }
    fn running_relays(&self) -> Reading {
        let mut pids = running_relays()?;
        // A relay of the host, or of another test, is not this test's.
        pids.retain(|p| *p == self.pid);
        Ok(pids)
    }
}

/// Runs until `release` exists (bounded), then leaves `done`.
const STUB_RELAY: &str = r#"echo > started
i=0
while [ ! -e release ] && [ "$i" -lt 900 ]; do sleep 0.05; i=$((i + 1)); done
echo > done
"#;

fn relay_child(root: &Path) -> TestResult<Guard> {
    fs::create_dir_all(root.join("scripts"))?;
    let script = root.join("scripts/relay.sh");
    fs::write(&script, STUB_RELAY)?;
    let child = Command::new("bash")
        .arg(&script)
        .args(["pm-beta", "a cue"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let guard = Guard(child);
    let start = Instant::now();
    while !root.join("started").exists() {
        if start.elapsed() > Duration::from_secs(30) {
            return Err("the stub relay did not start".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(guard)
}

/// A relay is mid-send: the poller is not stopped and the mode stays shadow
/// until it has ended; then the cutover goes through, with no longer pause.
#[test]
fn cutover_waits_for_a_running_relay_then_goes_live() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let l = Layout::new(root, root);
    let mut child = relay_child(root)?;
    let ops = Real {
        pid: child.0.id(),
        done: root.join("done"),
        stops: Mutex::new(Vec::new()),
    };
    assert_eq!(ops.running_relays()?, [child.0.id()], "ps shows the stub");
    let bound = Duration::from_secs(60);
    std::thread::scope(|s| -> TestResult {
        let cut = s.spawn(|| cutover_within(&l, &ops, &FORCED, NOW, bound));
        // Longer than the quiet time, so a cutover that does not wait is seen.
        std::thread::sleep(Duration::from_secs(3));
        let early = (
            ops.stops.lock().map(|v| v.len()).unwrap_or(9),
            read_mode(&l),
        );
        // Released and reaped before any check, so a failed one cannot hang.
        fs::write(root.join("release"), "")?;
        child.0.wait()?;
        let msg = cut.join().map_err(|_| "cutover panicked")??;
        assert_eq!(early.0, 0, "the poller runs on while its relay sends");
        assert_eq!(early.1?, Mode::Shadow);
        assert!(msg.starts_with("live:"), "{msg}");
        Ok(())
    })?;
    assert_eq!(*ops.stops.lock().map_err(|e| e.to_string())?, [true]);
    assert_eq!(read_mode(&l)?, Mode::Live);
    Ok(())
}
