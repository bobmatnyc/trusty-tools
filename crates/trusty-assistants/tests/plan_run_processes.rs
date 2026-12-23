//! `ta plan run` as real processes: a restart and a race (#13141, #13175).
//!
//! Why: the unit tests reopen a plan store in one process or move a fake
//! clock. Only separate runner processes show that a due slot is posted
//! exactly once across a runner restart (before or after its claim), and
//! across two runners that wake at the same instant on one store.
//! What: each test runs under a temporary `$HOME` and a short `/tmp` data
//! directory, with `TCODE_MOCK_LLM=echo` so the ask daemon the runner starts
//! answers offline. A once plan is added through `PlanStore::add` (the path
//! `ta plan add --once` takes) because the command line rounds a once time to
//! the minute and a test cannot wait that long. The tests read the fired
//! and settled records the binary appended, never a clock.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use tempfile::TempDir;
use trusty_assistants::plan::Rule;
use trusty_assistants::plan::store::{NewPlan, PlanStore};
use trusty_assistants::plan::tick::RETRY_AFTER;

/// The one assistant every test schedules for.
const ID: &str = "demo-a";

/// How long a condition may take before a test fails. A passing run waits
/// for the due time and one daemon start, about ten seconds.
const DEADLINE: Duration = Duration::from_secs(40);

