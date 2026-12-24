//! #12301 finding 1: a rollback starts the Python poller only while no Rust
//! poll cycle is running.
//!
//! Why: a live Rust cycle and the Python poller could each type the same cue.
//! What: a child process (this test binary again) takes the real poll lock and
//! runs the live factory step with two due sessions; its `relay.sh` is a stub
//! in the tempdir that blocks on a release file. The parent rolls back while
//! the child is inside its first send. No tmux server, real relay or real
//! poller is used.
//! Test: this file.

mod cycle_support;
mod factory_live_support;
mod sched_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cycle_support::TestResult;
use factory_live_support::{NOW, json_at, put_item, set_mode, step, tmux, world};
use trusty_architect::SystemClock;
use trusty_architect::poller::PollLock;
use trusty_architect::poller::steps::scripts::SystemSubprocess;
use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::{Mode, Ops, read_mode, rollback, rollback_within};

/// Names the tempdir root for [`cycle_child`]; unset, that test does nothing.
const CHILD_ROOT: &str = "TRUSTY_TEST_ROLLBACK_CHILD_ROOT";
const BOUND: Duration = Duration::from_secs(50);
/// Logs the session, then waits (bounded) for the release file. The step runs
/// at [`NOW`], so its actions file gets that time too.
const STUB_RELAY: &str = r#"TZ=UTC0 touch -t 202611300800.01 "inbox/factory-actions/$1.md"
echo "$1" >> relay-calls
i=0
while [ ! -e release ] && [ "$i" -lt 900 ]; do sleep 0.05; i=$((i + 1)); done
echo "$1 sent 08:00:01Z"
"#;

/// Waits for `ready`, up to [`BOUND`].
fn wait_for(what: &str, ready: impl Fn() -> bool) -> TestResult {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > BOUND {
            return Err(format!("timed out waiting for {what}").into());
        }
        std::thread::sleep(Duration::from_millis(20));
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

/// Records, at each supervisor start, whether the Rust cycle had ended.
struct Starts {
    root: PathBuf,
    cycle_done: Mutex<Vec<bool>>,
}

impl Starts {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            cycle_done: Mutex::new(Vec::new()),
        }
    }
    fn seen(&self) -> Vec<bool> {
        self.cycle_done
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default()
    }
}

impl Ops for Starts {
    fn stop_supervisor(&self) -> Result<String, String> {
        Err("a rollback stops nothing".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        let done = self.root.join("cycle-done").exists();
        self.cycle_done
            .lock()
            .map_err(|e| e.to_string())?
            .push(done);
        Ok("started".to_owned())
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
}

/// The child half: two live factory steps under the poll lock. One step
/// starts one relay (#12301 gap 4), so the second cue is the second step's.
#[test]
fn cycle_child() -> TestResult {
    let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
        return Ok(());
    };
    let _lock = PollLock::acquire(&Layout::new(&root, &root).poll_lock())?;
    let mut log = step(&root, &SystemSubprocess, &tmux(), NOW)?.log;
    log.extend(step(&root, &SystemSubprocess, &tmux(), NOW + 60.0)?.log);
    fs::write(root.join("child.log"), log.join("\n"))?;
    fs::write(root.join("cycle-done"), "")?;
    Ok(())
}

/// The drill with a cycle still running: the marker turns to shadow at once,
/// the supervisor does not start while the cycle's relay runs, the cycle's
/// second cue is refused, and the supervisor starts once the cycle has ended.
#[test]
fn rollback_waits_for_a_running_cycle_and_its_next_send_is_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, STUB_RELAY)?;
    put_item(root, "T06", "pm-gamma")?;
    let layout = Layout::new(root, root);
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", "cycle_child", "--nocapture"])
        .env(CHILD_ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut child = Guard(child);
    let calls = root.join("relay-calls");
    wait_for("the first relay run", || calls.exists())?;
    let ops = Starts::new(root);
    let rolled = std::thread::scope(|s| -> TestResult<String> {
        let back = s.spawn(|| rollback_within(&layout, &ops, NOW as i64, BOUND, &SystemClock));
        let shadow = || read_mode(&layout).is_ok_and(|m| m == Mode::Shadow);
        let flipped = wait_for("the shadow marker", shadow);
        std::thread::sleep(Duration::from_millis(400));
        let early = ops.seen();
        // Released before any check, so a failed one cannot hang the scope.
        fs::write(root.join("release"), "")?;
        flipped?;
        assert!(early.is_empty(), "no Python poller next to a Rust cycle");
        Ok(back.join().map_err(|_| "rollback panicked")??)
    })?;
    assert!(rolled.starts_with("shadow:"), "{rolled}");
    assert_eq!(ops.seen(), [true], "started once, after the cycle");
    assert!(child.0.wait()?.success(), "the child's step ran");
    assert_eq!(fs::read_to_string(&calls)?, "pm-beta\n", "one cue only");
    let log = fs::read_to_string(root.join("child.log"))?;
    assert!(log.contains("the cutover mode is shadow"), "{log}");
    let state = json_at(root, "inbox/factory-send.json")?;
    assert_eq!(state["pm-beta"]["status"], "sent", "{state}");
    assert!(state.get("pm-gamma").is_none(), "never begun: {state}");
    Ok(())
}

/// A lock that stays held: the mode is shadow, nothing starts, the log says
/// so, and the rollback run again after the cycle's end starts the supervisor.
#[test]
fn rollback_with_the_lock_held_stays_shadow_and_starts_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let layout = Layout::new(root, root);
    set_mode(root, "live")?;
    sched_support::put_default_registry(root)?;
    fs::create_dir_all(root.join("inbox"))?;
    let held = PollLock::acquire(&layout.poll_lock())?;
    let ops = Starts::new(root);
    let got = rollback_within(
        &layout,
        &ops,
        NOW as i64,
        Duration::from_millis(250),
        &SystemClock,
    );
    let err = got.err().ok_or("a held lock must fail the rollback")?;
    assert!(err.to_string().contains("supervisor not started"), "{err}");
    assert_eq!(read_mode(&layout)?, Mode::Shadow);
    assert!(ops.seen().is_empty());
    let log = fs::read_to_string(layout.cutover_log())?;
    assert!(log.contains("supervisor not started"), "{log}");
    drop(held);
    rollback(
        &layout,
        &ops,
        NOW as i64 + 60,
        &layout.registry(),
        &SystemClock,
    )?;
    assert_eq!(ops.seen().len(), 1);
    Ok(())
}