/// Poll `ready` every 50 ms until it holds or [`DEADLINE`] passes; whether
/// it held.
fn polled(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Poll `ready` until it holds, else fail naming `what`.
fn wait_until(what: &str, ready: impl FnMut() -> bool) {
    assert!(polled(ready), "timed out waiting for {what}");
}

/// A temporary home holding the assistant, and the daemon data directory.
struct Env {
    home: TempDir,
    data: TempDir,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join("trusty-agents").join(ID);
        std::fs::create_dir_all(&dir).expect("instance");
        std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
        let data = tempfile::Builder::new()
            .prefix("ta-")
            .tempdir_in("/tmp")
            .expect("data");
        Self { home, data }
    }

    /// `ta` offline: the mock model, and every socket under `data`.
    fn ta(&self) -> Command {
        let mut cmd = common::ta(&self.home);
        cmd.env("TRUSTY_DATA_DIR_OVERRIDE", self.data.path())
            .env("TCODE_MOCK_LLM", "echo");
        cmd
    }

    fn stores(&self) -> PathBuf {
        self.home
            .path()
            .join("trusty-agents")
            .join(ID)
            .join("stores")
    }

    /// Add a once plan due `due_in` from now; its due instant.
    fn add_once(&self, due_in: TimeDelta) -> DateTime<Utc> {
        let now = Utc::now();
        let new = NewPlan {
            assistant: ID.to_string(),
            title: "say hello".to_string(),
            instruction: "say hello".to_string(),
            rule: Rule::Once {
                at: (now + due_in).naive_utc(),
            },
            tz: chrono_tz::UTC,
            monitor: false,
            origin_thread: None,
        };
        let store = PlanStore::at(self.stores().join("plans.jsonl"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let plan = rt.block_on(store.add(new, now)).expect("add the plan");
        plan.next_run.expect("a due time")
    }

    /// The store's records of `kind`, in file order.
    fn records(&self, kind: &str) -> Vec<serde_json::Value> {
        let text = std::fs::read_to_string(self.stores().join("plans.jsonl")).unwrap_or_default();
        text.lines()
            // A line mid-append does not parse yet; the next poll sees it.
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|record| record["kind"] == kind)
            .collect()
    }

    /// Move each `fired` record's claim time back by `by`, as if that long
    /// had passed since the claim. Call it with no runner live.
    fn age_claims(&self, by: TimeDelta) {
        let path = self.stores().join("plans.jsonl");
        let text = std::fs::read_to_string(&path).expect("plans.jsonl");
        let mut out = String::new();
        for line in text.lines() {
            let mut record: serde_json::Value = serde_json::from_str(line).expect("a whole record");
            if record["kind"] == "fired" {
                let at: DateTime<Utc> = serde_json::from_value(record["at"].clone()).expect("at");
                record["at"] = serde_json::json!(at - by);
            }
            out.push_str(&record.to_string());
            out.push('\n');
        }
        std::fs::write(&path, out).expect("rewrite plans.jsonl");
    }

    /// How many thread files the store holds; one per thread key.
    fn thread_files(&self) -> usize {
        std::fs::read_dir(self.stores().join("threads"))
            .expect("the threads directory")
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .count()
    }

    fn wait_settled(&self) {
        wait_until("a settled record", || !self.records("settled").is_empty());
    }

    /// Assert the slot due at `due` was claimed `claims` times, all for that
    /// one slot and key, posted once to one thread, and settled done; return
    /// the first `fired` record. #12453 R5: a replayed claim adds a record.
    fn assert_posted_once(&self, due: DateTime<Utc>, claims: usize) -> serde_json::Value {
        let all = self.records("fired");
        assert_eq!(all.len(), claims, "claim records: {all:?}");
        let fired = all[0].clone();
        for other in &all {
            assert_eq!(other["slot"], fired["slot"], "one slot: {all:?}");
            assert_eq!(other["key"], fired["key"], "one key: {all:?}");
        }
        let slot: DateTime<Utc> = serde_json::from_value(fired["slot"].clone()).expect("slot");
        assert_eq!(slot.timestamp(), due.timestamp(), "the due slot: {fired}");
        let key = format!(
            "plan_{}@{}",
            fired["id"].as_str().expect("id"),
            slot.timestamp()
        );
        assert_eq!(fired["key"], key.as_str(), "the slot's thread key");

        let settled = self.records("settled");
        assert_eq!(settled.len(), 1, "one result: {settled:?}");
        assert_eq!(settled[0]["state"], "done", "{:?}", settled[0]);

        let thread = fired["thread"].as_str().expect("thread id");
        let file = self.stores().join("threads").join(format!("{thread}.json"));
        let body = std::fs::read_to_string(&file).unwrap_or_else(|e| {
            panic!("the thread file {}: {e}", file.display());
        });
        let thread: serde_json::Value = serde_json::from_str(&body).expect("thread json");
        let turns = thread["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 1, "one turn on the thread: {body}");
        assert_eq!(turns[0]["state"], "done", "{body}");
        fired
    }

    /// Wait for every ask daemon the runners started to exit, so a test
    /// leaves no process behind; the log must show at least one daemon.
    fn wait_idle(&self) {
        let dir = self.data.path().join("trusty-agents");
        let log = dir.join(format!("trusty-agents-{ID}.log"));
        let socket = dir.join(format!("trusty-agents-{ID}.sock"));
        wait_until("the ask daemon to exit", || {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            !socket.exists()
                && text.matches(": serving ").count() == text.matches(" exited (").count()
        });
        let text = std::fs::read_to_string(&log).unwrap_or_else(|e| {
            panic!("the ask daemon log {}: {e}", log.display());
        });
        assert!(
            text.contains(": serving "),
            "an ask daemon served at least once: {text}"
        );
    }

    /// Start a `ta plan run` process and wait, up to [`DEADLINE`], for its
    /// readiness line.
    fn runner(&self) -> Runner {
        let mut child = self
            .ta()
            .args(["plan", "run"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ta plan run");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let (tx, rx) = std::sync::mpsc::channel();
        // Drains stderr for the child's life: its last line must not hit a
        // closed pipe. Ends at EOF, when the child exits.
        std::thread::spawn(move || {
            let mut stderr = BufReader::new(stderr);
            let mut line = String::new();
            let _ = tx.send(stderr.read_line(&mut line).map(|_| line));
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        // Built first, so a failed wait below still kills the child on drop.
        let runner = Runner { child, stdout };
        let ready = match rx.recv_timeout(DEADLINE) {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => panic!("read the runner's readiness line: {e}"),
            Err(_) => panic!("no readiness line from `ta plan run` within {DEADLINE:?}"),
        };
        assert!(
            ready.contains("plan run: watching"),
            "readiness line: {ready:?}"
        );
        runner
    }
}

/// One live `ta plan run` process; dropping it kills it.
struct Runner {
    child: Child,
    stdout: ChildStdout,
}

impl Runner {
    /// SIGKILL, the way a crash ends it.
    fn kill(mut self) {
        self.child.kill().expect("SIGKILL");
        self.child.wait().expect("reap");
    }

    /// SIGTERM; assert it exits 0 within [`DEADLINE`], and return what it
    /// printed on stdout. A runner still up at the deadline is killed.
    fn stop(mut self) -> String {
        let pid = i32::try_from(self.child.id()).expect("pid");
        // SAFETY: `pid` is our own live child; SIGTERM is the stop under test.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        let mut status = None;
        polled(|| {
            status = self.child.try_wait().expect("try_wait");
            status.is_some()
        });
        let Some(status) = status else {
            let _ = self.child.kill();
            let _ = self.child.wait();
            panic!("`ta plan run` did not exit within {DEADLINE:?} of SIGTERM; killed it");
        };
        assert_eq!(status.code(), Some(0), "SIGTERM exits 0");
        let mut out = String::new();
        self.stdout.read_to_string(&mut out).expect("stdout");
        out
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Why (#13141): a runner that crashes while it waits must not lose the plan
/// or fire it twice. The next runner reads the same store and fires it.
/// What: add a once plan due in 10 s, start a runner, SIGKILL it well before
/// then, start a second runner and wait for the plan's result. The store holds
/// one claim and one `done` result, the thread holds one turn, and the first
/// runner wrote no claim.
/// Test: itself.
#[test]
fn a_once_plan_fires_once_after_the_runner_waiting_for_it_is_killed() {
    let env = Env::new();
    let due = env.add_once(TimeDelta::seconds(10));
    let first = env.runner();
    first.kill();
    assert!(
        Utc::now() < due,
        "the first runner died before the due time"
    );
    assert!(
        env.records("fired").is_empty(),
        "a dead runner claims nothing"
    );

    let second = env.runner();
    env.wait_settled();
    env.assert_posted_once(due, 1);
    let printed = second.stop();
    assert_eq!(printed.matches(": done").count(), 1, "{printed}");
    env.wait_idle();
}

/// Why (#13141): a runner killed after it claimed a slot and before it settled
/// it leaves the slot `running`. A later runner must post that slot again
/// under the claim's own key, once, and must not claim another slot.
/// What: add a once plan due in 3 s, start a runner, SIGKILL it once its
/// `fired` record is in the store and before any `settled` one. Move the
/// claim time back past `RETRY_AFTER`, the wait before a crashed claim is
/// retried, then start a second runner. The store holds the claim and the
/// replay's re-stamp of it (#12453 R5), both for that slot, one `done`
/// result, and one thread file, the claim's, with one turn.
/// Test: itself.
#[test]
fn a_slot_claimed_by_a_killed_runner_is_posted_once_under_its_key() {
    let env = Env::new();
    let due = env.add_once(TimeDelta::seconds(3));
    let first = env.runner();
    wait_until("the first runner's claim", || {
        !env.records("fired").is_empty()
    });
    first.kill();
    assert!(
        env.records("settled").is_empty(),
        "the kill came after the post settled; the post-claim window was missed"
    );
    env.age_claims(RETRY_AFTER + TimeDelta::minutes(1));

    let second = env.runner();
    env.wait_settled();
    // #12453 R5: the claim and its replay's re-stamp, both for the one slot;
    // the resume re-posted the claim, it did not claim another slot.
    let fired = env.assert_posted_once(due, 2);
    let settled = env.records("settled");
    assert_eq!(
        settled[0]["slot"], fired["slot"],
        "the claimed slot settled"
    );
    assert_eq!(env.thread_files(), 1, "posted under the claim's key only");
    let printed = second.stop();
    assert_eq!(printed.matches(": done").count(), 1, "{printed}");
    env.wait_idle();
}

/// Why (#13141): a slot that fell due while no runner was up still runs once
/// when one starts, inside the once plan's 24 h grace.
/// What: add a once plan due in 2 s, start no runner until it is past due,
/// then start one. The claim is after the slot, and the plan is posted once.
/// Test: itself.
#[test]
fn a_slot_missed_while_no_runner_was_up_fires_once_when_one_starts() {
    let env = Env::new();
    let due = env.add_once(TimeDelta::seconds(2));
    wait_until("the due time to pass", || {
        Utc::now() > due + TimeDelta::seconds(1)
    });
    assert!(env.records("fired").is_empty(), "no runner, no claim");

    let runner = env.runner();
    env.wait_settled();
    let fired = env.assert_posted_once(due, 1);
    let claimed: DateTime<Utc> = serde_json::from_value(fired["at"].clone()).expect("at");
    assert!(
        claimed - due >= TimeDelta::seconds(1),
        "claimed late, after the restart: {fired}"
    );
    runner.stop();
    env.wait_idle();
}

/// Why (#13175): two runners on one store wake at the same instant for a due
/// slot; the claim under the store lock must let only one of them post it.
/// What: add a once plan due in 6 s, start two runners, wait for the result.
/// The store holds one claim, one `done` result and one thread turn, and
/// exactly one runner printed a run line.
/// Test: itself.
#[test]
fn two_runners_on_one_store_post_a_due_slot_once() {
    let env = Env::new();
    let due = env.add_once(TimeDelta::seconds(6));
    let (one, two) = (env.runner(), env.runner());
    env.wait_settled();
    env.assert_posted_once(due, 1);
    let printed = [one.stop(), two.stop()].concat();
    assert_eq!(printed.matches(": done").count(), 1, "{printed}");
    assert_eq!(
        printed.matches("slot ").count(),
        1,
        "one run line: {printed}"
    );
    env.wait_idle();
}
